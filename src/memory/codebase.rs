//! Manual, project-scoped code snapshots. Queries never parse source files.
use super::{
    branches, capture_runtime, codebase_context, codebase_graph, codebase_rust, codebase_syntax,
    events,
    lifecycle::ClientTicket,
    model::{MemoryError, Result},
    scope::Scope,
    store::{MemoryStore, redact_visible},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_GIT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(test)]
pub(crate) mod query_profile {
    use super::*;
    pub(crate) type Stages = BTreeMap<&'static str, (usize, f64)>;
    thread_local! {
        static STAGES: RefCell<Option<Stages>> = const { RefCell::new(None) };
    }
    pub(crate) fn reset() {
        STAGES.with(|stages| *stages.borrow_mut() = Some(BTreeMap::new()));
    }
    pub(crate) fn take() -> Stages {
        STAGES.with(|stages| stages.borrow_mut().take().unwrap_or_default())
    }
    pub(crate) struct Span(&'static str, Instant);
    pub(crate) fn span(name: &'static str) -> Span {
        Span(name, Instant::now())
    }
    impl Drop for Span {
        fn drop(&mut self) {
            STAGES.with(|stages| {
                if let Some(stages) = stages.borrow_mut().as_mut() {
                    let entry = stages.entry(self.0).or_default();
                    entry.0 += 1;
                    entry.1 += self.1.elapsed().as_secs_f64() * 1000.0;
                }
            });
        }
    }
}

#[path = "codebase_incremental.rs"]
mod incremental;
pub use incremental::CodebaseRuntime;
#[cfg(test)]
pub use incremental::{pending, request};
pub(super) use incremental::{pending_on, request_in_transaction};

fn default_limit() -> usize {
    10
}

fn default_depth() -> usize {
    2
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum CodeRequest {
    Status {},
    Context {
        query: String,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    Impact {
        file: String,
        symbol: String,
        #[serde(default = "default_depth")]
        depth: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    },
}

pub(super) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE codebase_state(
            project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
            generation INTEGER NOT NULL, branch TEXT, branch_generation INTEGER NOT NULL,
            head TEXT, policy_hash TEXT NOT NULL, file_count INTEGER NOT NULL,
            analyzed_files INTEGER NOT NULL, indexed_at INTEGER NOT NULL);
         CREATE TABLE codebase_files(
            project_id TEXT NOT NULL REFERENCES codebase_state(project_id) ON DELETE CASCADE,
            path TEXT NOT NULL, hash TEXT NOT NULL, diagnostic TEXT,
            PRIMARY KEY(project_id,path)) WITHOUT ROWID;
         CREATE TABLE codebase_symbols(
            project_id TEXT NOT NULL, path TEXT NOT NULL, ordinal INTEGER NOT NULL,
            name TEXT NOT NULL, qualified_name TEXT NOT NULL, kind TEXT NOT NULL,
            signature TEXT NOT NULL, start_line INTEGER NOT NULL, end_line INTEGER NOT NULL,
            PRIMARY KEY(project_id,path,ordinal),
            FOREIGN KEY(project_id,path) REFERENCES codebase_files(project_id,path) ON DELETE CASCADE)
            WITHOUT ROWID;
         CREATE INDEX codebase_symbol_name ON codebase_symbols(project_id,name);
         CREATE INDEX codebase_symbol_qualified ON codebase_symbols(project_id,qualified_name);
         CREATE TABLE codebase_references(
            project_id TEXT NOT NULL, source_path TEXT NOT NULL, source_line INTEGER NOT NULL,
            target_path TEXT NOT NULL, target_name TEXT NOT NULL, kind TEXT NOT NULL,
            PRIMARY KEY(project_id,source_path,source_line,target_path,target_name,kind),
            FOREIGN KEY(project_id,source_path) REFERENCES codebase_files(project_id,path) ON DELETE CASCADE)
            WITHOUT ROWID;
         CREATE INDEX codebase_reference_incoming ON codebase_references(project_id,target_path,target_name);
         CREATE INDEX codebase_reference_outgoing ON codebase_references(project_id,source_path);",
    )?;
    Ok(())
}

pub(super) fn purge(conn: &Connection, scope: &Scope) -> Result<BTreeMap<String, i64>> {
    let mut counts = incremental::purge(conn, scope)?;
    counts.extend(codebase_graph::purge(conn, scope)?);
    counts.extend(codebase_context::purge(conn, scope)?);
    for table in [
        "codebase_references",
        "codebase_symbols",
        "codebase_files",
        "codebase_state",
    ] {
        let count = conn.execute(
            &format!("DELETE FROM {table} WHERE project_id=?"),
            [scope.id()],
        )?;
        counts.insert(table.into(), count as i64);
    }
    Ok(counts)
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Stamp {
    branch: Option<String>,
    branch_generation: i64,
    head: Option<String>,
    policy_hash: String,
}

#[derive(Clone)]
struct IndexedFile {
    path: String,
    hash: String,
    symbols: Vec<codebase_rust::Symbol>,
    modules: Vec<codebase_rust::ModuleDecl>,
    imports: Vec<codebase_rust::Import>,
    references: Vec<codebase_rust::Reference>,
    diagnostic: Option<String>,
}

pub struct CodebaseStore {
    conn: Connection,
    ticket: ClientTicket,
    db: PathBuf,
    cancelled: Arc<AtomicBool>,
}

#[cfg(test)]
fn git(scope: &Scope, args: &[&str], allow_missing: bool) -> Result<Vec<u8>> {
    git_cancellable(scope, args, allow_missing, None)
}

fn git_cancellable(
    scope: &Scope,
    args: &[&str],
    allow_missing: bool,
    cancelled: Option<&AtomicBool>,
) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(scope.root())
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|_| MemoryError::ScopeUnavailable)?;
    let stdout = child.stdout.take().ok_or(MemoryError::Storage)?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(MAX_GIT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let started = Instant::now();
    let exit = loop {
        if let Some(exit) = child.try_wait().map_err(|_| MemoryError::Storage)? {
            break exit;
        }
        if started.elapsed() >= GIT_TIMEOUT
            || cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(MemoryError::Busy);
        }
        thread::sleep(Duration::from_millis(5));
    };
    let bytes = reader
        .join()
        .map_err(|_| MemoryError::Storage)?
        .map_err(|_| MemoryError::Storage)?;
    if bytes.len() as u64 > MAX_GIT_BYTES {
        return Err(MemoryError::InvalidInput(
            "Git output exceeds the code index budget.",
        ));
    }
    if !exit.success() && !(allow_missing && exit.code() == Some(1) && bytes.is_empty()) {
        return Err(MemoryError::ScopeUnavailable);
    }
    Ok(bytes)
}

