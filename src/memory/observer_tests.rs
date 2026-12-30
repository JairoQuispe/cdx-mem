//! Observer contracts tested through visible, versioned DTO fixtures only.
use super::*;
use serde_json::json;
use tempfile::tempdir;

const EVENT: &str = "evt_11111111111111111111111111111111";
const PROMPT: &str = "evt_22222222222222222222222222222222";
const UNKNOWN: &str = "evt_99999999999999999999999999999999";

#[test]
fn runtime_yields_on_a_writer_and_retries_the_same_outcome_under_its_old_epoch() {
    use crate::memory::{capture_model::CapturedEvent, capture_store::CaptureStore};

    let temporary = tempdir().unwrap();
    let scope = Scope::resolve(temporary.path()).unwrap();
    let database = temporary.path().join("memory.sqlite3");
    let mut runtime = ObserverRuntime::new(&database);
    runtime.tick().unwrap();
    let policy = ObserverPolicy {
        enabled: true,
        ..Default::default()
    };
    write_policy(&scope, &policy).unwrap();
    let mut observer = ObserverStore::open(&database).unwrap();
    observer.configure(&scope, true, 0, &policy.limits).unwrap();
    let mut capture = CaptureStore::open(&database).unwrap();
    let quote = "Decidimos usar SQLite para almacenar datos locales.";
    for (kind, payload) in [
        ("UserPromptSubmit", json!({"prompt":quote})),
        ("Stop", json!({"last_assistant_message":quote})),
    ] {
        let event: CapturedEvent = serde_json::from_value(json!({
            "kind":kind,"session_id":"busy-outcome","turn_id":"busy-turn","payload":payload
        }))
        .unwrap();
        capture.ingest(&scope, &event).unwrap();
    }
    let owner = capture.register_worker(17, 19).unwrap().unwrap();
    let job = capture.claim(&owner.token, 30).unwrap().unwrap();
    capture.complete_batch(&job.id, &owner.token).unwrap();
    capture.release_worker(&owner.token).unwrap();
    observer.enqueue(&scope, 20).unwrap();
    let claim = observer.claim(&scope, 30).unwrap().unwrap();
    let claim_id = claim.id.clone();
    observer
        .record_provider(
            &scope,
            &claim.id,
            &claim.claim_token,
            &json!({
                "pid":1,"birth":1,"isolation_verified":true,"retries_disabled":true,
                "tool_count":0,"instruction_sources":[],"mcp_servers":[]
            }),
        )
        .unwrap();
    observer
        .mark_dispatched(&scope, &claim.id, &claim.claim_token)
        .unwrap();
    let event = claim
        .payload
        .events
        .iter()
        .find(|event| event.event.kind == "Stop")
        .unwrap();
    let output = answer("decision", "SQLite", quote, &[(event.id.as_str(), quote)]);
    validate_output(&claim, &output).unwrap();
    let (tx, rx) = mpsc::channel();
    tx.send(ProviderOutcome {
        category: ProviderCategory::Completed,
        reason: "completed",
        dispatched: true,
        output: Some(output),
        usage: Some(crate::memory::observer_model::ProviderUsage {
            input_tokens: Some(100),
            cached_input_tokens: Some(20),
            output_tokens: Some(40),
        }),
        isolation: None,
    })
    .unwrap();
    drop(tx);
    runtime.active = Some(ActiveInference {
        scope: scope.clone(),
        claim,
        cancel: Arc::new(AtomicBool::new(false)),
        rx,
        outcome: None,
        join: None,
    });
    let blocker = rusqlite::Connection::open(&database).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    for _ in 0..2 {
        let started = Instant::now();
        assert!(matches!(runtime.tick(), Err(MemoryError::Busy)));
        assert!(started.elapsed() < Duration::from_millis(250));
        let active = runtime.active.as_ref().unwrap();
        assert_eq!(active.claim.id, claim_id);
        assert!(active.outcome.is_some());
    }
    blocker.execute_batch("ROLLBACK").unwrap();
    observer
        .configure(&scope, false, 0, &policy.limits)
        .unwrap();
    observer.configure(&scope, true, 0, &policy.limits).unwrap();
    runtime.tick().unwrap();
    assert!(!runtime.active());
    let state: String = blocker
        .query_row(
            "SELECT state FROM observer_jobs WHERE id=?",
            [&claim_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_ne!(state, "completed");
    assert_eq!(
        blocker
            .query_row("SELECT COUNT(*) FROM memories", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

fn claim(kind: &str, payload: Value) -> ClaimedObservation {
    serde_json::from_value(json!({
        "id":"obs_11111111111111111111111111111111",
        "batch_id":"bat_11111111111111111111111111111111",
        "project_id":"prj_11111111111111111111111111111111",
        "claim_token":"12345678901234567890123456789012",
        "attempt_id":"obs_22222222222222222222222222222222",
        "lease_until_ms":300001,"expires_at_ms":300001,"max_output_tokens":1000,
        "context_prompt_event_id":null,"consolidation_candidates":[],
        "payload":{
            "schema_version":1,"project_id":"prj_11111111111111111111111111111111",
            "context":{"project_root":"fixture","session_id":"session-visible",
                "agent_id":null,"turn_id":"turn-visible","prompt":null,
                "captured_from":"visible_hooks","incomplete":false,"gaps":[]},
            "events":[{"id":EVENT,"project_id":"prj_11111111111111111111111111111111",
                "sequence":1,"received_at_ms":1,"expires_at_ms":86400001,
                "identity_known":true,"event":{"schema_version":1,"kind":kind,
                    "session_id":"session-visible","turn_id":"turn-visible","payload":payload}}],
            "budgets":{"max_input_characters":18000,"approximate_input_tokens":6000,
                "max_output_tokens":1000,"max_calls":1}
        }
    }))
    .unwrap()
}

fn final_claim(text: &str) -> ClaimedObservation {
    claim(
        "Stop",
        json!({"last_assistant_message":text,"message_available":true}),
    )
}

fn answer(kind: &str, title: &str, text: &str, quotes: &[(&str, &str)]) -> ObservationOutput {
    serde_json::from_value(json!({"schema_version":1,"memories":[{
        "kind":kind,"title":title,"text":text,"files":[],"supersedes_id":null,
        "evidence_event_ids":quotes.iter().map(|(id,_)|*id).collect::<Vec<_>>(),
        "evidence_quotes":quotes.iter().map(|(id,quote)|json!({"event_id":id,"quote":quote})).collect::<Vec<_>>()
    }]})).unwrap()
}

#[test]
fn accepts_faithful_reordered_spanish_summary_and_canonical_verbs() {
    let quote = "Decidimos usar SQLite para almacenar datos locales.";
    let claim = final_claim(quote);
    for text in [
        "Para datos locales, elegimos utilizar SQLite.",
        "SQLite: decidimos almacenar datos locales.",
    ] {
        let output = answer("decision", "Decisión SQLite", text, &[(EVENT, quote)]);
        assert_eq!(validate_output(&claim, &output), Ok(()), "{text}");
    }
}

#[test]
fn final_response_without_tools_supports_decision_and_copied_prompt_has_exact_id() {
    let quote = "Decidimos usar SQLite para almacenar datos locales.";
    let mut claim = final_claim(quote);
    assert_eq!(
        validate_output(
            &claim,
            &answer(
                "decision",
                "SQLite",
                "Elegimos usar SQLite.",
                &[(EVENT, quote)]
            )
        ),
        Ok(())
    );
    claim.context_prompt_event_id = Some(PROMPT.to_owned());
    claim.payload.context.prompt = Some(json!("Debe usar SQLite para almacenar datos locales."));
    let output = answer(
        "constraint",
        "SQLite",
        "Debe usar SQLite.",
        &[(PROMPT, "Debe usar SQLite para almacenar datos locales.")],
    );
    assert_eq!(validate_output(&claim, &output), Ok(()));
}

#[test]
fn rejects_postgresql_entities_numbers_and_forged_event_ids_or_quotes() {
    let quote = "Decidimos usar SQLite 3 en src/catalog.rs.";
    let claim = final_claim(quote);
    for text in ["Decidimos usar PostgreSQL 3.", "Decidimos usar SQLite 4."] {
        assert_eq!(
            validate_output(
                &claim,
                &answer("decision", "Decisión", text, &[(EVENT, quote)])
            ),
            Err(ObserverFailure::InvalidEvidence)
        );
    }
    for (id, citation) in [
        (UNKNOWN, quote),
        (EVENT, "Decidimos usar PostgreSQL 3 en src/catalog.rs."),
    ] {
        assert_eq!(
            validate_output(
                &claim,
                &answer(
                    "decision",
                    "Decisión",
                    "Decidimos usar SQLite 3.",
                    &[(id, citation)]
                )
            ),
            Err(ObserverFailure::InvalidEvidence)
        );
    }
    let mut files = answer(
        "decision",
        "SQLite",
        "Decidimos usar SQLite 3.",
        &[(EVENT, quote)],
    );
    files.memories[0].files = vec!["src/missing.rs".to_owned()];
    assert_eq!(
        validate_output(&claim, &files),
        Err(ObserverFailure::InvalidEvidence)
    );
}

#[test]
fn rejects_lost_negation_and_inverted_negation_roles() {
    let quote = "Decidimos no usar SQLite.";
    assert_eq!(
        validate_output(
            &final_claim(quote),
            &answer(
                "decision",
                "Decisión",
                "Decidimos usar SQLite.",
                &[(EVENT, quote)]
            )
        ),
        Err(ObserverFailure::InvalidEvidence)
    );
    let quote = "Decidimos no usar PostgreSQL y usar SQLite.";
    assert_eq!(
        validate_output(
            &final_claim(quote),
            &answer(
                "decision",
                "Decisión",
                "Decidimos no usar SQLite y usar PostgreSQL.",
                &[(EVENT, quote)]
            )
        ),
        Err(ObserverFailure::InvalidEvidence)
    );
}

#[test]
fn negative_titles_cannot_invert_or_drop_the_source_negation() {
    let quote = "Decidimos usar SQLite y no usar PostgreSQL.";
    let claim = final_claim(quote);
    for title in [
        "Usar PostgreSQL y no SQLite",
        "usar PostgreSQL",
        "Usar SQLite y PostgreSQL",
    ] {
        assert_eq!(
            validate_output(&claim, &answer("decision", title, quote, &[(EVENT, quote)])),
            Err(ObserverFailure::InvalidEvidence),
            "{title}"
        );
    }
    assert_eq!(
        validate_output(&claim, &answer("decision", quote, quote, &[(EVENT, quote)])),
        Ok(())
    );
}

#[test]
fn rejects_technical_identifier_case_replacement() {
    let quote = "Decidimos usar APIKey.";
    assert_eq!(
        validate_output(
            &final_claim(quote),
            &answer(
                "decision",
                "Decisión",
                "Decidimos usar apikey.",
                &[(EVENT, quote)]
            )
        ),
        Err(ObserverFailure::InvalidEvidence)
    );
}

#[test]
fn proposals_cannot_become_decisions_solutions_or_unqualified_findings() {
    let quote = "Proponemos usar SQLite.";
    for kind in ["decision", "solution", "finding"] {
        assert_eq!(
            validate_output(
                &final_claim(quote),
                &answer(kind, "SQLite", "Usar SQLite.", &[(EVENT, quote)])
            ),
            Err(ObserverFailure::InvalidEvidence),
            "{kind}"
        );
    }
}

#[test]
fn solution_requires_successful_cited_tool_and_accepts_visible_success() {
    let quote = "Corregido el error SQLite; pruebas pasaron.";
    let output = answer(
        "solution",
        "Solución SQLite",
        "Error SQLite corregido; pruebas pasaron.",
        &[(EVENT, quote)],
    );
    let failed = claim(
        "PostToolUse",
        json!({"tool_name":"Bash","outcome":"failed","tool_response":{"exit_code":1,"output":quote}}),
    );
    assert_eq!(
        validate_output(&failed, &output),
        Err(ObserverFailure::InvalidEvidence)
    );
    let succeeded = claim(
        "PostToolUse",
        json!({"tool_name":"Bash","outcome":"succeeded","tool_response":{"exit_code":0,"output":quote}}),
    );
    assert_eq!(validate_output(&succeeded, &output), Ok(()));
}

#[test]
fn trivial_session_accepts_zero_memories_and_rejects_invalid_schema() {
    let claim = final_claim("Gracias.");
    let mut empty: ObservationOutput =
        serde_json::from_value(json!({"schema_version":1,"memories":[]})).unwrap();
    assert_eq!(validate_output(&claim, &empty), Ok(()));
    empty.schema_version = 99;
    assert_eq!(
        validate_output(&claim, &empty),
        Err(ObserverFailure::InvalidOutput)
    );
    assert!(serde_json::from_value::<ObservationOutput>(json!({"memories":[]})).is_err());
}

#[test]
fn policy_write_preserves_capture_and_rewrites_existing_windows_file() {
    let tmp = tempdir().unwrap();
    let scope = Scope::resolve(tmp.path()).unwrap();
    let directory = tmp.path().join(".codex");
    fs::create_dir(&directory).unwrap();
    let path = directory.join("memory.json");
    let capture = json!({"enabled":false,"exclude_paths":["secrets/**","src/Private.rs"]});
    fs::write(
        &path,
        serde_json::to_vec(&json!({"capture":capture,"project_note":"keep me"})).unwrap(),
    )
    .unwrap();
    let mut policy = ObserverPolicy {
        enabled: true,
        ..Default::default()
    };
    write_policy(&scope, &policy).unwrap();
    assert!(load_policy(&scope).unwrap().enabled);
    let stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["capture"], capture);
    assert_eq!(stored["project_note"], "keep me");
    let capture_policy = crate::memory::capture_runtime::load_policy(&scope).unwrap();
    assert!(!capture_policy.enabled);
    assert_eq!(
        capture_policy.exclude_paths,
        vec!["secrets/**", "src/Private.rs"]
    );
    policy.enabled = false;
    write_policy(&scope, &policy).unwrap();
    assert!(!load_policy(&scope).unwrap().enabled);
    let stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["capture"], capture);
    assert!(fs::read_dir(directory).unwrap().all(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_none_or(|ext| ext != "tmp")
    }));
}

#[test]
fn policy_migrates_legacy_capture_without_changing_opt_out_or_paths() {
    let tmp = tempdir().unwrap();
    let scope = Scope::resolve(tmp.path()).unwrap();
    let directory = tmp.path().join(".codex");
    fs::create_dir(&directory).unwrap();
    let path = directory.join("memory.json");
    fs::write(
        &path,
        br#"{"enabled":false,"exclude_paths":["private/**"]}"#,
    )
    .unwrap();
    write_policy(
        &scope,
        &ObserverPolicy {
            enabled: true,
            ..Default::default()
        },
    )
    .unwrap();
    let stored: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(stored.get("enabled").is_none());
    assert_eq!(
        stored["capture"],
        json!({"enabled":false,"exclude_paths":["private/**"]})
    );
    let capture = crate::memory::capture_runtime::load_policy(&scope).unwrap();
    assert!(!capture.enabled);
    assert_eq!(capture.exclude_paths, vec!["private/**"]);
}

#[test]
fn observer_only_configuration_keeps_default_capture_policy_and_reloads() {
    let tmp = tempdir().unwrap();
    let scope = Scope::resolve(tmp.path()).unwrap();
    write_policy(
        &scope,
        &ObserverPolicy {
            enabled: true,
            ..Default::default()
        },
    )
    .unwrap();
    let capture = crate::memory::capture_runtime::load_policy(&scope).unwrap();
    assert!(capture.enabled);
    assert!(capture.exclude_paths.is_empty());
    assert!(load_policy(&scope).unwrap().enabled);
}
