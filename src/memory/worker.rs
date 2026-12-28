//! Durable capture preparation and opt-in isolated observation.
use super::{
    capture_model::{CaptureStatus, WorkerControl, WorkerRecord},
    capture_store::CaptureStore,
    model::MemoryError,
};
use serde::Serialize;
use std::{
    error::Error,
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const WORKER_PROTOCOL_VERSION: u32 = 2;
const TICK: Duration = Duration::from_millis(200);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const HEARTBEAT_FRESH_MS: i64 = 10_000;
const JOB_LEASE_SECONDS: u64 = 5;
const START_WAIT: Duration = Duration::from_secs(3);
const TRANSIENT_LOCK_WAIT: Duration = Duration::from_millis(250);
const MAX_PREPARATIONS_PER_TICK: usize = 16;

pub type Result<T> = std::result::Result<T, WorkerError>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerError {
    Store(MemoryError),
    LockUnavailable,
    ProcessIdentityUnavailable,
    LaunchFailed,
    StartUnconfirmed,
    TestBarrierUnavailable,
}
impl fmt::Display for WorkerError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(match self {
            Self::Store(error) => return fmt::Display::fmt(error, output),
            Self::LockUnavailable => "The memory worker's operating-system lock is unavailable.",
            Self::ProcessIdentityUnavailable => {
                "The memory worker's process identity cannot be verified."
            }
            Self::LaunchFailed => "The local memory worker could not be started.",
            Self::StartUnconfirmed => {
                "The local memory worker start has not been confirmed; inspect its status."
            }
            Self::TestBarrierUnavailable => {
                "The explicitly enabled worker test barrier is unavailable."
            }
        })
    }
}
impl Error for WorkerError {}
impl From<MemoryError> for WorkerError {
    fn from(error: MemoryError) -> Self {
        Self::Store(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerState {
    Disabled,
    Stopped,
    Starting,
    Running,
    Stopping,
    UnverifiedOwner,
    Unresponsive,
}
#[derive(Debug, Clone, Serialize)]
pub struct WorkerStatus {
    pub protocol_version: u32,
    pub owner_protocol_version: Option<u32>,
    pub owner_runtime_version: Option<String>,
    pub owner_compatibility_verified: bool,
    pub state: WorkerState,
    pub enabled: bool,
    pub running: bool,
    pub lock_held: bool,
    pub process_identity_verified: bool,
    pub heartbeat_fresh: bool,
    pub stop_requested: bool,
    pub worker: Option<WorkerRecord>,
    pub capture: CaptureStatus,
    pub launch_requested: bool,
    pub launched_pid: Option<u32>,
    pub observer_enabled: bool,
    pub provider_state: &'static str,
}
pub(super) struct WorkerLock {
    _file: File,
}

#[cfg(windows)]
struct BackgroundStdioGuard {
    nul: File,
}

#[cfg(windows)]
impl Drop for BackgroundStdioGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::{
            STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
        };
        for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: each selector is valid. Remove the process-global alias
            // before our NUL File closes, so its numeric value cannot later
            // alias an unrelated handle. Background main performs no I/O.
            unsafe { SetStdHandle(stream, std::ptr::null_mut()) };
        }
    }
}