fn policy(scope: &Scope) -> Result<(IndexPolicy, String)> {
    #[cfg(test)]
    let _profile = query_profile::span("policy");
    let capture = capture_runtime::load_policy(scope)
        .map_err(|_| MemoryError::InvalidInput("Code index policy is unavailable or invalid."))?;
    let code = load_codebase_policy(scope)?;
    let include = path_patterns(&code.include_paths)?;
    let exclude = path_patterns(&code.exclude_paths)?;
    let encoded = serde_json::to_vec(&json!({
        "enabled":capture.enabled && code.enabled,"capture_exclude_paths":capture.exclude_paths,
        "include_paths":code.include_paths,"exclude_paths":code.exclude_paths,"syntax_version":3
    }))
    .map_err(|_| MemoryError::Storage)?;
    Ok((
        IndexPolicy {
            enabled: capture.enabled && code.enabled,
            capture,
            include,
            exclude,
        },
        blake3::hash(&encoded).to_hex().to_string(),
    ))
}
struct IndexPolicy {
    enabled: bool,
    capture: events::CapturePolicy,
    include: globset::GlobSet,
    exclude: globset::GlobSet,
}
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CodebasePolicy {
    enabled: bool,
    include_paths: Vec<String>,
    exclude_paths: Vec<String>,
}
impl Default for CodebasePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            include_paths: vec![],
            exclude_paths: vec![],
        }
    }
}
fn path_patterns(patterns: &[String]) -> Result<globset::GlobSet> {
    let invalid = || {
        MemoryError::InvalidInput(
            "Codebase paths need at most 128 relative glob patterns of 1..4096 bytes.",
        )
    };
    if patterns.len() > 128 {
        return Err(invalid());
    }
    let mut set = globset::GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.replace('\\', "/");
        if pattern.is_empty()
            || pattern.len() > 4096
            || pattern.starts_with('/')
            || pattern.contains(':')
            || pattern.chars().any(char::is_control)
            || pattern.split('/').any(|part| part == "..")
        {
            return Err(invalid());
        }
        set.add(
            globset::GlobBuilder::new(&pattern)
                .literal_separator(true)
                .case_insensitive(cfg!(windows))
                .build()
                .map_err(|_| invalid())?,
        );
    }
    set.build().map_err(|_| invalid())
}
fn load_codebase_policy(scope: &Scope) -> Result<CodebasePolicy> {
    let invalid = || MemoryError::InvalidInput("Invalid codebase configuration.");
    let file = match fs::File::open(scope.root().join(".codex/memory.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CodebasePolicy {
                enabled: scope.root().join(".git").exists(),
                ..Default::default()
            });
        }
        Err(_) => return Err(MemoryError::Storage),
    };
    let mut bytes = Vec::new();
    file.take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| MemoryError::Storage)?;
    if bytes.len() > 64 * 1024 {
        return Err(invalid());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    match value.get("codebase") {
        Some(value) => {
            serde_json::from_value::<CodebasePolicy>(value.clone()).map_err(|_| invalid())
        }
        None => Ok(CodebasePolicy {
            enabled: scope.root().join(".git").exists(),
            ..Default::default()
        }),
    }
}
#[cfg(test)]
fn load_enabled(scope: &Scope) -> Result<bool> {
    Ok(policy(scope)?.0.enabled)
}
fn automatic_enabled(scope: &Scope) -> Result<bool> {
    Ok(policy(scope)?.0.enabled
        && super::context::load_policy(scope)?.enabled
        && super::env_var("CDX_MEM_CAPTURE").as_deref() != Ok("0")
        && super::env_var("CDX_MEM_OBSERVER").as_deref() != Ok("1"))
}
/// Query only a complete recent snapshot; hook callers already own the connection.
pub(super) fn automatic_hints(
    conn: &Connection,
    scope: &Scope,
    prompt: &str,
    limit: usize,
) -> Result<Vec<Value>> {
    if !(1..=3).contains(&limit)
        || prompt.trim().is_empty()
        || prompt.len() > 4096
        || prompt
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
        || redact_visible(prompt).1
        || !automatic_enabled(scope)?
        || !super::lifecycle::guard_current(conn, scope, false)?
        || !incremental::automatic_ready(conn, scope)?
    {
        return Ok(Vec::new());
    }
    let (capture_policy, _) = policy(scope)?;
    let saved: Option<Stamp> = conn
        .query_row(
            "SELECT branch,branch_generation,head,policy_hash FROM codebase_state WHERE project_id=?",
            [scope.id()],
            |row| Ok(Stamp { branch: row.get(0)?, branch_generation: row.get(1)?, head: row.get(2)?, policy_hash: row.get(3)? }),
        )
        .optional()?;
    let cancelled = AtomicBool::new(false);
    let current = || incremental::stamp_on(conn, scope, &cancelled);
    if saved.as_ref() != Some(&current()?) {
        return Ok(Vec::new());
    }
    let candidates = codebase_context::automatic_hints(conn, scope, prompt, limit)?;
    let mut hints = Vec::new();
    for candidate in candidates.into_iter().take(limit) {
        let Some(path) = candidate["path"].as_str() else {
            continue;
        };
        if !allowed_path(path, &capture_policy) {
            continue;
        }
        let Some(full) = regular_path(scope, path) else {
            continue;
        };
        if incremental::indexed_path_current(conn, scope, path, &full)? {
            hints.push(candidate);
        }
    }
    if !automatic_enabled(scope)?
        || saved.as_ref() != Some(&current()?)
        || !incremental::automatic_ready(conn, scope)?
    {
        return Ok(Vec::new());
    }
    Ok(hints)
}

pub(super) struct AutomaticBudget(Arc<Mutex<Option<(Instant, usize)>>>);
impl AutomaticBudget {
    pub(super) fn install(conn: &mut Connection) -> Result<Self> {
        let state = Arc::new(Mutex::new(None::<(Instant, usize)>));
        let callback = state.clone();
        conn.progress_handler(
            1000,
            Some(move || {
                let Ok(mut state) = callback.lock() else {
                    return true;
                };
                let Some((deadline, remaining)) = state.as_mut() else {
                    return false;
                };
                *remaining = remaining.saturating_sub(1);
                *remaining == 0 || Instant::now() >= *deadline
            }),
        )?;
        Ok(Self(state))
    }
    pub(super) fn run<T>(&self, budget: Duration, query: impl FnOnce() -> Result<T>) -> Result<T> {
        *self.0.lock().map_err(|_| MemoryError::Storage)? = Some((Instant::now() + budget, 100));
        let result = query();
        *self.0.lock().map_err(|_| MemoryError::Storage)? = None;
        result
    }
    pub(super) fn clear(self, conn: &mut Connection) -> Result<()> {
        conn.progress_handler(0, None::<fn() -> bool>)?;
        Ok(())
    }
}
impl Drop for AutomaticBudget {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.lock() {
            *state = None;
        }
    }
}
fn stamp(conn: &Connection, scope: &Scope, policy_hash: String) -> Result<Stamp> {
    #[cfg(test)]
    let _profile = query_profile::span("stamp");
    if Scope::resolve(scope.root())?.id() != scope.id() || !scope.root().join(".git").exists() {
        return Err(MemoryError::ScopeUnavailable);
    }
    let branch = branches::bind(conn, scope)?.current;
    let (current_branch, head) = branches::tree_head(scope)?;
    if current_branch != branch {
        return Err(MemoryError::Conflict);
    }
    Ok(Stamp {
        branch_generation: branches::generation(conn, scope.id(), branch.as_deref())?,
        branch,
        head,
        policy_hash,
    })
}

fn allowed_path(path: &str, policy: &IndexPolicy) -> bool {
    if path.is_empty()
        || path.len() > 4096
        || path.chars().any(char::is_control)
        || Path::new(path)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || events::sensitive_target(&json!({"files":[path]}), &policy.capture)
        || redact_visible(path).1
        || (!policy.include.is_empty() && !policy.include.is_match(path))
        || policy.exclude.is_match(path)
    {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if lower.split('/').any(|part| {
        matches!(
            part,
            ".git"
                | "target"
                | "node_modules"
                | ".cache"
                | "__pycache__"
                | "dist"
                | "build"
                | ".next"
                | ".nuxt"
                | ".venv"
                | "obj"
        )
    }) {
        return false;
    }
    !lower.ends_with(".generated.rs") && !lower.ends_with(".g.cs")
}

fn regular_path(scope: &Scope, relative: &str) -> Option<PathBuf> {
    #[cfg(test)]
    let _profile = query_profile::span("regular_path");
    let mut full = scope.root().to_owned();
    for part in Path::new(relative).components() {
        let Component::Normal(part) = part else {
            return None;
        };
        full.push(part);
        let metadata = fs::symlink_metadata(&full).ok()?;
        if metadata.file_type().is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return None;
            }
        }
    }
    let canonical = full.canonicalize().ok()?;
    (canonical.starts_with(scope.root()) && full.is_file()).then_some(canonical)
}

type ValidatedPath = (PathBuf, u64, SystemTime);

fn validated_path(scope: &Scope, relative: &str, policy: &IndexPolicy) -> Option<ValidatedPath> {
    if !allowed_path(relative, policy) {
        return None;
    }
    let full = regular_path(scope, relative)?;
    let metadata = full.metadata().ok()?;
    metadata
        .is_file()
        .then_some((full, metadata.len(), metadata.modified().ok()?))
}

fn revalidate_context_paths(
    scope: &Scope,
    policy: &IndexPolicy,
    checked: &BTreeMap<String, Option<ValidatedPath>>,
    result: &Value,
) -> Result<()> {
    #[cfg(test)]
    let _profile = query_profile::span("context_final_revalidation");
    for row in result["results"].as_array().ok_or(MemoryError::Storage)? {
        let path = row["path"].as_str().ok_or(MemoryError::Storage)?;
        let Some(Some(previous)) = checked.get(path) else {
            return Err(MemoryError::Conflict);
        };
        if validated_path(scope, path, policy).as_ref() != Some(previous) {
            return Err(MemoryError::Conflict);
        }
    }
    Ok(())
}

