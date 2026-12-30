//! A single-operation, same-user hook channel owned by the resident worker.
//! The CLI remains the fallback before an event is submitted. Delivery uses the
//! existing hook transaction and waits for the launcher's stdout acknowledgement.
use super::{capture_model::WorkerRecord, lifecycle::ClientTicket};
use std::{io, path::Path};

#[cfg(windows)]
pub(super) use windows::{nonce, private_security};

#[cfg(windows)]
pub(super) struct Server<'lease> {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    touched: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    _lease: std::marker::PhantomData<&'lease super::worker::WorkerLock>,
}

#[cfg(not(windows))]
pub(super) struct Server<'lease>(std::marker::PhantomData<&'lease super::worker::WorkerLock>);

impl<'lease> Server<'lease> {
    pub(super) fn start(
        db: &Path,
        owner: &WorkerRecord,
        ticket: ClientTicket,
        lease: &'lease super::worker::WorkerLock,
    ) -> io::Result<Self> {
        #[cfg(windows)]
        {
            windows::start(db, owner, ticket, lease)
        }
        #[cfg(not(windows))]
        {
            let _ = (db, owner, ticket, lease);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows hook channel",
            ))
        }
    }

    pub(super) fn activity(&self) -> bool {
        #[cfg(windows)]
        {
            use std::sync::atomic::Ordering;
            self.busy.load(Ordering::Acquire) || self.touched.swap(false, Ordering::AcqRel)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

#[cfg(windows)]
impl Drop for Server<'_> {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::memory::{
        Scope, capture_runtime, capture_store::CaptureStore, events, lifecycle, worker,
    };
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use std::{
        cell::Cell,
        ffi::OsStr,
        fs::{self, File},
        io::{Read, Write},
        mem::{size_of, zeroed},
        os::windows::{ffi::OsStrExt, fs::MetadataExt, io::FromRawHandle},
        path::PathBuf,
        ptr::{null, null_mut},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, GENERIC_ALL,
            GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
        },
        Security::Cryptography::{
            BCRYPT_ALG_HANDLE, BCRYPT_ALG_HANDLE_HMAC_FLAG, BCRYPT_SHA256_ALGORITHM,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptCloseAlgorithmProvider, BCryptGenRandom,
            BCryptHash, BCryptOpenAlgorithmProvider,
        },
        Security::{
            ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, GetLengthSid,
            GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, SE_DACL_PROTECTED,
            SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorControl,
            SetSecurityDescriptorDacl, SetSecurityDescriptorOwner, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_SHARE_DELETE, FILE_SHARE_READ,
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, PIPE_ACCESS_DUPLEX,
            ReadFile, WriteFile,
        },
        System::{
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe,
                GetNamedPipeClientProcessId, PIPE_NOWAIT, PIPE_READMODE_BYTE,
                PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            },
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };

    const VERSION: u64 = 1;
    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    const DOMAIN: &[u8] = b"cdx-mem/hook-ipc/v1\0";
    const MAX_META: usize = 32 * 1024;
    const MAX_FRAME: usize = events::MAX_HOOK_BYTES + 1 + MAX_META + 4;
    const DEADLINE: Duration = Duration::from_secs(2);

    fn invalid() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, "Invalid local hook channel")
    }
    fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
        value.as_ref().encode_wide().chain(Some(0)).collect()
    }
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
    pub(in crate::memory) fn nonce<const N: usize>() -> io::Result<[u8; N]> {
        let mut value = [0; N];
        // SAFETY: the OS CSPRNG writes exactly the provided bounded byte array.
        if unsafe {
            BCryptGenRandom(
                null_mut(),
                value.as_mut_ptr(),
                N as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        } < 0
        {
            return Err(io::Error::other("Windows random source unavailable"));
        }
        Ok(value)
    }
    fn digest(secret: Option<&[u8]>, bytes: &[u8]) -> io::Result<[u8; 32]> {
        let mut algorithm: BCRYPT_ALG_HANDLE = null_mut();
        // SAFETY: algorithm is an output handle; SHA256/HMAC are stock Windows CNG algorithms.
        if unsafe {
            BCryptOpenAlgorithmProvider(
                &mut algorithm,
                BCRYPT_SHA256_ALGORITHM,
                null(),
                if secret.is_some() {
                    BCRYPT_ALG_HANDLE_HMAC_FLAG
                } else {
                    0
                },
            )
        } < 0
        {
            return Err(invalid());
        }
        let mut out = [0; 32];
        let key = secret.unwrap_or_default();
        // SAFETY: all input/output spans are valid and length checked by the frame/file bounds.
        let status = unsafe {
            BCryptHash(
                algorithm,
                secret.map_or(null(), |key| key.as_ptr()),
                key.len() as u32,
                bytes.as_ptr(),
                bytes.len() as u32,
                out.as_mut_ptr(),
                out.len() as u32,
            )
        };
        unsafe {
            BCryptCloseAlgorithmProvider(algorithm, 0);
        }
        if status < 0 { Err(invalid()) } else { Ok(out) }
    }
    struct Handle(HANDLE);
    // SAFETY: this exclusively owned kernel handle is moved to one server thread and closed once.
    unsafe impl Send for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    struct ManifestFile {
        path: PathBuf,
        instance: String,
    }
    impl Drop for ManifestFile {
        fn drop(&mut self) {
            // Server borrows the exclusive WorkerLock; a successor cannot publish
            // until this cleanup and the server thread join have both finished.
            if fs::symlink_metadata(&self.path).is_ok_and(|m| {
                m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            }) && File::open(&self.path)
                .ok()
                .and_then(|file| {
                    let mut bytes = Vec::new();
                    file.take(16385).read_to_end(&mut bytes).ok()?;
                    (bytes.len() <= 16384).then_some(bytes)
                })
                .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok())
                .is_some_and(|m| m.instance == self.instance)
            {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
    struct Busy<'a>(&'a AtomicBool);
    impl Drop for Busy<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    pub(in crate::memory) fn private_security<T>(
        create: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut token = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _token = Handle(token);
        let mut needed = 0;
        unsafe {
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(invalid());
        }
        let mut user = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                user.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sid = unsafe { (*(user.as_ptr().cast::<TOKEN_USER>())).User.Sid };
        let acl_size = size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>()
            + unsafe { GetLengthSid(sid) } as usize;
        let mut acl = vec![0usize; acl_size.div_ceil(size_of::<usize>())];
        let acl = acl.as_mut_ptr().cast::<ACL>();
        let mut descriptor: SECURITY_DESCRIPTOR = unsafe { zeroed() };
        // SAFETY: buffers are aligned and remain alive until the supplied creation call completes.
        if unsafe { InitializeAcl(acl, acl_size as u32, ACL_REVISION) } == 0
            || unsafe { AddAccessAllowedAce(acl, ACL_REVISION, GENERIC_ALL, sid) } == 0
            || unsafe {
                InitializeSecurityDescriptor(
                    (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                    SECURITY_DESCRIPTOR_REVISION,
                )
            } == 0
            || unsafe {
                SetSecurityDescriptorOwner(
                    (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                    sid,
                    0,
                )
            } == 0
            || unsafe {
                SetSecurityDescriptorDacl(
                    (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                    1,
                    acl,
                    0,
                )
            } == 0
            || unsafe {
                SetSecurityDescriptorControl(
                    (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                    SE_DACL_PROTECTED,
                    SE_DACL_PROTECTED,
                )
            } == 0
        {
            return Err(io::Error::last_os_error());
        }
        create(&SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: 0,
        })
    }
    fn pipe(name: &str) -> io::Result<Handle> {
        let name = wide(name);
        private_security(|security| {
            let handle = unsafe {
                CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    64 * 1024,
                    64 * 1024,
                    0,
                    security,
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                Ok(Handle(handle))
            }
        })
    }
    fn publish(path: &Path, bytes: &[u8], instance: &str) -> io::Result<()> {
        if bytes.len() > 16384 {
            return Err(invalid());
        }
        let temporary = path.with_extension(format!("hook-ipc-{instance}.tmp"));
        let name = wide(&temporary);
        let result = (|| {
            let handle = private_security(|security| {
                let handle = unsafe {
                    CreateFileW(
                        name.as_ptr(),
                        GENERIC_WRITE,
                        FILE_SHARE_READ | FILE_SHARE_DELETE,
                        security,
                        CREATE_NEW,
                        FILE_ATTRIBUTE_NORMAL,
                        null_mut(),
                    )
                };
                if handle == INVALID_HANDLE_VALUE {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(handle)
                }
            })?;
            // SAFETY: this function takes ownership of the newly created private file handle.
            let mut file = unsafe { File::from_raw_handle(handle) };
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            let destination = wide(path);
            if unsafe {
                MoveFileExW(
                    name.as_ptr(),
                    destination.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        let _ = fs::remove_file(temporary);
        result
    }
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    struct Options {
        capture: Option<String>,
        context: Option<String>,
        observer: Option<String>,
        trace: Option<String>,
    }
    impl Options {
        fn current() -> Self {
            Self {
                capture: super::super::env_var("CDX_MEM_CAPTURE").ok(),
                context: super::super::env_var("CDX_MEM_CONTEXT").ok(),
                observer: super::super::env_var("CDX_MEM_OBSERVER").ok(),
                trace: super::super::env_var("CDX_MEM_CAPTURE_TRACE").ok(),
            }
        }
    }
    #[derive(Serialize, Deserialize)]
    struct Manifest {
        version: u64,
        pipe: String,
        instance: String,
        secret: String,
        pid: u32,
        birth: String,
        runtime_sha256: String,
        db: String,
        home: String,
        options: Options,
    }
    fn canonical(path: &Path) -> io::Result<String> {
        let path = fs::canonicalize(path)?.to_string_lossy().into_owned();
        Ok(if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else {
            path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
        })
    }
    fn home() -> io::Result<String> {
        let home = std::env::var_os("CODEX_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE").map(|value| PathBuf::from(value).join(".codex"))
            })
            .ok_or_else(invalid)?;
        canonical(&home)
    }
    struct Channel<'a> {
        handle: &'a Handle,
        secret: &'a [u8],
        stop: &'a AtomicBool,
        deadline: Instant,
        draining: Cell<bool>,
    }
    impl Channel<'_> {
        fn check(&self) -> io::Result<()> {
            if self.stop.load(Ordering::Acquire) && !self.draining.get() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Worker channel stopping",
                ));
            }
            if Instant::now() >= self.deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Hook channel deadline",
                ));
            }
            Ok(())
        }
        fn read_exact(&self, bytes: &mut [u8]) -> io::Result<()> {
            let mut offset = 0;
            while offset < bytes.len() {
                self.check()?;
                let mut count = 0;
                let result = unsafe {
                    ReadFile(
                        self.handle.0,
                        bytes[offset..].as_mut_ptr(),
                        (bytes.len() - offset) as u32,
                        &mut count,
                        null_mut(),
                    )
                };
                if result != 0 && count > 0 {
                    offset += count as usize;
                } else if unsafe { GetLastError() } == ERROR_NO_DATA || result != 0 {
                    thread::sleep(Duration::from_millis(1));
                } else {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }
        fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
            let mut offset = 0;
            while offset < bytes.len() {
                self.check()?;
                let mut count = 0;
                let result = unsafe {
                    WriteFile(
                        self.handle.0,
                        bytes[offset..].as_ptr(),
                        (bytes.len() - offset) as u32,
                        &mut count,
                        null_mut(),
                    )
                };
                if result != 0 && count > 0 {
                    offset += count as usize;
                } else if result != 0 {
                    thread::sleep(Duration::from_millis(1));
                } else {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }
        fn mac(&self, payload: &[u8]) -> io::Result<[u8; 32]> {
            let mut bytes = Vec::with_capacity(DOMAIN.len() + 4 + payload.len());
            bytes.extend_from_slice(DOMAIN);
            bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            bytes.extend_from_slice(payload);
            digest(Some(self.secret), &bytes)
        }
        fn receive(&self) -> io::Result<(Value, Vec<u8>, [u8; 32])> {
            let mut size = [0; 4];
            self.read_exact(&mut size)?;
            let size = u32::from_le_bytes(size) as usize;
            if !(4..=MAX_FRAME).contains(&size) {
                return Err(invalid());
            }
            let mut payload = vec![0; size];
            self.read_exact(&mut payload)?;
            let mut actual = [0; 32];
            self.read_exact(&mut actual)?;
            // blake3::Hash equality provides the existing dependency's constant-time 32-byte comparison.
            if blake3::Hash::from(actual) != blake3::Hash::from(self.mac(&payload)?) {
                return Err(invalid());
            }
            let meta = u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize;
            if meta > MAX_META || meta > size - 4 {
                return Err(invalid());
            }
            let value = serde_json::from_slice(&payload[4..4 + meta]).map_err(|_| invalid())?;
            Ok((value, payload[4 + meta..].to_vec(), actual))
        }
        fn send(&self, meta: &Value, body: &[u8]) -> io::Result<[u8; 32]> {
            let meta = serde_json::to_vec(meta).map_err(|_| invalid())?;
            if meta.len() > MAX_META || meta.len() + body.len() + 4 > MAX_FRAME {
                return Err(invalid());
            }
            let mut payload = Vec::with_capacity(4 + meta.len() + body.len());
            payload.extend_from_slice(&(meta.len() as u32).to_le_bytes());
            payload.extend_from_slice(&meta);
            payload.extend_from_slice(body);
            let mac = self.mac(&payload)?;
            self.write_all(&(payload.len() as u32).to_le_bytes())?;
            self.write_all(&payload)?;
            self.write_all(&mac)?;
            Ok(mac)
        }
    }
    fn text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
        value[key].as_str().ok_or_else(invalid)
    }
    fn is_hex(value: &str, length: usize) -> bool {
        value.len() == length
            && value
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    }
    fn base(kind: &str, instance: &str, id: &str, client: &str, server: &str) -> Value {
        json!({"v":VERSION,"kind":kind,"instance":instance,"request_id":id,"client_nonce":client,"server_nonce":server})
    }
    fn validate(
        value: &Value,
        kind: &str,
        instance: &str,
        id: &str,
        client: &str,
        server: &str,
        extra: &[&str],
    ) -> io::Result<()> {
        let expected = base(kind, instance, id, client, server);
        let object = value.as_object().ok_or_else(invalid)?;
        if object.len() != 6 + extra.len()
            || expected
                .as_object()
                .unwrap()
                .iter()
                .any(|(key, v)| object.get(key) != Some(v))
            || extra.iter().any(|key| !object.contains_key(*key))
        {
            return Err(invalid());
        }
        Ok(())
    }
    fn same_owner(db: &Path, owner: &WorkerRecord) -> bool {
        lifecycle::owner_protocol(db, &owner.token)
            .ok()
            .flatten()
            .is_some_and(|(protocol, version)| {
                protocol == worker::WORKER_PROTOCOL_VERSION && version == env!("CARGO_PKG_VERSION")
            })
    }
    #[allow(clippy::too_many_arguments)]
    fn serve(
        handle: &Handle,
        manifest: &Manifest,
        secret: &[u8],
        db: &Path,
        owner: &WorkerRecord,
        ticket: &ClientTicket,
        stop: &AtomicBool,
        busy: &AtomicBool,
        touched: &AtomicBool,
    ) -> io::Result<()> {
        let channel = Channel {
            handle,
            secret,
            stop,
            deadline: Instant::now() + DEADLINE,
            draining: Cell::new(false),
        };
        let (hello, body, _) = channel.receive()?;
        if !body.is_empty() {
            return Err(invalid());
        }
        let id = text(&hello, "request_id")?;
        let client = text(&hello, "client_nonce")?;
        if !is_hex(id, 32) || !is_hex(client, 32) {
            return Err(invalid());
        }
        validate(
            &hello,
            "hello",
            &manifest.instance,
            id,
            client,
            "",
            &["client_pid", "scope", "home", "options"],
        )?;
        let mut client_pid = 0;
        if unsafe { GetNamedPipeClientProcessId(handle.0, &mut client_pid) } == 0
            || hello["client_pid"].as_u64() != Some(client_pid as u64)
        {
            return Err(invalid());
        }
        let client_birth = worker::process_birth(client_pid).ok_or_else(invalid)?;
        let server = hex(&nonce::<16>()?);
        let mut ready = base("ready", &manifest.instance, id, client, &server);
        ready["pid"] = json!(manifest.pid);
        ready["birth"] = json!(manifest.birth);
        ready["runtime_sha256"] = json!(manifest.runtime_sha256);
        let options: Options =
            serde_json::from_value(hello["options"].clone()).map_err(|_| invalid())?;
        let capture = CaptureStore::open_for_hook(db).map_err(|_| invalid())?;
        if options != manifest.options
            || text(&hello, "home")? != manifest.home
            || !capture.worker_allowed(Some(&owner.token)).unwrap_or(false)
        {
            ready["kind"] = json!("unavailable");
            channel.send(&ready, &[])?;
            return Ok(());
        }
        let scope = Scope::resolve(Path::new(text(&hello, "scope")?)).map_err(|_| invalid())?;
        // The caller has the same local-user authority as the CLI. Its trusted
        // original cwd is resolved independently and still checked against event.cwd.
        // An authenticated READY reserves the worker while the caller reads its
        // bounded stdin. Stop closes admission but drains this accepted exchange
        // within the existing deadline; maintenance still fences every DB TX.
        busy.store(true, Ordering::Release);
        touched.store(true, Ordering::Release);
        let _busy = Busy(busy);
        channel.draining.set(true);
        channel.send(&ready, &[])?;
        let (request, event, _) = channel.receive()?;
        let bootstrap = request["kind"] == "bootstrap";
        validate(
            &request,
            if bootstrap { "bootstrap" } else { "hook" },
            &manifest.instance,
            id,
            client,
            &server,
            &[],
        )?;
        if event.len() > events::MAX_HOOK_BYTES + 1 {
            return Err(invalid());
        }
        let mut emitted = false;
        let result = if bootstrap {
            // The MCP primary owns capture. Keep the CLI's policy, actor and scope checks.
            if !same_owner(db, owner) || worker::process_birth(client_pid) != Some(client_birth) {
                return Err(invalid());
            }
            capture_runtime::hook_bootstrap(db, &scope, &event).map(|_| ())
        } else {
            let value: Value =
                serde_json::from_slice(event.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&event))
                    .unwrap_or(Value::Null);
            capture_runtime::hook_with_store_ack(
                db,
                &scope,
                &event,
                capture_runtime::HookSource::Command,
                Some(ticket),
                Some(capture),
                |context| {
                    if !same_owner(db, owner)
                        || worker::process_birth(client_pid) != Some(client_birth)
                    {
                        return Err(invalid());
                    }
                    let mut response =
                        serde_json::to_vec(&capture_runtime::hook_output(&value, context))
                            .map_err(io::Error::other)?;
                    response.push(b'\n');
                    emitted = true;
                    let mac = channel.send(
                        &base("output", &manifest.instance, id, client, &server),
                        &response,
                    )?;
                    let (ack, body, _) = channel.receive()?;
                    validate(
                        &ack,
                        "ack",
                        &manifest.instance,
                        id,
                        client,
                        &server,
                        &["output_mac"],
                    )?;
                    if !body.is_empty()
                        || text(&ack, "output_mac")? != hex(&mac)
                        || !same_owner(db, owner)
                        || worker::process_birth(client_pid) != Some(client_birth)
                    {
                        return Err(invalid());
                    }
                    Ok(())
                },
            )
        };
        (|| {
            if !emitted {
                let mac = channel.send(
                    &base("output", &manifest.instance, id, client, &server),
                    b"{}\n",
                )?;
                let (ack, body, _) = channel.receive()?;
                validate(
                    &ack,
                    "ack",
                    &manifest.instance,
                    id,
                    client,
                    &server,
                    &["output_mac"],
                )?;
                if !body.is_empty() || text(&ack, "output_mac")? != hex(&mac) {
                    return Err(invalid());
                }
            }
            let mut done = base("done", &manifest.instance, id, client, &server);
            done["ok"] = json!(result.is_ok() && same_owner(db, owner));
            channel.send(&done, &[])?;
            let (finish, body, _) = channel.receive()?;
            validate(
                &finish,
                "finish",
                &manifest.instance,
                id,
                client,
                &server,
                &[],
            )?;
            if !body.is_empty() {
                return Err(invalid());
            }
            Ok(())
        })()
    }
    pub(super) fn start<'lease>(
        db: &Path,
        owner: &WorkerRecord,
        ticket: ClientTicket,
        _lease: &'lease worker::WorkerLock,
    ) -> io::Result<Server<'lease>> {
        let ticket = ticket.for_worker(owner);
        let db = fs::canonicalize(db)?;
        let path = db.with_extension("hook-ipc.json");
        let instance = hex(&nonce::<16>()?);
        let secret = nonce::<32>()?;
        let manifest = Manifest {
            version: VERSION,
            pipe: format!(r"\\.\pipe\cdx-mem-hook-v1-{instance}"),
            instance: instance.clone(),
            secret: hex(&secret),
            pid: owner.pid,
            birth: owner.birth.to_string(),
            runtime_sha256: hex(&digest(None, &fs::read(std::env::current_exe()?)?)?),
            db: canonical(&db)?,
            home: home()?,
            options: Options::current(),
        };
        let first = pipe(&manifest.pipe)?;
        publish(
            &path,
            &serde_json::to_vec(&manifest).map_err(io::Error::other)?,
            &instance,
        )?;
        let manifest_file = ManifestFile { path, instance };
        let stop = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let touched = Arc::new(AtomicBool::new(false));
        let control = (stop.clone(), busy.clone(), touched.clone());
        let owner = owner.clone();
        let thread = thread::Builder::new()
            .name("cdx-mem-hook".into())
            .spawn(move || {
                let _manifest_file = manifest_file;
                let handle = first;
                while !control.0.load(Ordering::Acquire) {
                    let connected = loop {
                        if control.0.load(Ordering::Acquire) {
                            break false;
                        }
                        let ok = unsafe { ConnectNamedPipe(handle.0, null_mut()) };
                        let error = unsafe { GetLastError() };
                        if ok != 0 || error == ERROR_PIPE_CONNECTED {
                            break true;
                        }
                        if error != ERROR_PIPE_LISTENING {
                            break false;
                        }
                        thread::sleep(Duration::from_millis(1));
                    };
                    if connected {
                        let _ = serve(
                            &handle, &manifest, &secret, &db, &owner, &ticket, &control.0,
                            &control.1, &control.2,
                        );
                    }
                    // DONE has a bounded final receipt before disconnect, so no
                    // unread completion is discarded. Keep the first pipe instance
                    // continuously owned even if the client closes a little later.
                    unsafe {
                        DisconnectNamedPipe(handle.0);
                    }
                }
            })?;
        Ok(Server {
            stop,
            busy,
            touched,
            thread: Some(thread),
            _lease: std::marker::PhantomData,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn stock_sha256_uses_null_secret_for_an_unkeyed_hash() {
            assert_eq!(
                hex(&digest(None, b"abc").unwrap()),
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
        }
        #[test]
        fn stock_hmac_sha256_matches_rfc4231_vector() {
            assert_eq!(
                hex(&digest(Some(&[0x0b; 20]), b"Hi There").unwrap()),
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
            );
        }
        #[test]
        fn frame_binding_rejects_replayed_challenge_and_extra_fields() {
            let mut value = base("hook", "instance", "id", "client", "server");
            assert!(validate(&value, "hook", "instance", "id", "client", "server", &[]).is_ok());
            assert!(validate(&value, "hook", "instance", "id", "client", "other", &[]).is_err());
            value["other"] = json!(true);
            assert!(validate(&value, "hook", "instance", "id", "client", "server", &[]).is_err());
        }
    }
}
