//! Git branch selection and a connection-local visibility boundary.
use super::{
    model::{MemoryError, Result},
    scope::Scope,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "ALTER TABLE memories ADD COLUMN branch TEXT;
        ALTER TABLE memories ADD COLUMN archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN(0,1));
        CREATE INDEX memory_branch ON memories(project_id,branch,archived,state);
        CREATE TABLE memory_branches(
            project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
            branch TEXT NOT NULL,generation INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0 CHECK(deleted IN(0,1)),
            PRIMARY KEY(project_id,branch)) WITHOUT ROWID;",
    )?;
    Ok(())
}

pub(super) fn initialize(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE memory_branch_context(project_id TEXT PRIMARY KEY,branch TEXT);
        CREATE TEMP VIEW visible_memories AS SELECT m.rowid AS rowid,m.* FROM main.memories m
        WHERE m.archived=0 AND (m.branch IS NULL OR m.branch=(SELECT c.branch
        FROM memory_branch_context c WHERE c.project_id=m.project_id));",
    )?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct GitBranches {
    pub current: Option<String>,
    pub detached: bool,
    pub local: Vec<String>,
}

fn unavailable() -> MemoryError {
    MemoryError::ScopeUnavailable
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
}

fn small_git_file(path: &Path, limit: u64) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(unavailable());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unavailable()),
        Ok(_) => {}
    }
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unavailable()),
    };
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.len() as u64 > limit {
        return Err(unavailable());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| unavailable())
}

fn commit_id(value: &str) -> Option<String> {
    (matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn head_reference(value: &str) -> bool {
    value.strip_prefix("refs/heads/").is_some_and(valid_name)
        && value.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.ends_with(".lock")
                && !part.contains("..")
                && !part.contains("@{")
                && !part
                    .chars()
                    .any(|ch| ch.is_control() || " ~^:?*[\\".contains(ch))
        })
}

/// Read active branch and commit without spawning Git for each publication batch.
pub(super) fn tree_head(scope: &Scope) -> Result<(Option<String>, Option<String>)> {
    let dot_git = scope.root().join(".git");
    let gitdir = if dot_git.is_file() {
        let raw = small_git_file(&dot_git, 4096)?.ok_or_else(unavailable)?;
        scope.root().join(
            raw.trim()
                .strip_prefix("gitdir: ")
                .ok_or_else(unavailable)?,
        )
    } else {
        dot_git
    };
    let (common, files_backend) = reference_directory(&gitdir)?;
    if !files_backend {
        return git_tree_head(scope);
    }
    let head = small_git_file(&gitdir.join("HEAD"), 4096)?.ok_or_else(unavailable)?;
    let head = head.trim();
    if let Some(commit) = commit_id(head) {
        return Ok((Some(format!("@{{{commit}}}")), Some(commit)));
    }
    let mut reference = head
        .strip_prefix("ref: ")
        .ok_or_else(unavailable)?
        .to_owned();
    if !head_reference(&reference) {
        return Err(unavailable());
    }
    let branch = reference.strip_prefix("refs/heads/").unwrap().to_owned();
    for _ in 0..8 {
        if !head_reference(&reference) {
            return Err(unavailable());
        }
        if let Some(raw) = small_git_file(&common.join(&reference), 4096)? {
            let value = raw.trim();
            if let Some(next) = value.strip_prefix("ref: ") {
                reference = next.to_owned();
                continue;
            }
            return commit_id(value)
                .map(|commit| (Some(branch), Some(commit)))
                .ok_or_else(unavailable);
        }
        let packed =
            small_git_file(&common.join("packed-refs"), 8 * 1024 * 1024)?.unwrap_or_default();
        for line in packed.lines().filter(|line| !line.starts_with(['#', '^'])) {
            if let Some((commit, name)) = line.split_once(' ')
                && name == reference
            {
                return commit_id(commit)
                    .map(|commit| (Some(branch), Some(commit)))
                    .ok_or_else(unavailable);
            }
        }
        return Ok((Some(branch), None));
    }
    Err(unavailable())
}