fn read_file(path: &Path) -> Option<Vec<u8>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // Open the reparse point itself if the leaf was swapped.
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
        if metadata.file_attributes() & 0x400 != 0 {
            return None;
        }
        let mut name = vec![0u16; 32768];
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                name.as_mut_ptr(),
                name.len() as u32,
                0,
            )
        } as usize;
        if length == 0 || length >= name.len() {
            return None;
        }
        let opened = PathBuf::from(String::from_utf16(&name[..length]).ok()?);
        if opened != path {
            return None;
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE_BYTES && !bytes.contains(&0)).then_some(bytes)
}

pub(super) fn module_name(path: &str) -> String {
    let path = path.strip_prefix("src/").unwrap_or(path);
    let path = path.strip_suffix(".rs").unwrap_or(path);
    let mut parts = path.split('/').collect::<Vec<_>>();
    if parts.last() == Some(&"mod") || (parts.len() == 1 && matches!(parts[0], "lib" | "main")) {
        parts.pop();
    }
    parts.join("::")
}

impl CodebaseStore {
    pub fn open(db: &Path) -> Result<Self> {
        let store = MemoryStore::open(db)?;
        let ticket = store.client_ticket();
        Ok(Self {
            conn: store.into_connection(),
            ticket,
            db: db.to_owned(),
            cancelled: Arc::new(AtomicBool::new(false)),
        })
    }

    #[cfg(test)]
    pub fn for_client(db: &Path, ticket: ClientTicket) -> Result<Self> {
        #[cfg(test)]
        let _profile = query_profile::span("for_client");
        Ok(Self {
            conn: MemoryStore::open_for_client(db)?.into_connection(),
            ticket,
            db: db.to_owned(),
            cancelled: Arc::new(AtomicBool::new(false)),
        })
    }

