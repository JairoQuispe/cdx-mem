//! Durable local maintenance and project erasure. No inference or file-tree purge.
use super::{
    model::{MemoryError, Result},
    scope::Scope,
    store::MemoryStore,
    worker,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

pub const RUNTIME_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_ID: i32 = 0x434d454d;
const META:&str="
CREATE TABLE IF NOT EXISTS lifecycle_meta(id INTEGER PRIMARY KEY CHECK(id=1),version INTEGER NOT NULL,state TEXT NOT NULL,generation INTEGER NOT NULL,token TEXT,previous_worker_enabled INTEGER NOT NULL DEFAULT 0);
INSERT OR IGNORE INTO lifecycle_meta(id,version,state,generation) VALUES(1,1,'active',1);
CREATE TABLE IF NOT EXISTS lifecycle_clients(token TEXT PRIMARY KEY,pid INTEGER NOT NULL,birth TEXT NOT NULL,generation INTEGER NOT NULL,protocol INTEGER NOT NULL,image_hash TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lifecycle_projects(project_id TEXT PRIMARY KEY,generation INTEGER NOT NULL,blocked INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lifecycle_actors(project_id TEXT NOT NULL,actor_hash BLOB NOT NULL,generation INTEGER NOT NULL,PRIMARY KEY(project_id,actor_hash)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lifecycle_worker(token TEXT PRIMARY KEY,pid INTEGER NOT NULL,birth TEXT NOT NULL,generation INTEGER NOT NULL,protocol INTEGER NOT NULL,runtime_version TEXT NOT NULL,image_hash TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lifecycle_jobs(project_id TEXT NOT NULL,job_id TEXT NOT NULL,claim_token TEXT NOT NULL,generation INTEGER NOT NULL,project_generation INTEGER NOT NULL,PRIMARY KEY(project_id,job_id,claim_token)) WITHOUT ROWID;
";
fn invalid(message: &'static str) -> MemoryError {
    MemoryError::InvalidInput(message)
}
fn raw(db: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(50))?;
    let app: i32 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    if app != APP_ID {
        return Err(MemoryError::UnsupportedSchema);
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    Ok(conn)
}
pub(super) fn has_meta(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='lifecycle_meta')",
        [],
        |r| r.get(0),
    )?)
}
pub(super) fn ensure(conn: &Connection) -> Result<()> {
    if has_meta(conn)? {
        let version: i64 =
            conn.query_row("SELECT version FROM lifecycle_meta WHERE id=1", [], |r| {
                r.get(0)
            })?;
        if version != 1 {
            return Err(MemoryError::UnsupportedSchema);
        }
        return Ok(());
    }
    conn.execute_batch("SAVEPOINT lifecycle_schema_init")?;
    if let Err(error) = conn.execute_batch(META) {
        let _ =
            conn.execute_batch("ROLLBACK TO lifecycle_schema_init; RELEASE lifecycle_schema_init");
        return Err(error.into());
    }
    conn.execute_batch("RELEASE lifecycle_schema_init")?;
    Ok(())
}
fn control(conn: &Connection) -> Result<(String, i64)> {
    if !has_meta(conn)? {
        return Ok(("active".into(), 1));
    }
    let (version, state, generation): (i64, String, i64) = conn.query_row(
        "SELECT version,state,generation FROM lifecycle_meta WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if version != 1 || generation < 1 {
        return Err(MemoryError::UnsupportedSchema);
    }
    Ok((state, generation))
}
fn project(conn: &Connection, scope: &Scope) -> Result<(i64, bool)> {
    if !has_meta(conn)? {
        return Ok((1, false));
    }
    Ok(conn
        .query_row(
            "SELECT generation,blocked FROM lifecycle_projects WHERE project_id=?",
            [scope.id()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((1, false)))
}
fn image_hash() -> Result<&'static str> {
    static IMAGE: OnceLock<std::result::Result<String, MemoryError>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            let bytes = fs::read(std::env::current_exe().map_err(|_| MemoryError::Storage)?)
                .map_err(|_| MemoryError::Storage)?;
            Ok(blake3::hash(&bytes).to_hex().to_string())
        })
        .as_ref()
        .map(String::as_str)
        .map_err(|error| *error)
}
struct TicketInner {
    db: PathBuf,
    token: Option<String>,
    generation: i64,
    projects: Mutex<BTreeMap<String, i64>>,
}
impl Drop for TicketInner {
    fn drop(&mut self) {
        if let Some(token) = self.token.as_ref()
            && let Ok(conn) = raw(&self.db)
        {
            let _ = conn.execute("DELETE FROM lifecycle_clients WHERE token=?", [token]);
        }
    }
}
#[derive(Clone)]
pub struct ClientTicket(
    Arc<TicketInner>,
    Option<Arc<super::capture_model::WorkerRecord>>,
);
impl ClientTicket {
    pub(super) fn register(db: &Path, conn: &Connection) -> Result<Self> {
        Self::capture(db, conn, true)
    }
    /// Short-lived hooks pin generations without registering another process.
    /// Their data operations still validate this snapshot inside their own TX.
    pub(super) fn snapshot(db: &Path, conn: &Connection) -> Result<Self> {
        Self::capture(db, conn, false)
    }
    fn capture(db: &Path, conn: &Connection, registered: bool) -> Result<Self> {
        ensure(conn)?;
        // Keep global and project generations in one consistent read snapshot.
        // Without registration this transaction does not sync registry changes.
        let tx = conn.unchecked_transaction()?;
        let (_, generation) = control(&tx)?;
        let captured = {
            let mut statement =
                tx.prepare("SELECT project_id,generation FROM lifecycle_projects")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            rows.collect::<std::result::Result<BTreeMap<_, _>, _>>()?
        };
        let token = if registered {
            let token: String =
                tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
            let pid = std::process::id();
            let birth = worker::process_birth(pid).ok_or(MemoryError::Storage)?;
            tx.execute("INSERT INTO lifecycle_clients(token,pid,birth,generation,protocol,image_hash) VALUES(?,?,?,?,?,?)",params![token,pid,birth.to_string(),generation,worker::WORKER_PROTOCOL_VERSION,image_hash()?])?;
            Some(token)
        } else {
            None
        };
        tx.commit()?;
        Ok(Self(
            Arc::new(TicketInner {
                db: db.to_owned(),
                token,
                generation,
                projects: Mutex::new(captured),
            }),
            None,
        ))
    }
    /// Retain the original activation/project snapshot and pin its worker owner.
    /// A cooperative stop may drain an accepted hook while the same owner is
    /// still retained; replacing/releasing that owner always fences the TX.
    pub(super) fn for_worker(&self, owner: &super::capture_model::WorkerRecord) -> Self {
        Self(self.0.clone(), Some(Arc::new(owner.clone())))
    }
    fn check(&self, conn: &Connection, scope: &Scope, write: bool) -> Result<bool> {
        let (state, generation) = control(conn)?;
        if state != "active" || generation != self.0.generation {
            return Err(MemoryError::Conflict);
        }
        if let Some(owner) = &self.1 {
            let valid: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM lifecycle_worker w
                JOIN capture_worker_control c ON c.token=w.token AND c.pid=w.pid AND c.birth=w.birth
                WHERE w.token=?1 AND w.pid=?2 AND w.birth=?3 AND w.protocol=?4
                AND w.runtime_version=?5 AND w.generation=?6)",
                params![
                    owner.token,
                    owner.pid,
                    owner.birth.to_string(),
                    worker::WORKER_PROTOCOL_VERSION,
                    RUNTIME_VERSION,
                    self.0.generation
                ],
                |row| row.get(0),
            )?;
            if !valid {
                return Err(MemoryError::Conflict);
            }
        }
        let (epoch, blocked) = project(conn, scope)?;
        let mut projects = self.0.projects.lock().map_err(|_| MemoryError::Storage)?;
        let captured = *projects.entry(scope.id().into()).or_insert(1);
        if blocked {
            return if write {
                Err(MemoryError::Conflict)
            } else {
                Ok(false)
            };
        }
        if captured != epoch {
            return Err(MemoryError::Conflict);
        }
        Ok(true)
    }
    #[cfg(test)]
    pub fn read(&self, scope: &Scope) -> Result<bool> {
        self.check(&raw(&self.0.db)?, scope, false)
    }
    pub fn in_connection(&self, conn: &Connection, scope: &Scope, write: bool) -> Result<bool> {
        self.check(conn, scope, write)
    }
}
pub fn guard_current(conn: &Connection, scope: &Scope, write: bool) -> Result<bool> {
    if control(conn)?.0 != "active" {
        return Err(MemoryError::Conflict);
    }
    if project(conn, scope)?.1 {
        return if write {
            Err(MemoryError::Conflict)
        } else {
            Ok(false)
        };
    }
    Ok(true)
}
fn actor_hash(session: &str, agent: Option<&str>) -> Vec<u8> {
    let mut hash = blake3::Hasher::new();
    for value in [session, agent.unwrap_or("")] {
        hash.update(&(value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    hash.finalize().as_bytes().to_vec()
}
pub fn guard_actor(
    conn: &Connection,
    scope: &Scope,
    session: &str,
    agent: Option<&str>,
    write: bool,
) -> Result<bool> {
    guard_actor_inner(conn, scope, session, agent, write, true)
}
pub(super) fn guard_actor_readonly(
    conn: &Connection,
    scope: &Scope,
    session: &str,
    agent: Option<&str>,
    write: bool,
) -> Result<bool> {
    guard_actor_inner(conn, scope, session, agent, write, false)
}
fn guard_actor_inner(
    conn: &Connection,
    scope: &Scope,
    session: &str,
    agent: Option<&str>,
    write: bool,
    register: bool,
) -> Result<bool> {
    if !guard_current(conn, scope, write)? {
        return Ok(false);
    }
    if !has_meta(conn)? {
        return Ok(true);
    }
    let (generation, _) = project(conn, scope)?;
    let actor = actor_hash(session, agent);
    let previous: Option<i64> = conn
        .query_row(
            "SELECT generation FROM lifecycle_actors WHERE project_id=? AND actor_hash=?",
            params![scope.id(), actor],
            |r| r.get(0),
        )
        .optional()?;
    if previous.is_some_and(|value| value != generation) {
        return if write {
            Err(MemoryError::Conflict)
        } else {
            Ok(false)
        };
    }
    if register {
        conn.execute(
            "INSERT OR IGNORE INTO lifecycle_actors(project_id,actor_hash,generation) VALUES(?,?,?)",
            params![scope.id(), actor, generation],
        )?;
    }
    Ok(true)
}
pub fn bind_job(conn: &Connection, scope: &Scope, id: &str, token: &str) -> Result<()> {
    guard_current(conn, scope, true)?;
    let (_, generation) = control(conn)?;
    let (project_generation, _) = project(conn, scope)?;
    conn.execute("INSERT INTO lifecycle_jobs(project_id,job_id,claim_token,generation,project_generation) VALUES(?,?,?,?,?) ON CONFLICT(project_id,job_id,claim_token) DO NOTHING",params![scope.id(),id,token,generation,project_generation])?;
    Ok(())
}
pub fn guard_job(conn: &Connection, scope: &Scope, id: &str, token: &str) -> Result<()> {
    guard_current(conn, scope, true)?;
    let (_, generation) = control(conn)?;
    let (project_generation, _) = project(conn, scope)?;
    let valid:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM lifecycle_jobs WHERE project_id=? AND job_id=? AND claim_token=? AND generation=? AND project_generation=?)",params![scope.id(),id,token,generation,project_generation],|r|r.get(0))?;
    if !valid {
        return Err(MemoryError::Conflict);
    }
    Ok(())
}

#[derive(Serialize)]
pub struct Compatibility {
    pub version: u32,
    pub runtime_version: &'static str,
    pub worker_protocol: u32,
    pub memory_schema: u32,
    pub context_schema: u32,
    pub state: String,
    pub generation: i64,
    pub compatible: bool,
    pub legacy_clients: Vec<Value>,
}
#[derive(Serialize)]
pub struct MaintenanceReport {
    pub token: String,
    pub generation: i64,
    pub previous_worker_enabled: bool,
    pub worker_stopped: bool,
}
#[derive(Serialize)]
pub struct ActivationReport {
    pub generation: i64,
    pub worker_enabled_restored: bool,
}
#[derive(Serialize)]
pub struct UninstallReport {
    pub generation: i64,
    pub worker_stopped: bool,
    pub data_preserved: bool,
}
#[derive(Serialize)]
pub struct PurgeReport {
    pub project_id: String,
    pub project_generation: i64,
    pub automatic_blocked: bool,
    pub counts: BTreeMap<String, i64>,
    pub physical_cleanup_pending: bool,
}
#[derive(Serialize)]
pub struct ProjectReport {
    pub project_id: String,
    pub project_generation: i64,
    pub automatic_blocked: bool,
}

fn legacy_clients(conn: &Connection) -> Result<Vec<Value>> {
    let mut known = BTreeMap::new();
    if has_meta(conn)? {
        let mut statement =
            conn.prepare("SELECT pid,birth,protocol,image_hash FROM lifecycle_clients")?;
        for item in statement.query_map([], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u32>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (pid, birth, protocol, image) = item?;
            if let Ok(birth) = birth.parse::<u64>() {
                known.insert((pid, birth), (protocol, image));
            }
        }
    }
    let own = image_hash()?;
    let mut hashes = BTreeMap::new();
    let mut legacy = Vec::new();
    for (pid, path) in process_images()? {
        let Some(birth) = worker::process_birth(pid) else {
            legacy.push(json!({"pid":pid,"birth":null,"reason":"identity_unavailable"}));
            continue;
        };
        let image = hashes.entry(path.clone()).or_insert_with(|| {
            fs::read(&path)
                .ok()
                .map(|bytes| blake3::hash(&bytes).to_hex().to_string())
        });
        let registered = known.get(&(pid, birth)).is_some_and(|(protocol, saved)| {
            *protocol == worker::WORKER_PROTOCOL_VERSION && image.as_ref() == Some(saved)
        });
        if image.as_deref() == Some(own) || registered {
            continue;
        }
        // A legacy process cannot be attributed to this DB from its PID/name.
        // Refuse conservatively; never terminate it or inspect process memory.
        legacy
            .push(json!({"pid":pid,"birth":birth,"reason":"unattributed_or_incompatible_runtime"}));
    }
    Ok(legacy)
}
pub(super) fn migration_clients_clear(conn: &Connection) -> Result<()> {
    if !legacy_clients(conn)?.is_empty() {
        return Err(invalid(
            "Close unverified legacy memory clients before migration or purge.",
        ));
    }
    current_clients_clear(conn)
}
fn current_clients_clear(conn: &Connection) -> Result<()> {
    if has_meta(conn)? {
        let (state, generation) = control(conn)?;
        if state == "active" {
            let mut clients = conn.prepare(
                "SELECT pid,birth FROM lifecycle_clients WHERE generation=? AND image_hash!=?",
            )?;
            for row in clients.query_map(params![generation, image_hash()?], |r| {
                Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?))
            })? {
                let (pid, birth) = row?;
                if birth
                    .parse::<u64>()
                    .ok()
                    .is_some_and(|birth| worker::process_birth(pid) == Some(birth))
                {
                    return Err(invalid(
                        "Close memory clients from the previous runtime before schema migration.",
                    ));
                }
            }
        }
    }
    Ok(())
}
pub fn compatibility(db: &Path) -> Result<Compatibility> {
    if !db.exists() {
        return Ok(Compatibility {
            version: 1,
            runtime_version: RUNTIME_VERSION,
            worker_protocol: worker::WORKER_PROTOCOL_VERSION,
            memory_schema: super::store::SCHEMA_VERSION,
            context_schema: 2,
            state: "uninitialized".into(),
            generation: 0,
            compatible: true,
            legacy_clients: Vec::new(),
        });
    }
    let conn = raw(db)?;
    let (state, generation) = control(&conn)?;
    let legacy = legacy_clients(&conn)?;
    let schema: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    Ok(Compatibility {
        version: 1,
        runtime_version: RUNTIME_VERSION,
        worker_protocol: worker::WORKER_PROTOCOL_VERSION,
        memory_schema: super::store::SCHEMA_VERSION,
        context_schema: 2,
        state,
        generation,
        compatible: schema <= super::store::SCHEMA_VERSION && legacy.is_empty(),
        legacy_clients: legacy,
    })
}
fn stop_verified(db: &Path) -> Result<worker::WorkerLock> {
    let conn = raw(db)?;
    conn.execute(
        "UPDATE capture_worker_control SET enabled=0,stop_requested=1 WHERE id=1",
        [],
    )?;
    let owner:Option<(u32,String)>=conn.query_row("SELECT pid,birth FROM capture_worker_control WHERE id=1 AND pid IS NOT NULL AND birth IS NOT NULL",[],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let owner = owner
        .map(|(pid, birth)| {
            birth
                .parse::<u64>()
                .map(|birth| (pid, birth))
                .map_err(|_| MemoryError::Storage)
        })
        .transpose()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(lock) = worker::WorkerLock::acquire(db).map_err(|_| MemoryError::Storage)?
            && owner.is_none_or(|(pid, birth)| process_has_exited(pid, birth))
        {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            return Err(invalid(
                "The worker did not release its verified process identity and OS lock.",
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
}
fn prepare(db: &Path) -> Result<(MaintenanceReport, worker::WorkerLock)> {
    if db.exists() {
        migration_clients_clear(&raw(db)?)?;
    }
    if !db.exists() {
        let _ = MemoryStore::open(db)?;
    }
    let version: u32 = raw(db)?.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 3 {
        let _ = MemoryStore::open(db)?;
    }
    let prior = raw(db)?.query_row(
        "SELECT enabled FROM capture_worker_control WHERE id=1",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    let lock = stop_verified(db)?;
    let mut conn = raw(db)?;
    migration_clients_clear(&conn)?;
    ensure(&conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (state, generation) = control(&tx)?;
    let report = if state == "maintenance" {
        tx.query_row(
            "SELECT token,generation,previous_worker_enabled FROM lifecycle_meta WHERE id=1",
            [],
            |r| {
                Ok(MaintenanceReport {
                    token: r.get(0)?,
                    generation: r.get(1)?,
                    previous_worker_enabled: r.get(2)?,
                    worker_stopped: true,
                })
            },
        )?
    } else {
        let token: String = tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
        let next = generation.checked_add(1).ok_or(MemoryError::Conflict)?;
        tx.execute("UPDATE lifecycle_meta SET state='maintenance',generation=?,token=?,previous_worker_enabled=? WHERE id=1",params![next,token,prior])?;
        MaintenanceReport {
            token,
            generation: next,
            previous_worker_enabled: prior,
            worker_stopped: true,
        }
    };
    tx.commit()?;
    migration_clients_clear(&conn)?;
    Ok((report, lock))
}
pub fn prepare_update(db: &Path) -> Result<MaintenanceReport> {
    Ok(prepare(db)?.0)
}
pub fn activate(db: &Path, token: &str) -> Result<ActivationReport> {
    let initial = raw(db)?;
    let valid:bool=initial.query_row("SELECT EXISTS(SELECT 1 FROM lifecycle_meta WHERE id=1 AND state='maintenance' AND token=?)",[token],|r|r.get(0))?;
    if !valid {
        return Err(invalid("The maintenance token is invalid."));
    }
    drop(initial);
    let _lock = stop_verified(db)?;
    let mut conn = raw(db)?;
    ensure(&conn)?;
    migration_clients_clear(&conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved:Option<(String,i64,bool)>=tx.query_row("SELECT token,generation,previous_worker_enabled FROM lifecycle_meta WHERE id=1 AND state='maintenance'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let (saved, generation, enabled) =
        saved.ok_or_else(|| invalid("No matching maintenance operation is active."))?;
    if token != saved {
        return Err(invalid("The maintenance token is invalid."));
    }
    let generation = generation.checked_add(1).ok_or(MemoryError::Conflict)?;
    tx.execute(
        "UPDATE lifecycle_meta SET state='active',generation=?,token=NULL WHERE id=1",
        [generation],
    )?;
    tx.execute(
        "UPDATE capture_worker_control SET enabled=?,stop_requested=? WHERE id=1",
        params![enabled, !enabled],
    )?;
    tx.commit()?;
    Ok(ActivationReport {
        generation,
        worker_enabled_restored: enabled,
    })
}
pub fn uninstall_assisted(db: &Path) -> Result<UninstallReport> {
    let (report, _lock) = prepare(db)?;
    let conn = raw(db)?;
    conn.execute("UPDATE lifecycle_meta SET state='uninstalled',generation=generation+1,token=NULL WHERE id=1 AND token=?",[report.token])?;
    Ok(UninstallReport {
        generation: report.generation + 1,
        worker_stopped: true,
        data_preserved: true,
    })
}
fn confirm(scope: &Scope, confirmation: &str) -> Result<()> {
    if confirmation != scope.id() {
        return Err(invalid(
            "The confirmation does not match the selected project.",
        ));
    }
    Ok(())
}
fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?)",
        [name],
        |r| r.get(0),
    )?)
}
#[cfg(windows)]
fn process_has_exited(pid: u32, birth: u64) -> bool {
    use std::mem::size_of;
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_NO_MORE_FILES, FILETIME, GetLastError, INVALID_HANDLE_VALUE,
            WAIT_OBJECT_0,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE, WaitForSingleObject,
            },
        },
    };
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if !handle.is_null() {
        let exited = unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
        let (mut created, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let queried =
            unsafe { GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user) }
                != 0;
        let observed = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
        unsafe { CloseHandle(handle) };
        return exited || (queried && observed != birth);
    }
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = false;
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        if entry.th32ProcessID == pid {
            found = true;
            break;
        }
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    let complete = !found && unsafe { GetLastError() } == ERROR_NO_MORE_FILES;
    unsafe { CloseHandle(snapshot) };
    complete
}
#[cfg(not(windows))]
fn process_has_exited(pid: u32, birth: u64) -> bool {
    if let Some(observed) = worker::process_birth(pid) {
        return observed != birth;
    }
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, fields)| fields.split_whitespace().next())
            .is_some_and(|state| matches!(state, "Z" | "X")),
        _ => false,
    }
}
pub fn purge_project(db: &Path, scope: &Scope, confirmation: &str) -> Result<PurgeReport> {
    confirm(scope, confirmation)?;
    if db.exists() {
        guard_foreground_purge(&raw(db)?, scope)?;
    }
    let (report, _lock) = prepare(db)?;
    let mut conn = raw(db)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    guard_foreground_purge(&tx, scope)?;
    let (old, _) = project(&tx, scope)?;
    for table in ["capture_agents", "context_sessions"] {
        if table_exists(&tx, table)? {
            let mut statement = tx.prepare(&format!(
                "SELECT session_id,agent_id FROM {table} WHERE project_id=?"
            ))?;
            let actors = statement
                .query_map([scope.id()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            for (session, agent) in actors {
                tx.execute("INSERT OR IGNORE INTO lifecycle_actors(project_id,actor_hash,generation) VALUES(?,?,?)",params![scope.id(),actor_hash(&session,Some(&agent)),old])?;
                tx.execute("INSERT OR IGNORE INTO lifecycle_actors(project_id,actor_hash,generation) VALUES(?,?,?)",params![scope.id(),actor_hash(&session,None),old])?;
                if !agent.is_empty() {
                    tx.execute("INSERT OR IGNORE INTO lifecycle_actors(project_id,actor_hash,generation) VALUES(?,?,?)",params![scope.id(),actor_hash(&agent,None),old])?;
                }
            }
        }
    }
    let generation = old.checked_add(1).ok_or(MemoryError::Conflict)?;
    tx.execute("INSERT INTO lifecycle_projects(project_id,generation,blocked) VALUES(?,?,1) ON CONFLICT(project_id) DO UPDATE SET generation=excluded.generation,blocked=1",params![scope.id(),generation])?;
    let mut counts = BTreeMap::new();
    if table_exists(&tx, "context_sessions")? {
        counts.insert(
            "context_sessions".into(),
            tx.execute(
                "DELETE FROM context_sessions WHERE project_id=?",
                [scope.id()],
            )? as i64,
        );
    }
    if table_exists(&tx, "graph_entities")? {
        counts.extend(super::store::graph::purge(&tx, scope)?);
    }
    if table_exists(&tx, "codebase_state")? {
        counts.extend(super::codebase::purge(&tx, scope)?);
    }
    for (table, condition) in [
        (
            "observer_memory_evidence",
            "memory_id IN(SELECT id FROM memories WHERE project_id=?1) OR job_id IN(SELECT id FROM observer_jobs WHERE project_id=?1) OR event_id IN(SELECT id FROM capture_events WHERE project_id=?1)",
        ),
        (
            "observer_job_memory_refs",
            "job_id IN(SELECT id FROM observer_jobs WHERE project_id=?1) OR memory_id IN(SELECT id FROM memories WHERE project_id=?1)",
        ),
        ("lifecycle_jobs", "project_id=?1"),
        ("observer_evidence_blocks", "project_id=?1"),
        ("observer_content_keys", "project_id=?1"),
        ("observer_attempts", "project_id=?1"),
        ("observer_jobs", "project_id=?1"),
        ("observer_runs", "project_id=?1"),
        ("observer_control", "project_id=?1"),
        (
            "capture_memory_refs",
            "event_id IN(SELECT id FROM capture_events WHERE project_id=?1) OR memory_id IN(SELECT id FROM memories WHERE project_id=?1)",
        ),
        (
            "capture_job_events",
            "job_id IN(SELECT id FROM capture_jobs WHERE project_id=?1) OR event_id IN(SELECT id FROM capture_events WHERE project_id=?1)",
        ),
        ("capture_batches", "project_id=?1"),
        ("capture_jobs", "project_id=?1"),
        ("capture_events", "project_id=?1"),
        ("capture_clients", "project_id=?1"),
        ("capture_agents", "project_id=?1"),
        ("capture_sessions", "project_id=?1"),
        (
            "memory_sources",
            "memory_id IN(SELECT id FROM memories WHERE project_id=?1)",
        ),
        ("memories", "project_id=?1"),
        ("projects", "id=?1"),
    ] {
        counts.insert(
            table.into(),
            tx.execute(
                &format!("DELETE FROM {table} WHERE {condition}"),
                [scope.id()],
            )? as i64,
        );
    }
    tx.execute("UPDATE lifecycle_meta SET state='active',generation=generation+1,token=NULL WHERE id=1 AND token=?",[report.token])?;
    tx.execute(
        "UPDATE capture_worker_control SET enabled=?,stop_requested=? WHERE id=1",
        params![
            report.previous_worker_enabled,
            !report.previous_worker_enabled
        ],
    )?;
    tx.commit()?;
    let physical_cleanup_pending = !matches!(
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r
            .get::<_, i32>(0)),
        Ok(0)
    );
    Ok(PurgeReport {
        project_id: scope.id().into(),
        project_generation: generation,
        automatic_blocked: true,
        counts,
        physical_cleanup_pending,
    })
}
fn guard_foreground_purge(conn: &Connection, scope: &Scope) -> Result<()> {
    if !table_exists(conn, "observer_attempts")? {
        return Ok(());
    }
    let mut statement=conn.prepare("SELECT metadata FROM observer_attempts WHERE project_id=? AND state IN('dispatched','unknown') AND finished_at_ms IS NULL")?;
    for row in statement.query_map([scope.id()], |r| r.get::<_, String>(0))? {
        let metadata = row?;
        let value: Value = if metadata.len() <= 4096 {
            serde_json::from_str(&metadata).map_err(|_|invalid("A dispatched provider identity is unavailable; close foreground observation before purging."))?
        } else {
            return Err(invalid(
                "A dispatched provider identity is unavailable; close foreground observation before purging.",
            ));
        };
        let identity = value["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid > 0)
            .zip(value["birth"].as_u64().filter(|birth| *birth > 0));
        let Some((pid, birth)) = identity else {
            return Err(invalid(
                "A dispatched provider identity is unavailable; close foreground observation before purging.",
            ));
        };
        if !process_has_exited(pid, birth) {
            return Err(invalid(
                "A foreground provider is active or unverified; wait for it to close before purging this project.",
            ));
        }
    }
    Ok(())
}
pub fn reenable_project(db: &Path, scope: &Scope, confirmation: &str) -> Result<ProjectReport> {
    confirm(scope, confirmation)?;
    let mut conn = raw(db)?;
    ensure(&conn)?;
    migration_clients_clear(&conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if control(&tx)?.0 != "active" {
        return Err(MemoryError::Conflict);
    }
    let (old, _) = project(&tx, scope)?;
    let generation = old.checked_add(1).ok_or(MemoryError::Conflict)?;
    tx.execute("INSERT INTO lifecycle_projects(project_id,generation,blocked) VALUES(?,?,0) ON CONFLICT(project_id) DO UPDATE SET generation=excluded.generation,blocked=0",params![scope.id(),generation])?;
    tx.commit()?;
    Ok(ProjectReport {
        project_id: scope.id().into(),
        project_generation: generation,
        automatic_blocked: false,
    })
}
pub(super) fn record_worker(db: &Path, owner: &super::capture_model::WorkerRecord) -> Result<()> {
    let conn = raw(db)?;
    record_worker_on(&conn, owner, None)
}

pub(super) fn record_worker_on(
    conn: &Connection,
    owner: &super::capture_model::WorkerRecord,
    fence: Option<&WorkerLaunchFence>,
) -> Result<()> {
    ensure(conn)?;
    let (state, generation) = control(conn)?;
    if state != "active" || fence.is_some_and(|expected| expected.generation != generation) {
        return Err(MemoryError::Conflict);
    }
    conn.execute("DELETE FROM lifecycle_worker", [])?;
    conn.execute("INSERT INTO lifecycle_worker(token,pid,birth,generation,protocol,runtime_version,image_hash) VALUES(?,?,?,?,?,?,?)",params![owner.token,owner.pid,owner.birth.to_string(),generation,worker::WORKER_PROTOCOL_VERSION,RUNTIME_VERSION,image_hash()?])?;
    Ok(())
}
pub(super) fn release_worker(db: &Path, token: &str) -> Result<()> {
    let conn = raw(db)?;
    if has_meta(&conn)? {
        conn.execute("DELETE FROM lifecycle_worker WHERE token=?", [token])?;
    }
    Ok(())
}
pub(super) fn worker_allowed(db: &Path, token: Option<&str>) -> Result<bool> {
    let conn = raw(db)?;
    worker_allowed_inner(&conn, token)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkerLaunchFence {
    pub generation: i64,
    pub project_id: String,
    pub project_generation: i64,
}

pub(super) fn worker_launch_fence_on(
    conn: &Connection,
    scope: &Scope,
) -> Result<WorkerLaunchFence> {
    let (state, generation) = control(conn)?;
    let (project_generation, blocked) = project(conn, scope)?;
    if state != "active" || blocked {
        return Err(MemoryError::Conflict);
    }
    Ok(WorkerLaunchFence {
        generation,
        project_id: scope.id().to_owned(),
        project_generation,
    })
}

pub(super) fn worker_launch_allowed_on(
    conn: &Connection,
    fence: &WorkerLaunchFence,
) -> Result<bool> {
    if !has_meta(conn)? {
        return Ok(false);
    }
    let (state, generation) = control(conn)?;
    if state != "active" || generation != fence.generation {
        return Ok(false);
    }
    let (project_generation, blocked) = conn
        .query_row(
            "SELECT generation,blocked FROM lifecycle_projects WHERE project_id=?",
            [&fence.project_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?
        .unwrap_or((1, false));
    Ok(!blocked && project_generation == fence.project_generation)
}

pub(super) fn worker_launch_allowed(db: &Path, fence: &WorkerLaunchFence) -> Result<bool> {
    worker_launch_allowed_on(&raw(db)?, fence)
}
pub(super) fn worker_allowed_on(conn: &Connection, token: Option<&str>) -> Result<bool> {
    let app: i32 = conn.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    if app != APP_ID {
        return Err(MemoryError::UnsupportedSchema);
    }
    worker_allowed_inner(conn, token)
}
fn worker_allowed_inner(conn: &Connection, token: Option<&str>) -> Result<bool> {
    let (state, generation) = control(conn)?;
    if state != "active" {
        return Ok(false);
    }
    if let Some(token) = token {
        if !has_meta(conn)? {
            return Ok(false);
        }
        return Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM lifecycle_worker w JOIN capture_worker_control c ON c.token=w.token AND c.pid=w.pid AND c.birth=w.birth WHERE w.token=? AND w.generation=? AND w.protocol=? AND c.enabled=1 AND c.stop_requested=0)",params![token,generation,worker::WORKER_PROTOCOL_VERSION],|r|r.get(0))?);
    }
    Ok(true)
}
pub(super) fn owner_protocol(db: &Path, token: &str) -> Result<Option<(u32, String)>> {
    let conn = raw(db)?;
    if !has_meta(&conn)? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT w.protocol,w.runtime_version FROM lifecycle_worker w JOIN capture_worker_control c ON c.token=w.token AND c.pid=w.pid AND c.birth=w.birth JOIN lifecycle_meta m ON m.generation=w.generation WHERE w.token=?",
            [token],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}
pub(super) fn verified_stop(db: &Path) -> Result<()> {
    drop(stop_verified(db)?);
    Ok(())
}

// Unit-test databases must not inherit clients from other host sessions.
#[cfg(test)]
thread_local! {
    static TEST_PROCESS_IMAGES: std::cell::RefCell<Vec<(u32, PathBuf)>> = const {
        std::cell::RefCell::new(Vec::new())
    };
}
#[cfg(test)]
fn process_images() -> Result<Vec<(u32, PathBuf)>> {
    Ok(TEST_PROCESS_IMAGES.with(|images| images.borrow().clone()))
}

#[cfg(all(windows, not(test)))]
fn process_images() -> Result<Vec<(u32, PathBuf)>> {
    use std::{ffi::OsString, mem::size_of, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
    };
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(MemoryError::Storage);
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|v| *v == 0)
            .unwrap_or(entry.szExeFile.len());
        if ["cdx-mem.exe", "codex-memory.exe"].iter().any(|name| {
            String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case(name)
        }) && entry.th32ProcessID != std::process::id()
        {
            let handle =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID) };
            let mut buffer = vec![0u16; 32768];
            let mut length = buffer.len() as u32;
            let path = if !handle.is_null()
                && unsafe {
                    QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length)
                } != 0
            {
                PathBuf::from(OsString::from_wide(&buffer[..length as usize]))
            } else {
                PathBuf::new()
            };
            if !handle.is_null() {
                unsafe { CloseHandle(handle) };
            }
            found.push((entry.th32ProcessID, path));
        }
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    unsafe { CloseHandle(snapshot) };
    Ok(found)
}
#[cfg(all(not(windows), not(test)))]
fn process_images() -> Result<Vec<(u32, PathBuf)>> {
    let mut result = Vec::new();
    for entry in fs::read_dir("/proc").map_err(|_| MemoryError::Storage)? {
        let entry = entry.map_err(|_| MemoryError::Storage)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|v| v.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        if let Ok(path) = fs::read_link(entry.path().join("exe"))
            && path
                .file_name()
                .and_then(|v| v.to_str())
                .is_some_and(|name| matches!(name, "cdx-mem" | "codex-memory"))
        {
            result.push((pid, path));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::super::model::SaveInput;
    use super::*;
    fn fixture() -> (tempfile::TempDir, PathBuf, Scope, Scope) {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        fs::create_dir_all(a.join(".git")).unwrap();
        fs::create_dir_all(b.join(".git")).unwrap();
        let db = temp.path().join("memory.sqlite");
        let _ = MemoryStore::open(&db).unwrap();
        (
            temp,
            db,
            Scope::resolve(&a).unwrap(),
            Scope::resolve(&b).unwrap(),
        )
    }
    fn input(text: &str) -> SaveInput {
        SaveInput {
            title: "Lifecycle decision".into(),
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn queued_worker_launch_is_fenced_inside_worker_registration() {
        let (_temp, db, a, b) = fixture();
        let mut store = super::super::capture_store::CaptureStore::open(&db).unwrap();
        let conn = raw(&db).unwrap();
        let fence = worker_launch_fence_on(&conn, &a).unwrap();
        assert!(worker_launch_allowed_on(&conn, &fence).unwrap());
        let owner = store
            .register_worker_for_launch(123, 456, Some(&fence))
            .unwrap()
            .unwrap();
        let recorded: (String, i64) = conn
            .query_row("SELECT token,generation FROM lifecycle_worker", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(recorded, (owner.token.clone(), fence.generation));
        assert_eq!(
            store.worker_control().unwrap().worker.unwrap().token,
            owner.token
        );
        store.release_worker(&owner.token).unwrap();
        release_worker(&db, &owner.token).unwrap();
        conn.execute("INSERT INTO lifecycle_projects VALUES(?,2,0)", [b.id()])
            .unwrap();
        assert!(worker_launch_allowed_on(&conn, &fence).unwrap());
        conn.execute("INSERT INTO lifecycle_projects VALUES(?,2,0)", [a.id()])
            .unwrap();
        assert!(!worker_launch_allowed_on(&conn, &fence).unwrap());
        assert!(
            store
                .register_worker_for_launch(123, 456, Some(&fence))
                .unwrap()
                .is_none()
        );
        assert!(store.worker_control().unwrap().worker.is_none());
        let next = worker_launch_fence_on(&conn, &a).unwrap();
        conn.execute("UPDATE lifecycle_meta SET generation=generation+1", [])
            .unwrap();
        assert!(!worker_launch_allowed_on(&conn, &next).unwrap());
        assert!(
            store
                .register_worker_for_launch(123, 456, Some(&next))
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn queued_worker_never_creates_an_absent_database() {
        let directory = tempfile::tempdir().unwrap();
        let absent = directory.path().join("absent.sqlite");
        let fence = WorkerLaunchFence {
            generation: 1,
            project_id: "prj_fixture".into(),
            project_generation: 1,
        };
        assert!(worker::run_for_launch(&absent, &fence).is_err());
        assert!(!absent.exists());
    }

    #[test]
    fn worker_ticket_pins_owner_inside_transaction_and_drains_explicit_stop() {
        let (_temp, db, scope, _) = fixture();
        let mut capture = super::super::capture_store::CaptureStore::open(&db).unwrap();
        capture.enable_worker().unwrap();
        let pid = std::process::id();
        let owner = capture
            .register_worker(pid, worker::process_birth(pid).unwrap())
            .unwrap()
            .unwrap();
        record_worker(&db, &owner).unwrap();
        let original = capture.client_ticket();
        let pinned = original.for_worker(&owner);
        assert!(Arc::ptr_eq(&original.0, &pinned.0));
        assert!(pinned.read(&scope).unwrap());
        let mut conn = raw(&db).unwrap();
        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            tx.execute(
                "UPDATE lifecycle_worker SET runtime_version='invalid-owned-fixture' WHERE token=?",
                [&owner.token],
            )
            .unwrap();
            assert_eq!(
                pinned.in_connection(&tx, &scope, true),
                Err(MemoryError::Conflict)
            );
            tx.rollback().unwrap();
        }
        capture.request_stop().unwrap();
        assert!(
            pinned.read(&scope).unwrap(),
            "An accepted request may drain under its unchanged owner"
        );
        capture.release_worker(&owner.token).unwrap();
        assert_eq!(pinned.read(&scope), Err(MemoryError::Conflict));
    }
    #[test]
    fn legacy_inventory_requires_verified_image_birth_and_protocol() {
        let (temp, db, _, _) = fixture();
        let conn = raw(&db).unwrap();
        let pid = std::process::id();
        let birth = worker::process_birth(pid).unwrap();
        TEST_PROCESS_IMAGES.with(|images| {
            *images.borrow_mut() = vec![(pid, std::env::current_exe().unwrap())];
        });
        assert!(legacy_clients(&conn).unwrap().is_empty());

        let previous = temp.path().join("previous-runtime.exe");
        let bytes = b"incompatible runtime fixture";
        fs::write(&previous, bytes).unwrap();
        TEST_PROCESS_IMAGES.with(|images| {
            *images.borrow_mut() = vec![(pid, previous.clone())];
        });
        let legacy = legacy_clients(&conn).unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0]["reason"], "unattributed_or_incompatible_runtime");

        let hash = blake3::hash(bytes).to_hex().to_string();
        conn.execute(
            "INSERT INTO lifecycle_clients VALUES('previous-runtime',?,?,1,?,?)",
            params![
                pid,
                birth.to_string(),
                worker::WORKER_PROTOCOL_VERSION,
                hash
            ],
        )
        .unwrap();
        for (saved_birth, protocol, image, accepted) in [
            (birth, worker::WORKER_PROTOCOL_VERSION, hash.as_str(), true),
            (
                birth + 1,
                worker::WORKER_PROTOCOL_VERSION,
                hash.as_str(),
                false,
            ),
            (
                birth,
                worker::WORKER_PROTOCOL_VERSION + 1,
                hash.as_str(),
                false,
            ),
            (
                birth,
                worker::WORKER_PROTOCOL_VERSION,
                "different-image",
                false,
            ),
        ] {
            conn.execute(
                "UPDATE lifecycle_clients SET birth=?,protocol=?,image_hash=?",
                params![saved_birth.to_string(), protocol, image],
            )
            .unwrap();
            assert_eq!(legacy_clients(&conn).unwrap().is_empty(), accepted);
        }

        conn.execute("UPDATE lifecycle_clients SET image_hash=?", [&hash])
            .unwrap();
        assert!(legacy_clients(&conn).unwrap().is_empty());
        assert!(current_clients_clear(&conn).is_err());
        fs::remove_file(previous).unwrap();
        assert_eq!(legacy_clients(&conn).unwrap().len(), 1);

        TEST_PROCESS_IMAGES.with(|images| {
            *images.borrow_mut() = vec![(u32::MAX, PathBuf::new())];
        });
        assert_eq!(
            legacy_clients(&conn).unwrap()[0]["reason"],
            "identity_unavailable"
        );
    }
    #[test]
    fn legacy_inventory_is_thread_local_and_refusal_preserves_data() {
        let (temp, db, scope, _) = fixture();
        let mut store = MemoryStore::open(&db).unwrap();
        let memory = store
            .save(&scope, &input("Preserve on legacy refusal."))
            .unwrap();
        let previous = temp.path().join("previous-runtime.exe");
        fs::write(&previous, b"incompatible runtime fixture").unwrap();
        TEST_PROCESS_IMAGES.with(|images| {
            *images.borrow_mut() = vec![(std::process::id(), previous)];
        });
        assert!(
            thread::spawn(process_images)
                .join()
                .unwrap()
                .unwrap()
                .is_empty()
        );
        let conn = raw(&db).unwrap();
        let before = control(&conn).unwrap();
        assert!(!compatibility(&db).unwrap().compatible);
        assert!(migration_clients_clear(&conn).is_err());
        assert!(prepare_update(&db).is_err());
        assert!(purge_project(&db, &scope, scope.id()).is_err());
        assert_eq!(control(&conn).unwrap(), before);
        assert!(store.get(&scope, &memory.id).unwrap().is_some());

        conn.pragma_update(None, "user_version", 3).unwrap();
        assert!(MemoryStore::open_for_capture(&db).is_err());
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            3
        );
        conn.pragma_update(None, "user_version", super::super::store::SCHEMA_VERSION)
            .unwrap();
        TEST_PROCESS_IMAGES.with(|images| images.borrow_mut().clear());
        let fresh = MemoryStore::open(&db).unwrap();
        assert!(fresh.get(&scope, &memory.id).unwrap().is_some());
        let report = prepare_update(&db).unwrap();
        activate(&db, &report.token).unwrap();
        assert!(compatibility(&db).unwrap().compatible);
    }
    #[test]
    fn ephemeral_ticket_never_writes_registry_but_persistent_store_does() {
        let (_temp, db, a, _) = fixture();
        let conn = raw(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE registry_audit(operation TEXT NOT NULL);
             CREATE TRIGGER audit_registry_insert AFTER INSERT ON lifecycle_clients BEGIN
                 INSERT INTO registry_audit(operation) VALUES('insert');
             END;
             CREATE TRIGGER audit_registry_delete AFTER DELETE ON lifecycle_clients BEGIN
                 INSERT INTO registry_audit(operation) VALUES('delete');
             END;",
        )
        .unwrap();
        let anonymous = MemoryStore::open_for_capture(&db).unwrap();
        let ticket = anonymous.client_ticket();
        assert!(ticket.read(&a).unwrap());
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM lifecycle_clients", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(anonymous);
        drop(ticket);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM registry_audit", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );

        let persistent = MemoryStore::open(&db).unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM lifecycle_clients", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(persistent);
        let audit = conn
            .prepare("SELECT operation FROM registry_audit ORDER BY rowid")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(audit, ["insert", "delete"]);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM lifecycle_clients", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    #[test]
    fn persistent_store_and_mcp_ticket_are_fenced_across_prepare_and_activate() {
        let (_temp, db, a, _) = fixture();
        let mut store = MemoryStore::open(&db).unwrap();
        let memory = store.save(&a, &input("Keep project data.")).unwrap();
        let ticket = store.client_ticket();
        let anonymous = MemoryStore::open_for_capture(&db).unwrap();
        let anonymous_ticket = anonymous.client_ticket();
        assert!(ticket.read(&a).unwrap());
        assert!(anonymous_ticket.read(&a).unwrap());
        let report = prepare_update(&db).unwrap();
        assert!(report.worker_stopped);
        assert!(store.get(&a, &memory.id).is_err());
        assert!(anonymous.get(&a, &memory.id).is_err());
        assert!(
            store
                .save(&a, &input("Blocked maintenance write."))
                .is_err()
        );
        assert!(activate(&db, "incorrect-token").is_err());
        assert_eq!(compatibility(&db).unwrap().state, "maintenance");
        activate(&db, &report.token).unwrap();
        assert!(ticket.read(&a).is_err());
        assert!(anonymous_ticket.read(&a).is_err());
        assert!(store.get(&a, &memory.id).is_err());
        assert!(
            MemoryStore::open(&db)
                .unwrap()
                .get(&a, &memory.id)
                .unwrap()
                .is_some()
        );
    }
    #[test]
    fn purge_is_project_scoped_and_reenable_does_not_revive_old_clients_actors_or_jobs() {
        let (_temp, db, a, b) = fixture();
        let mut store = MemoryStore::open(&db).unwrap();
        let left = store.save(&a, &input("PRIVATE_PROJECT_A")).unwrap();
        let right = store.save(&b, &input("PUBLIC_PROJECT_B")).unwrap();
        let conn = raw(&db).unwrap();
        let anonymous_before_purge = MemoryStore::open_for_capture(&db).unwrap().client_ticket();
        guard_actor(&conn, &a, "old-session", None, true).unwrap();
        bind_job(&conn, &a, "old-job", "old-claim").unwrap();
        assert!(purge_project(&db, &a, b.id()).is_err());
        assert!(store.get(&a, &left.id).unwrap().is_some());
        let report = purge_project(&db, &a, a.id()).unwrap();
        assert!(report.automatic_blocked);
        assert!(anonymous_before_purge.read(&a).is_err());
        assert!(anonymous_before_purge.read(&b).is_err());
        let mut fresh = MemoryStore::open(&db).unwrap();
        assert!(fresh.get(&a, &left.id).unwrap().is_none());
        assert!(fresh.get(&b, &right.id).unwrap().is_some());
        assert!(fresh.save(&a, &input("Blocked purged project.")).is_err());
        let blocked = fresh.client_ticket();
        let untouched = MemoryStore::open(&db).unwrap().client_ticket();
        let anonymous_untouched = MemoryStore::open_for_capture(&db).unwrap().client_ticket();
        assert!(!blocked.read(&a).unwrap());
        reenable_project(&db, &a, a.id()).unwrap();
        assert!(anonymous_untouched.read(&a).is_err());
        assert!(anonymous_untouched.read(&b).unwrap());
        assert!(untouched.read(&a).is_err());
        assert!(untouched.read(&b).unwrap());
        assert!(blocked.read(&a).is_err());
        assert!(guard_actor(&conn, &a, "old-session", None, true).is_err());
        assert!(guard_job(&conn, &a, "old-job", "old-claim").is_err());
        assert!(guard_actor(&conn, &a, "new-session", None, true).unwrap());
        let mut new = MemoryStore::open(&db).unwrap();
        assert!(new.save(&a, &input("Fresh explicit data.")).is_ok());
        let violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(violations, 0);
    }
    #[test]
    fn uninstall_preserves_data_and_foreground_job_generation_cannot_commit_after_upgrade() {
        let (_temp, db, a, _) = fixture();
        let mut store = MemoryStore::open(&db).unwrap();
        let memory = store
            .save(&a, &input("Preserve through uninstall."))
            .unwrap();
        let conn = raw(&db).unwrap();
        bind_job(&conn, &a, "job", "claim").unwrap();
        let prepared = prepare_update(&db).unwrap();
        activate(&db, &prepared.token).unwrap();
        assert!(guard_job(&conn, &a, "job", "claim").is_err());
        assert!(uninstall_assisted(&db).unwrap().data_preserved);
        assert!(MemoryStore::open(&db).unwrap().get(&a, &memory.id).is_err());
        let prepared = prepare_update(&db).unwrap();
        activate(&db, &prepared.token).unwrap();
        assert!(
            MemoryStore::open(&db)
                .unwrap()
                .get(&a, &memory.id)
                .unwrap()
                .is_some()
        );
    }
    #[test]
    fn migration_blocks_live_previous_images_but_respects_generation_and_maintenance_fences() {
        let (_temp, db, _, _) = fixture();
        let conn = raw(&db).unwrap();
        assert!(current_clients_clear(&conn).is_ok());
        let pid = std::process::id();
        let birth = worker::process_birth(pid).unwrap().to_string();
        let generation = control(&conn).unwrap().1;
        conn.execute(
            "INSERT INTO lifecycle_clients VALUES('previous-runtime',?,?,?,2,?)",
            params![pid, birth, generation, "0".repeat(64)],
        )
        .unwrap();
        assert!(current_clients_clear(&conn).is_err());
        conn.execute(
            "UPDATE lifecycle_clients SET birth='0' WHERE token='previous-runtime'",
            [],
        )
        .unwrap();
        assert!(current_clients_clear(&conn).is_ok());
        conn.execute(
            "UPDATE lifecycle_clients SET birth=?,generation=? WHERE token='previous-runtime'",
            params![birth, generation - 1],
        )
        .unwrap();
        assert!(current_clients_clear(&conn).is_ok());
        conn.execute(
            "UPDATE lifecycle_clients SET generation=? WHERE token='previous-runtime'",
            [generation],
        )
        .unwrap();
        conn.execute("UPDATE lifecycle_meta SET state='maintenance'", [])
            .unwrap();
        assert!(current_clients_clear(&conn).is_ok());
    }
    #[test]
    fn a_worker_os_lock_blocks_schema_migration_before_any_ddl() {
        let (_temp, db, _, _) = fixture();
        let conn = raw(&db).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        let lock = worker::WorkerLock::acquire(&db).unwrap().unwrap();
        assert!(matches!(
            MemoryStore::open_for_capture(&db),
            Err(MemoryError::Busy)
        ));
        let version: u32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 2);
        drop(lock);
    }
}
