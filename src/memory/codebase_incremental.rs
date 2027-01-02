//! Durable incremental work; source bodies never enter SQLite.
use super::*;
use crate::memory::{lifecycle, worker};
use std::collections::VecDeque;

const CACHE_VERSION: i64 = 3;
const BATCH: usize = 32;
const CONTEXT_BATCH: usize = 256;
const PERIOD_MS: i64 = 5_000;
const ACTIVE_MS: i64 = 60_000;

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn exists(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [table],
        |row| row.get(0),
    )?)
}

fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS codebase_jobs(
        project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
        root TEXT NOT NULL,phase TEXT NOT NULL,requested INTEGER NOT NULL DEFAULT 1,
        stamp TEXT,generation INTEGER NOT NULL DEFAULT 0,job_id TEXT NOT NULL DEFAULT '',
        claim_token TEXT,owner_pid INTEGER,owner_birth TEXT,
        next_scan INTEGER NOT NULL DEFAULT 0,total INTEGER NOT NULL DEFAULT 0,
        completed INTEGER NOT NULL DEFAULT 0,read_files INTEGER NOT NULL DEFAULT 0,
        analyzed_files INTEGER NOT NULL DEFAULT 0,skipped_files INTEGER NOT NULL DEFAULT 0,
        enumerated_files INTEGER,last_enumerated INTEGER,
        last_read INTEGER NOT NULL DEFAULT 0,last_analyzed INTEGER NOT NULL DEFAULT 0,
        last_skipped INTEGER NOT NULL DEFAULT 0,last_error TEXT,force_all INTEGER NOT NULL DEFAULT 0,
        request_seq INTEGER NOT NULL DEFAULT 1,consumed_seq INTEGER NOT NULL DEFAULT 0,
        request_epoch INTEGER NOT NULL DEFAULT 1);
      CREATE TABLE IF NOT EXISTS codebase_sessions(
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        session_id TEXT NOT NULL,active_until INTEGER NOT NULL,PRIMARY KEY(project_id,session_id)) WITHOUT ROWID;
      CREATE TABLE IF NOT EXISTS codebase_hints(
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        path TEXT NOT NULL,request_seq INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(project_id,path)) WITHOUT ROWID;
      CREATE TABLE IF NOT EXISTS codebase_file_cache(
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        path TEXT NOT NULL,version INTEGER NOT NULL,size INTEGER NOT NULL,modified TEXT NOT NULL,
        accepted INTEGER NOT NULL,hash TEXT NOT NULL,facts TEXT NOT NULL,
        PRIMARY KEY(project_id,path)) WITHOUT ROWID;
      CREATE TABLE IF NOT EXISTS codebase_work(
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        path TEXT NOT NULL,remove_file INTEGER NOT NULL,processed INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(project_id,path)) WITHOUT ROWID;
      CREATE INDEX IF NOT EXISTS codebase_work_pending ON codebase_work(project_id,processed,path);
      CREATE TABLE IF NOT EXISTS codebase_stage(
        project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        path TEXT NOT NULL,present INTEGER NOT NULL,accepted INTEGER NOT NULL,size INTEGER NOT NULL,
        modified TEXT NOT NULL,hash TEXT NOT NULL,facts TEXT NOT NULL,
        PRIMARY KEY(project_id,path)) WITHOUT ROWID;")?;
    for (table, column, declaration) in [
        ("codebase_jobs", "enumerated_files", "INTEGER"),
        ("codebase_jobs", "last_enumerated", "INTEGER"),
        ("codebase_jobs", "request_seq", "INTEGER NOT NULL DEFAULT 1"),
        (
            "codebase_jobs",
            "consumed_seq",
            "INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "codebase_jobs",
            "request_epoch",
            "INTEGER NOT NULL DEFAULT 1",
        ),
        (
            "codebase_hints",
            "request_seq",
            "INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !column_exists(conn, table, column)? {
            conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {declaration}"),
                [],
            )?;
        }
    }
    Ok(())
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let columns = conn
        .prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(columns.iter().any(|name| name == column))
}

pub(super) fn purge(conn: &Connection, scope: &Scope) -> Result<BTreeMap<String, i64>> {
    let mut counts = BTreeMap::new();
    for table in [
        "codebase_hints",
        "codebase_sessions",
        "codebase_work",
        "codebase_stage",
        "codebase_file_cache",
        "codebase_jobs",
    ] {
        if exists(conn, table)? {
            counts.insert(
                table.into(),
                conn.execute(
                    &format!("DELETE FROM {table} WHERE project_id=?"),
                    [scope.id()],
                )? as i64,
            );
        }
    }
    Ok(counts)
}

#[cfg(test)]
pub fn request(
    db: &Path,
    scope: &Scope,
    kind: &str,
    session_id: &str,
    hints: &[String],
    ticket: Option<&ClientTicket>,
) -> Result<bool> {
    let mut store = match ticket {
        Some(ticket) => CodebaseStore::for_client(db, ticket.clone())?,
        None => CodebaseStore::open(db)?,
    };
    request_on(
        &mut store.conn,
        &store.ticket,
        scope,
        kind,
        session_id,
        hints,
    )
}

pub fn request_on(
    conn: &mut Connection,
    ticket: &ClientTicket,
    scope: &Scope,
    kind: &str,
    session_id: &str,
    hints: &[String],
) -> Result<bool> {
    if !scope.root().join(".git").exists() {
        return Ok(false);
    }
    let (policy, _) = policy(scope)?;
    if !policy.enabled || (kind != "manual" && !automatic_enabled(scope)?) {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let requested = request_in_transaction(&tx, ticket, scope, kind, session_id, hints)?;
    tx.commit()?;
    Ok(requested)
}
pub(crate) fn request_in_transaction(
    conn: &Connection,
    ticket: &ClientTicket,
    scope: &Scope,
    kind: &str,
    session_id: &str,
    hints: &[String],
) -> Result<bool> {
    if !scope.root().join(".git").exists() {
        return Ok(false);
    }
    let (policy, _) = policy(scope)?;
    if !policy.enabled || (kind != "manual" && !automatic_enabled(scope)?) {
        return Ok(false);
    }
    if !ticket.in_connection(conn, scope, true)? {
        return Ok(false);
    }
    ensure(conn)?;
    conn.execute(
        "INSERT OR IGNORE INTO projects(id,root,scope_policy,created_at) VALUES(?,?,?,unixepoch())",
        params![scope.id(), scope.root().to_string_lossy(), scope.policy()],
    )?;
    let epoch: i64 = conn
        .query_row(
            "SELECT generation FROM lifecycle_projects WHERE project_id=?",
            [scope.id()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(1);
    let fresh = if !matches!(kind, "manual" | "SessionStart")
        && hints.is_empty()
        && automatic_ready(conn, scope)?
    {
        let current = stamp_on(conn, scope, &AtomicBool::new(false))?;
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM codebase_state WHERE project_id=? AND branch IS ? AND branch_generation=? AND head IS ? AND policy_hash=?)",
            params![scope.id(), current.branch, current.branch_generation, current.head, current.policy_hash],
            |row| row.get::<_,bool>(0),
        )?
    } else {
        false
    };
    if !fresh {
        conn.execute("INSERT INTO codebase_jobs(project_id,root,phase,request_epoch) VALUES(?,?,'queued',?) ON CONFLICT(project_id) DO UPDATE SET requested=1,request_seq=request_seq+1,request_epoch=excluded.request_epoch,phase=CASE WHEN phase IN('ready','error','paused') THEN 'queued' ELSE phase END,last_error=NULL", params![scope.id(),scope.root().to_string_lossy(),epoch])?;
    }
    let sequence: i64 = conn.query_row(
        "SELECT request_seq FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    if !session_id.is_empty()
        && session_id.len() <= 160
        && !session_id.chars().any(char::is_control)
    {
        if kind == "SessionEnd" {
            conn.execute(
                "DELETE FROM codebase_sessions WHERE project_id=? AND session_id=?",
                params![scope.id(), session_id],
            )?;
        } else if kind != "manual" {
            conn.execute("INSERT INTO codebase_sessions VALUES(?,?,?) ON CONFLICT(project_id,session_id) DO UPDATE SET active_until=excluded.active_until", params![scope.id(),session_id,now()+ACTIVE_MS])?;
        }
    }
    for hint in hints.iter().take(16) {
        let path = hint.replace('\\', "/");
        let path = if Path::new(&path).is_absolute() {
            match Path::new(&path).strip_prefix(scope.root()) {
                Ok(value) => value.to_string_lossy().replace('\\', "/"),
                Err(_) => continue,
            }
        } else {
            path
        };
        let path = path.strip_prefix("./").unwrap_or(&path);
        if allowed_path(path, &policy) {
            conn.execute(
                "INSERT INTO codebase_hints(project_id,path,request_seq) VALUES(?,?,?) ON CONFLICT(project_id,path) DO UPDATE SET request_seq=max(request_seq,excluded.request_seq)",
                params![scope.id(), path,sequence],
            )?;
        }
    }
    Ok(!fresh)
}

#[cfg(test)]
pub fn pending(db: &Path) -> Result<bool> {
    let conn = MemoryStore::open(db)?.into_connection();
    pending_on(&conn)
}

pub fn pending_on(conn: &Connection) -> Result<bool> {
    if !exists(conn, "codebase_jobs")? {
        return Ok(false);
    }
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_jobs j WHERE j.phase IN('queued','planning','scanning','graph','publishing') OR j.requested=1 OR (j.next_scan<=?1 AND EXISTS(SELECT 1 FROM codebase_sessions s WHERE s.project_id=j.project_id AND s.active_until>?1)))", [now()], |row|row.get(0))?)
}

#[derive(Default)]
struct Work {
    project: String,
    job_id: String,
    token: String,
    graphs: VecDeque<codebase_graph::Graph>,
}

pub struct CodebaseRuntime {
    store: CodebaseStore,
    work: Work,
    schema_checked: bool,
}

impl CodebaseRuntime {
    pub fn new(db: &Path) -> Result<Self> {
        Ok(Self {
            store: CodebaseStore::open(db)?,
            work: Work::default(),
            schema_checked: false,
        })
    }
    pub fn cancellation(&self) -> Arc<AtomicBool> {
        self.store.cancelled.clone()
    }
    pub fn close(&mut self) -> Result<()> {
        self.store.cancelled.store(true, Ordering::SeqCst);
        release(&mut self.store.conn, &mut self.work)
    }
    pub fn tick(&mut self, worker_token: &str) -> Result<bool> {
        if self.store.cancelled.load(Ordering::SeqCst)
            || !lifecycle::worker_allowed(&self.store.db, Some(worker_token))?
        {
            return Ok(false);
        }
        if !exists(&self.store.conn, "codebase_jobs")? {
            return Ok(false);
        }
        if !self.schema_checked {
            ensure(&self.store.conn)?;
            self.schema_checked = true;
        }
        let selected: Option<(String,String,i64)> = self.store.conn.query_row("SELECT j.project_id,j.root,j.request_seq FROM codebase_jobs j WHERE j.phase IN('queued','planning','scanning','graph','publishing') OR j.requested=1 OR (j.next_scan<=?1 AND EXISTS(SELECT 1 FROM codebase_sessions s WHERE s.project_id=j.project_id AND s.active_until>?1)) ORDER BY CASE WHEN j.project_id=?2 AND j.phase IN('planning','scanning','graph','publishing') THEN 0 ELSE 1 END,j.next_scan,j.project_id LIMIT 1",params![now(),self.work.project],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
        let Some((id, root, sequence)) = selected else {
            return Ok(false);
        };
        let scope = match Scope::resolve(Path::new(&root)) {
            Ok(scope) => scope,
            Err(_) => {
                pause_unavailable(
                    &mut self.store,
                    &id,
                    &mut self.work,
                    sequence,
                    "Code project is unavailable.",
                    None,
                )?;
                return Ok(false);
            }
        };
        if scope.id() != id {
            pause_unavailable(
                &mut self.store,
                &id,
                &mut self.work,
                sequence,
                "Code project identity changed.",
                None,
            )?;
            return Ok(false);
        }
        self.accept_fresh_request(&scope, worker_token)?;
        match step(&mut self.store, &scope, Some(worker_token), &mut self.work) {
            Ok(_) => Ok(true),
            Err(MemoryError::Busy) => Ok(false),
            Err(MemoryError::Conflict) => {
                let retry = automatic_enabled(&scope).unwrap_or(false);
                release_failed_work(
                    &mut self.store,
                    Some(&scope),
                    &mut self.work,
                    sequence,
                    retry,
                    "Code indexing is disabled or its policy is invalid.",
                )?;
                Ok(false)
            }
            Err(error) => {
                release_failed_work(
                    &mut self.store,
                    Some(&scope),
                    &mut self.work,
                    sequence,
                    false,
                    "Code reconciliation failed; later activity can retry.",
                )?;
                match error {
                    MemoryError::Storage => Err(error),
                    _ => Ok(false),
                }
            }
        }
    }

    fn accept_fresh_request(&mut self, scope: &Scope, worker_token: &str) -> Result<()> {
        if !self.work.token.is_empty()
            || self
                .store
                .ticket
                .in_connection(&self.store.conn, scope, false)
                .is_ok()
        {
            return Ok(());
        }
        if !new_request_in_current_epoch(&self.store.conn, scope)? {
            return Ok(());
        }
        if self.store.cancelled.load(Ordering::SeqCst)
            || !lifecycle::worker_allowed(&self.store.db, Some(worker_token))?
        {
            return Err(MemoryError::Conflict);
        }
        // No old claim survives: only a newly admitted job may obtain a fresh service instance.
        let mut fresh = CodebaseStore::open(&self.store.db)?;
        let tx = fresh.conn.transaction()?;
        if !fresh.ticket.in_connection(&tx, scope, true)?
            || !new_request_in_current_epoch(&tx, scope)?
        {
            return Err(MemoryError::Conflict);
        }
        tx.commit()?;
        if !lifecycle::worker_allowed(&self.store.db, Some(worker_token))? {
            return Err(MemoryError::Conflict);
        }
        fresh.cancelled = self.store.cancelled.clone();
        self.store = fresh;
        Ok(())
    }
}

fn new_request_in_current_epoch(conn: &Connection, scope: &Scope) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_jobs j LEFT JOIN lifecycle_projects p ON p.project_id=j.project_id WHERE j.project_id=? AND j.phase='queued' AND j.claim_token IS NULL AND j.job_id='' AND j.stamp IS NULL AND j.request_seq>j.consumed_seq AND j.request_epoch=coalesce(p.generation,1) AND coalesce(p.blocked,0)=0)",[scope.id()],|row|row.get(0))?)
}

