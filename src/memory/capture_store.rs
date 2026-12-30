//! Durable capture and safe batch preparation. No model calls or inferred memories.
use super::{
    capture_model::*,
    model::{MemoryError, Result},
    scope::Scope,
    store::{MemoryStore, redact_visible},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) const SCHEMA_V2: &str = "
CREATE TABLE capture_sessions (
 project_id TEXT NOT NULL REFERENCES projects(id), session_id TEXT NOT NULL,
 started_at_ms INTEGER NOT NULL,last_seen_ms INTEGER NOT NULL,closed_at_ms INTEGER,
 PRIMARY KEY(project_id,session_id)
) WITHOUT ROWID;
CREATE TABLE capture_agents (
 project_id TEXT NOT NULL,session_id TEXT NOT NULL,agent_id TEXT NOT NULL,
 parent_agent_id TEXT,started_at_ms INTEGER NOT NULL,last_seen_ms INTEGER NOT NULL,
 PRIMARY KEY(project_id,session_id,agent_id),
 FOREIGN KEY(project_id,session_id) REFERENCES capture_sessions(project_id,session_id)
) WITHOUT ROWID;
CREATE TABLE capture_events (
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,project_id TEXT NOT NULL,
 session_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT,kind TEXT NOT NULL,
 body TEXT NOT NULL,fingerprint BLOB NOT NULL,identity_known INTEGER NOT NULL,
 redacted INTEGER NOT NULL,received_at_ms INTEGER NOT NULL,expires_at_ms INTEGER NOT NULL,
 content_cleared INTEGER NOT NULL DEFAULT 0,job_id TEXT,
 FOREIGN KEY(project_id,session_id,agent_id) REFERENCES capture_agents(project_id,session_id,agent_id)
);
CREATE INDEX capture_event_scope ON capture_events(project_id,session_id,agent_id,seq);
CREATE INDEX capture_event_expiry ON capture_events(expires_at_ms,content_cleared);
CREATE TABLE capture_jobs (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id),session_id TEXT NOT NULL,
 agent_id TEXT NOT NULL,turn_id TEXT,payload TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('pending','running','completed','expired')),
 created_at_ms INTEGER NOT NULL,expires_at_ms INTEGER NOT NULL,
 lease_token TEXT,lease_until_ms INTEGER,attempts INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX capture_job_queue ON capture_jobs(state,created_at_ms);
CREATE TABLE capture_job_events (
 job_id TEXT NOT NULL REFERENCES capture_jobs(id),event_id TEXT NOT NULL REFERENCES capture_events(id),
 PRIMARY KEY(job_id,event_id)
) WITHOUT ROWID;
CREATE TABLE capture_batches (
 id TEXT PRIMARY KEY,job_id TEXT NOT NULL UNIQUE REFERENCES capture_jobs(id),
 project_id TEXT NOT NULL REFERENCES projects(id),payload TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('awaiting_provider','expired')),
 prepared_at_ms INTEGER NOT NULL,expires_at_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX capture_batch_scope ON capture_batches(project_id,state,prepared_at_ms);
CREATE TABLE capture_clients (
 project_id TEXT NOT NULL,session_id TEXT NOT NULL,agent_id TEXT NOT NULL,expires_at_ms INTEGER NOT NULL,
 PRIMARY KEY(project_id,session_id,agent_id)
) WITHOUT ROWID;
CREATE TABLE capture_memory_refs (
 event_id TEXT NOT NULL REFERENCES capture_events(id),memory_id TEXT NOT NULL REFERENCES memories(id),
 PRIMARY KEY(event_id,memory_id)
) WITHOUT ROWID;
CREATE TABLE capture_worker_control (
 id INTEGER PRIMARY KEY CHECK(id=1),enabled INTEGER NOT NULL DEFAULT 1,
 stop_requested INTEGER NOT NULL DEFAULT 0,token TEXT,pid INTEGER,birth TEXT,
 started_at_ms INTEGER,heartbeat_at_ms INTEGER
);
INSERT INTO capture_worker_control(id) VALUES(1);
";

const EVENT_TTL: i64 = 24 * 60 * 60 * 1000;
const JOB_TTL: i64 = 5 * 60 * 1000;
const CLIENT_TTL: i64 = 15 * 1000;
const MAX_EVENT_BYTES: usize = 12 * 1024;
const MAX_BATCH_BYTES: usize = 64 * 1024;
const MAX_BATCH_CHARACTERS: usize = 18_000;
const EVENT_SELECT: &str =
    "SELECT id,project_id,seq,received_at_ms,expires_at_ms,identity_known,body FROM capture_events";

pub struct CaptureStore {
    conn: Connection,
    ticket: super::lifecycle::ClientTicket,
}

struct CompletionJob {
    project: String,
    body: String,
    state: String,
    owner: Option<String>,
    lease: Option<i64>,
    expires: i64,
}

