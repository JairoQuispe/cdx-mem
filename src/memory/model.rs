use serde::{Deserialize, Serialize};
use std::{error::Error, fmt};

pub type Result<T> = std::result::Result<T, MemoryError>;

/// Public errors deliberately contain no caller text, secrets, paths, or SQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryError {
    InvalidInput(&'static str),
    ScopeUnavailable,
    Storage,
    Busy,
    UnsupportedSchema,
    FtsUnavailable,
    NotFound,
    Conflict,
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInput(message) => message,
            Self::ScopeUnavailable => "The project directory cannot be resolved.",
            Self::Storage => "Memory storage is unavailable; no input is included in this error.",
            Self::Busy => "Memory storage is temporarily busy; retry this request.",
            Self::UnsupportedSchema => "This database is not a supported cdx-mem database.",
            Self::FtsUnavailable => "This SQLite build does not provide the required FTS5 search.",
            Self::NotFound => "An active memory was not found in this project.",
            Self::Conflict => "This request conflicts with an existing or forgotten memory.",
        })
    }
}

impl Error for MemoryError {}

impl From<rusqlite::Error> for MemoryError {
    fn from(error: rusqlite::Error) -> Self {
        if matches!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ) {
            Self::Busy
        } else {
            Self::Storage
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Decision,
    Constraint,
    Solution,
    #[default]
    Finding,
    Pending,
}

impl MemoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Constraint => "constraint",
            Self::Solution => "solution",
            Self::Finding => "finding",
            Self::Pending => "pending",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryState {
    Active,
    Superseded,
    Forgotten,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Branch,
    Project,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveInput {
    /// Omit for the active branch. Existing memories keep their scope on update.
    #[serde(default)]
    pub scope: Option<MemoryScope>,
    #[serde(default)]
    pub kind: MemoryKind,
    pub title: String,
    pub text: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub concepts: Vec<String>,
    #[serde(default)]
    pub relations: Vec<MemoryRelation>,
    #[serde(default)]
    pub source: Option<SourceInput>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEvidence {
    pub event_id: String,
    pub quote: String,
    pub job_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub project_id: String,
    pub branch: Option<String>,
    #[serde(default)]
    pub archived: bool,
    pub kind: MemoryKind,
    pub title: String,
    pub text: String,
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concepts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<MemoryRelation>,
    pub source: Option<SourceInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observer_evidence: Vec<MemoryEvidence>,
    pub created_at: i64,
    pub updated_at: i64,
    pub revision: u32,
    pub replaces: Option<String>,
    pub state: MemoryState,
    pub redacted: bool,
    /// A character-count approximation, not provider usage or billing.
    pub estimated_tokens: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryHit {
    pub id: String,
    pub branch: Option<String>,
    pub kind: MemoryKind,
    pub title: String,
    pub excerpt: String,
    pub created_at: i64,
    pub revision: u32,
    pub source_session: Option<String>,
    pub estimated_tokens: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgetResult {
    pub forgotten: bool,
    pub versions_removed: u64,
    /// Other readers may retain old WAL frames until they release snapshots.
    pub physical_cleanup_pending: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryStatus {
    pub schema_version: u32,
    pub project_id: String,
    pub root: String,
    pub scope_policy: String,
    pub branch: Option<String>,
    pub active: u64,
    pub superseded: u64,
    pub forgotten: u64,
    pub fts5: bool,
    pub graph: GraphStatus,
    pub token_estimation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    RelatedTo,
    DependsOn,
}

impl RelationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RelatedTo => "related_to",
            Self::DependsOn => "depends_on",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryRelation {
    pub memory_id: String,
    pub kind: RelationKind,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelatedRequest {
    pub id: Option<String>,
    pub file: Option<String>,
    pub concept: Option<String>,
    pub depth: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphStep {
    pub from_id: Option<String>,
    pub to_id: String,
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedMemory {
    #[serde(flatten)]
    pub memory: MemoryHit,
    pub distance: usize,
    pub path: Vec<GraphStep>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RelatedResult {
    pub memories: Vec<RelatedMemory>,
    pub truncated: bool,
    pub examined_edges: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct HybridSearchResult {
    pub memories: Vec<MemoryHit>,
    pub related: Vec<RelatedMemory>,
    pub graph_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphStatus {
    pub files: u64,
    pub concepts: u64,
    pub memberships: u64,
    pub relations: u64,
    pub max_depth: usize,
    pub max_examined_edges: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryFilter {
    pub kind: Option<MemoryKind>,
    pub file: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineRequest {
    pub anchor_id: Option<String>,
    pub before: Option<usize>,
    pub after: Option<usize>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub kind: Option<MemoryKind>,
    pub file: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelinePage {
    pub memories: Vec<MemoryHit>,
    pub anchor_id: Option<String>,
    pub next_cursor: Option<String>,
}

/// Deliberately approximate. Exact tokenization depends on the eventual model.
pub fn approximate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(3)
}

pub fn truncate_chars(text: &str, maximum: usize) -> String {
    let mut characters = text.chars();
    let value: String = characters.by_ref().take(maximum).collect();
    if characters.next().is_some() {
        format!("{value}…")
    } else {
        value
    }
}
