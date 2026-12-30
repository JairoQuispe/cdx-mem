//! Bounded admission shared by command hooks and the hidden MCP hook endpoint.
use super::{
    Scope,
    capture_store::CaptureStore,
    events::{self, Admission, CapturePolicy},
    model::MemoryError,
    worker,
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ADMISSION_BUDGET: Duration = Duration::from_secs(1);
#[cfg(test)]
thread_local! {
    static AUTOENSURE_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn retry_busy<T>(deadline: Instant, mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    loop {
        if Instant::now() >= deadline {
            return Err(MemoryError::Busy.into());
        }
        match attempt() {
            Err(error) if error.downcast_ref::<MemoryError>() == Some(&MemoryError::Busy) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(error);
                }
                thread::sleep(remaining.min(Duration::from_millis(5)));
            }
            result => return result,
        }
    }
}

fn admission_step(deadline: Instant, budget: Duration) -> Result<()> {
    if deadline.saturating_duration_since(Instant::now()) < budget {
        return Err(MemoryError::Busy.into());
    }
    Ok(())
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
fn diagnostic_path(db: &Path) -> PathBuf {
    db.with_extension("capture-diagnostics.jsonl")
}

pub fn diagnostic(db: &Path, code: &'static str, elapsed_ms: f64, transport: &'static str) {
    let write = || -> std::io::Result<()> {
        let path = diagnostic_path(db);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let rotate = path.metadata().is_ok_and(|m| m.len() > 256 * 1024);
        let mut options = OpenOptions::new();
        options.create(true).write(true);
        if rotate {
            options.truncate(true);
        } else {
            options.append(true);
        }
        let mut file = options.open(path)?;
        writeln!(
            file,
            "{}",
            json!({"timestamp_ms":now_ms(),"code":code,"elapsed_ms":elapsed_ms,"transport":transport})
        )
    };
    if write().is_err() {
        eprintln!("cdx-mem: capture diagnostic unavailable.");
    }
}

pub fn diagnostics(db: &Path) -> Value {
    let result = || -> std::io::Result<Value> {
        let mut bytes = Vec::new();
        std::fs::File::open(diagnostic_path(db))?
            .take(512 * 1024)
            .read_to_end(&mut bytes)?;
        let rows: Vec<Value> = bytes
            .split(|b| *b == b'\n')
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .collect();
        let failures = rows
            .iter()
            .filter(|r| {
                matches!(
                    r["code"].as_str(),
                    Some("capture_failed" | "worker_start_failed" | "context_failed")
                )
            })
            .count();
        Ok(
            json!({"retained_records":rows.len(),"failures":failures,"last":rows.last(),"bounded_log":true}),
        )
    };
    result().unwrap_or_else(|_| json!({"retained_records":0,"failures":0,"bounded_log":true}))
}

pub fn load_policy(scope: &Scope) -> Result<CapturePolicy> {
    let path = scope.root().join(".codex").join("memory.json");
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CapturePolicy::default());
        }
        Err(_) => return Err("Capture configuration is unavailable.".into()),
    };
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 {
        return Err("Capture configuration is too large.".into());
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid capture configuration.")?;
    let capture = if let Some(capture) = value.get("capture") {
        capture.clone()
    } else if value.get("observer").is_some()
        || value.get("context").is_some()
        || value.get("codebase").is_some()
    {
        if value.as_object().is_none_or(|o| {
            o.keys()
                .any(|k| !matches!(k.as_str(), "observer" | "context" | "codebase"))
        }) {
            return Err("Invalid capture configuration.".into());
        }
        return Ok(CapturePolicy::default());
    } else {
        value
    };
    serde_json::from_value(capture).map_err(|_| "Invalid capture configuration.".into())
}

#[derive(Clone, Copy)]
pub(crate) enum HookSource {
    Command,
    Mcp,
    HostMcp,
}

impl HookSource {
    fn transport(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Mcp | Self::HostMcp => "mcp",
        }
    }
}

pub fn capture_guarded(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    source: HookSource,
    ticket: Option<&super::lifecycle::ClientTicket>,
) -> Result<()> {
    capture_retained(db, bound, bytes, source, ticket).map(|_| ())
}