impl Drop for CodebaseRuntime {
    fn drop(&mut self) {
        // The worker checks close before a same-PID handoff. Drop is only the
        // best-effort fallback for a process exiting through an error or panic.
        let _ = self.close();
    }
}

pub(super) fn index(store: &mut CodebaseStore, scope: &Scope) -> Result<Value> {
    if !request_on(&mut store.conn, &store.ticket, scope, "manual", "", &[])? {
        return Err(MemoryError::InvalidInput(
            "Code indexing is disabled or Git is unavailable.",
        ));
    }
    let mut work = Work::default();
    let outcome = loop {
        match step(store, scope, None, &mut work) {
            Ok(true) => {
                let mut result = CodebaseStore::state(&store.conn, &store.ticket, scope)?;
                result["analyzed_files"] = result["last_index_analyzed_files"].clone();
                result["read_files"] = result["last_index_read_files"].clone();
                result["enumerated_files"] = result["last_index_enumerated_files"].clone();
                result["skipped_files"] = result["last_index_skipped_files"].clone();
                break Ok(result);
            }
            Ok(false) => {}
            Err(MemoryError::Busy) => thread::sleep(Duration::from_millis(10)),
            Err(error) => break Err(error),
        }
    };
    // This entry point is CLI-owned. On release timeout the error exits that
    // owner process, making its retained PID/birth claim safely reclaimable.
    let release_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match release(&mut store.conn, &mut work) {
            Err(MemoryError::Busy)
                if !store.cancelled.load(Ordering::SeqCst) && Instant::now() < release_deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            result => {
                result?;
                break;
            }
        }
    }
    outcome
}

fn release_rows(conn: &Connection, work: &Work) -> Result<()> {
    if !work.token.is_empty() {
        conn.execute("UPDATE codebase_jobs SET claim_token=NULL,owner_pid=NULL,owner_birth=NULL WHERE project_id=? AND job_id=? AND claim_token=?",params![work.project,work.job_id,work.token])?;
        conn.execute(
            "DELETE FROM lifecycle_jobs WHERE project_id=? AND job_id=? AND claim_token=?",
            params![work.project, work.job_id, work.token],
        )?;
    }
    Ok(())
}

fn release(conn: &mut Connection, work: &mut Work) -> Result<()> {
    if work.token.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    release_rows(&tx, work)?;
    tx.commit()?;
    *work = Work::default();
    Ok(())
}

fn release_failed_work(
    store: &mut CodebaseStore,
    scope: Option<&Scope>,
    work: &mut Work,
    sequence: i64,
    retry: bool,
    message: &str,
) -> Result<()> {
    if !retry
        && let Some(scope) = scope
        && (work.token.is_empty() || work.project != scope.id())
    {
        return pause_unavailable(store, scope.id(), work, sequence, message, Some(scope));
    }
    if work.token.is_empty() {
        return Ok(());
    }
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let latest: Option<i64> = tx.query_row("SELECT request_seq FROM codebase_jobs WHERE project_id=? AND job_id=? AND claim_token=?",params![work.project,work.job_id,work.token],|row|row.get(0)).optional()?;
    if latest.is_some()
        && scope.is_none_or(|scope| {
            work.project == scope.id()
                && store.ticket.in_connection(&tx, scope, false).ok() == Some(true)
        })
    {
        if retry || latest.is_some_and(|latest| latest > sequence) {
            tx.execute("UPDATE codebase_jobs SET phase='queued',requested=1 WHERE project_id=? AND job_id=? AND claim_token=?",params![work.project,work.job_id,work.token])?;
        } else {
            tx.execute("UPDATE codebase_jobs SET phase='paused',requested=0,last_error=? WHERE project_id=? AND job_id=? AND claim_token=?",params![message,work.project,work.job_id,work.token])?;
            tx.execute(
                "DELETE FROM codebase_sessions WHERE project_id=?",
                [work.project.as_str()],
            )?;
        }
    }
    release_rows(&tx, work)?;
    tx.commit()?;
    *work = Work::default();
    Ok(())
}