fn reference_directory(gitdir: &Path) -> Result<(PathBuf, bool)> {
    let common = match small_git_file(&gitdir.join("commondir"), 4096)? {
        Some(path) => gitdir.join(path.trim()),
        None => gitdir.to_owned(),
    };
    let config = small_git_file(&common.join("config"), 1024 * 1024)?.unwrap_or_default();
    let unsupported = common.join("reftable").exists()
        || config.lines().any(|line| {
            line.split_once('=').is_some_and(|(key, value)| {
                key.trim().eq_ignore_ascii_case("refstorage") && value.trim() != "files"
            })
        });
    Ok((common, !unsupported))
}

fn file_references(gitdir: &Path) -> Result<Option<BTreeMap<String, String>>> {
    let (common, files_backend) = reference_directory(gitdir)?;
    if !files_backend {
        return Ok(None);
    }
    let mut refs = BTreeMap::new();
    let packed = small_git_file(&common.join("packed-refs"), 8 * 1024 * 1024)?.unwrap_or_default();
    for line in packed
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        if let Some(peeled) = line.strip_prefix('^') {
            if commit_id(peeled).is_none() {
                return Err(unavailable());
            }
            continue;
        }
        let (commit, reference) = line.split_once(' ').ok_or_else(unavailable)?;
        if commit_id(commit).is_none()
            || !reference.starts_with("refs/")
            || reference
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(unavailable());
        }
        if reference.starts_with("refs/heads/")
            && (!head_reference(reference)
                || refs
                    .insert(reference.to_owned(), commit.to_owned())
                    .is_some())
        {
            return Err(unavailable());
        }
    }
    let mut pending = vec![(common.join("refs"), "refs".to_owned())];
    let mut entries = 0usize;
    while let Some((directory, prefix)) = pending.pop() {
        let metadata = match fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(unavailable()),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(unavailable());
        }
        for entry in fs::read_dir(directory).map_err(|_| unavailable())? {
            let entry = entry.map_err(|_| unavailable())?;
            entries += 1;
            if entries > 1024 * 1024 {
                return Err(unavailable());
            }
            let name = entry.file_name().into_string().map_err(|_| unavailable())?;
            if name.ends_with(".lock") || (prefix == "refs" && name != "heads") {
                continue;
            }
            let reference = format!("{prefix}/{name}");
            if reference != "refs/heads" && !head_reference(&reference) {
                return Err(unavailable());
            }
            let kind = entry.file_type().map_err(|_| unavailable())?;
            if kind.is_symlink() {
                return Err(unavailable());
            } else if kind.is_dir() {
                pending.push((entry.path(), reference));
            } else if kind.is_file() && reference != "refs/heads" {
                let raw = small_git_file(&entry.path(), 4096)?.ok_or_else(unavailable)?;
                let value = raw.trim();
                if commit_id(value).is_none()
                    && !value.strip_prefix("ref: ").is_some_and(head_reference)
                {
                    return Err(unavailable());
                }
                refs.insert(reference, value.to_owned());
            } else {
                return Err(unavailable());
            }
        }
    }
    if refs
        .keys()
        .map(|name| name.len() - "refs/heads/".len() + 1)
        .sum::<usize>()
        > 1024 * 1024
    {
        return Err(unavailable());
    }
    Ok(Some(refs))
}

fn reference_commit(refs: &BTreeMap<String, String>, name: &str) -> Result<Option<String>> {
    let mut name = name;
    for _ in 0..8 {
        let Some(value) = refs.get(name) else {
            return Ok(None);
        };
        if let Some(next) = value.strip_prefix("ref: ") {
            name = next;
        } else {
            return commit_id(value).map(Some).ok_or_else(unavailable);
        }
    }
    Err(unavailable())
}

fn git_reference_output(
    scope: &Scope,
    arguments: &[&str],
    allow_missing: bool,
) -> Result<Option<String>> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(scope.root())
        .args(["-c", "core.fsmonitor=false"])
        .args(arguments)
        .stdin(Stdio::null());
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
    let output = command.output().map_err(|_| unavailable())?;
    if !output.status.success() {
        if allow_missing && output.status.code() == Some(1) {
            return Ok(None);
        }
        return Err(unavailable());
    }
    if output.stdout.len() > 1024 * 1024 {
        return Err(unavailable());
    }
    let text = String::from_utf8(output.stdout).map_err(|_| unavailable())?;
    Ok(Some(text.trim().to_owned()))
}

