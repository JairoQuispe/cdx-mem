#[cfg(test)]
use super::model::{MemoryHit, MemoryState};
use super::{
    model::{
        ForgetResult, Memory, MemoryError, MemoryKind, MemoryStatus, Result, SaveInput,
        SourceInput, approximate_tokens,
    },
    scope::Scope,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[path = "access.rs"]
mod access;
#[path = "branch_store.rs"]
mod branch_store;
#[path = "graph.rs"]
pub(super) mod graph;

pub(super) const APPLICATION_ID: i32 = 0x434d454d;
pub(super) const SCHEMA_VERSION: u32 = 6;
const MAX_QUERY_BYTES: usize = 1024;
const MAX_RESULTS: usize = 20;
const MAX_VISIBLE_CHARACTERS: usize = 7500;
const SELECT_MEMORY: &str = "SELECT m.id,m.project_id,m.kind,m.title,m.text,m.files,
    m.created_at,m.updated_at,m.revision,m.replaces,m.redacted,
    s.session_id,s.event_id,s.agent_id,s.evidence,
    (SELECT COALESCE(json_group_array(json_object('event_id',e.event_id,'quote',e.quote,'job_id',e.job_id)),'[]')
     FROM observer_memory_evidence e WHERE e.memory_id=m.id AND e.quote!=''),
    (SELECT COALESCE(json_group_array(g.name),'[]') FROM graph_memberships g
     WHERE g.project_id=m.project_id AND g.memory_id=m.id AND g.kind='concept'),
    (SELECT COALESCE(json_group_array(json_object('memory_id',t.id,'kind',l.kind)),'[]')
     FROM graph_relations l JOIN visible_memories t ON t.project_id=l.project_id AND t.root_id=l.target_root_id AND t.state='active'
     WHERE l.project_id=m.project_id AND l.memory_id=m.id),m.branch,m.archived,m.state
    FROM visible_memories m LEFT JOIN memory_sources s ON s.memory_id=m.id";

pub(super) const SCHEMA: &str = "
CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    root TEXT NOT NULL,
    scope_policy TEXT NOT NULL CHECK(scope_policy='canonical_worktree'),
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE memories (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    kind TEXT NOT NULL CHECK(kind IN ('decision','constraint','solution','finding','pending')),
    title TEXT NOT NULL,
    text TEXT NOT NULL,
    files TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK(revision>0),
    replaces TEXT REFERENCES memories(id),
    root_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('active','superseded','forgotten')),
    request_hash BLOB NOT NULL,
    redacted INTEGER NOT NULL CHECK(redacted IN (0,1))
);
CREATE INDEX memory_project_state ON memories(project_id,state,created_at);
CREATE INDEX memory_version_chain ON memories(project_id,root_id);
CREATE TABLE memory_sources (
    memory_id TEXT PRIMARY KEY REFERENCES memories(id) ON DELETE CASCADE,
    session_id TEXT,
    event_id TEXT,
    agent_id TEXT,
    evidence TEXT
) WITHOUT ROWID;
CREATE VIRTUAL TABLE memory_fts USING fts5(
    memory_id UNINDEXED,project_id UNINDEXED,title,text,
    tokenize='unicode61 remove_diacritics 2'
);
INSERT INTO memory_fts(memory_fts,rank) VALUES('secure-delete',1);
CREATE TRIGGER memories_insert AFTER INSERT ON memories WHEN new.state='active' BEGIN
    INSERT INTO memory_fts(memory_id,project_id,title,text)
    VALUES(new.id,new.project_id,new.title,new.text);
END;
CREATE TRIGGER memories_update AFTER UPDATE ON memories BEGIN
    DELETE FROM memory_fts WHERE memory_id=old.id;
    INSERT INTO memory_fts(memory_id,project_id,title,text)
    SELECT new.id,new.project_id,new.title,new.text WHERE new.state='active';
END;
CREATE TRIGGER memories_delete AFTER DELETE ON memories BEGIN
    DELETE FROM memory_fts WHERE memory_id=old.id;
END;
";

pub struct MemoryStore {
    conn: Connection,
    ticket: super::lifecycle::ClientTicket,
}

