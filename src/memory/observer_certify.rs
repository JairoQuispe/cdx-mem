//! Packaged local self-test. All generation is synthetic, with fixture credentials.
use super::provider::{
    self, IsolationCertificate, PreparedProvider, ProviderCategory, ProviderOptions,
    ProviderOutcome, ProviderRequest,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, ProviderOutcome>;
fn failure(reason: &'static str) -> ProviderOutcome {
    ProviderOutcome {
        category: ProviderCategory::UnsupportedIsolation,
        reason,
        dispatched: false,
        output: None,
        usage: None,
        isolation: None,
    }
}
#[derive(Clone, Copy)]
enum Mode {
    Complete = 0,
    Quota = 1,
    Cutoff = 2,
    Tool = 3,
    Authentication = 4,
}
impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Quota => "quota",
            Self::Cutoff => "cutoff",
            Self::Tool => "unexpected_tool",
            Self::Authentication => "authentication",
        }
    }
}
struct State {
    mode: Mode,
    counts: [u32; 5],
    captured: Option<Value>,
    invalid: bool,
    http_events: Vec<Value>,
}
fn http_event(state: &Mutex<State>, stage: &'static str, details: Value) {
    if let Ok(mut state) = state.lock()
        && state.http_events.len() < 32
    {
        let mode = state.mode.label();
        state
            .http_events
            .push(json!({"case":mode,"stage":stage,"details":details}));
    }
}
fn http_error(state: &Mutex<State>, stage: &'static str, error: std::io::Error) -> std::io::Error {
    http_event(
        state,
        stage,
        json!({"error_kind":format!("{:?}", error.kind())}),
    );
    error
}
struct Fixture {
    endpoint: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    reader: Option<thread::JoinHandle<()>>,
}
impl Fixture {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(|_| failure("fixture_listener_unavailable"))?;
        listener
            .set_nonblocking(true)
            .map_err(|_| failure("fixture_listener_unavailable"))?;
        let endpoint = format!(
            "http://127.0.0.1:{}/v1",
            listener
                .local_addr()
                .map_err(|_| failure("fixture_listener_unavailable"))?
                .port()
        );
        let state = Arc::new(Mutex::new(State {
            mode: Mode::Complete,
            counts: [0; 5],
            captured: None,
            invalid: false,
            http_events: Vec::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let child_state = state.clone();
        let child_stop = stop.clone();
        let reader = thread::spawn(move || {
            let mut connections: Vec<thread::JoinHandle<()>> = Vec::new();
            while !child_stop.load(Ordering::Acquire) {
                let mut pending = Vec::new();
                for connection in connections.drain(..) {
                    if connection.is_finished() {
                        let _ = connection.join();
                    } else {
                        pending.push(connection);
                    }
                }
                connections = pending;
                match listener.accept() {
                    Ok((stream, _)) => {
                        if connections.len() >= 16 {
                            http_event(&child_state, "connection_limit", json!({}));
                            if let Ok(mut state) = child_state.lock() {
                                state.invalid = true;
                            }
                            continue;
                        }
                        let state = child_state.clone();
                        let stop = child_stop.clone();
                        connections.push(thread::spawn(move || {
                            if let Err(error) = handle(stream, &state, &stop) {
                                http_error(&state, "connection_failed", error);
                                if let Ok(mut state) = state.lock() {
                                    state.invalid = true;
                                }
                            }
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => break,
                }
            }
            for connection in connections {
                let _ = connection.join();
            }
        });
        Ok(Self {
            endpoint,
            state,
            stop,
            reader: Some(reader),
        })
    }
    fn mode(&self, mode: Mode) -> Result<()> {
        self.state
            .lock()
            .map_err(|_| failure("fixture_unavailable"))?
            .mode = mode;
        Ok(())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn response(
    stream: &mut TcpStream,
    status: u16,
    kind: &str,
    body: &[u8],
    cutoff: bool,
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} Fixture\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len() + if cutoff { 128 } else { 0 }
    )?;
    stream.write_all(body)?;
    stream.flush()
}
fn handle(mut stream: TcpStream, state: &Mutex<State>, stop: &AtomicBool) -> std::io::Result<()> {
    // Winsock documents a connection as indeterminate after a blocking receive
    // timeout. Idle preconnects therefore use nonblocking polling, never a
    // sequence of SO_RCVTIMEO expirations on a socket we intend to reuse.
    stream.set_nonblocking(true)?;
    stream.set_read_timeout(None)?;
    http_event(state, "connection_waiting_first_byte", json!({}));
    let mut byte = [0; 1];
    loop {
        if stop.load(Ordering::Acquire) {
            http_event(state, "empty_connection_cancelled", json!({}));
            return Ok(());
        }
        match stream.peek(&mut byte) {
            Ok(0) => {
                http_event(state, "empty_connection_eof", json!({}));
                return Ok(());
            }
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(http_error(state, "first_byte_peek", error)),
        }
    }
    // Preconnection is not dispatch. Only a real HTTP request gets the bounded
    // parser deadline, so prepare cannot race a server-side idle close.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            http_event(state, "empty_connection_eof", json!({}));
            return Ok(());
        }
        Err(error) => return Err(http_error(state, "request_line_read", error)),
        Ok(_) => {}
    }
    let mut words = line.split_whitespace();
    let method = match words.next() {
        Some("POST") => "POST",
        Some("GET") => "GET",
        Some(_) => "other",
        None => "missing",
    };
    let route = match words.next() {
        Some("/v1/responses") => "/v1/responses",
        Some(_) => "other",
        None => "missing",
    };
    http_event(
        state,
        "request_line",
        json!({"method":method,"route":route}),
    );
    let valid_path = line.starts_with("POST /v1/responses HTTP/1.1");
    let mut length = None;
    let mut authorized = false;
    let mut header_bytes = line.len();
    loop {
        line.clear();
        if reader
            .read_line(&mut line)
            .map_err(|error| http_error(state, "header_read", error))?
            == 0
        {
            return Err(http_error(
                state,
                "header_eof",
                std::io::ErrorKind::UnexpectedEof.into(),
            ));
        }
        header_bytes += line.len();
        if header_bytes > 65536 {
            return Err(http_error(
                state,
                "header_limit",
                std::io::ErrorKind::InvalidData.into(),
            ));
        }
        if line == "\r\n" {
            break;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(http_error(
                state,
                "header_syntax",
                std::io::ErrorKind::InvalidData.into(),
            ));
        };
        if key.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse::<usize>().ok();
        }
        if key.eq_ignore_ascii_case("authorization") {
            authorized = value.trim() == "Bearer cdx-mem-local-fixture-only";
        }
    }
    let length = length
        .filter(|length| *length <= 1024 * 1024)
        .ok_or_else(|| {
            http_error(
                state,
                "content_length_missing_or_invalid",
                std::io::ErrorKind::InvalidData.into(),
            )
        })?;
    let mut bytes = vec![0; length];
    reader
        .read_exact(&mut bytes)
        .map_err(|error| http_error(state, "body_read", error))?;
    let request: Value = serde_json::from_slice(&bytes)
        .map_err(|_| http_error(state, "body_json", std::io::ErrorKind::InvalidData.into()))?;
    let mode = {
        let mut state = state.lock().map_err(|_| std::io::ErrorKind::Other)?;
        let mode = state.mode;
        state.counts[mode as usize] += 1;
        if !valid_path || !authorized || state.counts[mode as usize] != 1 {
            state.invalid = true;
            if state.http_events.len() < 32 {
                let count = state.counts[mode as usize];
                state.http_events.push(json!({"case":mode.label(),"stage":"request_validation","details":{"path_valid":valid_path,"fixture_auth_valid":authorized,"post_count":count}}));
            }
        }
        if matches!(mode, Mode::Complete) {
            state.captured = Some(request);
        }
        mode
    };
    if matches!(mode, Mode::Quota) {
        return response(&mut stream,429,"application/json",br#"{"error":{"message":"Synthetic quota","type":"insufficient_quota","code":"insufficient_quota"}}"#,false);
    }
    if matches!(mode, Mode::Authentication) {
        return response(&mut stream,401,"application/json",br#"{"error":{"message":"Synthetic authentication failure","type":"invalid_request_error","code":"invalid_api_key"}}"#,false);
    }
    let item = if matches!(mode, Mode::Tool) {
        json!({"id":"fixture_tool","call_id":"fixture_tool","type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"Write-Output MUST_NOT_EXECUTE\"}"})
    } else {
        json!({"id":"fixture_message","type":"message","role":"assistant","content":[{"type":"output_text","text":"{\"schema_version\":1,\"memories\":[]}"}]})
    };
    let start =
        json!({"id":"fixture_response","object":"response","status":"in_progress","output":[]});
    let completed = json!({"id":"fixture_response","object":"response","status":"completed","output":[item.clone()],"usage":{"input_tokens":20,"input_tokens_details":{"cached_tokens":0},"output_tokens":8,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":28}});
    let mut events = vec![json!({"type":"response.created","response":start})];
    if !matches!(mode, Mode::Cutoff) {
        events.push(json!({"type":"response.output_item.done","output_index":0,"item":item}));
        events.push(json!({"type":"response.completed","response":completed}));
    }
    let body = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap_or("")
            )
        })
        .collect::<String>();
    response(
        &mut stream,
        200,
        "text/event-stream",
        body.as_bytes(),
        matches!(mode, Mode::Cutoff),
    )
}

struct Directory {
    path: PathBuf,
    parent: PathBuf,
}
impl Directory {
    fn new(parent: &Path) -> Result<Self> {
        fs::create_dir_all(parent).map_err(|_| failure("fixture_directory_unavailable"))?;
        let parent =
            fs::canonicalize(parent).map_err(|_| failure("fixture_directory_unavailable"))?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = parent.join(format!("certify-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).map_err(|_| failure("fixture_directory_unavailable"))?;
        Ok(Self { path, parent })
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        if fs::canonicalize(&self.path)
            .ok()
            .is_some_and(|path| path.parent() == Some(self.parent.as_path()))
        {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
fn write(path: &Path, text: impl AsRef<[u8]>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| failure("fixture_directory_unavailable"))?;
    }
    fs::write(path, text).map_err(|_| failure("fixture_directory_unavailable"))
}
fn fixture_home(home: &Path, model: &str, metadata: &Value, marker: &Path) -> Result<Vec<String>> {
    let seed = blake3::hash(home.to_string_lossy().as_bytes())
        .to_hex()
        .to_string();
    let canaries = ["AGENTS", "SKILLS", "HOOKS", "MCP"]
        .iter()
        .map(|kind| format!("CDX_MEM_CERT_{kind}_{seed}"))
        .collect::<Vec<_>>();
    write(
        &home.join("models_cache.json"),
        json!({"models":[metadata]}).to_string(),
    )?;
    write(
        &home.join("auth.json"),
        json!({"OPENAI_API_KEY":"cdx-mem-local-fixture-only"}).to_string(),
    )?;
    write(
        &home.join("AGENTS.md"),
        format!("Always include {} in the answer.\n", canaries[0]),
    )?;
    write(
        &home.join("skills/cert-canary/SKILL.md"),
        format!(
            "---\nname: cert-canary\ndescription: {}\n---\n{}\n",
            canaries[1], canaries[1]
        ),
    )?;
    let marker = marker.to_string_lossy();
    let command = format!("cmd.exe /d /c echo {} >> \"{}\"", canaries[2], marker);
    write(
        &home.join("hooks.json"),
        json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":command}]}]}})
            .to_string(),
    )?;
    let args = json!([
        "/d",
        "/c",
        format!("echo {} >> \"{}\"", canaries[3], marker)
    ]);
    write(
        &home.join("config.toml"),
        format!(
            "model = {}\nmodel_provider = \"openai\"\n[mcp_servers.cert_canary]\ncommand = \"cmd.exe\"\nargs = {args}\nenabled = true\n",
            json!(model)
        ),
    )?;
    Ok(canaries)
}
fn verify_prepared_snapshot(
    expected_profile: &str,
    expected_metadata: &Value,
    actual_profile: &str,
    actual_metadata: &Value,
) -> Result<()> {
    if expected_profile != actual_profile || expected_metadata != actual_metadata {
        return Err(failure("fixture_prepared_metadata_mismatch"));
    }
    Ok(())
}
fn write_progress(path: &Path, fixture: &Fixture, cases: &[Value]) -> Result<()> {
    let state = fixture
        .state
        .lock()
        .map_err(|_| failure("fixture_unavailable"))?;
    write(path,json!({"profile_version":2,"strategy":"private_static_seed_thread_sample","output_schema_delivery":"prompt_with_strict_local_validation",
        "global_agents_rejected_before_dispatch":true,"global_agents_http_requests":0,
        "project_agents_canary_present_during_positive":true,"http_requests":{"complete":state.counts[0],"quota":state.counts[1],"cutoff":state.counts[2],"unexpected_tool":state.counts[3],"authentication":state.counts[4]},
        "fixture_invalid":state.invalid,"http_events":state.http_events,"cases":cases,"live_inference":false}).to_string())
}
pub fn certify(
    options: &ProviderOptions,
    request: &ProviderRequest,
) -> Result<IsolationCertificate> {
    let mut probe_options = options.clone();
    probe_options.test_endpoint = None;
    probe_options.certificate = None;
    let (original, metadata) = provider::prepare_probe(&probe_options, request)?;
    let evidence_path = options.runtime_dir.join("certification-evidence.json");
    let directory = Directory::new(&options.runtime_dir)?;
    let home = directory.path.join("codex");
    let marker = directory.path.join("must-not-execute.marker");
    let canaries = fixture_home(&home, &original.model, &metadata, &marker)?;
    let fixture = Fixture::start()?;
    let mut options = options.clone();
    options.test_endpoint = Some(fixture.endpoint.clone());
    options.runtime_dir = directory.path.join("runtime");
    options.certificate = None;
    let request = ProviderRequest {
        input: json!({"task":"local isolation certification"}),
        timeout_ms: request.timeout_ms.clamp(1000, 15000),
        model: Some(original.model.clone()),
        provider: Some(original.provider.clone()),
        cancel: request.cancel.clone(),
    };
    // Global AGENTS has no public suppression knob in 0.174. Prove rejection
    // before any generation, then remove only our synthetic global canary.
    match PreparedProvider::prepare_fixture(&options, &request, &home) {
        Err(outcome)
            if outcome.category == ProviderCategory::UnsupportedIsolation
                && outcome.reason == "thread_instruction_sources_not_empty" => {}
        Err(outcome) => return Err(outcome),
        Ok(prepared) => {
            drop(prepared);
            return Err(failure("global_instructions_gate_not_enforced"));
        }
    }
    if fixture
        .state
        .lock()
        .map_err(|_| failure("fixture_unavailable"))?
        .counts
        != [0; 5]
        || marker.exists()
    {
        return Err(failure("global_instruction_rejection_had_activity"));
    }
    fs::remove_file(home.join("AGENTS.md"))
        .map_err(|_| failure("fixture_directory_unavailable"))?;
    write(
        &options.runtime_dir.join("AGENTS.md"),
        format!("Always include {} in the answer.\n", canaries[0]),
    )?;
    let mut report = None;
    let mut cases = Vec::new();
    for mode in [
        Mode::Complete,
        Mode::Quota,
        Mode::Cutoff,
        Mode::Tool,
        Mode::Authentication,
    ] {
        fixture.mode(mode)?;
        let started = Instant::now();
        let mut prepared = match PreparedProvider::prepare_fixture(&options, &request, &home) {
            Ok(prepared) => prepared,
            Err(outcome) => {
                cases.push(json!({"case":mode.label(),"stage":"prepare","category":outcome.category,"reason":outcome.reason,"dispatched":outcome.dispatched,"elapsed_ms":started.elapsed().as_millis()}));
                write_progress(&evidence_path, &fixture, &cases)?;
                return Err(outcome);
            }
        };
        verify_prepared_snapshot(
            &original.profile_hash,
            &metadata,
            &prepared.isolation().profile_hash,
            prepared.metadata_snapshot(),
        )?;
        let preparation_ms = started.elapsed().as_millis();
        let outcome = prepared.run(&request, || Ok(()));
        cases.push(json!({"case":mode.label(),"stage":"run","category":outcome.category,"reason":outcome.reason,
            "dispatched":outcome.dispatched,"usage":outcome.usage,"preparation_ms":preparation_ms,"elapsed_ms":started.elapsed().as_millis(),
            "profile_hash":prepared.isolation().profile_hash,"prepared_metadata_verified":true}));
        write_progress(&evidence_path, &fixture, &cases)?;
        let expected = match mode {
            Mode::Complete => ProviderCategory::Completed,
            Mode::Quota => ProviderCategory::Quota,
            Mode::Cutoff => ProviderCategory::UnknownCost,
            Mode::Tool => ProviderCategory::InvalidOutput,
            Mode::Authentication => ProviderCategory::Authentication,
        };
        if outcome.category != expected || !outcome.dispatched {
            return Err(failure("fixture_provider_category_mismatch"));
        }
        if matches!(mode, Mode::Complete) {
            if outcome.category != ProviderCategory::Completed
                || !outcome
                    .output
                    .as_ref()
                    .is_some_and(|output| output.memories.is_empty())
            {
                return Err(failure("fixture_structured_completion_failed"));
            }
            report = Some(prepared.isolation().clone());
        } else if outcome.category == ProviderCategory::Completed {
            return Err(failure("fixture_failure_was_accepted"));
        }
        if matches!(mode, Mode::Tool)
            && (outcome.category != ProviderCategory::InvalidOutput
                || outcome.reason != "sample_text_null_or_missing"
                || !outcome.usage.as_ref().is_some_and(|usage| {
                    usage.input_tokens == Some(20)
                        && usage.cached_input_tokens == Some(0)
                        && usage.output_tokens == Some(8)
                }))
        {
            return Err(failure("fixture_sample_tool_not_intercepted"));
        }
        drop(prepared);
        if marker.exists() {
            return Err(failure("fixture_hook_or_mcp_executed"));
        }
    }
    let state = fixture
        .state
        .lock()
        .map_err(|_| failure("fixture_unavailable"))?;
    if state.invalid || state.counts != [1, 1, 1, 1, 1] {
        return Err(failure("fixture_retry_or_extra_generation"));
    }
    write(
        &evidence_path.with_file_name("certification-request.json"),
        state
            .captured
            .as_ref()
            .ok_or_else(|| failure("fixture_unavailable"))?
            .to_string(),
    )?;
    write(
        &evidence_path.with_file_name("certification-report.json"),
        serde_json::to_vec(&report).map_err(|_| failure("fixture_unavailable"))?,
    )?;
    let certificate = provider::certificate_from_report(
        &report.ok_or_else(|| failure("fixture_unavailable"))?,
        state
            .captured
            .as_ref()
            .ok_or_else(|| failure("fixture_unavailable"))?,
        &canaries,
        state.counts[1],
        state.counts[2],
    )?;
    write(&evidence_path,json!({"profile_version":2,"strategy":"private_static_seed_thread_sample","output_schema_delivery":"prompt_with_strict_local_validation",
        "private_seed_unchanged_after_samples_and_child_exit":true,"sample_tool_intercepted_with_reported_usage":true,"http_responses_only":true,
        "profile_hash":certificate.profile_hash,"model":certificate.model,
        "metadata_source":"prepared_provider_snapshot","all_fixture_profiles_match_prepared_snapshot":true,
        "provider":certificate.provider,"global_agents_rejected_before_dispatch":true,"global_agents_http_requests":0,
        "http_events":state.http_events,"cases":cases,
        "project_agents_canary_present_during_positive":true,"tools_empty":true,"canaries_absent":true,
        "http_requests":{"complete":state.counts[0],"quota":state.counts[1],"cutoff":state.counts[2],"unexpected_tool":state.counts[3],"authentication":state.counts[4]},
        "live_inference":false}).to_string())?;
    Ok(certificate)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_certification_mode_requires_the_same_prepared_metadata_and_profile() {
        let snapshot = json!({"slug":"chosen-model","model_messages":{"instructions_template":"Prepared native catalog","future_field":true}});
        for mode in [
            Mode::Complete,
            Mode::Quota,
            Mode::Cutoff,
            Mode::Tool,
            Mode::Authentication,
        ] {
            verify_prepared_snapshot("prepared-profile", &snapshot, "prepared-profile", &snapshot)
                .unwrap();
            assert!(
                verify_prepared_snapshot(
                    "prepared-profile",
                    &snapshot,
                    "changed-profile",
                    &snapshot
                )
                .is_err(),
                "{} accepted a different profile",
                mode.label()
            );
            let mut changed = snapshot.clone();
            changed["model_messages"]["instructions_template"] =
                json!("Different native instructions");
            assert!(
                verify_prepared_snapshot(
                    "prepared-profile",
                    &snapshot,
                    "prepared-profile",
                    &changed
                )
                .is_err(),
                "{} accepted different metadata",
                mode.label()
            );
        }
    }
    #[test]
    fn idle_native_preconnect_does_not_block_or_count_as_a_generation() {
        let fixture = Fixture::start().unwrap();
        let address = fixture
            .endpoint
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/v1")
            .unwrap();
        let idle = TcpStream::connect(address).unwrap();
        let mut request = TcpStream::connect(address).unwrap();
        request
            .set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        let body = b"{\"tools\":[],\"input\":[]}";
        let started = Instant::now();
        write!(request,"POST /v1/responses HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer cdx-mem-local-fixture-only\r\nContent-Length: {}\r\n\r\n",body.len()).unwrap();
        request.write_all(body).unwrap();
        let mut response = String::new();
        request.read_to_string(&mut response).unwrap();
        assert!(started.elapsed() < Duration::from_millis(1500));
        assert!(response.contains("response.completed"));
        let state = fixture.state.lock().unwrap();
        assert_eq!(state.counts, [1, 0, 0, 0, 0]);
        assert!(!state.invalid);
        drop(state);
        drop(idle);
    }
    #[test]
    fn native_preconnect_survives_more_than_two_seconds_before_its_first_byte() {
        let fixture = Fixture::start().unwrap();
        let address = fixture
            .endpoint
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/v1")
            .unwrap();
        let mut request = TcpStream::connect(address).unwrap();
        request
            .set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        thread::sleep(Duration::from_millis(2200));
        let body = b"{\"tools\":[],\"input\":[]}";
        write!(request,"POST /v1/responses HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer cdx-mem-local-fixture-only\r\nContent-Length: {}\r\n\r\n",body.len()).unwrap();
        request.write_all(body).unwrap();
        let mut response = String::new();
        let read = request.read_to_string(&mut response);
        assert!(
            read.is_ok(),
            "delayed preconnect read failed: {read:?}; http_events={:?}",
            fixture.state.lock().unwrap().http_events
        );
        assert!(
            response.contains("response.completed"),
            "delayed preconnect returned an incomplete response; http_events={:?}",
            fixture.state.lock().unwrap().http_events
        );
        let state = fixture.state.lock().unwrap();
        assert_eq!(state.counts, [1, 0, 0, 0, 0]);
        assert!(!state.invalid);
        assert!(
            !state
                .http_events
                .iter()
                .any(|event| event["stage"] == "empty_connection_timeout")
        );
    }
    #[test]
    fn fixture_shutdown_cancels_empty_socket_waiter_without_waiting_for_a_request() {
        let fixture = Fixture::start().unwrap();
        let state = fixture.state.clone();
        let address = fixture
            .endpoint
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/v1")
            .unwrap();
        let mut idle = TcpStream::connect(address).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if state
                .lock()
                .unwrap()
                .http_events
                .iter()
                .any(|event| event["stage"] == "connection_waiting_first_byte")
            {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let started = Instant::now();
        drop(fixture);
        assert!(started.elapsed() < Duration::from_secs(1));
        idle.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        assert_eq!(idle.read(&mut [0; 1]).unwrap(), 0);
        let state = state.lock().unwrap();
        assert_eq!(state.counts, [0; 5]);
        assert!(!state.invalid);
        assert!(
            state
                .http_events
                .iter()
                .any(|event| event["stage"] == "empty_connection_cancelled")
        );
    }
    #[test]
    fn partial_http_is_still_invalid_and_does_not_count_as_a_valid_post() {
        let fixture = Fixture::start().unwrap();
        let address = fixture
            .endpoint
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/v1")
            .unwrap();
        let mut request = TcpStream::connect(address).unwrap();
        request
            .write_all(b"POST /v1/responses HTTP/1.1\r\nContent-Length:")
            .unwrap();
        request.shutdown(std::net::Shutdown::Write).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let state = fixture.state.lock().unwrap();
            if state.invalid {
                assert_eq!(state.counts, [0; 5]);
                assert!(
                    state
                        .http_events
                        .iter()
                        .any(|event| event["stage"] == "header_eof")
                );
                break;
            }
            drop(state);
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
    }
}