    #[cfg(test)]
    fn prepare(&mut self, scope: &Scope) -> Result<(Stamp, Vec<IndexedFile>, usize)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !self.ticket.in_connection(&tx, scope, true)? {
            return Err(MemoryError::Conflict);
        }
        let (policy, policy_hash) = policy(scope)?;
        if !policy.enabled {
            return Err(MemoryError::InvalidInput(
                "Code indexing is disabled by capture policy.",
            ));
        }
        let before = stamp(&tx, scope, policy_hash)?;
        tx.commit()?;
        let listed = git(
            scope,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
            false,
        )?;
        let staged = git(scope, &["ls-files", "--stage", "-z"], false)?;
        let mut links = BTreeSet::new();
        for entry in staged.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
            if (entry.starts_with(b"120000 ") || entry.starts_with(b"160000 "))
                && let Some(tab) = entry.iter().position(|b| *b == b'\t')
                && let Ok(path) = std::str::from_utf8(&entry[tab + 1..])
            {
                links.insert(path.to_owned());
            }
        }
        let paths = listed
            .split(|b| *b == 0)
            .filter(|path| !path.is_empty())
            .filter_map(|path| std::str::from_utf8(path).ok())
            .collect::<BTreeSet<_>>();
        let mut files = Vec::new();
        let mut skipped = 0;
        for path in paths {
            if !allowed_path(path, &policy)
                || links
                    .iter()
                    .any(|link| path == link || path.starts_with(&format!("{link}/")))
            {
                skipped += 1;
                continue;
            }
            let Some(full) = regular_path(scope, path) else {
                skipped += 1;
                continue;
            };
            let Some(bytes) = read_file(&full) else {
                skipped += 1;
                continue;
            };
            let Ok(source) = std::str::from_utf8(&bytes) else {
                skipped += 1;
                continue;
            };
            let parsed = codebase_syntax::parse(path, source);
            files.push(IndexedFile {
                path: path.into(),
                hash: blake3::hash(&bytes).to_hex().to_string(),
                symbols: parsed.symbols,
                modules: parsed.modules,
                imports: parsed.imports,
                references: parsed.references,
                diagnostic: parsed.diagnostic,
            });
        }
        Ok((before, files, skipped))
    }

    #[cfg(test)]
    fn publish(
        &mut self,
        scope: &Scope,
        before: Stamp,
        files: Vec<IndexedFile>,
        skipped: usize,
    ) -> Result<Value> {
        if !self.ticket.in_connection(&self.conn, scope, true)? {
            return Err(MemoryError::Conflict);
        }
        let inputs: Vec<_> = files
            .iter()
            .map(|file| codebase_graph::InputFile {
                path: &file.path,
                symbols: &file.symbols,
                modules: &file.modules,
                imports: &file.imports,
                references: &file.references,
            })
            .collect();
        let graph = codebase_graph::prepare(scope.root(), &inputs)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !self.ticket.in_connection(&tx, scope, true)? {
            return Err(MemoryError::Conflict);
        }
        let (policy, policy_hash) = policy(scope)?;
        if !policy.enabled || stamp(&tx, scope, policy_hash)? != before {
            return Err(MemoryError::Conflict);
        }
        let previous: i64 = tx
            .query_row(
                "SELECT generation FROM codebase_state WHERE project_id=?",
                [scope.id()],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let generation = previous.checked_add(1).ok_or(MemoryError::Conflict)?;
        purge(&tx, scope)?;
        let analyzed = files
            .iter()
            .filter(|file| codebase_syntax::supported(&file.path))
            .count();
        let mut symbols = 0;
        tx.execute(
            "INSERT INTO codebase_state VALUES(?,?,?,?,?,?,?,?,unixepoch())",
            params![
                scope.id(),
                generation,
                before.branch,
                before.branch_generation,
                before.head,
                before.policy_hash,
                files.len() as i64,
                analyzed as i64
            ],
        )?;
        for file in &files {
            if !allowed_path(&file.path, &policy) || regular_path(scope, &file.path).is_none() {
                return Err(MemoryError::Conflict);
            }
            tx.execute(
                "INSERT INTO codebase_files VALUES(?,?,?,?)",
                params![scope.id(), file.path, file.hash, file.diagnostic],
            )?;
            for (ordinal, symbol) in file.symbols.iter().enumerate() {
                let qualified_name = graph
                    .qualified_names
                    .get(&(file.path.clone(), ordinal))
                    .unwrap_or(&symbol.qualified_name);
                if redact_visible(&symbol.name).1 || redact_visible(qualified_name).1 {
                    continue;
                }
                let signature = redact_visible(&symbol.signature).0;
                tx.execute(
                    "INSERT INTO codebase_symbols VALUES(?,?,?,?,?,?,?,?,?)",
                    params![
                        scope.id(),
                        file.path,
                        ordinal as i64,
                        symbol.name,
                        qualified_name,
                        symbol.kind,
                        signature,
                        symbol.start_line as i64,
                        symbol.end_line as i64
                    ],
                )?;
                symbols += 1;
            }
        }
        codebase_graph::publish(&tx, scope, generation, &graph)?;
        codebase_context::publish(&tx, scope, generation)?;
        tx.commit()?;
        Ok(
            json!({"state":"ready","generation":generation,"files":files.len(),"symbols":symbols,"analyzed_files":analyzed,"skipped_files":skipped,"branch":before.branch,"head":before.head}),
        )
    }

    pub fn index(&mut self, scope: &Scope) -> Result<Value> {
        incremental::index(self, scope)
    }

    fn state(conn: &Connection, ticket: &ClientTicket, scope: &Scope) -> Result<Value> {
        let state = Self::snapshot_state(conn, ticket, scope, true)?;
        incremental::decorate_status(conn, scope, state)
    }

    fn query_state(conn: &Connection, ticket: &ClientTicket, scope: &Scope) -> Result<Value> {
        #[cfg(test)]
        let _profile = query_profile::span("query_state");
        let state = Self::snapshot_state(conn, ticket, scope, false)?;
        incremental::decorate_status(conn, scope, state)
    }

    fn snapshot_state(
        conn: &Connection,
        ticket: &ClientTicket,
        scope: &Scope,
        include_symbol_count: bool,
    ) -> Result<Value> {
        if !ticket.in_connection(conn, scope, false)? {
            return Ok(json!({"state":"blocked","analyzed_files":0}));
        }
        let (policy, policy_hash) = policy(scope)?;
        if !policy.enabled {
            return Ok(json!({"state":"disabled","analyzed_files":0}));
        }
        if !scope.root().join(".git").exists() {
            return Ok(json!({"state":"unavailable","reason":"git_required","analyzed_files":0}));
        }
        let now = stamp(conn, scope, policy_hash)?;
        let saved = conn.query_row("SELECT generation,branch,branch_generation,head,policy_hash,file_count,analyzed_files,indexed_at FROM codebase_state WHERE project_id=?",[scope.id()],|r|Ok((r.get::<_,i64>(0)?,Stamp{branch:r.get(1)?,branch_generation:r.get(2)?,head:r.get(3)?,policy_hash:r.get(4)?},r.get::<_,i64>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?))).optional()?;
        let Some((generation, old, files, analyzed, at)) = saved else {
            return Ok(json!({"state":"missing","analyzed_files":0}));
        };
        if now != old {
            let reason =
                if now.branch != old.branch || now.branch_generation != old.branch_generation {
                    "branch_changed"
                } else if now.head != old.head {
                    "commit_changed"
                } else {
                    "policy_changed"
                };
            return Ok(json!({"state":"stale","reason":reason,"analyzed_files":0}));
        }
        let mut result = json!({"state":"ready","generation":generation,"files":files,"last_index_analyzed_files":analyzed,"indexed_at":at,"branch":old.branch,"head":old.head,"analyzed_files":0});
        if include_symbol_count {
            result["symbols"] = json!(conn.query_row(
                "SELECT COUNT(*) FROM codebase_symbols WHERE project_id=?",
                [scope.id()],
                |row| row.get::<_, i64>(0)
            )?);
        }
        Ok(result)
    }

    #[cfg(test)]
    pub fn status(&mut self, scope: &Scope) -> Result<Value> {
        Self::status_on(&mut self.conn, &self.ticket, scope)
    }

    fn status_on(conn: &mut Connection, ticket: &ClientTicket, scope: &Scope) -> Result<Value> {
        let tx = conn.transaction()?;
        let state = Self::state(&tx, ticket, scope)?;
        tx.commit()?;
        Ok(state)
    }

    pub fn query(&mut self, scope: &Scope, request: &CodeRequest) -> Result<Value> {
        Self::query_on(&mut self.conn, &self.ticket, scope, request)
    }

    pub(super) fn query_on(
        conn: &mut Connection,
        ticket: &ClientTicket,
        scope: &Scope,
        request: &CodeRequest,
    ) -> Result<Value> {
        let lookup = |conn: &mut Connection| match request {
            CodeRequest::Status {} => Self::status_on(conn, ticket, scope),
            CodeRequest::Context { query, limit } => {
                Self::context_on(conn, ticket, scope, query, *limit)
            }
            CodeRequest::Impact {
                file,
                symbol,
                depth,
                limit,
            } => Self::impact_on(conn, ticket, scope, file, symbol, *depth, *limit),
        };
        let result = lookup(conn)?;
        if !matches!(request, CodeRequest::Status {})
            && result["reason"] == "reconciliation_pending"
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM capture_worker_control
                 WHERE id=1 AND enabled=1 AND stop_requested=0 AND token IS NOT NULL)",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            // Give a short refresh one chance to finish outside the read transaction.
            thread::sleep(Duration::from_secs(1));
            return lookup(conn);
        }
        Ok(result)
    }

    #[cfg(test)]
    pub fn impact(
        &mut self,
        scope: &Scope,
        file: &str,
        symbol: &str,
        depth: usize,
        limit: usize,
    ) -> Result<Value> {
        Self::impact_on(
            &mut self.conn,
            &self.ticket,
            scope,
            file,
            symbol,
            depth,
            limit,
        )
    }

    fn impact_on(
        conn: &mut Connection,
        ticket: &ClientTicket,
        scope: &Scope,
        file: &str,
        symbol: &str,
        depth: usize,
        limit: usize,
    ) -> Result<Value> {
        #[cfg(test)]
        let _profile = query_profile::span("impact_total");
        let file = file.replace('\\', "/");
        let file = file.strip_prefix("./").unwrap_or(&file);
        if file.is_empty()
            || file.len() > 4096
            || file.chars().any(char::is_control)
            || Path::new(file)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            || !(1..=2).contains(&depth)
            || !(1..=20).contains(&limit)
            || symbol.trim().is_empty()
            || symbol.len() > 4096
            || symbol.chars().any(char::is_control)
        {
            return Err(MemoryError::InvalidInput("Invalid code impact arguments."));
        }
        let tx = conn.transaction()?;
        let state = Self::query_state(&tx, ticket, scope)?;
        if state["state"] != "ready" {
            tx.commit()?;
            return Ok(json!({
                "state": state["state"], "reason": state.get("reason"),
                "callers": [], "imports": [], "name_references": [],
                "uncertain": [], "related_tests": [],
                "examined_edges": 0, "truncated": false, "analyzed_files": 0
            }));
        }
        let (policy, _) = policy(scope)?;
        if !allowed_path(file, &policy) {
            return Err(MemoryError::InvalidInput("Invalid code impact path."));
        }
        let allowed =
            |path: &str| allowed_path(path, &policy) && regular_path(scope, path).is_some();
        let result =
            codebase_graph::impact(&tx, scope, file, symbol.trim(), depth, limit, &allowed)?;
        if Self::query_state(&tx, ticket, scope)? != state {
            return Err(MemoryError::Conflict);
        }
        if serde_json::to_vec(&result)
            .map_err(|_| MemoryError::Storage)?
            .len()
            > MAX_RESULT_BYTES
        {
            return Err(MemoryError::InvalidInput(
                "Code impact output exceeds the budget.",
            ));
        }
        tx.commit()?;
        Ok(result)
    }

    #[cfg(test)]
    pub fn context(&mut self, scope: &Scope, query: &str, limit: usize) -> Result<Value> {
        Self::context_on(&mut self.conn, &self.ticket, scope, query, limit)
    }

    fn context_on(
        conn: &mut Connection,
        ticket: &ClientTicket,
        scope: &Scope,
        query: &str,
        limit: usize,
    ) -> Result<Value> {
        #[cfg(test)]
        let _profile = query_profile::span("context_total");
        if !(1..=15).contains(&limit)
            || query.trim().is_empty()
            || query.len() > 4096
            || query.chars().any(char::is_control)
            || redact_visible(query).1
        {
            return Err(MemoryError::InvalidInput(
                "Code context needs a nonempty query and a limit from 1 to 15.",
            ));
        }
        let query = query.trim();
        let path = codebase_context::query_path(query);
        let query = format!("{}{}", path.replace('\\', "/"), &query[path.len()..]);
        let query = query.strip_prefix("./").unwrap_or(&query);
        let path = codebase_context::query_path(query);
        if path.contains('/')
            && !path.chars().any(char::is_whitespace)
            && Path::new(path)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(MemoryError::InvalidInput(
                "Code context needs a project-relative path.",
            ));
        }
        let tx = conn.transaction()?;
        let state = Self::query_state(&tx, ticket, scope)?;
        if state["state"] != "ready" {
            tx.commit()?;
            return Ok(json!({"state":state["state"],"reason":state.get("reason"),
                "results":[],"truncated":false,"analyzed_files":0}));
        }
        let (policy, _) = policy(scope)?;
        let checked = RefCell::new(BTreeMap::new());
        let allowed = |path: &str| {
            #[cfg(test)]
            let _profile = query_profile::span("allowed");
            if let Some(previous) = checked.borrow().get(path) {
                return Option::is_some(previous);
            }
            let validation = validated_path(scope, path, &policy);
            let valid = validation.is_some();
            checked.borrow_mut().insert(path.to_owned(), validation);
            valid
        };
        let result = {
            #[cfg(test)]
            let _profile = query_profile::span("context_selection");
            codebase_context::context(&tx, scope, query, limit, &allowed)?
        };
        revalidate_context_paths(scope, &policy, &checked.borrow(), &result)?;
        if Self::query_state(&tx, ticket, scope)? != state {
            return Err(MemoryError::Conflict);
        }
        if serde_json::to_vec(&result)
            .map_err(|_| MemoryError::Storage)?
            .len()
            > MAX_RESULT_BYTES
        {
            return Err(MemoryError::Storage);
        }
        tx.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resident_connection_matches_wrappers_and_preserves_transactions_and_ticket() {
        let f = Fixture::new();
        let other = Fixture::new();
        f.write("src/lib.rs", "pub fn resident_target() {}\n");
        other.write("src/lib.rs", "pub fn other_scope_target() {}\n");
        let mut indexer = f.store();
        indexer.index(&f.scope).unwrap();
        indexer.index(&other.scope).unwrap();
        drop(indexer);
        let mut memory = MemoryStore::open(&f.db).unwrap();
        let input = |title: &str| super::super::model::SaveInput {
            title: title.into(),
            text: "The resident connection keeps code and memory operations fenced.".into(),
            ..Default::default()
        };
        let first = memory.save(&f.scope, &input("before code")).unwrap();
        let other_memory = memory.save(&other.scope, &input("scope B only")).unwrap();
        let request = CodeRequest::Context {
            query: "resident_target".into(),
            limit: 3,
        };
        let other_request = CodeRequest::Context {
            query: "other_scope_target".into(),
            limit: 3,
        };
        assert!(memory.get(&f.scope, &first.id).unwrap().is_some());
        let other_code = memory.code_query(&other.scope, &other_request).unwrap();
        assert_eq!(other_code["results"][0]["name"], "other_scope_target");
        assert!(!other_code.to_string().contains(&first.id));
        assert!(memory.get(&f.scope, &first.id).unwrap().is_some());
        assert!(
            memory
                .get(&other.scope, &other_memory.id)
                .unwrap()
                .is_some()
        );
        assert!(memory.get(&f.scope, &other_memory.id).unwrap().is_none());
        assert!(memory.get(&other.scope, &first.id).unwrap().is_none());
        let own_code = memory.code_query(&f.scope, &request).unwrap();
        assert_eq!(own_code["results"][0]["name"], "resident_target");
        assert!(!own_code.to_string().contains(&other_memory.id));
        assert!(
            memory
                .get(&other.scope, &other_memory.id)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            memory.code_query(&other.scope, &other_request).unwrap(),
            other_code
        );
        let expected = f.store().query(&f.scope, &request).unwrap();
        assert_eq!(memory.code_query(&f.scope, &request).unwrap(), expected);
        assert!(memory.get(&f.scope, &first.id).unwrap().is_some());
        let second = memory.save(&f.scope, &input("after code")).unwrap();
        assert!(memory.get(&f.scope, &second.id).unwrap().is_some());
        let invalid = CodeRequest::Impact {
            file: ".env".into(),
            symbol: "resident_target".into(),
            depth: 1,
            limit: 3,
        };
        assert!(matches!(
            memory.code_query(&f.scope, &invalid),
            Err(MemoryError::InvalidInput(_))
        ));
        // Starting another memory transaction proves the resident connection
        // was returned in autocommit after both the successful and error paths.
        memory.save(&f.scope, &input("after code error")).unwrap();
        let mut conn = MemoryStore::open_for_client(&f.db)
            .unwrap()
            .into_connection();
        let ticket = memory.client_ticket();
        for request in [&request, &CodeRequest::Status {}] {
            assert!(conn.is_autocommit());
            assert_eq!(
                CodebaseStore::query_on(&mut conn, &ticket, &f.scope, request).unwrap(),
                f.store().query(&f.scope, request).unwrap()
            );
            assert!(conn.is_autocommit());
        }
        assert!(CodebaseStore::query_on(&mut conn, &ticket, &f.scope, &invalid).is_err());
        assert!(conn.is_autocommit());
        conn.execute("INSERT INTO lifecycle_projects VALUES(?,2,0) ON CONFLICT(project_id) DO UPDATE SET generation=2,blocked=0", [f.scope.id()]).unwrap();
        assert!(matches!(
            memory.code_query(&f.scope, &CodeRequest::Status {}),
            Err(MemoryError::Conflict)
        ));
        assert!(matches!(
            CodebaseStore::query_on(&mut conn, &ticket, &f.scope, &CodeRequest::Status {}),
            Err(MemoryError::Conflict)
        ));
        assert!(conn.is_autocommit());
    }

    #[test]
    #[ignore = "manual component timing for an explicitly marked private DB copy"]
    fn ready_query_component_profile_for_private_fixture() {
        let sandbox = fs::canonicalize(
            std::env::var_os("CDX_MEM_TEST_CODEBASE_PROFILE_SANDBOX")
                .expect("explicit private sandbox required"),
        )
        .unwrap();
        let database = fs::canonicalize(
            std::env::var_os("CDX_MEM_TEST_CODEBASE_PROFILE_DB")
                .expect("explicit private DB copy required"),
        )
        .unwrap();
        assert_eq!(database.parent(), Some(sandbox.as_path()));
        assert_eq!(
            database.file_name().and_then(|name| name.to_str()),
            Some("profile-memory.sqlite3")
        );
        let marker: Value =
            serde_json::from_slice(&fs::read(sandbox.join("profile-fixture.json")).unwrap())
                .unwrap();
        assert_eq!(marker["allow_test_only_query_profile"], true);
        assert_eq!(
            fs::canonicalize(marker["database"].as_str().unwrap()).unwrap(),
            database
        );
        let scope = Scope::resolve(Path::new(
            &std::env::var_os("CDX_MEM_TEST_CODEBASE_PROFILE_ROOT")
                .expect("explicit fixture root required"),
        ))
        .unwrap();
        assert!(!database.starts_with(scope.root()));
        assert_eq!(marker["project_id"], scope.id());
        let cases_path = fs::canonicalize(marker["cases_file"].as_str().unwrap()).unwrap();
        assert_eq!(cases_path.parent(), Some(sandbox.as_path()));
        let cases: Vec<Value> = serde_json::from_slice(&fs::read(cases_path).unwrap()).unwrap();
        assert!(!cases.is_empty() && cases.len() <= 16);
        let parent = MemoryStore::open(&database).unwrap();
        let ticket = parent.client_ticket();
        for mode in ["legacy_registered", "retained_client"] {
            for repetition in 0..3 {
                for (index, arguments) in cases.iter().enumerate() {
                    let request: CodeRequest = serde_json::from_value(arguments.clone()).unwrap();
                    query_profile::reset();
                    let start = Instant::now();
                    let mut code = if mode == "legacy_registered" {
                        // The former constructor opened a registered store, then
                        // discarded that admission before using the retained one.
                        let mut legacy = CodebaseStore::open(&database).unwrap();
                        legacy.ticket = ticket.clone();
                        legacy
                    } else {
                        CodebaseStore::for_client(&database, ticket.clone()).unwrap()
                    };
                    let open_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let changes_after_open: i64 = code
                        .conn
                        .query_row("SELECT total_changes()", [], |row| row.get(0))
                        .unwrap();
                    let start = Instant::now();
                    let value = code.query(&scope, &request).unwrap();
                    let query_ms = start.elapsed().as_secs_f64() * 1000.0;
                    assert_eq!(value["state"], "ready");
                    assert_eq!(value["analyzed_files"], 0);
                    let start = Instant::now();
                    drop(code);
                    let close_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let stages = query_profile::take();
                    println!(
                        "QUERY_PROFILE_ROW={}",
                        json!({"diagnostic_only":true,"mode":mode,"repetition":repetition,"index":index,"arguments":arguments,"open_ms":open_ms,"query_ms":query_ms,"close_ms":close_ms,"connection_total_changes_after_open":changes_after_open,"stages_count_total_ms":stages,"examined_candidates":value.get("examined_candidates"),"examined_edges":value.get("examined_edges")})
                    );
                }
            }
        }
    }

    #[test]
    fn retained_client_open_has_no_transient_commits_and_keeps_original_epoch() {
        let f = Fixture::new();
        f.write("src/lib.rs", "pub fn retained_target() {}\n");
        let mut owner = f.store();
        owner.index(&f.scope).unwrap();
        let ticket = owner.ticket.clone();
        let observer = Connection::open(&f.db).unwrap();
        let version = || {
            observer
                .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        let clients = || {
            observer
                .query_row("SELECT COUNT(*) FROM lifecycle_clients", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
        };
        let initial_clients = clients();
        // Positive control: even a registered admission discarded immediately
        // commits changes visible from another connection.
        let before_legacy = version();
        drop(MemoryStore::open(&f.db).unwrap().into_connection());
        assert_ne!(version(), before_legacy);
        assert_eq!(clients(), initial_clients);
        let before = version();
        let mut code = CodebaseStore::for_client(&f.db, ticket.clone()).unwrap();
        assert_eq!(version(), before);
        assert_eq!(clients(), initial_clients);
        assert_eq!(
            code.conn
                .query_row("SELECT total_changes()", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        for (pragma, expected) in [
            ("foreign_keys", 1),
            ("secure_delete", 1),
            ("synchronous", 2),
        ] {
            assert_eq!(
                code.conn
                    .query_row(&format!("PRAGMA {pragma}"), [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                expected
            );
        }
        assert_eq!(
            code.context(&f.scope, "retained_target", 3).unwrap()["state"],
            "ready"
        );
        drop(code);
        assert_eq!(version(), before);
        // A later constructor must keep the original captured project epoch.
        observer.execute("INSERT INTO lifecycle_projects VALUES(?,2,0) ON CONFLICT(project_id) DO UPDATE SET generation=2,blocked=0", [f.scope.id()]).unwrap();
        let before_stale = version();
        let mut stale = CodebaseStore::for_client(&f.db, ticket).unwrap();
        assert_eq!(version(), before_stale);
        assert!(matches!(
            stale.query(&f.scope, &CodeRequest::Status {}),
            Err(MemoryError::Conflict)
        ));
        drop(stale);
        assert_eq!(version(), before_stale);
        assert_eq!(clients(), initial_clients);
    }

    #[test]
    fn context_path_cache_revalidates_changed_missing_and_unchecked_paths() {
        let f = Fixture::new();
        let relative = "src/current.rs";
        f.write(relative, "pub fn current() {}\n");
        let (policy, _) = policy(&f.scope).unwrap();
        let result = json!({"results":[{"path":relative}]});
        let mut checked = BTreeMap::from([(
            relative.to_owned(),
            validated_path(&f.scope, relative, &policy),
        )]);
        assert!(revalidate_context_paths(&f.scope, &policy, &checked, &result).is_ok());
        f.write(relative, "pub fn changed_with_different_size() {}\n");
        assert!(matches!(
            revalidate_context_paths(&f.scope, &policy, &checked, &result),
            Err(MemoryError::Conflict)
        ));
        checked.insert(
            relative.to_owned(),
            validated_path(&f.scope, relative, &policy),
        );
        fs::remove_file(f.scope.root().join(relative)).unwrap();
        assert!(matches!(
            revalidate_context_paths(&f.scope, &policy, &checked, &result),
            Err(MemoryError::Conflict)
        ));
        assert!(matches!(
            revalidate_context_paths(&f.scope, &policy, &BTreeMap::new(), &result),
            Err(MemoryError::Conflict)
        ));
    }

    #[test]
    fn query_fencing_matches_complete_status_without_symbol_count() {
        let f = Fixture::new();
        f.write("src/current.rs", "pub fn current() {}\n");
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        let mut complete = store.status(&f.scope).unwrap();
        assert!(complete["symbols"].as_u64().unwrap() > 0);
        complete.as_object_mut().unwrap().remove("symbols");
        assert_eq!(
            complete,
            CodebaseStore::query_state(&store.conn, &store.ticket, &f.scope).unwrap()
        );
    }

    #[test]
    fn codebase_module_name_preserves_intermediate_directories() {
        assert_eq!(module_name("src/lib/inner/mod.rs"), "lib::inner");
        assert_eq!(module_name("src/bin/main/tool.rs"), "bin::main::tool");
        assert_eq!(module_name("src/lib.rs"), "");
        assert_eq!(module_name("src/main.rs"), "");
        assert_eq!(module_name("src/child/lib.rs"), "child::lib");
        assert_eq!(module_name("src/child/main.rs"), "child::main");
    }

    struct Fixture {
        temp: tempfile::TempDir,
        scope: Scope,
        db: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let project = temp.path().join("project");
            fs::create_dir(&project).unwrap();
            let command = Command::new("git")
                .args(["init", "--quiet", "--initial-branch=main"])
                .arg(&project)
                .output()
                .unwrap();
            assert!(command.status.success());
            let scope = Scope::resolve(&project).unwrap();
            let db = temp.path().join("memory.sqlite3");
            Self { temp, scope, db }
        }

        fn write(&self, relative: &str, contents: &str) {
            let path = self.scope.root().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        fn store(&self) -> CodebaseStore {
            CodebaseStore::open(&self.db).unwrap()
        }

        fn commit(&self) {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(self.scope.root())
                    .args(["add", "."])
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(self.scope.root())
                    .arg("-c")
                    .arg(format!(
                        "core.hooksPath={}",
                        self.temp.path().join("no-hooks").display()
                    ))
                    .args([
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.invalid",
                        "-c",
                        "commit.gpgsign=false",
                        "commit",
                        "--quiet",
                        "--allow-empty",
                        "-m",
                        "fixture"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    #[test]
    fn json_pointer_queries_keep_data_keys_and_validate_only_the_file_path() {
        let f = Fixture::new();
        f.write(
            "src/config.json",
            &json!({"list":[{"a/b~":"JSON_BODY_ONLY"}],"..":{r"C:\name":"JSON_BODY_ONLY"}})
                .to_string(),
        );
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        for query in [
            "src/config.json#/list/0/a~1b~0",
            r"src\config.json#/list/0/a~1b~0",
            "Revisa src/config.json#/list/0/a~1b~0 ahora",
            r"src/config.json#/../C:\name",
        ] {
            let result = store.context(&f.scope, query, 3).unwrap();
            assert_eq!(result["state"], "ready", "{query}: {result}");
            assert_eq!(result["results"][0]["path"], "src/config.json", "{query}");
            assert_eq!(result["results"][0]["kind"], "json_string", "{query}");
        }
        for query in [
            "../config.json#/key",
            "C:/outside/config.json#/key",
            "/outside/config.json#/key",
        ] {
            assert!(store.context(&f.scope, query, 3).is_err(), "{query}");
        }
    }

    #[test]
    fn codebase_globs_limit_sources_and_invalidate_previous_results() {
        let f = Fixture::new();
        for (path, source) in [
            (
                "custom_addons/shop/models/order.py",
                "def confirm_order():\n    pass\n",
            ),
            ("custom_addons/root.py", "def root_addon():\n    pass\n"),
            (
                "custom_addons/shop/views/order.xml",
                "<odoo><record id='order_form'/></odoo>",
            ),
            (
                "custom_addons/shop/static/app.js",
                "function excluded_javascript() {}",
            ),
            ("odoo-src/core.py", "def excluded_core():\n    pass\n"),
            ("src/lib.rs", "pub fn rust_default() {}"),
        ] {
            f.write(path, source);
        }
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        assert!(
            !store.context(&f.scope, "excluded_core", 3).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        f.write(".codex/memory.json", r#"{"codebase":{"include_paths":["custom_addons/**/*.py","custom_addons/**/*.xml"],"exclude_paths":["odoo-src/**"]}}"#);
        assert_eq!(store.status(&f.scope).unwrap()["state"], "stale");
        assert!(
            store.context(&f.scope, "excluded_core", 3).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        store.index(&f.scope).unwrap();
        let paths: Vec<String> = store
            .conn
            .prepare("SELECT path FROM codebase_files ORDER BY path")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            paths,
            [
                "custom_addons/root.py",
                "custom_addons/shop/models/order.py",
                "custom_addons/shop/views/order.xml"
            ]
        );
        assert_eq!(
            store.context(&f.scope, "confirm_order", 3).unwrap()["results"][0]["path"],
            "custom_addons/shop/models/order.py"
        );
        assert!(
            capture_runtime::load_policy(&f.scope)
                .unwrap()
                .exclude_paths
                .is_empty()
        );
        f.write(".codex/memory.json", r#"{"codebase":{"include_paths":["custom_addons/**"],"exclude_paths":["custom_addons/shop/**"]}}"#);
        store.index(&f.scope).unwrap();
        assert_eq!(store.status(&f.scope).unwrap()["files"], 1);
        for pattern in ["../outside/**", "C:/outside/**", "/outside/**", "[", ""] {
            f.write(
                ".codex/memory.json",
                &json!({"codebase":{"include_paths":[pattern]}}).to_string(),
            );
            assert!(policy(&f.scope).is_err(), "{pattern}");
            assert!(store.context(&f.scope, "root_addon", 3).is_err());
        }
    }

    #[test]
    fn codebase_configuration_defaults_to_git_and_disables_existing_snapshots() {
        let plain = tempfile::tempdir().unwrap();
        assert!(!load_enabled(&Scope::resolve(plain.path()).unwrap()).unwrap());
        let f = Fixture::new();
        assert!(load_enabled(&f.scope).unwrap());
        f.write("src/lib.rs", "pub fn automatic_target() {}\n");
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        f.write(".codex/memory.json", r#"{"codebase":{"enabled":false}}"#);
        assert!(capture_runtime::load_policy(&f.scope).unwrap().enabled);
        assert!(!automatic_enabled(&f.scope).unwrap());
        assert_eq!(store.status(&f.scope).unwrap()["state"], "disabled");
        assert!(store.index(&f.scope).is_err());
        assert!(
            store.context(&f.scope, "automatic_target", 3).unwrap()["results"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        for value in [
            r#"{"codebase":{"enabled":"false"}}"#,
            r#"{"codebase":{"unknown":true}}"#,
            r#"{"codebase":null}"#,
        ] {
            f.write(".codex/memory.json", value);
            assert!(policy(&f.scope).is_err());
        }
        f.write(
            ".codex/memory.json",
            r#"{"codebase":{"enabled":false},"context":{"enabled":true}}"#,
        );
        super::super::observer::write_policy(
            &f.scope,
            &super::super::observer::ObserverPolicy::default(),
        )
        .unwrap();
        assert!(!load_enabled(&f.scope).unwrap());
        for value in [
            r#"{"context":{"enabled":false}}"#,
            r#"{"capture":{"enabled":false}}"#,
        ] {
            f.write(".codex/memory.json", value);
            assert!(!automatic_enabled(&f.scope).unwrap());
        }
    }
    #[test]
    fn codebase_automatic_hints_require_a_complete_current_snapshot_and_current_paths() {
        let f = Fixture::new();
        f.write("src/lib.rs", "pub fn automatic_target() {}\n");
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        let hints = || automatic_hints(&store.conn, &f.scope, "automatic_target\n", 3).unwrap();
        assert_eq!(hints()[0]["path"], "src/lib.rs");
        store
            .conn
            .execute(
                "UPDATE codebase_jobs SET next_scan=0 WHERE project_id=?",
                [f.scope.id()],
            )
            .unwrap();
        assert!(hints().is_empty());
        store
            .conn
            .execute(
                "UPDATE codebase_jobs SET next_scan=9223372036854775807 WHERE project_id=?",
                [f.scope.id()],
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE codebase_context_state SET truncated=1 WHERE project_id=?",
                [f.scope.id()],
            )
            .unwrap();
        assert!(hints().is_empty());
        store
            .conn
            .execute(
                "UPDATE codebase_context_state SET truncated=0 WHERE project_id=?",
                [f.scope.id()],
            )
            .unwrap();
        f.write(
            ".codex/memory.json",
            r#"{"capture":{"exclude_paths":["src/lib.rs"]}}"#,
        );
        assert!(hints().is_empty());
        f.write(".codex/memory.json", r#"{"codebase":{"enabled":true}}"#);
        assert_eq!(hints().len(), 1);
        f.write(".git/HEAD", "ref: refs/heads/other\n");
        assert!(hints().is_empty());
        f.write(".git/HEAD", "ref: refs/heads/main\n");
        assert_eq!(hints().len(), 1);
        f.write("src/lib.rs", "pub fn changed_after_index() {}\n");
        assert!(hints().is_empty());
    }
    #[test]
    fn codebase_automatic_ranking_timeout_keeps_the_callers_transaction_usable() {
        let f = Fixture::new();
        let source = (0..200)
            .map(|n| format!("pub fn automatic_target_{n}() {{}}\n"))
            .collect::<String>();
        f.write("src/lib.rs", &source);
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        store
            .conn
            .execute_batch("CREATE TEMP TABLE retained_context(value INTEGER)")
            .unwrap();
        let budget = AutomaticBudget::install(&mut store.conn).unwrap();
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx.execute("INSERT INTO retained_context VALUES(1)", [])
            .unwrap();
        assert!(
            budget
                .run(Duration::ZERO, || codebase_context::automatic_hints(
                    &tx,
                    &f.scope,
                    "automatic target",
                    3
                ))
                .is_err()
        );
        assert!(!tx.is_autocommit());
        tx.execute("INSERT INTO retained_context VALUES(2)", [])
            .unwrap();
        assert_eq!(
            tx.query_row("SELECT SUM(value) FROM retained_context", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            3
        );
        tx.commit().unwrap();
        budget.clear(&mut store.conn).unwrap();
    }
    #[test]
    fn codebase_persists_symbols_without_reading_or_parsing_on_query() {
        let f = Fixture::new();
        assert!(
            f.store()
                .impact(&f.scope, "../outside.rs", "target", 2, 10)
                .is_err()
        );
        f.write("src/lib.rs", "pub fn latest_pending() -> usize { 1 }\n");
        f.write("src/broken.rs", "pub fn broken(\n");
        f.write("README.md", "Project documentation\n");
        let indexed = f.store().index(&f.scope).unwrap();
        assert_eq!(indexed["analyzed_files"], 3);
        assert_eq!(indexed["files"], 3);
        let mut reopened = f.store();
        let result = reopened.context(&f.scope, "latest_pending", 5).unwrap();
        assert_eq!(result["state"], "ready");
        assert_eq!(result["analyzed_files"], 0);
        assert_eq!(result["results"][0]["path"], "src/lib.rs");
        assert_eq!(result["results"][0]["start_line"], 1);
        assert!(!result.to_string().contains("{ 1 }"));
        let diagnostic: Option<String> = reopened
            .conn
            .query_row(
                "SELECT diagnostic FROM codebase_files WHERE project_id=? AND path='src/broken.rs'",
                [f.scope.id()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(diagnostic.is_some());
        assert_eq!(
            reopened.context(&f.scope, "README.md", 5).unwrap()["results"][0]["kind"],
            "file"
        );
        assert!(reopened.context(&f.scope, "", 5).is_err());
        assert!(reopened.context(&f.scope, "latest_pending", 0).is_err());
    }

    #[test]
    fn incremental_code_updates_only_changed_hashes_and_matches_a_fresh_index() {
        let f = Fixture::new();
        f.write("src/lib.rs", "mod first; mod second; mod third;\n");
        for name in ["first", "second", "third"] {
            f.write(
                &format!("src/{name}.rs"),
                &format!("pub fn {name}() {{let _body=\"BODY_ONLY_PRIVATE_MARKER\";}}\n"),
            );
        }
        f.commit();
        let mut store = f.store();
        assert_eq!(store.index(&f.scope).unwrap()["analyzed_files"], 4);
        let untouched = store.index(&f.scope).unwrap();
        assert_eq!(untouched["analyzed_files"], 0);
        assert_eq!(untouched["read_files"], 0);
        for name in ["first", "second", "third"] {
            f.write(
                &format!("src/{name}.rs"),
                &format!("pub fn changed_{name}() {{}}\n"),
            );
        }
        let changed = store.index(&f.scope).unwrap();
        assert_eq!(changed["analyzed_files"], 3);
        assert_eq!(changed["read_files"], 3);
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM codebase_symbols WHERE project_id=? AND path='src/first.rs' AND name='first'",
                    [f.scope.id()],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        fs::remove_file(f.scope.root().join("src/second.rs")).unwrap();
        fs::rename(
            f.scope.root().join("src/third.rs"),
            f.scope.root().join("src/renamed.rs"),
        )
        .unwrap();
        f.write("src/lib.rs", "mod first; mod renamed;\n");
        store.index(&f.scope).unwrap();
        let mut fresh = CodebaseStore::open(&f.temp.path().join("fresh.sqlite3")).unwrap();
        fresh.index(&f.scope).unwrap();
        for sql in [
            "SELECT json_array(path,hash,diagnostic) FROM codebase_files WHERE project_id=? ORDER BY path",
            "SELECT json_array(path,ordinal,name,qualified_name,kind,signature,start_line,end_line) FROM codebase_symbols WHERE project_id=? ORDER BY path,ordinal",
            "SELECT json_array(source_path,source_ordinal,source_name,source_line,source_crate,target_path,target_ordinal,target_name,target_crate,kind,resolution,reason) FROM codebase_edges WHERE project_id=? ORDER BY source_path,source_line,kind,target_name,resolution",
            "SELECT json_array(path,ordinal,name_terms,qualified_terms,path_terms) FROM codebase_fts WHERE project_id=? ORDER BY path,ordinal",
        ] {
            let read = |conn: &Connection| {
                conn.prepare(sql)
                    .unwrap()
                    .query_map([f.scope.id()], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap()
            };
            assert_eq!(read(&store.conn), read(&fresh.conn), "{sql}");
        }
        let facts: String = store
            .conn
            .query_row(
                "SELECT group_concat(facts) FROM codebase_file_cache WHERE project_id=?",
                [f.scope.id()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!facts.contains("BODY_ONLY_PRIVATE_MARKER"));
    }

    #[test]
    fn commit_only_advances_the_stamp_without_reading_or_republishing() {
        let f = Fixture::new();
        f.write(
            "src/lib.rs",
            "pub fn target() {}\npub fn caller(){target();}\n",
        );
        f.commit();
        let mut store = f.store();
        let first = store.index(&f.scope).unwrap();
        let ids = |conn: &Connection, sql: &str| {
            conn.prepare(sql)
                .unwrap()
                .query_map([f.scope.id()], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap()
        };
        let edge_sql = "SELECT json_array(id,source_path,source_name,target_path,target_name,resolution) FROM codebase_edges WHERE project_id=? ORDER BY id";
        let fts_sql = "SELECT json_array(rowid,path,ordinal,name_terms,qualified_terms,path_terms) FROM codebase_fts WHERE project_id=? ORDER BY rowid";
        let edges = ids(&store.conn, edge_sql);
        let fts = ids(&store.conn, fts_sql);
        assert!(!edges.is_empty());
        f.commit();
        let changed = store.index(&f.scope).unwrap();
        assert_eq!(changed["state"], "ready");
        assert_ne!(first["head"], changed["head"]);
        assert_eq!(changed["read_files"], 0);
        assert_eq!(changed["analyzed_files"], 0);
        assert_eq!(ids(&store.conn, edge_sql), edges);
        assert_eq!(ids(&store.conn, fts_sql), fts);
    }

    #[test]
    fn codebase_excludes_sensitive_generated_binary_and_git_link_paths() {
        let f = Fixture::new();
        for path in [
            ".env.rs",
            "private/code.rs",
            "target/generated.rs",
            "node_modules/code.rs",
            "src/code.generated.rs",
        ] {
            f.write(path, "pub fn hidden() {}\n");
        }
        f.write("src/bin/tool.rs", "pub fn visible() {}\n");
        f.write("binary.rs", "pub fn hidden() {}\0\n");
        f.write(
            ".codex/memory.json",
            r#"{"capture":{"exclude_paths":["private/"]}}"#,
        );
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        assert_eq!(
            store.context(&f.scope, "hidden", 5).unwrap()["results"],
            json!([])
        );
        assert_eq!(
            store.context(&f.scope, "visible", 5).unwrap()["results"][0]["path"],
            "src/bin/tool.rs"
        );
        // Git can represent a symlink as a regular file on Windows.
        let blob = Command::new("git")
            .arg("-C")
            .arg(f.scope.root())
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = blob.wait_with_output().unwrap();
        assert!(output.status.success());
        let hash = String::from_utf8(output.stdout).unwrap();
        let status = Command::new("git")
            .arg("-C")
            .arg(f.scope.root())
            .args([
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{},link.rs", hash.trim()),
            ])
            .output()
            .unwrap();
        assert!(status.status.success());
        f.write("link.rs", "pub fn git_link_secret() {}\n");
        store.index(&f.scope).unwrap();
        assert_eq!(
            store.context(&f.scope, "git_link_secret", 5).unwrap()["results"],
            json!([])
        );
    }

    #[test]
    fn codebase_rejects_old_branch_head_policy_and_invalid_policy() {
        let f = Fixture::new();
        f.write("lib.rs", "pub fn original() {}\n");
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        let changed = Command::new("git")
            .arg("-C")
            .arg(f.scope.root())
            .args(["symbolic-ref", "HEAD", "refs/heads/other"])
            .output()
            .unwrap();
        assert!(changed.status.success());
        let stale = store.context(&f.scope, "original", 5).unwrap();
        assert_eq!(stale["state"], "stale");
        assert_eq!(stale["results"], json!([]));
        assert_eq!(stale["reason"], "branch_changed");
        store.index(&f.scope).unwrap();
        let committed = Command::new("git")
            .arg("-C")
            .arg(f.scope.root())
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .arg("-c")
            .arg(format!(
                "core.hooksPath={}",
                f.temp.path().join("no-hooks").display()
            ))
            .args(["commit", "--quiet", "--allow-empty", "-m", "fixture"])
            .output()
            .unwrap();
        assert!(committed.status.success());
        assert_eq!(
            store.context(&f.scope, "original", 5).unwrap()["reason"],
            "commit_changed"
        );
        store.index(&f.scope).unwrap();
        f.write(
            ".codex/memory.json",
            r#"{"capture":{"exclude_paths":["lib.rs"]}}"#,
        );
        assert_eq!(
            store.context(&f.scope, "original", 5).unwrap()["reason"],
            "policy_changed"
        );
        f.write(".codex/memory.json", "invalid json");
        assert!(store.context(&f.scope, "original", 5).is_err());
    }

    #[test]
    fn codebase_purge_is_scoped_and_old_snapshot_cannot_repopulate() {
        let a = Fixture::new();
        let b = Fixture::new();
        a.write(
            "src/lib.rs",
            "pub fn left() {}\npub fn caller() { left(); }\n",
        );
        b.write(
            "src/lib.rs",
            "pub fn right() {}\npub fn caller() { right(); }\n",
        );
        let mut store = a.store();
        let retained_ticket = store.ticket.clone();
        store.index(&a.scope).unwrap();
        store.index(&b.scope).unwrap();
        let before_edges: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM codebase_edges WHERE project_id=?",
                [a.scope.id()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(before_edges > 0);
        let pending = store.prepare(&a.scope).unwrap();
        let before_reenable = store.prepare(&a.scope).unwrap();
        super::super::lifecycle::purge_project(&a.db, &a.scope, a.scope.id()).unwrap();
        assert!(
            store
                .publish(&a.scope, pending.0, pending.1, pending.2)
                .is_err()
        );
        let mut fresh = a.store();
        assert_eq!(
            fresh.context(&a.scope, "left", 5).unwrap()["state"],
            "blocked"
        );
        assert_eq!(
            fresh.context(&b.scope, "right", 5).unwrap()["results"][0]["name"],
            "right"
        );
        let rows: i64 = fresh
            .conn
            .query_row(
                "SELECT COUNT(*) FROM codebase_state WHERE project_id=?",
                [a.scope.id()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
        for (scope, survives) in [(&a.scope, false), (&b.scope, true)] {
            let edges: i64 = fresh
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM codebase_edges WHERE project_id=?",
                    [scope.id()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(edges > 0, survives);
            for table in ["codebase_fts", "codebase_context_state"] {
                let rows: i64 = fresh
                    .conn
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE project_id=?"),
                        [scope.id()],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(rows > 0, survives, "{table}");
            }
        }
        super::super::lifecycle::reenable_project(&a.db, &a.scope, a.scope.id()).unwrap();
        assert!(
            CodebaseStore::for_client(&a.db, retained_ticket)
                .unwrap()
                .query(&a.scope, &CodeRequest::Status {})
                .is_err()
        );
        assert!(
            store
                .publish(
                    &a.scope,
                    before_reenable.0,
                    before_reenable.1,
                    before_reenable.2
                )
                .is_err()
        );
        let mut reenabled = a.store();
        reenabled.index(&a.scope).unwrap();
        assert_eq!(
            reenabled.context(&a.scope, "left", 5).unwrap()["results"][0]["name"],
            "left"
        );
        assert!(a.temp.path().exists());
    }

    #[cfg(windows)]
    #[test]
    fn codebase_rejects_a_junction_before_opening_its_files() {
        use std::os::windows::process::CommandExt;
        let f = Fixture::new();
        let outside = f.temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.rs"), "pub fn outside_secret() {}\n").unwrap();
        let link = f.scope.root().join("alias");
        let created = Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .output()
            .unwrap();
        assert!(created.status.success());
        assert!(regular_path(&f.scope, "alias/secret.rs").is_none());
        let mut store = f.store();
        store.index(&f.scope).unwrap();
        assert_eq!(
            store.context(&f.scope, "outside_secret", 5).unwrap()["results"],
            json!([])
        );
    }
}