fn code_hints(event: &super::capture_model::CapturedEvent) -> Vec<String> {
    if event.kind != "PostToolUse" {
        return Vec::new();
    }
    let input = &event.payload["tool_input"];
    let mut paths = Vec::new();
    let mut add = |path: &str| {
        if paths.len() < 16
            && !path.is_empty()
            && path.len() <= 4096
            && !path.chars().any(char::is_control)
            && !paths.iter().any(|p| p == path)
        {
            paths.push(path.to_owned());
        }
    };
    for key in ["file_path", "path", "file"] {
        if let Some(path) = input[key].as_str() {
            add(path);
        }
    }
    if let Some(files) = input["files"].as_array() {
        for path in files.iter().filter_map(Value::as_str).take(16) {
            add(path);
        }
    }
    if event.payload["tool_name"]
        .as_str()
        .is_some_and(|name| name.ends_with("apply_patch"))
    {
        let patch = input.as_str().or_else(|| input["patch"].as_str());
        if let Some(patch) = patch {
            for line in patch.lines().take(64) {
                for prefix in [
                    "*** Add File: ",
                    "*** Update File: ",
                    "*** Delete File: ",
                    "*** Move to: ",
                ] {
                    if let Some(path) = line.strip_prefix(prefix) {
                        add(path);
                    }
                }
            }
        }
    }
    paths
}

fn capture_retained(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    source: HookSource,
    ticket: Option<&super::lifecycle::ClientTicket>,
) -> Result<Option<CaptureStore>> {
    capture_retained_with_store(db, bound, bytes, source, ticket, None)
}

fn capture_retained_with_store(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    source: HookSource,
    ticket: Option<&super::lifecycle::ClientTicket>,
    mut capture: Option<CaptureStore>,
) -> Result<Option<CaptureStore>> {
    let started = Instant::now();
    let deadline = started + ADMISSION_BUDGET;
    let mut observer = None;
    let mut observer_configured = false;
    let admitted = retry_busy(deadline, || {
        // Policy and root can change while a writer is busy. Recheck them,
        // keeping the original store and lifecycle snapshot once admitted.
        let policy = load_policy(bound)?;
        let normalized = match events::normalize(bytes, &policy)? {
            Admission::Event(event) => event,
            Admission::Skipped(reason) => {
                if super::env_var("CDX_MEM_CAPTURE_TRACE").as_deref() == Ok("1") {
                    diagnostic(
                        db,
                        reason,
                        started.elapsed().as_secs_f64() * 1000.0,
                        source.transport(),
                    );
                }
                return Ok(None);
            }
        };
        let actual = Scope::resolve(&normalized.cwd)?;
        if actual.id() != bound.id() {
            return Err("Hook project differs from the trusted host project.".into());
        }
        if capture.is_none() {
            admission_step(deadline, Duration::from_millis(50))?;
            capture = Some(CaptureStore::open_for_hook(db)?);
        }
        let capture = capture.as_mut().unwrap();
        let admission_ticket = capture.client_ticket();
        // Register opt-in before this event, once; retrying a Busy ingest must
        // not reopen the store or refresh an older activation/ticket snapshot.
        let observer_policy = super::observer::load_policy(bound)?;
        if observer_policy.enabled && !observer_configured {
            if observer.is_none() {
                admission_step(deadline, Duration::from_millis(50))?;
                observer = Some(super::observer_store::ObserverStore::open_for_hook(db)?);
            }
            admission_step(deadline, Duration::from_millis(25))?;
            observer.as_mut().unwrap().configure_captured(
                bound,
                true,
                super::observer::now_ms(),
                &observer_policy.limits,
                Some(ticket.unwrap_or(&admission_ticket)),
                (
                    &normalized.event.session_id,
                    normalized.event.agent_id.as_deref(),
                ),
            )?;
            observer_configured = true;
        }
        admission_step(deadline, Duration::from_millis(25))?;
        let hints = code_hints(&normalized.event);
        let (receipt, codebase_error) =
            capture.ingest_hook_guarded(bound, &normalized.event, ticket, &hints)?;
        Ok(Some((receipt, codebase_error, normalized.event)))
    })?;
    let Some((receipt, codebase_error, _event)) = admitted else {
        return Ok(None);
    };
    let capture = capture.unwrap();
    if codebase_error.is_some() {
        diagnostic(
            db,
            "codebase_enqueue_failed",
            started.elapsed().as_secs_f64() * 1000.0,
            source.transport(),
        );
    }
    #[cfg(test)]
    AUTOENSURE_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
    let ensure = || -> Result<()> {
        #[cfg(windows)]
        if matches!(source, HookSource::HostMcp) {
            let control = capture.worker_control()?;
            if !control.enabled || control.stop_requested || worker::WorkerLock::is_held(db)? {
                return Ok(());
            }
            let Some(guard) = capture.bootstrap_guard(bound, &_event)? else {
                return Ok(());
            };
            let result = super::worker_host::ensure(db, bound, &guard);
            guard.rollback()?;
            result?;
            return Ok(());
        }
        worker::ensure_background_with_store(db, &capture)?;
        Ok(())
    };
    if ensure().is_err() {
        diagnostic(
            db,
            "worker_start_failed",
            started.elapsed().as_secs_f64() * 1000.0,
            source.transport(),
        );
    }
    if super::env_var("CDX_MEM_CAPTURE_TRACE").as_deref() == Ok("1") {
        diagnostic(
            db,
            if receipt.duplicate {
                "duplicate"
            } else {
                "captured"
            },
            started.elapsed().as_secs_f64() * 1000.0,
            source.transport(),
        );
    }
    Ok(Some(capture))
}