fn pause_unavailable(
    store: &mut CodebaseStore,
    project: &str,
    work: &mut Work,
    sequence: i64,
    message: &str,
    scope: Option<&Scope>,
) -> Result<()> {
    if work.project == project && !work.token.is_empty() {
        return release_failed_work(store, scope, work, sequence, false, message);
    }
    release(&mut store.conn, work)?;
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if scope.is_some_and(|scope| store.ticket.in_connection(&tx, scope, false).ok() != Some(true)) {
        return Ok(());
    }
    let latest: Option<i64> = tx
        .query_row(
            "SELECT request_seq FROM codebase_jobs WHERE project_id=? AND claim_token IS NULL",
            [project],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(latest) = latest {
        if latest > sequence {
            tx.execute("UPDATE codebase_jobs SET phase='queued',requested=1 WHERE project_id=? AND claim_token IS NULL",[project])?;
        } else {
            tx.execute("UPDATE codebase_jobs SET phase='paused',requested=0,last_error=? WHERE project_id=? AND claim_token IS NULL",params![message,project])?;
            tx.execute(
                "DELETE FROM codebase_sessions WHERE project_id=?",
                [project],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn check(
    store: &CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &Work,
) -> Result<()> {
    if store.cancelled.load(Ordering::SeqCst)
        || worker_token.is_some_and(|token| {
            !lifecycle::worker_allowed(&store.db, Some(token)).unwrap_or(false)
        })
    {
        return Err(MemoryError::Conflict);
    }
    if worker_token.is_some() && !automatic_enabled(scope)? {
        return Err(MemoryError::Conflict);
    }
    if !store.ticket.in_connection(&store.conn, scope, true)? {
        return Err(MemoryError::Conflict);
    }
    if !work.token.is_empty() {
        lifecycle::guard_job(&store.conn, scope, &work.job_id, &work.token)?;
        let claimed: bool=store.conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_jobs WHERE project_id=? AND job_id=? AND claim_token=?)",params![scope.id(),work.job_id,work.token],|row|row.get(0))?;
        if !claimed {
            return Err(MemoryError::Conflict);
        }
    }
    Ok(())
}

fn claim(store: &mut CodebaseStore, scope: &Scope, work: &mut Work) -> Result<()> {
    if work.project == scope.id() && !work.token.is_empty() {
        return Ok(());
    }
    release(&mut store.conn, work)?;
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !store.ticket.in_connection(&tx, scope, true)? {
        return Err(MemoryError::Conflict);
    }
    let (job_id, owner, token): (String, Option<(u32, String)>, Option<String>) = tx.query_row(
        "SELECT job_id,owner_pid,owner_birth,claim_token FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| {
            let pid: Option<u32> = row.get(1)?;
            let birth: Option<String> = row.get(2)?;
            Ok((row.get(0)?, pid.zip(birth), row.get(3)?))
        },
    )?;
    if token.is_some()
        && owner.is_some_and(|(pid, birth)| {
            worker::process_birth(pid).is_some_and(|actual| actual.to_string() == birth)
        })
    {
        return Err(MemoryError::Busy);
    }
    // Reclaiming a dead owner also retires its exact lifecycle binding. The
    // registry is keyed by claim token, so binding the successor cannot replace
    // this row implicitly, and releasing the successor would otherwise leak it.
    if let Some(previous) = token.as_deref() {
        tx.execute(
            "DELETE FROM lifecycle_jobs WHERE project_id=? AND job_id=? AND claim_token=?",
            params![scope.id(), job_id, previous],
        )?;
    }
    let token: String = tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
    let job_id = if job_id.is_empty() {
        format!("code_{token}")
    } else {
        job_id
    };
    let pid = std::process::id();
    let birth = worker::process_birth(pid)
        .ok_or(MemoryError::Storage)?
        .to_string();
    tx.execute("UPDATE codebase_jobs SET job_id=?,claim_token=?,owner_pid=?,owner_birth=? WHERE project_id=?",params![job_id,token,pid,birth,scope.id()])?;
    lifecycle::bind_job(&tx, scope, &job_id, &token)?;
    tx.commit()?;
    *work = Work {
        project: scope.id().into(),
        job_id,
        token,
        graphs: VecDeque::new(),
    };
    Ok(())
}

fn current_stamp(store: &CodebaseStore, scope: &Scope) -> Result<Stamp> {
    stamp_on(&store.conn, scope, &store.cancelled)
}

pub(super) fn stamp_on(conn: &Connection, scope: &Scope, cancelled: &AtomicBool) -> Result<Stamp> {
    if cancelled.load(Ordering::SeqCst) {
        return Err(MemoryError::Conflict);
    }
    let (policy, hash) = policy(scope)?;
    if !policy.enabled {
        return Err(MemoryError::Conflict);
    }
    let (branch, head) = branches::tree_head(scope)?;
    if Scope::resolve(scope.root())?.id() != scope.id() {
        return Err(MemoryError::ScopeUnavailable);
    }
    Ok(Stamp {
        branch_generation: branches::generation(conn, scope.id(), branch.as_deref())?,
        branch,
        head,
        policy_hash: hash,
    })
}

fn job_stamp(conn: &Connection, scope: &Scope) -> Result<Option<Stamp>> {
    let raw: Option<String> = conn.query_row(
        "SELECT stamp FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(|_| MemoryError::Storage))
        .transpose()
}

fn step(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &mut Work,
) -> Result<bool> {
    check(store, scope, worker_token, &Work::default())?;
    claim(store, scope, work)?;
    check(store, scope, worker_token, work)?;
    let phase: String = store.conn.query_row(
        "SELECT phase FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    let current = current_stamp(store, scope)?;
    if phase == "queued"
        || phase == "ready"
        || phase == "error"
        || phase == "paused"
        || phase == "planning"
        || job_stamp(&store.conn, scope)?.as_ref() != Some(&current)
    {
        plan(store, scope, worker_token, work, current)?;
        return Ok(false);
    }
    if phase == "scanning" {
        scan_batch(store, scope, worker_token, work)?;
        return Ok(false);
    }
    if phase == "publishing" {
        let generation = store.conn.query_row(
            "SELECT generation FROM codebase_jobs WHERE project_id=?",
            [scope.id()],
            |row| row.get::<_, i64>(0),
        )?;
        if codebase_context::rebuild_pending(&store.conn, scope, &work.job_id, generation)? {
            return rebuild_context_batch(store, scope, worker_token, work, generation);
        }
    }
    if phase == "graph" || (phase == "publishing" && work.graphs.is_empty()) {
        build_graph(store, scope, worker_token, work)?;
        let phase: String = store.conn.query_row(
            "SELECT phase FROM codebase_jobs WHERE project_id=?",
            [scope.id()],
            |row| row.get(0),
        )?;
        return Ok(phase == "ready");
    }
    if phase == "publishing" {
        if let Some(graph) = work.graphs.front() {
            publish_batch(store, scope, worker_token, work, graph)?;
            work.graphs.pop_front();
            pause_after_batch(store, scope, worker_token, work)?;
        }
        if work.graphs.is_empty() {
            finish(store, scope, worker_token, work)?;
            let phase: String = store.conn.query_row(
                "SELECT phase FROM codebase_jobs WHERE project_id=?",
                [scope.id()],
                |row| row.get(0),
            )?;
            return Ok(phase == "ready");
        }
    }
    Ok(false)
}

fn plan(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &mut Work,
    before: Stamp,
) -> Result<()> {
    let sequence: i64 = store.conn.query_row(
        "SELECT request_seq FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    plan_sequence(store, scope, worker_token, work, before, sequence)
}

fn plan_sequence(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &mut Work,
    before: Stamp,
    sequence: i64,
) -> Result<()> {
    branches::bind(&store.conn, scope)?;
    let (policy, _) = policy(scope)?;
    let listed = git_cancellable(
        scope,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
        false,
        Some(&store.cancelled),
    )?;
    let enumerated = listed
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .count() as i64;
    let staged = git_cancellable(
        scope,
        &["ls-files", "--stage", "-z"],
        false,
        Some(&store.cancelled),
    )?;
    let status = git_cancellable(
        scope,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        false,
        Some(&store.cancelled),
    )?;
    let mut dirty = BTreeSet::new();
    let mut entries = status
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty());
    while let Some(entry) = entries.next() {
        if entry.len() < 3 {
            continue;
        }
        if let Ok(path) = std::str::from_utf8(&entry[3..])
            && allowed_path(path, &policy)
        {
            dirty.insert(path.to_owned());
        }
        if entry[..2].iter().any(|byte| matches!(byte, b'R' | b'C'))
            && let Some(old) = entries.next()
            && let Ok(path) = std::str::from_utf8(old)
            && allowed_path(path, &policy)
        {
            dirty.insert(path.to_owned());
        }
    }
    let mut links = BTreeSet::new();
    for entry in staged.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
        if (entry.starts_with(b"120000 ") || entry.starts_with(b"160000 "))
            && let Some(tab) = entry.iter().position(|b| *b == b'\t')
            && let Ok(path) = std::str::from_utf8(&entry[tab + 1..])
        {
            links.insert(path.to_owned());
        }
    }
    let mut paths = BTreeMap::new();
    let mut skipped = 0i64;
    for (count, raw) in listed
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .enumerate()
    {
        if count % 512 == 0 {
            check(store, scope, worker_token, work)?;
        }
        if store.cancelled.load(Ordering::SeqCst) {
            return Err(MemoryError::Conflict);
        }
        let Ok(path) = std::str::from_utf8(raw) else {
            skipped += 1;
            continue;
        };
        if !allowed_path(path, &policy)
            || links
                .iter()
                .any(|link| path == link || path.starts_with(&format!("{link}/")))
        {
            skipped += 1;
            continue;
        }
        paths.insert(path.to_owned(), false);
    }
    let old = store
        .conn
        .prepare("SELECT path FROM codebase_file_cache WHERE project_id=?")?
        .query_map([scope.id()], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let cached_paths = old.len();
    for path in old {
        paths.entry(path).or_insert(true);
    }
    let old_generation: i64 = store
        .conn
        .query_row(
            "SELECT generation FROM codebase_state WHERE project_id=?",
            [scope.id()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let old_state: Option<Stamp>=store.conn.query_row("SELECT branch,branch_generation,head,policy_hash FROM codebase_state WHERE project_id=?",[scope.id()],|row|Ok(Stamp{branch:row.get(0)?,branch_generation:row.get(1)?,head:row.get(2)?,policy_hash:row.get(3)?})).optional()?;
    let graph_ok=exists(&store.conn,"codebase_graph_state")? && store.conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_graph_state WHERE project_id=? AND generation=? AND version=? AND truncated=0)",params![scope.id(),old_generation,codebase_graph::GRAPH_VERSION],|row|row.get::<_,bool>(0))?;
    // Lexical indexes are derived from published database metadata. A missing
    // or older lexical cache must not invalidate otherwise reusable Rust facts.
    let force = old_state.as_ref().is_none_or(|old| {
        old.branch != before.branch
            || old.branch_generation != before.branch_generation
            || old.policy_hash != before.policy_hash
    }) || !graph_ok;
    // Verify routine scans before retiring the only published snapshot.
    let unchanged = if let Some(token) = worker_token
        && !force
        && old_state.as_ref() == Some(&before)
        && cached_paths == paths.len()
        && !paths.values().any(|removed| *removed)
        && codebase_context::compatible(&store.conn, scope, old_generation)?
        && !store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM codebase_hints WHERE project_id=?)",
            [scope.id()],
            |row| row.get::<_, bool>(0),
        )? {
        unchanged_scan(store, scope, token, work, &dirty)?
    } else {
        None
    };
    let generation = if unchanged.is_some() {
        old_generation
    } else {
        old_generation.checked_add(1).ok_or(MemoryError::Conflict)?
    };
    let encoded = serde_json::to_string(&before).map_err(|_| MemoryError::Storage)?;
    check(store, scope, worker_token, work)?;
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !store.ticket.in_connection(&tx, scope, true)? {
        return Err(MemoryError::Conflict);
    }
    lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
    tx.execute("UPDATE codebase_jobs SET phase='planning',requested=CASE WHEN request_seq>? THEN 1 ELSE 0 END,consumed_seq=?,stamp=?,generation=?,total=?,enumerated_files=?,completed=0,read_files=0,analyzed_files=0,skipped_files=?,last_error=NULL,force_all=? WHERE project_id=? AND claim_token=?",params![sequence,sequence,encoded,generation,paths.len() as i64,enumerated,skipped,force,scope.id(),work.token])?;
    if let Some((reads, rejected)) = unchanged {
        tx.execute(
            "UPDATE codebase_jobs SET completed=total,read_files=?,skipped_files=skipped_files+? WHERE project_id=?",
            params![reads, rejected, scope.id()],
        )?;
        tx.execute(
            "UPDATE codebase_state SET analyzed_files=0,indexed_at=unixepoch() WHERE project_id=?",
            [scope.id()],
        )?;
        remove_expired_sessions(&tx, scope)?;
        return commit_ready(tx, scope, worker_token, work, &before, &store.cancelled);
    }
    tx.execute("INSERT INTO codebase_state VALUES(?,?,?,?,?,?,?,?,unixepoch()) ON CONFLICT(project_id) DO UPDATE SET generation=excluded.generation,branch=excluded.branch,branch_generation=excluded.branch_generation,head=excluded.head,policy_hash=excluded.policy_hash",params![scope.id(),generation,before.branch,before.branch_generation,before.head,format!("updating:{}",work.job_id),0,0])?;
    if stamp_on(&tx, scope, &store.cancelled)? != before
        || (worker_token.is_some() && !automatic_enabled(scope)?)
    {
        return Err(MemoryError::Conflict);
    }
    tx.commit()?;
    cleanup_job_rows(store, scope, worker_token, work, &before, false)?;
    for chunk in paths.into_iter().collect::<Vec<_>>().chunks(512) {
        check(store, scope, worker_token, work)?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
        {
            let mut insert =
                tx.prepare("INSERT INTO codebase_work(project_id,path,remove_file) VALUES(?,?,?)")?;
            for (path, remove) in chunk {
                insert.execute(params![scope.id(), path, remove])?;
                if dirty.contains(path) {
                    tx.execute("INSERT INTO codebase_hints(project_id,path,request_seq) VALUES(?,?,?) ON CONFLICT(project_id,path) DO UPDATE SET request_seq=max(request_seq,excluded.request_seq)",params![scope.id(),path,sequence])?;
                }
            }
        }
        tx.commit()?;
    }
    if current_stamp(store, scope)? != before {
        return Err(MemoryError::Conflict);
    }
    store.conn.execute(
        "UPDATE codebase_jobs SET phase='scanning' WHERE project_id=? AND claim_token=?",
        params![scope.id(), work.token],
    )?;
    work.graphs.clear();
    Ok(())
}

fn unchanged_scan(
    store: &CodebaseStore,
    scope: &Scope,
    token: &str,
    work: &Work,
    dirty: &BTreeSet<String>,
) -> Result<Option<(i64, i64)>> {
    let mut statement = store.conn.prepare(
        "SELECT path,version,size,modified,accepted,hash FROM codebase_file_cache WHERE project_id=?",
    )?;
    let mut rows = statement.query([scope.id()])?;
    let (mut count, mut reads, mut rejected) = (0, 0, 0);
    while let Some(row) = rows.next()? {
        if count % BATCH == 0 {
            check(store, scope, Some(token), work)?;
        }
        count += 1;
        let path: String = row.get(0)?;
        let Some(full) = regular_path(scope, &path) else {
            return Ok(None);
        };
        let saved = (row.get::<_, i64>(2)?, row.get::<_, String>(3)?);
        if row.get::<_, i64>(1)? != CACHE_VERSION || metadata(&full).as_ref() != Some(&saved) {
            return Ok(None);
        }
        let accepted: bool = row.get(4)?;
        if !accepted {
            rejected += 1;
        }
        if dirty.contains(&path) {
            reads += 1;
            let hash: String = row.get(5)?;
            let matches = match read_file(&full) {
                Some(bytes) => blake3::hash(&bytes).to_hex().as_str() == hash,
                None => !accepted && hash.is_empty(),
            };
            if !matches || metadata(&full).as_ref() != Some(&saved) {
                return Ok(None);
            }
        }
    }
    Ok(Some((reads, rejected)))
}

#[derive(Clone)]
struct Cached {
    size: i64,
    modified: String,
    accepted: bool,
    hash: String,
    facts: String,
}

fn metadata(path: &Path) -> Option<(i64, String)> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos()
        .to_string();
    Some((i64::try_from(metadata.len()).ok()?, modified))
}
pub(super) fn indexed_path_current(
    conn: &Connection,
    scope: &Scope,
    path: &str,
    full: &Path,
) -> Result<bool> {
    let saved: Option<(i64, String)> = conn.query_row(
        "SELECT size,modified FROM codebase_file_cache WHERE project_id=? AND path=? AND accepted=1 AND version=?",
        params![scope.id(), path, CACHE_VERSION],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    Ok(saved.is_some() && saved == metadata(full))
}
pub(super) fn automatic_ready(conn: &Connection, scope: &Scope) -> Result<bool> {
    for table in [
        "codebase_jobs",
        "codebase_context_state",
        "codebase_graph_state",
        "codebase_fts",
        "codebase_file_cache",
    ] {
        if !exists(conn, table)? {
            return Ok(false);
        }
    }
    let generation = conn
        .query_row(
            "SELECT s.generation FROM codebase_state s
         JOIN codebase_jobs j ON j.project_id=s.project_id AND j.generation=s.generation
         JOIN codebase_context_state c ON c.project_id=s.project_id AND c.generation=s.generation
         JOIN codebase_graph_state g ON g.project_id=s.project_id AND g.generation=s.generation
         WHERE s.project_id=?1 AND j.phase='ready' AND j.requested=0
         AND j.request_seq<=j.consumed_seq AND j.completed>=j.total AND j.next_scan>?2
          AND c.truncated=0 AND g.truncated=0 AND g.version=?3",
            params![scope.id(), now(), codebase_graph::GRAPH_VERSION],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    match generation {
        Some(generation) => codebase_context::compatible(conn, scope, generation),
        None => Ok(false),
    }
}

fn empty_facts() -> codebase_rust::ParseOutput {
    codebase_rust::ParseOutput::default()
}

fn sanitize(mut facts: codebase_rust::ParseOutput) -> codebase_rust::ParseOutput {
    for symbol in &mut facts.symbols {
        if redact_visible(&symbol.name).1 || redact_visible(&symbol.qualified_name).1 {
            symbol.name.clear();
            symbol.qualified_name.clear();
        }
        symbol.signature = redact_visible(&symbol.signature).0;
    }
    for module in &mut facts.modules {
        if redact_visible(&module.name).1 || module.scope.iter().any(|part| redact_visible(part).1)
        {
            module.name.clear();
            module.scope.clear();
        }
        if module
            .path
            .as_ref()
            .is_some_and(|path| redact_visible(path).1)
        {
            module.path = Some(String::new());
        }
    }
    for import in &mut facts.imports {
        if import
            .path
            .iter()
            .chain(import.scope.iter())
            .any(|part| redact_visible(part).1)
            || import
                .alias
                .as_ref()
                .is_some_and(|part| redact_visible(part).1)
        {
            import.path.clear();
            import.scope.clear();
            import.alias = None;
        }
    }
    for reference in &mut facts.references {
        if reference
            .path
            .iter()
            .chain(reference.scope.iter())
            .any(|part| redact_visible(part).1)
        {
            reference.path.clear();
            reference.scope.clear();
        }
    }
    facts
}

fn scan_batch(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &Work,
) -> Result<()> {
    let rows=store.conn.prepare("SELECT path,remove_file FROM codebase_work WHERE project_id=? AND processed=0 ORDER BY path LIMIT ?")?.query_map(params![scope.id(),BATCH as i64],|row|Ok((row.get::<_,String>(0)?,row.get::<_,bool>(1)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
    if rows.is_empty() {
        store.conn.execute(
            "UPDATE codebase_jobs SET phase='graph' WHERE project_id=?",
            [scope.id()],
        )?;
        return Ok(());
    }
    let before = job_stamp(&store.conn, scope)?.ok_or(MemoryError::Storage)?;
    let (policy, _) = policy(scope)?;
    let mut staged = Vec::new();
    let mut metadata_updates = Vec::new();
    let mut reads = 0i64;
    let mut analyzed = 0i64;
    let mut skipped = 0i64;
    check(store, scope, worker_token, work)?;
    for (path, remove) in &rows {
        if store.cancelled.load(Ordering::SeqCst) {
            return Err(MemoryError::Conflict);
        }
        let old: Option<Cached>=store.conn.query_row("SELECT size,modified,accepted,hash,facts FROM codebase_file_cache WHERE project_id=? AND path=? AND version=?",params![scope.id(),path,CACHE_VERSION],|row|Ok(Cached{size:row.get(0)?,modified:row.get(1)?,accepted:row.get(2)?,hash:row.get(3)?,facts:row.get(4)?})).optional()?;
        if *remove || !allowed_path(path, &policy) {
            staged.push((
                path.clone(),
                false,
                Cached {
                    size: 0,
                    modified: String::new(),
                    accepted: false,
                    hash: String::new(),
                    facts: serde_json::to_string(&empty_facts()).unwrap(),
                },
            ));
            continue;
        }
        let Some(full) = regular_path(scope, path) else {
            skipped += 1;
            staged.push((
                path.clone(),
                false,
                Cached {
                    size: 0,
                    modified: String::new(),
                    accepted: false,
                    hash: String::new(),
                    facts: serde_json::to_string(&empty_facts()).unwrap(),
                },
            ));
            continue;
        };
        let Some((size, modified)) = metadata(&full) else {
            return Err(MemoryError::Busy);
        };
        let dirty: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM codebase_hints WHERE project_id=? AND path=?)",
            params![scope.id(), path],
            |row| row.get(0),
        )?;
        if !dirty
            && old
                .as_ref()
                .is_some_and(|old| old.size == size && old.modified == modified)
        {
            if old.as_ref().is_some_and(|old| !old.accepted) {
                skipped += 1;
            }
            continue;
        }
        reads += 1;
        let bytes = read_file(&full);
        if metadata(&full).as_ref() != Some(&(size, modified.clone())) {
            return Err(MemoryError::Busy);
        }
        let Some(bytes) = bytes else {
            skipped += 1;
            if old.as_ref().is_some_and(|old| !old.accepted) {
                metadata_updates.push((path.clone(), size, modified));
                continue;
            }
            staged.push((
                path.clone(),
                true,
                Cached {
                    size,
                    modified,
                    accepted: false,
                    hash: String::new(),
                    facts: serde_json::to_string(&empty_facts()).unwrap(),
                },
            ));
            continue;
        };
        let hash = blake3::hash(&bytes).to_hex().to_string();
        if let Some(old) = old.as_ref().filter(|old| old.hash == hash) {
            if !old.accepted {
                skipped += 1;
            }
            metadata_updates.push((path.clone(), size, modified));
            continue;
        }
        let Ok(source) = std::str::from_utf8(&bytes) else {
            skipped += 1;
            staged.push((
                path.clone(),
                true,
                Cached {
                    size,
                    modified,
                    accepted: false,
                    hash,
                    facts: serde_json::to_string(&empty_facts()).unwrap(),
                },
            ));
            continue;
        };
        let facts = if codebase_syntax::supported(path) {
            analyzed += 1;
            sanitize(codebase_syntax::parse(path, source))
        } else {
            empty_facts()
        };
        staged.push((
            path.clone(),
            true,
            Cached {
                size,
                modified,
                accepted: true,
                hash,
                facts: serde_json::to_string(&facts).map_err(|_| MemoryError::Storage)?,
            },
        ));
    }
    check(store, scope, worker_token, work)?;
    if current_stamp(store, scope)? != before {
        return Err(MemoryError::Conflict);
    }
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
    guard_publication(&tx, scope, work)?;
    for (path, size, modified) in metadata_updates {
        tx.execute(
            "UPDATE codebase_file_cache SET size=?,modified=? WHERE project_id=? AND path=?",
            params![size, modified, scope.id(), path],
        )?;
    }
    {
        let mut insert=tx.prepare("INSERT INTO codebase_stage VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(project_id,path) DO UPDATE SET present=excluded.present,accepted=excluded.accepted,size=excluded.size,modified=excluded.modified,hash=excluded.hash,facts=excluded.facts")?;
        for (path, present, cached) in staged {
            insert.execute(params![
                scope.id(),
                path,
                present,
                cached.accepted,
                cached.size,
                cached.modified,
                cached.hash,
                cached.facts
            ])?;
        }
    }
    {
        let mut remove = tx.prepare("DELETE FROM codebase_work WHERE project_id=? AND path=?")?;
        let mut remove_hint = tx.prepare("DELETE FROM codebase_hints WHERE project_id=?1 AND path=?2 AND request_seq<=(SELECT consumed_seq FROM codebase_jobs WHERE project_id=?1)")?;
        for (path, _) in &rows {
            remove.execute(params![scope.id(), path])?;
            remove_hint.execute(params![scope.id(), path])?;
        }
    }
    tx.execute("UPDATE codebase_jobs SET completed=completed+?,read_files=read_files+?,analyzed_files=analyzed_files+?,skipped_files=skipped_files+? WHERE project_id=? AND claim_token=?",params![rows.len() as i64,reads,analyzed,skipped,scope.id(),work.token])?;
    if stamp_on(&tx, scope, &store.cancelled)? != before
        || (worker_token.is_some() && !automatic_enabled(scope)?)
    {
        return Err(MemoryError::Conflict);
    }
    tx.commit()?;
    Ok(())
}

fn decode(path: String, hash: String, raw: String) -> Result<IndexedFile> {
    let facts: codebase_rust::ParseOutput =
        serde_json::from_str(&raw).map_err(|_| MemoryError::Storage)?;
    Ok(IndexedFile {
        path,
        hash,
        symbols: facts.symbols,
        modules: facts.modules,
        imports: facts.imports,
        references: facts.references,
        diagnostic: facts.diagnostic,
    })
}

fn current_files(conn: &Connection, scope: &Scope) -> Result<Vec<IndexedFile>> {
    let rows=conn.prepare("SELECT c.path,c.hash,c.facts FROM codebase_file_cache c WHERE c.project_id=?1 AND c.accepted=1 AND NOT EXISTS(SELECT 1 FROM codebase_stage s WHERE s.project_id=c.project_id AND s.path=c.path)
       UNION ALL SELECT path,hash,facts FROM codebase_stage WHERE project_id=?1 AND accepted=1")?.query_map([scope.id()],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
    rows.into_iter()
        .map(|(path, hash, facts)| decode(path, hash, facts))
        .collect()
}

fn build_graph(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &mut Work,
) -> Result<()> {
    check(store, scope, worker_token, work)?;
    let changed = store
        .conn
        .prepare("SELECT path FROM codebase_stage WHERE project_id=? ORDER BY path")?
        .query_map([scope.id()], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    let mut force: bool = store.conn.query_row(
        "SELECT force_all FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    if changed.is_empty() && !force {
        finish(store, scope, worker_token, work)?;
        return Ok(());
    }
    let files = current_files(&store.conn, scope)?;
    let mut names = BTreeSet::new();
    for path in &changed {
        let old: Option<String> = store
            .conn
            .query_row(
                "SELECT facts FROM codebase_file_cache WHERE project_id=? AND path=?",
                params![scope.id(), path],
                |row| row.get(0),
            )
            .optional()?;
        let new: Option<String> = store
            .conn
            .query_row(
                "SELECT facts FROM codebase_stage WHERE project_id=? AND path=? AND accepted=1",
                params![scope.id(), path],
                |row| row.get(0),
            )
            .optional()?;
        let old = old
            .map(|raw| {
                serde_json::from_str::<codebase_rust::ParseOutput>(&raw)
                    .map_err(|_| MemoryError::Storage)
            })
            .transpose()?;
        let new = new
            .map(|raw| {
                serde_json::from_str::<codebase_rust::ParseOutput>(&raw)
                    .map_err(|_| MemoryError::Storage)
            })
            .transpose()?;
        force |= old.is_none()
            || new.is_none()
            || Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.eq_ignore_ascii_case("Cargo.toml")
                        || name.eq_ignore_ascii_case("Cargo.lock")
                })
            || old
                .as_ref()
                .zip(new.as_ref())
                .is_some_and(|(old, new)| old.modules != new.modules || old.imports != new.imports);
        for facts in old.iter().chain(new.iter()) {
            for symbol in &facts.symbols {
                if !symbol.name.is_empty() {
                    names.insert(symbol.name.clone());
                    names.insert(symbol.qualified_name.clone());
                }
            }
        }
    }
    let inputs = files
        .iter()
        .map(|file| codebase_graph::InputFile {
            path: &file.path,
            symbols: &file.symbols,
            modules: &file.modules,
            imports: &file.imports,
            references: &file.references,
        })
        .collect::<Vec<_>>();
    let last_check = std::cell::Cell::new(Instant::now());
    let cancelled = || {
        if store.cancelled.load(Ordering::SeqCst) {
            return true;
        }
        if last_check.get().elapsed() >= Duration::from_millis(20) {
            last_check.set(Instant::now());
            return worker_token.is_some_and(|token| {
                !lifecycle::worker_allowed(&store.db, Some(token)).unwrap_or(false)
            });
        }
        false
    };
    let graph = codebase_graph::prepare_changed(
        scope.root(),
        &inputs,
        &store.conn,
        scope,
        &codebase_graph::Changes {
            paths: &changed,
            names: &names,
            force_all: force,
        },
        &cancelled,
    )?;
    check(store, scope, worker_token, work)?;
    if current_stamp(store, scope)? != job_stamp(&store.conn, scope)?.ok_or(MemoryError::Storage)? {
        return Err(MemoryError::Conflict);
    }
    let graphs: VecDeque<_> = codebase_graph::split(graph, BATCH).into();
    let publication_total = graphs
        .iter()
        .map(|graph| graph.affected_sources.len())
        .sum::<usize>();
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !store.ticket.in_connection(&tx, scope, true)? {
        return Err(MemoryError::Conflict);
    }
    lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
    guard_publication(&tx, scope, work)?;
    if stamp_on(&tx, scope, &store.cancelled)?
        != job_stamp(&tx, scope)?.ok_or(MemoryError::Storage)?
        || (worker_token.is_some() && !automatic_enabled(scope)?)
    {
        return Err(MemoryError::Conflict);
    }
    if tx.execute("UPDATE codebase_jobs SET phase='publishing',force_all=1,total=?,completed=0 WHERE project_id=? AND job_id=? AND claim_token=?",params![publication_total as i64,scope.id(),work.job_id,work.token])? != 1 {
        return Err(MemoryError::Conflict);
    }
    tx.commit()?;
    work.graphs = graphs;
    Ok(())
}

fn publish_batch(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &Work,
    graph: &codebase_graph::Graph,
) -> Result<()> {
    let before = job_stamp(&store.conn, scope)?.ok_or(MemoryError::Storage)?;
    check(store, scope, worker_token, work)?;
    if current_stamp(store, scope)? != before {
        return Err(MemoryError::Conflict);
    }
    let generation: i64 = store.conn.query_row(
        "SELECT generation FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    let mut updates = Vec::new();
    for path in &graph.affected_sources {
        let staged: Option<(bool,Cached)>=store.conn.query_row("SELECT present,size,modified,accepted,hash,facts FROM codebase_stage WHERE project_id=? AND path=?",params![scope.id(),path],|row|Ok((row.get(0)?,Cached{size:row.get(1)?,modified:row.get(2)?,accepted:row.get(3)?,hash:row.get(4)?,facts:row.get(5)?}))).optional()?;
        if let Some((present, cached)) = staged {
            if present {
                let Some(full) = regular_path(scope, path) else {
                    return Err(MemoryError::Conflict);
                };
                if metadata(&full).as_ref() != Some(&(cached.size, cached.modified.clone())) {
                    return Err(MemoryError::Conflict);
                }
            }
            updates.push((path.clone(), present, cached));
        }
    }
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !store.ticket.in_connection(&tx, scope, true)? {
        return Err(MemoryError::Conflict);
    }
    lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
    guard_publication(&tx, scope, work)?;
    for (path, present, cached) in &updates {
        if !cached.accepted {
            if exists(&tx, "codebase_edges")? {
                tx.execute(
                    "DELETE FROM codebase_edges INDEXED BY codebase_edges_incoming WHERE project_id=? AND target_path=?",
                    params![scope.id(), path],
                )?;
            }
            tx.execute(
                "DELETE FROM codebase_files WHERE project_id=? AND path=?",
                params![scope.id(), path],
            )?;
        } else {
            let file = decode(path.clone(), cached.hash.clone(), cached.facts.clone())?;
            tx.execute("INSERT INTO codebase_files VALUES(?,?,?,?) ON CONFLICT(project_id,path) DO UPDATE SET hash=excluded.hash,diagnostic=excluded.diagnostic",params![scope.id(),path,file.hash,file.diagnostic])?;
            tx.execute(
                "DELETE FROM codebase_symbols WHERE project_id=? AND path=?",
                params![scope.id(), path],
            )?;
            let mut insert =
                tx.prepare("INSERT INTO codebase_symbols VALUES(?,?,?,?,?,?,?,?,?)")?;
            for (ordinal, symbol) in file.symbols.iter().enumerate() {
                let qualified = graph
                    .qualified_names
                    .get(&(path.clone(), ordinal))
                    .unwrap_or(&symbol.qualified_name);
                if symbol.name.is_empty()
                    || qualified.is_empty()
                    || redact_visible(&symbol.name).1
                    || redact_visible(qualified).1
                {
                    continue;
                }
                insert.execute(params![
                    scope.id(),
                    path,
                    ordinal as i64,
                    symbol.name,
                    qualified,
                    symbol.kind,
                    redact_visible(&symbol.signature).0,
                    symbol.start_line as i64,
                    symbol.end_line as i64
                ])?;
            }
        }
        if *present {
            tx.execute("INSERT INTO codebase_file_cache VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(project_id,path) DO UPDATE SET version=excluded.version,size=excluded.size,modified=excluded.modified,accepted=excluded.accepted,hash=excluded.hash,facts=excluded.facts",params![scope.id(),path,CACHE_VERSION,cached.size,cached.modified,cached.accepted,cached.hash,cached.facts])?;
        } else {
            tx.execute(
                "DELETE FROM codebase_file_cache WHERE project_id=? AND path=?",
                params![scope.id(), path],
            )?;
        }
    }
    let last_check = std::cell::Cell::new(Instant::now());
    let cancelled = || {
        if store.cancelled.load(Ordering::SeqCst) {
            return true;
        }
        if last_check.get().elapsed() >= Duration::from_millis(20) {
            last_check.set(Instant::now());
            return worker_token.is_some_and(|token| {
                !lifecycle::worker_allowed_on(&tx, Some(token)).unwrap_or(false)
            });
        }
        false
    };
    codebase_graph::publish_delta(&tx, scope, generation, graph, &cancelled)?;
    codebase_context::publish_delta(&tx, scope, generation, &graph.affected_sources)?;
    {
        let mut remove = tx.prepare("DELETE FROM codebase_stage WHERE project_id=? AND path=?")?;
        for path in &graph.affected_sources {
            remove.execute(params![scope.id(), path])?;
        }
    }
    if store.cancelled.load(Ordering::SeqCst)
        || worker_token
            .is_some_and(|token| !lifecycle::worker_allowed_on(&tx, Some(token)).unwrap_or(false))
    {
        return Err(MemoryError::Conflict);
    }
    if stamp_on(&tx, scope, &store.cancelled)? != before
        || (worker_token.is_some() && !automatic_enabled(scope)?)
    {
        return Err(MemoryError::Conflict);
    }
    tx.execute(
        "UPDATE codebase_jobs SET completed=completed+? WHERE project_id=? AND claim_token=?",
        params![graph.affected_sources.len() as i64, scope.id(), work.token],
    )?;
    tx.commit()?;
    Ok(())
}

fn rebuild_context_batch(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &mut Work,
    generation: i64,
) -> Result<bool> {
    check(store, scope, worker_token, work)?;
    let before = job_stamp(&store.conn, scope)?.ok_or(MemoryError::Storage)?;
    if current_stamp(store, scope)? != before {
        return Err(MemoryError::Conflict);
    }
    let cancelled = store.cancelled.clone();
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !store.ticket.in_connection(&tx, scope, true)? {
        return Err(MemoryError::Conflict);
    }
    lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
    guard_publication(&tx, scope, work)?;
    let progress = codebase_context::rebuild_batch(
        &tx,
        scope,
        &work.job_id,
        generation,
        CONTEXT_BATCH,
        &|| cancelled.load(Ordering::SeqCst),
    )?;
    let completed = i64::try_from(progress.completed).map_err(|_| MemoryError::Storage)?;
    let total = i64::try_from(progress.total).map_err(|_| MemoryError::Storage)?;
    if tx.execute(
        "UPDATE codebase_jobs SET completed=?,total=? WHERE project_id=? AND job_id=? AND claim_token=? AND phase='publishing'",
        params![completed, total, scope.id(), work.job_id, work.token],
    )? != 1 {
        return Err(MemoryError::Conflict);
    }
    if stamp_on(&tx, scope, &store.cancelled)? != before
        || (worker_token.is_some() && !automatic_enabled(scope)?)
    {
        return Err(MemoryError::Conflict);
    }
    tx.commit()?;
    pause_after_batch(store, scope, worker_token, work)?;
    if progress.complete {
        finish(store, scope, worker_token, work)?;
    }
    let phase = store.conn.query_row(
        "SELECT phase FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get::<_, String>(0),
    )?;
    Ok(phase == "ready")
}

fn finish(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &mut Work,
) -> Result<()> {
    branches::bind(&store.conn, scope)?;
    check(store, scope, worker_token, work)?;
    if current_stamp(store, scope)? != job_stamp(&store.conn, scope)?.ok_or(MemoryError::Storage)? {
        return Err(MemoryError::Conflict);
    }
    let stamp = job_stamp(&store.conn, scope)?.ok_or(MemoryError::Storage)?;
    let generation = store.conn.query_row(
        "SELECT generation FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get::<_, i64>(0),
    )?;
    let rebuilding =
        codebase_context::rebuild_pending(&store.conn, scope, &work.job_id, generation)?;
    if !rebuilding && codebase_context::needs_rebuild(&store.conn, scope)? {
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !store.ticket.in_connection(&tx, scope, true)? {
            return Err(MemoryError::Conflict);
        }
        lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
        guard_publication(&tx, scope, work)?;
        codebase_context::begin_rebuild(&tx, scope, &work.job_id, generation)?;
        if tx.execute(
            "UPDATE codebase_jobs SET phase='publishing',completed=0,total=0 WHERE project_id=? AND job_id=? AND claim_token=?",
            params![scope.id(), work.job_id, work.token],
        )? != 1 {
            return Err(MemoryError::Conflict);
        }
        if stamp_on(&tx, scope, &store.cancelled)? != stamp
            || (worker_token.is_some() && !automatic_enabled(scope)?)
        {
            return Err(MemoryError::Conflict);
        }
        tx.commit()?;
        return Ok(());
    }
    cleanup_job_rows(store, scope, worker_token, work, &stamp, true)?;
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
    guard_publication(&tx, scope, work)?;
    let generation: i64 = tx.query_row(
        "SELECT generation FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    if rebuilding {
        codebase_context::finish_rebuild(&tx, scope, &work.job_id, generation)?;
    }
    tx.execute("UPDATE codebase_state SET file_count=(SELECT COUNT(*) FROM codebase_files WHERE project_id=?1),analyzed_files=(SELECT analyzed_files FROM codebase_jobs WHERE project_id=?1),indexed_at=unixepoch(),policy_hash=?2 WHERE project_id=?1 AND generation=?3",params![scope.id(),stamp.policy_hash,generation])?;
    for table in [
        "codebase_graph_state",
        "codebase_context_state",
        "codebase_fts_counts",
    ] {
        if exists(&tx, table)? {
            tx.execute(
                &format!("UPDATE {table} SET generation=? WHERE project_id=?"),
                params![generation, scope.id()],
            )?;
        }
    }
    commit_ready(tx, scope, worker_token, work, &stamp, &store.cancelled)
}

fn commit_ready(
    tx: rusqlite::Transaction<'_>,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &mut Work,
    stamp: &Stamp,
    cancelled: &AtomicBool,
) -> Result<()> {
    tx.execute("UPDATE codebase_jobs SET phase=CASE WHEN request_seq>consumed_seq THEN 'queued' ELSE 'ready' END,requested=(request_seq>consumed_seq),next_scan=?,last_enumerated=enumerated_files,last_read=read_files,last_analyzed=analyzed_files,last_skipped=skipped_files,last_error=NULL,force_all=0 WHERE project_id=? AND claim_token=?",params![now()+PERIOD_MS,scope.id(),work.token])?;
    if stamp_on(&tx, scope, cancelled)? != *stamp
        || (worker_token.is_some() && !automatic_enabled(scope)?)
    {
        return Err(MemoryError::Conflict);
    }
    release_rows(&tx, work)?;
    tx.commit()?;
    *work = Work::default();
    Ok(())
}

fn cleanup_job_rows(
    store: &mut CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &Work,
    stamp: &Stamp,
    finishing: bool,
) -> Result<()> {
    loop {
        check(store, scope, worker_token, work)?;
        if current_stamp(store, scope)? != *stamp {
            return Err(MemoryError::Conflict);
        }
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !store.ticket.in_connection(&tx, scope, true)? {
            return Err(MemoryError::Conflict);
        }
        lifecycle::guard_job(&tx, scope, &work.job_id, &work.token)?;
        if finishing {
            guard_publication(&tx, scope, work)?;
        }
        let mut removed = 0;
        for table in ["codebase_work", "codebase_stage"] {
            removed += tx.execute(
                &format!("DELETE FROM {table} WHERE project_id=?1 AND path IN(SELECT path FROM {table} WHERE project_id=?1 ORDER BY path LIMIT ?2)"),
                params![scope.id(), BATCH as i64],
            )?;
        }
        if finishing {
            removed += tx.execute("DELETE FROM codebase_hints WHERE project_id=?1 AND path IN(SELECT path FROM codebase_hints WHERE project_id=?1 AND request_seq<=(SELECT consumed_seq FROM codebase_jobs WHERE project_id=?1) ORDER BY path LIMIT ?2)",params![scope.id(),BATCH as i64])?;
            removed += remove_expired_sessions(&tx, scope)?;
        }
        if stamp_on(&tx, scope, &store.cancelled)? != *stamp
            || (worker_token.is_some() && !automatic_enabled(scope)?)
        {
            return Err(MemoryError::Conflict);
        }
        tx.commit()?;
        if removed == 0 {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn remove_expired_sessions(conn: &Connection, scope: &Scope) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM codebase_sessions WHERE project_id=?1 AND session_id IN(
            SELECT session_id FROM codebase_sessions WHERE project_id=?1 AND active_until<=?3
            ORDER BY session_id LIMIT ?2)",
        params![scope.id(), BATCH as i64, now()],
    )?)
}

fn guard_publication(conn: &Connection, scope: &Scope, work: &Work) -> Result<()> {
    let valid: bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_jobs j JOIN codebase_state s ON s.project_id=j.project_id AND s.generation=j.generation WHERE j.project_id=? AND j.job_id=? AND j.claim_token=? AND s.policy_hash=?)",params![scope.id(),work.job_id,work.token,format!("updating:{}",work.job_id)],|row|row.get(0))?;
    if !valid {
        return Err(MemoryError::Conflict);
    }
    Ok(())
}

fn pause_after_batch(
    store: &CodebaseStore,
    scope: &Scope,
    worker_token: Option<&str>,
    work: &Work,
) -> Result<()> {
    if worker_token.is_none() {
        return Ok(());
    }
    let Some(milliseconds) = crate::memory::env_var("CDX_MEM_CODEBASE_TEST_PAUSE_AFTER_BATCH_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|value| *value > 0)
    else {
        return Ok(());
    };
    let Some(path) = crate::memory::env_var_os("CDX_MEM_CODEBASE_TEST_BARRIER") else {
        return Err(MemoryError::InvalidInput(
            "Code test barrier is unavailable.",
        ));
    };
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(_) => {
            return Err(MemoryError::InvalidInput(
                "Code test barrier is unavailable.",
            ));
        }
    };
    let (completed, total): (i64, i64) = store.conn.query_row(
        "SELECT completed,total FROM codebase_jobs WHERE project_id=?",
        [scope.id()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    use std::io::Write;
    serde_json::to_writer(&mut file,&json!({"phase":"code_batch_committed","job_id":work.job_id,"worker_pid":std::process::id(),"completed":completed,"total":total})).map_err(|_|MemoryError::Storage)?;
    file.write_all(b"\n").map_err(|_| MemoryError::Storage)?;
    file.sync_all().map_err(|_| MemoryError::Storage)?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(milliseconds.min(30_000)) {
        check(store, scope, worker_token, work)?;
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

type JobStatus = (String, i64, i64, i64, i64, i64, Option<String>, i64);

pub(super) fn decorate_status(conn: &Connection, scope: &Scope, mut state: Value) -> Result<Value> {
    if !exists(conn, "codebase_jobs")? {
        return Ok(state);
    }
    let row: Option<JobStatus>=conn.query_row("SELECT phase,completed,total,last_read,last_analyzed,last_skipped,last_error,generation FROM codebase_jobs WHERE project_id=?",[scope.id()],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?))).optional()?;
    let Some((phase, completed, total, read, analyzed, skipped, error, generation)) = row else {
        return Ok(state);
    };
    state["phase"] = json!(phase);
    state["revision"] = state
        .get("generation")
        .cloned()
        .unwrap_or(json!(generation));
    let rebuilding_context = if phase == "publishing" {
        let job_id = conn.query_row(
            "SELECT job_id FROM codebase_jobs WHERE project_id=?",
            [scope.id()],
            |row| row.get::<_, String>(0),
        )?;
        codebase_context::rebuild_pending(conn, scope, &job_id, generation)?
    } else {
        false
    };
    state["progress"] = if phase == "queued" {
        json!({"completed":0,"total":1,"pending":1,"unit":"request"})
    } else {
        json!({"completed":completed,"total":total,"pending":(total-completed).max(0),"unit":if rebuilding_context { "documents" } else { "files" }})
    };
    let enumerated = if column_exists(conn, "codebase_jobs", "last_enumerated")? {
        conn.query_row(
            "SELECT last_enumerated FROM codebase_jobs WHERE project_id=?",
            [scope.id()],
            |row| row.get::<_, Option<i64>>(0),
        )?
    } else {
        None
    };
    state["last_index_enumerated_files"] = json!(enumerated);
    state["last_index_read_files"] = json!(read);
    state["last_index_analyzed_files"] = json!(analyzed);
    state["last_index_skipped_files"] = json!(skipped);
    state["last_error"] = json!(error);
    if matches!(state["state"].as_str(), Some("ready" | "missing"))
        || (state["state"] == "stale" && state["reason"] == "policy_changed")
    {
        if matches!(
            phase.as_str(),
            "queued" | "planning" | "scanning" | "graph" | "publishing"
        ) {
            state["state"] = json!(if phase == "queued" {
                "queued"
            } else {
                "updating"
            });
            state["reason"] = json!("reconciliation_pending");
        } else if phase == "error" {
            state["state"] = json!("error");
            state["reason"] = json!("reconciliation_failed");
        } else if phase == "paused" {
            state["state"] = json!("paused");
            state["reason"] = json!("reconciliation_paused");
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Scope, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path().join("project");
        fs::create_dir(&project).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "--quiet"])
                .arg(&project)
                .status()
                .unwrap()
                .success()
        );
        fs::create_dir(project.join("src")).unwrap();
        fs::write(project.join("src/lib.rs"), "pub fn active() {}\n").unwrap();
        let scope = Scope::resolve(&project).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        (temporary, scope, db)
    }

    #[test]
    #[ignore = "manual independent lexical oracle for an explicitly marked private DB copy"]
    fn lexical_v2_raw_metadata_oracle_for_private_fixture() {
        fn immutable_tables(conn: &Connection) -> BTreeMap<String, (usize, String)> {
            use rusqlite::types::ValueRef;
            let names = conn
                .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'codebase_fts%' AND name NOT LIKE 'codebase_context%' ORDER BY name")
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap();
            names
                .into_iter()
                .map(|name| {
                    let quoted = format!("\"{}\"", name.replace('"', "\"\""));
                    let mut statement = conn.prepare(&format!("SELECT * FROM {quoted}")).unwrap();
                    let columns = statement.column_count();
                    drop(statement);
                    let order = (1..=columns)
                        .map(|column| column.to_string())
                        .collect::<Vec<_>>()
                        .join(",");
                    statement = conn
                        .prepare(&format!("SELECT * FROM {quoted} ORDER BY {order}"))
                        .unwrap();
                    let mut rows = statement.query([]).unwrap();
                    let mut digest = blake3::Hasher::new();
                    let mut count = 0usize;
                    while let Some(row) = rows.next().unwrap() {
                        digest.update(&(columns as u64).to_le_bytes());
                        for column in 0..columns {
                            match row.get_ref(column).unwrap() {
                                ValueRef::Null => {
                                    digest.update(&[0]);
                                }
                                ValueRef::Integer(value) => {
                                    digest.update(&[1]);
                                    digest.update(&value.to_le_bytes());
                                }
                                ValueRef::Real(value) => {
                                    digest.update(&[2]);
                                    digest.update(&value.to_bits().to_le_bytes());
                                }
                                ValueRef::Text(value) | ValueRef::Blob(value) => {
                                    digest.update(&[
                                        if matches!(row.get_ref(column).unwrap(), ValueRef::Text(_))
                                        {
                                            3
                                        } else {
                                            4
                                        },
                                    ]);
                                    digest.update(&(value.len() as u64).to_le_bytes());
                                    digest.update(value);
                                }
                            }
                        }
                        count += 1;
                    }
                    (name, (count, digest.finalize().to_hex().to_string()))
                })
                .collect()
        }

        let sandbox = fs::canonicalize(
            std::env::var_os("CDX_MEM_TEST_LEXICAL_ORACLE_SANDBOX")
                .expect("explicit private sandbox required"),
        )
        .unwrap();
        let database = fs::canonicalize(
            std::env::var_os("CDX_MEM_TEST_LEXICAL_ORACLE_DB")
                .expect("explicit private DB copy required"),
        )
        .unwrap();
        assert_eq!(database.parent(), Some(sandbox.as_path()));
        assert_eq!(
            database.file_name().and_then(|name| name.to_str()),
            Some("oracle-memory.sqlite3")
        );
        let marker: Value =
            serde_json::from_slice(&fs::read(sandbox.join("oracle-fixture.json")).unwrap())
                .unwrap();
        assert_eq!(marker["allow_test_only_full_publish"], true);
        assert_eq!(
            fs::canonicalize(marker["database"].as_str().unwrap()).unwrap(),
            database
        );
        let root = std::env::var_os("CDX_MEM_TEST_LEXICAL_ORACLE_ROOT")
            .expect("explicit fixture root required");
        let scope = Scope::resolve(Path::new(&root)).unwrap();
        assert!(!database.starts_with(scope.root()));
        assert_eq!(marker["project_id"], scope.id());
        let mut conn =
            Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
                .unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let generation: i64 = tx
            .query_row(
                "SELECT generation FROM codebase_state WHERE project_id=?",
                [scope.id()],
                |row| row.get(0),
            )
            .unwrap();
        for (table, field) in [
            ("codebase_files", "files"),
            ("codebase_symbols", "symbols"),
            ("codebase_edges", "edges"),
            ("codebase_file_cache", "facts"),
        ] {
            let count: i64 = tx
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE project_id=?"),
                    [scope.id()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                marker[field].as_i64(),
                Some(count),
                "unexpected raw fixture count: {table}"
            );
        }
        let immutable_before = immutable_tables(&tx);
        codebase_context::publish(&tx, &scope, generation).unwrap();
        assert!(codebase_context::compatible(&tx, &scope, generation).unwrap());
        assert_eq!(immutable_tables(&tx), immutable_before);
        tx.commit().unwrap();
        println!(
            "LEXICAL_ORACLE_PROOF={}",
            json!({"project_id":scope.id(),"generation":generation,"immutable_tables":immutable_before,"raw_metadata_and_memories_unchanged":true})
        );
    }

    #[test]
    fn lexical_previous_format_upgrade_is_batched_resumable_and_reuses_source_facts() {
        let (_temporary, scope, db) = fixture();
        let (_other_temporary, other_scope, _) = fixture();
        let mut source = (0..300)
            .map(|n| format!("pub fn route404_{n}() {{}}\n"))
            .collect::<String>();
        source.push_str("pub fn caller() { route404_0(); }\n");
        fs::write(scope.root().join("src/lib.rs"), source).unwrap();
        // This models a lexical-format upgrade of an unchanged publication.
        // An untracked file would legitimately add a dirty hint and be hashed.
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(scope.root())
                .args(["add", "src/lib.rs"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(scope.root())
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "core.hooksPath=disabled-fixture-hooks",
                    "-c",
                    "commit.gpgSign=false",
                    "commit",
                    "--quiet",
                    "-m",
                    "published source",
                ])
                .status()
                .unwrap()
                .success()
        );
        let mut store = CodebaseStore::open(&db).unwrap();
        store.index(&scope).unwrap();
        store.index(&other_scope).unwrap();
        let snapshot = |conn: &Connection, project: &Scope, sql: &str| -> Vec<String> {
            conn.prepare(sql)
                .unwrap()
                .query_map([project.id()], |row| row.get(0))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap()
        };
        let fts_sql = "SELECT json_array(path,ordinal,name_terms,qualified_terms,path_terms) FROM codebase_fts WHERE project_id=? ORDER BY path,COALESCE(ordinal,-1)";
        let other_sql = "SELECT json_array(rowid,path,ordinal,name_terms,qualified_terms,path_terms) FROM codebase_fts WHERE project_id=? ORDER BY rowid";
        let facts_sql = "SELECT json_array(path,hash,facts) FROM codebase_file_cache WHERE project_id=? ORDER BY path";
        let symbols_sql = "SELECT json_array(path,ordinal,name,qualified_name,kind,signature,start_line,end_line) FROM codebase_symbols WHERE project_id=? ORDER BY path,ordinal";
        let edges_sql = "SELECT json_array(id,source_path,source_ordinal,target_path,target_ordinal,resolution) FROM codebase_edges WHERE project_id=? ORDER BY id";
        let other_before = snapshot(&store.conn, &other_scope, other_sql);
        let facts_before = snapshot(&store.conn, &scope, facts_sql);
        let symbols_before = snapshot(&store.conn, &scope, symbols_sql);
        let edges_before = snapshot(&store.conn, &scope, edges_sql);
        store
            .conn
            .execute(
                "UPDATE codebase_context_state SET version=2 WHERE project_id=?",
                [scope.id()],
            )
            .unwrap();
        store.conn.execute("UPDATE codebase_fts SET name_terms='legacy_placeholder',qualified_terms='legacy_placeholder',path_terms='legacy_placeholder' WHERE project_id=?", [scope.id()]).unwrap();
        assert!(!automatic_ready(&store.conn, &scope).unwrap());
        assert_eq!(
            store.context(&scope, "route 404", 10).unwrap()["state"],
            "needs_reindex"
        );
        assert!(
            request_on(
                &mut store.conn,
                &store.ticket,
                &scope,
                "UserPromptSubmit",
                "upgrade",
                &[]
            )
            .unwrap()
        );
        let mut work = Work::default();
        let mut started = false;
        for _ in 0..32 {
            assert!(!step(&mut store, &scope, None, &mut work).unwrap());
            let generation: i64 = store
                .conn
                .query_row(
                    "SELECT generation FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get(0),
                )
                .unwrap();
            if codebase_context::rebuild_pending(&store.conn, &scope, &work.job_id, generation)
                .unwrap()
            {
                started = true;
                break;
            }
        }
        assert!(started);
        let (migration_generation, migration_reads, migration_analyzed): (i64, i64, i64) = store
            .conn
            .query_row(
                "SELECT generation,read_files,analyzed_files FROM codebase_jobs WHERE project_id=?",
                [scope.id()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!((migration_reads, migration_analyzed), (0, 0));
        assert_eq!(store.status(&scope).unwrap()["state"], "updating");
        assert_eq!(
            store.status(&scope).unwrap()["progress"]["unit"],
            "documents"
        );
        assert!(!step(&mut store, &scope, None, &mut work).unwrap());
        assert!(!automatic_ready(&store.conn, &scope).unwrap());
        // A yielded cache batch must leave room for a capture writer.
        let writer = Connection::open(&db).unwrap();
        writer.busy_timeout(Duration::ZERO).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE; ROLLBACK").unwrap();
        drop(writer);
        let old_claim = work.token.clone();
        let mut competing = CodebaseStore::open(&db).unwrap();
        assert!(matches!(
            claim(&mut competing, &scope, &mut Work::default()),
            Err(MemoryError::Busy)
        ));
        assert!(store.conn.query_row("SELECT EXISTS(SELECT 1 FROM lifecycle_jobs WHERE project_id=? AND claim_token=?)", params![scope.id(), old_claim], |row| row.get::<_, bool>(0)).unwrap());
        drop(competing);
        store
            .conn
            .execute(
                "UPDATE codebase_jobs SET owner_pid=0,owner_birth='0' WHERE project_id=?",
                [scope.id()],
            )
            .unwrap();
        drop(store);
        let mut recovered = CodebaseStore::open(&db).unwrap();
        let mut resumed = Work::default();
        let mut done = false;
        for _ in 0..64 {
            if step(&mut recovered, &scope, None, &mut resumed).unwrap() {
                done = true;
                break;
            }
            assert_eq!(recovered.status(&scope).unwrap()["state"], "updating");
            assert!(!automatic_ready(&recovered.conn, &scope).unwrap());
        }
        assert!(done);
        assert!(resumed.token.is_empty());
        assert!(
            recovered
                .conn
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM lifecycle_jobs WHERE claim_token=?)",
                    [&old_claim],
                    |row| row.get::<_, bool>(0)
                )
                .unwrap()
        );
        let (read, analyzed, enumerated): (i64, i64, i64) = recovered.conn.query_row("SELECT last_read,last_analyzed,last_enumerated FROM codebase_jobs WHERE project_id=?", [scope.id()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
        assert_eq!((read, analyzed, enumerated), (0, 0, 1));
        assert_eq!(
            recovered
                .conn
                .query_row(
                    "SELECT generation FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            migration_generation
        );
        assert!(automatic_ready(&recovered.conn, &scope).unwrap());
        assert_eq!(snapshot(&recovered.conn, &scope, facts_sql), facts_before);
        assert_eq!(
            snapshot(&recovered.conn, &scope, symbols_sql),
            symbols_before
        );
        assert_eq!(snapshot(&recovered.conn, &scope, edges_sql), edges_before);
        assert_eq!(
            snapshot(&recovered.conn, &other_scope, other_sql),
            other_before
        );
        let generation: i64 = recovered
            .conn
            .query_row(
                "SELECT generation FROM codebase_state WHERE project_id=?",
                [scope.id()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(codebase_context::compatible(&recovered.conn, &scope, generation).unwrap());
        let actual = snapshot(&recovered.conn, &scope, fts_sql);
        assert!(!actual.iter().any(|row| row.contains("legacy_placeholder")));
        let documents: i64 = recovered
            .conn
            .query_row(
                "SELECT documents FROM codebase_fts_counts WHERE project_id=?",
                [scope.id()],
                |row| row.get(0),
            )
            .unwrap();
        let mapped: i64 = recovered
            .conn
            .query_row(
                "SELECT COUNT(*) FROM codebase_fts_rows WHERE project_id=?",
                [scope.id()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(documents as usize, actual.len());
        assert_eq!(mapped, documents);
        assert_eq!(recovered.conn.query_row("SELECT COUNT(*) FROM codebase_fts_rows r WHERE r.project_id=? AND NOT EXISTS(SELECT 1 FROM codebase_fts f WHERE f.rowid=r.document_id AND f.project_id=r.project_id AND f.path=r.path)", [scope.id()], |row| row.get::<_,i64>(0)).unwrap(), 0);
        // Rebuild an independent database clone directly from persisted metadata.
        let oracle = db.with_file_name("oracle-context.sqlite3");
        recovered
            .conn
            .execute("VACUUM INTO ?", [oracle.to_string_lossy().as_ref()])
            .unwrap();
        let oracle = Connection::open(oracle).unwrap();
        codebase_context::publish(&oracle, &scope, generation).unwrap();
        assert_eq!(snapshot(&oracle, &scope, fts_sql), actual);
    }

    #[test]
    fn enumeration_counts_raw_entries_separately_from_reads_and_upgrades_old_columns() {
        let (_temporary, scope, db) = fixture();
        for (index, path) in ["lib.rs", "extra1.rs", "extra2.rs"].into_iter().enumerate() {
            fs::write(
                scope.root().join("src").join(path),
                format!("pub fn item{index}() {{}}\n"),
            )
            .unwrap();
        }
        fs::write(scope.root().join(".env"), "SYNTHETIC=placeholder\n").unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(scope.root())
                .args(["add", "--force", ".env", "src"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(scope.root())
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "core.hooksPath=disabled-fixture-hooks",
                    "-c",
                    "commit.gpgSign=false",
                    "commit",
                    "--quiet",
                    "-m",
                    "fixture",
                ])
                .status()
                .unwrap()
                .success()
        );
        let mut store = CodebaseStore::open(&db).unwrap();
        let first = store.index(&scope).unwrap();
        assert_eq!(first["enumerated_files"], 4);
        assert_eq!(first["read_files"], 3);
        let unchanged = store.index(&scope).unwrap();
        assert_eq!(unchanged["enumerated_files"], 4);
        assert_eq!(unchanged["read_files"], 0);
        assert_eq!(unchanged["analyzed_files"], 0);
        for path in ["lib.rs", "extra1.rs", "extra2.rs"] {
            fs::write(scope.root().join("src").join(path), "pub fn edited() {}\n").unwrap();
        }
        let edited = store.index(&scope).unwrap();
        assert_eq!(edited["enumerated_files"], 4);
        assert_eq!(edited["read_files"], 3);
        assert_eq!(edited["analyzed_files"], 3);
        store.conn.execute_batch("ALTER TABLE codebase_jobs DROP COLUMN enumerated_files; ALTER TABLE codebase_jobs DROP COLUMN last_enumerated").unwrap();
        assert!(store.status(&scope).unwrap()["last_index_enumerated_files"].is_null());
        assert!(!column_exists(&store.conn, "codebase_jobs", "last_enumerated").unwrap());
        assert_eq!(store.index(&scope).unwrap()["enumerated_files"], 4);
    }

    #[test]
    fn unchanged_background_scan_keeps_context_and_impact_available() {
        let (_temporary, scope, db) = fixture();
        let source = scope.root().join("src/lib.rs");
        fs::write(&source, "pub fn active() {}\nfn caller() { active(); }\n").unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(scope.root())
                .args(["add", "src/lib.rs"])
                .status()
                .unwrap()
                .success()
        );
        fs::write(scope.root().join("src/extra.rs"), "fn extra() {}\n").unwrap();
        fs::write(scope.root().join("image.bin"), b"\0binary").unwrap();
        let mut reader = CodebaseStore::open(&db).unwrap();
        let indexed = reader.index(&scope).unwrap();
        let context = reader.context(&scope, "active", 3).unwrap();
        let impact = reader.impact(&scope, "src/lib.rs", "active", 1, 3).unwrap();
        assert_eq!(context["results"][0]["name"], "active");
        assert_eq!(impact["callers"][0]["name"], "caller");
        request(&db, &scope, "UserPromptSubmit", "active", &[], None).unwrap();
        let mut capture = crate::memory::capture_store::CaptureStore::open(&db).unwrap();
        let pid = std::process::id();
        let owner = capture
            .register_worker(pid, worker::process_birth(pid).unwrap())
            .unwrap()
            .unwrap();
        lifecycle::record_worker(&db, &owner).unwrap();
        let mut runtime = CodebaseRuntime::new(&db).unwrap();
        let due = |reader: &CodebaseStore| {
            reader
                .conn
                .execute("UPDATE codebase_jobs SET next_scan=0", [])
                .unwrap();
        };
        due(&reader);
        assert!(runtime.tick(&owner.token).unwrap());
        assert_eq!(reader.context(&scope, "active", 3).unwrap(), context);
        assert_eq!(
            reader.impact(&scope, "src/lib.rs", "active", 1, 3).unwrap(),
            impact
        );
        let checked = reader.status(&scope).unwrap();
        assert_eq!(checked["generation"], indexed["generation"]);
        assert_eq!(checked["last_index_analyzed_files"], 0);
        assert_eq!(checked["last_index_read_files"], 3);
        assert_eq!(checked["last_index_skipped_files"], 1);
        assert!(!pending_on(&reader.conn).unwrap());

        assert!(request(&db, &scope, "SessionStart", "new", &[], None).unwrap());
        assert_eq!(
            reader.query(&scope, &CodeRequest::Status {}).unwrap()["state"],
            "queued"
        );
        assert!(!automatic_ready(&reader.conn, &scope).unwrap());
        let lookup = CodeRequest::Context {
            query: "active".into(),
            limit: 3,
        };
        thread::scope(|threads| {
            threads.spawn(|| {
                thread::sleep(Duration::from_millis(50));
                assert!(runtime.tick(&owner.token).unwrap());
            });
            assert_eq!(reader.query(&scope, &lookup).unwrap(), context);
        });

        // Git-dirty files must still be hashed when both size and mtime match.
        let modified = source.metadata().unwrap().modified().unwrap();
        fs::write(&source, "pub fn edited() {}\nfn caller() { edited(); }\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        due(&reader);
        assert!(runtime.tick(&owner.token).unwrap());
        let during = reader.context(&scope, "active", 3).unwrap();
        assert_eq!(during["state"], "updating");
        assert_eq!(during["results"], json!([]));
        for _ in 0..16 {
            if !runtime.tick(&owner.token).unwrap() {
                break;
            }
        }
        assert_eq!(
            reader.context(&scope, "edited", 3).unwrap()["results"][0]["name"],
            "edited"
        );
        assert_eq!(
            reader.status(&scope).unwrap()["last_index_analyzed_files"],
            1
        );
        assert!(
            request(
                &db,
                &scope,
                "PostToolUse",
                "active",
                &["src/lib.rs".into()],
                None
            )
            .unwrap()
        );
        assert_eq!(
            reader.context(&scope, "edited", 3).unwrap()["state"],
            "queued"
        );
        lifecycle::release_worker(&db, &owner.token).unwrap();
    }

    #[test]
    fn fresh_prompt_keeps_ready_snapshot_and_activity_but_edits_and_due_scans_queue() {
        let (_temporary, scope, db) = fixture();
        let mut store = CodebaseStore::open(&db).unwrap();
        store.index(&scope).unwrap();
        assert!(automatic_ready(&store.conn, &scope).unwrap());
        assert!(
            !request_on(
                &mut store.conn,
                &store.ticket,
                &scope,
                "UserPromptSubmit",
                "active",
                &[]
            )
            .unwrap()
        );
        assert!(automatic_ready(&store.conn, &scope).unwrap());
        assert!(store.conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_sessions WHERE project_id=? AND session_id='active' AND active_until>?)", params![scope.id(),now()], |row|row.get::<_,bool>(0)).unwrap());
        assert!(
            request_on(
                &mut store.conn,
                &store.ticket,
                &scope,
                "PostToolUse",
                "active",
                &["src/lib.rs".into()]
            )
            .unwrap()
        );
        assert!(!automatic_ready(&store.conn, &scope).unwrap());
        store.index(&scope).unwrap();
        store
            .conn
            .execute(
                "UPDATE codebase_jobs SET next_scan=0 WHERE project_id=?",
                [scope.id()],
            )
            .unwrap();
        assert!(
            request_on(
                &mut store.conn,
                &store.ticket,
                &scope,
                "UserPromptSubmit",
                "active",
                &[]
            )
            .unwrap()
        );
        assert!(!automatic_ready(&store.conn, &scope).unwrap());
        store.index(&scope).unwrap();
        fs::create_dir_all(scope.root().join(".codex")).unwrap();
        fs::write(
            scope.root().join(".codex/memory.json"),
            r#"{"context":{"enabled":false}}"#,
        )
        .unwrap();
        assert!(
            !request_on(
                &mut store.conn,
                &store.ticket,
                &scope,
                "SessionStart",
                "disabled",
                &[]
            )
            .unwrap()
        );
        assert_eq!(store.status(&scope).unwrap()["state"], "ready");
        assert!(store.index(&scope).is_ok());
    }
    #[test]
    fn shared_connection_requests_are_durable_and_pending_reads_keep_ticket_fences() {
        let (_temporary, scope, db) = fixture();
        let capture = crate::memory::capture_store::CaptureStore::open_for_hook(&db).unwrap();
        let ticket = capture.client_ticket();
        let mut conn = capture.into_connection();
        conn.busy_timeout(Duration::ZERO).unwrap();
        let clients = |conn: &Connection| {
            conn.query_row("SELECT COUNT(*) FROM lifecycle_clients", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!(clients(&conn), 0);
        assert!(request_on(&mut conn, &ticket, &scope, "SessionStart", "initial", &[]).unwrap());
        let reader =
            Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        assert!(pending_on(&reader).unwrap());
        let writer = Connection::open(&db).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        writer
            .execute(
                "UPDATE codebase_jobs SET phase='ready',requested=0,next_scan=?",
                [now() + ACTIVE_MS],
            )
            .unwrap();
        assert!(!pending_on(&writer).unwrap());
        assert!(pending_on(&reader).unwrap());
        assert!(matches!(
            request_on(&mut conn, &ticket, &scope, "SessionStart", "blocked", &[]),
            Err(MemoryError::Busy)
        ));
        assert_eq!(clients(&conn), 0);
        writer.execute_batch("ROLLBACK").unwrap();
        reader.execute_batch("COMMIT").unwrap();
        drop(writer);
        drop(reader);
        assert!(
            request_on(
                &mut conn,
                &ticket,
                &scope,
                "PostToolUse",
                "stored",
                &["src/lib.rs".into()]
            )
            .unwrap()
        );
        let persisted =
            Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert!(pending_on(&persisted).unwrap());
        assert_eq!(
            persisted
                .query_row(
                    "SELECT request_seq FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            2
        );
        assert!(persisted.query_row("SELECT EXISTS(SELECT 1 FROM codebase_sessions WHERE project_id=? AND session_id='stored')",[scope.id()],|row|row.get::<_,bool>(0)).unwrap());
        assert!(persisted.query_row("SELECT EXISTS(SELECT 1 FROM codebase_hints WHERE project_id=? AND path='src/lib.rs' AND request_seq=2)",[scope.id()],|row|row.get::<_,bool>(0)).unwrap());
        assert_eq!(clients(&conn), 0);
        drop(persisted);

        lifecycle::purge_project(&db, &scope, scope.id()).unwrap();
        assert!(matches!(
            request_on(&mut conn, &ticket, &scope, "SessionStart", "old", &[]),
            Err(MemoryError::Conflict)
        ));
        assert!(!pending_on(&conn).unwrap());
        lifecycle::reenable_project(&db, &scope, scope.id()).unwrap();
        assert!(matches!(
            request_on(&mut conn, &ticket, &scope, "SessionStart", "old-again", &[]),
            Err(MemoryError::Conflict)
        ));
        assert!(!pending_on(&conn).unwrap());
        let fresh = ClientTicket::snapshot(&db, &conn).unwrap();
        assert!(request_on(&mut conn, &fresh, &scope, "SessionStart", "fresh", &[]).unwrap());
        assert!(pending_on(&conn).unwrap());
        assert_eq!(clients(&conn), 0);
    }

    #[test]
    fn release_is_atomic_retryable_and_cannot_pause_a_replacement_claim() {
        let (_temporary, scope, db) = fixture();
        request(&db, &scope, "SessionStart", "release-claim", &[], None).unwrap();
        let mut store = CodebaseStore::open(&db).unwrap();
        let mut work = Work::default();
        claim(&mut store, &scope, &mut work).unwrap();
        let token = work.token.clone();
        let job_id = work.job_id.clone();
        let claims = |conn: &Connection, token: &str| {
            let code:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_jobs WHERE project_id=? AND job_id=? AND claim_token=?)",params![scope.id(),job_id,token],|row|row.get(0)).unwrap();
            let lifecycle:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM lifecycle_jobs WHERE project_id=? AND job_id=? AND claim_token=?)",params![scope.id(),job_id,token],|row|row.get(0)).unwrap();
            (code, lifecycle)
        };
        let blocker = Connection::open(&db).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        store.conn.busy_timeout(Duration::ZERO).unwrap();
        assert!(matches!(
            release(&mut store.conn, &mut work),
            Err(MemoryError::Busy)
        ));
        assert_eq!(work.token, token);
        assert_eq!(claims(&store.conn, &token), (true, true));
        blocker.execute_batch("ROLLBACK").unwrap();

        // The second statement failing must also roll back the first claim,
        // the paused phase and session cleanup in the error handler.
        store.conn.execute_batch("CREATE TEMP TRIGGER reject_claim_release BEFORE DELETE ON lifecycle_jobs BEGIN SELECT RAISE(ABORT,'release blocked'); END;").unwrap();
        assert!(
            release_failed_work(
                &mut store,
                Some(&scope),
                &mut work,
                1,
                false,
                "Code reconciliation failed."
            )
            .is_err()
        );
        assert_eq!(work.token, token);
        assert_eq!(claims(&store.conn, &token), (true, true));
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT phase FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "queued"
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM codebase_sessions WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        store
            .conn
            .execute_batch("DROP TRIGGER reject_claim_release")
            .unwrap();
        let mut stale = Work {
            project: work.project.clone(),
            job_id: work.job_id.clone(),
            token: work.token.clone(),
            graphs: VecDeque::new(),
        };
        release(&mut store.conn, &mut work).unwrap();
        assert!(work.token.is_empty());
        assert_eq!(claims(&store.conn, &token), (false, false));
        claim(&mut store, &scope, &mut work).unwrap();
        assert_ne!(work.token, token);
        release_failed_work(
            &mut store,
            Some(&scope),
            &mut stale,
            1,
            false,
            "An obsolete owner must not pause this job.",
        )
        .unwrap();
        assert_eq!(claims(&store.conn, &work.token), (true, true));
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT phase FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "queued"
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM codebase_sessions WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        let successor_token = work.token.clone();
        pause_unavailable(
            &mut store,
            scope.id(),
            &mut work,
            1,
            "Code project is unavailable.",
            None,
        )
        .unwrap();
        assert!(work.token.is_empty());
        assert_eq!(claims(&store.conn, &successor_token), (false, false));
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT phase FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "paused"
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM codebase_sessions WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn unavailable_snapshot_preserves_a_new_request_with_or_without_a_claim() {
        for claimed in [true, false] {
            let (_temporary, scope, db) = fixture();
            request(&db, &scope, "SessionStart", "old-request", &[], None).unwrap();
            let mut store = CodebaseStore::open(&db).unwrap();
            let mut work = Work::default();
            if claimed {
                claim(&mut store, &scope, &mut work).unwrap();
            }
            let sequence = store
                .conn
                .query_row(
                    "SELECT request_seq FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap();
            fs::write(scope.root().join("src/arrived.rs"), "pub fn arrived() {}\n").unwrap();
            request(
                &db,
                &scope,
                "PostToolUse",
                "fresh-request",
                &["src/arrived.rs".into()],
                None,
            )
            .unwrap();
            pause_unavailable(
                &mut store,
                scope.id(),
                &mut work,
                sequence,
                "An older scope observation failed.",
                None,
            )
            .unwrap();
            assert!(work.token.is_empty());
            let state: (String, bool) = store
                .conn
                .query_row(
                    "SELECT phase,requested FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(state, ("queued".into(), true));
            assert!(store.conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_sessions WHERE project_id=? AND session_id='fresh-request')",[scope.id()],|row|row.get::<_,bool>(0)).unwrap());
            assert!(store.conn.query_row("SELECT EXISTS(SELECT 1 FROM codebase_hints WHERE project_id=? AND path='src/arrived.rs' AND request_seq>?)",params![scope.id(),sequence],|row|row.get::<_,bool>(0)).unwrap());
            assert!(pending(&db).unwrap());
        }
    }

    #[test]
    fn consumed_batches_survive_reclaim_without_reparsing_or_duplicate_documents() {
        let (temporary, scope, db) = fixture();
        let modules = BATCH * 2 + 9;
        let mut root = String::new();
        for index in 0..modules {
            root.push_str(&format!("mod item_{index:03};\n"));
            let next = (index + 1) % modules;
            fs::write(
                scope.root().join(format!("src/item_{index:03}.rs")),
                format!("pub fn f_{index:03}() {{ super::item_{next:03}::f_{next:03}(); }}\n"),
            )
            .unwrap();
        }
        fs::write(scope.root().join("src/lib.rs"), root).unwrap();
        let files = (modules + 1) as i64;
        request(&db, &scope, "SessionStart", "consume-batches", &[], None).unwrap();
        let mut store = CodebaseStore::open(&db).unwrap();
        let mut work = Work::default();
        step(&mut store, &scope, None, &mut work).unwrap();
        let count = |conn: &Connection, table: &str| {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE project_id=?"),
                [scope.id()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(count(&store.conn, "codebase_work"), files);
        step(&mut store, &scope, None, &mut work).unwrap();
        assert_eq!(count(&store.conn, "codebase_work"), files - BATCH as i64);
        assert_eq!(count(&store.conn, "codebase_stage"), BATCH as i64);
        while count(&store.conn, "codebase_work") > 0 {
            step(&mut store, &scope, None, &mut work).unwrap();
        }
        assert_eq!(count(&store.conn, "codebase_stage"), files);
        step(&mut store, &scope, None, &mut work).unwrap();
        step(&mut store, &scope, None, &mut work).unwrap();
        assert_eq!(store.status(&scope).unwrap()["phase"], "publishing");
        let pending_batches = work.graphs.len();
        let completed = store
            .conn
            .query_row(
                "SELECT completed FROM codebase_jobs WHERE project_id=?",
                [scope.id()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        let blocker = Connection::open(&db).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        store.conn.busy_timeout(Duration::ZERO).unwrap();
        assert!(matches!(
            step(&mut store, &scope, None, &mut work),
            Err(MemoryError::Busy)
        ));
        assert_eq!(work.graphs.len(), pending_batches);
        assert_eq!(count(&store.conn, "codebase_stage"), files);
        assert_eq!(count(&store.conn, "codebase_file_cache"), 0);
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT completed FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            completed
        );
        blocker.execute_batch("ROLLBACK").unwrap();
        step(&mut store, &scope, None, &mut work).unwrap();
        assert_eq!(work.graphs.len(), pending_batches - 1);
        assert_eq!(count(&store.conn, "codebase_stage"), files - BATCH as i64);
        assert_eq!(count(&store.conn, "codebase_file_cache"), BATCH as i64);
        assert_eq!(store.status(&scope).unwrap()["state"], "updating");

        // A previous engine retained processed work until finish; recovery must also clear it.
        store.conn.execute("INSERT INTO codebase_work(project_id,path,remove_file,processed) SELECT project_id,path,0,1 FROM codebase_file_cache WHERE project_id=?",[scope.id()]).unwrap();
        let old_claim = work.token.clone();
        store
            .conn
            .execute(
                "UPDATE codebase_jobs SET owner_pid=0,owner_birth='0' WHERE project_id=?",
                [scope.id()],
            )
            .unwrap();
        drop(store);
        let mut recovered = CodebaseStore::open(&db).unwrap();
        let mut resumed = Work::default();
        claim(&mut recovered, &scope, &mut resumed).unwrap();
        assert_ne!(resumed.token, old_claim);
        let old_completed: i64 = recovered
            .conn
            .query_row(
                "SELECT completed FROM codebase_jobs WHERE project_id=?",
                [scope.id()],
                |row| row.get(0),
            )
            .unwrap();
        let reclaim_blocker = Connection::open(&db).unwrap();
        reclaim_blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        recovered.conn.busy_timeout(Duration::ZERO).unwrap();
        assert!(matches!(
            step(&mut recovered, &scope, None, &mut resumed),
            Err(MemoryError::Busy)
        ));
        assert!(resumed.graphs.is_empty());
        assert_eq!(
            count(&recovered.conn, "codebase_stage"),
            files - BATCH as i64
        );
        assert_eq!(
            recovered
                .conn
                .query_row(
                    "SELECT completed FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            old_completed
        );
        reclaim_blocker.execute_batch("ROLLBACK").unwrap();
        step(&mut recovered, &scope, None, &mut resumed).unwrap();
        assert!(!resumed.graphs.is_empty());
        let mut previous_stage = count(&recovered.conn, "codebase_stage");
        let mut completed = false;
        for _ in 0..20 {
            completed = step(&mut recovered, &scope, None, &mut resumed).unwrap();
            let remaining = count(&recovered.conn, "codebase_stage");
            assert!(remaining <= previous_stage);
            previous_stage = remaining;
            if completed {
                break;
            }
        }
        assert!(completed);
        let status = recovered.status(&scope).unwrap();
        assert_eq!(status["state"], "ready");
        assert_eq!(status["last_index_read_files"], files);
        assert_eq!(status["last_index_analyzed_files"], files);
        assert_eq!(count(&recovered.conn, "codebase_work"), 0);
        assert_eq!(count(&recovered.conn, "codebase_stage"), 0);
        assert_eq!(count(&recovered.conn, "codebase_file_cache"), files);
        let duplicate_documents:i64=recovered.conn.query_row("SELECT COUNT(*) FROM (SELECT path,ordinal,COUNT(*) AS n FROM codebase_fts WHERE project_id=? GROUP BY path,ordinal HAVING n>1)",[scope.id()],|row|row.get(0)).unwrap();
        assert_eq!(duplicate_documents, 0);
        let mut fresh = CodebaseStore::open(&temporary.path().join("fresh.sqlite3")).unwrap();
        fresh.index(&scope).unwrap();
        for sql in [
            "SELECT json_array(path,hash,diagnostic) FROM codebase_files WHERE project_id=? ORDER BY path",
            "SELECT json_array(path,ordinal,name,qualified_name,kind,signature,start_line,end_line) FROM codebase_symbols WHERE project_id=? ORDER BY path,ordinal",
            "SELECT json_array(source_path,source_ordinal,source_name,source_line,source_crate,target_path,target_ordinal,target_name,target_crate,kind,resolution,reason) FROM codebase_edges WHERE project_id=? ORDER BY source_path,source_line,kind,target_name,resolution",
            "SELECT json_array(path,ordinal,name_terms,qualified_terms,path_terms) FROM codebase_fts WHERE project_id=? ORDER BY path,ordinal",
        ] {
            let read = |conn: &Connection| {
                conn.prepare(sql)
                    .unwrap()
                    .query_map([scope.id()], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap()
            };
            assert_eq!(read(&recovered.conn), read(&fresh.conn), "{sql}");
        }
    }

    #[test]
    fn new_request_after_planning_snapshot_survives_its_commit() {
        let (_temporary, scope, db) = fixture();
        request(&db, &scope, "SessionStart", "first", &[], None).unwrap();
        let mut store = CodebaseStore::open(&db).unwrap();
        let mut work = Work::default();
        claim(&mut store, &scope, &mut work).unwrap();
        let sequence = store
            .conn
            .query_row(
                "SELECT request_seq FROM codebase_jobs WHERE project_id=?",
                [scope.id()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        let stamp = current_stamp(&store, &scope).unwrap();
        fs::write(scope.root().join("src/arrived.rs"), "pub fn arrived() {}\n").unwrap();
        request(
            &db,
            &scope,
            "PostToolUse",
            "second",
            &["src/arrived.rs".into()],
            None,
        )
        .unwrap();
        plan_sequence(&mut store, &scope, None, &mut work, stamp, sequence).unwrap();
        let mut saw_publishing = false;
        for _ in 0..30 {
            let phase = store
                .conn
                .query_row(
                    "SELECT phase FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, String>(0),
                )
                .unwrap();
            if phase == "publishing" {
                let status = CodebaseStore::state(&store.conn, &store.ticket, &scope).unwrap();
                assert_eq!(status["state"], "updating");
                assert_eq!(status["revision"], 1);
                saw_publishing = true;
                break;
            }
            step(&mut store, &scope, None, &mut work).unwrap();
        }
        assert!(saw_publishing);
        for _ in 0..30 {
            step(&mut store, &scope, None, &mut work).unwrap();
            if work.token.is_empty() {
                break;
            }
        }
        let phase = store
            .conn
            .query_row(
                "SELECT phase FROM codebase_jobs WHERE project_id=?",
                [scope.id()],
                |row| row.get::<_, String>(0),
            )
            .unwrap();
        assert_eq!(phase, "queued");
        assert!(
            store
                .conn
                .query_row(
                    "SELECT request_seq>consumed_seq FROM codebase_jobs WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, bool>(0)
                )
                .unwrap()
        );
        assert_eq!(store.conn.query_row("SELECT COUNT(*) FROM codebase_hints WHERE project_id=? AND path='src/arrived.rs'",[scope.id()],|row|row.get::<_,i64>(0)).unwrap(),1);
        for _ in 0..30 {
            if step(&mut store, &scope, None, &mut work).unwrap() {
                break;
            }
        }
        assert_eq!(
            CodebaseStore::state(&store.conn, &store.ticket, &scope).unwrap()["state"],
            "ready"
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM codebase_hints WHERE project_id=?",
                    [scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn fresh_admission_after_reenable_replaces_only_an_unclaimed_service() {
        let (_temporary, scope, db) = fixture();
        request(&db, &scope, "SessionStart", "old", &[], None).unwrap();
        let mut old = CodebaseStore::open(&db).unwrap();
        let mut old_work = Work::default();
        claim(&mut old, &scope, &mut old_work).unwrap();
        lifecycle::purge_project(&db, &scope, scope.id()).unwrap();
        let mut runtime = CodebaseRuntime::new(&db).unwrap();
        let cancellation = runtime.cancellation();
        lifecycle::reenable_project(&db, &scope, scope.id()).unwrap();
        request(&db, &scope, "SessionStart", "fresh", &[], None).unwrap();
        let mut capture = crate::memory::capture_store::CaptureStore::open(&db).unwrap();
        capture.enable_worker().unwrap();
        let pid = std::process::id();
        let owner = capture
            .register_worker(pid, worker::process_birth(pid).unwrap())
            .unwrap()
            .unwrap();
        lifecycle::record_worker(&db, &owner).unwrap();
        for _ in 0..50 {
            runtime.tick(&owner.token).unwrap();
            if runtime.store.status(&scope).unwrap()["state"] == "ready" {
                break;
            }
        }
        assert_eq!(runtime.store.status(&scope).unwrap()["state"], "ready");
        assert!(Arc::ptr_eq(&cancellation, &runtime.cancellation()));
        assert!(check(&old, &scope, Some(&owner.token), &old_work).is_err());
        assert!(
            lifecycle::guard_job(&old.conn, &scope, &old_work.job_id, &old_work.token).is_err()
        );
        lifecycle::release_worker(&db, &owner.token).unwrap();
    }

    #[test]
    fn serialized_facts_redact_inline_child_and_nested_module_scopes() {
        let token = "ghp_abcdefghijklmnopqrstuv";
        assert!(redact_visible(token).1);
        let source = format!(
            r#"mod {token} {{
          #[path="{token}/child.rs"] mod child;
          mod nested {{ use super::helper as alias; pub fn run(){{alias();super::helper();}} }}
          pub fn helper(){{}}
        }}"#
        );
        let facts = codebase_rust::parse(&source, "");
        assert!(facts.diagnostic.is_none());
        assert!(serde_json::to_string(&facts).unwrap().contains(token));
        let raw = serde_json::to_string(&sanitize(facts)).unwrap();
        assert!(!raw.contains(token));
    }

    #[test]
    fn disabled_background_job_is_paused_without_endless_pending_work() {
        for disabled in [
            r#"{"capture":{"enabled":false}}"#,
            r#"{"context":{"enabled":false}}"#,
            r#"{"codebase":{"enabled":false}}"#,
        ] {
            let temporary = tempfile::tempdir().unwrap();
            let project = temporary.path().join("project");
            fs::create_dir(&project).unwrap();
            assert!(
                Command::new("git")
                    .args(["init", "--quiet"])
                    .arg(&project)
                    .status()
                    .unwrap()
                    .success()
            );
            let scope = Scope::resolve(&project).unwrap();
            let db = temporary.path().join("memory.sqlite3");
            fs::create_dir(project.join("src")).unwrap();
            fs::write(project.join("src/lib.rs"), "pub fn active() {}\n").unwrap();
            assert!(request(&db, &scope, "SessionStart", "session", &[], None).unwrap());
            assert!(pending(&db).unwrap());
            let queued = CodebaseStore::open(&db).unwrap().status(&scope).unwrap();
            assert_eq!(
                queued["progress"],
                json!({"completed":0,"total":1,"pending":1,"unit":"request"})
            );
            let mut capture = crate::memory::capture_store::CaptureStore::open(&db).unwrap();
            let pid = std::process::id();
            let owner = capture
                .register_worker(pid, worker::process_birth(pid).unwrap())
                .unwrap()
                .unwrap();
            lifecycle::record_worker(&db, &owner).unwrap();
            let mut runtime = CodebaseRuntime::new(&db).unwrap();
            for _ in 0..20 {
                runtime.tick(&owner.token).unwrap();
                let phase: String = runtime
                    .store
                    .conn
                    .query_row(
                        "SELECT phase FROM codebase_jobs WHERE project_id=?",
                        [scope.id()],
                        |row| row.get(0),
                    )
                    .unwrap();
                if phase == "publishing" {
                    break;
                }
            }
            assert_eq!(
                runtime
                    .store
                    .conn
                    .query_row(
                        "SELECT phase FROM codebase_jobs WHERE project_id=?",
                        [scope.id()],
                        |row| row.get::<_, String>(0)
                    )
                    .unwrap(),
                "publishing"
            );
            assert_eq!(
                runtime
                    .store
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM codebase_symbols WHERE project_id=?",
                        [scope.id()],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                0
            );
            fs::create_dir(project.join(".codex")).unwrap();
            fs::write(project.join(".codex/memory.json"), disabled).unwrap();
            assert!(!runtime.tick(&owner.token).unwrap());
            assert_eq!(
                runtime
                    .store
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM codebase_symbols WHERE project_id=?",
                        [scope.id()],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                0
            );
            assert!(!pending(&db).unwrap());
            assert_eq!(
                runtime
                    .store
                    .conn
                    .query_row(
                        "SELECT phase FROM codebase_jobs WHERE project_id=?",
                        [scope.id()],
                        |row| row.get::<_, String>(0)
                    )
                    .unwrap(),
                "paused"
            );
            assert!(!request(&db, &scope, "SessionStart", "new-session", &[], None).unwrap());
            assert!(!pending(&db).unwrap());
            fs::write(project.join(".codex/memory.json"), "{}").unwrap();
            assert!(request(&db, &scope, "SessionStart", "resumed", &[], None).unwrap());
            for _ in 0..50 {
                if runtime.store.status(&scope).unwrap()["state"] == "ready" {
                    break;
                }
                runtime.tick(&owner.token).unwrap();
            }
            assert_eq!(runtime.store.status(&scope).unwrap()["state"], "ready");
            assert!(!pending(&db).unwrap());
            lifecycle::release_worker(&db, &owner.token).unwrap();
        }
    }
    #[test]
    fn disabled_unclaimed_project_does_not_starve_another_projects_job() {
        for disabled in [
            r#"{"capture":{"enabled":false}}"#,
            r#"{"context":{"enabled":false}}"#,
            r#"{"codebase":{"enabled":false}}"#,
        ] {
            let (_a_temp, a, db) = fixture();
            let (_b_temp, b, _) = fixture();
            assert!(request(&db, &a, "SessionStart", "disabled", &[], None).unwrap());
            assert!(request(&db, &b, "SessionStart", "active", &[], None).unwrap());
            let mut capture = crate::memory::capture_store::CaptureStore::open(&db).unwrap();
            let pid = std::process::id();
            let owner = capture
                .register_worker(pid, worker::process_birth(pid).unwrap())
                .unwrap()
                .unwrap();
            lifecycle::record_worker(&db, &owner).unwrap();
            let mut runtime = CodebaseRuntime::new(&db).unwrap();
            runtime
                .store
                .conn
                .execute(
                    "UPDATE codebase_jobs SET next_scan=-1 WHERE project_id=?",
                    [a.id()],
                )
                .unwrap();
            fs::create_dir(a.root().join(".codex")).unwrap();
            fs::write(a.root().join(".codex/memory.json"), disabled).unwrap();
            assert!(!runtime.tick(&owner.token).unwrap());
            let paused: (String, bool) = runtime
                .store
                .conn
                .query_row(
                    "SELECT phase,requested FROM codebase_jobs WHERE project_id=?",
                    [a.id()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(paused, ("paused".into(), false));
            assert!(
                !runtime
                    .store
                    .conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM codebase_sessions WHERE project_id=?)",
                        [a.id()],
                        |row| row.get::<_, bool>(0)
                    )
                    .unwrap()
            );
            for _ in 0..30 {
                runtime.tick(&owner.token).unwrap();
                if runtime.store.status(&b).unwrap()["state"] == "ready" {
                    break;
                }
            }
            assert_eq!(runtime.store.status(&b).unwrap()["state"], "ready");
            assert!(!pending_on(&runtime.store.conn).unwrap());
            lifecycle::release_worker(&db, &owner.token).unwrap();
        }
    }
}