fn git_local_branches(scope: &Scope) -> Result<Vec<String>> {
    let text = git_reference_output(
        scope,
        &["for-each-ref", "--format=%(refname:strip=2)", "refs/heads/"],
        false,
    )?
    .ok_or_else(unavailable)?;
    let local: Vec<String> = text.lines().map(str::to_owned).collect();
    if local.iter().any(|name| !valid_name(name)) {
        return Err(unavailable());
    }
    Ok(local)
}

fn git_tree_head(scope: &Scope) -> Result<(Option<String>, Option<String>)> {
    let reference = git_reference_output(scope, &["symbolic-ref", "--quiet", "HEAD"], true)?;
    let head = git_reference_output(scope, &["rev-parse", "--verify", "-q", "HEAD"], true)?
        .map(|head| commit_id(&head).ok_or_else(unavailable))
        .transpose()?;
    if let Some(reference) = reference {
        if !head_reference(&reference) {
            return Err(unavailable());
        }
        Ok((
            Some(reference.strip_prefix("refs/heads/").unwrap().to_owned()),
            head,
        ))
    } else if let Some(head) = head {
        Ok((Some(format!("@{{{head}}}")), Some(head)))
    } else {
        Err(unavailable())
    }
}

pub fn current(scope: &Scope) -> Result<GitBranches> {
    let dot_git = scope.root().join(".git");
    let gitdir = if dot_git.is_file() {
        let text = small_git_file(&dot_git, 4096)?.ok_or_else(unavailable)?;
        let path = text
            .trim()
            .strip_prefix("gitdir: ")
            .ok_or_else(unavailable)?;
        scope.root().join(PathBuf::from(path))
    } else {
        dot_git
    };
    let references = file_references(&gitdir)?;
    let logical_head = if references.is_none() {
        let (branch, head) = git_tree_head(scope)?;
        let branch = branch.ok_or_else(unavailable)?;
        Some(if branch.starts_with("@{") {
            head.ok_or_else(unavailable)?
        } else {
            format!("ref: refs/heads/{branch}")
        })
    } else {
        small_git_file(&gitdir.join("HEAD"), 4096)?
    };
    let head = match logical_head {
        Some(head) => head,
        None if !scope.root().join(".git").is_file()
            && !gitdir.join("config").exists()
            && !gitdir.join("commondir").exists() =>
        {
            return Ok(GitBranches {
                current: None,
                detached: false,
                local: vec![],
            });
        }
        None => return Err(unavailable()),
    };
    let head = head.trim();
    let (branch, detached) = if let Some(name) = head.strip_prefix("ref: refs/heads/") {
        if !head_reference(&format!("refs/heads/{name}")) {
            return Err(unavailable());
        }
        (name.to_owned(), false)
    } else if matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()) {
        // Git forbids @{ in branch names, so detached commits cannot collide.
        (format!("@{{{head}}}"), true)
    } else {
        return Err(unavailable());
    };
    // A concurrent pack/delete must not turn a partial inventory into durable archives.
    if references != file_references(&gitdir)? {
        return Err(MemoryError::Conflict);
    }
    let mut local = match references {
        Some(refs) => refs
            .keys()
            .filter_map(|name| match reference_commit(&refs, name) {
                Ok(Some(_)) => Some(Ok(name.strip_prefix("refs/heads/").unwrap().to_owned())),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<Vec<_>>>()?,
        None => git_local_branches(scope)?,
    };
    // An unborn branch has HEAD but no ref yet.
    if !detached && !local.contains(&branch) {
        local.push(branch.clone());
    }
    local.sort();
    Ok(GitBranches {
        current: Some(branch),
        detached,
        local,
    })
}

pub(super) fn bind(conn: &Connection, scope: &Scope) -> Result<GitBranches> {
    let git = current(scope)?;
    let refs = serde_json::to_string(&git.local).map_err(|_| MemoryError::Storage)?;
    let deleted: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_branches WHERE project_id=?1 AND deleted=0
        AND branch NOT LIKE '@{%' AND branch NOT IN (SELECT value FROM json_each(?2)))",
        params![scope.id(), refs],
        |r| r.get(0),
    )?;
    if deleted {
        conn.execute("UPDATE memory_branches SET deleted=1,generation=generation+1 WHERE project_id=?1 AND deleted=0
            AND branch NOT LIKE '@{%' AND branch NOT IN (SELECT value FROM json_each(?2))",params![scope.id(),refs])?;
    }
    // Archiving is durable. Recreating a deleted name starts with fresh memory.
    let missing:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM memories WHERE project_id=?1 AND branch IS NOT NULL
        AND archived=0 AND branch NOT LIKE '@{%' AND branch NOT IN (SELECT value FROM json_each(?2)))",
        params![scope.id(),refs],|r|r.get(0))?;
    if missing {
        conn.execute("UPDATE memories SET archived=1 WHERE project_id=?1 AND branch IS NOT NULL
            AND archived=0 AND branch NOT LIKE '@{%' AND branch NOT IN (SELECT value FROM json_each(?2))",
            params![scope.id(), refs])?;
    }
    if let Some(branch) = &git.current {
        let state: Option<bool> = conn
            .query_row(
                "SELECT deleted FROM memory_branches WHERE project_id=? AND branch=?",
                params![scope.id(), branch],
                |r| r.get(0),
            )
            .optional()?;
        match state {
            Some(false) => {}
            Some(true) => {
                conn.execute(
                    "UPDATE memory_branches SET deleted=0 WHERE project_id=? AND branch=?",
                    params![scope.id(), branch],
                )?;
            }
            None => {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)",
                    [scope.id()],
                    |r| r.get(0),
                )?;
                if !exists {
                    conn.execute("INSERT INTO projects(id,root,scope_policy,created_at) VALUES(?,?,?,unixepoch())",params![scope.id(),scope.root().to_string_lossy(),scope.policy()])?;
                }
                conn.execute(
                    "INSERT INTO memory_branches(project_id,branch) VALUES(?,?)",
                    params![scope.id(), branch],
                )?;
            }
        }
    }
    let selected: Option<Option<String>> = conn
        .query_row(
            "SELECT branch FROM memory_branch_context WHERE project_id=?",
            [scope.id()],
            |row| row.get(0),
        )
        .optional()?;
    if selected.as_ref() != Some(&git.current) {
        conn.execute("INSERT INTO memory_branch_context VALUES(?,?) ON CONFLICT(project_id) DO UPDATE SET branch=excluded.branch",
            params![scope.id(), git.current])?;
    }
    Ok(git)
}