fn dispatch_context(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    capture: Result<Option<CaptureStore>>,
    ticket: Option<&super::lifecycle::ClientTicket>,
    emit: impl FnOnce(Option<&str>) -> std::io::Result<()>,
) -> Result<()> {
    match capture {
        // An admission error must never refresh a rejected lifecycle ticket.
        Err(_) => emit(None).map_err(Into::into),
        Ok(capture) => match ticket {
            Some(ticket) => {
                super::context::handle_for_client(db, bound, bytes, ticket, capture, emit)
                    .map_err(Into::into)
            }
            None => match capture {
                Some(capture) => {
                    super::context::handle_with_capture(db, bound, bytes, capture, emit)
                        .map_err(Into::into)
                }
                None => super::context::handle_with_ack(db, bound, bytes, emit).map_err(Into::into),
            },
        },
    }
}

pub(crate) fn hook_output(event: &Value, context: Option<&str>) -> Value {
    match context {
        Some(context) => json!({"hookSpecificOutput":{
            "hookEventName":event["hook_event_name"].as_str(),
            "additionalContext":context
        }}),
        None => json!({}),
    }
}

pub(crate) fn hook_with_ack(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    source: HookSource,
    ticket: Option<&super::lifecycle::ClientTicket>,
    emit: impl FnOnce(Option<&str>) -> std::io::Result<()>,
) -> Result<()> {
    hook_with_store_ack(db, bound, bytes, source, ticket, None, emit)
}

pub(super) fn hook_with_store_ack(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    source: HookSource,
    ticket: Option<&super::lifecycle::ClientTicket>,
    capture: Option<CaptureStore>,
    emit: impl FnOnce(Option<&str>) -> std::io::Result<()>,
) -> Result<()> {
    let started = Instant::now();
    let capture = capture_retained_with_store(db, bound, bytes, source, ticket, capture);
    if capture.is_err() {
        diagnostic(
            db,
            "capture_failed",
            started.elapsed().as_secs_f64() * 1000.0,
            source.transport(),
        );
        eprintln!("cdx-mem: capture skipped; inspect capture status.");
    }
    let result = dispatch_context(db, bound, bytes, capture, ticket, emit);
    if result.is_err() {
        diagnostic(
            db,
            "context_failed",
            started.elapsed().as_secs_f64() * 1000.0,
            source.transport(),
        );
        eprintln!("cdx-mem: automatic context unavailable; original operation continues.");
    }
    result
}