#[cfg(windows)]
fn background_stdio_guard() -> Result<Option<BackgroundStdioGuard>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    if super::env_var_os("CDX_MEM_WORKER_BACKGROUND").as_deref() != Some(std::ffi::OsStr::new("1"))
    {
        return Ok(None);
    }
    // inherit_handles(false) must not leave parent handle numbers in child
    // standard-stream slots: they could be reused by SQLite handles. Initialize
    // the child's own NUL before opening the database or any worker lock.
    let nul = OpenOptions::new()
        .read(true)
        .write(true)
        .open(r"\\.\NUL")
        .map_err(|_| WorkerError::LaunchFailed)?;
    let guard = BackgroundStdioGuard { nul };
    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: the guard owns this valid handle through the worker lifetime.
        if unsafe { SetStdHandle(stream, guard.nul.as_raw_handle()) } == 0 {
            return Err(WorkerError::LaunchFailed);
        }
    }
    Ok(Some(guard))
}
impl WorkerLock {
    fn open_file(database: &Path) -> Result<File> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
            // Prevent deletion/replacement from bypassing the held OS lock.
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        }
        options
            .open(lock_path(database)?)
            .map_err(|_| WorkerError::LockUnavailable)
    }

    pub(super) fn acquire(database: &Path) -> Result<Option<Self>> {
        let file = Self::open_file(database)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(_)) => Err(WorkerError::LockUnavailable),
        }
    }

    pub(super) fn is_held(database: &Path) -> Result<bool> {
        let file = Self::open_file(database)?;
        // Shared probes coexist. They cannot make another status/autoensure
        // mistake a concurrent inspection for an exclusive worker owner.
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(_)) => Err(WorkerError::LockUnavailable),
        }
    }
}
fn lock_path(database: &Path) -> Result<PathBuf> {
    let canonical = fs::canonicalize(database).map_err(|_| WorkerError::LockUnavailable)?;
    let mut name = canonical
        .file_name()
        .ok_or(WorkerError::LockUnavailable)?
        .to_owned();
    name.push(".worker.lock");
    Ok(canonical.with_file_name(name))
}
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}
/// A file's existence or a reused PID is never enough to prove ownership.
pub fn status(database: &Path) -> Result<WorkerStatus> {
    let mut store = CaptureStore::open(database)?;
    inspect(database, &mut store)
}
fn inspect(database: &Path, store: &mut CaptureStore) -> Result<WorkerStatus> {
    let control = store.worker_control()?;
    let owner = control
        .worker
        .as_ref()
        .map(|owner| super::lifecycle::owner_protocol(database, &owner.token))
        .transpose()?
        .flatten();
    let capture = store.status()?;
    let lock_held = WorkerLock::is_held(database)?;
    let mut observed = compose_status(control, capture, lock_held);
    if let Some((protocol, version)) = owner {
        observed.owner_protocol_version = Some(protocol);
        observed.owner_runtime_version = Some(version);
        observed.owner_compatibility_verified =
            protocol == WORKER_PROTOCOL_VERSION && observed.process_identity_verified;
    }
    if lock_held && observed.worker.is_some() && !observed.owner_compatibility_verified {
        observed.running = false;
        observed.state = WorkerState::UnverifiedOwner;
    }
    Ok(observed)
}
fn compose_status(control: WorkerControl, capture: CaptureStatus, lock_held: bool) -> WorkerStatus {
    let process_identity_verified = control
        .worker
        .as_ref()
        .is_some_and(|record| process_is_alive(record.pid, record.birth));
    let heartbeat_fresh = control.worker.as_ref().is_some_and(|record| {
        now_ms().saturating_sub(record.heartbeat_at_ms) <= HEARTBEAT_FRESH_MS
    });
    let running = lock_held && process_identity_verified;
    let state = if running && (control.stop_requested || !control.enabled) {
        WorkerState::Stopping
    } else if running && heartbeat_fresh {
        WorkerState::Running
    } else if running {
        WorkerState::Unresponsive
    } else if lock_held && control.worker.is_some() {
        WorkerState::UnverifiedOwner
    } else if lock_held {
        WorkerState::Starting
    } else if !control.enabled || control.stop_requested {
        WorkerState::Disabled
    } else {
        WorkerState::Stopped
    };
    WorkerStatus {
        protocol_version: WORKER_PROTOCOL_VERSION,
        owner_protocol_version: None,
        owner_runtime_version: None,
        owner_compatibility_verified: false,
        state,
        enabled: control.enabled,
        running,
        lock_held,
        process_identity_verified,
        heartbeat_fresh,
        stop_requested: control.stop_requested,
        worker: control.worker,
        observer_enabled: capture.observer_enabled,
        provider_state: if capture.observer_enabled {
            "opt_in_durable_observer"
        } else {
            "disabled"
        },
        capture,
        launch_requested: false,
        launched_pid: None,
    }
}

/// Return full status without awaiting a heartbeat or provider.
pub fn ensure_background(database: &Path) -> Result<WorkerStatus> {
    let mut store = CaptureStore::open_for_hook(database)?;
    let mut observed = inspect(database, &mut store)?;
    if !super::lifecycle::worker_allowed(database, None)? {
        return Ok(observed);
    }
    if !observed.enabled || observed.stop_requested || observed.lock_held {
        return Ok(observed);
    }
    if let Some(pid) = ensure_background_with_store(database, &store)? {
        observed.state = WorkerState::Starting;
        observed.launch_requested = true;
        observed.launched_pid = Some(pid);
    }
    Ok(observed)
}