pub(super) fn selected(conn: &Connection, project: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT branch FROM memory_branch_context WHERE project_id=?",
            [project],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

pub(super) fn content_key(
    conn: &Connection,
    project: &str,
    hash: Vec<u8>,
    branch: Option<&str>,
) -> Result<Vec<u8>> {
    if let Some(branch) = branch {
        let generation = generation(conn, project, Some(branch))?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"cdx-mem/branch-content/v1\0");
        hasher.update(branch.as_bytes());
        hasher.update(&generation.to_le_bytes());
        hasher.update(&hash);
        Ok(hasher.finalize().as_bytes().to_vec())
    } else {
        Ok(hash)
    }
}

pub(super) fn generation(conn: &Connection, project: &str, branch: Option<&str>) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT generation FROM memory_branches WHERE project_id=? AND branch=?",
            params![project, branch],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchAction {
    Status,
    History,
    Get,
    Promote,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchRequest {
    pub action: BranchAction,
    pub id: Option<String>,
    pub branch: Option<String>,
    pub limit: Option<usize>,
    pub before_row: Option<i64>,
}

#[cfg(test)]
mod tree_head_tests {
    use super::*;

    fn git(root: &Path, arguments: &[&str]) -> String {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=disabled-hooks",
            ])
            .args(arguments);
        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
            {
                command.env_remove(key);
            }
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn tree_head_matches_git_for_unborn_loose_packed_detached_and_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "--quiet", "--initial-branch=main"]);
        let scope = Scope::resolve(&root).unwrap();
        assert_eq!(tree_head(&scope).unwrap(), (Some("main".into()), None));
        assert_eq!(current(&scope).unwrap().local, ["main"]);
        fs::write(root.join("file.rs"), "fn test(){}\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "base"]);
        let sha = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["branch", "feature/nested"]);
        git(
            &root,
            &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
        );
        assert_eq!(
            current(&scope).unwrap().local,
            ["alias", "feature/nested", "main"]
        );
        assert_eq!(
            tree_head(&scope).unwrap(),
            (Some("main".into()), Some(sha.clone()))
        );
        git(&root, &["pack-refs", "--all", "--prune"]);
        assert_eq!(
            current(&scope).unwrap().local,
            ["alias", "feature/nested", "main"]
        );
        assert_eq!(
            tree_head(&scope).unwrap(),
            (Some("main".into()), Some(sha.clone()))
        );
        git(&root, &["checkout", "--quiet", "--detach"]);
        assert!(current(&scope).unwrap().detached);
        assert_eq!(
            tree_head(&scope).unwrap(),
            (Some(format!("@{{{sha}}}")), Some(sha.clone()))
        );
        let linked = temp.path().join("linked tree");
        git(
            &root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "feature/linked",
                linked.to_str().unwrap(),
            ],
        );
        let linked_scope = Scope::resolve(&linked).unwrap();
        let linked_branches = current(&linked_scope).unwrap();
        assert_eq!(linked_branches.current.as_deref(), Some("feature/linked"));
        assert_eq!(
            linked_branches.local,
            ["alias", "feature/linked", "feature/nested", "main"]
        );
        assert_eq!(
            tree_head(&linked_scope).unwrap(),
            (Some("feature/linked".into()), Some(sha))
        );
    }

    #[test]
    fn tree_head_rejects_external_refs_cycles_and_oversized_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "--quiet", "--initial-branch=main"]);
        let scope = Scope::resolve(root).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/../../secret\n").unwrap();
        assert!(tree_head(&scope).is_err());
        assert!(current(&scope).is_err());
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(root.join(".git/refs/heads/main"), "ref: refs/heads/main\n").unwrap();
        assert!(tree_head(&scope).is_err());
        assert!(current(&scope).is_err());
        fs::write(root.join(".git/HEAD"), "a".repeat(4097)).unwrap();
        assert!(tree_head(&scope).is_err());
        assert!(current(&scope).is_err());
    }

    #[test]
    fn file_references_keep_loose_overrides_and_reject_malformed_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "--quiet", "--initial-branch=main"]);
        let scope = Scope::resolve(root).unwrap();
        let first = "1".repeat(40);
        let second = "2".repeat(40);
        fs::write(
            root.join(".git/packed-refs"),
            format!("{first} refs/heads/main\n"),
        )
        .unwrap();
        fs::write(root.join(".git/refs/heads/main"), format!("{second}\n")).unwrap();
        let refs = file_references(&root.join(".git")).unwrap().unwrap();
        assert_eq!(
            reference_commit(&refs, "refs/heads/main").unwrap(),
            Some(second.clone())
        );
        assert_eq!(tree_head(&scope).unwrap().1, Some(second));
        fs::write(root.join(".git/refs/heads/main.lock"), "in-progress").unwrap();
        assert_eq!(current(&scope).unwrap().local, ["main"]);
        fs::write(root.join(".git/refs/heads/broken"), "not-a-commit\n").unwrap();
        assert!(current(&scope).is_err());
        fs::remove_file(root.join(".git/refs/heads/broken")).unwrap();
        fs::write(
            root.join(".git/packed-refs"),
            "not-a-commit refs/heads/broken\n",
        )
        .unwrap();
        assert!(current(&scope).is_err());
    }

    #[test]
    fn deleted_and_recreated_branch_keeps_archive_and_generation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init", "--quiet", "--initial-branch=main"]);
        fs::write(root.join("file.rs"), "fn fixture() {}\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "--quiet", "-m", "base"]);
        git(root, &["checkout", "--quiet", "-b", "feature"]);
        let scope = Scope::resolve(root).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE projects(id TEXT PRIMARY KEY,root TEXT,scope_policy TEXT,created_at INTEGER);
            CREATE TABLE memories(project_id TEXT,branch TEXT,archived INTEGER);
            CREATE TABLE memory_branches(project_id TEXT,branch TEXT,generation INTEGER DEFAULT 0,
                deleted INTEGER DEFAULT 0,PRIMARY KEY(project_id,branch));").unwrap();
        initialize(&conn).unwrap();
        bind(&conn, &scope).unwrap();
        let before = conn.total_changes();
        bind(&conn, &scope).unwrap();
        assert_eq!(conn.total_changes(), before);
        conn.execute("INSERT INTO memories VALUES(?,'feature',0)", [scope.id()])
            .unwrap();
        git(root, &["checkout", "--quiet", "main"]);
        git(root, &["branch", "-D", "feature"]);
        bind(&conn, &scope).unwrap();
        assert_eq!(generation(&conn, scope.id(), Some("feature")).unwrap(), 1);
        assert_eq!(
            conn.query_row("SELECT archived FROM memories", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        git(root, &["checkout", "--quiet", "-b", "feature"]);
        bind(&conn, &scope).unwrap();
        assert_eq!(generation(&conn, scope.id(), Some("feature")).unwrap(), 1);
        assert_eq!(
            conn.query_row(
                "SELECT deleted FROM memory_branches WHERE branch='feature'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        let plain = tempfile::tempdir().unwrap();
        let plain_scope = Scope::resolve(plain.path()).unwrap();
        bind(&conn, &plain_scope).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM memory_branch_context WHERE project_id=? AND branch IS NULL",
                [plain_scope.id()],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        let before = conn.total_changes();
        bind(&conn, &plain_scope).unwrap();
        assert_eq!(conn.total_changes(), before);
        assert_eq!(
            conn.query_row("SELECT archived FROM memories", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        fs::write(root.join(".git/refs/heads/broken"), "invalid\n").unwrap();
        assert!(bind(&conn, &scope).is_err());
        assert_eq!(
            conn.query_row(
                "SELECT deleted FROM memory_branches WHERE branch='feature'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn unsupported_reference_backend_keeps_git_fallback() {
        let temp = tempfile::tempdir().unwrap();
        git(temp.path(), &["init", "--quiet", "--initial-branch=main"]);
        let gitdir = temp.path().join(".git");
        fs::create_dir(gitdir.join("reftable")).unwrap();
        assert!(file_references(&gitdir).unwrap().is_none());
        let scope = Scope::resolve(temp.path()).unwrap();
        assert_eq!(current(&scope).unwrap().local, ["main"]);
    }

    #[test]
    fn reftable_repository_keeps_branch_inventory() {
        let temp = tempfile::tempdir().unwrap();
        git(
            temp.path(),
            &[
                "init",
                "--quiet",
                "--initial-branch=main",
                "--ref-format=reftable",
            ],
        );
        let scope = Scope::resolve(temp.path()).unwrap();
        assert_eq!(tree_head(&scope).unwrap(), (Some("main".into()), None));
        assert_eq!(current(&scope).unwrap().local, ["main"]);
        fs::write(temp.path().join("file.rs"), "fn fixture() {}\n").unwrap();
        git(temp.path(), &["add", "."]);
        git(temp.path(), &["commit", "--quiet", "-m", "base"]);
        git(temp.path(), &["checkout", "--quiet", "-b", "feature"]);
        assert_eq!(current(&scope).unwrap().local, ["feature", "main"]);
        let sha = git(temp.path(), &["rev-parse", "HEAD"]);
        assert_eq!(
            tree_head(&scope).unwrap(),
            (Some("feature".into()), Some(sha.clone()))
        );
        git(temp.path(), &["checkout", "--quiet", "--detach"]);
        assert!(current(&scope).unwrap().detached);
        assert_eq!(
            tree_head(&scope).unwrap(),
            (Some(format!("@{{{sha}}}")), Some(sha))
        );
    }
}