#[derive(serde::Serialize)]
struct Admitted {
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    kind: MemoryKind,
    title: String,
    text: String,
    files: Vec<String>,
    source: Option<SourceInput>,
    redacted: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    concepts: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    relations: Vec<super::model::MemoryRelation>,
}
fn guard_source_actor(
    conn: &Connection,
    scope: &Scope,
    source: Option<&SourceInput>,
) -> Result<()> {
    if let Some(source) = source
        && let Some(session) = source
            .session_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
    {
        super::lifecycle::guard_actor(
            conn,
            scope,
            session,
            source
                .agent_id
                .as_deref()
                .filter(|value| !value.trim().is_empty()),
            true,
        )?;
    }
    Ok(())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

fn identifier(domain: &[u8], parts: &[&[u8]]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(domain);
    for part in parts {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("mem_{}", &hash.finalize().to_hex()[..32])
}

fn valid_identifier(value: &str) -> bool {
    value.len() == 36
        && value.starts_with("mem_")
        && value[4..].bytes().all(|value| value.is_ascii_hexdigit())
}

fn check_text(value: &str, maximum: usize, message: &'static str) -> Result<()> {
    if value.len() > maximum
        || value
            .chars()
            .any(|value| value.is_control() && !matches!(value, '\n' | '\r' | '\t'))
    {
        return Err(MemoryError::InvalidInput(message));
    }
    Ok(())
}

/// Conservative best-effort filtering, not encryption or a guarantee that an
/// arbitrary secret is recognizable. Callers still control admitted material.
pub fn redact_visible(text: &str) -> (String, bool) {
    let mut output = String::new();
    let mut private_key = false;
    for line in text.split_inclusive('\n') {
        if private_key {
            if line.contains("-----END ") && line.contains("PRIVATE KEY-----") {
                private_key = false;
            }
            continue;
        }
        if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
            output.push_str("[REDACTED PRIVATE KEY]\n");
            private_key = true;
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let mut assignment = None;
        for key in [
            "authorization",
            "client_secret",
            "connection_string",
            "openai_api_key",
            "api_key",
            "api-key",
            "apikey",
            "access_token",
            "auth_token",
            "password",
            "passwd",
            "secret",
            "token",
            "pwd",
        ] {
            for (start, _) in lower.match_indices(key) {
                let prefix = &lower[..start];
                if prefix
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric)
                {
                    continue;
                }
                let tail = &line[start + key.len()..];
                let skipped = tail.len() - tail.trim_start_matches([' ', '\t', '\'', '"']).len();
                let delimiter = start + key.len() + skipped;
                if matches!(line.as_bytes().get(delimiter), Some(b'=' | b':')) {
                    assignment =
                        Some(assignment.map_or(delimiter + 1, |old: usize| old.min(delimiter + 1)));
                }
            }
        }
        let line = if let Some(end) = assignment {
            let newline = if line.ends_with('\n') { "\n" } else { "" };
            format!("{} [REDACTED]{newline}", &line[..end])
        } else {
            line.to_owned()
        };
        let mut at = 0;
        while at < line.len() {
            let rest = &line[at..];
            let prefix = ["sk-", "ghp_", "github_pat_", "xoxb-", "xoxp-", "AKIA"]
                .iter()
                .any(|prefix| rest.starts_with(prefix));
            if prefix {
                let length = rest
                    .bytes()
                    .take_while(|value| value.is_ascii_alphanumeric() || b"_-./+=".contains(value))
                    .count();
                if length >= 12 {
                    output.push_str("[REDACTED]");
                    at += length;
                    continue;
                }
            }
            let character = rest.chars().next().unwrap();
            output.push(character);
            at += character.len_utf8();
        }
    }
    let changed = output != text;
    (output, changed)
}

fn admit(input: &SaveInput) -> Result<Admitted> {
    check_text(
        &input.title,
        320,
        "The title exceeds its limit or contains control characters.",
    )?;
    check_text(
        &input.text,
        6000,
        "The memory text exceeds its limit or contains control characters.",
    )?;
    if input.title.trim().is_empty() || input.text.trim().is_empty() {
        return Err(MemoryError::InvalidInput(
            "Title and text must not be empty.",
        ));
    }
    if input.files.len() > 8 {
        return Err(MemoryError::InvalidInput(
            "A memory may reference at most eight files.",
        ));
    }
    if let Some(key) = &input.idempotency_key {
        check_text(key, 256, "The idempotency key is invalid.")?;
        if key.trim().is_empty() {
            return Err(MemoryError::InvalidInput(
                "The idempotency key must not be empty.",
            ));
        }
    }
    let (title, title_changed) = redact_visible(input.title.trim());
    let (text, text_changed) = redact_visible(input.text.trim());
    let mut redacted = title_changed || text_changed;
    let mut files = Vec::new();
    for file in &input.files {
        check_text(
            file,
            256,
            "A file reference exceeds its limit or contains control characters.",
        )?;
        if file.trim().is_empty() {
            return Err(MemoryError::InvalidInput(
                "File references must not be empty.",
            ));
        }
        let (file, changed) = redact_visible(file.trim());
        redacted |= changed;
        if !files.contains(&file) {
            files.push(file);
        }
    }
    let source = input
        .source
        .as_ref()
        .map(|source| -> Result<SourceInput> {
            let mut clean = |value: &Option<String>, maximum, message| -> Result<Option<String>> {
                value
                    .as_ref()
                    .map(|value| {
                        check_text(value, maximum, message)?;
                        let (value, changed) = redact_visible(value.trim());
                        redacted |= changed;
                        Ok(value)
                    })
                    .transpose()
            };
            Ok(SourceInput {
                session_id: clean(&source.session_id, 160, "The source session is invalid.")?,
                event_id: clean(&source.event_id, 160, "The source event is invalid.")?,
                agent_id: clean(&source.agent_id, 160, "The source agent is invalid.")?,
                evidence: clean(
                    &source.evidence,
                    1024,
                    "The source evidence exceeds its limit or contains control characters.",
                )?,
            })
        })
        .transpose()?;
    let (concepts, relations) = graph::admit(input)?;
    let mut visible = title.chars().count() + text.chars().count();
    visible += files.iter().map(|file| file.chars().count()).sum::<usize>();
    visible += concepts
        .iter()
        .map(|value| value.chars().count())
        .sum::<usize>();
    visible += relations
        .iter()
        .map(|value| value.memory_id.len() + value.kind.as_str().len())
        .sum::<usize>();
    if let Some(source) = &source {
        visible += [
            &source.session_id,
            &source.event_id,
            &source.agent_id,
            &source.evidence,
        ]
        .iter()
        .filter_map(|value| value.as_ref())
        .map(|value| value.chars().count())
        .sum::<usize>();
    }
    if visible > MAX_VISIBLE_CHARACTERS {
        return Err(MemoryError::InvalidInput(
            "The combined memory and provenance exceed the output budget.",
        ));
    }
    Ok(Admitted {
        branch: None,
        kind: input.kind,
        title,
        text,
        files,
        source,
        redacted,
        concepts,
        relations,
    })
}

fn decode_memory(row: &rusqlite::Row<'_>) -> rusqlite::Result<Memory> {
    let kind: String = row.get(2)?;
    let files: String = row.get(5)?;
    let kind: MemoryKind = serde_json::from_value(serde_json::Value::String(kind))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let files: Vec<String> =
        serde_json::from_str(&files).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let source = SourceInput {
        session_id: row.get(11)?,
        event_id: row.get(12)?,
        agent_id: row.get(13)?,
        evidence: row.get(14)?,
    };
    let source = (source != SourceInput::default()).then_some(source);
    let title: String = row.get(3)?;
    let text: String = row.get(4)?;
    let serialized_source = serde_json::to_string(&source).unwrap_or_default();
    let serialized_evidence: String = row.get(15)?;
    let observer_evidence: Vec<super::model::MemoryEvidence> =
        serde_json::from_str(&serialized_evidence).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let concepts_json: String = row.get(16)?;
    let relations_json: String = row.get(17)?;
    let concepts =
        serde_json::from_str(&concepts_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let relations =
        serde_json::from_str(&relations_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let estimated_tokens = approximate_tokens(&title)
        + approximate_tokens(&text)
        + approximate_tokens(&serialized_source)
        + files
            .iter()
            .map(|file| approximate_tokens(file))
            .sum::<usize>()
        + approximate_tokens(&serialized_evidence)
        + if concepts_json == "[]" {
            0
        } else {
            approximate_tokens(&concepts_json)
        }
        + if relations_json == "[]" {
            0
        } else {
            approximate_tokens(&relations_json)
        };
    Ok(Memory {
        id: row.get(0)?,
        project_id: row.get(1)?,
        branch: row.get(18)?,
        archived: row.get(19)?,
        kind,
        title,
        text,
        files,
        concepts,
        relations,
        source,
        observer_evidence,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        revision: row.get(8)?,
        replaces: row.get(9)?,
        redacted: row.get(10)?,
        state: serde_json::from_value(serde_json::Value::String(row.get(20)?))
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        estimated_tokens,
    })
}

struct Version<'a> {
    id: &'a str,
    revision: u32,
    replaces: Option<&'a str>,
    root: &'a str,
}

fn insert_memory(
    conn: &Connection,
    scope: &Scope,
    admitted: &Admitted,
    fingerprint: &[u8],
    version: Version<'_>,
) -> Result<()> {
    let Version {
        id,
        revision,
        replaces,
        root,
    } = version;
    let timestamp = now();
    conn.execute(
        "INSERT INTO projects(id,root,scope_policy,created_at) VALUES (?,?,?,?) ON CONFLICT(id) DO NOTHING",
        params![scope.id(), scope.root().to_string_lossy(), scope.policy(), timestamp],
    )?;
    let files = serde_json::to_string(&admitted.files).map_err(|_| MemoryError::Storage)?;
    conn.execute(
        "INSERT INTO memories(id,project_id,kind,title,text,files,created_at,updated_at,revision,
            replaces,root_id,state,request_hash,redacted,branch) VALUES (?,?,?,?,?,?,?,?,?,?,?,'active',?,?,?)",
        params![id,scope.id(),admitted.kind.as_str(),admitted.title,admitted.text,files,
            timestamp,timestamp,revision,replaces,root,fingerprint,admitted.redacted,admitted.branch],
    )?;
    if let Some(source) = &admitted.source {
        conn.execute(
            "INSERT INTO memory_sources(memory_id,session_id,event_id,agent_id,evidence) VALUES (?,?,?,?,?)",
            params![id,source.session_id,source.event_id,source.agent_id,source.evidence],
        )?;
    }
    super::observer_store::index_memory_content(
        conn,
        scope.id(),
        id,
        admitted.kind.as_str(),
        &admitted.title,
        &admitted.text,
        &admitted.files,
    )?;
    graph::index_memory(
        conn,
        scope.id(),
        id,
        root,
        &admitted.files,
        &admitted.concepts,
        &admitted.relations,
    )?;
    Ok(())
}

fn replay(conn: &Connection, scope: &Scope, id: &str, fingerprint: &[u8]) -> Result<bool> {
    let record: Option<(String, Vec<u8>)> = conn
        .query_row(
            "SELECT state,request_hash FROM memories WHERE project_id=? AND id=?",
            params![scope.id(), id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match record {
        None => Ok(false),
        Some((state, saved)) if state == "active" && saved == fingerprint => Ok(true),
        Some(_) => Err(MemoryError::Conflict),
    }
}

pub(super) fn read_active_memory(
    conn: &Connection,
    scope: &Scope,
    id: &str,
) -> Result<Option<Memory>> {
    if !super::lifecycle::guard_current(conn, scope, false)? {
        return Ok(None);
    }
    let sql = format!("{SELECT_MEMORY} WHERE m.project_id=? AND m.id=? AND m.state='active'");
    Ok(conn
        .query_row(&sql, params![scope.id(), id], decode_memory)
        .optional()?)
}

pub(super) fn write_observed_memory(
    conn: &Connection,
    scope: &Scope,
    input: &SaveInput,
    id: &str,
    supersedes: Option<&str>,
    job: &str,
) -> Result<Memory> {
    super::lifecycle::guard_current(conn, scope, true)?;
    let mut admitted = admit(input)?;
    admitted.branch = if let Some(old) = supersedes {
        read_active_memory(conn, scope, old)?
            .ok_or(MemoryError::NotFound)?
            .branch
    } else {
        super::branches::selected(conn, scope.id())?
    };
    let fingerprint =
        blake3::hash(&serde_json::to_vec(&admitted).map_err(|_| MemoryError::Storage)?);
    let (revision, root) = if let Some(old) = supersedes {
        let (revision, root):(u32,String)=conn.query_row(
            "SELECT revision,root_id FROM memories WHERE project_id=? AND id=? AND state='active'",
            params![scope.id(),old],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.ok_or(MemoryError::Conflict)?;
        super::capture_store::invalidate_memory_chain_for_observer(conn, scope.id(), &root, job)?;
        super::observer_store::invalidate_memory_chain(conn, scope.id(), &root, Some(job))?;
        conn.execute(
            "UPDATE memories SET state='superseded',updated_at=? WHERE project_id=? AND id=?",
            params![now(), scope.id(), old],
        )?;
        (revision.checked_add(1).ok_or(MemoryError::Conflict)?, root)
    } else {
        (1, id.to_owned())
    };
    insert_memory(
        conn,
        scope,
        &admitted,
        fingerprint.as_bytes(),
        Version {
            id,
            revision,
            replaces: supersedes,
            root: &root,
        },
    )?;
    read_active_memory(conn, scope, id)?.ok_or(MemoryError::NotFound)
}

pub(super) fn observed_content_hash(input: &SaveInput) -> Result<Vec<u8>> {
    let admitted = admit(input)?;
    super::observer_store::content_hash(
        admitted.kind.as_str(),
        &admitted.title,
        &admitted.text,
        &admitted.files,
    )
}

fn commit_memory_ack(
    tx: rusqlite::Transaction<'_>,
    scope: &Scope,
    id: &str,
    after_commit: impl FnOnce(&Memory),
) -> Result<Memory> {
    // The ACK describes the write at its commit point. A later concurrent
    // update or forget must not turn a committed write into a failed response.
    let memory = read_active_memory(&tx, scope, id)?.ok_or(MemoryError::NotFound)?;
    tx.commit()?;
    // Private seam for deterministic tests of the commit-to-response window.
    // Production callers supply a no-op; no additional database read follows.
    after_commit(&memory);
    Ok(memory)
}

impl MemoryStore {
    pub fn client_ticket(&self) -> super::lifecycle::ClientTicket {
        self.ticket.clone()
    }

    pub(crate) fn code_query(
        &mut self,
        scope: &Scope,
        request: &super::codebase::CodeRequest,
    ) -> Result<serde_json::Value> {
        super::codebase::CodebaseStore::query_on(&mut self.conn, &self.ticket, scope, request)
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::open_budget(path, Duration::from_secs(3), true)
    }

    #[cfg(test)]
    pub(super) fn open_for_client(path: &Path) -> Result<Self> {
        Self::open_budget(path, Duration::from_secs(3), false)
    }

    pub(super) fn open_for_capture(path: &Path) -> Result<Self> {
        Self::open_budget(path, Duration::from_millis(50), false)
    }

    pub(super) fn into_connection(self) -> Connection {
        self.conn
    }

    fn open_budget(path: &Path, budget: Duration, registered: bool) -> Result<Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).map_err(|_| MemoryError::Storage)?;
        }
        // Switching a newly created database to WAL can return BUSY before
        // SQLite invokes its busy handler. Retry that first-open race only.
        let started = Instant::now();
        let mut delay = Duration::from_millis(8);
        loop {
            let remaining = budget.saturating_sub(started.elapsed());
            let busy = if budget <= Duration::from_millis(50) {
                remaining.min(Duration::from_millis(25))
            } else {
                budget
            };
            match Self::open_once(path, busy, registered) {
                Err(MemoryError::Busy) if started.elapsed() < budget => {
                    std::thread::sleep(delay.min(budget.saturating_sub(started.elapsed())));
                    delay = (delay * 2).min(Duration::from_millis(128));
                }
                result => return result,
            }
        }
    }

    fn open_once(path: &Path, busy: Duration, registered: bool) -> Result<Self> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(busy)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "secure_delete", "ON")?;
        let application: i32 = conn.query_row("PRAGMA application_id", [], |row| row.get(0))?;
        let version: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if (application != 0 && application != APPLICATION_ID) || version > SCHEMA_VERSION {
            return Err(MemoryError::UnsupportedSchema);
        }
        // Migrations require the same exclusive OS lock as the worker, before
        // journal changes or DDL. A running legacy owner must be stopped first.
        let _migration_guard = if version < SCHEMA_VERSION {
            if application == APPLICATION_ID {
                super::lifecycle::migration_clients_clear(&conn)?;
            }
            Some(
                super::worker::WorkerLock::acquire(path)
                    .map_err(|_| MemoryError::Busy)?
                    .ok_or(MemoryError::Busy)?,
            )
        } else {
            None
        };
        let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        if mode != "wal" {
            return Err(MemoryError::Storage);
        }
        conn.pragma_update(None, "synchronous", "FULL")?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Recheck after the lock: another process may have finished migration.
        let application: i32 = tx.query_row("PRAGMA application_id", [], |row| row.get(0))?;
        let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if application == APPLICATION_ID && version < SCHEMA_VERSION {
            super::lifecycle::migration_clients_clear(&tx)?;
        }
        match (application, version) {
            (0, 0) => {
                let tables: u32 = tx.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
                    [],
                    |row| row.get(0),
                )?;
                if tables != 0 {
                    return Err(MemoryError::UnsupportedSchema);
                }
                // FTS DDL is inside the migration transaction. Failure leaves
                // neither a half-created schema nor an advanced user_version.
                tx.execute_batch(SCHEMA).map_err(|error| {
                    if error.to_string().contains("no such module: fts5") {
                        MemoryError::FtsUnavailable
                    } else {
                        MemoryError::Storage
                    }
                })?;
                tx.execute_batch(super::capture_store::SCHEMA_V2)?;
                tx.execute_batch(super::observer_store::SCHEMA_V3)?;
                graph::migrate(&tx)?;
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 1) => {
                tx.execute_batch(super::capture_store::SCHEMA_V2)?;
                tx.execute_batch(super::observer_store::SCHEMA_V3)?;
                super::observer_store::backfill_content_keys(&tx)?;
                graph::migrate(&tx)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 2) => {
                tx.execute_batch(super::observer_store::SCHEMA_V3)?;
                super::observer_store::backfill_content_keys(&tx)?;
                graph::migrate(&tx)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 3) => {
                graph::migrate(&tx)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 4 | 5) => {
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, SCHEMA_VERSION) => (),
            _ => return Err(MemoryError::UnsupportedSchema),
        }
        if version < 5 {
            super::branches::migrate(&tx)?;
        }
        if version < 6 {
            super::codebase::migrate(&tx)?;
        }
        tx.commit()?;
        super::branches::initialize(&conn)?;
        let _metadata_guard = if !super::lifecycle::has_meta(&conn)? && _migration_guard.is_none() {
            Some(
                super::worker::WorkerLock::acquire(path)
                    .map_err(|_| MemoryError::Busy)?
                    .ok_or(MemoryError::Busy)?,
            )
        } else {
            None
        };
        if _metadata_guard.is_some() {
            super::lifecycle::migration_clients_clear(&conn)?;
        }
        let ticket = if registered {
            super::lifecycle::ClientTicket::register(path, &conn)?
        } else {
            super::lifecycle::ClientTicket::snapshot(path, &conn)?
        };
        Ok(Self { conn, ticket })
    }

    pub fn save(&mut self, scope: &Scope, input: &SaveInput) -> Result<Memory> {
        self.save_with_ack(scope, input, |_| {})
    }

    fn save_with_ack(
        &mut self,
        scope: &Scope,
        input: &SaveInput,
        after_commit: impl FnOnce(&Memory),
    ) -> Result<Memory> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.ticket.in_connection(&tx, scope, true)?;
        let git = super::branches::bind(&tx, scope)?;
        let mut admitted = admit(input)?;
        admitted.branch = if input.scope == Some(super::model::MemoryScope::Project) {
            None
        } else {
            git.current
        };
        if input.scope == Some(super::model::MemoryScope::Branch) && admitted.branch.is_none() {
            return Err(MemoryError::InvalidInput(
                "An explicit branch scope requires a Git branch or detached commit.",
            ));
        }
        let bytes = serde_json::to_vec(&admitted).map_err(|_| MemoryError::Storage)?;
        let fingerprint = blake3::hash(&bytes);
        let request = input
            .idempotency_key
            .as_ref()
            .map_or(fingerprint.as_bytes().as_slice(), |key| key.as_bytes());
        let request = super::branches::content_key(
            &tx,
            scope.id(),
            request.to_vec(),
            admitted.branch.as_deref(),
        )?;
        let id = identifier(b"codex-memory/save/v1", &[scope.id().as_bytes(), &request]);
        guard_source_actor(&tx, scope, admitted.source.as_ref())?;
        if !replay(&tx, scope, &id, fingerprint.as_bytes())? {
            insert_memory(
                &tx,
                scope,
                &admitted,
                fingerprint.as_bytes(),
                Version {
                    id: &id,
                    revision: 1,
                    replaces: None,
                    root: &id,
                },
            )?;
        }
        commit_memory_ack(tx, scope, &id, after_commit)
    }

    pub fn get(&self, scope: &Scope, id: &str) -> Result<Option<Memory>> {
        if !valid_identifier(id) {
            return Err(MemoryError::InvalidInput(
                "The memory identifier is invalid.",
            ));
        }
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(None);
        }
        super::branches::bind(&tx, scope)?;
        let memory = read_active_memory(&tx, scope, id)?;
        tx.commit()?;
        Ok(memory)
    }

    #[cfg(test)]
    pub fn search(&self, scope: &Scope, query: &str, limit: usize) -> Result<Vec<MemoryHit>> {
        self.search_filtered(scope, query, limit, &super::model::MemoryFilter::default())
    }

    pub fn update(&mut self, scope: &Scope, old_id: &str, input: &SaveInput) -> Result<Memory> {
        self.update_with_ack(scope, old_id, input, |_| {})
    }

    fn update_with_ack(
        &mut self,
        scope: &Scope,
        old_id: &str,
        input: &SaveInput,
        after_commit: impl FnOnce(&Memory),
    ) -> Result<Memory> {
        if !valid_identifier(old_id) {
            return Err(MemoryError::InvalidInput(
                "The memory identifier is invalid.",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.ticket.in_connection(&tx, scope, true)?;
        super::branches::bind(&tx, scope)?;
        let branch: Option<String> = tx
            .query_row(
                "SELECT branch FROM visible_memories WHERE project_id=? AND id=?",
                params![scope.id(), old_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(MemoryError::NotFound)?;
        if input
            .scope
            .is_some_and(|value| (value == super::model::MemoryScope::Project) != branch.is_none())
        {
            return Err(MemoryError::InvalidInput(
                "Updates keep the memory scope. Use memory_branches promote to share it.",
            ));
        }
        let mut admitted = admit(input)?;
        admitted.branch = branch;
        let bytes = serde_json::to_vec(&admitted).map_err(|_| MemoryError::Storage)?;
        let fingerprint = blake3::hash(&bytes);
        let request = input
            .idempotency_key
            .as_ref()
            .map_or(fingerprint.as_bytes().as_slice(), |key| key.as_bytes());
        let id = identifier(
            b"codex-memory/update/v1",
            &[scope.id().as_bytes(), old_id.as_bytes(), request],
        );
        guard_source_actor(&tx, scope, admitted.source.as_ref())?;
        if !replay(&tx, scope, &id, fingerprint.as_bytes())? {
            let old: Option<(u32,String)> = tx.query_row(
                "SELECT revision,root_id FROM memories WHERE project_id=? AND id=? AND state='active'",
                params![scope.id(),old_id], |row| Ok((row.get(0)?,row.get(1)?)),
            ).optional()?;
            let (revision, root) = old.ok_or(MemoryError::NotFound)?;
            let revision = revision.checked_add(1).ok_or(MemoryError::Conflict)?;
            super::capture_store::invalidate_memory_chain(&tx, scope.id(), &root)?;
            super::observer_store::invalidate_memory_chain(&tx, scope.id(), &root, None)?;
            tx.execute(
                "UPDATE memories SET state='superseded',updated_at=? WHERE project_id=? AND id=?",
                params![now(), scope.id(), old_id],
            )?;
            insert_memory(
                &tx,
                scope,
                &admitted,
                fingerprint.as_bytes(),
                Version {
                    id: &id,
                    revision,
                    replaces: Some(old_id),
                    root: &root,
                },
            )?;
        }
        commit_memory_ack(tx, scope, &id, after_commit)
    }

    pub fn forget(&mut self, scope: &Scope, id: &str) -> Result<ForgetResult> {
        self.forget_guarded(scope, id, None)
    }
    pub fn forget_captured(
        &mut self,
        scope: &Scope,
        id: &str,
        session: &str,
        agent: Option<&str>,
    ) -> Result<ForgetResult> {
        self.forget_guarded(scope, id, Some((session, agent)))
    }
    fn forget_guarded(
        &mut self,
        scope: &Scope,
        id: &str,
        actor: Option<(&str, Option<&str>)>,
    ) -> Result<ForgetResult> {
        if !valid_identifier(id) {
            return Err(MemoryError::InvalidInput(
                "The memory identifier is invalid.",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.ticket.in_connection(&tx, scope, true)?;
        if let Some((session, agent)) = actor {
            super::lifecycle::guard_actor(&tx, scope, session, agent, true)?;
        }
        let root: Option<String> = tx
            .query_row(
                "SELECT root_id FROM memories WHERE project_id=? AND id=?",
                params![scope.id(), id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(root) = root else {
            return Ok(ForgetResult {
                forgotten: false,
                versions_removed: 0,
                physical_cleanup_pending: false,
            });
        };
        super::capture_store::invalidate_memory_chain(&tx, scope.id(), &root)?;
        super::observer_store::invalidate_memory_chain(&tx, scope.id(), &root, None)?;
        tx.execute(
            "DELETE FROM memory_sources WHERE memory_id IN (SELECT id FROM memories WHERE project_id=? AND root_id=?)",
            params![scope.id(),root],
        )?;
        let count = tx.execute(
            "UPDATE memories SET title='',text='',files='[]',state='forgotten',updated_at=?
             WHERE project_id=? AND root_id=? AND state!='forgotten'",
            params![now(), scope.id(), root],
        )?;
        tx.commit()?;
        // Logical erasure is committed even if an active SQLite reader delays
        // physical reclamation. We do not promise secure deletion from backups.
        let cleanup = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, i32>(0)
            });
        let pending = !matches!(cleanup, Ok(0));
        Ok(ForgetResult {
            forgotten: count > 0,
            versions_removed: count as u64,
            physical_cleanup_pending: pending,
        })
    }

    pub fn status(&self, scope: &Scope) -> Result<MemoryStatus> {
        if !self.ticket.in_connection(&self.conn, scope, false)? {
            return Err(MemoryError::NotFound);
        }
        let git = super::branches::bind(&self.conn, scope)?;
        let count = |state: &str| -> Result<u64> {
            let value: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM visible_memories WHERE project_id=? AND state=?",
                params![scope.id(), state],
                |row| row.get(0),
            )?;
            Ok(value as u64)
        };
        Ok(MemoryStatus {
            schema_version: SCHEMA_VERSION,
            project_id: scope.id().to_owned(),
            root: scope.root().to_string_lossy().into_owned(),
            scope_policy: scope.policy().to_owned(),
            branch: git.current,
            active: count("active")?,
            superseded: count("superseded")?,
            forgotten: count("forgotten")?,
            fts5: true,
            graph: graph::status(&self.conn, scope)?,
            token_estimation: "visible characters / 3, rounded up; not provider usage".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Barrier},
        thread,
    };
    use tempfile::tempdir;

    fn input(title: &str, text: &str) -> SaveInput {
        SaveInput {
            kind: MemoryKind::Decision,
            title: title.to_owned(),
            text: text.to_owned(),
            files: vec!["src/config.rs".to_owned()],
            source: Some(SourceInput {
                session_id: Some("session-visible-A".to_owned()),
                event_id: Some("assistant-final-1".to_owned()),
                agent_id: None,
                evidence: Some("The user approved the local storage decision.".to_owned()),
            }),
            idempotency_key: None,
            ..Default::default()
        }
    }

    #[test]
    #[ignore = "manual stdio shutdown diagnosis on an explicitly marked private DB copy"]
    fn stdio_shutdown_phases_for_private_fixture() {
        use crate::mcp::stdio_shutdown_diagnostic as diagnostic;
        use serde_json::{Value, json};

        let sandbox = fs::canonicalize(
            std::env::var_os("CDX_MEM_TEST_STDIO_SHUTDOWN_SANDBOX")
                .expect("explicit private sandbox required"),
        )
        .unwrap();
        let db = fs::canonicalize(
            std::env::var_os("CDX_MEM_TEST_STDIO_SHUTDOWN_DB")
                .expect("explicit private DB copy required"),
        )
        .unwrap();
        assert_eq!(db.parent(), Some(sandbox.as_path()));
        assert_eq!(
            db.file_name().and_then(|name| name.to_str()),
            Some("stdio-shutdown-memory.sqlite3")
        );
        let marker: Value =
            serde_json::from_slice(&fs::read(sandbox.join("stdio-shutdown-fixture.json")).unwrap())
                .unwrap();
        assert_eq!(marker["allow_test_only_stdio_shutdown"], true);
        assert_eq!(
            fs::canonicalize(marker["database"].as_str().unwrap()).unwrap(),
            db
        );
        let root = std::env::var_os("CDX_MEM_TEST_STDIO_SHUTDOWN_ROOT")
            .expect("explicit fixture root required");
        let scope = Scope::resolve(Path::new(&root)).unwrap();
        assert!(!db.starts_with(scope.root()));
        assert_eq!(marker["project_id"], scope.id());
        assert_eq!(
            fs::canonicalize(marker["project_root"].as_str().unwrap()).unwrap(),
            scope.root()
        );
        let project_uri = marker["project_uri"]
            .as_str()
            .expect("exact replay URI required");
        let metadata = json!({
            "threadId": "phase6-scale",
            "codex/sandbox-state": {"sandboxCwd": project_uri}
        });
        assert_eq!(
            diagnostic::project_scope(&metadata).unwrap().id(),
            scope.id()
        );
        let validation =
            Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let projects: Vec<String> = validation
            .prepare("SELECT project_id FROM codebase_state ORDER BY project_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(std::result::Result::unwrap)
            .collect();
        assert_eq!(projects, vec![scope.id().to_owned()]);
        drop(validation);

        diagnostic::begin();
        diagnostic::mark("store_open_begin");
        // Match main's registered, retained store and the real stdio server.
        let mut store = MemoryStore::open(&db).unwrap();
        diagnostic::mark("store_open_end");
        diagnostic::mark("serve_begin");
        let result = crate::mcp::serve(&mut store, &scope, true, &db);
        diagnostic::mark("serve_end");
        // MemoryStore has no Drop implementation: production drops these fields
        // in declaration order. Keep that order while exposing each boundary.
        let MemoryStore { conn, ticket } = store;
        diagnostic::mark("connection_drop_begin");
        drop(conn);
        diagnostic::mark("connection_drop_end");
        diagnostic::mark("ticket_drop_begin");
        drop(ticket);
        diagnostic::mark("ticket_drop_end");
        diagnostic::mark("helper_end");
        result.unwrap();
    }

    #[test]
    fn persistence_scope_and_provenance_survive_reopening() {
        let temporary = tempdir().unwrap();
        let a = temporary.path().join("a");
        let b = temporary.path().join("b");
        fs::create_dir_all(a.join(".git")).unwrap();
        fs::create_dir_all(b.join(".git")).unwrap();
        let a = Scope::resolve(&a).unwrap();
        let b = Scope::resolve(&b).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let memory = {
            let mut store = MemoryStore::open(&db).unwrap();
            store
                .save(
                    &a,
                    &input(
                        "Preferir SQLite",
                        "Usar SQLite local para preservar decisiones.",
                    ),
                )
                .unwrap()
        };
        let store = MemoryStore::open(&db).unwrap();
        let found = store.search(&a, "sqlite", 5).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, memory.id);
        assert_eq!(
            found[0].source_session.as_deref(),
            Some("session-visible-A")
        );
        assert!(store.search(&b, "sqlite", 5).unwrap().is_empty());
        assert!(store.get(&b, &memory.id).unwrap().is_none());
        let saved = store.get(&a, &memory.id).unwrap().unwrap();
        assert_eq!(
            saved.source.unwrap().event_id.as_deref(),
            Some("assistant-final-1")
        );
        assert!(store.status(&a).unwrap().fts5);
        assert_eq!(store.status(&b).unwrap().active, 0);
    }

    #[test]
    fn update_replaces_index_and_replay_does_not_create_a_revision() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let original = input("Decisión", "El motor anterior era Postgres.");
        let first = store.save(&scope, &original).unwrap();
        let replacement = input("Decisión corregida", "El motor aprobado es SQLite.");
        let second = store.update(&scope, &first.id, &replacement).unwrap();
        assert_eq!(second.replaces.as_deref(), Some(first.id.as_str()));
        assert_eq!(second.revision, 2);
        assert!(store.get(&scope, &first.id).unwrap().is_none());
        assert!(store.search(&scope, "Postgres", 5).unwrap().is_empty());
        assert_eq!(store.search(&scope, "SQLite", 5).unwrap()[0].id, second.id);
        assert_eq!(
            store.update(&scope, &first.id, &replacement).unwrap().id,
            second.id
        );
        assert!(matches!(
            store.save(&scope, &original),
            Err(MemoryError::Conflict)
        ));
        let status = store.status(&scope).unwrap();
        assert_eq!((status.active, status.superseded), (1, 1));
    }

    fn write_ack_survives_intervening_change(is_update: bool, is_replay: bool, forget: bool) {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let mut first = MemoryStore::open(&db).unwrap();
        let mut concurrent = MemoryStore::open(&db).unwrap();
        let committed_input = input("Committed ACK snapshot", "COMMITTED_VISIBLE_ACK_EVIDENCE");
        let original = is_update.then(|| {
            first
                .save(
                    &scope,
                    &input("Original revision", "ORIGINAL_VISIBLE_EVIDENCE"),
                )
                .unwrap()
        });
        let previous_ack = is_replay.then(|| {
            if let Some(original) = &original {
                first
                    .update(&scope, &original.id, &committed_input)
                    .unwrap()
            } else {
                first.save(&scope, &committed_input).unwrap()
            }
        });
        let mut hook_snapshot = None;
        let mut replacement = None;
        let after_commit = |snapshot: &Memory| {
            // A different connection must see the first write committed before
            // it changes that exact version, and before the first ACK returns.
            let visible = concurrent.get(&scope, &snapshot.id).unwrap().unwrap();
            assert_eq!(visible.text, committed_input.text);
            hook_snapshot = Some(snapshot.clone());
            if forget {
                assert!(concurrent.forget(&scope, &snapshot.id).unwrap().forgotten);
            } else {
                replacement = Some(
                    concurrent
                        .update(
                            &scope,
                            &snapshot.id,
                            &input("Concurrent replacement", "LATER_VISIBLE_EVIDENCE"),
                        )
                        .unwrap(),
                );
            }
        };
        let acknowledged = if let Some(original) = &original {
            first.update_with_ack(&scope, &original.id, &committed_input, after_commit)
        } else {
            first.save_with_ack(&scope, &committed_input, after_commit)
        }
        .unwrap();
        assert_eq!(acknowledged.text, committed_input.text);
        assert_eq!(acknowledged.title, committed_input.title);
        assert_eq!(acknowledged.source, committed_input.source);
        assert_eq!(acknowledged.files, committed_input.files);
        assert_eq!(acknowledged.state, MemoryState::Active);
        assert_eq!(acknowledged.revision, if is_update { 2 } else { 1 });
        assert_eq!(
            serde_json::to_value(&acknowledged).unwrap(),
            serde_json::to_value(hook_snapshot.unwrap()).unwrap()
        );
        if let Some(previous) = previous_ack {
            assert_eq!(
                serde_json::to_value(&acknowledged).unwrap(),
                serde_json::to_value(previous).unwrap()
            );
        }
        // The success ACK never restores the superseded or forgotten row.
        assert!(first.get(&scope, &acknowledged.id).unwrap().is_none());
        if let Some(original) = &original {
            assert!(first.get(&scope, &original.id).unwrap().is_none());
            assert!(matches!(
                first.update(&scope, &original.id, &committed_input),
                Err(MemoryError::Conflict)
            ));
        } else {
            assert!(matches!(
                first.save(&scope, &committed_input),
                Err(MemoryError::Conflict)
            ));
        }
        assert_eq!(first.status(&scope).unwrap().active, u64::from(!forget));
        if let Some(replacement) = replacement {
            assert_eq!(
                first.get(&scope, &replacement.id).unwrap().unwrap().text,
                "LATER_VISIBLE_EVIDENCE"
            );
        } else {
            assert!(first.search(&scope, "VISIBLE", 20).unwrap().is_empty());
        }
    }

    #[test]
    fn save_and_replay_acknowledge_committed_snapshot_after_concurrent_forget_or_update() {
        for is_replay in [false, true] {
            for forget in [false, true] {
                write_ack_survives_intervening_change(false, is_replay, forget);
            }
        }
    }

    #[test]
    fn update_and_replay_acknowledge_committed_snapshot_after_concurrent_forget_or_update() {
        for is_replay in [false, true] {
            for forget in [false, true] {
                write_ack_survives_intervening_change(true, is_replay, forget);
            }
        }
    }

    #[test]
    fn forget_erases_all_versions_and_prevents_replay_resurrection() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let first_input = input("First unique marker", "ORIGINAL_MEMORY_MARKER_73142");
        let second_input = input("Second unique marker", "REVISED_MEMORY_MARKER_73142");
        let first;
        let second;
        {
            let mut store = MemoryStore::open(&db).unwrap();
            first = store.save(&scope, &first_input).unwrap();
            second = store.update(&scope, &first.id, &second_input).unwrap();
            let forgotten = store.forget(&scope, &first.id).unwrap();
            assert_eq!(forgotten.versions_removed, 2);
            assert!(!forgotten.physical_cleanup_pending);
            assert!(store.get(&scope, &second.id).unwrap().is_none());
            assert!(store.search(&scope, "MARKER", 20).unwrap().is_empty());
            assert!(matches!(
                store.save(&scope, &first_input),
                Err(MemoryError::Conflict)
            ));
            assert!(matches!(
                store.update(&scope, &first.id, &second_input),
                Err(MemoryError::Conflict)
            ));
            assert!(!store.forget(&scope, &second.id).unwrap().forgotten);
        }
        let conn = Connection::open(&db).unwrap();
        let content: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE title!='' OR text!=''",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let sources: i64 = conn
            .query_row("SELECT COUNT(*) FROM memory_sources", [], |row| row.get(0))
            .unwrap();
        assert_eq!((content, sources), (0, 0));
        drop(conn);
        let bytes = fs::read(&db).unwrap();
        for marker in [
            "ORIGINAL_MEMORY_MARKER_73142",
            "REVISED_MEMORY_MARKER_73142",
            "session-visible-A",
        ] {
            assert!(
                !bytes
                    .windows(marker.len())
                    .any(|part| part == marker.as_bytes())
            );
        }
    }

    #[test]
    fn idempotency_conflicts_are_detected_without_echoing_input() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut request = input("Local storage", "Persist with SQLite.");
        request.idempotency_key = Some("source-event-stable".to_owned());
        let first = store.save(&scope, &request).unwrap();
        assert_eq!(store.save(&scope, &request).unwrap().id, first.id);
        request.text = "CHANGED_CONTENT_MUST_NOT_APPEAR_IN_ERROR".to_owned();
        let error = store.save(&scope, &request).unwrap_err();
        assert_eq!(error, MemoryError::Conflict);
        assert!(!error.to_string().contains(&request.text));
        assert_eq!(store.status(&scope).unwrap().active, 1);
    }

    #[test]
    fn credentials_are_redacted_before_sqlite_fts_and_source_storage() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let key = "sk-proj-SECRET_CREDENTIAL_73142";
        let password = "PASSWORD_CREDENTIAL_73142";
        {
            let mut store = MemoryStore::open(&db).unwrap();
            let mut request = input(
                "Credential handling",
                &format!("API_KEY = '{key}'\npassword: {password}\nUse local storage."),
            );
            request.source.as_mut().unwrap().evidence =
                Some(format!("Authorization: Bearer {key}"));
            let saved = store.save(&scope, &request).unwrap();
            assert!(saved.redacted);
            assert!(!saved.text.contains(key));
            assert!(!saved.text.contains(password));
            assert!(saved.text.contains("Use local storage"));
            assert!(store.search(&scope, "73142", 5).unwrap().is_empty());
            assert!(!serde_json::to_string(&saved).unwrap().contains(key));
        }
        let bytes = fs::read(&db).unwrap();
        assert!(!bytes.windows(key.len()).any(|part| part == key.as_bytes()));
        assert!(
            !bytes
                .windows(password.len())
                .any(|part| part == password.as_bytes())
        );
    }

    #[test]
    fn redaction_handles_private_key_blocks_and_tokens_in_prose() {
        let text = "Before\n-----BEGIN RSA PRIVATE KEY-----\nPRIVATE_BODY_MARKER\n-----END RSA PRIVATE KEY-----\nUse ghp_abcdefghijklmnopqrstuv and sk-abcdefghijklmnop safely.\nAfter";
        let (clean, changed) = redact_visible(text);
        assert!(changed);
        assert!(clean.contains("Before"));
        assert!(clean.contains("After"));
        assert!(!clean.contains("PRIVATE_BODY_MARKER"));
        assert!(!clean.contains("abcdefghijklmnop"));
        assert_eq!(
            redact_visible("Visible decision without credentials."),
            ("Visible decision without credentials.".to_owned(), false)
        );
    }

    #[test]
    fn search_accepts_hostile_fts_as_plain_words_and_limits_output() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        store
            .save(
                &scope,
                &input("Unicode", &format!("SQLite {}", "áé漢字 ".repeat(400))),
            )
            .unwrap();
        for query in [
            "\"",
            "NOT OR NEAR(()",
            "sqlite' ); DROP TABLE memories; --",
            "sqlite* OR title:sqlite",
            "áé漢字",
        ] {
            assert!(store.search(&scope, query, 5).is_ok());
        }
        let hits = store.search(&scope, "sqlite", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].excerpt.chars().count() <= 321);
        assert!(store.search(&scope, "", 5).unwrap().is_empty());
        assert!(store.search(&scope, "sqlite", 0).is_err());
        assert!(store.search(&scope, "sqlite", 21).is_err());
        assert!(store.search(&scope, &"x".repeat(1025), 5).is_err());
        assert_eq!(store.status(&scope).unwrap().active, 1);
    }

    #[test]
    fn rejected_inputs_are_static_and_do_not_write_partial_data() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        for text in [
            "x".repeat(6001),
            "INVALID_SECRET\u{1b}[31m".to_owned(),
            " ".to_owned(),
        ] {
            let error = store.save(&scope, &input("Safe title", &text)).unwrap_err();
            assert!(!error.to_string().contains("INVALID_SECRET"));
        }
        assert_eq!(store.status(&scope).unwrap().active, 0);
        assert!(store.get(&scope, "../../OTHER_SECRET").is_err());
    }

    #[test]
    fn foreign_database_is_rejected_without_changing_its_schema() {
        let temporary = tempdir().unwrap();
        let db = temporary.path().join("legacy.sqlite3");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE observations(value TEXT); PRAGMA user_version=5;")
            .unwrap();
        drop(conn);
        assert!(matches!(
            MemoryStore::open(&db),
            Err(MemoryError::UnsupportedSchema)
        ));
        let conn = Connection::open(&db).unwrap();
        let tables: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='memories'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .unwrap(),
            5
        );
    }

    #[test]
    fn a_new_database_has_codebase_schema_and_can_reopen_without_ddl() {
        let temporary = tempdir().unwrap();
        let db = temporary.path().join("new.sqlite3");
        let scope = Scope::resolve(temporary.path()).unwrap();
        let store = MemoryStore::open(&db).unwrap();
        assert_eq!(store.status(&scope).unwrap().schema_version, 6);
        drop(store);
        let conn = Connection::open(&db).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('codebase_state','codebase_files','codebase_symbols','codebase_references')",
                [],
                |row| row.get::<_, i64>(0),
            ).unwrap(),
            4
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
            0
        );
        drop(conn);
        assert!(MemoryStore::open(&db).is_ok());
    }

    #[test]
    fn concurrent_first_open_and_replay_leave_one_memory() {
        let temporary = tempdir().unwrap();
        let path = temporary.path().to_owned();
        let gate = Arc::new(Barrier::new(6));
        let mut threads = Vec::new();
        for _ in 0..6 {
            let path = path.clone();
            let gate = gate.clone();
            threads.push(thread::spawn(move || {
                let scope = Scope::resolve(&path).unwrap();
                gate.wait();
                let mut store = MemoryStore::open(&path.join("memory.sqlite3")).unwrap();
                store
                    .save(
                        &scope,
                        &input(
                            "Concurrent write",
                            "The same visible event is delivered again.",
                        ),
                    )
                    .unwrap()
                    .id
            }));
        }
        let ids: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert!(ids.iter().all(|id| id == &ids[0]));
        let scope = Scope::resolve(&path).unwrap();
        let store = MemoryStore::open(&path.join("memory.sqlite3")).unwrap();
        assert_eq!(store.status(&scope).unwrap().active, 1);
        assert_eq!(store.search(&scope, "concurrent", 20).unwrap().len(), 1);
    }
}