/// A command hook may launch an autonomous worker from the host's permitted job.
/// The matching MCP hook alone owns capture, queue admission and context delivery.
pub fn hook_bootstrap(db: &Path, bound: &Scope, bytes: &[u8]) -> Result<Option<u32>> {
    let policy = load_policy(bound)?;
    let Admission::Event(normalized) = events::normalize(bytes, &policy)? else {
        return Ok(None);
    };
    let actual = Scope::resolve(&normalized.cwd)?;
    if actual.id() != bound.id() {
        return Err("Hook project differs from the trusted host project.".into());
    }
    let capture = CaptureStore::open_for_hook(db)?;
    let Some(guard) = capture.bootstrap_guard(bound, &normalized.event)? else {
        return Ok(None);
    };
    let result = worker::ensure_background_with_store(db, &capture);
    // This SELECT-only guard retains one lifecycle snapshot during CreateProcess.
    // No provisional actor INSERT or writer reservation competes with MCP capture.
    guard.rollback()?;
    result.map_err(Into::into)
}

pub fn hook(db: &Path, bound: &Scope, bytes: &[u8]) {
    let event = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .unwrap_or(Value::Null);
    let mut emitted = false;
    let _ = hook_with_ack(db, bound, bytes, HookSource::Command, None, |context| {
        let response = hook_output(&event, context);
        // Flush before the attempt ledger commits; a later crash may repeat it.
        emitted = true;
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(&mut stdout, &response).map_err(std::io::Error::other)?;
        stdout.write_all(b"\n")?;
        stdout.flush()
    });
    if !emitted {
        println!("{{}}");
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        model::{MemoryError, SaveInput},
        store::MemoryStore,
    };
    use super::*;

    #[test]
    fn code_hints_use_bounded_file_metadata_and_patch_headers_only() {
        let mut event: super::super::capture_model::CapturedEvent = serde_json::from_value(json!({
            "kind":"PostToolUse", "session_id":"hints", "payload":{
                "tool_name":"functions.apply_patch", "tool_input":{
                    "file_path":"src/lib.rs", "files":["src/lib.rs","src/other.rs"],
                    "text":"ignored body", "patch":"*** Update File: src/lib.rs\n+ignored body\n*** Move to: src/moved.rs\n*** Delete File: src/removed.rs"
                }
            }
        })).unwrap();
        assert_eq!(
            code_hints(&event),
            [
                "src/lib.rs",
                "src/other.rs",
                "src/moved.rs",
                "src/removed.rs"
            ]
        );
        event.payload["tool_input"] =
            json!({"files":(0..25).map(|n|format!("src/file{n}.rs")).collect::<Vec<_>>()});
        assert_eq!(code_hints(&event).len(), 16);
        event.payload["tool_input"] = json!({"path":"bad\u{0001}.rs"});
        assert!(code_hints(&event).is_empty());
        event.kind = "SessionStart".into();
        assert!(code_hints(&event).is_empty());
    }

    fn context_fixture() -> (tempfile::TempDir, Scope, PathBuf, Vec<u8>) {
        let directory = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(directory.path()).unwrap();
        let db = directory.path().join("memory.sqlite3");
        let mut store = MemoryStore::open(&db).unwrap();
        store
            .save(
                &scope,
                &SaveInput {
                    title: "Confirmed fixture context".into(),
                    text: "This isolated fixture confirms durable context.".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        drop(store);
        CaptureStore::open_for_hook(&db)
            .unwrap()
            .request_stop()
            .unwrap();
        let bytes = serde_json::to_vec(&json!({
            "hook_event_name":"SessionStart", "session_id":"dispatch-session",
            "cwd":scope.root(), "source":"startup", "event_id":"dispatch-start"
        }))
        .unwrap();
        (directory, scope, db, bytes)
    }

    fn admission_fixture() -> (tempfile::TempDir, Scope, PathBuf, Vec<u8>, CaptureStore) {
        let directory = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet", "--initial-branch=main"])
                .arg(directory.path())
                .status()
                .unwrap()
                .success()
        );
        let scope = Scope::resolve(directory.path()).unwrap();
        let db = directory.path().join("memory.sqlite3");
        let mut capture = CaptureStore::open_for_hook(&db).unwrap();
        capture.request_stop().unwrap();
        let bytes = serde_json::to_vec(&json!({
            "hook_event_name":"SessionStart", "session_id":"busy-admission",
            "cwd":scope.root(), "source":"startup", "event_id":"busy-start"
        }))
        .unwrap();
        (directory, scope, db, bytes, capture)
    }

    #[test]
    fn native_mcp_and_direct_hooks_preserve_capture_with_worker_stopped() {
        for mode in ["native", "direct", "command", "ipc"] {
            let (_directory, scope, db, bytes, capture) = admission_fixture();
            let ticket = capture.client_ticket();
            let mut emitted = 0;
            AUTOENSURE_ATTEMPTS.with(|attempts| attempts.set(0));
            let result = match mode {
                "native" | "direct" => hook_with_ack(
                    &db,
                    &scope,
                    &bytes,
                    if mode == "native" {
                        HookSource::HostMcp
                    } else {
                        HookSource::Mcp
                    },
                    Some(&ticket),
                    |_| {
                        emitted += 1;
                        Ok(())
                    },
                ),
                "command" => hook_with_ack(
                    &db,
                    &scope,
                    &bytes,
                    HookSource::Command,
                    Some(&ticket),
                    |_| {
                        emitted += 1;
                        Ok(())
                    },
                ),
                "ipc" => hook_with_store_ack(
                    &db,
                    &scope,
                    &bytes,
                    HookSource::Command,
                    Some(&ticket),
                    Some(capture),
                    |_| {
                        emitted += 1;
                        Ok(())
                    },
                ),
                _ => unreachable!(),
            };
            result.unwrap();
            assert_eq!(emitted, 1, "{mode}");
            assert_eq!(AUTOENSURE_ATTEMPTS.with(std::cell::Cell::get), 1, "{mode}");
            let conn = rusqlite::Connection::open(&db).unwrap();
            let retained = conn
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM capture_events),
                (SELECT COUNT(*) FROM codebase_jobs),(SELECT COUNT(*) FROM context_sessions)",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(retained, (1, 1, 1), "{mode}");
            let control = conn
                .query_row(
                    "SELECT enabled,stop_requested,pid FROM capture_worker_control WHERE id=1",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, bool>(0)?,
                            row.get::<_, bool>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(control, (false, true, None), "{mode}");
        }
    }

    #[test]
    fn bootstrap_respects_disabled_worker_and_capture_policy_without_admitting_work() {
        let (_directory, scope, db, bytes, capture) = admission_fixture();
        let before = capture.worker_control().unwrap();
        assert_eq!(hook_bootstrap(&db, &scope, &bytes).unwrap(), None);
        let after = capture.worker_control().unwrap();
        assert!(!before.enabled && before.stop_requested);
        assert!(!after.enabled && after.stop_requested && after.worker.is_none());
        // No admission means the lazy incremental queue schema must stay absent.
        let conn = rusqlite::Connection::open(&db).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT (SELECT COUNT(*) FROM capture_events)+(SELECT COUNT(*) FROM capture_jobs)
            +(SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='codebase_jobs')+(SELECT COUNT(*) FROM lifecycle_actors)",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            0
        );
        fs::create_dir(scope.root().join(".codex")).unwrap();
        fs::write(
            scope.root().join(".codex/memory.json"),
            r#"{"capture":{"enabled":false}}"#,
        )
        .unwrap();
        let untouched = scope.root().join("never-created.sqlite3");
        assert_eq!(hook_bootstrap(&untouched, &scope, &bytes).unwrap(), None);
        assert!(!untouched.exists());
    }

    #[test]
    fn bootstrap_rejects_invalid_scope_before_opening_the_database() {
        let (_directory, scope, _db, bytes, _capture) = admission_fixture();
        let other = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .arg(other.path())
                .status()
                .unwrap()
                .success()
        );
        let mut event: Value = serde_json::from_slice(&bytes).unwrap();
        event["cwd"] = json!(other.path());
        let untouched = scope.root().join("untrusted.sqlite3");
        assert!(hook_bootstrap(&untouched, &scope, &serde_json::to_vec(&event).unwrap()).is_err());
        assert!(hook_bootstrap(&untouched, &scope, b"not-json").is_err());
        assert!(!untouched.exists());
    }

    fn hold_writer(db: &Path, invalidate_epoch: bool) -> thread::JoinHandle<()> {
        let db = db.to_owned();
        let (locked, ready) = std::sync::mpsc::channel();
        let writer = thread::spawn(move || {
            let conn = rusqlite::Connection::open(db).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            locked.send(()).unwrap();
            thread::sleep(Duration::from_millis(200));
            if invalidate_epoch {
                conn.execute(
                    "UPDATE lifecycle_meta SET generation=generation+1 WHERE id=1",
                    [],
                )
                .unwrap();
            }
            conn.execute_batch("COMMIT").unwrap();
        });
        ready.recv().unwrap();
        writer
    }

    #[test]
    fn busy_capture_waits_for_a_short_writer_and_enqueues_without_reopening() {
        let (_directory, scope, db, bytes, capture) = admission_fixture();
        let ticket = capture.client_ticket();
        let writer = hold_writer(&db, false);
        let started = Instant::now();
        let admission = capture_retained_with_store(
            &db,
            &scope,
            &bytes,
            HookSource::Command,
            Some(&ticket),
            Some(capture),
        );
        let mut acknowledged = false;
        dispatch_context(&db, &scope, &bytes, admission, None, |_| {
            acknowledged = true;
            Ok(())
        })
        .unwrap();
        writer.join().unwrap();
        assert!(acknowledged);
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert!(started.elapsed() < Duration::from_secs(2));
        let conn = rusqlite::Connection::open(&db).unwrap();
        for table in ["capture_events", "codebase_jobs"] {
            assert_eq!(
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap(),
                1
            );
        }
        assert_eq!(
            conn.query_row("SELECT request_seq FROM codebase_jobs", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        for table in ["memories", "lifecycle_clients"] {
            assert_eq!(
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap(),
                0
            );
        }
    }

    #[test]
    fn hook_ingest_commits_code_work_before_a_postcommit_writer_can_exhaust_the_budget() {
        let (_directory, scope, db, bytes, mut capture) = admission_fixture();
        let Admission::Event(normalized) =
            events::normalize(&bytes, &CapturePolicy::default()).unwrap()
        else {
            panic!("The fixture must admit its capture event");
        };
        let ticket = capture.client_ticket();
        let started = Instant::now();
        let (_, codebase_error) = capture
            .ingest_hook_guarded(&scope, &normalized.event, Some(&ticket), &[])
            .unwrap();
        assert!(codebase_error.is_none());
        let conn = rusqlite::Connection::open(&db).unwrap();
        for table in ["capture_events", "codebase_jobs", "codebase_sessions"] {
            assert_eq!(
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row
                    .get::<_, i64>(0))
                    .unwrap(),
                1,
                "An independent reader must see capture and code intent together"
            );
        }
        thread::sleep(Duration::from_millis(900));
        let writer = hold_writer(&db, false);
        writer.join().unwrap();
        assert!(started.elapsed() >= ADMISSION_BUDGET);
        assert_eq!(
            conn.query_row(
                "SELECT requested,request_seq FROM codebase_jobs",
                [],
                |row| { Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?)) }
            )
            .unwrap(),
            (true, 1)
        );
        let mut acknowledgements = 0;
        dispatch_context(&db, &scope, &bytes, Ok(Some(capture)), None, |_| {
            acknowledgements += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(acknowledgements, 1);
        assert_eq!(
            conn.query_row(
                "SELECT requested,request_seq FROM codebase_jobs",
                [],
                |row| { Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?)) }
            )
            .unwrap(),
            (true, 1),
            "Context dispatch must preserve the committed intent without enqueueing again"
        );
    }

    #[test]
    fn atomic_hook_ingest_keeps_the_old_ticket_across_a_wait_and_purge() {
        let (_directory, scope, db, bytes, mut capture) = admission_fixture();
        let Admission::Event(normalized) =
            events::normalize(&bytes, &CapturePolicy::default()).unwrap()
        else {
            panic!("The fixture must admit its capture event");
        };
        let ticket = capture.client_ticket();
        let started = Instant::now();
        let deadline = started + ADMISSION_BUDGET;
        capture
            .ingest_hook_guarded(&scope, &normalized.event, Some(&ticket), &[])
            .unwrap();
        let writer = hold_writer(&db, true);
        let rejected = retry_busy(deadline, || {
            capture
                .ingest_hook_guarded(&scope, &normalized.event, Some(&ticket), &[])
                .map_err(Into::into)
        });
        writer.join().unwrap();
        assert_eq!(
            rejected
                .as_ref()
                .err()
                .unwrap()
                .downcast_ref::<MemoryError>(),
            Some(&MemoryError::Conflict)
        );
        assert!(started.elapsed() < ADMISSION_BUDGET);
        super::super::lifecycle::purge_project(&db, &scope, scope.id()).unwrap();
        super::super::lifecycle::reenable_project(&db, &scope, scope.id()).unwrap();
        let rejected = retry_busy(deadline, || {
            capture
                .ingest_hook_guarded(&scope, &normalized.event, Some(&ticket), &[])
                .map_err(Into::into)
        });
        assert_eq!(
            rejected
                .as_ref()
                .err()
                .unwrap()
                .downcast_ref::<MemoryError>(),
            Some(&MemoryError::Conflict)
        );
        let conn = rusqlite::Connection::open(&db).unwrap();
        for table in [
            "capture_events",
            "capture_sessions",
            "codebase_jobs",
            "memories",
        ] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?)",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            if exists {
                assert_eq!(
                    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .unwrap(),
                    0
                );
            }
        }
    }

    #[test]
    fn busy_capture_exhausts_one_total_budget_without_partial_admission() {
        let (_directory, scope, db, bytes, capture) = admission_fixture();
        let blocker = rusqlite::Connection::open(&db).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = Instant::now();
        let admission = capture_retained_with_store(
            &db,
            &scope,
            &bytes,
            HookSource::Command,
            None,
            Some(capture),
        );
        assert_eq!(
            admission
                .as_ref()
                .err()
                .unwrap()
                .downcast_ref::<MemoryError>(),
            Some(&MemoryError::Busy)
        );
        let mut acknowledged = false;
        dispatch_context(&db, &scope, &bytes, admission, None, |context| {
            assert!(context.is_none());
            acknowledged = true;
            Ok(())
        })
        .unwrap();
        assert!(acknowledged);
        assert!(started.elapsed() >= Duration::from_millis(900));
        assert!(started.elapsed() < Duration::from_secs(2));
        blocker.execute_batch("ROLLBACK").unwrap();
        for table in ["capture_events", "capture_sessions", "memories"] {
            assert_eq!(
                blocker
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn busy_capture_keeps_its_ticket_when_the_epoch_changes_during_the_wait() {
        let (_directory, scope, db, bytes, capture) = admission_fixture();
        let ticket = capture.client_ticket();
        let writer = hold_writer(&db, true);
        let started = Instant::now();
        let rejected = capture_retained_with_store(
            &db,
            &scope,
            &bytes,
            HookSource::Command,
            None,
            Some(capture),
        );
        writer.join().unwrap();
        assert_eq!(
            rejected
                .as_ref()
                .err()
                .unwrap()
                .downcast_ref::<MemoryError>(),
            Some(&MemoryError::Conflict)
        );
        assert!(started.elapsed() < ADMISSION_BUDGET);
        // A real purge/reenable also cannot turn the caller's old ticket into
        // a newly admitted one, even when a fresh hook connection can be opened.
        super::super::lifecycle::purge_project(&db, &scope, scope.id()).unwrap();
        super::super::lifecycle::reenable_project(&db, &scope, scope.id()).unwrap();
        let rejected = capture_retained(&db, &scope, &bytes, HookSource::Command, Some(&ticket));
        assert_eq!(
            rejected
                .as_ref()
                .err()
                .unwrap()
                .downcast_ref::<MemoryError>(),
            Some(&MemoryError::Conflict)
        );
        let conn = rusqlite::Connection::open(&db).unwrap();
        for table in ["capture_events", "capture_sessions", "memories"] {
            assert_eq!(
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap(),
                0
            );
        }
    }

    #[test]
    fn context_dispatcher_retains_success_and_skipped_admission_behavior() {
        for skipped in [false, true] {
            let (_directory, scope, db, mut bytes) = context_fixture();
            if skipped {
                let mut event: Value = serde_json::from_slice(&bytes).unwrap();
                event["cdx_mem_observer"] = json!(true);
                bytes = serde_json::to_vec(&event).unwrap();
            }
            let capture = capture_retained(&db, &scope, &bytes, HookSource::Command, None);
            assert_eq!(capture.as_ref().unwrap().is_none(), skipped);
            let mut emitted = false;
            let mut context = None;
            dispatch_context(&db, &scope, &bytes, capture, None, |value| {
                emitted = true;
                context = value.map(str::to_owned);
                Ok(())
            })
            .unwrap();
            assert!(emitted);
            assert_eq!(context.is_none(), skipped);
            let conn = rusqlite::Connection::open(&db).unwrap();
            let events: i64 = conn
                .query_row("SELECT COUNT(*) FROM capture_events", [], |r| r.get(0))
                .unwrap();
            assert_eq!(events, i64::from(!skipped));
            if skipped {
                let ledgers: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE name='context_meta'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(ledgers, 0);
            } else {
                assert!(context.unwrap().contains("Confirmed fixture context"));
            }
        }
    }

    #[test]
    fn rejected_capture_does_not_reopen_context_with_a_fresh_ticket() {
        let (_directory, scope, db, bytes) = context_fixture();
        let mut capture = CaptureStore::open_for_hook(&db).unwrap();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute(
                "UPDATE lifecycle_meta SET generation=generation+1 WHERE id=1",
                [],
            )
            .unwrap();
        let Admission::Event(normalized) =
            events::normalize(&bytes, &CapturePolicy::default()).unwrap()
        else {
            panic!("The fixture must admit its capture event");
        };
        let rejected = capture.ingest_guarded(&scope, &normalized.event, None);
        assert!(matches!(rejected, Err(MemoryError::Conflict)));
        let admission = rejected.map(|_| Some(capture)).map_err(Into::into);
        let mut emitted = false;
        dispatch_context(&db, &scope, &bytes, admission, None, |value| {
            assert!(value.is_none());
            emitted = true;
            Ok(())
        })
        .unwrap();
        assert!(emitted);
        let conn = rusqlite::Connection::open(&db).unwrap();
        for table in [
            "capture_events",
            "context_meta",
            "context_sessions",
            "context_deliveries",
        ] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?)",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            if exists {
                let count: i64 = conn
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap();
                assert_eq!(count, 0, "Rejected capture reached {table}");
            }
        }
    }

    #[test]
    fn context_configuration_keeps_capture_defaults_and_explicit_opt_out() {
        let directory = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(directory.path()).unwrap();
        let config = directory.path().join(".codex");
        fs::create_dir(&config).unwrap();
        for value in [
            json!({"context":{"enabled":false}}),
            json!({"context":{"enabled":true},"observer":{"enabled":false}}),
            json!({"codebase":{"enabled":false}}),
            json!({"codebase":{"enabled":true},"context":{"enabled":true},"observer":{"enabled":false}}),
        ] {
            fs::write(config.join("memory.json"), value.to_string()).unwrap();
            assert!(load_policy(&scope).unwrap().enabled);
        }
        fs::write(
            config.join("memory.json"),
            json!({"codebase":{"enabled":true},"unknown":true}).to_string(),
        )
        .unwrap();
        assert!(load_policy(&scope).is_err());
        fs::write(
            config.join("memory.json"),
            json!({"capture":{"enabled":false},"context":{"enabled":true}}).to_string(),
        )
        .unwrap();
        assert!(!load_policy(&scope).unwrap().enabled);
    }
}