/// Captures already have a store; starting needs no global queue counters.
pub(super) fn ensure_background_with_store(
    database: &Path,
    store: &CaptureStore,
) -> Result<Option<u32>> {
    let control = store.worker_control()?;
    if !control.enabled
        || control.stop_requested
        || WorkerLock::is_held(database)?
        || !super::lifecycle::worker_allowed(database, None)?
    {
        return Ok(None);
    }
    let canonical = fs::canonicalize(database).map_err(|_| WorkerError::LaunchFailed)?;
    let executable = std::env::current_exe().map_err(|_| WorkerError::LaunchFailed)?;
    let mut command = Command::new(executable);
    command
        .arg("--db")
        .arg(&canonical)
        .args(["worker", "run"])
        .env("CDX_MEM_WORKER_BACKGROUND", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        // Stdio::null changes the child's standard streams but, by itself,
        // Windows still inherits other inheritable handles, including the
        // launcher's original pipes. Never keep a caller's EOF open in a
        // detached worker. This API is stable starting with Rust 1.101.
        command
            .creation_flags(CREATE_NO_WINDOW)
            .inherit_handles(false);
    }
    let child = command.spawn().map_err(|_| WorkerError::LaunchFailed)?;
    let pid = child.id();
    // Dropping a Windows Child closes our handle, not the child process.
    drop(child);
    Ok(Some(pid))
}

/// An explicit start reenables starts, then confirms operating-system ownership.
pub fn start(database: &Path) -> Result<WorkerStatus> {
    let mut store = CaptureStore::open(database)?;
    if !super::lifecycle::worker_allowed(database, None)? {
        return Err(MemoryError::Conflict.into());
    }
    store.enable_worker()?;
    let initial = ensure_background(database)?;
    if initial.running {
        return Ok(initial);
    }
    let deadline = Instant::now() + START_WAIT;
    while Instant::now() < deadline {
        let observed = status(database)?;
        if observed.running || !observed.enabled || observed.stop_requested {
            return Ok(observed);
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(WorkerError::StartUnconfirmed)
}

/// A durable cooperative stop. Never terminate a potentially reused PID.
pub fn stop(database: &Path) -> Result<WorkerStatus> {
    if !database.exists() {
        let _ = CaptureStore::open(database)?;
    }
    super::lifecycle::verified_stop(database)?;
    status(database)
}

#[derive(Clone, Copy)]
struct Timing {
    tick: Duration,
    heartbeat: Duration,
    maintenance: Duration,
    idle: Duration,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: TICK,
            heartbeat: HEARTBEAT_INTERVAL,
            maintenance: MAINTENANCE_INTERVAL,
            idle: IDLE_TIMEOUT,
        }
    }
}

pub fn run(database: &Path) -> Result<WorkerStatus> {
    // Created first, dropped after run_with_timing has closed SQLite/OS locks.
    #[cfg(windows)]
    let _background_stdio = background_stdio_guard()?;
    let mut timing = Timing::default();
    // Explicit fixture override only. Normal idle time always remains 60 s.
    if let Some(value) = super::env_var("CDX_MEM_WORKER_TEST_IDLE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        timing.idle = Duration::from_millis(value.clamp(100, 60_000));
    }
    run_with_timing(database, timing)
}

fn run_with_timing(database: &Path, timing: Timing) -> Result<WorkerStatus> {
    run_with_boundary(database, timing, |_| Ok(()))
}

