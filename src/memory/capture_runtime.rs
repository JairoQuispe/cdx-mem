//! Bounded admission shared by command hooks and the hidden MCP hook endpoint.
use super::{
    Scope,
    capture_store::CaptureStore,
    events::{self, Admission, CapturePolicy},
    worker,
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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
    } else if value.get("observer").is_some() || value.get("context").is_some() {
        if value.as_object().is_none_or(|o| {
            o.keys()
                .any(|k| !matches!(k.as_str(), "observer" | "context"))
        }) {
            return Err("Invalid capture configuration.".into());
        }
        return Ok(CapturePolicy::default());
    } else {
        value
    };
    serde_json::from_value(capture).map_err(|_| "Invalid capture configuration.".into())
}

pub fn capture_guarded(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    transport: &'static str,
    ticket: Option<&super::lifecycle::ClientTicket>,
) -> Result<()> {
    capture_retained(db, bound, bytes, transport, ticket).map(|_| ())
}

fn capture_retained(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    transport: &'static str,
    ticket: Option<&super::lifecycle::ClientTicket>,
) -> Result<Option<CaptureStore>> {
    let started = Instant::now();
    let policy = load_policy(bound)?;
    let normalized = match events::normalize(bytes, &policy)? {
        Admission::Event(event) => event,
        Admission::Skipped(reason) => {
            if super::env_var("CDX_MEM_CAPTURE_TRACE").as_deref() == Ok("1") {
                diagnostic(
                    db,
                    reason,
                    started.elapsed().as_secs_f64() * 1000.0,
                    transport,
                );
            }
            return Ok(None);
        }
    };
    let actual = Scope::resolve(&normalized.cwd)?;
    if actual.id() != bound.id() {
        return Err("Hook project differs from the trusted host project.".into());
    }
    // Register opt-in at server time before this event is admitted. Existing
    // backlog remains outside the activation epoch; hooks never infer.
    let mut capture = CaptureStore::open_for_hook(db)?;
    let admission_ticket = capture.client_ticket();
    let observer_policy = super::observer::load_policy(bound)?;
    if observer_policy.enabled {
        super::observer_store::ObserverStore::open_for_hook(db)?.configure_captured(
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
    }
    let receipt = capture.ingest_guarded(bound, &normalized.event, ticket)?;
    if worker::ensure_background_with_store(db, &capture).is_err() {
        diagnostic(
            db,
            "worker_start_failed",
            started.elapsed().as_secs_f64() * 1000.0,
            transport,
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
            transport,
        );
    }
    Ok(Some(capture))
}

fn dispatch_context(
    db: &Path,
    bound: &Scope,
    bytes: &[u8],
    capture: Result<Option<CaptureStore>>,
    emit: impl FnOnce(Option<&str>) -> std::io::Result<()>,
) -> Result<()> {
    match capture {
        // An admission error must never refresh a rejected lifecycle ticket.
        Err(_) => emit(None).map_err(Into::into),
        Ok(Some(capture)) => {
            super::context::handle_with_capture(db, bound, bytes, capture, emit).map_err(Into::into)
        }
        Ok(None) => super::context::handle_with_ack(db, bound, bytes, emit).map_err(Into::into),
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
    transport: &'static str,
    ticket: Option<&super::lifecycle::ClientTicket>,
    emit: impl FnOnce(Option<&str>) -> std::io::Result<()>,
) -> Result<()> {
    let started = Instant::now();
    let capture = capture_retained(db, bound, bytes, transport, ticket);
    if capture.is_err() {
        diagnostic(
            db,
            "capture_failed",
            started.elapsed().as_secs_f64() * 1000.0,
            transport,
        );
        eprintln!("cdx-mem: capture skipped; inspect capture status.");
    }
    let result = dispatch_context(db, bound, bytes, capture, emit);
    if result.is_err() {
        diagnostic(
            db,
            "context_failed",
            started.elapsed().as_secs_f64() * 1000.0,
            transport,
        );
        eprintln!("cdx-mem: automatic context unavailable; original operation continues.");
    }
    result
}

pub fn hook(db: &Path, bound: &Scope, bytes: &[u8]) {
    let event = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .unwrap_or(Value::Null);
    let mut emitted = false;
    let _ = hook_with_ack(db, bound, bytes, "command", None, |context| {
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

    #[test]
    fn context_dispatcher_retains_success_and_skipped_admission_behavior() {
        for skipped in [false, true] {
            let (_directory, scope, db, mut bytes) = context_fixture();
            if skipped {
                let mut event: Value = serde_json::from_slice(&bytes).unwrap();
                event["cdx_mem_observer"] = json!(true);
                bytes = serde_json::to_vec(&event).unwrap();
            }
            let capture = capture_retained(&db, &scope, &bytes, "command", None);
            assert_eq!(capture.as_ref().unwrap().is_none(), skipped);
            let mut emitted = false;
            let mut context = None;
            dispatch_context(&db, &scope, &bytes, capture, |value| {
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
        dispatch_context(&db, &scope, &bytes, admission, |value| {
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
        ] {
            fs::write(config.join("memory.json"), value.to_string()).unwrap();
            assert!(load_policy(&scope).unwrap().enabled);
        }
        fs::write(
            config.join("memory.json"),
            json!({"capture":{"enabled":false},"context":{"enabled":true}}).to_string(),
        )
        .unwrap();
        assert!(!load_policy(&scope).unwrap().enabled);
    }
}
