//! Git branch selection and a connection-local visibility boundary.
use super::{
    model::{MemoryError, Result},
    scope::Scope,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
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

pub fn current(scope: &Scope) -> Result<GitBranches> {
    let dot_git = scope.root().join(".git");
    let gitdir = if dot_git.is_file() {
        let text = fs::read_to_string(&dot_git).map_err(|_| unavailable())?;
        let path = text
            .trim()
            .strip_prefix("gitdir: ")
            .ok_or_else(unavailable)?;
        scope.root().join(PathBuf::from(path))
    } else {
        dot_git
    };
    let head = match fs::read_to_string(gitdir.join("HEAD")) {
        Ok(head) => head,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && !scope.root().join(".git").is_file()
                && !gitdir.join("config").exists()
                && !gitdir.join("commondir").exists() =>
        {
            return Ok(GitBranches {
                current: None,
                detached: false,
                local: vec![],
            });
        }
        Err(_) => return Err(unavailable()),
    };
    let head = head.trim();
    let (branch, detached) = if let Some(name) = head.strip_prefix("ref: refs/heads/") {
        if !valid_name(name) {
            return Err(unavailable());
        }
        (name.to_owned(), false)
    } else if matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()) {
        // Git forbids @{ in branch names, so detached commits cannot collide.
        (format!("@{{{head}}}"), true)
    } else {
        return Err(unavailable());
    };
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(scope.root())
        .args([
            "-c",
            "core.fsmonitor=false",
            "for-each-ref",
            "--format=%(refname:strip=2)",
            "refs/heads/",
        ])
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
    if !output.status.success() || output.stdout.len() > 1024 * 1024 {
        return Err(unavailable());
    }
    let text = String::from_utf8(output.stdout).map_err(|_| unavailable())?;
    let mut local: Vec<String> = text.lines().map(str::to_owned).collect();
    if local.iter().any(|name| !valid_name(name)) {
        return Err(unavailable());
    }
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
    conn.execute("INSERT INTO memory_branch_context VALUES(?,?) ON CONFLICT(project_id) DO UPDATE SET branch=excluded.branch",
        params![scope.id(), git.current])?;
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