// The private boundary injection lets tests deliver a real durable event in
// the idle/shutdown race without adding another production environment switch.
fn run_with_boundary(
    database: &Path,
    timing: Timing,
    mut before_release: impl FnMut(&mut CaptureStore) -> Result<()>,
) -> Result<WorkerStatus> {
    let mut store = CaptureStore::open(database)?;
    if !super::lifecycle::worker_allowed(database, None)? {
        return inspect(database, &mut store);
    }
    loop {
        let Some(lock) = acquire_run_lock(database, &mut store)? else {
            return inspect(database, &mut store);
        };
        let pid = std::process::id();
        let birth = process_birth(pid).ok_or(WorkerError::ProcessIdentityUnavailable)?;
        let Some(owner) = store.register_worker(pid, birth)? else {
            drop(lock);
            return inspect(database, &mut store);
        };
        if let Err(error) = super::lifecycle::record_worker(database, &owner) {
            let _ = store.release_worker(&owner.token);
            return Err(error.into());
        }
        let result = prepare_loop(database, &mut store, &owner, timing);
        let boundary = if result.is_ok() {
            before_release(&mut store)
        } else {
            Ok(())
        };
        // Clear durable ownership before dropping the OS lock. Hard crashes
        // leave only retryable capture leases, never a paid inference request.
        let released = store.release_worker(&owner.token);
        let lifecycle_released = super::lifecycle::release_worker(database, &owner.token);
        drop(lock);
        result?;
        boundary?;
        released?;
        lifecycle_released?;
        let observed = inspect(database, &mut store)?;
        if observed.enabled
            && !observed.stop_requested
            && !observed.lock_held
            && (observed.capture.pending > 0
                || observed.capture.running > 0
                || observed.capture.active_clients > 0)
        {
            // A producer can commit after the last idle check while its
            // autoensure still sees our old lock. Reacquire here for that work.
            // Producers arriving after the drop above see an available lock
            // and can start a successor themselves; either path covers them.
            continue;
        }
        return Ok(observed);
    }
}

fn acquire_run_lock(database: &Path, store: &mut CaptureStore) -> Result<Option<WorkerLock>> {
    let deadline = Instant::now() + TRANSIENT_LOCK_WAIT;
    loop {
        if let Some(lock) = WorkerLock::acquire(database)? {
            return Ok(Some(lock));
        }
        if store
            .worker_control()?
            .worker
            .is_some_and(|record| process_is_alive(record.pid, record.birth))
            || Instant::now() >= deadline
        {
            return Ok(None);
        }
        // A concurrent status probe briefly holds the same OS lock. Do not
        // mistake that transient probe for an already registered worker.
        thread::sleep(Duration::from_millis(5));
    }
}

fn prepare_loop(
    database: &Path,
    store: &mut CaptureStore,
    owner: &WorkerRecord,
    timing: Timing,
) -> Result<()> {
    let mut observer = super::observer::ObserverRuntime::new(database);
    let mut last_activity = Instant::now();
    let mut last_heartbeat = Instant::now();
    let mut last_maintenance = None;
    loop {
        if !super::lifecycle::worker_allowed(database, Some(&owner.token))? {
            return Ok(());
        }
        if last_heartbeat.elapsed() >= timing.heartbeat {
            match store.heartbeat(&owner.token) {
                Ok(true) => last_heartbeat = Instant::now(),
                Ok(false) => return Ok(()),
                Err(MemoryError::Busy) => {
                    thread::sleep(timing.tick);
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
        if last_maintenance.is_none_or(|at: Instant| at.elapsed() >= timing.maintenance) {
            match store.seal_abandoned() {
                Ok(_) | Err(MemoryError::Busy) => {}
                Err(error) => return Err(error.into()),
            }
            match store.recover_expired_leases() {
                Ok(_) | Err(MemoryError::Busy) => {}
                Err(error) => return Err(error.into()),
            }
            match store.expire_and_retain() {
                Ok(_) | Err(MemoryError::Busy) => {}
                Err(error) => return Err(error.into()),
            }
            last_maintenance = Some(Instant::now());
        }
        for _ in 0..MAX_PREPARATIONS_PER_TICK {
            let job = match store.claim(&owner.token, JOB_LEASE_SECONDS) {
                Ok(Some(job)) => job,
                Ok(None) | Err(MemoryError::Busy) => break,
                Err(error) => return Err(error.into()),
            };
            pause_after_claim_for_explicit_test(&job.id)?;
            match store.complete_batch(&job.id, &job.lease_token) {
                Ok(_) => last_activity = Instant::now(),
                Err(MemoryError::Busy) => break,
                // Retention/privacy may invalidate a claim. Never resurrect it.
                Err(MemoryError::Conflict | MemoryError::NotFound) => break,
                Err(error) => return Err(error.into()),
            }
        }
        match observer.tick() {
            Ok(true) => last_activity = Instant::now(),
            Ok(false) | Err(MemoryError::Busy) => {}
            Err(error) => return Err(error.into()),
        }
        if observer.active() {
            last_activity = Instant::now();
        }
        match store.active_client_count() {
            Ok(count) if count > 0 => last_activity = Instant::now(),
            Ok(_) => {
                match store.status() {
                    // Leased capture work remains valid while waiting for safe
                    // reclamation. Prepared awaiting_provider batches do not
                    // keep a worker alive: no provider runs in this phase.
                    Ok(capture) if capture.pending > 0 || capture.running > 0 => {
                        last_activity = Instant::now();
                    }
                    Ok(_) => {
                        if last_activity.elapsed() >= timing.idle {
                            return Ok(());
                        }
                    }
                    Err(MemoryError::Busy) => last_activity = Instant::now(),
                    Err(error) => return Err(error.into()),
                }
            }
            Err(MemoryError::Busy) => last_activity = Instant::now(),
            Err(error) => return Err(error.into()),
        }
        thread::sleep(timing.tick);
    }
}

fn pause_after_claim_for_explicit_test(job_id: &str) -> Result<()> {
    let Some(milliseconds) = super::env_var("CDX_MEM_WORKER_TEST_PAUSE_AFTER_CLAIM_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
    else {
        return Ok(());
    };
    let barrier_path = super::env_var_os("CDX_MEM_WORKER_TEST_BARRIER")
        .ok_or(WorkerError::TestBarrierUnavailable)?;
    // This opt-in fixture never overwrites an existing file and contains no
    // captured text. It provides a deterministic real-process crash boundary.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(barrier_path)
        .map_err(|_| WorkerError::TestBarrierUnavailable)?;
    let barrier = serde_json::json!({
        "phase": "capture_claimed", "job_id": job_id, "worker_pid": std::process::id()
    });
    serde_json::to_writer(&mut file, &barrier).map_err(|_| WorkerError::TestBarrierUnavailable)?;
    file.write_all(b"\n")
        .map_err(|_| WorkerError::TestBarrierUnavailable)?;
    file.sync_all()
        .map_err(|_| WorkerError::TestBarrierUnavailable)?;
    thread::sleep(Duration::from_millis(milliseconds.min(30_000)));
    Ok(())
}

#[cfg(windows)]
pub(super) fn process_birth(pid: u32) -> Option<u64> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, STILL_ACTIVE, WAIT_TIMEOUT},
        System::Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, WaitForSingleObject,
        },
    };
    // SAFETY: no pointer arguments; check the handle and close it on all paths.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return None;
    }
    let mut exit_code = 0;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: the handle is valid and all outputs are correctly sized.
    let alive = unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT
        && unsafe { GetExitCodeProcess(handle, &mut exit_code) } != 0
        && exit_code == STILL_ACTIVE as u32;
    // SAFETY: each FILETIME pointer refers to initialized writable storage.
    let timed = alive
        && unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }
            != 0;
    // SAFETY: this function owns the non-null handle returned by OpenProcess.
    unsafe { CloseHandle(handle) };
    timed.then_some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
}

