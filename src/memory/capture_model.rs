//! Durable visible events and self-contained inputs for a future observer.
use serde::{Deserialize, Serialize};
use serde_json::Value;

fn version() -> u32 {
    1
}

fn legacy_incomplete() -> bool {
    true
}
fn legacy_gaps() -> Vec<String> {
    vec!["legacy_snapshot_completeness_unknown".to_owned()]
}

fn zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapturedEvent {
    #[serde(default = "version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "zero")]
    pub branch_generation: i64,
    pub kind: String,
    pub session_id: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub parent_agent_id: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    #[serde(default)]
    pub event_id: Option<String>,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub payload: Value,
    #[serde(default)]
    pub redacted: bool,
    #[serde(default)]
    pub truncated: bool,
    /// Unix milliseconds supplied by the host, if available.
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub sequence: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestReceipt {
    pub id: String,
    pub project_id: String,
    pub sequence: i64,
    pub duplicate: bool,
    pub redacted: bool,
    pub identity_known: bool,
    pub job_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredEvent {
    pub id: String,
    pub project_id: String,
    pub sequence: i64,
    pub received_at_ms: i64,
    pub expires_at_ms: i64,
    pub identity_known: bool,
    pub event: CapturedEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchBudget {
    pub max_input_characters: usize,
    pub approximate_input_tokens: usize,
    pub max_output_tokens: usize,
    pub max_calls: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "zero")]
    pub branch_generation: i64,
    pub project_root: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub turn_id: Option<String>,
    pub prompt: Option<Value>,
    pub captured_from: String,
    #[serde(default = "legacy_incomplete")]
    pub incomplete: bool,
    #[serde(default = "legacy_gaps")]
    pub gaps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchPayload {
    pub schema_version: u32,
    pub project_id: String,
    pub context: BatchContext,
    pub events: Vec<StoredEvent>,
    pub budgets: BatchBudget,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimedJob {
    pub id: String,
    pub project_id: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub lease_token: String,
    pub lease_until_ms: i64,
    pub expires_at_ms: i64,
    pub payload: BatchPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedBatch {
    pub id: String,
    pub job_id: String,
    pub state: String,
    pub payload: BatchPayload,
    pub prepared_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecoveryReport {
    pub requeued: u64,
    pub expired: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RetentionReport {
    pub events_cleared: u64,
    pub jobs_expired: u64,
    pub batches_expired: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureStatus {
    pub events: u64,
    pub retained_events: u64,
    pub pending: u64,
    pub running: u64,
    pub completed: u64,
    pub expired: u64,
    pub awaiting_provider: u64,
    pub active_clients: u64,
    pub observer_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerRecord {
    pub token: String,
    pub pid: u32,
    pub birth: u64,
    pub started_at_ms: i64,
    pub heartbeat_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerControl {
    pub enabled: bool,
    pub stop_requested: bool,
    pub worker: Option<WorkerRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_snapshot_without_completeness_is_explicitly_uncertain() {
        let context: BatchContext = serde_json::from_value(serde_json::json!({
            "project_root":"fixture","session_id":"session","agent_id":null,"turn_id":"turn",
            "prompt":"Visible prompt","captured_from":"visible_hooks"
        }))
        .unwrap();
        assert!(context.incomplete);
        assert_eq!(context.gaps, vec!["legacy_snapshot_completeness_unknown"]);
    }
}
