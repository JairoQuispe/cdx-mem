//! Windows MCP workers inherit the host Job unless the user opts into Task Scheduler.
//!
//! Both launch modes pin the existing database, executable and activation.
//! Only scheduled launches write private, single-use tickets.
use super::{Scope, lifecycle, worker};
use rusqlite::Connection;
use std::path::Path;
#[cfg(windows)]
pub(crate) use windows::child_run;

pub(super) fn ensure(db: &Path, scope: &Scope, conn: &Connection) -> worker::Result<bool> {
    #[cfg(windows)]
    {
        windows::ensure(db, scope, conn)
    }
    #[cfg(not(windows))]
    {
        let _ = (db, scope, conn);
        Err(worker::WorkerError::LaunchFailed)
    }
}

pub(crate) fn scheduled_run(db: &Path, input: &Path) -> worker::Result<worker::WorkerStatus> {
    #[cfg(windows)]
    {
        // This action is an explicitly background process. Detaching its own
        // console neither changes nor escapes any Windows Job membership.
        unsafe {
            windows_sys::Win32::System::Console::FreeConsole();
        }
        windows::scheduled_run(db, input)
    }
    #[cfg(not(windows))]
    {
        let _ = (db, input);
        Err(worker::WorkerError::LaunchFailed)
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use serde::{Deserialize, Serialize};
    use std::os::windows::process::CommandExt;
    use std::{
        collections::BTreeMap,
        ffi::OsStr,
        fs::{self, File, OpenOptions},
        io::{self, Read, Write},
        mem::{size_of, zeroed},
        os::windows::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::{AsRawHandle, FromRawHandle},
        },
        path::PathBuf,
        process::{Command, Stdio},
        ptr::null_mut,
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, FileIdInfo, GetFileInformationByHandleEx,
        },
        System::Threading::{CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken},
    };

    const LIMIT: usize = 64 * 1024;
    const PREFIX: &str = "cdx-mem-worker-";
    // Names are deliberately enumerated, never copied by prefix. Values are
    // effective new/legacy values; None differs from an explicitly empty value.
    const ENV: &[&str] = &[
        "CODEX_HOME",
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "TEMP",
        "TMP",
        "PATH",
        "CDX_MEM_CAPTURE",
        "CDX_MEM_CONTEXT",
        "CDX_MEM_OBSERVER",
        "CDX_MEM_CAPTURE_TRACE",
        "CDX_MEM_CODEX_EXE",
        "CDX_MEM_OBSERVER_RUNTIME",
        "CDX_MEM_OBSERVER_CERTIFICATE",
        "CDX_MEM_OBSERVER_TEST_ENDPOINT",
        "CDX_MEM_PROVIDER_DEBUG_DIR",
        "CDX_MEM_WORKER_TEST_IDLE_MS",
        "CDX_MEM_WORKER_TEST_BARRIER",
        "CDX_MEM_WORKER_TEST_PAUSE_AFTER_CLAIM_MS",
        "CDX_MEM_CODEBASE_TEST_BARRIER",
        "CDX_MEM_CODEBASE_TEST_PAUSE_AFTER_BATCH_MS",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "NODE_EXTRA_CA_CERTS",
        "REQUESTS_CA_BUNDLE",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_ALLOW_PROTOCOL",
        "GIT_TERMINAL_PROMPT",
    ];

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Identity {
        volume: u64,
        id: [u8; 16],
    }
    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Ticket {
        protocol: u32,
        nonce: String,
        runtime_version: String,
        database: PathBuf,
        database_id: Identity,
        executable: PathBuf,
        executable_id: Identity,
        executable_digest: [u8; 32],
        scope: PathBuf,
        directory: PathBuf,
        fence: lifecycle::WorkerLaunchFence,
        environment: BTreeMap<String, Option<String>>,
    }
    fn fail() -> worker::WorkerError {
        worker::WorkerError::LaunchFailed
    }
    fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
        value.as_ref().encode_wide().chain(Some(0)).collect()
    }
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
    fn open_existing(path: &Path, shares: u32) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(shares)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || !file.metadata()?.is_file()
        {
            return Err(io::Error::other("Invalid launch file"));
        }
        Ok(file)
    }
    fn identity(file: &File) -> io::Result<Identity> {
        let mut info: FILE_ID_INFO = unsafe { zeroed() };
        // SAFETY: live file handle and correctly sized, writable output.
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Identity {
            volume: info.VolumeSerialNumber,
            id: info.FileId.Identifier,
        })
    }
    fn executable_digest(file: &mut File) -> io::Result<[u8; 32]> {
        let mut hash = blake3::Hasher::new();
        hash.update_reader(file)?;
        Ok(*hash.finalize().as_bytes())
    }
    fn private_ticket(file: &File) -> io::Result<()> {
        use windows_sys::Win32::Security::{
            ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
            GetKernelObjectSecurity, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
            GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED,
        };
        let invalid = || io::Error::other("Worker launch ticket is not private to this user");
        let mut needed = 0;
        let information = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                information,
                null_mut(),
                0,
                &mut needed,
            );
        }
        if needed == 0 || needed > 64 * 1024 {
            return Err(invalid());
        }
        let mut buffer = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        let descriptor = buffer.as_mut_ptr().cast();
        let (mut owner, mut acl, mut defaulted, mut present) = (null_mut(), null_mut(), 0, 0);
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: both descriptors and all SID/ACE pointers remain owned and
        // alive within this call; the file handle denies write and deletion.
        if unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                information,
                descriptor,
                needed,
                &mut needed,
            )
        } == 0
            || unsafe { GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) } == 0
            || unsafe {
                GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted)
            } == 0
            || unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0
            || owner.is_null()
            || present == 0
            || acl.is_null()
            || control & SE_DACL_PROTECTED == 0
            || unsafe { (*acl).AceCount } != 1
        {
            return Err(invalid());
        }
        let mut actual = null_mut();
        if unsafe { GetAce(acl, 0, &mut actual) } == 0 {
            return Err(invalid());
        }
        let actual = actual.cast::<ACCESS_ALLOWED_ACE>();
        if unsafe { (*actual).Header.AceType } != 0 || unsafe { (*actual).Header.AceFlags } != 0 {
            return Err(invalid());
        }
        super::super::worker_ipc::private_security(|expected| {
            let (mut expected_acl, mut expected_present, mut expected_defaulted) =
                (null_mut(), 0, 0);
            let mut expected_ace = null_mut();
            if unsafe {
                GetSecurityDescriptorDacl(
                    expected.lpSecurityDescriptor,
                    &mut expected_present,
                    &mut expected_acl,
                    &mut expected_defaulted,
                )
            } == 0
                || expected_present == 0
                || expected_acl.is_null()
                || unsafe { GetAce(expected_acl, 0, &mut expected_ace) } == 0
            {
                return Err(invalid());
            }
            let expected_sid =
                unsafe { &(*(expected_ace.cast::<ACCESS_ALLOWED_ACE>())).SidStart as *const u32 }
                    .cast_mut()
                    .cast();
            let actual_sid = unsafe { &(*actual).SidStart as *const u32 }
                .cast_mut()
                .cast();
            if unsafe { EqualSid(owner, expected_sid) } == 0
                || unsafe { EqualSid(actual_sid, expected_sid) } == 0
            {
                return Err(invalid());
            }
            Ok(())
        })
    }

    fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > LIMIT {
            return Err(io::Error::other("Launch ticket exceeds limit"));
        }
        let name = wide(path);
        super::super::worker_ipc::private_security(|security| {
            // SAFETY: the name and descriptor live through CreateFileW. CREATE_NEW
            // never follows/replaces an existing ticket and the handle is not inherited.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_WRITE,
                    FILE_SHARE_READ,
                    security,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut file = unsafe { File::from_raw_handle(handle) };
            file.write_all(bytes)?;
            file.sync_all()
        })
    }
    fn user_sid() -> io::Result<String> {
        let mut token = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            let mut needed = 0;
            unsafe {
                GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
            }
            let mut data = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
            if needed == 0
                || unsafe {
                    GetTokenInformation(
                        token,
                        TokenUser,
                        data.as_mut_ptr().cast(),
                        needed,
                        &mut needed,
                    )
                } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let sid = unsafe { (*(data.as_ptr().cast::<TOKEN_USER>())).User.Sid }.cast::<u8>();
            // TOKEN_USER owns a valid Windows SID for this process. Formatting
            // its standard binary representation introduces no identity lookup.
            let revision = unsafe { *sid };
            let count = unsafe { *sid.add(1) } as usize;
            if count > 15 {
                return Err(io::Error::other("Invalid current user SID"));
            }
            let mut authority = 0u64;
            for i in 2..8 {
                authority = (authority << 8) | u64::from(unsafe { *sid.add(i) });
            }
            let mut value = format!("S-{revision}-{authority}");
            for i in 0..count {
                let part = unsafe { std::ptr::read_unaligned(sid.add(8 + i * 4).cast::<u32>()) };
                value.push_str(&format!("-{part}"));
            }
            Ok(value)
        })();
        unsafe {
            CloseHandle(token);
        }
        result
    }
    fn xml(value: &str) -> String {
        value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }
    // Windows argv quoting for fixed arguments, not a shell command line.
    fn quote(value: &OsStr) -> io::Result<String> {
        let value = value
            .to_str()
            .ok_or_else(|| io::Error::other("Non Unicode launch path"))?;
        if value.contains(['\0', '\r', '\n']) {
            return Err(io::Error::other("Invalid launch path"));
        }
        let mut out = String::from("\"");
        let mut slashes = 0;
        for ch in value.chars() {
            if ch == '\\' {
                slashes += 1;
                continue;
            }
            if ch == '"' {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
            } else {
                out.push_str(&"\\".repeat(slashes));
            }
            slashes = 0;
            out.push(ch);
        }
        out.push_str(&"\\".repeat(slashes * 2));
        out.push('"');
        Ok(out)
    }
    fn arguments(ticket: &Ticket, path: &Path) -> io::Result<String> {
        Ok(format!(
            "--db {} worker scheduled-run --input {}",
            quote(ticket.database.as_os_str())?,
            quote(path.as_os_str())?
        ))
    }
    fn task_xml(ticket: &Ticket, input: &Path) -> io::Result<String> {
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<Triggers/><Principals><Principal id="User"><UserId>{}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><AllowHardTerminate>false</AllowHardTerminate><StartWhenAvailable>false</StartWhenAvailable><RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable><AllowStartOnDemand>true</AllowStartOnDemand><Enabled>true</Enabled><Hidden>false</Hidden><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>7</Priority></Settings>
<Actions Context="User"><Exec><Command>{}</Command><Arguments>{}</Arguments><WorkingDirectory>{}</WorkingDirectory></Exec></Actions></Task>"#,
            xml(&user_sid()?),
            xml(ticket
                .executable
                .to_str()
                .ok_or_else(|| io::Error::other("Invalid executable"))?),
            xml(&arguments(ticket, input)?),
            xml(ticket
                .directory
                .to_str()
                .ok_or_else(|| io::Error::other("Invalid scope"))?)
        ))
    }
    fn scheduler(args: &[&OsStr], deadline: Instant) -> io::Result<std::process::Output> {
        // Resolve the OS utility from the trusted executable's OS directory,
        // never PATH and never a shell. Windows installs this path in SystemRoot.
        let root = std::env::var_os("SystemRoot")
            .ok_or_else(|| io::Error::other("No Windows directory"))?;
        let mut child = Command::new(PathBuf::from(root).join("System32/schtasks.exe"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Missing scheduler output"))?;
        let reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout.take(128 * 1024 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > 128 * 1024 {
                return Err(io::Error::other("Scheduler response exceeds limit"));
            }
            Ok(bytes)
        });
        let mut timed_out = false;
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let status = child.wait()?;
        let stdout = reader
            .join()
            .map_err(|_| io::Error::other("Scheduler output reader failed"))??;
        if timed_out {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Task Scheduler deadline",
            ));
        }
        Ok(std::process::Output {
            status,
            stdout,
            stderr: Vec::new(),
        })
    }
    fn task_name(nonce: &str) -> io::Result<String> {
        if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other("Invalid worker launch nonce"));
        }
        Ok(format!("{PREFIX}{nonce}"))
    }
    fn decode_output(bytes: &[u8]) -> String {
        if bytes.starts_with(&[255, 254]) || bytes.get(1) == Some(&0) {
            String::from_utf16_lossy(
                &bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|v| u16::from_le_bytes([v[0], v[1]]))
                    .collect::<Vec<_>>(),
            )
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }
    fn delete_owned(ticket: &Ticket, input: &Path) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_millis(1200);
        delete_owned_until(ticket, input, deadline)
    }
    fn delete_owned_until(ticket: &Ticket, input: &Path, deadline: Instant) -> io::Result<()> {
        let name = task_name(&ticket.nonce)?;
        let output = scheduler(
            &[
                OsStr::new("/Query"),
                OsStr::new("/TN"),
                OsStr::new(&name),
                OsStr::new("/XML"),
            ],
            deadline,
        )?;
        if !output.status.success() {
            return Err(io::Error::other("Worker task identity unavailable"));
        }
        let actual = decode_output(&output.stdout);
        // Only delete this nonce's fixed action; never clean by a name prefix.
        if !owned_definition(&actual, ticket, input)? {
            return Err(io::Error::other("Worker task identity changed"));
        }
        let output = scheduler(
            &[
                OsStr::new("/Delete"),
                OsStr::new("/TN"),
                OsStr::new(&name),
                OsStr::new("/F"),
            ],
            deadline,
        )?;
        if !output.status.success() {
            return Err(io::Error::other("Worker task removal failed"));
        }
        Ok(())
    }
    fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
        let start = format!("<{name}>");
        let end = format!("</{name}>");
        if text.matches(&start).count() != 1 || text.matches(&end).count() != 1 {
            return None;
        }
        text.split_once(&start)?
            .1
            .split_once(&end)
            .map(|pair| pair.0)
    }
    fn unxml(text: &str) -> String {
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    }
    fn owned_definition(actual: &str, ticket: &Ticket, input: &Path) -> io::Result<bool> {
        let compact: String = actual.chars().filter(|ch| !ch.is_whitespace()).collect();
        let empty_triggers =
            compact.contains("<Triggers/>") || compact.contains("<Triggers></Triggers>");
        Ok(actual.matches("<Exec>").count() == 1
            && actual.matches("<Actions ").count() == 1
            && !["<ComHandler", "<SendEmail", "<ShowMessage"]
                .iter()
                .any(|kind| actual.contains(kind))
            && empty_triggers
            && compact.matches("<Triggers").count() == 1
            && tag(actual, "UserId").is_some_and(|v| v == user_sid().unwrap_or_default())
            && tag(actual, "LogonType") == Some("InteractiveToken")
            && (tag(actual, "RunLevel") == Some("LeastPrivilege") || !actual.contains("<RunLevel"))
            && tag(actual, "ExecutionTimeLimit") == Some("PT0S")
            && tag(actual, "Command")
                .is_some_and(|v| unxml(v) == ticket.executable.to_string_lossy())
            && tag(actual, "WorkingDirectory")
                .is_some_and(|v| unxml(v) == ticket.directory.to_string_lossy())
            && tag(actual, "Arguments")
                .is_some_and(|v| unxml(v) == arguments(ticket, input).unwrap_or_default()))
    }
    fn environment() -> io::Result<BTreeMap<String, Option<String>>> {
        ENV.iter()
            .map(|name| {
                let value = super::super::env_var_os(name)
                    .map(|v| {
                        v.into_string()
                            .map_err(|_| io::Error::other("Non Unicode worker environment"))
                    })
                    .transpose()?;
                Ok(((*name).to_owned(), value))
            })
            .collect()
    }
    fn apply_environment(env: &BTreeMap<String, Option<String>>) -> io::Result<()> {
        if env.len() != ENV.len() || ENV.iter().any(|k| !env.contains_key(*k)) {
            return Err(io::Error::other("Invalid worker environment keys"));
        }
        // This entry point runs before any threads or stores. Inherited legacy
        // aliases must not supply a value recorded as absent in the caller.
        for name in ENV {
            unsafe {
                std::env::remove_var(name);
                if let Some(suffix) = name.strip_prefix("CDX_MEM_") {
                    std::env::remove_var(format!("CODEX_MEMORY_{suffix}"));
                }
                if let Some(value) = &env[*name] {
                    std::env::set_var(name, value);
                }
            }
        }
        unsafe {
            std::env::set_var("CDX_MEM_WORKER_BACKGROUND", "1");
        }
        Ok(())
    }
    fn cleanup_rejected(db: &Path, input: &Path) {
        // Even malformed JSON can identify only the exact nonce/action passed
        // to this entry point. No database is opened or created for cleanup.
        let Some(name) = input.file_name().and_then(OsStr::to_str) else {
            return;
        };
        let Some((_, suffix)) = name.rsplit_once(".hook-ipc.worker-host-") else {
            return;
        };
        let Some(nonce) = suffix.strip_suffix(".json") else {
            return;
        };
        if task_name(nonce).is_err()
            || db.with_extension(format!("hook-ipc.worker-host-{nonce}.json")) != input
        {
            return;
        }
        let Ok(executable) = std::env::current_exe().and_then(|p| p.canonicalize()) else {
            return;
        };
        let Ok(directory) = std::env::current_dir().and_then(|p| p.canonicalize()) else {
            return;
        };
        let ticket = Ticket {
            protocol: 1,
            nonce: nonce.into(),
            runtime_version: String::new(),
            database: db.to_owned(),
            database_id: Identity {
                volume: 0,
                id: [0; 16],
            },
            executable,
            executable_id: Identity {
                volume: 0,
                id: [0; 16],
            },
            executable_digest: [0; 32],
            scope: PathBuf::new(),
            directory,
            fence: lifecycle::WorkerLaunchFence {
                generation: 0,
                project_id: String::new(),
                project_generation: 0,
            },
            environment: BTreeMap::new(),
        };
        if delete_owned(&ticket, input).is_ok() {
            let _ = fs::remove_file(input);
        }
    }

    // A failed/obsolete orphan is retained for explicit recovery, never used
    // as authority to run anything and never allowed to disable a new launch.
    fn recover_pending(db: &Path, deadline: Instant) -> io::Result<bool> {
        let parent = db
            .parent()
            .ok_or_else(|| io::Error::other("Invalid worker database"))?;
        let stem = db
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| io::Error::other("Invalid worker database"))?;
        let prefix = format!("{stem}.hook-ipc.worker-host-");
        let (mut examined, mut entries, mut pending) = (0, 0, false);
        for entry in fs::read_dir(parent)?.take(128) {
            entries += 1;
            let entry = match entry {
                Ok(value) => value,
                Err(_) => {
                    pending = true;
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with(&prefix) || !name.ends_with(".json") {
                continue;
            }
            if Instant::now() >= deadline {
                pending = true;
                break;
            }
            let input = entry.path();
            let recovered = (|| -> io::Result<()> {
                let mut file = open_existing(&input, FILE_SHARE_READ)?;
                if file.metadata()?.created()?.elapsed().unwrap_or_default()
                    < Duration::from_secs(30)
                {
                    return Ok(());
                }
                examined += 1;
                if examined > 4 {
                    return Err(io::Error::other("Worker recovery bound"));
                }
                private_ticket(&file)?;
                let mut bytes = Vec::new();
                Read::by_ref(&mut file)
                    .take((LIMIT + 1) as u64)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > LIMIT {
                    return Err(io::Error::other("Invalid pending worker ticket"));
                }
                let ticket: Ticket = serde_json::from_slice(&bytes)?;
                task_name(&ticket.nonce)?;
                if ticket.protocol != 1
                    || ticket.database != db
                    || input
                        != db.with_extension(format!("hook-ipc.worker-host-{}.json", ticket.nonce))
                {
                    return Err(io::Error::other("Pending worker ticket identity changed"));
                }
                // Cleanup never executes this action. A removed old runtime
                // does not prevent deleting its authenticated exact task.
                delete_owned_until(&ticket, &input, deadline)?;
                drop(file);
                fs::remove_file(&input)
            })();
            pending |= recovered.is_err();
            if examined > 4 {
                break;
            }
        }
        Ok(pending || entries == 128)
    }
    fn no_task_expansion(path: &Path) -> io::Result<()> {
        // ExecAction expands environment references using the scheduler's
        // environment. A literal percent path cannot be represented faithfully.
        if path
            .as_os_str()
            .encode_wide()
            .any(|ch| ch == u16::from(b'%'))
        {
            return Err(io::Error::other(
                "Worker task paths cannot contain environment expansion",
            ));
        }
        Ok(())
    }

    fn child_command(mut ticket: Ticket) -> io::Result<Command> {
        let mut command = Command::new(&ticket.executable);
        // Keep proxy URLs and other environment values out of the command line.
        command.env_clear();
        for (name, value) in std::mem::take(&mut ticket.environment) {
            if let Some(value) = value {
                command.env(name, value);
            }
        }
        for name in [
            "SYSTEMROOT",
            "WINDIR",
            "SYSTEMDRIVE",
            "COMSPEC",
            "PATHEXT",
            "PROCESSOR_ARCHITECTURE",
            "HOMEDRIVE",
            "HOMEPATH",
            "USERNAME",
            "USERDOMAIN",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .arg("--db")
            .arg(&ticket.database)
            .args(["worker", "child-run", "--launch"])
            .arg(serde_json::to_string(&ticket)?)
            .env("CDX_MEM_WORKER_BACKGROUND", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .inherit_handles(false);
        Ok(command)
    }

    pub(super) fn ensure(db: &Path, scope: &Scope, conn: &Connection) -> worker::Result<bool> {
        let control = conn
            .query_row(
                "SELECT enabled,stop_requested FROM capture_worker_control WHERE id=1",
                [],
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
            )
            .map_err(super::super::model::MemoryError::from)?;
        if !control.0 || control.1 || worker::WorkerLock::is_held(db)? {
            return Ok(false);
        }
        let fence = lifecycle::worker_launch_fence_on(conn, scope)?;
        let result = (|| -> io::Result<bool> {
            let deadline = Instant::now() + Duration::from_millis(1200);
            let database = db.canonicalize()?;
            let executable = std::env::current_exe()?.canonicalize()?;
            let directory = std::env::current_dir()?.canonicalize()?;
            let db_file = open_existing(&database, FILE_SHARE_READ | FILE_SHARE_WRITE)?;
            let mut exe_file = open_existing(&executable, FILE_SHARE_READ)?;
            let mut ticket = Ticket {
                protocol: 1,
                nonce: String::new(),
                runtime_version: env!("CARGO_PKG_VERSION").to_owned(),
                database,
                database_id: identity(&db_file)?,
                executable,
                executable_id: identity(&exe_file)?,
                executable_digest: executable_digest(&mut exe_file)?,
                scope: scope.root().to_owned(),
                directory,
                fence,
                environment: environment()?,
            };
            if std::env::var("CDX_MEM_WORKER_HOST").as_deref() != Ok("scheduled") {
                drop(child_command(ticket)?.spawn()?);
                return Ok(true);
            }
            no_task_expansion(&ticket.database)?;
            no_task_expansion(&ticket.executable)?;
            no_task_expansion(&ticket.directory)?;
            let recovery_started = Instant::now();
            let pending = recover_pending(
                &ticket.database,
                (recovery_started + Duration::from_millis(250)).min(deadline),
            )
            .unwrap_or(true);
            if pending {
                super::super::capture_runtime::diagnostic(
                    &ticket.database,
                    "worker_host_cleanup_pending",
                    recovery_started.elapsed().as_secs_f64() * 1000.0,
                    "mcp",
                );
            }
            ticket.nonce = hex(&super::super::worker_ipc::nonce::<16>()?);
            let input = ticket
                .database
                .with_extension(format!("hook-ipc.worker-host-{}.json", ticket.nonce));
            let definition = input.with_extension("xml");
            let mut created = false;
            let launched = (|| {
                write_private(&input, &serde_json::to_vec(&ticket)?)?;
                let text = task_xml(&ticket, &input)?;
                let bytes: Vec<u8> = std::iter::once(0xfeffu16)
                    .chain(text.encode_utf16())
                    .flat_map(u16::to_le_bytes)
                    .collect();
                write_private(&definition, &bytes)?;
                let name = task_name(&ticket.nonce)?;
                // A timeout can follow successful registration. The error
                // path still verifies this exact action before removal.
                created = true;
                let create = scheduler(
                    &[
                        OsStr::new("/Create"),
                        OsStr::new("/TN"),
                        OsStr::new(&name),
                        OsStr::new("/XML"),
                        definition.as_os_str(),
                    ],
                    deadline,
                )?;
                if !create.status.success() {
                    return Err(io::Error::other("Worker task registration failed"));
                }
                let run = scheduler(
                    &[OsStr::new("/Run"), OsStr::new("/TN"), OsStr::new(&name)],
                    deadline,
                )?;
                if !run.status.success() {
                    return Err(io::Error::other("Worker task launch failed"));
                }
                Ok(true)
            })();
            let _ = fs::remove_file(&definition);
            if launched.is_err() && (!created || delete_owned(&ticket, &input).is_ok()) {
                let _ = fs::remove_file(&input);
            }
            launched
        })();
        result.map_err(|_| fail())
    }

    fn validate_origin(ticket: &Ticket) -> io::Result<()> {
        if ticket.protocol != 1
            || ticket.runtime_version != env!("CARGO_PKG_VERSION")
            || std::env::current_exe()?.canonicalize()? != ticket.executable
            || std::env::current_dir()?.canonicalize()? != ticket.directory
        {
            return Err(io::Error::other("Worker launch identity changed"));
        }
        Ok(())
    }

    fn pin_launch(db: &Path, ticket: &Ticket) -> worker::Result<(File, File)> {
        let database = open_existing(&ticket.database, FILE_SHARE_READ | FILE_SHARE_WRITE)
            .map_err(|_| fail())?;
        let mut executable = open_existing(&ticket.executable, FILE_SHARE_READ | FILE_SHARE_DELETE)
            .map_err(|_| fail())?;
        if db.canonicalize().map_err(|_| fail())? != ticket.database
            || identity(&database).map_err(|_| fail())? != ticket.database_id
            || identity(&executable).map_err(|_| fail())? != ticket.executable_id
            || executable_digest(&mut executable).map_err(|_| fail())? != ticket.executable_digest
            || Scope::resolve(&ticket.scope)?.id() != ticket.fence.project_id
        {
            return Err(fail());
        }
        let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(super::super::model::MemoryError::from)?;
        if !lifecycle::worker_launch_allowed_on(&conn, &ticket.fence)? {
            return Err(super::super::model::MemoryError::Conflict.into());
        }
        Ok((database, executable))
    }

    pub(crate) fn child_run(db: &Path, launch: &str) -> worker::Result<worker::WorkerStatus> {
        let ticket: Ticket = serde_json::from_str(launch).map_err(|_| fail())?;
        if !ticket.nonce.is_empty() || !ticket.environment.is_empty() {
            return Err(fail());
        }
        validate_origin(&ticket).map_err(|_| fail())?;
        let _pins = pin_launch(db, &ticket)?;
        worker::run_for_launch(db, &ticket.fence)
    }

    pub(super) fn scheduled_run(db: &Path, input: &Path) -> worker::Result<worker::WorkerStatus> {
        let validation = (|| -> io::Result<(Ticket, File)> {
            let mut file = open_existing(input, FILE_SHARE_READ)?;
            private_ticket(&file)?;
            let mut bytes = Vec::new();
            Read::by_ref(&mut file)
                .take((LIMIT + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > LIMIT {
                return Err(io::Error::other("Launch ticket exceeds limit"));
            }
            let ticket: Ticket = serde_json::from_slice(&bytes)?;
            task_name(&ticket.nonce)?;
            validate_origin(&ticket)?;
            if input
                != ticket
                    .database
                    .with_extension(format!("hook-ipc.worker-host-{}.json", ticket.nonce))
            {
                return Err(io::Error::other("Worker launch identity changed"));
            }
            Ok((ticket, file))
        })();
        let (ticket, file) = match validation {
            Ok(value) => value,
            Err(_) => {
                cleanup_rejected(db, input);
                return Err(fail());
            }
        };
        let mut definition_removed = false;
        let result = (|| {
            // Delete our verified action even if a purge or database replacement
            // made this delayed launch stale. Deletion does not stop this action.
            delete_owned(&ticket, input).map_err(|_| fail())?;
            definition_removed = true;
            let _pins = pin_launch(db, &ticket)?;
            apply_environment(&ticket.environment).map_err(|_| fail())?;
            drop(file);
            fs::remove_file(input).map_err(|_| fail())?;
            // No schema-opening store was constructed before all identity checks.
            worker::run_for_launch(db, &ticket.fence)
        })();
        if definition_removed {
            let _ = fs::remove_file(input);
        }
        result
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn fixture() -> (Ticket, PathBuf) {
            let ticket = Ticket {
                protocol: 1,
                nonce: "a".repeat(32),
                runtime_version: env!("CARGO_PKG_VERSION").into(),
                database: PathBuf::from(r"C:\owned fixture\db.sqlite3"),
                database_id: Identity {
                    volume: 1,
                    id: [2; 16],
                },
                executable: PathBuf::from(r"C:\owned fixture\cdx-mem.exe"),
                executable_id: Identity {
                    volume: 1,
                    id: [3; 16],
                },
                executable_digest: [4; 32],
                scope: PathBuf::from(r"C:\owned fixture\project"),
                directory: PathBuf::from(r"C:\owned fixture\runtime"),
                fence: lifecycle::WorkerLaunchFence {
                    generation: 7,
                    project_id: "fixture".into(),
                    project_generation: 3,
                },
                environment: ENV.iter().map(|name| ((*name).into(), None)).collect(),
            };
            let input = ticket
                .database
                .with_extension(format!("hook-ipc.worker-host-{}.json", ticket.nonce));
            (ticket, input)
        }

        #[test]
        fn child_launch_keeps_environment_out_of_argv_and_preserves_the_fence() {
            let (mut ticket, _) = fixture();
            ticket.nonce.clear();
            ticket
                .environment
                .insert("HTTP_PROXY".into(), Some("private-proxy".into()));
            let command = child_command(ticket).unwrap();
            let args: Vec<_> = command.get_args().collect();
            assert_eq!(args[3], "child-run");
            assert!(
                args.iter()
                    .all(|arg| !arg.to_string_lossy().contains("private-proxy"))
            );
            assert!(
                command.get_envs().any(|(key, value)| key == "HTTP_PROXY"
                    && value == Some(OsStr::new("private-proxy")))
            );
            let launch: Ticket = serde_json::from_str(args[5].to_str().unwrap()).unwrap();
            assert!(launch.environment.is_empty() && launch.nonce.is_empty());
            assert_eq!(launch.fence.generation, 7);
            assert_eq!(launch.fence.project_generation, 3);
        }

        #[test]
        fn task_is_current_user_triggerless_unlimited_and_fixed_action() {
            let (ticket, input) = fixture();
            let text = task_xml(&ticket, &input).unwrap();
            assert!(owned_definition(&text, &ticket, &input).unwrap());
            assert_ne!(ticket.directory, ticket.scope);
            assert!(
                text.contains(r"<WorkingDirectory>C:\owned fixture\runtime</WorkingDirectory>")
            );
            assert!(
                !owned_definition(
                    &text.replace(r"C:\owned fixture\runtime", r"C:\other working directory"),
                    &ticket,
                    &input
                )
                .unwrap()
            );
            let normalized = text.replace("<RunLevel>LeastPrivilege</RunLevel>", "");
            assert!(owned_definition(&normalized, &ticket, &input).unwrap());
            for extra in ["<ComHandler/>", "<SendEmail/>", "<ShowMessage/>"] {
                assert!(
                    !owned_definition(
                        &text.replace("</Actions>", &format!("{extra}</Actions>")),
                        &ticket,
                        &input
                    )
                    .unwrap()
                );
            }
            assert!(
                !owned_definition(
                    &text.replace(
                        "<RunLevel>LeastPrivilege</RunLevel>",
                        "<RunLevel>LeastPrivilege</RunLevel><RunLevel>LeastPrivilege</RunLevel>"
                    ),
                    &ticket,
                    &input
                )
                .unwrap()
            );
            assert!(
                !owned_definition(
                    &normalized.replace("</Principal>", "<RunLevel/></Principal>"),
                    &ticket,
                    &input
                )
                .unwrap()
            );
            for (old, new) in [
                ("<Triggers/>", "<Triggers><LogonTrigger/></Triggers>"),
                ("LeastPrivilege", "HighestAvailable"),
                ("PT0S", "PT72H"),
                ("InteractiveToken", "Password"),
                ("cdx-mem.exe", "other.exe"),
            ] {
                assert!(!owned_definition(&text.replace(old, new), &ticket, &input).unwrap());
            }
        }

        #[test]
        fn ticket_distinguishes_absent_empty_and_rejects_unknown_fields() {
            let (mut ticket, _) = fixture();
            ticket
                .environment
                .insert("CDX_MEM_CAPTURE".into(), Some(String::new()));
            let mut value = serde_json::to_value(&ticket).unwrap();
            assert_eq!(value["environment"]["CDX_MEM_CAPTURE"], "");
            assert!(value["environment"]["CDX_MEM_CONTEXT"].is_null());
            value["password"] = serde_json::json!("not accepted");
            assert!(serde_json::from_value::<Ticket>(value).is_err());
        }

        #[test]
        fn task_nonce_and_windows_argv_cannot_add_a_shell_action() {
            assert!(task_name("../other").is_err());
            assert!(task_name(&"a".repeat(31)).is_err());
            assert_eq!(quote(OsStr::new("a\"b")).unwrap(), "\"a\\\"b\"");
            assert!(quote(OsStr::new("bad\npath")).is_err());
            assert!(no_task_expansion(Path::new(r"C:\%SystemRoot%\worker.exe")).is_err());
            assert!(no_task_expansion(Path::new(r"C:\owned fixture\worker.exe")).is_ok());
        }

        #[test]
        #[ignore = "Registers and removes only triggerless current-user fixture tasks; run explicitly"]
        fn scheduler_recovers_only_old_same_database_private_orphans_without_running_them() {
            use windows_sys::Win32::{Foundation::FILETIME, Storage::FileSystem::SetFileTime};
            struct Cleanup {
                tasks: Vec<(Ticket, PathBuf)>,
                directory: PathBuf,
            }
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    for (ticket, input) in &self.tasks {
                        let _ = delete_owned(ticket, input);
                        let _ = fs::remove_file(input);
                        let _ = fs::remove_file(input.with_extension("xml"));
                    }
                    let _ = fs::remove_file(self.directory.join("owned.sqlite3"));
                    let _ = fs::remove_file(self.directory.join("other.sqlite3"));
                    let _ = fs::remove_file(self.directory.join("retired.exe"));
                    let _ = fs::remove_dir(&self.directory);
                }
            }
            let directory = std::env::temp_dir().join(format!(
                "cdx-mem-worker-host-{}",
                hex(&super::super::super::worker_ipc::nonce::<16>().unwrap())
            ));
            fs::create_dir(&directory).unwrap();
            let directory = directory.canonicalize().unwrap();
            let mut cleanup = Cleanup {
                tasks: Vec::new(),
                directory: directory.clone(),
            };
            let db = directory.join("owned.sqlite3");
            let other = directory.join("other.sqlite3");
            fs::write(&db, b"Owned non-SQLite file; no action is ever run").unwrap();
            fs::write(&other, b"Another owned non-SQLite file").unwrap();
            for (index, (database, old)) in [
                (&db, true),
                (&db, false),
                (&other, true),
                (&db, true),
                (&db, true),
            ]
            .into_iter()
            .enumerate()
            {
                let (mut ticket, _) = fixture();
                ticket.nonce = hex(&super::super::super::worker_ipc::nonce::<16>().unwrap());
                ticket.database = database.clone();
                ticket.scope = directory.clone();
                ticket.directory = directory.clone();
                ticket.executable = std::env::current_exe().unwrap().canonicalize().unwrap();
                if index == 3 {
                    ticket.executable = directory.join("retired.exe");
                    fs::write(&ticket.executable, b"Owned unexecuted task action").unwrap();
                }
                let db_file = open_existing(database, FILE_SHARE_READ | FILE_SHARE_WRITE).unwrap();
                let mut exe =
                    open_existing(&ticket.executable, FILE_SHARE_READ | FILE_SHARE_DELETE).unwrap();
                ticket.database_id = identity(&db_file).unwrap();
                ticket.executable_id = identity(&exe).unwrap();
                ticket.executable_digest = executable_digest(&mut exe).unwrap();
                let input =
                    database.with_extension(format!("hook-ipc.worker-host-{}.json", ticket.nonce));
                write_private(&input, &serde_json::to_vec(&ticket).unwrap()).unwrap();
                if old {
                    let file = OpenOptions::new().write(true).open(&input).unwrap();
                    let elapsed = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap();
                    let ticks =
                        116_444_736_000_000_000u64 + elapsed.as_nanos() as u64 / 100 - 900_000_000;
                    let creation = FILETIME {
                        dwLowDateTime: ticks as u32,
                        dwHighDateTime: (ticks >> 32) as u32,
                    };
                    assert_ne!(
                        unsafe {
                            SetFileTime(
                                file.as_raw_handle(),
                                &creation,
                                std::ptr::null(),
                                std::ptr::null(),
                            )
                        },
                        0
                    );
                }
                let definition = input.with_extension("xml");
                let text = task_xml(&ticket, &input).unwrap();
                let bytes: Vec<u8> = std::iter::once(0xfeffu16)
                    .chain(text.encode_utf16())
                    .flat_map(u16::to_le_bytes)
                    .collect();
                write_private(&definition, &bytes).unwrap();
                let name = task_name(&ticket.nonce).unwrap();
                cleanup.tasks.push((ticket, input));
                let result = scheduler(
                    &[
                        OsStr::new("/Create"),
                        OsStr::new("/TN"),
                        OsStr::new(&name),
                        OsStr::new("/XML"),
                        definition.as_os_str(),
                    ],
                    Instant::now() + Duration::from_millis(1200),
                )
                .unwrap();
                assert!(
                    result.status.success(),
                    "Own no-trigger test task registration failed"
                );
                fs::remove_file(definition).unwrap();
                if index == 3 {
                    fs::remove_file(&cleanup.tasks[index].0.executable).unwrap();
                }
                if index == 4 {
                    delete_owned(&cleanup.tasks[index].0, &cleanup.tasks[index].1).unwrap();
                }
                // Deliberately no /Run: this covers a parent dying after Create.
            }
            fs::remove_file(&db).unwrap(); // Recovery must also work after purge.
            assert!(
                recover_pending(&db, Instant::now() + Duration::from_millis(1200)).unwrap(),
                "Missing task must be reported pending without failing new launch recovery"
            );
            assert!(!cleanup.tasks[0].1.exists());
            assert!(
                cleanup.tasks[1].1.exists(),
                "Fresh same-DB ticket must remain"
            );
            assert!(cleanup.tasks[2].1.exists(), "Other-DB ticket must remain");
            assert!(
                !cleanup.tasks[3].1.exists(),
                "Removed runtime must not prevent authenticated task cleanup"
            );
            assert!(
                cleanup.tasks[4].1.exists(),
                "Unconfirmed task absence must retain its ticket for recovery"
            );
            for (index, (ticket, _)) in cleanup.tasks.iter().enumerate() {
                let name = task_name(&ticket.nonce).unwrap();
                let query = scheduler(
                    &[
                        OsStr::new("/Query"),
                        OsStr::new("/TN"),
                        OsStr::new(&name),
                        OsStr::new("/XML"),
                    ],
                    Instant::now() + Duration::from_millis(1200),
                )
                .unwrap();
                assert_eq!(
                    query.status.success(),
                    matches!(index, 1 | 2),
                    "Recovery changed a fresh/other task or retained the old task"
                );
            }
            for (index, (ticket, input)) in cleanup.tasks.iter().enumerate().skip(1) {
                if matches!(index, 1 | 2) {
                    delete_owned(ticket, input).unwrap();
                }
                if input.exists() {
                    fs::remove_file(input).unwrap();
                }
            }
            for (ticket, _) in &cleanup.tasks {
                let name = task_name(&ticket.nonce).unwrap();
                let query = scheduler(
                    &[
                        OsStr::new("/Query"),
                        OsStr::new("/TN"),
                        OsStr::new(&name),
                        OsStr::new("/XML"),
                    ],
                    Instant::now() + Duration::from_millis(1200),
                )
                .unwrap();
                assert!(
                    !query.status.success(),
                    "Own test task leaked during cleanup"
                );
            }
        }
    }
}
