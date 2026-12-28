//! Durable observer attempts and atomic, evidence-linked memory consolidation.
use super::{
    capture_model::BatchPayload,
    model::{Memory, MemoryError, Result, SaveInput, SourceInput},
    observer_model::*,
    scope::Scope,
    store::{MemoryStore, read_active_memory},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const SCHEMA_V3: &str = "
CREATE TABLE observer_control (
 project_id TEXT PRIMARY KEY REFERENCES projects(id),enabled INTEGER NOT NULL,
 activation_ms INTEGER NOT NULL,activation_seq INTEGER NOT NULL DEFAULT 0,epoch INTEGER NOT NULL,pause_reason TEXT,limits TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE observer_runs (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id),epoch INTEGER NOT NULL,
 kind TEXT NOT NULL,limits TEXT NOT NULL,created_at_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE observer_jobs (
 id TEXT PRIMARY KEY,batch_id TEXT NOT NULL UNIQUE REFERENCES capture_batches(id),
 project_id TEXT NOT NULL REFERENCES projects(id),epoch INTEGER NOT NULL,run_id TEXT NOT NULL REFERENCES observer_runs(id),
 state TEXT NOT NULL CHECK(state IN ('awaiting_provider','pending','running','completed','paused_budget','needs_recovery','expired','failed')),
 created_at_ms INTEGER NOT NULL,expires_at_ms INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,
 claim_token TEXT,lease_until_ms INTEGER,attempt_id TEXT,reason TEXT,targets TEXT NOT NULL DEFAULT '[]',receipt TEXT
) WITHOUT ROWID;
CREATE INDEX observer_job_scope ON observer_jobs(project_id,state,created_at_ms,id);
CREATE UNIQUE INDEX observer_one_running ON observer_jobs((1)) WHERE state='running';
CREATE TABLE observer_attempts (
 id TEXT PRIMARY KEY,job_id TEXT NOT NULL REFERENCES observer_jobs(id),project_id TEXT NOT NULL REFERENCES projects(id),run_id TEXT NOT NULL REFERENCES observer_runs(id),
 token TEXT NOT NULL UNIQUE,state TEXT NOT NULL,created_at_ms INTEGER NOT NULL,dispatched_at_ms INTEGER,finished_at_ms INTEGER,
 reserved_input INTEGER NOT NULL,reserved_output INTEGER NOT NULL,input_tokens INTEGER,cached_input_tokens INTEGER,output_tokens INTEGER,
 output_hash BLOB,metadata TEXT NOT NULL DEFAULT '{}'
) WITHOUT ROWID;
CREATE INDEX observer_attempt_budget ON observer_attempts(project_id,created_at_ms,state);
CREATE TABLE observer_job_memory_refs (
 job_id TEXT NOT NULL REFERENCES observer_jobs(id),memory_id TEXT NOT NULL REFERENCES memories(id),
 PRIMARY KEY(job_id,memory_id)
) WITHOUT ROWID;
CREATE TABLE observer_memory_evidence (
 memory_id TEXT NOT NULL REFERENCES memories(id),event_id TEXT NOT NULL REFERENCES capture_events(id),
 job_id TEXT NOT NULL REFERENCES observer_jobs(id),quote TEXT NOT NULL,
 PRIMARY KEY(memory_id,event_id,job_id)
) WITHOUT ROWID;
CREATE TABLE observer_evidence_blocks (
 project_id TEXT NOT NULL REFERENCES projects(id),event_id TEXT NOT NULL REFERENCES capture_events(id),
 PRIMARY KEY(project_id,event_id)
) WITHOUT ROWID;
CREATE TABLE observer_content_keys (
 project_id TEXT NOT NULL REFERENCES projects(id),content_hash BLOB NOT NULL,
 memory_id TEXT NOT NULL REFERENCES memories(id),blocked INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(project_id,content_hash)
) WITHOUT ROWID;
CREATE TRIGGER observer_batch_invalidated AFTER UPDATE OF state ON capture_batches WHEN new.state='expired' BEGIN
 UPDATE observer_control SET pause_reason='unknown' WHERE project_id=new.project_id AND EXISTS
 (SELECT 1 FROM observer_jobs o JOIN observer_attempts a ON a.id=o.attempt_id WHERE o.batch_id=new.id AND a.state='dispatched');
 UPDATE observer_jobs SET state='paused_budget',reason='unknown' WHERE project_id=new.project_id AND state='pending'
 AND EXISTS(SELECT 1 FROM observer_control c WHERE c.project_id=new.project_id AND c.pause_reason='unknown');
 UPDATE observer_attempts SET state=CASE WHEN state='dispatched' THEN 'unknown' ELSE 'cancelled' END
 WHERE job_id IN(SELECT id FROM observer_jobs WHERE batch_id=new.id) AND state IN('reserved','dispatched');
 UPDATE observer_jobs SET state='expired',targets='[]',claim_token=NULL,lease_until_ms=NULL
 WHERE batch_id=new.id AND state!='completed';
END;
";

const TTL_MS: i64 = 300_000;
const HOUR_MS: i64 = 3_600_000;
const MAX_RESPONSE: usize = 32 * 1024;

type CompletionRow = (
    String,
    String,
    Option<String>,
    Option<i64>,
    i64,
    String,
    Option<String>,
    Option<String>,
    u64,
);
type InspectionRow = (
    String,
    String,
    i64,
    i64,
    i64,
    Option<String>,
    Option<String>,
);
type AttemptUsageRow = (String, String, Option<i64>, Option<i64>, Option<i64>);
type ControlRow = (bool, i64, i64, u64, Option<String>, String);

pub struct ObserverStore {
    conn: Connection,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}
fn sql_i64(value: u64) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| MemoryError::InvalidInput("An observer counter exceeds its supported range."))
}
fn unsigned(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    u64::try_from(row.get::<_, i64>(index)?).map_err(|_| rusqlite::Error::InvalidQuery)
}
fn json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|_| MemoryError::Storage)
}
fn parse<T: DeserializeOwned>(value: &str) -> Result<T> {
    serde_json::from_str(value).map_err(|_| MemoryError::Storage)
}
fn opaque(domain: &str, parts: &[&[u8]]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(domain.as_bytes());
    for part in parts {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("obs_{}", &hash.finalize().to_hex()[..32])
}
fn nonce(conn: &Connection) -> Result<String> {
    Ok(conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?)
}
fn valid_id(id: &str) -> bool {
    id.len() == 36
        && ["obs_", "bat_", "evt_", "mem_"]
            .iter()
            .any(|prefix| id.starts_with(prefix))
        && id[4..].bytes().all(|b| b.is_ascii_hexdigit())
}
fn valid_limits(limits: &ObserverLimits) -> Result<()> {
    if !(1..=100).contains(&limits.max_calls)
        || !(1..=1_000_000).contains(&limits.max_input_tokens)
        || !(1..=1_000_000).contains(&limits.max_output_tokens)
        || !(1..=32_000).contains(&limits.per_call_output_tokens)
        || u64::from(limits.per_call_output_tokens) > limits.max_output_tokens
    {
        return Err(MemoryError::InvalidInput(
            "Observer limits are outside their supported range.",
        ));
    }
    Ok(())
}
fn enum_value<T: DeserializeOwned>(value: &str) -> Result<T> {
    serde_json::from_value(Value::String(value.to_owned())).map_err(|_| MemoryError::Storage)
}
fn control(conn: &Connection, scope: &Scope) -> Result<ObserverControl> {
    control_for_project(conn, scope.id())
}
fn control_for_project(conn: &Connection, project: &str) -> Result<ObserverControl> {
    let row:Option<ControlRow>=conn.query_row("SELECT enabled,activation_ms,activation_seq,epoch,pause_reason,limits FROM observer_control WHERE project_id=?",[project],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,unsigned(r,3)?,r.get(4)?,r.get(5)?))).optional()?;
    if let Some((enabled, activation_ms, activation_seq, epoch, pause_reason, limits)) = row {
        Ok(ObserverControl {
            enabled,
            activation_ms,
            activation_seq,
            epoch,
            pause_reason: pause_reason.map(|v| enum_value(&v)).transpose()?,
            limits: parse(&limits)?,
        })
    } else {
        Ok(ObserverControl {
            enabled: false,
            activation_ms: 0,
            activation_seq: 0,
            epoch: 0,
            pause_reason: None,
            limits: ObserverLimits::default(),
        })
    }
}
fn run_id(scope: &Scope, epoch: u64) -> String {
    opaque(
        "codex-memory/observer-run/v1",
        &[scope.id().as_bytes(), &epoch.to_le_bytes()],
    )
}
fn pause(conn: &Connection, project: &str, reason: ObserverFailure) -> Result<()> {
    conn.execute(
        "UPDATE observer_control SET pause_reason=? WHERE project_id=?",
        params![reason.as_str(), project],
    )?;
    conn.execute("UPDATE observer_jobs SET state='paused_budget',reason=? WHERE project_id=? AND state='pending'",params![reason.as_str(),project])?;
    Ok(())
}
fn source_valid(conn: &Connection, batch: &str, now: i64) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM capture_batches b WHERE b.id=?1 AND b.state='awaiting_provider' AND b.expires_at_ms>?2
 AND NOT EXISTS(SELECT 1 FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE je.job_id=b.job_id AND (e.content_cleared=1 OR e.expires_at_ms<=?2)))",params![batch,now],|r|r.get(0))?)
}

fn contains_visible(value: &Value, quote: &str) -> bool {
    match value {
        Value::String(text) => text.contains(quote),
        Value::Array(values) => values.iter().any(|v| contains_visible(v, quote)),
        Value::Object(values) => values.values().any(|v| contains_visible(v, quote)),
        _ => false,
    }
}
fn validate_usage(usage: &ProviderUsage) -> Result<()> {
    if [
        usage.input_tokens,
        usage.cached_input_tokens,
        usage.output_tokens,
    ]
    .into_iter()
    .flatten()
    .any(|n| n > 1_000_000_000)
        || matches!((usage.cached_input_tokens,usage.input_tokens),(Some(c),Some(i)) if c>i)
    {
        return Err(MemoryError::InvalidInput("Provider usage is invalid."));
    }
    Ok(())
}
fn store_usage(
    conn: &Connection,
    attempt: &str,
    state: &str,
    usage: &ProviderUsage,
    now: i64,
) -> Result<()> {
    conn.execute("UPDATE observer_attempts SET state=?,finished_at_ms=?,input_tokens=?,cached_input_tokens=?,output_tokens=? WHERE id=?",params![state,now,usage.input_tokens.map(sql_i64).transpose()?,usage.cached_input_tokens.map(sql_i64).transpose()?,usage.output_tokens.map(sql_i64).transpose()?,attempt])?;
    Ok(())
}