#[cfg(not(windows))]
pub(super) fn process_birth(pid: u32) -> Option<u64> {
    // Linux start ticks verify more than a PID. Other hosts fail closed if this
    // facility is unavailable instead of inventing a process identity.
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace();
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    fields.nth(18)?.parse().ok()
}

fn process_is_alive(pid: u32, birth: u64) -> bool {
    process_birth(pid) == Some(birth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn fast_timing() -> Timing {
        Timing {
            tick: Duration::from_millis(5),
            heartbeat: Duration::from_millis(10),
            maintenance: Duration::from_millis(10),
            idle: Duration::from_millis(30),
        }
    }

    fn close_fixture_client(
        store: &mut CaptureStore,
        scope: &super::super::scope::Scope,
        session: &str,
    ) {
        let event: super::super::capture_model::CapturedEvent =
            serde_json::from_value(serde_json::json!({
                "kind": "SessionEnd", "session_id": session,
                "event_id": format!("end-{session}"), "payload": {}
            }))
            .unwrap();
        store.ingest(scope, &event).unwrap();
    }

    #[test]
    fn singleton_uses_an_os_lock_and_releases_it_on_drop() {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let _store = CaptureStore::open(&database).unwrap();
        let first = WorkerLock::acquire(&database).unwrap().unwrap();
        assert!(WorkerLock::acquire(&database).unwrap().is_none());
        drop(first);
        assert!(WorkerLock::acquire(&database).unwrap().is_some());
    }

    #[test]
    fn a_transient_status_lock_does_not_cancel_worker_startup() {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let _store = CaptureStore::open(&database).unwrap();
        let probe = WorkerLock::open_file(&database).unwrap();
        probe.try_lock_shared().unwrap();
        assert!(!WorkerLock::is_held(&database).unwrap());
        let transient = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            drop(probe);
        });
        let observed = run_with_timing(&database, fast_timing()).unwrap();
        transient.join().unwrap();
        assert_eq!(observed.state, WorkerState::Stopped);
        assert!(!observed.lock_held);
        assert!(observed.enabled);
    }

    #[test]
    fn manual_stop_survives_autoensure_and_foreground_attempts() {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let mut store = CaptureStore::open(&database).unwrap();
        store.request_stop().unwrap();
        assert_eq!(
            ensure_background_with_store(&database, &store).unwrap(),
            None
        );
        let observed = ensure_background(&database).unwrap();
        assert_eq!(observed.state, WorkerState::Disabled);
        assert!(!observed.launch_requested);
        assert_eq!(
            run_with_timing(&database, fast_timing()).unwrap().state,
            WorkerState::Disabled
        );
    }

    #[test]
    fn captured_autoensure_does_not_bypass_an_unidentified_os_lock() {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let store = CaptureStore::open_for_hook(&database).unwrap();
        assert!(store.worker_control().unwrap().worker.is_none());
        let _owner = WorkerLock::acquire(&database).unwrap().unwrap();
        assert_eq!(
            ensure_background_with_store(&database, &store).unwrap(),
            None
        );
        assert!(WorkerLock::is_held(&database).unwrap());
    }

    #[test]
    fn captured_autoensure_respects_maintenance_even_with_worker_enabled() {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let mut store = CaptureStore::open_for_hook(&database).unwrap();
        // Isolated metadata fixture: test the maintenance gate without process discovery.
        rusqlite::Connection::open(&database).unwrap().execute(
            "UPDATE lifecycle_meta SET state='maintenance',generation=generation+1,token='00112233445566778899aabbccddeeff',previous_worker_enabled=1 WHERE id=1",
            [],
        ).unwrap();
        store.enable_worker().unwrap();
        let control = store.worker_control().unwrap();
        assert!(control.enabled && !control.stop_requested);
        assert!(!WorkerLock::is_held(&database).unwrap());
        assert_eq!(
            ensure_background_with_store(&database, &store).unwrap(),
            None
        );
        assert!(!WorkerLock::is_held(&database).unwrap());
    }

    #[test]
    fn disabled_or_locked_worker_skips_unavailable_lifecycle_database() {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let mut store = CaptureStore::open_for_hook(&database).unwrap();
        // A real SQLite open failure detects an unwanted second connection.
        let unavailable = temporary.path().join("unavailable.sqlite3");
        fs::create_dir(&unavailable).unwrap();
        assert!(super::super::lifecycle::worker_allowed(&unavailable, None).is_err());

        store.request_stop().unwrap();
        assert_eq!(
            ensure_background_with_store(&unavailable, &store).unwrap(),
            None
        );

        store.enable_worker().unwrap();
        let control = store.worker_control().unwrap();
        assert!(control.enabled && !control.stop_requested);
        let _owner = WorkerLock::acquire(&unavailable).unwrap().unwrap();
        assert!(WorkerLock::is_held(&unavailable).unwrap());
        assert_eq!(
            ensure_background_with_store(&unavailable, &store).unwrap(),
            None
        );
    }

    #[test]
    fn idle_exit_releases_ownership_without_disabling_future_capture() {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let observed = run_with_timing(&database, fast_timing()).unwrap();
        assert!(observed.enabled);
        assert!(!observed.running);
        assert!(!observed.lock_held);
        assert!(observed.worker.is_none());
    }

    #[test]
    fn reused_pid_cannot_validate_a_different_process_birth() {
        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let mut store = CaptureStore::open(&database).unwrap();
        let _lock = WorkerLock::acquire(&database).unwrap().unwrap();
        let pid = std::process::id();
        let birth = process_birth(pid).unwrap();
        store.register_worker(pid, birth.wrapping_add(1)).unwrap();
        let observed = inspect(&database, &mut store).unwrap();
        assert!(observed.lock_held);
        assert!(!observed.process_identity_verified);
        assert!(!observed.running);
        assert_eq!(observed.state, WorkerState::UnverifiedOwner);
    }

    #[test]
    fn preparation_loop_persists_a_batch_without_starting_a_provider() {
        use super::super::{capture_model::CapturedEvent, scope::Scope};

        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let project = temporary.path().join("project");
        fs::create_dir(&project).unwrap();
        let scope = Scope::resolve(&project).unwrap();
        let mut store = CaptureStore::open(&database).unwrap();
        let event: CapturedEvent = serde_json::from_value(serde_json::json!({
            "kind": "Stop", "session_id": "worker-preparation-session",
            "event_id": "visible-final", "payload": {"last_assistant_message": "SQLite WAL is the persistence decision."}
        })).unwrap();
        let receipt = store.ingest(&scope, &event).unwrap();
        assert!(receipt.job_id.is_some());
        close_fixture_client(&mut store, &scope, "worker-preparation-session");
        let worker_database = database.clone();
        let worker = thread::spawn(move || run_with_timing(&worker_database, fast_timing()));
        let deadline = Instant::now() + Duration::from_secs(3);
        while store.status().unwrap().awaiting_provider == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let prepared = store.status().unwrap();
        store.request_stop().unwrap();
        let final_status = worker.join().unwrap().unwrap();
        assert_eq!(prepared.awaiting_provider, 1);
        assert_eq!(prepared.completed, 1);
        assert_eq!(prepared.running, 0);
        assert!(!prepared.observer_enabled);
        assert!(!final_status.observer_enabled);
        assert!(!final_status.running);
    }

    #[test]
    fn a_capture_lease_prevents_idle_exit_until_safe_recovery() {
        use super::super::{capture_model::CapturedEvent, scope::Scope};

        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let project = temporary.path().join("project");
        fs::create_dir(&project).unwrap();
        let scope = Scope::resolve(&project).unwrap();
        let mut store = CaptureStore::open(&database).unwrap();
        let event: CapturedEvent = serde_json::from_value(serde_json::json!({
            "kind": "Stop", "session_id": "leased-capture-session",
            "event_id": "leased-visible-final", "payload": {"last_assistant_message": "The capture lease is still valid."}
        })).unwrap();
        store.ingest(&scope, &event).unwrap();
        close_fixture_client(&mut store, &scope, "leased-capture-session");
        let pid = std::process::id();
        let owner = store
            .register_worker(pid, process_birth(pid).unwrap())
            .unwrap()
            .unwrap();
        assert!(store.claim(&owner.token, 1).unwrap().is_some());
        store.release_worker(&owner.token).unwrap();
        assert_eq!(store.status().unwrap().running, 1);
        assert_eq!(store.active_client_count().unwrap(), 0);

        // The 30 ms fixture idle period is much shorter than this one-second
        // live lease. The worker must wait, safely reclaim, prepare and then
        // idle. This tests lease handling; the harness separately kills a real
        // worker process at the explicit pre-ack barrier.
        let observed = run_with_timing(&database, fast_timing()).unwrap();
        assert_eq!(observed.capture.awaiting_provider, 1);
        assert_eq!(observed.capture.running, 0);
        assert_eq!(observed.state, WorkerState::Stopped);
        assert!(!observed.observer_enabled);
    }

    #[test]
    fn an_event_at_the_idle_release_boundary_is_not_left_without_a_worker() {
        use super::super::{capture_model::CapturedEvent, scope::Scope};

        let temporary = tempdir().unwrap();
        let database = temporary.path().join("memory.sqlite3");
        let project = temporary.path().join("project");
        fs::create_dir(&project).unwrap();
        let scope = Scope::resolve(&project).unwrap();
        let event: CapturedEvent = serde_json::from_value(serde_json::json!({
            "kind": "Stop", "session_id": "idle-boundary-session",
            "event_id": "boundary-final", "payload": {"last_assistant_message": "This event arrived while the idle worker was exiting."}
        })).unwrap();
        let mut delivered = false;
        let observed = run_with_boundary(&database, fast_timing(), |store| {
            if !delivered {
                store.ingest(&scope, &event)?;
                close_fixture_client(store, &scope, "idle-boundary-session");
                // The producer genuinely sees the old owner's OS lock and
                // correctly avoids another start. Final handoff must cover it.
                let autoensure = ensure_background(&database)?;
                assert!(autoensure.running);
                assert!(!autoensure.launch_requested);
                delivered = true;
            }
            Ok(())
        })
        .unwrap();
        assert!(delivered);
        assert_eq!(observed.capture.awaiting_provider, 1);
        assert_eq!(observed.capture.pending, 0);
        assert_eq!(observed.capture.running, 0);
        assert_eq!(observed.state, WorkerState::Stopped);
    }
}
