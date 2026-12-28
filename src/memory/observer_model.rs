//! Versioned, bounded observer contracts. Provider text is never an instruction.
use super::{
    capture_model::BatchPayload,
    model::{Memory, MemoryKind},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserverCandidate {
    pub kind: MemoryKind,
    pub title: String,
    pub text: String,
    #[serde(default)]
    pub files: Vec<String>,
    pub evidence_event_ids: Vec<String>,
    pub evidence_quotes: Vec<EvidenceQuote>,
    #[serde(default)]
    pub supersedes_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceQuote {
    pub event_id: String,
    pub quote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationOutput {
    pub schema_version: u32,
    pub memories: Vec<ObserverCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserverLimits {
    pub max_calls: u32,
    /// Reservation bound using the local approximation, never billed usage.
    pub max_input_tokens: u64,
    pub max_output_tokens: u64,
    pub per_call_output_tokens: u32,
}

impl Default for ObserverLimits {
    fn default() -> Self {
        Self {
            max_calls: 4,
            max_input_tokens: 24_000,
            max_output_tokens: 4_000,
            per_call_output_tokens: 1_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObserverState {
    AwaitingProvider,
    Pending,
    Running,
    Completed,
    PausedBudget,
    NeedsRecovery,
    Expired,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObserverFailure {
    Quota,
    Authentication,
    Isolation,
    Budget,
    InvalidOutput,
    InvalidEvidence,
    BranchChanged,
    Provider,
    Unknown,
}

impl ObserverFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quota => "quota",
            Self::Authentication => "authentication",
            Self::Isolation => "isolation",
            Self::Budget => "budget",
            Self::InvalidOutput => "invalid_output",
            Self::InvalidEvidence => "invalid_evidence",
            Self::BranchChanged => "branch_changed",
            Self::Provider => "provider",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderUsage {
    pub input_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimedObservation {
    pub id: String,
    pub batch_id: String,
    pub project_id: String,
    pub claim_token: String,
    pub attempt_id: String,
    pub lease_until_ms: i64,
    pub expires_at_ms: i64,
    pub payload: BatchPayload,
    pub context_prompt_event_id: Option<String>,
    pub consolidation_candidates: Vec<Memory>,
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservationCommit {
    pub job_id: String,
    pub state: ObserverState,
    pub created_ids: Vec<String>,
    pub consolidated_ids: Vec<String>,
    pub deduplicated_ids: Vec<String>,
    pub suppressed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObserverControl {
    pub enabled: bool,
    pub activation_ms: i64,
    pub activation_seq: i64,
    pub epoch: u64,
    pub pause_reason: Option<ObserverFailure>,
    pub limits: ObserverLimits,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObserverJob {
    pub id: String,
    pub batch_id: String,
    pub project_id: String,
    pub state: ObserverState,
    pub epoch: u64,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub attempts: u64,
    pub reason: Option<ObserverFailure>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ObserverRecovery {
    pub requeued: u64,
    pub needs_recovery: u64,
    pub expired: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObserverStatus {
    pub control: ObserverControl,
    pub pending: u64,
    pub running: u64,
    pub completed: u64,
    pub paused_budget: u64,
    pub needs_recovery: u64,
    pub expired: u64,
    pub failed: u64,
    pub dispatched_calls_last_hour: u64,
    pub reserved_input_tokens_last_hour: u64,
    pub reserved_output_tokens_last_hour: u64,
    pub reported_input_tokens_last_hour: Option<u64>,
    pub reported_output_tokens_last_hour: Option<u64>,
}