struct AbandonedGroup {
    project: String,
    root: String,
    session: String,
    agent: String,
    turn: Option<String>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

fn opaque(prefix: &str, parts: &[&[u8]]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(b"cdx-mem/capture/v1");
    for part in parts {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("{prefix}_{}", &hash.finalize().to_hex()[..32])
}

fn clean_id(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 256
        || value.chars().any(char::is_control)
        || redact_visible(value).1
    {
        Err(MemoryError::InvalidInput(
            "A capture identifier is invalid.",
        ))
    } else {
        Ok(())
    }
}

fn clean_payload(value: &mut Value, depth: usize) -> Result<bool> {
    if depth > 10 {
        return Err(MemoryError::InvalidInput(
            "The event payload is too deeply nested.",
        ));
    }
    let mut changed = false;
    match value {
        Value::String(text) => {
            if text.len() > MAX_EVENT_BYTES
                || text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
            {
                return Err(MemoryError::InvalidInput(
                    "The event contains oversized or invalid visible text.",
                ));
            }
            let (safe, redacted) = redact_visible(text);
            *text = safe;
            changed = redacted;
        }
        Value::Array(items) => {
            if items.len() > 64 {
                return Err(MemoryError::InvalidInput(
                    "The event array exceeds its limit.",
                ));
            }
            for item in items {
                changed |= clean_payload(item, depth + 1)?;
            }
        }
        Value::Object(items) => {
            if items.len() > 64 {
                return Err(MemoryError::InvalidInput(
                    "The event object exceeds its limit.",
                ));
            }
            for (key, item) in items {
                if key.len() > 128
                    || key.chars().any(char::is_control)
                    || matches!(
                        key.as_str(),
                        "analysis" | "reasoning" | "chain_of_thought" | "private_reasoning"
                    )
                {
                    return Err(MemoryError::InvalidInput(
                        "The event contains a non-visible or invalid field.",
                    ));
                }
                let lower = key.to_ascii_lowercase();
                if [
                    "password",
                    "passwd",
                    "secret",
                    "api_key",
                    "api-key",
                    "apikey",
                    "authorization",
                    "access_token",
                    "client_secret",
                ]
                .iter()
                .any(|name| lower == *name || lower.ends_with(&format!("_{name}")))
                {
                    *item = Value::String("[REDACTED]".to_owned());
                    changed = true;
                } else {
                    changed |= clean_payload(item, depth + 1)?;
                }
            }
        }
        _ => (),
    }
    Ok(changed)
}

fn admitted(event: &CapturedEvent) -> Result<CapturedEvent> {
    if event.schema_version != 1
        || ![
            "SessionStart",
            "UserPromptSubmit",
            "PostToolUse",
            "Stop",
            "PreCompact",
            "PostCompact",
            "SubagentStart",
            "SubagentStop",
            "SessionEnd",
            "Interrupt",
        ]
        .contains(&event.kind.as_str())
    {
        return Err(MemoryError::InvalidInput(
            "The capture event version or kind is unsupported.",
        ));
    }
    clean_id(&event.session_id)?;
    for id in [
        &event.agent_id,
        &event.parent_agent_id,
        &event.tool_use_id,
        &event.event_id,
        &event.turn_id,
    ]
    .into_iter()
    .flatten()
    {
        clean_id(id)?;
    }
    if event.sequence.is_some_and(|sequence| sequence < 0)
        || event.timestamp.is_some_and(|timestamp| timestamp < 0)
    {
        return Err(MemoryError::InvalidInput(
            "Event time and sequence must not be negative.",
        ));
    }
    let mut safe = event.clone();
    safe.redacted |= clean_payload(&mut safe.payload, 0)?;
    if serde_json::to_vec(&safe)
        .map_err(|_| MemoryError::Storage)?
        .len()
        > MAX_EVENT_BYTES
    {
        return Err(MemoryError::InvalidInput(
            "The complete capture event exceeds twelve KiB.",
        ));
    }
    Ok(safe)
}

fn event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredEvent> {
    let body: String = row.get(6)?;
    let event = serde_json::from_str(&body).map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(StoredEvent {
        id: row.get(0)?,
        project_id: row.get(1)?,
        sequence: row.get(2)?,
        received_at_ms: row.get(3)?,
        expires_at_ms: row.get(4)?,
        identity_known: row.get(5)?,
        event,
    })
}

fn reference_ids(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            for (at, _) in text.match_indices("mem_") {
                if let Some(id) = text.get(at..at + 36)
                    && id[4..].bytes().all(|c| c.is_ascii_hexdigit())
                    && !out.iter().any(|old| old == id)
                {
                    out.push(id.to_owned());
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                reference_ids(item, out);
            }
        }
        Value::Object(items) => {
            for item in items.values() {
                reference_ids(item, out);
            }
        }
        _ => (),
    }
}

fn bounded_prompt(value: &Value) -> Value {
    let text = value
        .get("prompt")
        .or_else(|| value.get("text"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    Value::String(super::model::truncate_chars(&text, 4000))
}

fn meaningful(event: &CapturedEvent) -> bool {
    fn visible(value: &Value) -> bool {
        match value {
            Value::String(text) => !text.trim().is_empty(),
            Value::Array(items) => items.iter().any(visible),
            Value::Object(items) => items.values().any(visible),
            _ => false,
        }
    }
    ["UserPromptSubmit", "PostToolUse", "Stop", "SubagentStop"].contains(&event.kind.as_str())
        && visible(&event.payload)
}

impl CaptureStore {
    pub(super) fn set_busy_timeout(&self, timeout: Duration) -> Result<Duration> {
        let previous: i64 = self
            .conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        self.conn.busy_timeout(timeout)?;
        Ok(Duration::from_millis(
            previous.try_into().map_err(|_| MemoryError::Storage)?,
        ))
    }

    /// Retain the original lifecycle/project snapshot while autoensure starts.
    /// The guard performs SELECTs only; an unknown valid actor is never inserted.
    pub(super) fn bootstrap_guard(
        &self,
        scope: &Scope,
        event: &CapturedEvent,
    ) -> Result<Option<rusqlite::Transaction<'_>>> {
        self.conn.busy_timeout(Duration::from_millis(25))?;
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)?
            || !super::lifecycle::guard_actor_readonly(
                &tx,
                scope,
                &event.session_id,
                event.agent_id.as_deref(),
                false,
            )?
        {
            return Ok(None);
        }
        Ok(Some(tx))
    }

    pub fn client_ticket(&self) -> super::lifecycle::ClientTicket {
        self.ticket.clone()
    }

    pub(super) fn codebase_pending(&self) -> Result<bool> {
        super::codebase::pending_on(&self.conn)
    }

    pub(super) fn worker_allowed(&self, token: Option<&str>) -> Result<bool> {
        super::lifecycle::worker_allowed_on(&self.conn, token)
    }

    pub(super) fn into_connection(self) -> Connection {
        self.conn
    }

    pub fn open(path: &Path) -> Result<Self> {
        let store = MemoryStore::open(path)?;
        let ticket = store.client_ticket();
        Ok(Self {
            conn: store.into_connection(),
            ticket,
        })
    }
    pub fn open_for_hook(path: &Path) -> Result<Self> {
        let store = MemoryStore::open_for_capture(path)?;
        let ticket = store.client_ticket();
        Ok(Self {
            conn: store.into_connection(),
            ticket,
        })
    }

    #[cfg(test)]
    pub fn ingest(&mut self, scope: &Scope, event: &CapturedEvent) -> Result<IngestReceipt> {
        self.ingest_at(scope, event, now_ms())
    }

    #[cfg(test)]
    pub fn ingest_guarded(
        &mut self,
        scope: &Scope,
        event: &CapturedEvent,
        ticket: Option<&super::lifecycle::ClientTicket>,
    ) -> Result<IngestReceipt> {
        self.ingest_at_guarded(scope, event, now_ms(), ticket)
    }
    pub(super) fn ingest_hook_guarded(
        &mut self,
        scope: &Scope,
        event: &CapturedEvent,
        ticket: Option<&super::lifecycle::ClientTicket>,
        hints: &[String],
    ) -> Result<(IngestReceipt, Option<MemoryError>)> {
        self.ingest_at_with_code(scope, event, now_ms(), ticket, Some(hints))
    }

    #[cfg(test)]
    fn ingest_at(
        &mut self,
        scope: &Scope,
        event: &CapturedEvent,
        now: i64,
    ) -> Result<IngestReceipt> {
        self.ingest_at_guarded(scope, event, now, None)
    }

    #[cfg(test)]
    fn ingest_at_guarded(
        &mut self,
        scope: &Scope,
        event: &CapturedEvent,
        now: i64,
        ticket: Option<&super::lifecycle::ClientTicket>,
    ) -> Result<IngestReceipt> {
        self.ingest_at_with_code(scope, event, now, ticket, None)
            .map(|(receipt, _)| receipt)
    }
    fn ingest_at_with_code(
        &mut self,
        scope: &Scope,
        event: &CapturedEvent,
        now: i64,
        ticket: Option<&super::lifecycle::ClientTicket>,
        hints: Option<&[String]>,
    ) -> Result<(IngestReceipt, Option<MemoryError>)> {
        self.conn.busy_timeout(Duration::from_millis(25))?;
        let mut event = admitted(event)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(ticket) = ticket {
            ticket.in_connection(&tx, scope, true)?;
        }
        self.ticket.in_connection(&tx, scope, true)?;
        super::lifecycle::guard_actor(
            &tx,
            scope,
            &event.session_id,
            event.agent_id.as_deref(),
            true,
        )?;
        let git = super::branches::bind(&tx, scope)?;
        event.branch = git.current;
        event.branch_generation =
            super::branches::generation(&tx, scope.id(), event.branch.as_deref())?;
        let body = serde_json::to_string(&event).map_err(|_| MemoryError::Storage)?;
        let fingerprint = blake3::hash(body.as_bytes());
        let agent = event.agent_id.as_deref().unwrap_or("");
        let turn_identity =
            if ["UserPromptSubmit", "Stop", "SubagentStop"].contains(&event.kind.as_str()) {
                event.turn_id.as_deref()
            } else {
                None
            };
        let source = event
            .event_id
            .as_deref()
            .or(event.tool_use_id.as_deref())
            .or(turn_identity);
        let identity_known = source.is_some();
        let nonce: String =
            tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        let mut id = opaque(
            "evt",
            &[
                scope.id().as_bytes(),
                event.session_id.as_bytes(),
                agent.as_bytes(),
                event.kind.as_bytes(),
                source.unwrap_or(&nonce).as_bytes(),
            ],
        );
        if let Some(branch) = &event.branch {
            id = opaque(
                "evt",
                &[
                    id.as_bytes(),
                    b"branch/v1",
                    branch.as_bytes(),
                    &event.branch_generation.to_le_bytes(),
                ],
            );
        }
        let lookup = |id: &str| {
            tx.query_row(
                "SELECT seq,fingerprint,redacted,job_id FROM capture_events WHERE id=?",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
        };
        let mut existing: Option<(i64, Vec<u8>, bool, Option<String>)> = lookup(&id)?;
        if let Some((_, saved, _, _)) = existing.as_ref()
            && saved != fingerprint.as_bytes()
            && event.kind == "UserPromptSubmit"
            && event.event_id.is_none()
            && event.tool_use_id.is_none()
            && event.turn_id.is_some()
        {
            let (previous_body, cleared): (String, bool) = tx.query_row(
                "SELECT body,content_cleared FROM capture_events WHERE id=?",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if cleared || blake3::hash(previous_body.as_bytes()).as_bytes() != saved.as_slice() {
                return Err(MemoryError::Conflict);
            }
            let previous: CapturedEvent =
                serde_json::from_str(&previous_body).map_err(|_| MemoryError::Conflict)?;
            if previous.event_id.is_some()
                || previous.tool_use_id.is_some()
                || previous.turn_id != event.turn_id
            {
                return Err(MemoryError::Conflict);
            }
            let prompt = event.payload["prompt"]
                .as_str()
                .filter(|prompt| !prompt.trim().is_empty())
                .ok_or(MemoryError::Conflict)?;
            let previous_prompt = previous.payload["prompt"]
                .as_str()
                .filter(|prompt| !prompt.trim().is_empty())
                .ok_or(MemoryError::Conflict)?;
            if previous_prompt == prompt {
                return Err(MemoryError::Conflict);
            }
            // Keep historical IDs; only a confirmed distinct steer gets a second identity.
            id = opaque(
                "evt",
                &[id.as_bytes(), b"same-turn-prompt/v1", prompt.as_bytes()],
            );
            existing = lookup(&id)?;
        }
        if let Some((sequence, saved, redacted, job_id)) = existing {
            if saved != fingerprint.as_bytes() {
                return Err(MemoryError::Conflict);
            }
            let code_error =
                Self::enqueue_hook_code(&tx, ticket.unwrap_or(&self.ticket), scope, &event, hints)?;
            tx.commit()?;
            return Ok((
                IngestReceipt {
                    id,
                    project_id: scope.id().to_owned(),
                    sequence,
                    duplicate: true,
                    redacted,
                    identity_known,
                    job_id,
                },
                code_error,
            ));
        }
        let mut refs = Vec::new();
        reference_ids(&event.payload, &mut refs);
        let mut admitted_refs = Vec::new();
        for reference in refs {
            let state: Option<String> = tx
                .query_row(
                    "SELECT state FROM memories WHERE project_id=? AND id=?",
                    params![scope.id(), reference],
                    |row| row.get(0),
                )
                .optional()?;
            if state.as_deref() == Some("forgotten") {
                return Err(MemoryError::Conflict);
            }
            if state.is_some() {
                admitted_refs.push(reference);
            }
        }
        tx.execute("INSERT INTO projects(id,root,scope_policy,created_at) VALUES(?,?,?,?) ON CONFLICT(id) DO NOTHING",
            params![scope.id(),scope.root().to_string_lossy(),scope.policy(),now/1000])?;
        tx.execute("INSERT INTO capture_sessions(project_id,session_id,started_at_ms,last_seen_ms) VALUES(?,?,?,?)
            ON CONFLICT(project_id,session_id) DO UPDATE SET last_seen_ms=excluded.last_seen_ms",
            params![scope.id(),event.session_id,now,now])?;
        tx.execute("INSERT INTO capture_agents(project_id,session_id,agent_id,parent_agent_id,started_at_ms,last_seen_ms)
            VALUES(?,?,?,?,?,?) ON CONFLICT(project_id,session_id,agent_id) DO UPDATE SET last_seen_ms=excluded.last_seen_ms",
            params![scope.id(),event.session_id,agent,event.parent_agent_id,now,now])?;
        tx.execute("INSERT INTO capture_events(id,project_id,session_id,agent_id,turn_id,kind,body,fingerprint,identity_known,redacted,received_at_ms,expires_at_ms)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",params![id,scope.id(),event.session_id,agent,event.turn_id,event.kind,body,fingerprint.as_bytes().as_slice(),identity_known,event.redacted,now,now+EVENT_TTL])?;
        let sequence = tx.last_insert_rowid();
        for reference in admitted_refs {
            tx.execute(
                "INSERT INTO capture_memory_refs(event_id,memory_id) VALUES(?,?)",
                params![id, reference],
            )?;
        }
        tx.execute("INSERT INTO capture_clients(project_id,session_id,agent_id,expires_at_ms) VALUES(?,?,?,?)
            ON CONFLICT(project_id,session_id,agent_id) DO UPDATE SET expires_at_ms=excluded.expires_at_ms",
            params![scope.id(),event.session_id,agent,now+CLIENT_TTL])?;
        let job_id = if [
            "Stop",
            "SubagentStop",
            "PreCompact",
            "SessionEnd",
            "Interrupt",
        ]
        .contains(&event.kind.as_str())
        {
            Self::seal(&tx, scope, &event, sequence, now)?
        } else {
            None
        };
        if event.kind == "SessionEnd" {
            tx.execute(
                "UPDATE capture_sessions SET closed_at_ms=? WHERE project_id=? AND session_id=?",
                params![now, scope.id(), event.session_id],
            )?;
            tx.execute(
                "DELETE FROM capture_clients WHERE project_id=? AND session_id=?",
                params![scope.id(), event.session_id],
            )?;
        }
        let code_error =
            Self::enqueue_hook_code(&tx, ticket.unwrap_or(&self.ticket), scope, &event, hints)?;
        tx.commit()?;
        Ok((
            IngestReceipt {
                id,
                project_id: scope.id().to_owned(),
                sequence,
                duplicate: false,
                redacted: event.redacted,
                identity_known,
                job_id,
            },
            code_error,
        ))
    }
    fn enqueue_hook_code(
        conn: &Connection,
        ticket: &super::lifecycle::ClientTicket,
        scope: &Scope,
        event: &CapturedEvent,
        hints: Option<&[String]>,
    ) -> Result<Option<MemoryError>> {
        let Some(hints) = hints else { return Ok(None) };
        conn.execute_batch("SAVEPOINT capture_code_request")?;
        match super::codebase::request_in_transaction(
            conn,
            ticket,
            scope,
            &event.kind,
            &event.session_id,
            hints,
        ) {
            Ok(_) => {
                conn.execute_batch("RELEASE capture_code_request")?;
                Ok(None)
            }
            Err(error @ (MemoryError::Busy | MemoryError::Conflict)) => Err(error),
            Err(error) => {
                conn.execute_batch(
                    "ROLLBACK TO capture_code_request; RELEASE capture_code_request",
                )?;
                Ok(Some(error))
            }
        }
    }

    fn seal(
        conn: &Connection,
        scope: &Scope,
        closing: &CapturedEvent,
        cutoff: i64,
        now: i64,
    ) -> Result<Option<String>> {
        Self::seal_stored(
            conn,
            scope.id(),
            &scope.root().to_string_lossy(),
            closing,
            cutoff,
            now,
            None,
        )
    }

    fn seal_stored(
        conn: &Connection,
        project: &str,
        root: &str,
        closing: &CapturedEvent,
        cutoff: i64,
        now: i64,
        explicit_reason: Option<&str>,
    ) -> Result<Option<String>> {
        let reason = explicit_reason.or(match closing.kind.as_str() {
            "SessionEnd" => Some("session_ended_without_turn_stop"),
            "PreCompact" => Some("checkpoint_before_turn_stop"),
            "Interrupt" => Some("turn_interrupted"),
            _ => None,
        });
        let agent = closing.agent_id.as_deref().unwrap_or("");
        let turns = if closing.turn_id.is_none()
            && ["SessionEnd", "PreCompact", "Interrupt"].contains(&closing.kind.as_str())
        {
            let mut statement=conn.prepare("SELECT turn_id FROM capture_events WHERE project_id=? AND session_id=? AND agent_id=? AND seq<=?
                AND job_id IS NULL AND content_cleared=0 AND expires_at_ms>? AND kind IN ('UserPromptSubmit','PostToolUse','Stop','SubagentStop') GROUP BY turn_id ORDER BY MIN(seq)")?;
            statement
                .query_map(
                    params![project, closing.session_id, agent, cutoff, now],
                    |row| row.get::<_, Option<String>>(0),
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            vec![closing.turn_id.clone()]
        };
        let mut first = None;
        for turn in turns {
            let mut closing = closing.clone();
            closing.turn_id = turn;
            let sql=format!("{EVENT_SELECT} WHERE project_id=? AND session_id=? AND agent_id=? AND seq<=? AND turn_id IS ?
                AND job_id IS NULL AND content_cleared=0 AND expires_at_ms>? AND kind IN ('UserPromptSubmit','PostToolUse','Stop','SubagentStop') ORDER BY seq");
            let mut statement = conn.prepare(&sql)?;
            let events = statement
                .query_map(
                    params![
                        project,
                        closing.session_id,
                        agent,
                        cutoff,
                        closing.turn_id,
                        now
                    ],
                    event_row,
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut segment = Vec::new();
            for event in events {
                if !segment.is_empty()
                    && (segment.first().is_some_and(|first: &StoredEvent| {
                        first.event.branch != event.event.branch
                            || first.event.branch_generation != event.event.branch_generation
                    }) || (event.event.kind == "UserPromptSubmit"
                        && segment
                            .iter()
                            .any(|e: &StoredEvent| e.event.kind == "UserPromptSubmit")))
                    && let Some(id) = Self::seal_segment(
                        conn,
                        project,
                        root,
                        &closing,
                        std::mem::take(&mut segment),
                        now,
                        Some("next_prompt_before_turn_stop"),
                    )?
                {
                    first.get_or_insert(id);
                }
                segment.push(event);
            }
            if let Some(id) =
                Self::seal_segment(conn, project, root, &closing, segment, now, reason)?
            {
                first.get_or_insert(id);
            }
        }
        Ok(first)
    }

    fn seal_segment(
        conn: &Connection,
        project: &str,
        root: &str,
        closing: &CapturedEvent,
        events: Vec<StoredEvent>,
        now: i64,
        reason: Option<&str>,
    ) -> Result<Option<String>> {
        let agent = closing.agent_id.as_deref().unwrap_or("");
        if !events.iter().any(|event| meaningful(&event.event)) {
            return Ok(None);
        }
        let cutoff = events.last().map_or(0, |event| event.sequence);
        let mut prompt = events
            .iter()
            .find(|event| event.event.kind == "UserPromptSubmit")
            .map(|event| serde_json::to_string(&event.event).map(|body| (event.id.clone(), body)))
            .transpose()
            .map_err(|_| MemoryError::Storage)?;
        if prompt.is_none() && closing.turn_id.is_some() {
            prompt=conn.query_row("SELECT id,body FROM capture_events WHERE project_id=? AND session_id=? AND agent_id=?
                AND kind='UserPromptSubmit' AND seq<=? AND content_cleared=0 AND expires_at_ms>? AND turn_id IS ? ORDER BY seq DESC LIMIT 1",
                params![project,closing.session_id,agent,cutoff,now,closing.turn_id],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
        }
        let branch = events.first().and_then(|event| event.event.branch.clone());
        let branch_generation = events
            .first()
            .map_or(0, |event| event.event.branch_generation);
        if let Some((_, body)) = &prompt {
            let source: CapturedEvent =
                serde_json::from_str(body).map_err(|_| MemoryError::Storage)?;
            if source.branch != branch || source.branch_generation != branch_generation {
                prompt = None;
            }
        }
        let context_prompt = prompt
            .as_ref()
            .map(|(_, body)| {
                serde_json::from_str::<CapturedEvent>(body)
                    .map(|event| bounded_prompt(&event.payload))
            })
            .transpose()
            .map_err(|_| MemoryError::Storage)?;
        let mut gaps = Vec::new();
        if let Some(reason) = reason {
            gaps.push(reason.to_owned());
        }
        if closing.turn_id.is_none() {
            gaps.push("turn_identity_unavailable".to_owned());
        }
        if prompt.is_none() {
            gaps.push("prompt_not_captured".to_owned());
        }
        let stops: Vec<_> = events
            .iter()
            .filter(|event| ["Stop", "SubagentStop"].contains(&event.event.kind.as_str()))
            .collect();
        if stops.is_empty() {
            gaps.push("turn_stop_not_captured".to_owned());
        } else if !stops.iter().any(|event| meaningful(&event.event)) {
            gaps.push("final_response_not_available".to_owned());
        }
        let previous:i64=conn.query_row("SELECT COUNT(*) FROM capture_events WHERE project_id=? AND session_id=? AND agent_id=? AND turn_id IS ? AND seq<? AND job_id IS NOT NULL",
            params![project,closing.session_id,agent,closing.turn_id,cutoff],|row|row.get(0))?;
        if previous > 0 {
            gaps.push("prior_events_in_another_batch".to_owned());
        }
        let mut context = BatchContext {
            branch,
            branch_generation,
            project_root: root.to_owned(),
            session_id: closing.session_id.clone(),
            agent_id: closing.agent_id.clone(),
            turn_id: closing.turn_id.clone(),
            prompt: context_prompt,
            captured_from: "visible_hooks".to_owned(),
            incomplete: !gaps.is_empty(),
            gaps,
        };
        let mut first = None;
        let mut chunk = Vec::new();
        for event in events {
            chunk.push(event);
            let bytes =
                serde_json::to_string(&Self::envelope(project, context.clone(), chunk.clone()))
                    .map_err(|_| MemoryError::Storage)?;
            if bytes.len() > MAX_BATCH_BYTES
                || bytes.chars().count() > MAX_BATCH_CHARACTERS - 256
                || chunk.len() > 32
            {
                let last = chunk.pop().unwrap();
                if chunk.is_empty() {
                    return Err(MemoryError::InvalidInput(
                        "An event cannot fit the preparation budget.",
                    ));
                }
                context.incomplete = true;
                if !context.gaps.iter().any(|gap| gap == "turn_split_by_budget") {
                    context.gaps.push("turn_split_by_budget".to_owned());
                }
                let id = Self::queue(
                    conn,
                    Self::envelope(project, context.clone(), std::mem::take(&mut chunk)),
                    prompt.as_ref().map(|(id, _)| id.as_str()),
                    now,
                )?;
                first.get_or_insert(id);
                chunk.push(last);
            }
        }
        if !chunk.is_empty() {
            let id = Self::queue(
                conn,
                Self::envelope(project, context, chunk),
                prompt.as_ref().map(|(id, _)| id.as_str()),
                now,
            )?;
            first.get_or_insert(id);
        }
        Ok(first)
    }

    fn envelope(project: &str, context: BatchContext, events: Vec<StoredEvent>) -> BatchPayload {
        BatchPayload {
            schema_version: 1,
            project_id: project.to_owned(),
            context,
            events,
            budgets: BatchBudget {
                max_input_characters: MAX_BATCH_CHARACTERS,
                approximate_input_tokens: 6000,
                max_output_tokens: 1000,
                max_calls: 1,
            },
        }
    }

    fn queue(
        conn: &Connection,
        payload: BatchPayload,
        prompt_id: Option<&str>,
        now: i64,
    ) -> Result<String> {
        let event_ids = payload
            .events
            .iter()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>()
            .join("|");
        let id = opaque(
            "job",
            &[payload.project_id.as_bytes(), event_ids.as_bytes()],
        );
        let body = serde_json::to_string(&payload).map_err(|_| MemoryError::Storage)?;
        if body.len() > MAX_BATCH_BYTES || body.chars().count() > MAX_BATCH_CHARACTERS {
            return Err(MemoryError::InvalidInput(
                "The preparation batch exceeds its budget.",
            ));
        }
        let mut expires = payload
            .events
            .iter()
            .map(|event| event.expires_at_ms)
            .fold(now.saturating_add(JOB_TTL), i64::min);
        if let Some(prompt_id) = prompt_id {
            let prompt_expires:Option<i64>=conn.query_row("SELECT expires_at_ms FROM capture_events WHERE id=? AND project_id=? AND content_cleared=0",
                params![prompt_id,payload.project_id],|row|row.get(0)).optional()?;
            expires = expires.min(prompt_expires.ok_or(MemoryError::Conflict)?);
        }
        if expires <= now {
            return Err(MemoryError::Conflict);
        }
        conn.execute("INSERT INTO capture_jobs(id,project_id,session_id,agent_id,turn_id,payload,state,created_at_ms,expires_at_ms)
            VALUES(?,?,?,?,?,?,'pending',?,?) ON CONFLICT(id) DO NOTHING",
            params![id,payload.project_id,payload.context.session_id,payload.context.agent_id.as_deref().unwrap_or(""),payload.context.turn_id,body,now,expires])?;
        for event in &payload.events {
            conn.execute(
                "UPDATE capture_events SET job_id=? WHERE id=? AND job_id IS NULL",
                params![id, event.id],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO capture_job_events(job_id,event_id) VALUES(?,?)",
                params![id, event.id],
            )?;
        }
        if let Some(prompt_id) = prompt_id {
            conn.execute(
                "INSERT OR IGNORE INTO capture_job_events(job_id,event_id) VALUES(?,?)",
                params![id, prompt_id],
            )?;
        }
        Ok(id)
    }

    pub fn claim(&mut self, token: &str, lease_seconds: u64) -> Result<Option<ClaimedJob>> {
        self.claim_at(token, lease_seconds, now_ms())
    }

    fn claim_at(
        &mut self,
        token: &str,
        lease_seconds: u64,
        now: i64,
    ) -> Result<Option<ClaimedJob>> {
        clean_id(token)?;
        if !(1..=300).contains(&lease_seconds) {
            return Err(MemoryError::InvalidInput(
                "Preparation leases must be between one and 300 seconds.",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (enabled, stop, owner): (bool, bool, Option<String>) = tx.query_row(
            "SELECT enabled,stop_requested,token FROM capture_worker_control WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if !enabled || stop {
            return Ok(None);
        }
        if owner.as_deref() != Some(token) {
            return Err(MemoryError::Conflict);
        }
        let found:Option<(String,String,String,String,String,i64)>=tx.query_row(
            "SELECT id,project_id,session_id,agent_id,payload,expires_at_ms FROM capture_jobs WHERE state='pending' AND expires_at_ms>?1
             AND NOT EXISTS(SELECT 1 FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE je.job_id=capture_jobs.id AND (e.content_cleared=1 OR e.expires_at_ms<=?1))
             ORDER BY created_at_ms,id LIMIT 1",[now],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))).optional()?;
        let Some((id, project_id, session_id, agent_id, body, expires_at_ms)) = found else {
            return Ok(None);
        };
        let lease_until_ms = (now + (lease_seconds as i64) * 1000).min(expires_at_ms);
        tx.execute("UPDATE capture_jobs SET state='running',lease_token=?,lease_until_ms=?,attempts=attempts+1 WHERE id=? AND state='pending'",
            params![token,lease_until_ms,id])?;
        let payload = serde_json::from_str(&body).map_err(|_| MemoryError::Storage)?;
        tx.commit()?;
        Ok(Some(ClaimedJob {
            id,
            project_id,
            session_id,
            agent_id: (!agent_id.is_empty()).then_some(agent_id),
            lease_token: token.to_owned(),
            lease_until_ms,
            expires_at_ms,
            payload,
        }))
    }

    pub fn complete_batch(&mut self, job_id: &str, token: &str) -> Result<PreparedBatch> {
        self.complete_at(job_id, token, now_ms())
    }

    fn complete_at(&mut self, job_id: &str, token: &str, now: i64) -> Result<PreparedBatch> {
        clean_id(job_id)?;
        clean_id(token)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job:Option<CompletionJob>=tx.query_row(
            "SELECT project_id,payload,state,lease_token,lease_until_ms,expires_at_ms FROM capture_jobs WHERE id=?",[job_id],
            |row|Ok(CompletionJob{project:row.get(0)?,body:row.get(1)?,state:row.get(2)?,owner:row.get(3)?,lease:row.get(4)?,expires:row.get(5)?})).optional()?;
        let CompletionJob {
            project,
            body,
            state,
            owner,
            lease,
            expires,
        } = job.ok_or(MemoryError::NotFound)?;
        if owner.as_deref() != Some(token)
            || expires <= now
            || !["running", "completed"].contains(&state.as_str())
            || (state == "running" && lease.is_none_or(|lease| lease <= now))
        {
            return Err(MemoryError::Conflict);
        }
        let invalid_source:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id
            WHERE je.job_id=? AND (e.content_cleared=1 OR e.expires_at_ms<=?))",params![job_id,now],|row|row.get(0))?;
        if invalid_source {
            return Err(MemoryError::Conflict);
        }
        let id = opaque("bat", &[job_id.as_bytes()]);
        tx.execute("INSERT INTO capture_batches(id,job_id,project_id,payload,state,prepared_at_ms,expires_at_ms)
            VALUES(?,?,?,?,'awaiting_provider',?,?) ON CONFLICT(job_id) DO NOTHING",params![id,job_id,project,body,now,expires])?;
        tx.execute(
            "UPDATE capture_jobs SET state='completed' WHERE id=? AND lease_token=?",
            params![job_id, token],
        )?;
        let batch=tx.query_row("SELECT id,job_id,state,payload,prepared_at_ms,expires_at_ms FROM capture_batches WHERE job_id=?",[job_id],batch_row)?;
        tx.commit()?;
        Ok(batch)
    }

    pub fn recover_expired_leases(&mut self) -> Result<RecoveryReport> {
        self.recover_at(now_ms())
    }

    pub fn seal_abandoned(&mut self) -> Result<u64> {
        self.seal_abandoned_at(now_ms())
    }

    fn seal_abandoned_at(&mut self, now: i64) -> Result<u64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let groups = {
            let mut statement=tx.prepare("SELECT e.project_id,p.root,e.session_id,e.agent_id,e.turn_id FROM capture_events e JOIN projects p ON p.id=e.project_id
                WHERE e.job_id IS NULL AND e.content_cleared=0 AND e.expires_at_ms>?
                AND e.kind IN ('UserPromptSubmit','PostToolUse','Stop','SubagentStop')
                AND EXISTS (SELECT 1 FROM json_tree(e.body,'$.payload') visible WHERE visible.type='text' AND trim(CAST(visible.atom AS TEXT),char(9)||char(10)||char(13)||' ')!='')
                AND NOT EXISTS (SELECT 1 FROM capture_clients c WHERE c.project_id=e.project_id AND c.session_id=e.session_id AND c.agent_id=e.agent_id AND c.expires_at_ms>?)
                GROUP BY e.project_id,p.root,e.session_id,e.agent_id,e.turn_id ORDER BY MIN(e.seq) LIMIT 64")?;
            statement
                .query_map(params![now, now], |row| {
                    Ok(AbandonedGroup {
                        project: row.get(0)?,
                        root: row.get(1)?,
                        session: row.get(2)?,
                        agent: row.get(3)?,
                        turn: row.get(4)?,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        let before: i64 =
            tx.query_row("SELECT COUNT(*) FROM capture_jobs", [], |row| row.get(0))?;
        for group in groups {
            // These fields select a trusted stored group. This boundary is never
            // inserted as an event and cannot impersonate an observed Stop.
            let boundary = CapturedEvent {
                branch: None,
                branch_generation: 0,
                schema_version: 1,
                kind: "Stop".to_owned(),
                session_id: group.session,
                agent_id: (!group.agent.is_empty()).then_some(group.agent),
                parent_agent_id: None,
                tool_use_id: None,
                event_id: None,
                turn_id: group.turn,
                payload: Value::Null,
                redacted: false,
                truncated: false,
                timestamp: None,
                sequence: None,
            };
            Self::seal_stored(
                &tx,
                &group.project,
                &group.root,
                &boundary,
                i64::MAX,
                now,
                Some("client_lease_expired_without_turn_stop"),
            )?;
        }
        let after: i64 = tx.query_row("SELECT COUNT(*) FROM capture_jobs", [], |row| row.get(0))?;
        tx.commit()?;
        Ok((after - before) as u64)
    }

    fn recover_at(&mut self, now: i64) -> Result<RecoveryReport> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let expired=tx.execute("UPDATE capture_jobs SET state='expired',payload='{}',lease_token=NULL,lease_until_ms=NULL
            WHERE state IN ('pending','running') AND (expires_at_ms<=?1 OR id IN
            (SELECT je.job_id FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE e.content_cleared=1 OR e.expires_at_ms<=?1))",[now])? as u64;
        let requeued = tx.execute(
            "UPDATE capture_jobs SET state='pending',lease_token=NULL,lease_until_ms=NULL
            WHERE state='running' AND lease_until_ms<=? AND expires_at_ms>?",
            params![now, now],
        )? as u64;
        tx.commit()?;
        Ok(RecoveryReport { requeued, expired })
    }

    pub fn expire_and_retain(&mut self) -> Result<RetentionReport> {
        self.retain_at(now_ms())
    }

    fn retain_at(&mut self, now: i64) -> Result<RetentionReport> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let jobs_expired=tx.execute("UPDATE capture_jobs SET state='expired',payload='{}',lease_token=NULL,lease_until_ms=NULL WHERE state!='expired' AND
            (expires_at_ms<=?1 OR id IN (SELECT je.job_id FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE e.content_cleared=1 OR e.expires_at_ms<=?1))",[now])? as u64;
        let batches_expired = tx.execute(
            "UPDATE capture_batches SET state='expired',payload='{}' WHERE state!='expired' AND
            (expires_at_ms<=?1 OR job_id IN (SELECT id FROM capture_jobs WHERE state='expired'))",
            [now],
        )? as u64;
        let events_cleared=tx.execute("UPDATE capture_events SET body='{}',content_cleared=1 WHERE expires_at_ms<=? AND content_cleared=0",[now])? as u64;
        tx.execute("DELETE FROM capture_clients WHERE expires_at_ms<=?", [now])?;
        tx.commit()?;
        Ok(RetentionReport {
            events_cleared,
            jobs_expired,
            batches_expired,
        })
    }

    pub fn events(&self, scope: &Scope, limit: usize) -> Result<Vec<StoredEvent>> {
        if !(1..=100).contains(&limit) {
            return Err(MemoryError::InvalidInput(
                "Inspection limit must be between one and 100.",
            ));
        }
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(Vec::new());
        }
        let sql = format!(
            "{EVENT_SELECT} WHERE project_id=? AND content_cleared=0 AND expires_at_ms>? ORDER BY seq DESC LIMIT ?"
        );
        let mut statement = tx.prepare(&sql)?;
        Ok(statement
            .query_map(params![scope.id(), now_ms(), limit as i64], event_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn batches(&self, scope: &Scope, limit: usize) -> Result<Vec<PreparedBatch>> {
        if !(1..=100).contains(&limit) {
            return Err(MemoryError::InvalidInput(
                "Inspection limit must be between one and 100.",
            ));
        }
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(Vec::new());
        }
        let mut statement=tx.prepare("SELECT id,job_id,state,payload,prepared_at_ms,expires_at_ms FROM capture_batches WHERE project_id=?1 AND state='awaiting_provider' AND expires_at_ms>?2
            AND NOT EXISTS(SELECT 1 FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE je.job_id=capture_batches.job_id AND (e.content_cleared=1 OR e.expires_at_ms<=?2)) ORDER BY prepared_at_ms DESC,id LIMIT ?3")?;
        Ok(statement
            .query_map(params![scope.id(), now_ms(), limit as i64], batch_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn inspect(&self, scope: &Scope, id: &str) -> Result<Option<PreparedBatch>> {
        clean_id(id)?;
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(None);
        }
        Ok(tx.query_row("SELECT id,job_id,state,payload,prepared_at_ms,expires_at_ms FROM capture_batches WHERE project_id=?1 AND id=?2 AND state='awaiting_provider' AND expires_at_ms>?3
            AND NOT EXISTS(SELECT 1 FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE je.job_id=capture_batches.job_id AND (e.content_cleared=1 OR e.expires_at_ms<=?3))",params![scope.id(),id,now_ms()],batch_row).optional()?)
    }

    pub fn status(&self) -> Result<CaptureStatus> {
        self.status_inner(None)
    }
    pub fn status_for(&self, scope: &Scope) -> Result<CaptureStatus> {
        self.status_inner(Some(scope.id()))
    }

    fn status_inner(&self, project: Option<&str>) -> Result<CaptureStatus> {
        let scalar = |sql: &str| -> Result<u64> {
            let n: i64 = self
                .conn
                .query_row(sql, params![project, project, now_ms()], |row| row.get(0))?;
            Ok(n as u64)
        };
        let jobs = |state: &str| -> Result<u64> {
            let n: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM capture_jobs WHERE (? IS NULL OR project_id=?) AND state=?",
                params![project, project, state],
                |row| row.get(0),
            )?;
            Ok(n as u64)
        };
        Ok(CaptureStatus {
            events: scalar(
                "SELECT COUNT(*) FROM capture_events WHERE (? IS NULL OR project_id=?) AND received_at_ms<=?",
            )?,
            retained_events: scalar(
                "SELECT COUNT(*) FROM capture_events WHERE (? IS NULL OR project_id=?) AND content_cleared=0 AND expires_at_ms>?",
            )?,
            pending: jobs("pending")?,
            running: jobs("running")?,
            completed: jobs("completed")?,
            expired: jobs("expired")?,
            awaiting_provider: scalar(
                "SELECT COUNT(*) FROM capture_batches WHERE (?1 IS NULL OR project_id=?2) AND state='awaiting_provider' AND expires_at_ms>?3
                AND NOT EXISTS(SELECT 1 FROM capture_job_events je JOIN capture_events e ON e.id=je.event_id WHERE je.job_id=capture_batches.job_id AND (e.content_cleared=1 OR e.expires_at_ms<=?3))",
            )?,
            active_clients: scalar(
                "SELECT COUNT(*) FROM capture_clients WHERE (? IS NULL OR project_id=?) AND expires_at_ms>?",
            )?,
            observer_enabled: self.conn.query_row("SELECT EXISTS(SELECT 1 FROM observer_control WHERE (?1 IS NULL OR project_id=?2) AND enabled=1)",params![project,project],|row|row.get(0))?,
        })
    }

    pub fn active_client_count(&self) -> Result<u64> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM capture_clients WHERE expires_at_ms>?",
            [now_ms()],
            |row| row.get(0),
        )?;
        Ok(n as u64)
    }

    pub fn register_worker(&mut self, pid: u32, birth: u64) -> Result<Option<WorkerRecord>> {
        self.register_worker_for_launch(pid, birth, None)
    }

    pub(super) fn register_worker_for_launch(
        &mut self,
        pid: u32,
        birth: u64,
        fence: Option<&super::lifecycle::WorkerLaunchFence>,
    ) -> Result<Option<WorkerRecord>> {
        let now = now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(fence) = fence
            && !super::lifecycle::worker_launch_allowed_on(&tx, fence)?
        {
            return Ok(None);
        }
        let token: String =
            tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        let changed=tx.execute("UPDATE capture_worker_control SET token=?,pid=?,birth=?,started_at_ms=?,heartbeat_at_ms=?
            WHERE id=1 AND enabled=1 AND stop_requested=0",params![token,pid,birth.to_string(),now,now])?;
        let owner = (changed == 1).then_some(WorkerRecord {
            token,
            pid,
            birth,
            started_at_ms: now,
            heartbeat_at_ms: now,
        });
        if fence.is_some()
            && let Some(owner) = &owner
        {
            super::lifecycle::record_worker_on(&tx, owner, fence)?;
        }
        tx.commit()?;
        Ok(owner)
    }

    pub fn enable_worker(&mut self) -> Result<()> {
        self.conn.execute(
            "UPDATE capture_worker_control SET enabled=1,stop_requested=0 WHERE id=1",
            [],
        )?;
        Ok(())
    }

    pub fn heartbeat(&mut self, token: &str) -> Result<bool> {
        clean_id(token)?;
        let changed=self.conn.execute("UPDATE capture_worker_control SET heartbeat_at_ms=? WHERE id=1 AND token=? AND enabled=1 AND stop_requested=0",params![now_ms(),token])?;
        Ok(changed == 1)
    }

    #[cfg(test)]
    pub fn request_stop(&mut self) -> Result<WorkerControl> {
        self.conn.execute(
            "UPDATE capture_worker_control SET enabled=0,stop_requested=1 WHERE id=1",
            [],
        )?;
        self.worker_control()
    }

    pub fn release_worker(&mut self, token: &str) -> Result<()> {
        clean_id(token)?;
        self.conn.execute("UPDATE capture_worker_control SET token=NULL,pid=NULL,birth=NULL,started_at_ms=NULL,heartbeat_at_ms=NULL WHERE id=1 AND token=?",[token])?;
        Ok(())
    }

    pub fn worker_control(&self) -> Result<WorkerControl> {
        self.conn.query_row("SELECT enabled,stop_requested,token,pid,birth,started_at_ms,heartbeat_at_ms FROM capture_worker_control WHERE id=1",[],|row|{
            let token:Option<String>=row.get(2)?;
            let worker=if let Some(token)=token {
                let birth:String=row.get(4)?;
                Some(WorkerRecord{token,pid:row.get(3)?,birth:birth.parse().map_err(|_|rusqlite::Error::InvalidQuery)?,started_at_ms:row.get(5)?,heartbeat_at_ms:row.get(6)?})
            }else{None};
            Ok(WorkerControl{enabled:row.get(0)?,stop_requested:row.get(1)?,worker})
        }).map_err(Into::into)
    }

    pub fn flush_session(
        &mut self,
        scope: &Scope,
        session_id: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<String>> {
        clean_id(session_id)?;
        if let Some(agent) = agent_id {
            clean_id(agent)?;
        }
        let closing = CapturedEvent {
            branch: None,
            branch_generation: 0,
            schema_version: 1,
            kind: "SessionEnd".to_owned(),
            session_id: session_id.to_owned(),
            agent_id: agent_id.map(str::to_owned),
            parent_agent_id: None,
            tool_use_id: None,
            event_id: None,
            turn_id: None,
            payload: Value::Null,
            redacted: false,
            truncated: false,
            timestamp: None,
            sequence: None,
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.ticket.in_connection(&tx, scope, true)?;
        super::lifecycle::guard_actor(&tx, scope, session_id, agent_id, true)?;
        let job = Self::seal_stored(
            &tx,
            scope.id(),
            &scope.root().to_string_lossy(),
            &closing,
            i64::MAX,
            now_ms(),
            Some("manual_flush_without_turn_stop"),
        )?;
        tx.commit()?;
        Ok(job)
    }
}

fn batch_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PreparedBatch> {
    let body: String = row.get(3)?;
    Ok(PreparedBatch {
        id: row.get(0)?,
        job_id: row.get(1)?,
        state: row.get(2)?,
        payload: serde_json::from_str(&body).map_err(|_| rusqlite::Error::InvalidQuery)?,
        prepared_at_ms: row.get(4)?,
        expires_at_ms: row.get(5)?,
    })
}

pub(super) fn invalidate_memory_chain(conn: &Connection, project: &str, root: &str) -> Result<()> {
    invalidate_memory_chain_preserving(conn, project, root, None)
}

/// The exception belongs to a verified running observer transaction, never to
/// a provider-supplied memory argument or to manual update/forget operations.
pub(super) fn invalidate_memory_chain_for_observer(
    conn: &Connection,
    project: &str,
    root: &str,
    observer_job: &str,
) -> Result<()> {
    let capture_job:Option<String>=conn.query_row("SELECT b.job_id FROM observer_jobs o JOIN capture_batches b ON b.id=o.batch_id
        WHERE o.id=? AND o.project_id=? AND o.state='running' AND o.claim_token IS NOT NULL AND b.project_id=o.project_id AND b.state='awaiting_provider'",
        params![observer_job,project],|row|row.get(0)).optional()?;
    let capture_job = capture_job.ok_or(MemoryError::Conflict)?;
    invalidate_memory_chain_preserving(conn, project, root, Some(&capture_job))
}

fn invalidate_memory_chain_preserving(
    conn: &Connection,
    project: &str,
    root: &str,
    preserve_capture_job: Option<&str>,
) -> Result<()> {
    conn.execute("UPDATE capture_jobs SET state='expired',payload='{}',lease_token=NULL,lease_until_ms=NULL
        WHERE id IN (SELECT je.job_id FROM capture_job_events je JOIN capture_memory_refs r ON r.event_id=je.event_id
        JOIN memories m ON m.id=r.memory_id WHERE m.project_id=?1 AND m.root_id=?2) AND (?3 IS NULL OR id!=?3)",params![project,root,preserve_capture_job])?;
    conn.execute("UPDATE capture_batches SET state='expired',payload='{}' WHERE job_id IN
        (SELECT je.job_id FROM capture_job_events je JOIN capture_memory_refs r ON r.event_id=je.event_id
        JOIN memories m ON m.id=r.memory_id WHERE m.project_id=?1 AND m.root_id=?2) AND (?3 IS NULL OR job_id!=?3)",params![project,root,preserve_capture_job])?;
    conn.execute("UPDATE capture_events SET body='{}',content_cleared=1 WHERE id IN
        (SELECT r.event_id FROM capture_memory_refs r JOIN memories m ON m.id=r.memory_id WHERE m.project_id=?1 AND m.root_id=?2)
        AND (?3 IS NULL OR id NOT IN(SELECT event_id FROM capture_job_events WHERE job_id=?3))",params![project,root,preserve_capture_job])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::model::{MemoryKind, SaveInput};
    use super::*;
    use serde_json::json;
    use std::{
        fs,
        sync::{Arc, Barrier},
        thread,
    };
    use tempfile::tempdir;

    fn event(kind: &str, session: &str, turn: Option<&str>) -> CapturedEvent {
        CapturedEvent {
            branch: None,
            branch_generation: 0,
            schema_version: 1,
            kind: kind.to_owned(),
            session_id: session.to_owned(),
            agent_id: None,
            parent_agent_id: None,
            tool_use_id: None,
            event_id: None,
            turn_id: turn.map(str::to_owned),
            payload: json!({"text":"Visible decision: use SQLite locally."}),
            redacted: false,
            truncated: false,
            timestamp: None,
            sequence: None,
        }
    }

    fn turn(store: &mut CaptureStore, scope: &Scope, session: &str, now: i64) -> String {
        let prompt = event("UserPromptSubmit", session, Some("turn-one"));
        store.ingest_at(scope, &prompt, now).unwrap();
        let closing = event("Stop", session, Some("turn-one"));
        store
            .ingest_at(scope, &closing, now + 1)
            .unwrap()
            .job_id
            .unwrap()
    }

    fn hook_fixture() -> (tempfile::TempDir, Scope, CaptureStore) {
        let temporary = tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet", "--initial-branch=main"])
                .arg(temporary.path())
                .status()
                .unwrap()
                .success()
        );
        let scope = Scope::resolve(temporary.path()).unwrap();
        let store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        (temporary, scope, store)
    }
    #[test]
    fn bootstrap_allows_unknown_actor_without_persisting_capture_or_actor() {
        let (_temporary, scope, store) = hook_fixture();
        let hook = event("SessionStart", "bootstrap-before-mcp", None);
        let total_changes = store.conn.total_changes();
        for _ in 0..2 {
            let guard = store.bootstrap_guard(&scope, &hook).unwrap().unwrap();
            guard.rollback().unwrap();
        }
        assert_eq!(store.conn.total_changes(), total_changes);
        // SELECT-only bootstrap must not materialize the lazy index-request table.
        let counts = store
            .conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM lifecycle_actors),
            (SELECT COUNT(*) FROM capture_sessions), (SELECT COUNT(*) FROM capture_events),
            (SELECT COUNT(*) FROM capture_jobs), (SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='codebase_jobs')",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(counts, (0, 0, 0, 0, 0));
        assert!(
            !store
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='context_sessions')",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap()
        );
    }

    #[test]
    fn bootstrap_does_not_revive_a_purged_actor_or_refresh_an_old_ticket() {
        let (temporary, scope, store) = hook_fixture();
        let old = event("SessionStart", "before-purge", None);
        super::super::lifecycle::guard_actor(&store.conn, &scope, &old.session_id, None, true)
            .unwrap();
        // Synthetic purge metadata: the old actor remains fenced after re-enable.
        store
            .conn
            .execute(
                "INSERT INTO lifecycle_projects(project_id,generation,blocked) VALUES(?1,2,0)",
                [scope.id()],
            )
            .unwrap();
        assert!(matches!(
            store.bootstrap_guard(&scope, &old),
            Err(MemoryError::Conflict)
        ));
        let fresh = CaptureStore::open_for_hook(&temporary.path().join("memory.sqlite3")).unwrap();
        assert!(fresh.bootstrap_guard(&scope, &old).unwrap().is_none());
        let new = event("SessionStart", "after-purge", None);
        fresh
            .bootstrap_guard(&scope, &new)
            .unwrap()
            .unwrap()
            .rollback()
            .unwrap();
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM lifecycle_actors", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        store
            .conn
            .execute("UPDATE lifecycle_projects SET blocked=1", [])
            .unwrap();
        assert!(fresh.bootstrap_guard(&scope, &new).unwrap().is_none());
        store
            .conn
            .execute("UPDATE lifecycle_meta SET state='maintenance'", [])
            .unwrap();
        assert!(matches!(
            fresh.bootstrap_guard(&scope, &new),
            Err(MemoryError::Conflict)
        ));
    }

    #[test]
    fn hook_capture_and_code_request_commit_atomically_and_repair_valid_duplicates() {
        let (temporary, scope, mut store) = hook_fixture();
        let mut start = event("SessionStart", "atomic-start", None);
        start.event_id = Some("start-id".into());
        let (receipt, error) = store
            .ingest_hook_guarded(&scope, &start, None, &[])
            .unwrap();
        assert!(!receipt.duplicate && error.is_none());
        let reader = Connection::open(temporary.path().join("memory.sqlite3")).unwrap();
        assert_eq!(reader.query_row("SELECT (SELECT COUNT(*) FROM capture_events),(SELECT COUNT(*) FROM codebase_jobs),(SELECT COUNT(*) FROM codebase_sessions)", [], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,i64>(1)?,row.get::<_,i64>(2)?))).unwrap(), (1,1,1));
        store
            .conn
            .execute("DELETE FROM codebase_sessions", [])
            .unwrap();
        let (replay, error) = store
            .ingest_hook_guarded(&scope, &start, None, &[])
            .unwrap();
        assert!(replay.duplicate && error.is_none());
        assert_eq!(replay.id, receipt.id);
        assert_eq!(reader.query_row("SELECT (SELECT COUNT(*) FROM capture_events),(SELECT request_seq FROM codebase_jobs),(SELECT COUNT(*) FROM codebase_sessions)", [], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,i64>(1)?,row.get::<_,i64>(2)?))).unwrap(), (1,2,1));
        start.payload = json!({"text":"conflicting source event"});
        assert!(matches!(
            store.ingest_hook_guarded(&scope, &start, None, &[]),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(
            reader
                .query_row("SELECT request_seq FROM codebase_jobs", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        reader.execute_batch("BEGIN IMMEDIATE").unwrap();
        let busy = event("SessionStart", "busy-start", None);
        assert!(matches!(
            store.ingest_hook_guarded(&scope, &busy, None, &[]),
            Err(MemoryError::Busy)
        ));
        reader.execute_batch("ROLLBACK").unwrap();
        assert_eq!(
            reader
                .query_row("SELECT COUNT(*) FROM capture_events", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            reader
                .query_row("SELECT COUNT(*) FROM codebase_sessions", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    #[test]
    fn optional_code_policy_and_cache_errors_preserve_capture_without_partial_queue() {
        for (configuration, failed) in [
            (r#"{"codebase":{"enabled":"invalid"}}"#, true),
            (r#"{"codebase":{"enabled":false}}"#, false),
            (r#"{"context":{"enabled":false}}"#, false),
            (r#"{"capture":{"enabled":false}}"#, false),
        ] {
            let (_temporary, scope, mut store) = hook_fixture();
            fs::create_dir(scope.root().join(".codex")).unwrap();
            fs::write(scope.root().join(".codex/memory.json"), configuration).unwrap();
            let (receipt, error) = store
                .ingest_hook_guarded(
                    &scope,
                    &event("SessionStart", "optional-policy", None),
                    None,
                    &[],
                )
                .unwrap();
            assert!(!receipt.duplicate);
            assert_eq!(error.is_some(), failed);
            assert_eq!(store.status().unwrap().events, 1);
            assert!(!store.codebase_pending().unwrap());
        }
        let (temporary, scope, mut store) = hook_fixture();
        super::super::codebase::request(
            &temporary.path().join("memory.sqlite3"),
            &scope,
            "SessionStart",
            "seed",
            &[],
            None,
        )
        .unwrap();
        store.conn.execute_batch("DELETE FROM codebase_sessions; DELETE FROM codebase_jobs;
            CREATE TEMP TRIGGER reject_code_session BEFORE INSERT ON codebase_sessions BEGIN SELECT RAISE(ABORT,'optional cache failure'); END;").unwrap();
        let (_, error) = store
            .ingest_hook_guarded(
                &scope,
                &event("SessionStart", "optional-cache", None),
                None,
                &[],
            )
            .unwrap();
        assert_eq!(error, Some(MemoryError::Storage));
        assert_eq!(store.status().unwrap().events, 1);
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM codebase_jobs", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        store.conn.execute_batch("DROP TRIGGER reject_code_session;
            CREATE TEMP TRIGGER abort_code_session BEFORE INSERT ON codebase_sessions BEGIN SELECT RAISE(ROLLBACK,'cannot isolate this failure'); END;").unwrap();
        assert!(matches!(
            store.ingest_hook_guarded(
                &scope,
                &event("SessionStart", "rollback-all", None),
                None,
                &[]
            ),
            Err(MemoryError::Storage)
        ));
        assert_eq!(store.status().unwrap().events, 1);
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM codebase_jobs", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    #[test]
    fn retained_capture_ticket_cannot_write_after_maintenance_activation() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let ticket = MemoryStore::open(&db).unwrap().client_ticket();
        let report = super::super::lifecycle::prepare_update(&db).unwrap();
        super::super::lifecycle::activate(&db, &report.token).unwrap();
        let mut capture = CaptureStore::open(&db).unwrap();
        let event = event("UserPromptSubmit", "retained-mcp", Some("turn"));
        assert!(matches!(
            capture.ingest_hook_guarded(&scope, &event, Some(&ticket), &[]),
            Err(MemoryError::Conflict)
        ));
        assert!(matches!(
            capture.ingest_guarded(&scope, &event, Some(&ticket)),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(capture.status().unwrap().events, 0);
        capture.ingest(&scope, &event).unwrap();
        assert_eq!(capture.status().unwrap().events, 1);
    }

    #[test]
    fn session_end_seals_aborted_and_completed_turns_without_mixing_prompts() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut a = event("UserPromptSubmit", "session", Some("turn-a"));
        a.payload = json!({"prompt":"REQUEST_A_ONLY"});
        let mut b = event("UserPromptSubmit", "session", Some("turn-b"));
        b.payload = json!({"prompt":"REQUEST_B_ONLY"});
        store.ingest(&scope, &a).unwrap();
        store.ingest(&scope, &b).unwrap();
        let mut stopped = event("Stop", "session", Some("turn-b"));
        stopped.payload = json!({"last_assistant_message":"RESULT_B_ONLY"});
        store.ingest(&scope, &stopped).unwrap();
        let mut end = event("SessionEnd", "session", None);
        end.payload = json!({"reason":"other"});
        store.ingest(&scope, &end).unwrap();
        let worker = store.register_worker(42, 1).unwrap().unwrap();
        while let Some(job) = store.claim(&worker.token, 30).unwrap() {
            store.complete_batch(&job.id, &worker.token).unwrap();
        }
        let batches = store.batches(&scope, 20).unwrap();
        assert_eq!(batches.len(), 2);
        let a = batches
            .iter()
            .find(|batch| batch.payload.context.turn_id.as_deref() == Some("turn-a"))
            .unwrap();
        assert_eq!(a.payload.context.prompt, Some(json!("REQUEST_A_ONLY")));
        assert!(a.payload.context.incomplete);
        assert!(
            a.payload
                .context
                .gaps
                .iter()
                .any(|gap| gap == "turn_stop_not_captured")
        );
        assert!(!serde_json::to_string(a).unwrap().contains("REQUEST_B_ONLY"));
        let b = batches
            .iter()
            .find(|batch| batch.payload.context.turn_id.as_deref() == Some("turn-b"))
            .unwrap();
        assert_eq!(b.payload.context.prompt, Some(json!("REQUEST_B_ONLY")));
        assert!(!b.payload.context.incomplete);
        assert!(
            b.payload
                .events
                .iter()
                .all(|event| event.event.turn_id.as_deref() == Some("turn-b"))
        );
    }

    #[test]
    fn abandoned_acknowledged_events_prepare_after_lease_without_reresolving_a_renamed_project() {
        let temporary = tempdir().unwrap();
        let original = temporary.path().join("project");
        fs::create_dir(&original).unwrap();
        let scope = Scope::resolve(&original).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let mut store = CaptureStore::open(&db).unwrap();
        let now = now_ms();
        let prompt = event("UserPromptSubmit", "interrupted", Some("turn-a"));
        store.ingest_at(&scope, &prompt, now).unwrap();
        let mut tool = event("PostToolUse", "interrupted", Some("turn-a"));
        tool.tool_use_id = Some("call-a".to_owned());
        store.ingest_at(&scope, &tool, now + 1).unwrap();
        assert_eq!(store.status().unwrap().pending, 0);
        assert_eq!(store.seal_abandoned_at(now + CLIENT_TTL).unwrap(), 0);
        fs::rename(&original, temporary.path().join("renamed-project")).unwrap();
        assert!(!original.exists());
        let recovered_at = now + CLIENT_TTL + 2;
        assert_eq!(store.seal_abandoned_at(recovered_at).unwrap(), 1);
        assert_eq!(store.seal_abandoned_at(recovered_at + 1).unwrap(), 0);
        let worker = store.register_worker(42, 1).unwrap().unwrap();
        let job = store
            .claim_at(&worker.token, 30, recovered_at + 2)
            .unwrap()
            .unwrap();
        let batch = store
            .complete_at(&job.id, &worker.token, recovered_at + 3)
            .unwrap();
        assert!(batch.payload.context.incomplete);
        assert!(
            batch
                .payload
                .context
                .gaps
                .iter()
                .any(|gap| gap == "client_lease_expired_without_turn_stop")
        );
        assert!(
            batch
                .payload
                .context
                .gaps
                .iter()
                .any(|gap| gap == "turn_stop_not_captured")
        );
        assert_eq!(batch.payload.events.len(), 2);
        assert_eq!(batch.payload.project_id, scope.id());
        assert!(
            batch
                .payload
                .events
                .iter()
                .all(|event| event.event.kind != "Stop")
        );
        assert!(!store.status().unwrap().observer_enabled);
    }

    #[test]
    fn unknown_turns_split_at_their_own_prompt_and_lifecycle_only_has_no_job() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut start = event("SessionStart", "metadata-only", None);
        start.payload = json!({"source":"startup"});
        store.ingest(&scope, &start).unwrap();
        let mut end = event("SessionEnd", "metadata-only", None);
        end.payload = json!({"reason":"other"});
        assert!(store.ingest(&scope, &end).unwrap().job_id.is_none());
        assert_eq!(store.status().unwrap().pending, 0);
        let mut a = event("UserPromptSubmit", "session", None);
        a.payload = json!({"prompt":"UNKNOWN_A_ONLY"});
        let mut b = event("UserPromptSubmit", "session", None);
        b.payload = json!({"prompt":"UNKNOWN_B_ONLY"});
        store.ingest(&scope, &a).unwrap();
        store.ingest(&scope, &b).unwrap();
        store
            .ingest(&scope, &event("Stop", "session", None))
            .unwrap();
        let worker = store.register_worker(42, 1).unwrap().unwrap();
        while let Some(job) = store.claim(&worker.token, 30).unwrap() {
            store.complete_batch(&job.id, &worker.token).unwrap();
        }
        let batches = store.batches(&scope, 20).unwrap();
        assert_eq!(batches.len(), 2);
        for batch in batches {
            assert!(batch.payload.context.incomplete);
            assert!(
                batch
                    .payload
                    .context
                    .gaps
                    .iter()
                    .any(|gap| gap == "turn_identity_unavailable")
            );
            let json = serde_json::to_string(&batch).unwrap();
            assert_ne!(
                json.contains("UNKNOWN_A_ONLY"),
                json.contains("UNKNOWN_B_ONLY")
            );
            assert!(
                batch
                    .payload
                    .events
                    .iter()
                    .all(|event| event.event.session_id == "session")
            );
        }
    }

    #[test]
    fn empty_final_markers_do_not_starve_meaningful_abandoned_work() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let now = now_ms();
        for index in 0..65 {
            let mut empty = event("Stop", &format!("empty-{index}"), None);
            empty.payload = json!({"last_assistant_message":null,"message_available":false});
            assert!(
                store
                    .ingest_at(&scope, &empty, now)
                    .unwrap()
                    .job_id
                    .is_none()
            );
        }
        store
            .ingest_at(
                &scope,
                &event("UserPromptSubmit", "meaningful", Some("turn")),
                now,
            )
            .unwrap();
        assert_eq!(store.seal_abandoned_at(now + CLIENT_TTL + 1).unwrap(), 1);
        assert_eq!(store.status().unwrap().pending, 1);
    }

    fn v1(path: &Path, scope: &Scope) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(super::super::store::SCHEMA).unwrap();
        conn.pragma_update(None, "application_id", 0x434d454d_i32)
            .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO projects VALUES(?,?,?,?)",
            params![
                scope.id(),
                scope.root().to_string_lossy(),
                scope.policy(),
                1
            ],
        )
        .unwrap();
        conn.execute("INSERT INTO memories VALUES('mem_00000000000000000000000000000001',?,'decision','Original SQLite','Preserve the existing SQLite decision.','[]',1,1,1,NULL,'mem_00000000000000000000000000000001','active',?,0)",params![scope.id(),[1_u8;32].as_slice()]).unwrap();
    }

    #[test]
    fn snapshots_expire_with_the_earliest_event_or_copied_context_prompt() {
        for prior_prompt in [false, true] {
            let temporary = tempdir().unwrap();
            let scope = Scope::resolve(temporary.path()).unwrap();
            let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
            let now = now_ms();
            let deadline = now + 1000;
            let old = deadline - EVENT_TTL;
            let prompt = event("UserPromptSubmit", "session", Some("turn"));
            if prior_prompt {
                store.ingest_at(&scope, &prompt, old).unwrap();
                let mut checkpoint = event("PreCompact", "session", Some("turn"));
                checkpoint.payload = json!({"trigger":"manual"});
                store.ingest_at(&scope, &checkpoint, old + 1).unwrap();
                store.recover_at(now).unwrap();
            } else {
                let mut tool = event("PostToolUse", "session", Some("turn"));
                tool.tool_use_id = Some("old-source".to_owned());
                store.ingest_at(&scope, &tool, old).unwrap();
                store.ingest_at(&scope, &prompt, now).unwrap();
            }
            let id = store
                .ingest_at(&scope, &event("Stop", "session", Some("turn")), now + 1)
                .unwrap()
                .job_id
                .unwrap();
            let owner = store.register_worker(42, 1).unwrap().unwrap();
            let job = store.claim_at(&owner.token, 30, now + 2).unwrap().unwrap();
            assert_eq!(job.id, id);
            assert_eq!(job.expires_at_ms, deadline);
            assert_eq!(job.lease_until_ms, deadline);
            if prior_prompt {
                assert_eq!(job.payload.events.len(), 1);
                assert!(job.payload.context.prompt.is_some());
            }
            let batch = store.complete_at(&id, &owner.token, now + 3).unwrap();
            assert_eq!(batch.expires_at_ms, deadline);
            assert!(store.complete_at(&id, &owner.token, deadline + 1).is_err());
            let retained = store.retain_at(deadline + 1).unwrap();
            assert!(retained.jobs_expired >= 1);
            assert_eq!(retained.batches_expired, 1);
            assert!(store.batches(&scope, 20).unwrap().is_empty());
            assert!(store.inspect(&scope, &batch.id).unwrap().is_none());
            let original: String = store
                .conn
                .query_row(
                    "SELECT body FROM capture_events WHERE received_at_ms=?",
                    [old],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(original, "{}");
            let job_copy: String = store
                .conn
                .query_row(
                    "SELECT payload FROM capture_jobs WHERE id=?",
                    [&id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(job_copy, "{}");
            let batch_copy: String = store
                .conn
                .query_row(
                    "SELECT payload FROM capture_batches WHERE id=?",
                    [&batch.id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(batch_copy, "{}");
        }
    }

    #[test]
    fn legacy_v2_snapshots_with_later_ttl_are_hidden_and_removed_when_sources_expire() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let now = now_ms();
        let completed = turn(&mut store, &scope, "legacy-complete", now);
        let owner = store.register_worker(42, 1).unwrap().unwrap();
        let claimed = store.claim_at(&owner.token, 30, now + 2).unwrap().unwrap();
        assert_eq!(claimed.id, completed);
        let batch = store
            .complete_at(&completed, &owner.token, now + 3)
            .unwrap();
        let pending = turn(&mut store, &scope, "legacy-pending", now);
        // Reproduce the old v2 shape: job/batch TTL remains later than a source.
        store.conn.execute("UPDATE capture_events SET expires_at_ms=? WHERE session_id IN ('legacy-complete','legacy-pending')",[now-1]).unwrap();
        assert!(store.batches(&scope, 20).unwrap().is_empty());
        assert!(store.inspect(&scope, &batch.id).unwrap().is_none());
        assert_eq!(store.status().unwrap().awaiting_provider, 0);
        assert!(store.claim_at(&owner.token, 30, now + 4).unwrap().is_none());
        assert!(matches!(
            store.complete_at(&completed, &owner.token, now + 4),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(store.recover_at(now + 4).unwrap().expired, 1);
        let cleanup = store.retain_at(now + 4).unwrap();
        assert_eq!(cleanup.jobs_expired, 1);
        assert_eq!(cleanup.batches_expired, 1);
        assert_eq!(cleanup.events_cleared, 4);
        for id in [completed, pending] {
            let (state, payload): (String, String) = store
                .conn
                .query_row(
                    "SELECT state,payload FROM capture_jobs WHERE id=?",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(state, "expired");
            assert_eq!(payload, "{}");
        }
    }

    #[test]
    fn stable_ids_deduplicate_but_legitimate_repeated_prompts_do_not() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut prompt = event("UserPromptSubmit", "session-a", Some("turn-a"));
        let a = store.ingest(&scope, &prompt).unwrap();
        assert!(a.identity_known);
        assert!(store.ingest(&scope, &prompt).unwrap().duplicate);
        prompt.turn_id = Some("turn-b".to_owned());
        let b = store.ingest(&scope, &prompt).unwrap();
        assert_ne!(a.id, b.id);
        prompt.turn_id = None;
        let c = store.ingest(&scope, &prompt).unwrap();
        let d = store.ingest(&scope, &prompt).unwrap();
        assert!(!c.identity_known && !d.identity_known);
        assert_ne!(c.id, d.id);
        let mut tool = event("PostToolUse", "session-a", Some("turn-b"));
        tool.tool_use_id = Some("call-1".to_owned());
        let tool_id = store.ingest(&scope, &tool).unwrap().id;
        assert_eq!(store.ingest(&scope, &tool).unwrap().id, tool_id);
        tool.agent_id = Some("child".to_owned());
        let child_id = store.ingest(&scope, &tool).unwrap().id;
        assert_ne!(tool_id, child_id);
        tool.session_id = "session-b".to_owned();
        assert_ne!(store.ingest(&scope, &tool).unwrap().id, child_id);
        tool.payload = json!({"text":"Conflicting retry"});
        assert!(matches!(
            store.ingest(&scope, &tool),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(store.status().unwrap().events, 7);
    }

    #[test]
    fn same_turn_steering_preserves_legacy_ids_and_rejects_metadata_replays() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut first = event("UserPromptSubmit", "steering-session", Some("turn-a"));
        first.payload = json!({"prompt":"Inspect the SQLite queue."});
        first.timestamp = Some(100);
        first.sequence = Some(1);
        let legacy_id = opaque(
            "evt",
            &[
                scope.id().as_bytes(),
                b"steering-session",
                b"",
                b"UserPromptSubmit",
                b"turn-a",
            ],
        );
        let first_receipt = store.ingest(&scope, &first).unwrap();
        assert_eq!(first_receipt.id, legacy_id);
        let mut second = first.clone();
        second.payload = json!({"prompt":"Inspect the recovery journal instead."});
        second.timestamp = Some(200);
        second.sequence = Some(2);
        let second_receipt = store.ingest(&scope, &second).unwrap();
        assert_ne!(second_receipt.id, legacy_id);
        assert!(!second_receipt.duplicate);
        for (original, id) in [(&first, &legacy_id), (&second, &second_receipt.id)] {
            let replay = store.ingest(&scope, original).unwrap();
            assert!(replay.duplicate);
            assert_eq!(&replay.id, id);
            for change_timestamp in [false, true] {
                let mut altered = original.clone();
                if change_timestamp {
                    altered.timestamp = Some(999);
                } else {
                    altered.sequence = Some(999);
                }
                assert!(matches!(
                    store.ingest(&scope, &altered),
                    Err(MemoryError::Conflict)
                ));
            }
        }
        assert_eq!(store.status().unwrap().events, 2);
    }

    #[test]
    fn cleared_prompt_evidence_cannot_create_a_new_steering_identity() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut first = event("UserPromptSubmit", "cleared-session", Some("turn-a"));
        first.payload = json!({"prompt":"Inspect the SQLite queue."});
        let first_id = store.ingest(&scope, &first).unwrap().id;
        let mut second = first.clone();
        second.payload = json!({"prompt":"Inspect the recovery journal instead."});
        let second_id = store.ingest(&scope, &second).unwrap().id;
        store
            .conn
            .execute(
                "UPDATE capture_events SET body='{}',content_cleared=1 WHERE id=?",
                [&second_id],
            )
            .unwrap();
        let replay = store.ingest(&scope, &second).unwrap();
        assert!(replay.duplicate);
        assert_eq!(replay.id, second_id);
        second.timestamp = Some(999);
        assert!(matches!(
            store.ingest(&scope, &second),
            Err(MemoryError::Conflict)
        ));
        store
            .conn
            .execute(
                "UPDATE capture_events SET body='{}',content_cleared=1 WHERE id=?",
                [&first_id],
            )
            .unwrap();
        let old_replay = store.ingest(&scope, &first).unwrap();
        assert!(old_replay.duplicate);
        assert_eq!(old_replay.id, first_id);
        first.timestamp = Some(999);
        assert!(matches!(
            store.ingest(&scope, &first),
            Err(MemoryError::Conflict)
        ));
        let mut third = first.clone();
        third.payload = json!({"prompt":"A purported new steer without retained evidence."});
        assert!(matches!(
            store.ingest(&scope, &third),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(store.status().unwrap().events, 2);
        assert_eq!(store.status().unwrap().retained_events, 0);
        let restored: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM capture_events WHERE body!='{}'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(restored, 0);
    }

    #[test]
    fn explicit_prompt_ids_cannot_be_reused_for_distinct_same_turn_steering() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        for event_id in [false, true] {
            let session = if event_id {
                "explicit-event-session"
            } else {
                "explicit-call-session"
            };
            let mut prompt = event("UserPromptSubmit", session, Some("turn-a"));
            prompt.payload = json!({"prompt":"Inspect the SQLite queue."});
            if event_id {
                prompt.event_id = Some("turn-a".into());
            } else {
                prompt.tool_use_id = Some("turn-a".into());
            }
            let id = store.ingest(&scope, &prompt).unwrap().id;
            assert_eq!(store.ingest(&scope, &prompt).unwrap().id, id);
            prompt.payload = json!({"prompt":"Inspect the recovery journal instead."});
            assert!(matches!(
                store.ingest(&scope, &prompt),
                Err(MemoryError::Conflict)
            ));
            prompt.event_id = None;
            prompt.tool_use_id = None;
            assert!(matches!(
                store.ingest(&scope, &prompt),
                Err(MemoryError::Conflict)
            ));
        }
        assert_eq!(store.status().unwrap().events, 2);
    }

    #[test]
    fn out_of_order_retries_preserve_source_evidence_and_mark_late_fragments() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let now = now_ms();
        let mut tool = event("PostToolUse", "reordered", Some("turn-a"));
        tool.event_id = Some("tool-a".into());
        tool.sequence = Some(20);
        tool.timestamp = Some(200);
        tool.payload = json!({"tool_response":"Observed fixture status amber. Proposed change is unconfirmed."});
        let mut prompt = event("UserPromptSubmit", "reordered", Some("turn-a"));
        prompt.event_id = Some("prompt-a".into());
        prompt.sequence = Some(10);
        prompt.timestamp = Some(100);
        prompt.payload = json!({"prompt":"Investigate this proposal; do not apply it."});
        let mut stop = event("Stop", "reordered", Some("turn-a"));
        stop.event_id = Some("stop-a".into());
        stop.sequence = Some(30);
        stop.timestamp = Some(300);
        stop.payload = json!({"last_assistant_message":"Proposal only; no change was executed."});
        let first = store.ingest_at(&scope, &tool, now).unwrap();
        assert!(store.ingest_at(&scope, &tool, now + 1).unwrap().duplicate);
        store.ingest_at(&scope, &prompt, now + 2).unwrap();
        let closing = store.ingest_at(&scope, &stop, now + 3).unwrap();
        assert!(store.ingest_at(&scope, &stop, now + 4).unwrap().duplicate);
        let mut conflicting = tool.clone();
        conflicting.payload = json!({"tool_response":"The proposed change was executed."});
        assert!(matches!(
            store.ingest_at(&scope, &conflicting, now + 5),
            Err(MemoryError::Conflict)
        ));
        let worker = store.register_worker(42, 9).unwrap().unwrap();
        let job = store.claim_at(&worker.token, 30, now + 6).unwrap().unwrap();
        assert_eq!(Some(&job.id), closing.job_id.as_ref());
        let batch = store.complete_at(&job.id, &worker.token, now + 7).unwrap();
        assert_eq!(batch.payload.events.len(), 3);
        assert_eq!(batch.payload.events[0].id, first.id);
        for (saved, original) in batch.payload.events.iter().zip([&tool, &prompt, &stop]) {
            assert_eq!(
                serde_json::to_value(&saved.event).unwrap(),
                serde_json::to_value(original).unwrap()
            );
        }
        assert_eq!(
            batch.payload.context.prompt,
            Some(prompt.payload["prompt"].clone())
        );
        let mut late = tool.clone();
        late.event_id = Some("late-tool-a".into());
        late.sequence = Some(25);
        late.timestamp = Some(250);
        late.payload = json!({"tool_response":"Late evidence: proposal remains unconfirmed."});
        store.ingest_at(&scope, &late, now + 8).unwrap();
        assert!(store.ingest_at(&scope, &late, now + 9).unwrap().duplicate);
        assert!(store.ingest_at(&scope, &stop, now + 10).unwrap().duplicate);
        let late_id = store
            .flush_session(&scope, "reordered", None)
            .unwrap()
            .unwrap();
        assert_ne!(late_id, job.id);
        let late_job = store
            .claim_at(&worker.token, 30, now + 11)
            .unwrap()
            .unwrap();
        assert_eq!(late_job.id, late_id);
        let fragment = store
            .complete_at(&late_id, &worker.token, now + 12)
            .unwrap();
        assert_eq!(fragment.payload.events.len(), 1);
        assert_eq!(
            serde_json::to_value(&fragment.payload.events[0].event).unwrap(),
            serde_json::to_value(&late).unwrap()
        );
        assert!(fragment.payload.context.incomplete);
        for gap in ["turn_stop_not_captured", "prior_events_in_another_batch"] {
            assert!(
                fragment
                    .payload
                    .context
                    .gaps
                    .iter()
                    .any(|saved| saved == gap)
            );
        }
        assert_eq!(store.status().unwrap().events, 4);
        assert_eq!(store.status().unwrap().completed, 2);
        let memories: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))
            .unwrap();
        assert_eq!(memories, 0);
    }

    #[test]
    fn redaction_and_visibility_are_enforced_before_events_or_jobs_persist() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let key = "sk-proj-RAW_CAPTURE_SECRET_48291";
        let mut store = CaptureStore::open(&db).unwrap();
        let mut prompt = event("UserPromptSubmit", "session", Some("turn"));
        prompt.payload = json!({"prompt":format!("API_KEY={key}\nUse SQLite"),"credentials":{"password":"RAW_PASSWORD_48291"}});
        assert!(store.ingest(&scope, &prompt).unwrap().redacted);
        store
            .ingest(&scope, &event("Stop", "session", Some("turn")))
            .unwrap();
        let worker = store.register_worker(42, 1).unwrap().unwrap();
        let job = store.claim(&worker.token, 30).unwrap().unwrap();
        let batch = store.complete_batch(&job.id, &worker.token).unwrap();
        let serialized = serde_json::to_string(&batch).unwrap();
        assert!(!serialized.contains(key));
        assert!(!serialized.contains("RAW_PASSWORD_48291"));
        assert!(serialized.contains("REDACTED"));
        assert!(batch.payload.context.prompt.is_some());
        let mut private = event("UserPromptSubmit", "session", Some("private"));
        private.payload = json!({"analysis":"PRIVATE_FIELD_MARKER"});
        assert!(store.ingest(&scope, &private).is_err());
        assert_eq!(store.status().unwrap().events, 2);
        assert!(!store.status().unwrap().observer_enabled);
        let manual = MemoryStore::open(&db).unwrap();
        assert_eq!(manual.status(&scope).unwrap().active, 0);
        drop(manual);
        drop(store);
        for path in [
            db.clone(),
            Path::new(&format!("{}-wal", db.display())).to_owned(),
        ] {
            if let Ok(bytes) = fs::read(path) {
                assert!(!bytes.windows(key.len()).any(|part| part == key.as_bytes()));
            }
        }
    }

    #[test]
    fn preparation_is_atomic_and_acknowledgement_replay_is_safe() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let now = now_ms();
        let id = turn(&mut store, &scope, "a", now);
        let worker = store.register_worker(42, 9).unwrap().unwrap();
        assert_eq!(
            store
                .claim_at(&worker.token, 30, now + 2)
                .unwrap()
                .unwrap()
                .id,
            id
        );
        store.conn.execute_batch("CREATE TRIGGER fail_batch BEFORE INSERT ON capture_batches BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        assert!(store.complete_at(&id, &worker.token, now + 3).is_err());
        assert_eq!(
            (
                store.status().unwrap().running,
                store.status().unwrap().awaiting_provider
            ),
            (1, 0)
        );
        store
            .conn
            .execute_batch("DROP TRIGGER fail_batch;")
            .unwrap();
        assert!(store.complete_at(&id, "another-owner", now + 3).is_err());
        let batch = store.complete_at(&id, &worker.token, now + 3).unwrap();
        assert_eq!(batch.state, "awaiting_provider");
        assert_eq!(batch.payload.events.len(), 2);
        assert_eq!(batch.payload.context.session_id, "a");
        assert_eq!(batch.payload.budgets.max_calls, 1);
        assert_eq!(
            store.complete_at(&id, &worker.token, now + 4).unwrap().id,
            batch.id
        );
        assert_eq!(
            (
                store.status().unwrap().completed,
                store.status().unwrap().awaiting_provider
            ),
            (1, 1)
        );
    }

    #[test]
    fn expired_preparation_leases_requeue_safely_but_old_work_expires() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let now = now_ms();
        let id = turn(&mut store, &scope, "a", now);
        let first = store.register_worker(42, 1).unwrap().unwrap();
        store.claim_at(&first.token, 1, now + 2).unwrap().unwrap();
        assert_eq!(store.recover_at(now + 1003).unwrap().requeued, 1);
        let second = store.register_worker(43, 2).unwrap().unwrap();
        assert_eq!(
            store
                .claim_at(&second.token, 30, now + 1004)
                .unwrap()
                .unwrap()
                .id,
            id
        );
        assert!(store.complete_at(&id, &first.token, now + 1005).is_err());
        let batch = store.complete_at(&id, &second.token, now + 1006).unwrap();
        assert_eq!(batch.payload.context.session_id, "a");
        let pending = turn(&mut store, &scope, "b", now + 2000);
        assert_ne!(pending, id);
        let report = store.recover_at(now + JOB_TTL + 3000).unwrap();
        assert_eq!(report.expired, 1);
        let retained = store.retain_at(now + JOB_TTL + 3000).unwrap();
        assert_eq!(retained.batches_expired, 1);
        assert!(
            store
                .claim_at(&second.token, 30, now + JOB_TTL + 3001)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .retain_at(now + EVENT_TTL + 3000)
                .unwrap()
                .events_cleared,
            4
        );
        let bodies: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM capture_events WHERE body!='{}'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(bodies, 0);
        let jobs: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM capture_jobs WHERE payload!='{}'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(jobs, 0);
    }

    #[test]
    fn forgetting_a_referenced_memory_invalidates_events_and_prepared_batches() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let mut manual = MemoryStore::open(&db).unwrap();
        let memory = manual
            .save(
                &scope,
                &SaveInput {
                    kind: MemoryKind::Decision,
                    title: "Local decision".to_owned(),
                    text: "Use SQLite.".to_owned(),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut store = CaptureStore::open(&db).unwrap();
        let mut prompt = event("UserPromptSubmit", "a", Some("turn"));
        prompt.payload = json!({"prompt":format!("Review {} and the visible decision.",memory.id)});
        store.ingest(&scope, &prompt).unwrap();
        store
            .ingest(&scope, &event("Stop", "a", Some("turn")))
            .unwrap();
        let worker = store.register_worker(42, 1).unwrap().unwrap();
        let job = store.claim(&worker.token, 30).unwrap().unwrap();
        store.complete_batch(&job.id, &worker.token).unwrap();
        manual.forget(&scope, &memory.id).unwrap();
        assert_eq!(store.status().unwrap().awaiting_provider, 0);
        assert!(
            store
                .ingest(&scope, &event("UserPromptSubmit", "b", Some("new")))
                .is_ok()
        );
        prompt.session_id = "b".to_owned();
        assert!(matches!(
            store.ingest(&scope, &prompt),
            Err(MemoryError::Conflict)
        ));
        let n: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM capture_jobs WHERE payload!='{}'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn concurrent_claims_and_first_open_have_one_owner_per_job() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let gate = Arc::new(Barrier::new(4));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let db = db.clone();
            let gate = gate.clone();
            threads.push(thread::spawn(move || {
                gate.wait();
                CaptureStore::open(&db).unwrap().status().unwrap().events
            }));
        }
        for worker in threads {
            assert_eq!(worker.join().unwrap(), 0);
        }
        let mut store = CaptureStore::open(&db).unwrap();
        turn(&mut store, &scope, "a", now_ms());
        let token = store.register_worker(42, 1).unwrap().unwrap().token;
        let gate = Arc::new(Barrier::new(4));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let db = db.clone();
            let gate = gate.clone();
            let token = token.clone();
            threads.push(thread::spawn(move || {
                let mut store = CaptureStore::open(&db).unwrap();
                gate.wait();
                store.claim(&token, 30).unwrap().is_some()
            }));
        }
        let winners = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1);
        assert_eq!(store.status().unwrap().running, 1);
    }

    #[test]
    fn split_batches_keep_prompt_context_and_project_agent_boundaries() {
        let temporary = tempdir().unwrap();
        let a = temporary.path().join("a");
        let b = temporary.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let a = Scope::resolve(&a).unwrap();
        let b = Scope::resolve(&b).unwrap();
        let mut store = CaptureStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut prompt = event("UserPromptSubmit", "same-session", Some("turn"));
        prompt.payload = json!({"prompt":"Use the chosen local SQLite design."});
        store.ingest(&a, &prompt).unwrap();
        store.ingest(&b, &prompt).unwrap();
        for index in 0..4 {
            let mut tool = event("PostToolUse", "same-session", Some("turn"));
            tool.tool_use_id = Some(format!("call-{index}"));
            tool.payload = json!({"output":"Visible output ".repeat(400)});
            store.ingest(&a, &tool).unwrap();
        }
        store
            .ingest(&a, &event("Stop", "same-session", Some("turn")))
            .unwrap();
        let worker = store.register_worker(42, 1).unwrap().unwrap();
        let mut batches = Vec::new();
        while let Some(job) = store.claim(&worker.token, 30).unwrap() {
            batches.push(store.complete_batch(&job.id, &worker.token).unwrap());
        }
        assert!(batches.len() > 1);
        for batch in &batches {
            assert_eq!(batch.payload.project_id, a.id());
            assert_eq!(
                batch.payload.context.prompt,
                Some(json!("Use the chosen local SQLite design."))
            );
            assert!(
                batch
                    .payload
                    .events
                    .iter()
                    .all(|event| event.project_id == a.id())
            );
            let text = serde_json::to_string(&batch.payload).unwrap();
            assert!(text.len() <= MAX_BATCH_BYTES);
            assert!(text.chars().count() <= MAX_BATCH_CHARACTERS);
        }
        assert_eq!(store.status_for(&b).unwrap().pending, 0);
        assert_eq!(store.status_for(&b).unwrap().events, 1);
        assert!(store.batches(&b, 20).unwrap().is_empty());
    }

    #[test]
    fn worker_stop_is_durable_and_new_owner_cannot_be_released_by_old_token() {
        let temporary = tempdir().unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let mut store = CaptureStore::open(&db).unwrap();
        let first = store.register_worker(42, u64::MAX).unwrap().unwrap();
        assert!(store.heartbeat(&first.token).unwrap());
        assert_eq!(
            store.worker_control().unwrap().worker.unwrap().birth,
            u64::MAX
        );
        assert!(!store.request_stop().unwrap().enabled);
        assert!(!store.heartbeat(&first.token).unwrap());
        assert!(store.register_worker(43, 2).unwrap().is_none());
        drop(store);
        let mut store = CaptureStore::open(&db).unwrap();
        assert!(!store.worker_control().unwrap().enabled);
        store.enable_worker().unwrap();
        let second = store.register_worker(43, 2).unwrap().unwrap();
        store.release_worker(&first.token).unwrap();
        assert_eq!(
            store.worker_control().unwrap().worker.unwrap().token,
            second.token
        );
        store.release_worker(&second.token).unwrap();
        assert!(store.worker_control().unwrap().worker.is_none());
    }

    #[test]
    fn busy_hook_open_and_ingest_are_bounded_and_leave_no_partial_event() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let mut store = CaptureStore::open(&db).unwrap();
        let hook = CaptureStore::open_for_hook(&db).unwrap();
        let open_busy_ms: i64 = hook
            .conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert!(
            (0..=25).contains(&open_busy_ms),
            "Hook open configured an excessive SQLite busy timeout: {open_busy_ms} ms"
        );
        drop(hook);
        let lock = Connection::open(&db).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        // The precise latency benchmark runs in isolation. This coarse wall
        // guard still catches multi-second blocking without treating Windows
        // scheduling of the parallel suite as SQLite's configured wait time.
        let wall_limit = Duration::from_secs(2);
        let started = std::time::Instant::now();
        assert!(matches!(
            CaptureStore::open_for_hook(&db),
            Err(MemoryError::Busy)
        ));
        let open_elapsed = started.elapsed();
        assert!(
            open_elapsed < wall_limit,
            "Blocked hook open took {open_elapsed:?}; wall guard is {wall_limit:?}"
        );
        let started = std::time::Instant::now();
        assert!(matches!(
            store.ingest(&scope, &event("UserPromptSubmit", "a", Some("turn"))),
            Err(MemoryError::Busy)
        ));
        let ingest_elapsed = started.elapsed();
        assert!(
            ingest_elapsed < wall_limit,
            "Blocked ingest took {ingest_elapsed:?}; wall guard is {wall_limit:?}"
        );
        let ingest_busy_ms: i64 = store
            .conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert!(
            (0..=25).contains(&ingest_busy_ms),
            "Ingest configured an excessive SQLite busy timeout: {ingest_busy_ms} ms"
        );
        lock.execute_batch("ROLLBACK").unwrap();
        assert_eq!(store.status().unwrap().events, 0);
        assert!(CaptureStore::open_for_hook(&db).is_ok());
    }

    #[test]
    fn sqlite_full_rolls_back_capture_and_recovers_after_lifting_the_page_limit() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let mut store = CaptureStore::open(&db).unwrap();
        let baseline = event("UserPromptSubmit", "existing", Some("turn-a"));
        store.ingest(&scope, &baseline).unwrap();
        let before = serde_json::to_value(store.events(&scope, 10).unwrap()).unwrap();
        let pages: i64 = store
            .conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        let page_size: i64 = store
            .conn
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap();
        let free: i64 = store
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert_eq!(free, 0);
        let original_limit: i64 = store
            .conn
            .query_row("PRAGMA max_page_count", [], |r| r.get(0))
            .unwrap();
        store
            .conn
            .pragma_update(None, "max_page_count", pages)
            .unwrap();
        // This is real SQLITE_FULL on this connection, not a busy lock or a full OS volume.
        let full = store.conn.execute(
            "INSERT INTO lifecycle_actors(project_id,actor_hash,generation) VALUES('full-probe',zeroblob(?),1)",
            [page_size * (pages + 1)],
        ).unwrap_err();
        assert_eq!(
            full.sqlite_error().unwrap().extended_code.get(),
            rusqlite::ffi::SQLITE_FULL
        );
        let mut attempted = event("UserPromptSubmit", "full-session", Some("turn-b"));
        attempted.event_id = Some("recoverable-full-event".into());
        attempted.payload = json!({"prompt":"Unconfirmed evidence. ".repeat(450)});
        assert!(matches!(
            store.ingest(&scope, &attempted),
            Err(MemoryError::Storage)
        ));
        assert!(store.conn.is_autocommit());
        assert_eq!(
            serde_json::to_value(store.events(&scope, 10).unwrap()).unwrap(),
            before
        );
        for table in [
            "capture_sessions",
            "capture_agents",
            "capture_events",
            "capture_clients",
            "lifecycle_actors",
        ] {
            let count: i64 = store
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1, "Partial write in {table}");
        }
        let integrity: String = store
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let violations: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(violations, 0);
        store
            .conn
            .pragma_update(None, "max_page_count", original_limit)
            .unwrap();
        assert!(!store.ingest(&scope, &attempted).unwrap().duplicate);
        assert!(store.ingest(&scope, &attempted).unwrap().duplicate);
        drop(store);
        let reopened = CaptureStore::open(&db).unwrap();
        assert_eq!(reopened.status().unwrap().events, 2);
        assert!(
            reopened
                .events(&scope, 10)
                .unwrap()
                .iter()
                .any(|saved| saved.event.event_id == attempted.event_id)
        );
    }

    #[test]
    fn migration_preserves_v1_memory_fts_and_is_atomic_on_failure() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("old.sqlite3");
        v1(&db, &scope);
        let capture = CaptureStore::open(&db).unwrap();
        assert_eq!(capture.status().unwrap().events, 0);
        drop(capture);
        let manual = MemoryStore::open(&db).unwrap();
        assert_eq!(manual.search(&scope, "SQLite", 5).unwrap().len(), 1);
        let memory = manual
            .get(&scope, "mem_00000000000000000000000000000001")
            .unwrap()
            .unwrap();
        assert_eq!(memory.text, "Preserve the existing SQLite decision.");
        drop(manual);
        let broken = temporary.path().join("broken.sqlite3");
        v1(&broken, &scope);
        let conn = Connection::open(&broken).unwrap();
        conn.execute_batch("CREATE TABLE capture_agents(collision TEXT);")
            .unwrap();
        drop(conn);
        assert!(CaptureStore::open(&broken).is_err());
        let conn = Connection::open(&broken).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='capture_sessions'",
                [],
                |row| row.get::<_, i32>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row
                .get::<_, i32>(0))
                .unwrap(),
            1
        );
    }
}
