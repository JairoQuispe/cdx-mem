//! Admission of visible Codex hook fields only. No transcript/model-request reads.
use super::{
    capture_model::CapturedEvent,
    model::{MemoryError, Result},
    store::redact_visible,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub const MAX_HOOK_BYTES: usize = 1024 * 1024;
const MAX_PAYLOAD_BYTES: usize = 8 * 1024;
fn enabled() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CapturePolicy {
    #[serde(default = "enabled")]
    pub enabled: bool,
    pub exclude_paths: Vec<String>,
}
impl Default for CapturePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            exclude_paths: vec![],
        }
    }
}
pub struct NormalizedHook {
    pub cwd: PathBuf,
    pub event: CapturedEvent,
    pub checkpoint_requested: bool,
}
pub enum Admission {
    Event(Box<NormalizedHook>),
    Skipped(&'static str),
}
#[derive(Default)]
struct Changes {
    redacted: bool,
    truncated: bool,
}
fn invalid() -> MemoryError {
    MemoryError::InvalidInput("Invalid visible hook event.")
}

fn bounded_id(value: Option<&Value>) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= 256 && !s.chars().any(char::is_control) => {
            Ok((!s.trim().is_empty()).then(|| s.to_owned()))
        }
        _ => Err(invalid()),
    }
}
fn clip(text: &str, bytes: usize, changes: &mut Changes) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    changes.truncated = true;
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}
fn visible_string(text: &str, budget: &mut usize, changes: &mut Changes) -> String {
    let mut text = text.to_owned();
    for (begin, end) in [
        ("<cdx-mem-context>", "</cdx-mem-context>"),
        ("[cdx-mem-context]", "[/cdx-mem-context]"),
        ("<codex-memory-context>", "</codex-memory-context>"),
        ("[codex-memory-context]", "[/codex-memory-context]"),
    ] {
        for _ in 0..16 {
            let Some(start) = text.find(begin) else {
                break;
            };
            let tail = &text[start + begin.len()..];
            let finish = tail
                .find(end)
                .map_or(text.len(), |n| start + begin.len() + n + end.len());
            text.replace_range(start..finish, "");
            changes.redacted = true;
        }
    }
    let without_controls: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        .collect();
    changes.redacted |= without_controls != text;
    let (text, redacted) = redact_visible(&without_controls);
    changes.redacted |= redacted;
    let value = clip(&text, (*budget).min(8192), changes);
    *budget = budget.saturating_sub(value.len());
    value
}
fn sanitize(value: &Value, budget: &mut usize, depth: usize, changes: &mut Changes) -> Value {
    if depth > 6 || *budget == 0 {
        changes.truncated = true;
        return json!("[TRUNCATED]");
    }
    *budget = budget.saturating_sub(4);
    match value {
        Value::String(text) => json!(visible_string(text, budget, changes)),
        Value::Array(values) => {
            changes.truncated |= values.len() > 16;
            Value::Array(
                values
                    .iter()
                    .take(16)
                    .map(|v| sanitize(v, budget, depth + 1, changes))
                    .collect(),
            )
        }
        Value::Object(values) => {
            changes.truncated |= values.len() > 32;
            let mut result = Map::new();
            for (key, value) in values.iter().take(32) {
                let lower = key.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "analysis"
                        | "reasoning"
                        | "thinking"
                        | "chain_of_thought"
                        | "private_context"
                        | "scratchpad"
                        | "transcript_path"
                        | "system_prompt"
                        | "hidden_context"
                ) {
                    changes.redacted = true;
                    continue;
                }
                let key = clip(key, 64, changes);
                *budget = budget.saturating_sub(key.len());
                let value = if matches!(
                    lower.as_str(),
                    "authorization"
                        | "password"
                        | "passwd"
                        | "api_key"
                        | "apikey"
                        | "access_token"
                        | "refresh_token"
                        | "client_secret"
                        | "secret"
                        | "connection_string"
                ) || lower.ends_with("_password")
                    || lower.ends_with("_secret")
                {
                    changes.redacted = true;
                    json!("[REDACTED]")
                } else {
                    sanitize(value, budget, depth + 1, changes)
                };
                result.insert(key, value);
            }
            Value::Object(result)
        }
        other => other.clone(),
    }
}
fn own_tool(name: &str) -> bool {
    [
        "memory_save",
        "memory_search",
        "memory_related",
        "memory_get",
        "memory_update",
        "memory_forget",
        "memory_status",
        "memory_timeline",
        "memory_branches",
        "memory_code",
        "capture_event",
        "hook_event",
    ]
    .iter()
    .any(|own| {
        name == *own || name.ends_with(&format!("__{own}")) || name.ends_with(&format!(".{own}"))
    }) || name.contains("cdx_mem")
        || name.contains("cdx-mem")
        || name.contains("codex_memory")
        || name.contains("codex-memory")
}
pub(super) fn sensitive_target(input: &Value, policy: &CapturePolicy) -> bool {
    fn strings(value: &Value, target: &mut String) {
        match value {
            Value::String(value) => {
                target.push_str(value);
                target.push('\n');
            }
            Value::Array(values) => {
                for value in values {
                    strings(value, target);
                }
            }
            Value::Object(values) => {
                for value in values.values() {
                    strings(value, target);
                }
            }
            _ => (),
        }
    }
    let mut text = String::new();
    strings(input, &mut text);
    let text = text.replace('/', "\\").to_lowercase();
    [
        ".env",
        ".pem",
        "id_rsa",
        "credentials.json",
        "secrets.json",
        ".hook-ipc",
        "credentials\\",
        "secrets\\",
    ]
    .iter()
    .any(|p| text.contains(p))
        || policy
            .exclude_paths
            .iter()
            .filter(|p| !p.is_empty())
            .any(|p| text.contains(&p.replace('/', "\\").to_lowercase()))
}
fn outcome(response: &Value) -> &'static str {
    let Some(object) = response.as_object() else {
        return "unknown";
    };
    let code = object
        .get("exit_code")
        .or_else(|| object.get("exitCode"))
        .and_then(Value::as_i64);
    if code.is_some_and(|n| n != 0)
        || object.get("success") == Some(&json!(false))
        || object.get("isError").or_else(|| object.get("is_error")) == Some(&json!(true))
        || object
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| matches!(s, "failed" | "error" | "cancelled" | "timed_out"))
    {
        return "failed";
    }
    if code == Some(0) || object.get("success") == Some(&json!(true)) {
        return "succeeded";
    }
    "unknown"
}
pub fn normalize(bytes: &[u8], policy: &CapturePolicy) -> Result<Admission> {
    if !policy.enabled || super::env_var("CDX_MEM_CAPTURE").as_deref() == Ok("0") {
        return Ok(Admission::Skipped("disabled"));
    }
    if super::env_var("CDX_MEM_OBSERVER").as_deref() == Ok("1") {
        return Ok(Admission::Skipped("observer"));
    }
    if bytes.len() > MAX_HOOK_BYTES {
        return Err(invalid());
    }
    let value: Value = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map_err(|_| invalid())?;
    if value.get("cdx_mem_observer") == Some(&json!(true))
        || value.get("codex_memory_observer") == Some(&json!(true))
    {
        return Ok(Admission::Skipped("observer"));
    }
    let kind = value
        .get("hook_event_name")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    if ![
        "SessionStart",
        "UserPromptSubmit",
        "PostToolUse",
        "Stop",
        "PreCompact",
        "PostCompact",
        "SubagentStart",
        "SubagentStop",
        "SessionEnd",
    ]
    .contains(&kind)
    {
        return Ok(Admission::Skipped("unsupported_event"));
    }
    let session_id = bounded_id(value.get("session_id"))?.ok_or_else(invalid)?;
    let cwd = PathBuf::from(
        value
            .get("cwd")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?,
    );
    if !cwd.is_absolute() {
        return Err(invalid());
    }
    let mut changes = Changes::default();
    let mut checkpoint_requested = false;
    let raw = match kind {
        "UserPromptSubmit" => {
            let prompt = value
                .get("prompt")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            if prompt.trim().is_empty() {
                return Ok(Admission::Skipped("empty_prompt"));
            }
            // Sanitization can remove a prefix or join tokens. Only the original command counts.
            checkpoint_requested = prompt.split_whitespace().next() == Some("$memory-checkpoint");
            json!({"prompt":prompt})
        }
        "PostToolUse" => {
            let tool = value
                .get("tool_name")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            if tool.len() > 256 {
                return Err(invalid());
            }
            let input = value.get("tool_input").unwrap_or(&Value::Null);
            if own_tool(tool) {
                return Ok(Admission::Skipped("own_memory_tool"));
            }
            let command = input
                .get("command")
                .or_else(|| input.get("cmd"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if [
                "cdx-mem.exe",
                "cdx-mem ",
                "codex-memory.exe",
                "codex-memory ",
            ]
            .iter()
            .any(|name| command.contains(name))
            {
                return Ok(Admission::Skipped("own_process"));
            }
            let response = value.get("tool_response").unwrap_or(&Value::Null);
            if sensitive_target(input, policy) {
                changes.redacted = true;
                json!({"tool_name":tool,"outcome":outcome(response),"excluded_sensitive_target":true})
            } else {
                let input = sanitize(input, &mut 1024, 0, &mut changes);
                let result = sanitize(response, &mut 4096, 0, &mut changes);
                json!({"tool_name":tool,"tool_input":input,"tool_response":result,"outcome":outcome(response)})
            }
        }
        "Stop" | "SubagentStop" => {
            if value.get("stop_hook_active") == Some(&json!(true)) {
                return Ok(Admission::Skipped("stop_reentry"));
            }
            let message = value.get("last_assistant_message").and_then(Value::as_str);
            json!({"last_assistant_message":message,"message_available":message.is_some()})
        }
        "SessionStart" | "SubagentStart" => {
            json!({"source":value.get("source"),"agent_type":value.get("agent_type")})
        }
        "PreCompact" | "PostCompact" => {
            json!({"trigger":value.get("trigger"),"context_reset":kind=="PostCompact"})
        }
        "SessionEnd" => json!({"reason":value.get("reason")}),
        _ => unreachable!(),
    };
    let mut payload = sanitize(&raw, &mut 6144, 0, &mut changes);
    let encoded = serde_json::to_string(&payload).map_err(|_| invalid())?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        payload =
            json!({"visible_excerpt":clip(&encoded,3000,&mut changes),"content_truncated":true});
        changes.truncated = true;
    }
    Ok(Admission::Event(Box::new(NormalizedHook {
        cwd,
        checkpoint_requested,
        event: CapturedEvent {
            branch: None,
            branch_generation: 0,
            schema_version: 1,
            kind: kind.to_owned(),
            session_id,
            agent_id: bounded_id(value.get("agent_id"))?,
            parent_agent_id: bounded_id(value.get("parent_agent_id"))?,
            tool_use_id: bounded_id(value.get("tool_use_id"))?,
            event_id: bounded_id(value.get("event_id"))?,
            turn_id: bounded_id(value.get("turn_id"))?,
            payload,
            redacted: changes.redacted,
            truncated: changes.truncated,
            timestamp: value.get("timestamp").and_then(Value::as_i64),
            sequence: value.get("sequence").and_then(Value::as_i64),
        },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn base(kind: &str) -> Value {
        json!({"hook_event_name":kind,"session_id":"session-A","turn_id":"turn-A","cwd":std::env::current_dir().unwrap()})
    }
    fn admitted(value: Value) -> CapturedEvent {
        match normalize(
            &serde_json::to_vec(&value).unwrap(),
            &CapturePolicy::default(),
        )
        .unwrap()
        {
            Admission::Event(event) => event.event,
            Admission::Skipped(reason) => panic!("unexpected skip: {reason}"),
        }
    }
    #[test]
    fn captures_failed_edits_and_external_mcp_without_promoting_failure_to_success() {
        let mut value = base("PostToolUse");
        value["tool_name"] = json!("apply_patch");
        value["tool_use_id"] = json!("call-A");
        value["tool_input"] = json!({"patch":"visible patch"});
        value["tool_response"] = json!({"exit_code":7,"output":"visible failure"});
        let event = admitted(value.clone());
        assert_eq!(event.payload["outcome"], "failed");
        assert_eq!(event.payload["tool_response"]["output"], "visible failure");
        value["tool_name"] = json!("mcp__external__lookup");
        assert_eq!(admitted(value).tool_use_id.as_deref(), Some("call-A"));
    }
    #[test]
    fn only_visible_fields_survive_and_secrets_are_filtered_before_admission() {
        let mut value = base("PostToolUse");
        value["tool_name"] = json!("Read");
        value["transcript_path"] = json!("never-read");
        value["reasoning"] = json!("private-never-capture");
        value["tool_input"] = json!({"file_path":"src/app.rs"});
        value["tool_response"] =
            json!({"output":"password=super-secret-123","analysis":"hidden-private"});
        let event = admitted(value);
        let encoded = serde_json::to_string(&event).unwrap();
        for absent in [
            "super-secret-123",
            "private-never-capture",
            "hidden-private",
            "never-read",
        ] {
            assert!(!encoded.contains(absent));
        }
        assert!(event.redacted);
    }
    #[test]
    fn repeated_prompt_text_keeps_distinct_host_turn_ids_and_final_message() {
        let mut first = base("UserPromptSubmit");
        first["prompt"] = json!("same request");
        let mut second = first.clone();
        second["turn_id"] = json!("turn-B");
        assert_ne!(admitted(first).turn_id, admitted(second).turn_id);
        let mut stop = base("Stop");
        stop["last_assistant_message"] = json!("Decidimos usar SQLite.");
        assert_eq!(
            admitted(stop).payload["last_assistant_message"],
            "Decidimos usar SQLite."
        );
    }
    #[test]
    fn own_memory_tools_observer_and_reinjected_blocks_do_not_feed_back() {
        let mut value = base("PostToolUse");
        for name in [
            "mcp__cdx_mem__memory_get",
            "mcp__codex_memory__memory_get",
            "memory_related",
            "memory.memory_related",
            "mcp__memory__memory_related",
            "memory_code",
            "memory.memory_code",
            "mcp__memory__memory_code",
            "memory_branches",
            "hook_event",
            "memory.hook_event",
            "mcp__memory__hook_event",
        ] {
            value["tool_name"] = json!(name);
            assert!(
                matches!(
                    normalize(
                        &serde_json::to_vec(&value).unwrap(),
                        &CapturePolicy::default()
                    )
                    .unwrap(),
                    Admission::Skipped("own_memory_tool")
                ),
                "captured own tool {name}"
            );
        }
        for marker in ["cdx_mem_observer", "codex_memory_observer"] {
            let mut observer = value.clone();
            observer[marker] = json!(true);
            assert!(matches!(
                normalize(
                    &serde_json::to_vec(&observer).unwrap(),
                    &CapturePolicy::default()
                )
                .unwrap(),
                Admission::Skipped("observer")
            ));
        }
        for name in ["cdx-mem", "codex-memory"] {
            let mut prompt = base("UserPromptSubmit");
            prompt["prompt"] = json!(format!(
                "new request <{name}-context>old-memory</{name}-context>"
            ));
            assert!(!admitted(prompt).payload.to_string().contains("old-memory"));
        }
    }
    #[test]
    fn exclusions_keep_only_metadata_and_oversized_unicode_is_bounded() {
        for path in [
            ".env",
            "memory.hook-ipc.json",
            "memory.hook-ipc-instance.tmp",
        ] {
            let mut value = base("PostToolUse");
            value["tool_name"] = json!("Bash");
            value["tool_input"] = json!({"command":format!("Get-Content {path}")});
            value["tool_response"] = json!("RAW_SECRET");
            assert!(sensitive_target(
                &json!({"files":[path]}),
                &CapturePolicy::default()
            ));
            assert!(!admitted(value).payload.to_string().contains("RAW_SECRET"));
        }
        let mut prompt = base("UserPromptSubmit");
        prompt["prompt"] = json!("á".repeat(40_000));
        let event = admitted(prompt);
        assert!(event.truncated);
        assert!(event.payload.to_string().len() < MAX_PAYLOAD_BYTES);
    }
    #[test]
    fn configured_windows_exclusion_matches_raw_paths_instead_of_json_escapes() {
        let mut value = base("PostToolUse");
        value["tool_name"] = json!("Read");
        value["tool_input"] = json!({"file_path":"C:\\project\\private\\nested\\config.txt"});
        value["tool_response"] = json!("DO_NOT_PERSIST_EXCLUDED_OUTPUT");
        let policy = CapturePolicy {
            enabled: true,
            exclude_paths: vec!["C:\\project\\private\\nested".to_owned()],
        };
        let event = match normalize(&serde_json::to_vec(&value).unwrap(), &policy).unwrap() {
            Admission::Event(e) => e,
            _ => panic!("unexpected skip"),
        };
        assert!(
            !event
                .event
                .payload
                .to_string()
                .contains("DO_NOT_PERSIST_EXCLUDED_OUTPUT")
        );
    }
}