fn candidate_input(
    conn: &Connection,
    scope: &Scope,
    batch: &str,
    candidate: &ObserverCandidate,
    now: i64,
) -> Result<(SaveInput, bool)> {
    if !(1..=16).contains(&candidate.evidence_event_ids.len())
        || candidate.evidence_quotes.len() != candidate.evidence_event_ids.len()
    {
        return Err(MemoryError::InvalidInput(
            "Every observation requires one to sixteen event IDs and exact quotes.",
        ));
    }
    let mut ids = HashSet::new();
    for id in &candidate.evidence_event_ids {
        if !valid_id(id) || !id.starts_with("evt_") || !ids.insert(id.as_str()) {
            return Err(MemoryError::InvalidInput(
                "Observation evidence identifiers are invalid or repeated.",
            ));
        }
    }
    let mut seen = HashSet::new();
    let mut first = None;
    let mut blocked = false;
    for citation in &candidate.evidence_quotes {
        if !ids.contains(citation.event_id.as_str())
            || !seen.insert(citation.event_id.as_str())
            || citation.quote.trim().is_empty()
            || citation.quote.len() > 512
            || citation
                .quote
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
        {
            return Err(MemoryError::InvalidInput(
                "Observation evidence quotes are invalid.",
            ));
        }
        let source:Option<(String,bool)>=conn.query_row("SELECT e.body,EXISTS(SELECT 1 FROM observer_evidence_blocks x WHERE x.project_id=e.project_id AND x.event_id=e.id)
    FROM capture_batches b JOIN capture_job_events je ON je.job_id=b.job_id JOIN capture_events e ON e.id=je.event_id
    WHERE b.id=? AND b.project_id=? AND e.id=? AND e.project_id=? AND e.content_cleared=0 AND e.expires_at_ms>?",
    params![batch,scope.id(),citation.event_id,scope.id(),now],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (body, is_blocked) = source.ok_or(MemoryError::InvalidInput(
            "An evidence event is unavailable in this batch.",
        ))?;
        let event: super::capture_model::CapturedEvent = parse(&body)?;
        if !contains_visible(&event.payload, &citation.quote) {
            return Err(MemoryError::InvalidInput(
                "An evidence quote does not occur in its visible event.",
            ));
        }
        blocked |= is_blocked;
        if first.is_none() {
            first = Some(SourceInput {
                session_id: Some(event.session_id),
                event_id: Some(citation.event_id.clone()),
                agent_id: event.agent_id,
                evidence: Some(citation.quote.clone()),
            });
        }
    }
    Ok((
        SaveInput {
            scope: None,
            kind: candidate.kind,
            title: candidate.title.clone(),
            text: candidate.text.clone(),
            files: candidate.files.clone(),
            concepts: Vec::new(),
            relations: Vec::new(),
            source: first,
            idempotency_key: None,
        },
        blocked,
    ))
}

fn link_evidence(
    conn: &Connection,
    memory: &str,
    job: &str,
    candidate: &ObserverCandidate,
) -> Result<()> {
    for quote in &candidate.evidence_quotes {
        conn.execute(
            "INSERT OR IGNORE INTO capture_memory_refs(event_id,memory_id) VALUES(?,?)",
            params![quote.event_id, memory],
        )?;
        conn.execute("INSERT OR IGNORE INTO observer_memory_evidence(memory_id,event_id,job_id,quote) SELECT ?1,?2,?3,?4 WHERE (SELECT COUNT(*) FROM observer_memory_evidence WHERE memory_id=?1)<16",params![memory,quote.event_id,job,quote.quote])?;
    }
    Ok(())
}

fn literal_batch_query(payload: &BatchPayload) -> String {
    fn visible(value: &Value, text: &mut String) {
        match value {
            Value::String(v) => {
                text.push_str(v);
                text.push('\n');
            }
            Value::Array(v) => {
                for item in v {
                    visible(item, text)
                }
            }
            Value::Object(v) => {
                for item in v.values() {
                    visible(item, text)
                }
            }
            _ => (),
        }
    }
    let mut text = String::new();
    if let Some(prompt) = &payload.context.prompt {
        visible(prompt, &mut text);
    }
    for event in &payload.events {
        visible(&event.event.payload, &mut text);
    }
    let mut seen = HashSet::new();
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3 && word.len() <= 48)
        .filter(|word| seen.insert(*word))
        .take(16)
        .map(|word| format!("\"{word}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub(super) fn content_hash(
    kind: &str,
    title: &str,
    text: &str,
    files: &[String],
) -> Result<Vec<u8>> {
    let mut files = files.to_vec();
    files.sort();
    files.dedup();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(blake3::hash(json(&(kind, title, text, files))?.as_bytes())
        .as_bytes()
        .to_vec())
}

impl ObserverStore {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            conn: MemoryStore::open(path)?.into_connection(),
        })
    }
    pub fn open_for_hook(path: &Path) -> Result<Self> {
        Ok(Self {
            conn: MemoryStore::open_for_capture(path)?.into_connection(),
        })
    }

    pub fn configured_projects(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut statement=self.conn.prepare("SELECT p.id,p.root FROM projects p JOIN observer_control c ON c.project_id=p.id WHERE c.enabled=1 OR EXISTS(SELECT 1 FROM observer_jobs o WHERE o.project_id=p.id AND o.state='running') ORDER BY p.id")?;
        Ok(statement
            .query_map([], |r| {
                Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?)))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn record_provider(
        &mut self,
        scope: &Scope,
        id: &str,
        token: &str,
        metadata: &Value,
    ) -> Result<()> {
        let fields = metadata.as_object().ok_or(MemoryError::InvalidInput(
            "Provider metadata must be a bounded object.",
        ))?;
        if json(metadata)?.len() > 4096 {
            return Err(MemoryError::InvalidInput(
                "Provider metadata exceeds four KiB.",
            ));
        }
        for (key, value) in fields {
            let valid = match key.as_str() {
                "provider" | "model" | "codex_version" | "version" => {
                    value.as_str().is_some_and(|s| {
                        s.len() <= 160
                            && !s.chars().any(char::is_control)
                            && !super::store::redact_visible(s).1
                    })
                }
                "pid" => value
                    .as_u64()
                    .is_some_and(|n| n > 0 && u32::try_from(n).is_ok()),
                "birth" => value.as_u64().is_some_and(|n| n > 0),
                "isolation_verified" | "retries_disabled" => value.is_boolean(),
                "tool_count" => value.as_u64() == Some(0),
                "instruction_sources" | "mcp_servers" => {
                    value.as_array().is_some_and(Vec::is_empty)
                }
                _ => false,
            };
            if !valid {
                return Err(MemoryError::InvalidInput(
                    "Provider metadata contains an unsupported field or value.",
                ));
            }
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::lifecycle::guard_job(&tx, scope, id, token)?;
        let changed=tx.execute("UPDATE observer_attempts SET metadata=?1 WHERE token=?2 AND state='reserved' AND(metadata='{}' OR metadata=?1) AND job_id IN(SELECT id FROM observer_jobs WHERE project_id=?3 AND id=?4 AND state='running' AND claim_token=?2)",params![json(metadata)?,token,scope.id(),id])?;
        if changed != 1 {
            return Err(MemoryError::Conflict);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn configure(
        &mut self,
        scope: &Scope,
        enabled: bool,
        activation_ms: i64,
        limits: &ObserverLimits,
    ) -> Result<ObserverControl> {
        self.configure_guarded(scope, enabled, activation_ms, limits, None, None)
    }
    pub fn configure_captured(
        &mut self,
        scope: &Scope,
        enabled: bool,
        activation_ms: i64,
        limits: &ObserverLimits,
        ticket: Option<&super::lifecycle::ClientTicket>,
        actor: (&str, Option<&str>),
    ) -> Result<ObserverControl> {
        self.configure_guarded(scope, enabled, activation_ms, limits, ticket, Some(actor))
    }
    fn configure_guarded(
        &mut self,
        scope: &Scope,
        enabled: bool,
        activation_ms: i64,
        limits: &ObserverLimits,
        ticket: Option<&super::lifecycle::ClientTicket>,
        actor: Option<(&str, Option<&str>)>,
    ) -> Result<ObserverControl> {
        valid_limits(limits)?;
        if activation_ms < 0 {
            return Err(MemoryError::InvalidInput(
                "The observer activation timestamp is invalid.",
            ));
        }
        self.conn
            .busy_timeout(std::time::Duration::from_millis(25))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::lifecycle::guard_current(&tx, scope, true)?;
        if let Some(ticket) = ticket {
            ticket.in_connection(&tx, scope, true)?;
        }
        if let Some((session, agent)) = actor {
            super::lifecycle::guard_actor(&tx, scope, session, agent, true)?;
        }
        let mut previous = control(&tx, scope)?;
        tx.execute("INSERT INTO projects(id,root,scope_policy,created_at) VALUES(?,?,?,?) ON CONFLICT(id) DO UPDATE SET root=excluded.root",params![scope.id(),scope.root().to_string_lossy(),scope.policy(),now_ms()/1000])?;
        if enabled && !previous.enabled {
            previous.activation_ms = activation_ms;
            previous.activation_seq = tx.query_row(
                "SELECT COALESCE(MAX(seq),0) FROM capture_events WHERE project_id=?",
                [scope.id()],
                |r| r.get(0),
            )?;
            previous.epoch = previous.epoch.checked_add(1).ok_or(MemoryError::Conflict)?;
        }
        previous.enabled = enabled;
        previous.limits = limits.clone();
        tx.execute("INSERT INTO observer_control(project_id,enabled,activation_ms,activation_seq,epoch,pause_reason,limits) VALUES(?,?,?,?,?,?,?)
   ON CONFLICT(project_id) DO UPDATE SET enabled=excluded.enabled,activation_ms=excluded.activation_ms,activation_seq=excluded.activation_seq,epoch=excluded.epoch,limits=excluded.limits",
   params![scope.id(),enabled,previous.activation_ms,previous.activation_seq,sql_i64(previous.epoch)?,previous.pause_reason.map(ObserverFailure::as_str),json(limits)?])?;
        tx.execute("INSERT OR IGNORE INTO observer_runs(id,project_id,epoch,kind,limits,created_at_ms) VALUES(?,?,?,'automatic',?,?)",params![run_id(scope,previous.epoch),scope.id(),sql_i64(previous.epoch)?,json(limits)?,now_ms()])?;
        if !enabled {
            tx.execute("UPDATE observer_jobs SET state='paused_budget' WHERE project_id=? AND state='pending'",[scope.id()])?;
        }
        tx.commit()?;
        Ok(previous)
    }

    pub fn resume(
        &mut self,
        scope: &Scope,
        activation_ms: i64,
        limits: &ObserverLimits,
    ) -> Result<ObserverControl> {
        valid_limits(limits)?;
        if activation_ms < 0 {
            return Err(MemoryError::InvalidInput(
                "The observer activation timestamp is invalid.",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::lifecycle::guard_current(&tx, scope, true)?;
        let previous = control(&tx, scope)?;
        if previous.epoch == 0 {
            return Err(MemoryError::Conflict);
        }
        let running: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM observer_jobs WHERE project_id=? AND state='running')",
            [scope.id()],
            |r| r.get(0),
        )?;
        if running {
            return Err(MemoryError::Conflict);
        }
        let epoch = previous.epoch.checked_add(1).ok_or(MemoryError::Conflict)?;
        tx.execute(
            "UPDATE observer_jobs SET state='paused_budget' WHERE project_id=? AND state='pending'",
            [scope.id()],
        )?;
        let activation_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq),0) FROM capture_events WHERE project_id=?",
            [scope.id()],
            |r| r.get(0),
        )?;
        tx.execute("UPDATE observer_control SET enabled=1,activation_ms=?,activation_seq=?,epoch=?,pause_reason=NULL,limits=? WHERE project_id=?",params![activation_ms,activation_seq,sql_i64(epoch)?,json(limits)?,scope.id()])?;
        tx.execute("INSERT INTO observer_runs(id,project_id,epoch,kind,limits,created_at_ms) VALUES(?,?,?,'automatic',?,?)",params![run_id(scope,epoch),scope.id(),sql_i64(epoch)?,json(limits)?,now_ms()])?;
        tx.commit()?;
        Ok(ObserverControl {
            enabled: true,
            activation_ms,
            activation_seq,
            epoch,
            pause_reason: None,
            limits: limits.clone(),
        })
    }

    pub fn enqueue(&mut self, scope: &Scope, limit: usize) -> Result<u64> {
        self.enqueue_at(scope, limit, now_ms())
    }
    fn enqueue_at(&mut self, scope: &Scope, limit: usize, now: i64) -> Result<u64> {
        if !(1..=100).contains(&limit) {
            return Err(MemoryError::InvalidInput(
                "The observer queue limit must be between one and 100.",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::lifecycle::guard_current(&tx, scope, true)?;
        let policy = control(&tx, scope)?;
        if !policy.enabled || policy.pause_reason.is_some() {
            return Ok(0);
        }
        let batches = {
            let mut statement=tx.prepare("SELECT b.id,MIN(b.expires_at_ms,COALESCE((SELECT MIN(e.expires_at_ms) FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE je.job_id=b.job_id),b.expires_at_ms))
   FROM capture_batches b WHERE b.project_id=?1 AND b.state='awaiting_provider' AND b.expires_at_ms>?2
   AND NOT EXISTS(SELECT 1 FROM observer_jobs o WHERE o.batch_id=b.id)
   AND NOT EXISTS(SELECT 1 FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE je.job_id=b.job_id AND(e.content_cleared=1 OR e.expires_at_ms<=?2))
   AND EXISTS(SELECT 1 FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE je.job_id=b.job_id AND e.received_at_ms>=?3 AND e.seq>?4 AND e.kind IN ('UserPromptSubmit','PostToolUse','Stop','SubagentStop'))
   ORDER BY b.prepared_at_ms,b.id LIMIT ?5")?;
            statement
                .query_map(
                    params![
                        scope.id(),
                        now,
                        policy.activation_ms,
                        policy.activation_seq,
                        limit as i64
                    ],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (batch, expires) in &batches {
            let id = opaque(
                "codex-memory/observer-job/v1",
                &[scope.id().as_bytes(), batch.as_bytes()],
            );
            tx.execute("INSERT INTO observer_jobs(id,batch_id,project_id,epoch,run_id,state,created_at_ms,expires_at_ms) VALUES(?,?,?,?,?,'pending',?,?)",params![id,batch,scope.id(),sql_i64(policy.epoch)?,run_id(scope,policy.epoch),now,(*expires).min(now.saturating_add(TTL_MS))])?;
        }
        tx.commit()?;
        Ok(batches.len() as u64)
    }

    pub fn claim(
        &mut self,
        scope: &Scope,
        lease_seconds: u64,
    ) -> Result<Option<ClaimedObservation>> {
        self.claim_at(scope, lease_seconds, now_ms())
    }
    fn claim_at(
        &mut self,
        scope: &Scope,
        lease_seconds: u64,
        now: i64,
    ) -> Result<Option<ClaimedObservation>> {
        if !(1..=300).contains(&lease_seconds) {
            return Err(MemoryError::InvalidInput(
                "Observer leases must be between one and 300 seconds.",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::lifecycle::guard_current(&tx, scope, true)?;
        let policy = control(&tx, scope)?;
        if !policy.enabled || policy.pause_reason.is_some() {
            return Ok(None);
        }
        let busy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM observer_jobs WHERE state='running')",
            [],
            |r| r.get(0),
        )?;
        if busy {
            return Ok(None);
        }
        let row:Option<(String,String,i64,String,String,String)>=tx.query_row("SELECT o.id,o.batch_id,o.expires_at_ms,b.payload,o.run_id,r.limits FROM observer_jobs o JOIN capture_batches b ON b.id=o.batch_id JOIN observer_runs r ON r.id=o.run_id
    WHERE o.project_id=? AND o.epoch=? AND o.state='pending' AND o.expires_at_ms>? ORDER BY o.created_at_ms,o.id LIMIT 1",
    params![scope.id(),sql_i64(policy.epoch)?,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
        let Some((id, batch_id, expires_at_ms, body, run, run_limits)) = row else {
            return Ok(None);
        };
        let run_limits: ObserverLimits = parse(&run_limits)?;
        if !source_valid(&tx, &batch_id, now)? {
            tx.execute(
                "UPDATE observer_jobs SET state='expired',targets='[]' WHERE id=?",
                [&id],
            )?;
            tx.commit()?;
            return Ok(None);
        }
        let payload: BatchPayload = parse(&body)?;
        let git = super::branches::bind(&tx, scope)?;
        if payload.context.branch != git.current
            || payload.context.branch_generation
                != super::branches::generation(&tx, scope.id(), git.current.as_deref())?
            || payload.events.iter().any(|event| {
                event.event.branch != payload.context.branch
                    || event.event.branch_generation != payload.context.branch_generation
            })
        {
            tx.execute("UPDATE observer_jobs SET state='expired',targets='[]',reason='branch_changed' WHERE id=?", [&id])?;
            tx.commit()?;
            return Ok(None);
        }
        let mut consolidation_candidates = Vec::new();
        let mut characters = body.chars().count();
        let expression = literal_batch_query(&payload);
        let ids = if expression.is_empty() {
            Vec::new()
        } else {
            let mut s=tx.prepare("SELECT m.id FROM memory_fts JOIN visible_memories m ON m.id=memory_fts.memory_id WHERE memory_fts MATCH ? AND m.project_id=? AND m.state='active' AND m.branch IS ? ORDER BY bm25(memory_fts,0.0,0.0,4.0,1.0),m.created_at DESC,m.id LIMIT 10")?;
            s.query_map(params![expression, scope.id(), git.current], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
        };
        for target in ids {
            if let Some(memory) = read_active_memory(&tx, scope, &target)? {
                let size = json(&memory)?.chars().count();
                if characters + size <= 18_000 && consolidation_candidates.len() < 5 {
                    characters += size;
                    consolidation_candidates.push(memory);
                }
            }
        }
        let input = characters.div_ceil(3) as u64 + 512;
        let (calls,used_input,used_output):(u64,u64,u64)=tx.query_row("SELECT COUNT(*),COALESCE(SUM(COALESCE(input_tokens,reserved_input)),0),COALESCE(SUM(COALESCE(output_tokens,reserved_output)),0)
    FROM observer_attempts WHERE project_id=? AND COALESCE(dispatched_at_ms,created_at_ms)>? AND state!='cancelled'",params![scope.id(),now.saturating_sub(HOUR_MS)],|r|Ok((unsigned(r,0)?,unsigned(r,1)?,unsigned(r,2)?)))?;
        let(run_calls,run_input,run_output):(u64,u64,u64)=tx.query_row("SELECT COUNT(*),COALESCE(SUM(COALESCE(input_tokens,reserved_input)),0),COALESCE(SUM(COALESCE(output_tokens,reserved_output)),0) FROM observer_attempts WHERE run_id=? AND state!='cancelled'",[&run],|r|Ok((unsigned(r,0)?,unsigned(r,1)?,unsigned(r,2)?)))?;
        let output_limit = policy
            .limits
            .per_call_output_tokens
            .min(run_limits.per_call_output_tokens);
        if calls >= u64::from(policy.limits.max_calls)
            || used_input.saturating_add(input) > policy.limits.max_input_tokens
            || used_output.saturating_add(u64::from(policy.limits.per_call_output_tokens))
                > policy.limits.max_output_tokens
        {
            pause(&tx, scope.id(), ObserverFailure::Budget)?;
            tx.commit()?;
            return Ok(None);
        }
        if run_calls >= u64::from(run_limits.max_calls)
            || run_input.saturating_add(input) > run_limits.max_input_tokens
            || run_output.saturating_add(u64::from(output_limit)) > run_limits.max_output_tokens
        {
            pause(&tx, scope.id(), ObserverFailure::Budget)?;
            tx.commit()?;
            return Ok(None);
        }
        let claim_token = nonce(&tx)?;
        let attempt_id = opaque(
            "codex-memory/observer-attempt/v1",
            &[id.as_bytes(), claim_token.as_bytes()],
        );
        let lease_until_ms = now
            .saturating_add((lease_seconds as i64) * 1000)
            .min(expires_at_ms);
        let context_prompt_event_id=tx.query_row("SELECT e.id FROM capture_batches b JOIN capture_job_events je ON je.job_id=b.job_id JOIN capture_events e ON e.id=je.event_id
    WHERE b.id=? AND e.kind='UserPromptSubmit' ORDER BY e.seq DESC LIMIT 1",[&batch_id],|r|r.get(0)).optional()?;
        tx.execute("INSERT INTO observer_attempts(id,job_id,project_id,run_id,token,state,created_at_ms,reserved_input,reserved_output) VALUES(?,?,?,?,?,'reserved',?,?,?)",
    params![attempt_id,id,scope.id(),run,claim_token,now,sql_i64(input)?,output_limit])?;
        tx.execute("UPDATE observer_jobs SET state='running',claim_token=?,lease_until_ms=?,attempt_id=?,attempts=attempts+1,targets=?,reason=NULL WHERE id=?",
    params![claim_token,lease_until_ms,attempt_id,json(&consolidation_candidates)?,id])?;
        for memory in &consolidation_candidates {
            tx.execute(
                "INSERT OR IGNORE INTO observer_job_memory_refs(job_id,memory_id) VALUES(?,?)",
                params![id, memory.id],
            )?;
        }
        super::lifecycle::bind_job(&tx, scope, &id, &claim_token)?;
        tx.commit()?;
        Ok(Some(ClaimedObservation {
            id,
            batch_id,
            project_id: scope.id().to_owned(),
            claim_token,
            attempt_id,
            lease_until_ms,
            expires_at_ms,
            payload,
            context_prompt_event_id,
            consolidation_candidates,
            max_output_tokens: output_limit,
        }))
    }

    pub fn mark_dispatched(&mut self, scope: &Scope, id: &str, token: &str) -> Result<()> {
        self.mark_dispatched_at(scope, id, token, now_ms())
    }
    fn mark_dispatched_at(&mut self, scope: &Scope, id: &str, token: &str, now: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::lifecycle::guard_job(&tx, scope, id, token)?;
        let policy = control(&tx, scope)?;
        let row:Option<(String,String)>=tx.query_row("SELECT batch_id,attempt_id FROM observer_jobs WHERE project_id=? AND id=? AND state='running' AND claim_token=? AND lease_until_ms>? AND expires_at_ms>? AND epoch=?",
    params![scope.id(),id,token,now,now,sql_i64(policy.epoch)?],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (batch, attempt) = row.ok_or(MemoryError::Conflict)?;
        let git = super::branches::bind(&tx, scope)?;
        let body: String = tx.query_row(
            "SELECT payload FROM capture_batches WHERE id=?",
            [&batch],
            |r| r.get(0),
        )?;
        let source: BatchPayload = parse(&body)?;
        if source.context.branch != git.current
            || source.context.branch_generation
                != super::branches::generation(&tx, scope.id(), git.current.as_deref())?
            || source.events.iter().any(|e| {
                e.event.branch != source.context.branch
                    || e.event.branch_generation != source.context.branch_generation
            })
        {
            return Err(MemoryError::Conflict);
        }
        let worker_allowed: bool = tx.query_row(
            "SELECT enabled=1 AND stop_requested=0 FROM capture_worker_control WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        if !policy.enabled
            || policy.pause_reason.is_some()
            || !worker_allowed
            || !source_valid(&tx, &batch, now)?
        {
            return Err(MemoryError::Conflict);
        }
        if tx.execute("UPDATE observer_attempts SET state='dispatched',dispatched_at_ms=? WHERE id=? AND token=? AND state='reserved' AND json_extract(metadata,'$.isolation_verified')=1",params![now,attempt,token])?!=1{return Err(MemoryError::Conflict);}
        tx.commit()?;
        Ok(())
    }

    pub fn complete(
        &mut self,
        scope: &Scope,
        id: &str,
        token: &str,
        output: &ObservationOutput,
        usage: &ProviderUsage,
    ) -> Result<ObservationCommit> {
        self.complete_at(scope, id, token, output, usage, now_ms())
    }
    fn complete_at(
        &mut self,
        scope: &Scope,
        id: &str,
        token: &str,
        output: &ObservationOutput,
        usage: &ProviderUsage,
        now: i64,
    ) -> Result<ObservationCommit> {
        validate_usage(usage)?;
        let serialized = json(output)?;
        if output.schema_version != 1
            || output.memories.len() > 5
            || serialized.len() > MAX_RESPONSE
        {
            return Err(MemoryError::InvalidInput(
                "The observation output exceeds its supported version or limits.",
            ));
        }
        let hash = blake3::hash(serialized.as_bytes());
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM observer_jobs WHERE project_id=? AND id=?)",
            params![scope.id(), id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(MemoryError::NotFound);
        }
        super::lifecycle::guard_job(&tx, scope, id, token)?;
        let row:Option<CompletionRow>=tx.query_row(
   "SELECT state,batch_id,claim_token,lease_until_ms,expires_at_ms,targets,receipt,attempt_id,epoch FROM observer_jobs WHERE project_id=? AND id=?",
   params![scope.id(),id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,unsigned(r,8)?))).optional()?;
        let (state, batch, owner, lease, expires, targets, receipt, attempt, epoch) =
            row.ok_or(MemoryError::NotFound)?;
        if owner.as_deref() != Some(token) {
            return Err(MemoryError::Conflict);
        }
        let attempt = attempt.ok_or(MemoryError::Conflict)?;
        if state == "completed" {
            let previous: Option<Vec<u8>> = tx.query_row(
                "SELECT output_hash FROM observer_attempts WHERE id=? AND token=?",
                params![attempt, token],
                |r| r.get(0),
            )?;
            if previous.as_deref() != Some(hash.as_bytes().as_slice()) {
                return Err(MemoryError::Conflict);
            }
            return parse(&receipt.ok_or(MemoryError::Storage)?);
        }
        let dispatched:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM observer_attempts WHERE id=? AND token=? AND state='dispatched')",params![attempt,token],|r|r.get(0))?;
        let policy = control(&tx, scope)?;
        if state != "running"
            || !dispatched
            || !policy.enabled
            || epoch != policy.epoch
            || lease.is_none_or(|v| v <= now)
            || expires <= now
            || !source_valid(&tx, &batch, now)?
        {
            return Err(MemoryError::Conflict);
        }
        let git = super::branches::bind(&tx, scope)?;
        let body: String = tx.query_row(
            "SELECT payload FROM capture_batches WHERE id=?",
            [&batch],
            |r| r.get(0),
        )?;
        let source: BatchPayload = parse(&body)?;
        if source.context.branch != git.current
            || source.context.branch_generation
                != super::branches::generation(&tx, scope.id(), git.current.as_deref())?
            || source.events.iter().any(|e| {
                e.event.branch != source.context.branch
                    || e.event.branch_generation != source.context.branch_generation
            })
        {
            return Err(MemoryError::Conflict);
        }
        let targets: Vec<Memory> = parse(&targets)?;
        let mut result = ObservationCommit {
            job_id: id.to_owned(),
            state: ObserverState::Completed,
            created_ids: Vec::new(),
            consolidated_ids: Vec::new(),
            deduplicated_ids: Vec::new(),
            suppressed: 0,
        };
        for candidate in &output.memories {
            let (input, blocked) = candidate_input(&tx, scope, &batch, candidate, now)?;
            let content = super::branches::content_key(
                &tx,
                scope.id(),
                super::store::observed_content_hash(&input)?,
                git.current.as_deref(),
            )?;
            if blocked {
                result.suppressed += 1;
                continue;
            }
            if let Some(target) = &candidate.supersedes_id {
                let offered = targets.iter().find(|memory| &memory.id == target).ok_or(
                    MemoryError::InvalidInput(
                        "The consolidation target was not offered in this observation.",
                    ),
                )?;
                let current =
                    read_active_memory(&tx, scope, target)?.ok_or(MemoryError::Conflict)?;
                if current.revision != offered.revision {
                    return Err(MemoryError::Conflict);
                }
                let mut fresh = false;
                for evidence in &candidate.evidence_event_ids {
                    let old:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM observer_memory_evidence e JOIN memories m ON m.id=e.memory_id WHERE m.project_id=? AND m.root_id=(SELECT root_id FROM memories WHERE id=?) AND e.event_id=?)",params![scope.id(),target,evidence],|r|r.get(0))?;
                    fresh |= !old;
                }
                if !fresh {
                    return Err(MemoryError::InvalidInput(
                        "Consolidation requires new visible evidence.",
                    ));
                }
            }
            let existing:Option<(String,bool,String)>=tx.query_row("SELECT k.memory_id,k.blocked,m.state FROM observer_content_keys k JOIN memories m ON m.id=k.memory_id WHERE k.project_id=? AND k.content_hash=?",params![scope.id(),content],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            if let Some((memory, is_blocked, state)) = existing {
                if state == "active"
                    && candidate
                        .supersedes_id
                        .as_ref()
                        .is_some_and(|target| target != &memory)
                {
                    return Err(MemoryError::InvalidInput(
                        "The consolidation content matches a different active memory.",
                    ));
                }
                if is_blocked || state != "active" {
                    result.suppressed += 1;
                    continue;
                }
                link_evidence(&tx, &memory, id, candidate)?;
                if !result.deduplicated_ids.contains(&memory) {
                    result.deduplicated_ids.push(memory);
                }
                continue;
            }
            let memory_id = format!(
                "mem_{}",
                &opaque(
                    "codex-memory/observed-memory/v1",
                    &[scope.id().as_bytes(), id.as_bytes(), &content]
                )[4..]
            );
            let memory = super::store::write_observed_memory(
                &tx,
                scope,
                &input,
                &memory_id,
                candidate.supersedes_id.as_deref(),
                id,
            )?;
            link_evidence(&tx, &memory.id, id, candidate)?;
            if candidate.supersedes_id.is_some() {
                result.consolidated_ids.push(memory.id);
            } else {
                result.created_ids.push(memory.id);
            }
        }
        store_usage(&tx, &attempt, "completed", usage, now)?;
        tx.execute(
            "UPDATE observer_attempts SET output_hash=? WHERE id=?",
            params![hash.as_bytes().as_slice(), attempt],
        )?;
        if tx.execute("UPDATE observer_jobs SET state='completed',lease_until_ms=NULL,targets='[]',receipt=? WHERE id=? AND claim_token=? AND state='running'",params![json(&result)?,id,token])?!=1{return Err(MemoryError::Conflict);}
        let policy = control(&tx, scope)?;
        if usage.input_tokens.is_none() || usage.output_tokens.is_none() {
            pause(&tx, scope.id(), ObserverFailure::Unknown)?;
        } else {
            let(input,output):(u64,u64)=tx.query_row("SELECT COALESCE(SUM(COALESCE(input_tokens,reserved_input)),0),COALESCE(SUM(COALESCE(output_tokens,reserved_output)),0) FROM observer_attempts WHERE project_id=? AND COALESCE(dispatched_at_ms,created_at_ms)>? AND state!='cancelled'",params![scope.id(),now.saturating_sub(HOUR_MS)],|r|Ok((unsigned(r,0)?,unsigned(r,1)?)))?;
            if input > policy.limits.max_input_tokens || output > policy.limits.max_output_tokens {
                pause(&tx, scope.id(), ObserverFailure::Budget)?;
            }
        }
        tx.commit()?;
        Ok(result)
    }

    /// Preserve reported usage for a response invalidated by privacy, expiry or
    /// disable. This method never accepts or writes memory bodies.
    pub fn finalize_discarded(
        &mut self,
        scope: &Scope,
        id: &str,
        token: &str,
        usage: &ProviderUsage,
    ) -> Result<()> {
        validate_usage(usage)?;
        let now = now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row:Option<AttemptUsageRow>=tx.query_row("SELECT id,state,input_tokens,cached_input_tokens,output_tokens FROM observer_attempts
            WHERE project_id=? AND job_id=? AND token=? AND dispatched_at_ms IS NOT NULL",params![scope.id(),id,token],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
        let (attempt, state, input, cached, output) = row.ok_or(MemoryError::NotFound)?;
        let incoming = [
            usage.input_tokens.map(sql_i64).transpose()?,
            usage.cached_input_tokens.map(sql_i64).transpose()?,
            usage.output_tokens.map(sql_i64).transpose()?,
        ];
        let previous = [input, cached, output];
        if previous
            .iter()
            .zip(incoming.iter())
            .any(|(a, b)| matches!((a,b),(Some(a),Some(b)) if a!=b))
        {
            return Err(MemoryError::Conflict);
        }
        let input = input.or(incoming[0]);
        let cached = cached.or(incoming[1]);
        let output = output.or(incoming[2]);
        tx.execute("UPDATE observer_attempts SET state=?,input_tokens=?,cached_input_tokens=?,output_tokens=?,finished_at_ms=COALESCE(finished_at_ms,?) WHERE id=?",
            params![if state=="completed"{"completed"}else{"discarded"},input,cached,output,now,attempt])?;
        tx.execute("UPDATE observer_jobs SET state=CASE WHEN expires_at_ms<=?1 THEN 'expired' ELSE 'failed' END,
            reason='invalid_evidence',targets='[]',claim_token=NULL,lease_until_ms=NULL WHERE project_id=?2 AND id=?3 AND claim_token=?4 AND state='running'",params![now,scope.id(),id,token])?;
        if input.is_none() || output.is_none() {
            pause(&tx, scope.id(), ObserverFailure::Unknown)?;
        } else {
            let policy = control(&tx, scope)?;
            let(input,output):(u64,u64)=tx.query_row("SELECT COALESCE(SUM(COALESCE(input_tokens,reserved_input)),0),COALESCE(SUM(COALESCE(output_tokens,reserved_output)),0) FROM observer_attempts WHERE project_id=? AND COALESCE(dispatched_at_ms,created_at_ms)>? AND state!='cancelled'",params![scope.id(),now.saturating_sub(HOUR_MS)],|r|Ok((unsigned(r,0)?,unsigned(r,1)?)))?;
            if policy.pause_reason.is_none()
                && (input > policy.limits.max_input_tokens
                    || output > policy.limits.max_output_tokens)
            {
                pause(&tx, scope.id(), ObserverFailure::Budget)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn fail(
        &mut self,
        scope: &Scope,
        id: &str,
        token: &str,
        reason: ObserverFailure,
        usage: &ProviderUsage,
    ) -> Result<()> {
        validate_usage(usage)?;
        let now = now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row:Option<(String,String)>=tx.query_row("SELECT o.attempt_id,a.state FROM observer_jobs o JOIN observer_attempts a ON a.id=o.attempt_id WHERE o.project_id=? AND o.id=? AND o.claim_token=? AND o.state='running'",params![scope.id(),id,token],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (attempt, attempt_state) = row.ok_or(MemoryError::Conflict)?;
        let dispatched = attempt_state == "dispatched";
        let paused = matches!(
            reason,
            ObserverFailure::Quota
                | ObserverFailure::Authentication
                | ObserverFailure::Isolation
                | ObserverFailure::Budget
        );
        let uncertain = dispatched && reason == ObserverFailure::Unknown;
        let state = if uncertain {
            "needs_recovery"
        } else if paused {
            "paused_budget"
        } else {
            "failed"
        };
        store_usage(
            &tx,
            &attempt,
            if !dispatched {
                "cancelled"
            } else if uncertain {
                "unknown"
            } else {
                "failed"
            },
            usage,
            now,
        )?;
        tx.execute("UPDATE observer_jobs SET state=?,reason=?,targets='[]',claim_token=NULL,lease_until_ms=NULL WHERE id=?",params![state,reason.as_str(),id])?;
        if paused || uncertain {
            pause(&tx, scope.id(), reason)?;
        } else if dispatched && (usage.input_tokens.is_none() || usage.output_tokens.is_none()) {
            pause(&tx, scope.id(), ObserverFailure::Unknown)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn recover(&mut self, scope: &Scope) -> Result<ObserverRecovery> {
        self.recover_at(scope, now_ms())
    }
    fn recover_at(&mut self, scope: &Scope, now: i64) -> Result<ObserverRecovery> {
        self.recover_matching(Some(scope.id()), now)
    }

    /// Reclaim stale durable ownership even when a project's directory no
    /// longer exists. No filesystem-derived scope or provider call is needed.
    pub fn recover_global_expired(&mut self) -> Result<ObserverRecovery> {
        self.recover_matching(None, now_ms())
    }

    fn recover_matching(&mut self, project: Option<&str>, now: i64) -> Result<ObserverRecovery> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = {
            let mut s=tx.prepare("SELECT o.id,o.attempt_id,a.state,o.epoch,o.expires_at_ms,o.batch_id,o.project_id FROM observer_jobs o JOIN observer_attempts a ON a.id=o.attempt_id WHERE (?1 IS NULL OR o.project_id=?1) AND o.state='running' AND (o.lease_until_ms IS NULL OR o.lease_until_ms<=?2 OR o.expires_at_ms<=?2)")?;
            s.query_map(params![project, now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    unsigned(r, 3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut report = ObserverRecovery::default();
        for (id, attempt, attempt_state, epoch, expires, batch, project) in rows {
            let dispatched = attempt_state == "dispatched";
            let policy = control_for_project(&tx, &project)?;
            let valid = expires > now && source_valid(&tx, &batch, now)?;
            let state = if !valid {
                report.expired += 1;
                "expired"
            } else if dispatched {
                report.needs_recovery += 1;
                "needs_recovery"
            } else if policy.enabled && policy.pause_reason.is_none() && epoch == policy.epoch {
                report.requeued += 1;
                "pending"
            } else {
                "paused_budget"
            };
            tx.execute(
                "UPDATE observer_attempts SET state=?,finished_at_ms=? WHERE id=?",
                params![
                    if dispatched { "unknown" } else { "cancelled" },
                    now,
                    attempt
                ],
            )?;
            tx.execute("UPDATE observer_jobs SET state=?,targets='[]',claim_token=NULL,lease_until_ms=NULL,reason=? WHERE id=?",params![state,if dispatched{Some("unknown")}else{None},id])?;
            if dispatched {
                pause(&tx, &project, ObserverFailure::Unknown)?;
            }
        }
        tx.commit()?;
        Ok(report)
    }

    pub fn expire(&mut self, scope: &Scope) -> Result<u64> {
        self.expire_at(scope, now_ms())
    }
    fn expire_at(&mut self, scope: &Scope, now: i64) -> Result<u64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = {
            let mut s=tx.prepare("SELECT o.id,o.attempt_id,o.state FROM observer_jobs o WHERE o.project_id=?1 AND o.state!='completed' AND o.state!='expired' AND
    (o.expires_at_ms<=?2 OR EXISTS(SELECT 1 FROM capture_batches b WHERE b.id=o.batch_id AND(b.state='expired' OR b.expires_at_ms<=?2))
    OR EXISTS(SELECT 1 FROM capture_batches b JOIN capture_job_events je ON je.job_id=b.job_id JOIN capture_events e ON e.id=je.event_id WHERE b.id=o.batch_id AND(e.content_cleared=1 OR e.expires_at_ms<=?2)))")?;
            s.query_map(params![scope.id(), now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (id, attempt, _) in &rows {
            if let Some(attempt) = attempt {
                let state: String = tx.query_row(
                    "SELECT state FROM observer_attempts WHERE id=?",
                    [attempt],
                    |r| r.get(0),
                )?;
                if state == "dispatched" {
                    store_usage(&tx, attempt, "unknown", &ProviderUsage::default(), now)?;
                    pause(&tx, scope.id(), ObserverFailure::Unknown)?;
                } else if state == "reserved" {
                    store_usage(&tx, attempt, "cancelled", &ProviderUsage::default(), now)?;
                }
            }
            tx.execute("UPDATE observer_jobs SET state='expired',targets='[]',claim_token=NULL,lease_until_ms=NULL WHERE id=?",[id])?;
        }
        // A v2 maintenance trigger may already have expired a batch. Its snapshots
        // are never kept after expiry, including jobs acknowledged previously.
        tx.execute(
            "UPDATE observer_jobs SET targets='[]' WHERE project_id=? AND expires_at_ms<=?",
            params![scope.id(), now],
        )?;
        tx.commit()?;
        Ok(rows.len() as u64)
    }

    pub fn retry_explicit(
        &mut self,
        scope: &Scope,
        ids: &[String],
        limits: &ObserverLimits,
    ) -> Result<u64> {
        valid_limits(limits)?;
        if !(1..=20).contains(&ids.len())
            || ids.iter().any(|id| !valid_id(id))
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        {
            return Err(MemoryError::InvalidInput(
                "Explicit retry requires one to twenty distinct observation job IDs.",
            ));
        }
        let now = now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::lifecycle::guard_current(&tx, scope, true)?;
        let policy = control(&tx, scope)?;
        if policy.epoch == 0 {
            return Err(MemoryError::Conflict);
        }
        let running: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM observer_jobs WHERE project_id=? AND state='running')",
            [scope.id()],
            |r| r.get(0),
        )?;
        if running {
            return Err(MemoryError::Conflict);
        }
        for id in ids {
            let row:Option<(String,i64,String)>=tx.query_row("SELECT state,expires_at_ms,batch_id FROM observer_jobs WHERE project_id=? AND id=?",params![scope.id(),id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            let (state, expires, batch) = row.ok_or(MemoryError::NotFound)?;
            if !["needs_recovery", "paused_budget", "failed"].contains(&state.as_str())
                || expires <= now
                || !source_valid(&tx, &batch, now)?
            {
                return Err(MemoryError::Conflict);
            }
        }
        let epoch = policy.epoch.checked_add(1).ok_or(MemoryError::Conflict)?;
        let run = run_id(scope, epoch);
        tx.execute(
            "UPDATE observer_jobs SET state='paused_budget' WHERE project_id=? AND state='pending'",
            [scope.id()],
        )?;
        let activation_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq),0) FROM capture_events WHERE project_id=?",
            [scope.id()],
            |r| r.get(0),
        )?;
        tx.execute("UPDATE observer_control SET enabled=1,activation_ms=?,activation_seq=?,epoch=?,pause_reason=NULL WHERE project_id=?",params![now,activation_seq,sql_i64(epoch)?,scope.id()])?;
        tx.execute("INSERT INTO observer_runs(id,project_id,epoch,kind,limits,created_at_ms) VALUES(?,?,?,'retry',?,?)",params![run,scope.id(),sql_i64(epoch)?,json(limits)?,now])?;
        for id in ids {
            tx.execute("UPDATE observer_jobs SET state='pending',epoch=?,run_id=?,reason=NULL,targets='[]',claim_token=NULL,lease_until_ms=NULL WHERE id=?",params![sql_i64(epoch)?,run,id])?;
        }
        tx.commit()?;
        Ok(ids.len() as u64)
    }

    pub fn status(&self, scope: &Scope) -> Result<ObserverStatus> {
        let now = now_ms();
        let policy = control(&self.conn, scope)?;
        let count = |state: &str| -> Result<u64> {
            Ok(self.conn.query_row(
                "SELECT COUNT(*) FROM observer_jobs WHERE project_id=? AND state=?",
                params![scope.id(), state],
                |r| unsigned(r, 0),
            )?)
        };
        let(calls,input,output,unknown,reported_input,reported_output):(u64,u64,u64,u64,u64,u64)=self.conn.query_row("SELECT COALESCE(SUM(dispatched_at_ms IS NOT NULL),0),COALESCE(SUM(reserved_input),0),COALESCE(SUM(reserved_output),0),COALESCE(SUM(dispatched_at_ms IS NOT NULL AND(input_tokens IS NULL OR output_tokens IS NULL)),0),COALESCE(SUM(input_tokens),0),COALESCE(SUM(output_tokens),0) FROM observer_attempts WHERE project_id=? AND COALESCE(dispatched_at_ms,created_at_ms)>? AND state!='cancelled'",params![scope.id(),now.saturating_sub(HOUR_MS)],|r|Ok((unsigned(r,0)?,unsigned(r,1)?,unsigned(r,2)?,unsigned(r,3)?,unsigned(r,4)?,unsigned(r,5)?)))?;
        Ok(ObserverStatus {
            control: policy,
            pending: count("pending")?,
            running: count("running")?,
            completed: count("completed")?,
            paused_budget: count("paused_budget")?,
            needs_recovery: count("needs_recovery")?,
            expired: count("expired")?,
            failed: count("failed")?,
            dispatched_calls_last_hour: calls,
            reserved_input_tokens_last_hour: input,
            reserved_output_tokens_last_hour: output,
            reported_input_tokens_last_hour: (calls > 0 && unknown == 0).then_some(reported_input),
            reported_output_tokens_last_hour: (calls > 0 && unknown == 0)
                .then_some(reported_output),
        })
    }

    pub fn jobs(&self, scope: &Scope, limit: usize) -> Result<Vec<ObserverJob>> {
        if !(1..=100).contains(&limit) {
            return Err(MemoryError::InvalidInput(
                "The observer inspection limit must be between one and 100.",
            ));
        }
        let mut s=self.conn.prepare("SELECT id,batch_id,project_id,state,epoch,created_at_ms,expires_at_ms,attempts,reason FROM observer_jobs WHERE project_id=? ORDER BY created_at_ms DESC,id LIMIT ?")?;
        let rows = s
            .query_map(params![scope.id(), limit as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    unsigned(r, 4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    unsigned(r, 7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(
                |(
                    id,
                    batch_id,
                    project_id,
                    state,
                    epoch,
                    created_at_ms,
                    expires_at_ms,
                    attempts,
                    reason,
                )| {
                    Ok(ObserverJob {
                        id,
                        batch_id,
                        project_id,
                        state: enum_value(&state)?,
                        epoch,
                        created_at_ms,
                        expires_at_ms,
                        attempts,
                        reason: reason.map(|v| enum_value(&v)).transpose()?,
                    })
                },
            )
            .collect()
    }

    pub fn inspect(&self, scope: &Scope, id: &str) -> Result<Value> {
        if !valid_id(id) {
            return Err(MemoryError::InvalidInput(
                "The observation job identifier is invalid.",
            ));
        }
        let tx = self.conn.unchecked_transaction()?;
        let row:Option<InspectionRow>=tx.query_row("SELECT batch_id,state,epoch,created_at_ms,expires_at_ms,reason,receipt FROM observer_jobs WHERE project_id=? AND id=?",params![scope.id(),id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional()?;
        let (batch, state, epoch, created, expires, reason, receipt) =
            row.ok_or(MemoryError::NotFound)?;
        let attempts = {
            let mut s=tx.prepare("SELECT id,state,created_at_ms,dispatched_at_ms,finished_at_ms,reserved_input,reserved_output,input_tokens,cached_input_tokens,output_tokens,metadata FROM observer_attempts WHERE project_id=? AND job_id=? ORDER BY created_at_ms DESC,id DESC LIMIT 8")?;
            let rows = s
                .query_map(params![scope.id(), id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, Option<i64>>(8)?,
                        r.get::<_, Option<i64>>(9)?,
                        r.get::<_, String>(10)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows.into_iter().map(|(id,state,created,dispatched,finished,input,output,reported_input,cached,reported_output,metadata)|Ok(serde_json::json!({"id":id,"state":state,"created_at_ms":created,"dispatched_at_ms":dispatched,"finished_at_ms":finished,"reserved_input_tokens":input,"reserved_output_tokens":output,"usage":{"input_tokens":reported_input,"cached_input_tokens":cached,"output_tokens":reported_output},"metadata":parse::<Value>(&metadata)?}))).collect::<Result<Vec<_>>>()?
        };
        let evidence = {
            let mut s=tx.prepare("SELECT memory_id,event_id FROM observer_memory_evidence WHERE job_id=? ORDER BY memory_id,event_id LIMIT 80")?;
            s.query_map([id],|r|Ok(serde_json::json!({"memory_id":r.get::<_,String>(0)?,"event_id":r.get::<_,String>(1)?})))?.collect::<std::result::Result<Vec<_>,_>>()?
        };
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM observer_attempts WHERE project_id=? AND job_id=?",
            params![scope.id(), id],
            |r| r.get(0),
        )?;
        let result = serde_json::json!({"id":id,"batch_id":batch,"project_id":scope.id(),"state":state,"epoch":epoch,"created_at_ms":created,"expires_at_ms":expires,"reason":reason,"receipt":receipt.map(|v|parse::<Value>(&v)).transpose()?,"attempts":attempts,"attempt_count":count,"evidence":evidence});
        tx.commit()?;
        Ok(result)
    }
}

pub(super) fn index_memory_content(
    conn: &Connection,
    project: &str,
    id: &str,
    kind: &str,
    title: &str,
    text: &str,
    files: &[String],
) -> Result<()> {
    let branch: Option<String> = if conn.prepare("SELECT branch FROM memories LIMIT 0").is_ok() {
        conn.query_row("SELECT branch FROM memories WHERE id=?", [id], |r| r.get(0))?
    } else {
        None
    };
    let hash = super::branches::content_key(
        conn,
        project,
        content_hash(kind, title, text, files)?,
        branch.as_deref(),
    )?;
    conn.execute("INSERT INTO observer_content_keys(project_id,content_hash,memory_id) VALUES(?,?,?) ON CONFLICT(project_id,content_hash) DO UPDATE SET memory_id=CASE WHEN blocked=0 THEN excluded.memory_id ELSE memory_id END",params![project,hash,id])?;
    Ok(())
}

pub(super) fn backfill_content_keys(conn: &Connection) -> Result<()> {
    let rows = {
        let mut s = conn.prepare(
            "SELECT project_id,id,kind,title,text,files,state FROM memories WHERE state!='forgotten'",
        )?;
        s.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    for (project, id, kind, title, text, files, state) in rows {
        index_memory_content(
            conn,
            &project,
            &id,
            &kind,
            &title,
            &text,
            &parse::<Vec<String>>(&files)?,
        )?;
        if state != "active" {
            conn.execute(
                "UPDATE observer_content_keys SET blocked=1 WHERE project_id=? AND content_hash=?",
                params![
                    project,
                    content_hash(&kind, &title, &text, &parse::<Vec<String>>(&files)?)?
                ],
            )?;
        }
    }
    Ok(())
}

pub(super) fn invalidate_memory_chain(
    conn: &Connection,
    project: &str,
    root: &str,
    except_job: Option<&str>,
) -> Result<()> {
    conn.execute("UPDATE observer_content_keys SET blocked=1 WHERE project_id=?1 AND memory_id IN (SELECT id FROM memories WHERE project_id=?1 AND root_id=?2)", params![project,root])?;
    conn.execute("INSERT OR IGNORE INTO observer_evidence_blocks(project_id,event_id) SELECT ?1,e.event_id FROM observer_memory_evidence e JOIN memories m ON m.id=e.memory_id WHERE m.project_id=?1 AND m.root_id=?2",params![project,root])?;
    let affected = {
        let mut s=conn.prepare("SELECT o.id,o.attempt_id FROM observer_jobs o WHERE o.project_id=?1 AND o.state!='completed' AND (?3 IS NULL OR o.id!=?3) AND
 (o.id IN(SELECT r.job_id FROM observer_job_memory_refs r JOIN memories m ON m.id=r.memory_id WHERE m.project_id=?1 AND m.root_id=?2)
 OR o.batch_id IN(SELECT b.id FROM capture_batches b JOIN capture_job_events je ON je.job_id=b.job_id JOIN observer_evidence_blocks e ON e.event_id=je.event_id AND e.project_id=?1))")?;
        s.query_map(params![project, root, except_job], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    for (_, attempt) in affected {
        if let Some(attempt) = attempt {
            let state: String = conn.query_row(
                "SELECT state FROM observer_attempts WHERE id=?",
                [&attempt],
                |r| r.get(0),
            )?;
            if state == "dispatched" {
                store_usage(
                    conn,
                    &attempt,
                    "unknown",
                    &ProviderUsage::default(),
                    now_ms(),
                )?;
                pause(conn, project, ObserverFailure::Unknown)?;
            } else if state == "reserved" {
                store_usage(
                    conn,
                    &attempt,
                    "cancelled",
                    &ProviderUsage::default(),
                    now_ms(),
                )?;
            }
        }
    }
    conn.execute("UPDATE observer_jobs SET state='expired',targets='[]',claim_token=NULL,lease_until_ms=NULL WHERE project_id=?1 AND state!='completed' AND (?3 IS NULL OR id!=?3) AND
 (id IN(SELECT r.job_id FROM observer_job_memory_refs r JOIN memories m ON m.id=r.memory_id WHERE m.project_id=?1 AND m.root_id=?2)
 OR batch_id IN(SELECT b.id FROM capture_batches b JOIN capture_job_events je ON je.job_id=b.job_id JOIN observer_evidence_blocks e ON e.event_id=je.event_id AND e.project_id=?1))",params![project,root,except_job])?;
    // Preserve IDs as tombstones while clearing supplementary source content.
    conn.execute("UPDATE observer_memory_evidence SET quote='' WHERE memory_id IN(SELECT id FROM memories WHERE project_id=? AND root_id=?)",params![project,root])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{
        capture_model::CapturedEvent, capture_store::CaptureStore, model::MemoryKind,
    };
    use serde_json::json;
    use tempfile::tempdir;

    fn batch(db: &Path, scope: &Scope, session: &str, text: &str) -> String {
        let mut capture = CaptureStore::open(db).unwrap();
        for (kind, payload) in [
            ("UserPromptSubmit", json!({"prompt":text})),
            ("Stop", json!({"last_assistant_message":text})),
        ] {
            let event:CapturedEvent=serde_json::from_value(json!({"kind":kind,"session_id":session,"turn_id":format!("{session}-turn"),"payload":payload})).unwrap();
            capture.ingest(scope, &event).unwrap();
        }
        let worker = capture.register_worker(17, 19).unwrap().unwrap();
        let job = capture.claim(&worker.token, 30).unwrap().unwrap();
        let prepared = capture.complete_batch(&job.id, &worker.token).unwrap();
        capture.release_worker(&worker.token).unwrap();
        prepared.id
    }
    fn output(job: &ClaimedObservation, text: &str) -> ObservationOutput {
        let event = job
            .payload
            .events
            .iter()
            .find(|e| e.event.kind == "Stop")
            .unwrap();
        ObservationOutput {
            schema_version: 1,
            memories: vec![ObserverCandidate {
                kind: MemoryKind::Decision,
                title: "SQLite storage".to_owned(),
                text: text.to_owned(),
                files: vec!["src/catalog.rs".to_owned()],
                evidence_event_ids: vec![event.id.clone()],
                evidence_quotes: vec![EvidenceQuote {
                    event_id: event.id.clone(),
                    quote: event.event.payload["last_assistant_message"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                }],
                supersedes_id: None,
            }],
        }
    }
    fn known_usage() -> ProviderUsage {
        ProviderUsage {
            input_tokens: Some(100),
            cached_input_tokens: Some(20),
            output_tokens: Some(40),
        }
    }
    fn activate(store: &mut ObserverStore, scope: &Scope) {
        store
            .configure(scope, true, 0, &ObserverLimits::default())
            .unwrap();
    }
    fn ready(store: &mut ObserverStore, scope: &Scope) -> ClaimedObservation {
        store.enqueue(scope, 20).unwrap();
        store.claim(scope, 30).unwrap().unwrap()
    }
    fn dispatch(store: &mut ObserverStore, scope: &Scope, job: &ClaimedObservation) {
        store.record_provider(scope,&job.id,&job.claim_token,&json!({"pid":1,"birth":1,"isolation_verified":true,"retries_disabled":true,"tool_count":0,"instruction_sources":[],"mcp_servers":[]})).unwrap();
        store
            .mark_dispatched(scope, &job.id, &job.claim_token)
            .unwrap();
    }

    fn git_branches(root: &Path) {
        for args in [
            vec!["init", "-b", "main"],
            vec![
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "fixture",
            ],
            vec!["branch", "feature"],
        ] {
            let result = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "Git fixture failed");
        }
    }
    fn switch(root: &Path, branch: &str) {
        std::fs::write(
            root.join(".git/HEAD"),
            format!("ref: refs/heads/{branch}\n"),
        )
        .unwrap();
    }

    #[test]
    fn observation_keeps_branch_evidence_and_deduplicates_only_within_its_branch() {
        let tmp = tempdir().unwrap();
        git_branches(tmp.path());
        let scope = Scope::resolve(tmp.path()).unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        let mut saved = Vec::new();
        for branch in ["main", "feature"] {
            switch(tmp.path(), branch);
            batch(&db, &scope, branch, "Use SQLite WAL for durable storage.");
            let job = ready(&mut store, &scope);
            assert_eq!(job.payload.context.branch.as_deref(), Some(branch));
            dispatch(&mut store, &scope, &job);
            let result = store
                .complete(
                    &scope,
                    &job.id,
                    &job.claim_token,
                    &output(&job, "Use SQLite WAL for durable storage."),
                    &known_usage(),
                )
                .unwrap();
            assert_eq!(result.created_ids.len(), 1);
            let memory = MemoryStore::open(&db)
                .unwrap()
                .get(&scope, &result.created_ids[0])
                .unwrap()
                .unwrap();
            assert_eq!(memory.branch.as_deref(), Some(branch));
            saved.push(memory.id);
        }
        assert_ne!(saved[0], saved[1]);
        assert!(
            MemoryStore::open(&db)
                .unwrap()
                .get(&scope, &saved[0])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn branch_changes_reject_queued_dispatch_and_late_observer_writes() {
        let tmp = tempdir().unwrap();
        git_branches(tmp.path());
        let scope = Scope::resolve(tmp.path()).unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(&db, &scope, "queued", "Use SQLite WAL for durable storage.");
        store.enqueue(&scope, 20).unwrap();
        switch(tmp.path(), "feature");
        assert!(store.claim(&scope, 30).unwrap().is_none());
        assert_eq!(
            store.jobs(&scope, 20).unwrap()[0].reason,
            Some(ObserverFailure::BranchChanged)
        );
        batch(&db, &scope, "late", "Use SQLite WAL for durable storage.");
        let job = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &job);
        switch(tmp.path(), "main");
        assert!(matches!(
            store.mark_dispatched(&scope, &job.id, &job.claim_token),
            Err(MemoryError::Conflict)
        ));
        assert!(matches!(
            store.complete(
                &scope,
                &job.id,
                &job.claim_token,
                &output(&job, "Use SQLite WAL for durable storage."),
                &known_usage()
            ),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(
            MemoryStore::open(&db)
                .unwrap()
                .status(&scope)
                .unwrap()
                .active,
            0
        );
    }

    #[test]
    fn recreating_a_branch_does_not_replay_its_old_capture_batch() {
        let tmp = tempdir().unwrap();
        git_branches(tmp.path());
        switch(tmp.path(), "feature");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        let memories = MemoryStore::open(&db).unwrap();
        batch(
            &db,
            &scope,
            "old-feature",
            "Use SQLite WAL for durable storage.",
        );
        store.enqueue(&scope, 20).unwrap();
        switch(tmp.path(), "main");
        let removed = std::process::Command::new("git")
            .arg("-C")
            .arg(tmp.path())
            .args(["branch", "-D", "feature"])
            .output()
            .unwrap();
        assert!(removed.status.success());
        memories.status(&scope).unwrap();
        let created = std::process::Command::new("git")
            .arg("-C")
            .arg(tmp.path())
            .args(["branch", "feature"])
            .output()
            .unwrap();
        assert!(created.status.success());
        switch(tmp.path(), "feature");
        assert!(store.claim(&scope, 30).unwrap().is_none());
        batch(
            &db,
            &scope,
            "new-feature",
            "Use SQLite WAL for durable storage.",
        );
        let job = ready(&mut store, &scope);
        assert!(job.payload.context.branch_generation > 0);
        dispatch(&mut store, &scope, &job);
        let saved = store
            .complete(
                &scope,
                &job.id,
                &job.claim_token,
                &output(&job, "Use SQLite WAL for durable storage."),
                &known_usage(),
            )
            .unwrap();
        assert_eq!(saved.created_ids.len(), 1);
    }

    #[test]
    fn lifecycle_fixture_child_waits_only_when_explicitly_requested() {
        if super::super::env_var("CDX_MEM_LIFECYCLE_TEST_CHILD").as_deref() == Ok("1") {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }
    #[test]
    fn purge_refuses_a_live_foreground_provider_then_allows_verified_child_exit() {
        struct OwnedChild(std::process::Child);
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact","memory::observer_store::tests::lifecycle_fixture_child_waits_only_when_explicitly_requested"])
            .env("CDX_MEM_LIFECYCLE_TEST_CHILD","1").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        let mut child = OwnedChild(command.spawn().unwrap());
        let pid = child.0.id();
        let birth = super::super::worker::process_birth(pid).unwrap();
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(
            &db,
            &scope,
            "purge-foreground",
            "Use SQLite WAL for durable storage.",
        );
        let job = ready(&mut store, &scope);
        store
            .record_provider(
                &scope,
                &job.id,
                &job.claim_token,
                &json!({"pid":pid,"birth":birth,"isolation_verified":true}),
            )
            .unwrap();
        store
            .mark_dispatched(&scope, &job.id, &job.claim_token)
            .unwrap();
        assert!(super::super::lifecycle::purge_project(&db, &scope, scope.id()).is_err());
        let state: String = store
            .conn
            .query_row(
                "SELECT state FROM observer_jobs WHERE id=?",
                [&job.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "running");
        assert_eq!(
            super::super::lifecycle::compatibility(&db).unwrap().state,
            "active"
        );
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(
            super::super::lifecycle::purge_project(&db, &scope, scope.id())
                .unwrap()
                .automatic_blocked
        );
    }
    #[test]
    fn purge_refuses_dispatched_work_without_a_verifiable_provider_identity() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(
            &db,
            &scope,
            "purge-missing-identity",
            "Use SQLite WAL for durable storage.",
        );
        let job = ready(&mut store, &scope);
        store
            .record_provider(
                &scope,
                &job.id,
                &job.claim_token,
                &json!({"isolation_verified":true}),
            )
            .unwrap();
        store
            .mark_dispatched(&scope, &job.id, &job.claim_token)
            .unwrap();
        assert!(super::super::lifecycle::purge_project(&db, &scope, scope.id()).is_err());
        assert_eq!(
            super::super::lifecycle::compatibility(&db).unwrap().state,
            "active"
        );
    }
    #[test]
    fn foreground_result_claimed_before_upgrade_cannot_commit_from_a_new_store() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut observer = ObserverStore::open(&db).unwrap();
        activate(&mut observer, &scope);
        batch(
            &db,
            &scope,
            "foreground-before-upgrade",
            "Use SQLite WAL for durable storage.",
        );
        let job = ready(&mut observer, &scope);
        dispatch(&mut observer, &scope, &job);
        let result = output(&job, "Use SQLite WAL for durable storage.");
        let operation = super::super::lifecycle::prepare_update(&db).unwrap();
        super::super::lifecycle::activate(&db, &operation.token).unwrap();
        let mut fresh = ObserverStore::open(&db).unwrap();
        assert!(matches!(
            fresh.complete(&scope, &job.id, &job.claim_token, &result, &known_usage()),
            Err(MemoryError::Conflict)
        ));
        assert!(
            fresh
                .record_provider(
                    &scope,
                    &job.id,
                    &job.claim_token,
                    &json!({"isolation_verified":true})
                )
                .is_err()
        );
        let memories = MemoryStore::open(&db).unwrap();
        assert!(memories.search(&scope, "SQLite", 5).unwrap().is_empty());
    }
    #[test]
    fn migration_from_v2_is_atomic_and_preserves_crud_fts_and_legacy_capture() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(super::super::store::SCHEMA).unwrap();
        conn.execute_batch(super::super::capture_store::SCHEMA_V2)
            .unwrap();
        conn.pragma_update(None, "application_id", 0x434d454d_i32)
            .unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        let id = "mem_11111111111111111111111111111111";
        conn.execute(
            "INSERT INTO projects VALUES(?,?,'canonical_worktree',1)",
            params![scope.id(), scope.root().to_string_lossy()],
        )
        .unwrap();
        conn.execute("INSERT INTO memories(id,project_id,kind,title,text,files,created_at,updated_at,revision,replaces,root_id,state,request_hash,redacted) VALUES(?,?,'decision','SQLite','Use SQLite WAL','[]',1,1,1,NULL,?,'active',X'01',0)",params![id,scope.id(),id]).unwrap();
        drop(conn);
        let memory = MemoryStore::open(&db).unwrap();
        assert_eq!(
            memory.status(&scope).unwrap().schema_version,
            super::super::store::SCHEMA_VERSION
        );
        assert_eq!(memory.search(&scope, "SQLite", 5).unwrap()[0].id, id);
        assert!(
            memory
                .get(&scope, id)
                .unwrap()
                .unwrap()
                .observer_evidence
                .is_empty()
        );
        let observer = ObserverStore::open(&db).unwrap();
        assert!(!observer.status(&scope).unwrap().control.enabled);
        assert_eq!(
            observer
                .conn
                .query_row("SELECT COUNT(*) FROM observer_content_keys", [], |r| {
                    unsigned(r, 0)
                })
                .unwrap(),
            1
        );
    }

    #[test]
    fn durable_worker_stop_blocks_reserved_dispatch_until_worker_is_enabled() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(&db, &scope, "a", "Decidimos usar SQLite.");
        let job = ready(&mut store, &scope);
        store
            .record_provider(
                &scope,
                &job.id,
                &job.claim_token,
                &json!({"isolation_verified":true}),
            )
            .unwrap();
        let mut capture = CaptureStore::open(&db).unwrap();
        capture.request_stop().unwrap();
        assert!(matches!(
            store.mark_dispatched(&scope, &job.id, &job.claim_token),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(store.status(&scope).unwrap().dispatched_calls_last_hour, 0);
        assert_eq!(
            store.inspect(&scope, &job.id).unwrap()["attempts"][0]["state"],
            "reserved"
        );
        capture.enable_worker().unwrap();
        store
            .mark_dispatched(&scope, &job.id, &job.claim_token)
            .unwrap();
        assert_eq!(store.status(&scope).unwrap().dispatched_calls_last_hour, 1);
    }

    #[test]
    fn activation_sequence_fence_excludes_old_events_with_the_same_timestamp() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let old = batch(&db, &scope, "old", "Decidimos usar SQLite.");
        let mut store = ObserverStore::open(&db).unwrap();
        let now = now_ms();
        store
            .conn
            .execute("UPDATE capture_events SET received_at_ms=?", [now])
            .unwrap();
        let activation = store
            .configure(&scope, true, now, &ObserverLimits::default())
            .unwrap();
        assert_eq!(activation.activation_seq, 2);
        assert_eq!(store.enqueue_at(&scope, 20, now).unwrap(), 0);
        let new = batch(&db, &scope, "new", "Decidimos usar SQLite.");
        store
            .conn
            .execute(
                "UPDATE capture_events SET received_at_ms=? WHERE session_id='new'",
                [now],
            )
            .unwrap();
        assert_eq!(store.enqueue_at(&scope, 20, now).unwrap(), 1);
        let jobs = store.jobs(&scope, 20).unwrap();
        assert_eq!(jobs[0].batch_id, new);
        assert!(jobs.iter().all(|job| job.batch_id != old));
        assert_eq!(
            store
                .configure(&scope, true, now, &ObserverLimits::default())
                .unwrap()
                .activation_seq,
            2
        );
    }

    #[test]
    fn global_recovery_unblocks_other_scope_when_disabled_project_root_disappears() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let a_scope = Scope::resolve(&a).unwrap();
        let b_scope = Scope::resolve(&b).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &a_scope);
        activate(&mut store, &b_scope);
        batch(&db, &a_scope, "a", "Decidimos usar SQLite.");
        let abandoned = ready(&mut store, &a_scope);
        dispatch(&mut store, &a_scope, &abandoned);
        store
            .configure(&a_scope, false, now_ms(), &ObserverLimits::default())
            .unwrap();
        assert!(
            store
                .configured_projects()
                .unwrap()
                .iter()
                .any(|(id, _)| id == a_scope.id())
        );
        batch(&db, &b_scope, "b", "Decidimos usar SQLite.");
        store.enqueue(&b_scope, 20).unwrap();
        assert!(store.claim(&b_scope, 30).unwrap().is_none());
        std::fs::remove_dir(&a).unwrap();
        assert!(Scope::resolve(&a).is_err());
        store
            .conn
            .execute(
                "UPDATE observer_jobs SET lease_until_ms=0 WHERE id=?",
                [&abandoned.id],
            )
            .unwrap();
        let report = store.recover_global_expired().unwrap();
        assert_eq!(report.needs_recovery, 1);
        assert_eq!(report.requeued, 0);
        assert_eq!(
            store.inspect(&a_scope, &abandoned.id).unwrap()["state"],
            "needs_recovery"
        );
        assert!(
            store
                .configured_projects()
                .unwrap()
                .iter()
                .all(|(id, _)| id != a_scope.id())
        );
        assert!(store.claim(&b_scope, 30).unwrap().is_some());
    }

    #[test]
    fn automatic_epoch_excludes_old_backlog_and_reconfiguration_never_clears_pause() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        batch(&db, &scope, "old", "Use SQLite WAL for local storage.");
        let mut store = ObserverStore::open(&db).unwrap();
        let epoch = now_ms() + 10;
        store
            .configure(&scope, true, epoch, &ObserverLimits::default())
            .unwrap();
        assert_eq!(store.enqueue(&scope, 20).unwrap(), 0);
        batch(&db, &scope, "new", "Use SQLite WAL for local storage.");
        store
            .conn
            .execute(
                "UPDATE capture_events SET received_at_ms=? WHERE session_id='new'",
                [epoch],
            )
            .unwrap();
        assert_eq!(store.enqueue(&scope, 20).unwrap(), 1);
        let job = store.claim(&scope, 30).unwrap().unwrap();
        store
            .fail(
                &scope,
                &job.id,
                &job.claim_token,
                ObserverFailure::Authentication,
                &ProviderUsage::default(),
            )
            .unwrap();
        let again = store
            .configure(&scope, true, epoch + 1000, &ObserverLimits::default())
            .unwrap();
        assert_eq!(again.activation_ms, epoch);
        assert_eq!(again.pause_reason, Some(ObserverFailure::Authentication));
        assert!(store.claim(&scope, 30).unwrap().is_none());
        store
            .resume(&scope, epoch + 2000, &ObserverLimits::default())
            .unwrap();
        assert!(store.claim(&scope, 30).unwrap().is_none());
        assert_eq!(store.enqueue(&scope, 20).unwrap(), 0);
    }

    #[test]
    fn atomic_commit_stores_exact_provenance_and_replays_ack_without_resurrection() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(&db, &scope, "a", "Use SQLite WAL for local storage.");
        let job = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &job);
        assert!(
            store
                .mark_dispatched(&scope, &job.id, &job.claim_token)
                .is_err()
        );
        let answer = output(&job, "Use SQLite WAL for local storage.");
        store.conn.execute_batch("CREATE TRIGGER fail_observer_ack BEFORE UPDATE OF state ON observer_jobs WHEN new.state='completed' BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
        assert!(
            store
                .complete(&scope, &job.id, &job.claim_token, &answer, &known_usage())
                .is_err()
        );
        assert_eq!(
            MemoryStore::open(&db)
                .unwrap()
                .status(&scope)
                .unwrap()
                .active,
            0
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM observer_memory_evidence", [], |r| {
                    unsigned(r, 0)
                })
                .unwrap(),
            0
        );
        store
            .conn
            .execute_batch("DROP TRIGGER fail_observer_ack")
            .unwrap();
        let ack = store
            .complete(&scope, &job.id, &job.claim_token, &answer, &known_usage())
            .unwrap();
        assert_eq!(ack.created_ids.len(), 1);
        let mut memory = MemoryStore::open(&db).unwrap();
        let saved = memory.get(&scope, &ack.created_ids[0]).unwrap().unwrap();
        assert_eq!(saved.observer_evidence.len(), 1);
        assert_eq!(
            saved.observer_evidence[0].event_id,
            answer.memories[0].evidence_event_ids[0]
        );
        assert_eq!(
            saved.observer_evidence[0].quote,
            "Use SQLite WAL for local storage."
        );
        assert_eq!(saved.observer_evidence[0].job_id, job.id);
        memory.forget(&scope, &saved.id).unwrap();
        let replay = store
            .complete(&scope, &job.id, &job.claim_token, &answer, &known_usage())
            .unwrap();
        assert_eq!(replay.created_ids, ack.created_ids);
        assert!(memory.get(&scope, &saved.id).unwrap().is_none());
        assert_eq!(memory.status(&scope).unwrap().active, 0);
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM observer_memory_evidence WHERE quote!=''",
                    [],
                    |r| unsigned(r, 0)
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn bad_evidence_rolls_back_entire_output_and_cannot_cross_scopes() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(&db, &scope, "a", "Use SQLite WAL for local storage.");
        let job = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &job);
        let mut answer = output(&job, "Use SQLite WAL for local storage.");
        let mut invalid = answer.memories[0].clone();
        invalid.title = "Another fact".to_owned();
        invalid.evidence_quotes[0].quote = "Invented quote".to_owned();
        answer.memories.push(invalid);
        assert!(matches!(
            store.complete(&scope, &job.id, &job.claim_token, &answer, &known_usage()),
            Err(MemoryError::InvalidInput(_))
        ));
        assert_eq!(
            MemoryStore::open(&db)
                .unwrap()
                .status(&scope)
                .unwrap()
                .active,
            0
        );
        let other_path = tmp.path().join("other");
        std::fs::create_dir(&other_path).unwrap();
        let other = Scope::resolve(&other_path).unwrap();
        assert!(matches!(
            store.complete(&other, &job.id, &job.claim_token, &answer, &known_usage()),
            Err(MemoryError::NotFound)
        ));
        let valid = output(&job, "Use SQLite WAL for local storage.");
        assert_eq!(
            store
                .complete(&scope, &job.id, &job.claim_token, &valid, &known_usage())
                .unwrap()
                .created_ids
                .len(),
            1
        );
    }

    #[test]
    fn recovery_requeues_only_proven_undispatched_work_and_requires_explicit_retry() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(&db, &scope, "a", "Use SQLite WAL for local storage.");
        batch(&db, &scope, "b", "Use SQLite WAL for application data.");
        store.enqueue(&scope, 20).unwrap();
        let now = now_ms();
        let reserved = store.claim_at(&scope, 1, now).unwrap().unwrap();
        let safe = store.recover_at(&scope, now + 1001).unwrap();
        assert_eq!(safe.requeued, 1);
        assert_eq!(safe.needs_recovery, 0);
        let dispatched = store.claim_at(&scope, 1, now + 1002).unwrap().unwrap();
        assert_eq!(reserved.id, dispatched.id);
        assert_ne!(reserved.claim_token, dispatched.claim_token);
        store.record_provider(&scope,&dispatched.id,&dispatched.claim_token,&json!({"pid":1,"birth":1,"isolation_verified":true,"retries_disabled":true,"tool_count":0,"instruction_sources":[],"mcp_servers":[]})).unwrap();
        store
            .mark_dispatched_at(&scope, &dispatched.id, &dispatched.claim_token, now + 1003)
            .unwrap();
        let uncertain = store.recover_at(&scope, now + 2003).unwrap();
        assert_eq!(uncertain.needs_recovery, 1);
        assert_eq!(uncertain.requeued, 0);
        assert_eq!(
            store.status(&scope).unwrap().control.pause_reason,
            Some(ObserverFailure::Unknown)
        );
        assert!(store.claim(&scope, 30).unwrap().is_none());
        store
            .configure(&scope, true, now + 3000, &ObserverLimits::default())
            .unwrap();
        assert!(store.claim(&scope, 30).unwrap().is_none());
        store
            .resume(&scope, now + 3000, &ObserverLimits::default())
            .unwrap();
        assert!(store.claim(&scope, 30).unwrap().is_none());
        let retry = ObserverLimits {
            max_calls: 1,
            ..Default::default()
        };
        assert_eq!(
            store
                .retry_explicit(&scope, std::slice::from_ref(&dispatched.id), &retry)
                .unwrap(),
            1
        );
        let retried = store.claim(&scope, 30).unwrap().unwrap();
        assert_eq!(retried.id, dispatched.id);
        assert_ne!(retried.claim_token, dispatched.claim_token);
        assert!(
            store
                .complete(
                    &scope,
                    &retried.id,
                    &dispatched.claim_token,
                    &output(&retried, "Use SQLite WAL for local storage."),
                    &known_usage()
                )
                .is_err()
        );
    }

    #[test]
    fn source_ttl_bounds_observer_job_and_expired_results_never_commit() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(&db, &scope, "a", "Use SQLite WAL for local storage.");
        let now = now_ms();
        store
            .conn
            .execute("UPDATE capture_events SET expires_at_ms=?", [now + 1000])
            .unwrap();
        store.enqueue_at(&scope, 20, now).unwrap();
        let job = store.claim_at(&scope, 30, now).unwrap().unwrap();
        assert_eq!(job.expires_at_ms, now + 1000);
        dispatch(&mut store, &scope, &job);
        assert!(matches!(
            store.complete_at(
                &scope,
                &job.id,
                &job.claim_token,
                &output(&job, "Use SQLite WAL for local storage."),
                &known_usage(),
                now + 1001
            ),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(store.expire_at(&scope, now + 1001).unwrap(), 1);
        assert_eq!(
            MemoryStore::open(&db)
                .unwrap()
                .status(&scope)
                .unwrap()
                .active,
            0
        );
        assert_eq!(
            store.jobs(&scope, 20).unwrap()[0].state,
            ObserverState::Expired
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT targets FROM observer_jobs WHERE id=?",
                    [&job.id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "[]"
        );
        assert!(
            store
                .retry_explicit(&scope, &[job.id], &ObserverLimits::default())
                .is_err()
        );
    }

    #[test]
    fn relevant_old_memory_is_offered_and_consolidation_revalidates_version_and_tombstones() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut memory = MemoryStore::open(&db).unwrap();
        let old = memory
            .save(
                &scope,
                &SaveInput {
                    kind: MemoryKind::Decision,
                    title: "SQLite WAL constraint".to_owned(),
                    text: "Use SQLite WAL for local storage.".to_owned(),
                    ..Default::default()
                },
            )
            .unwrap();
        for i in 0..20 {
            memory
                .save(
                    &scope,
                    &SaveInput {
                        title: format!("Unrelated recent item {i}"),
                        text: "Distant rendering colour preference.".to_owned(),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        let current_batch = batch(
            &db,
            &scope,
            "new",
            &format!(
                "Corrected {}: use SQLite WAL for local storage with one writer.",
                old.id
            ),
        );
        let other_batch = batch(
            &db,
            &scope,
            "other-dependent",
            &format!(
                "Previously used {}; use SQLite WAL for local storage.",
                old.id
            ),
        );
        store.enqueue(&scope, 20).unwrap();
        store
            .conn
            .execute(
                "UPDATE observer_jobs SET created_at_ms=CASE WHEN batch_id=? THEN 0 ELSE 1 END",
                [&current_batch],
            )
            .unwrap();
        let job = store.claim(&scope, 30).unwrap().unwrap();
        assert_eq!(job.batch_id, current_batch);
        assert!(job.consolidation_candidates.iter().any(|m| m.id == old.id));
        assert!(job.consolidation_candidates.len() <= 5);
        dispatch(&mut store, &scope, &job);
        let mut answer = output(&job, "Use SQLite WAL for local storage with one writer.");
        answer.memories[0].supersedes_id = Some(old.id.clone());
        let ack = store
            .complete(&scope, &job.id, &job.claim_token, &answer, &known_usage())
            .unwrap();
        assert_eq!(ack.consolidated_ids.len(), 1);
        let revised = memory
            .get(&scope, &ack.consolidated_ids[0])
            .unwrap()
            .unwrap();
        assert_eq!(revised.revision, 2);
        assert_eq!(revised.replaces.as_deref(), Some(old.id.as_str()));
        assert!(memory.get(&scope, &old.id).unwrap().is_none());
        assert!(
            revised
                .observer_evidence
                .iter()
                .any(|e| e.quote.contains(&old.id))
        );
        assert_eq!(
            store.inspect(&scope, &job.id).unwrap()["state"],
            "completed"
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT state FROM capture_batches WHERE id=?",
                    [&current_batch],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "awaiting_provider"
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT state FROM capture_batches WHERE id=?",
                    [&other_batch],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "expired"
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT state FROM observer_jobs WHERE batch_id=?",
                    [&other_batch],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "expired"
        );
        assert_eq!(store.conn.query_row("SELECT COUNT(*) FROM capture_events e JOIN capture_job_events je ON je.event_id=e.id JOIN capture_batches b ON b.job_id=je.job_id WHERE b.id=? AND e.content_cleared=1",[&current_batch],|r|unsigned(r,0)).unwrap(),0);
        memory.forget(&scope, &revised.id).unwrap();
        batch(
            &db,
            &scope,
            "later",
            "Use SQLite WAL for local storage with one writer.",
        );
        let later = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &later);
        let suppressed = store
            .complete(
                &scope,
                &later.id,
                &later.claim_token,
                &output(&later, "Use SQLite WAL for local storage with one writer."),
                &known_usage(),
            )
            .unwrap();
        assert_eq!(suppressed.suppressed, 1);
        assert!(suppressed.created_ids.is_empty());
        assert!(memory.get(&scope, &revised.id).unwrap().is_none());
    }

    #[test]
    fn consolidation_content_collision_rolls_back_the_entire_observation() {
        fn rows(conn: &Connection, sql: &str) -> Vec<Vec<rusqlite::types::Value>> {
            let mut statement = conn.prepare(sql).unwrap();
            let columns = statement.column_count();
            statement
                .query_map([], |row| {
                    (0..columns)
                        .map(|index| row.get::<_, rusqlite::types::Value>(index))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        }

        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut memory = MemoryStore::open(&db).unwrap();
        let old = memory
            .save(
                &scope,
                &SaveInput {
                    kind: MemoryKind::Decision,
                    title: "SQLite previous storage".to_owned(),
                    text: "Use SQLite WAL for local storage.".to_owned(),
                    files: vec!["src/catalog.rs".to_owned()],
                    ..Default::default()
                },
            )
            .unwrap();
        let other = memory
            .save(
                &scope,
                &SaveInput {
                    kind: MemoryKind::Decision,
                    title: "SQLite storage".to_owned(),
                    text: "Use SQLite WAL for local storage with one writer.".to_owned(),
                    files: vec!["src/catalog.rs".to_owned()],
                    ..Default::default()
                },
            )
            .unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(
            &db,
            &scope,
            "collision",
            "Use SQLite WAL for local storage with one writer. Keep a SQLite recovery journal.",
        );
        let job = ready(&mut store, &scope);
        assert!(job.consolidation_candidates.iter().any(|m| m.id == old.id));
        dispatch(&mut store, &scope, &job);

        let mut answer = output(&job, &other.text);
        let mut fresh = answer.memories[0].clone();
        fresh.title = "SQLite recovery journal".to_owned();
        fresh.text = "Keep a SQLite recovery journal.".to_owned();
        let mut collision = answer.memories[0].clone();
        collision.supersedes_id = Some(old.id.clone());
        // Exercise both evidence deduplication and a new memory before the last
        // candidate tries to replace A with content already owned by active B.
        answer.memories.extend([fresh, collision]);
        let snapshots = [
            "SELECT * FROM memories ORDER BY id",
            "SELECT * FROM memory_sources ORDER BY memory_id",
            "SELECT * FROM memory_fts ORDER BY memory_id",
            "SELECT * FROM observer_content_keys ORDER BY project_id,content_hash",
            "SELECT * FROM observer_memory_evidence ORDER BY memory_id,event_id,job_id",
            "SELECT * FROM observer_evidence_blocks ORDER BY project_id,event_id",
            "SELECT * FROM capture_memory_refs ORDER BY event_id,memory_id",
            "SELECT * FROM observer_job_memory_refs ORDER BY job_id,memory_id",
            "SELECT * FROM observer_jobs ORDER BY id",
            "SELECT * FROM observer_attempts ORDER BY id",
            "SELECT * FROM capture_events ORDER BY seq",
            "SELECT * FROM capture_jobs ORDER BY id",
            "SELECT * FROM capture_batches ORDER BY id",
        ];
        let before: Vec<_> = snapshots.iter().map(|sql| rows(&store.conn, sql)).collect();
        assert!(matches!(
            store.complete(&scope, &job.id, &job.claim_token, &answer, &known_usage()),
            Err(MemoryError::InvalidInput(
                "The consolidation content matches a different active memory."
            ))
        ));
        for (sql, expected) in snapshots.iter().zip(before) {
            assert_eq!(rows(&store.conn, sql), expected, "Rollback changed {sql}");
        }
        assert!(memory.get(&scope, &old.id).unwrap().is_some());
        assert!(memory.get(&scope, &other.id).unwrap().is_some());
        let inspected = store.inspect(&scope, &job.id).unwrap();
        assert_eq!(inspected["state"], "running");
        assert!(inspected["receipt"].is_null());
        assert_eq!(inspected["attempts"][0]["state"], "dispatched");
        assert!(inspected["attempts"][0]["usage"]["input_tokens"].is_null());
        assert!(inspected["evidence"].as_array().unwrap().is_empty());
    }

    #[test]
    fn discarded_response_preserves_reported_usage_after_concurrent_forget() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut memory = MemoryStore::open(&db).unwrap();
        let old = memory
            .save(
                &scope,
                &SaveInput {
                    title: "Previous SQLite decision".to_owned(),
                    text: "Use SQLite WAL for local storage.".to_owned(),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(
            &db,
            &scope,
            "a",
            &format!("Decidimos usar SQLite y revisar {}.", old.id),
        );
        let job = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &job);
        memory.forget(&scope, &old.id).unwrap();
        assert!(matches!(
            store.complete(
                &scope,
                &job.id,
                &job.claim_token,
                &output(&job, "Use SQLite WAL for local storage."),
                &known_usage()
            ),
            Err(MemoryError::Conflict)
        ));
        store
            .finalize_discarded(&scope, &job.id, &job.claim_token, &known_usage())
            .unwrap();
        store
            .finalize_discarded(&scope, &job.id, &job.claim_token, &known_usage())
            .unwrap();
        let inspected = store.inspect(&scope, &job.id).unwrap();
        assert_eq!(inspected["state"], "expired");
        assert_eq!(inspected["attempts"][0]["state"], "discarded");
        assert_eq!(inspected["attempts"][0]["usage"]["input_tokens"], 100);
        assert_eq!(inspected["attempts"][0]["usage"]["output_tokens"], 40);
        let status = store.status(&scope).unwrap();
        assert_eq!(status.reported_input_tokens_last_hour, Some(100));
        assert_eq!(status.reported_output_tokens_last_hour, Some(40));
        assert_eq!(status.control.pause_reason, Some(ObserverFailure::Unknown));
        assert_eq!(memory.status(&scope).unwrap().active, 0);
        assert!(memory.get(&scope, &old.id).unwrap().is_none());
        assert!(matches!(
            store.finalize_discarded(
                &scope,
                &job.id,
                &job.claim_token,
                &ProviderUsage {
                    input_tokens: Some(101),
                    ..known_usage()
                }
            ),
            Err(MemoryError::Conflict)
        ));
    }

    #[test]
    fn discarded_response_closes_running_job_after_disable_without_writing_memory() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(&db, &scope, "a", "Use SQLite WAL for local storage.");
        let job = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &job);
        store
            .configure(&scope, false, now_ms(), &ObserverLimits::default())
            .unwrap();
        assert!(matches!(
            store.complete(
                &scope,
                &job.id,
                &job.claim_token,
                &output(&job, "Use SQLite WAL for local storage."),
                &known_usage()
            ),
            Err(MemoryError::Conflict)
        ));
        store
            .finalize_discarded(&scope, &job.id, &job.claim_token, &known_usage())
            .unwrap();
        let status = store.status(&scope).unwrap();
        assert!(!status.control.enabled);
        assert_eq!(status.running, 0);
        assert_eq!(status.failed, 1);
        assert_eq!(status.dispatched_calls_last_hour, 1);
        assert_eq!(status.reported_input_tokens_last_hour, Some(100));
        assert_eq!(
            MemoryStore::open(&db)
                .unwrap()
                .status(&scope)
                .unwrap()
                .active,
            0
        );
        assert!(store.claim(&scope, 30).unwrap().is_none());
        assert!(store.inspect(&scope, &job.id).unwrap()["receipt"].is_null());
    }

    #[test]
    fn claims_are_singleton_across_projects_and_connections() {
        use std::sync::{Arc, Barrier};
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let mut scopes = Vec::new();
        for name in ["a", "b"] {
            let path = tmp.path().join(name);
            std::fs::create_dir(&path).unwrap();
            let scope = Scope::resolve(&path).unwrap();
            let mut store = ObserverStore::open(&db).unwrap();
            activate(&mut store, &scope);
            batch(&db, &scope, name, "Use SQLite WAL for local storage.");
            assert_eq!(store.enqueue(&scope, 20).unwrap(), 1);
            scopes.push(scope);
        }
        let gate = Arc::new(Barrier::new(2));
        let handles = scopes
            .into_iter()
            .map(|scope| {
                let db = db.clone();
                let gate = gate.clone();
                std::thread::spawn(move || {
                    let mut store = ObserverStore::open(&db).unwrap();
                    gate.wait();
                    store.claim(&scope, 30).unwrap().is_some()
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .filter(|won| *won)
                .count(),
            1
        );
    }

    #[test]
    fn hourly_budget_survives_resume_and_unknown_usage_pauses_new_work() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        let limits = ObserverLimits {
            max_calls: 1,
            ..Default::default()
        };
        store.configure(&scope, true, 0, &limits).unwrap();
        batch(&db, &scope, "a", "Use SQLite WAL for local storage.");
        let job = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &job);
        store
            .complete(
                &scope,
                &job.id,
                &job.claim_token,
                &ObservationOutput {
                    schema_version: 1,
                    memories: Vec::new(),
                },
                &known_usage(),
            )
            .unwrap();
        let epoch = now_ms();
        store.resume(&scope, epoch, &limits).unwrap();
        batch(&db, &scope, "b", "Use SQLite WAL for local storage.");
        store.enqueue(&scope, 20).unwrap();
        assert!(store.claim(&scope, 30).unwrap().is_none());
        assert_eq!(
            store.status(&scope).unwrap().control.pause_reason,
            Some(ObserverFailure::Budget)
        );
        assert_eq!(store.status(&scope).unwrap().dispatched_calls_last_hour, 1);
        store.resume(&scope, 0, &ObserverLimits::default()).unwrap();
        batch(&db, &scope, "c", "Use SQLite WAL for local storage.");
        let unknown = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &unknown);
        store
            .complete(
                &scope,
                &unknown.id,
                &unknown.claim_token,
                &ObservationOutput {
                    schema_version: 1,
                    memories: Vec::new(),
                },
                &ProviderUsage::default(),
            )
            .unwrap();
        let status = store.status(&scope).unwrap();
        assert_eq!(status.control.pause_reason, Some(ObserverFailure::Unknown));
        assert_eq!(status.reported_input_tokens_last_hour, None);
        assert_eq!(status.reported_output_tokens_last_hour, None);
    }

    #[test]
    fn dedup_caps_quotes_but_links_every_new_source_for_forget_invalidation() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        store
            .configure(
                &scope,
                true,
                0,
                &ObserverLimits {
                    max_calls: 100,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut memory_id = None;
        for index in 0..10 {
            batch(
                &db,
                &scope,
                &format!("session-{index}"),
                "Use SQLite WAL for local storage.",
            );
            let job = ready(&mut store, &scope);
            dispatch(&mut store, &scope, &job);
            let mut answer = output(&job, "Use SQLite WAL for local storage.");
            let prompt = job.context_prompt_event_id.clone().unwrap();
            answer.memories[0].evidence_event_ids.push(prompt.clone());
            answer.memories[0].evidence_quotes.push(EvidenceQuote {
                event_id: prompt,
                quote: "Use SQLite WAL for local storage.".to_owned(),
            });
            let ack = store
                .complete(&scope, &job.id, &job.claim_token, &answer, &known_usage())
                .unwrap();
            if index == 0 {
                memory_id = Some(ack.created_ids[0].clone());
            } else {
                assert!(ack.created_ids.is_empty());
                assert_eq!(ack.deduplicated_ids, vec![memory_id.clone().unwrap()]);
            }
        }
        let id = memory_id.unwrap();
        let mut memory = MemoryStore::open(&db).unwrap();
        assert_eq!(
            memory
                .get(&scope, &id)
                .unwrap()
                .unwrap()
                .observer_evidence
                .len(),
            16
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM capture_memory_refs WHERE memory_id=?",
                    [&id],
                    |r| unsigned(r, 0)
                )
                .unwrap(),
            20
        );
        memory.forget(&scope, &id).unwrap();
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM capture_events WHERE body!='{}'",
                    [],
                    |r| unsigned(r, 0)
                )
                .unwrap(),
            0
        );
        assert!(memory.get(&scope, &id).unwrap().is_none());
    }

    #[test]
    fn provider_metadata_is_bounded_and_inspection_excludes_source_bodies() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(
            &db,
            &scope,
            "a",
            "Use SQLite WAL SOURCE_PROMPT_PRIVATE_MARKER.",
        );
        let job = ready(&mut store, &scope);
        assert!(
            store
                .mark_dispatched(&scope, &job.id, &job.claim_token)
                .is_err()
        );
        assert!(
            store
                .record_provider(
                    &scope,
                    &job.id,
                    &job.claim_token,
                    &json!({"prompt":"SOURCE_PROMPT_PRIVATE_MARKER"})
                )
                .is_err()
        );
        assert!(
            store
                .record_provider(
                    &scope,
                    &job.id,
                    &job.claim_token,
                    &json!({"model":"pwd=secret"})
                )
                .is_err()
        );
        dispatch(&mut store, &scope, &job);
        let inspection = store.inspect(&scope, &job.id).unwrap();
        assert_eq!(inspection["attempts"][0]["metadata"]["pid"], 1);
        let serialized = json(&inspection).unwrap();
        assert!(!serialized.contains("SOURCE_PROMPT_PRIVATE_MARKER"));
        assert!(!serialized.contains("targets"));
        assert!(!serialized.contains("claim_token"));
        assert_eq!(store.configured_projects().unwrap().len(), 1);
    }

    #[test]
    fn content_keys_normalize_whitespace_but_preserve_technical_case_and_paths() {
        let files = vec!["src/Catalog.rs".to_owned()];
        assert_eq!(
            content_hash("decision", "SQLite  WAL", "Use\n SQLite\tWAL", &files).unwrap(),
            content_hash("decision", "SQLite WAL", "Use SQLite WAL", &files).unwrap()
        );
        assert_ne!(
            content_hash("decision", "SQLite WAL", "Use SQLite WAL", &files).unwrap(),
            content_hash("decision", "SQLite WAL", "Use sqlite WAL", &files).unwrap()
        );
        assert_ne!(
            content_hash("decision", "SQLite WAL", "Use SQLite WAL", &files).unwrap(),
            content_hash(
                "decision",
                "SQLite WAL",
                "Use SQLite WAL",
                &["src/catalog.rs".to_owned()]
            )
            .unwrap()
        );
    }

    #[test]
    fn migration_failure_rolls_back_all_new_tables_and_schema_version() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(super::super::store::SCHEMA).unwrap();
        conn.execute_batch(super::super::capture_store::SCHEMA_V2)
            .unwrap();
        conn.pragma_update(None, "application_id", 0x434d454d_i32)
            .unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute_batch("CREATE TABLE observer_memory_evidence(existing TEXT)")
            .unwrap();
        drop(conn);
        assert!(MemoryStore::open(&db).is_err());
        let conn = Connection::open(&db).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('observer_control','observer_runs','observer_jobs','observer_attempts')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='capture_events'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn multiple_evidence_quotes_remain_readable_after_capture_retention() {
        let tmp = tempdir().unwrap();
        let db = tmp.path().join("memory.sqlite3");
        let scope = Scope::resolve(tmp.path()).unwrap();
        let mut store = ObserverStore::open(&db).unwrap();
        activate(&mut store, &scope);
        batch(&db, &scope, "a", "Use SQLite WAL for local storage.");
        let job = ready(&mut store, &scope);
        dispatch(&mut store, &scope, &job);
        let mut answer = output(&job, "Use SQLite WAL for local storage.");
        let prompt = job.context_prompt_event_id.clone().unwrap();
        answer.memories[0].evidence_event_ids.push(prompt.clone());
        answer.memories[0].evidence_quotes.push(EvidenceQuote {
            event_id: prompt,
            quote: "Use SQLite WAL for local storage.".to_owned(),
        });
        let ack = store
            .complete(&scope, &job.id, &job.claim_token, &answer, &known_usage())
            .unwrap();
        store
            .conn
            .execute("UPDATE capture_events SET expires_at_ms=0", [])
            .unwrap();
        CaptureStore::open(&db)
            .unwrap()
            .expire_and_retain()
            .unwrap();
        let saved = MemoryStore::open(&db)
            .unwrap()
            .get(&scope, &ack.created_ids[0])
            .unwrap()
            .unwrap();
        assert_eq!(saved.observer_evidence.len(), 2);
        assert!(
            saved
                .observer_evidence
                .iter()
                .all(|e| e.quote == "Use SQLite WAL for local storage.")
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM capture_events WHERE body!='{}'",
                    [],
                    |r| unsigned(r, 0)
                )
                .unwrap(),
            0
        );
    }
}
