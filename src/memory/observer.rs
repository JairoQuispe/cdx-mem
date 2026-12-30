//! Observer configuration, validation and orchestration.
use super::{
    Scope,
    model::{MemoryError, MemoryKind},
    observer_model::{ClaimedObservation, ObservationOutput, ObserverFailure, ObserverLimits},
};
use super::{
    observer_store::ObserverStore,
    provider::{
        PreparedProvider, ProviderCategory, ProviderOptions, ProviderOutcome, ProviderRequest,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub type Result<T> = std::result::Result<T, MemoryError>;
pub const MAX_INPUT_CHARACTERS: usize = 18_000;
pub const MAX_OUTPUT_BYTES: usize = 32 * 1024;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ObserverPolicy {
    pub enabled: bool,
    pub limits: ObserverLimits,
    pub timeout_ms: u64,
}
impl Default for ObserverPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            limits: ObserverLimits::default(),
            timeout_ms: 60_000,
        }
    }
}
impl ObserverPolicy {
    pub fn validate(&self) -> Result<()> {
        if !(1000..=120_000).contains(&self.timeout_ms)
            || !(1..=100).contains(&self.limits.max_calls)
            || !(1..=1_000_000).contains(&self.limits.max_input_tokens)
            || !(1..=1_000_000).contains(&self.limits.max_output_tokens)
            || !(1..=32_000).contains(&self.limits.per_call_output_tokens)
            || u64::from(self.limits.per_call_output_tokens) > self.limits.max_output_tokens
        {
            return Err(MemoryError::InvalidInput("Invalid observer policy limits."));
        }
        Ok(())
    }
}
pub fn load_policy(scope: &Scope) -> Result<ObserverPolicy> {
    let path = scope.root().join(".codex").join("memory.json");
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ObserverPolicy::default());
        }
        Err(_) => return Err(MemoryError::Storage),
    };
    let mut bytes = Vec::new();
    file.by_ref()
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| MemoryError::Storage)?;
    if bytes.len() > 64 * 1024 {
        return Err(MemoryError::InvalidInput(
            "Memory configuration exceeds its limit.",
        ));
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| MemoryError::InvalidInput("Invalid observer configuration."))?;
    let policy = match value.get("observer") {
        None => ObserverPolicy::default(),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|_| MemoryError::InvalidInput("Invalid observer configuration."))?,
    };
    policy.validate()?;
    Ok(policy)
}
pub fn write_policy(scope: &Scope, policy: &ObserverPolicy) -> Result<()> {
    policy.validate()?;
    let dir = scope.root().join(".codex");
    fs::create_dir_all(&dir).map_err(|_| MemoryError::Storage)?;
    let path = dir.join("memory.json");
    let mut value = match fs::read(&path) {
        Ok(bytes) if bytes.len() <= 64 * 1024 => serde_json::from_slice::<Value>(&bytes)
            .map_err(|_| MemoryError::InvalidInput("Existing memory configuration is invalid."))?,
        Ok(_) => {
            return Err(MemoryError::InvalidInput(
                "Memory configuration exceeds its limit.",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(_) => return Err(MemoryError::Storage),
    };
    let object = value.as_object_mut().ok_or(MemoryError::InvalidInput(
        "Memory configuration must be an object.",
    ))?;
    if !object.contains_key("capture")
        && (object.contains_key("enabled") || object.contains_key("exclude_paths"))
    {
        let mut capture = serde_json::Map::new();
        for key in ["enabled", "exclude_paths"] {
            if let Some(v) = object.remove(key) {
                capture.insert(key.to_owned(), v);
            }
        }
        object.insert("capture".into(), Value::Object(capture));
    }
    object.insert(
        "observer".into(),
        serde_json::to_value(policy).map_err(|_| MemoryError::Storage)?,
    );
    let bytes = serde_json::to_vec_pretty(&value).map_err(|_| MemoryError::Storage)?;
    if bytes.len() > 64 * 1024 {
        return Err(MemoryError::InvalidInput(
            "Memory configuration exceeds its limit.",
        ));
    }
    let temporary = dir.join(format!("memory-observer-{}.tmp", std::process::id()));
    fs::write(&temporary, &bytes).map_err(|_| MemoryError::Storage)?;
    fs::rename(temporary, path).map_err(|_| MemoryError::Storage)
}
fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(xs) => {
            for x in xs {
                strings(x, out)
            }
        }
        Value::Object(xs) => {
            for x in xs.values() {
                strings(x, out)
            }
        }
        _ => {}
    }
}
fn evidence_strings(claim: &ClaimedObservation) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    for e in &claim.payload.events {
        let mut text = Vec::new();
        strings(&e.event.payload, &mut text);
        map.insert(e.id.clone(), text);
    }
    if let Some(id) = &claim.context_prompt_event_id
        && !map.contains_key(id)
    {
        let mut text = Vec::new();
        if let Some(p) = &claim.payload.context.prompt {
            strings(p, &mut text)
        }
        map.insert(id.clone(), text);
    }
    map
}
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '/' | '\\' | '.' | ':' | '-'))
        .map(|s| s.trim_matches(['.', ':', '-', '/', '\\']).to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}
fn canonical(word: &str) -> String {
    let word = word.to_lowercase();
    match word.as_str() {
        "use" | "uses" | "used" | "using" | "usar" | "usamos" | "utilizar" | "utilizamos"
        | "utiliza" => "use".into(),
        "choose" | "chose" | "chosen" | "selected" | "selection" | "elegir" | "elegimos"
        | "decidimos" | "decide" | "decidido" | "optó" | "optamos" => "choose".into(),
        "guardar" | "guardamos" | "almacenar" | "almacenamos" | "persistir" | "persistencia"
        | "store" | "stored" | "save" | "saved" | "storage" => "store".into(),
        "test" | "tests" | "testing" | "prueba" | "pruebas" => "test".into(),
        "fix" | "fixed" | "arreglar" | "arreglado" | "corregido" | "corregimos" | "solucionado"
        | "resuelto" => "fix".into(),
        "pending" | "pendiente" | "pendientes" | "faltan" | "falta" | "todo" => "pending".into(),
        "local" | "locally" => "local".into(),
        "database" | "base" | "datos" => "database".into(),
        _ => word,
    }
}
fn function_word(w: &str) -> bool {
    matches!(
        w,
        "a" | "an"
            | "and"
            | "as"
            | "at"
            | "be"
            | "by"
            | "for"
            | "from"
            | "in"
            | "is"
            | "it"
            | "of"
            | "on"
            | "or"
            | "that"
            | "the"
            | "this"
            | "to"
            | "was"
            | "we"
            | "were"
            | "will"
            | "with"
            | "al"
            | "ante"
            | "como"
            | "con"
            | "de"
            | "del"
            | "el"
            | "ella"
            | "en"
            | "es"
            | "esta"
            | "este"
            | "ha"
            | "la"
            | "las"
            | "lo"
            | "los"
            | "para"
            | "por"
            | "que"
            | "se"
            | "ser"
            | "son"
            | "su"
            | "sus"
            | "un"
            | "una"
            | "unos"
            | "unas"
            | "y"
            | "decisión"
            | "decision"
            | "solución"
            | "solution"
            | "hallazgo"
            | "finding"
            | "restricción"
            | "constraint"
    )
}
fn has_any(text: &str, words: &[&str]) -> bool {
    let text = text.to_lowercase();
    words.iter().any(|word| text.contains(word))
}
/// Conservative lexical grounding supplements exact source-quote validation;
/// this is deliberately not presented as a general natural-language proof.
pub fn validate_output(
    claim: &ClaimedObservation,
    output: &ObservationOutput,
) -> std::result::Result<(), ObserverFailure> {
    use ObserverFailure::{InvalidEvidence, InvalidOutput};
    if output.schema_version != 1
        || output.memories.len() > 5
        || serde_json::to_vec(output).map_err(|_| InvalidOutput)?.len() > MAX_OUTPUT_BYTES
    {
        return Err(InvalidOutput);
    }
    let sources = evidence_strings(claim);
    for candidate in &output.memories {
        if candidate.title.trim().is_empty()
            || candidate.title.len() > 320
            || candidate.text.trim().is_empty()
            || candidate.text.len() > 6000
            || candidate.files.len() > 8
            || candidate
                .files
                .iter()
                .any(|p| p.is_empty() || p.len() > 256)
            || candidate.evidence_event_ids.is_empty()
            || candidate.evidence_event_ids.len() > 16
            || candidate.evidence_quotes.is_empty()
            || candidate.evidence_quotes.len() > 16
        {
            return Err(InvalidOutput);
        }
        let ids: BTreeSet<_> = candidate.evidence_event_ids.iter().collect();
        if ids.len() != candidate.evidence_event_ids.len()
            || ids.iter().any(|id| !sources.contains_key(*id))
        {
            return Err(InvalidEvidence);
        }
        let mut cited = BTreeSet::new();
        let mut pairs = BTreeSet::new();
        let mut quotes = String::new();
        for quote in &candidate.evidence_quotes {
            if quote.quote.is_empty()
                || quote.quote.len() > 512
                || !ids.contains(&quote.event_id)
                || !pairs.insert((&quote.event_id, &quote.quote))
                || !sources
                    .get(&quote.event_id)
                    .is_some_and(|texts| texts.iter().any(|s| s.contains(&quote.quote)))
            {
                return Err(InvalidEvidence);
            }
            cited.insert(&quote.event_id);
            quotes.push(' ');
            quotes.push_str(&quote.quote);
        }
        if cited != ids {
            return Err(InvalidEvidence);
        }
        if tokens(&quotes).iter().all(|word| {
            function_word(&canonical(word))
                || matches!(
                    word.to_lowercase().as_str(),
                    "gracias"
                        | "thanks"
                        | "thank"
                        | "you"
                        | "hola"
                        | "hello"
                        | "ok"
                        | "okay"
                        | "bien"
                        | "entendido"
                        | "vale"
                        | "adiós"
                        | "bye"
                )
        }) {
            return Err(InvalidEvidence);
        }
        let allowed: BTreeSet<_> = tokens(&quotes).iter().map(|s| canonical(s)).collect();
        let exact: BTreeSet<_> = tokens(&quotes).into_iter().collect();
        let identifiers: BTreeSet<_> = exact
            .iter()
            .filter(|w| {
                w.chars().any(|c| c.is_ascii_digit())
                    || w.contains(['/', '\\', '_'])
                    || w.chars().skip(1).any(char::is_uppercase)
            })
            .map(|w| canonical(w))
            .collect();
        let summary = format!("{} {}", candidate.title, candidate.text);
        for word in tokens(&summary) {
            let key = canonical(&word);
            if function_word(&key) {
                continue;
            }
            if !allowed.contains(&key) {
                return Err(InvalidEvidence);
            }
            if identifiers.contains(&key) && !exact.contains(&word) {
                return Err(InvalidEvidence);
            }
            // Preserve concrete identifiers, paths and numbers rather than
            // accepting a case-folded replacement such as SQLite/PostgreSQL.
            if (word.chars().any(|c| c.is_ascii_digit())
                || word.contains(['/', '\\', '_'])
                || word.chars().skip(1).any(char::is_uppercase))
                && !exact.contains(&word)
            {
                return Err(InvalidEvidence);
            }
        }
        let negative = |s: &str| {
            tokens(s).iter().any(|w| {
                matches!(
                    w.to_lowercase().as_str(),
                    "no" | "not" | "never" | "nunca" | "sin" | "without"
                )
            })
        };
        if negative(&quotes) != negative(&candidate.text) {
            return Err(InvalidEvidence);
        }
        if negative(&quotes)
            && (candidate.title.trim() != candidate.text.trim()
                || !candidate
                    .evidence_quotes
                    .iter()
                    .any(|q| q.quote.contains(candidate.text.trim())))
        {
            // A bag of words cannot tell which technology a negation applies
            // to. Both indexed fields must retain the same exact visible claim;
            // a shortened title can otherwise remove or invert its negation.
            return Err(InvalidEvidence);
        }
        if candidate.files.iter().any(|p| {
            !sources
                .values()
                .flatten()
                .any(|s| s.replace('\\', "/").contains(&p.replace('\\', "/")))
        }) {
            return Err(InvalidEvidence);
        }
        if let Some(id) = &candidate.supersedes_id
            && !claim.consolidation_candidates.iter().any(|m| m.id == *id)
        {
            return Err(InvalidEvidence);
        }
        let provisional = has_any(
            &quotes,
            &[
                "propon",
                "propuesta",
                "proposal",
                "suggest",
                "podría",
                "could ",
                "tal vez",
                "not approved",
                "no aprobado",
            ],
        );
        if provisional
            && !candidate
                .evidence_quotes
                .iter()
                .any(|q| q.quote.contains(candidate.text.trim()))
        {
            return Err(InvalidEvidence);
        }
        match candidate.kind {
            MemoryKind::Decision | MemoryKind::Constraint => {
                let correction = candidate.supersedes_id.is_some()
                    && has_any(&quotes, &["correg", "corrected", "reemplaz", "replace"]);
                if provisional
                    || (!correction
                        && !has_any(
                            &quotes,
                            &[
                                "decid",
                                "aprob",
                                "adopt",
                                "eleg",
                                "chose",
                                "chosen",
                                "selected",
                                "must ",
                                "debe ",
                                "obligatorio",
                                "required",
                            ],
                        ))
                {
                    return Err(InvalidEvidence);
                }
            }
            MemoryKind::Solution => {
                if provisional
                    || !has_any(
                        &quotes,
                        &[
                            "fixed", "solucion", "corregid", "resuelto", "passed", "pasaron",
                            "arreglad",
                        ],
                    )
                {
                    return Err(InvalidEvidence);
                }
                let tools: Vec<_> = claim
                    .payload
                    .events
                    .iter()
                    .filter(|e| ids.contains(&e.id) && e.event.kind == "PostToolUse")
                    .collect();
                if !tools.is_empty()
                    && !tools.iter().any(|e| {
                        e.event.payload.get("outcome").and_then(Value::as_str) == Some("succeeded")
                    })
                {
                    return Err(InvalidEvidence);
                }
            }
            MemoryKind::Pending => {
                if !has_any(
                    &quotes,
                    &["pendiente", "pending", "falta", "todo", "not yet"],
                ) {
                    return Err(InvalidEvidence);
                }
            }
            MemoryKind::Finding => {}
        }
    }
    Ok(())
}
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}
pub fn provider_options(db: &Path) -> Result<ProviderOptions> {
    let runtime_dir = super::env_var_os("CDX_MEM_OBSERVER_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            db.parent()
                .unwrap_or(Path::new("."))
                .join("observer-runtime")
        });
    // Empty or relative PATH entries would let the project supply its own provider.
    let codex_executable = super::env_var_os("CDX_MEM_CODEX_EXE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let paths = std::env::var_os("PATH").unwrap_or_default();
            let npm = std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(
                "npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin",
            ));
            std::env::split_paths(&paths)
                .chain(npm)
                .filter(|p| p.is_absolute())
                .map(|p| p.join("codex.exe"))
                .find(|p| p.is_file())
        })
        .filter(|p| p.is_absolute() && p.file_name().is_some_and(|s| s.eq_ignore_ascii_case("codex.exe")))
        .ok_or(MemoryError::InvalidInput(
            "Set CDX_MEM_CODEX_EXE to the absolute path of the installed codex.exe.",
        ))?;
    let certificate_path = super::env_var_os("CDX_MEM_OBSERVER_CERTIFICATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime_dir.join("certificate.json"));
    let certificate = match fs::read(certificate_path) {
        Ok(bytes) if bytes.len() <= 16 * 1024 => {
            Some(serde_json::from_slice(&bytes).map_err(|_| {
                MemoryError::InvalidInput("Invalid observer isolation certificate.")
            })?)
        }
        Ok(_) => {
            return Err(MemoryError::InvalidInput(
                "Observer certificate exceeds its limit.",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(MemoryError::Storage),
    };
    Ok(ProviderOptions {
        codex_executable,
        runtime_dir,
        certificate,
        test_endpoint: super::env_var("CDX_MEM_OBSERVER_TEST_ENDPOINT").ok(),
    })
}
pub fn compact_input(claim: &ClaimedObservation) -> Result<Value> {
    let events: Vec<_> = claim
        .payload
        .events
        .iter()
        .map(|e| serde_json::json!({"id":e.id,"kind":e.event.kind,"visible":e.event.payload}))
        .collect();
    let mut prior:Vec<_>=claim.consolidation_candidates.iter().map(|m|serde_json::json!({"id":m.id,"kind":m.kind,"title":m.title,"text":m.text,"files":m.files})).collect();
    let prompt = claim
        .context_prompt_event_id
        .as_ref()
        .filter(|id| !claim.payload.events.iter().any(|e| e.id == **id))
        .map(|id| serde_json::json!({"id":id,"visible":claim.payload.context.prompt}));
    loop {
        let input = serde_json::json!({"schema_version":1,"incomplete":claim.payload.context.incomplete,"gaps":claim.payload.context.gaps,"events":events,"context_prompt":prompt,"consolidation_candidates":prior});
        if serde_json::to_string(&input)
            .map_err(|_| MemoryError::Storage)?
            .chars()
            .count()
            <= MAX_INPUT_CHARACTERS
        {
            return Ok(input);
        }
        if prior.pop().is_none() {
            return Err(MemoryError::InvalidInput(
                "Observer input exceeds its admission limit.",
            ));
        }
    }
}
struct ActiveInference {
    scope: Scope,
    claim: ClaimedObservation,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<ProviderOutcome>,
    outcome: Option<ProviderOutcome>,
    join: Option<thread::JoinHandle<()>>,
}
impl Drop for ActiveInference {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}
pub struct ObserverRuntime {
    db: PathBuf,
    store: Option<ObserverStore>,
    active: Option<ActiveInference>,
    last_scan: Option<Instant>,
}
impl ObserverRuntime {
    pub fn new(db: &Path) -> Self {
        Self {
            db: db.to_owned(),
            store: None,
            active: None,
            last_scan: None,
        }
    }
    pub fn active(&self) -> bool {
        self.active.is_some()
    }
    pub fn tick(&mut self) -> Result<bool> {
        if self.store.is_none() {
            self.store = Some(ObserverStore::open_for_hook(&self.db)?);
        }
        let store = self.store.as_mut().expect("observer store");
        let mut activity = false;
        if let Some(active) = &mut self.active {
            let policy = load_policy(&active.scope).unwrap_or_default();
            if !policy.enabled {
                active.cancel.store(true, Ordering::Release);
                store.configure(&active.scope, false, now_ms(), &policy.limits)?;
            }
            if active.outcome.is_none() {
                match active.rx.try_recv() {
                    Ok(outcome) => active.outcome = Some(outcome),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        store.fail(
                            &active.scope,
                            &active.claim.id,
                            &active.claim.claim_token,
                            ObserverFailure::Unknown,
                            &Default::default(),
                        )?;
                        self.active.take();
                        activity = true;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            if let Some(active) = &self.active
                && let Some(outcome) = &active.outcome
            {
                finish(store, &active.scope, &active.claim, outcome)?;
                self.active.take();
                activity = true;
            }
        }
        if self.active.is_some()
            || self
                .last_scan
                .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return Ok(activity);
        }
        self.last_scan = Some(Instant::now());
        store.recover_global_expired()?;
        for (id, root) in store.configured_projects()? {
            let Ok(scope) = Scope::resolve(&root) else {
                continue;
            };
            if scope.id() != id {
                continue;
            }
            let policy = load_policy(&scope).unwrap_or_default();
            store.configure(&scope, policy.enabled, now_ms(), &policy.limits)?;
            store.recover(&scope)?;
            store.expire(&scope)?;
            if !policy.enabled {
                continue;
            }
            store.enqueue(&scope, 32)?;
            if let Some(claim) = store.claim(&scope, 120)? {
                self.active = Some(start(&self.db, scope, claim, &policy)?);
                return Ok(true);
            }
        }
        Ok(activity)
    }
}
fn start(
    db: &Path,
    scope: Scope,
    claim: ClaimedObservation,
    policy: &ObserverPolicy,
) -> Result<ActiveInference> {
    let cancel = Arc::new(AtomicBool::new(false));
    let thread_cancel = cancel.clone();
    let (tx, rx) = mpsc::channel();
    let database = db.to_owned();
    let thread_scope = scope.clone();
    let thread_claim = claim.clone();
    let timeout = policy.timeout_ms;
    let join = thread::spawn(move || {
        let failed = |reason| ProviderOutcome {
            category: ProviderCategory::UnsupportedIsolation,
            reason,
            dispatched: false,
            output: None,
            usage: None,
            isolation: None,
        };
        let run = || {
            let input =
                compact_input(&thread_claim).map_err(|_| failed("input_admission_failed"))?;
            let options = provider_options(&database)
                .map_err(|_| failed("provider_configuration_unavailable"))?;
            // The 120-second lease also covers the bounded 25-second prepare.
            let request = ProviderRequest {
                input,
                timeout_ms: timeout.min(90_000),
                model: None,
                provider: None,
                cancel: Some(thread_cancel),
            };
            let mut provider = PreparedProvider::prepare(&options, &request)?;
            let report = provider.isolation();
            let metadata = serde_json::json!({"provider":report.provider,"model":report.model,"codex_version":report.cli_version,"pid":report.child_pid,"birth":report.child_birth,"isolation_verified":report.native_catalog_certified,"retries_disabled":report.retries_disabled,"tool_count":0,"instruction_sources":[],"mcp_servers":[]});
            ObserverStore::open(&database)
                .and_then(|mut s| {
                    s.record_provider(
                        &thread_scope,
                        &thread_claim.id,
                        &thread_claim.claim_token,
                        &metadata,
                    )
                })
                .map_err(|_| failed("provider_ledger_unavailable"))?;
            let outcome = provider.run(&request, || {
                let policy = load_policy(&thread_scope)
                    .map_err(|_| "observer_policy_unavailable".to_owned())?;
                if !policy.enabled {
                    return Err("observer_disabled_before_dispatch".to_owned());
                }
                ObserverStore::open(&database)
                    .and_then(|mut s| {
                        s.mark_dispatched(
                            &thread_scope,
                            &thread_claim.id,
                            &thread_claim.claim_token,
                        )
                    })
                    .map_err(|_| "dispatch_ledger_unavailable".to_owned())
            });
            drop(provider);
            Ok::<_, ProviderOutcome>(outcome)
        };
        let outcome = run().unwrap_or_else(|e| e);
        let _ = tx.send(outcome);
    });
    Ok(ActiveInference {
        scope,
        claim,
        cancel,
        rx,
        outcome: None,
        join: Some(join),
    })
}
fn finish(
    store: &mut ObserverStore,
    scope: &Scope,
    claim: &ClaimedObservation,
    outcome: &ProviderOutcome,
) -> Result<()> {
    let policy = load_policy(scope).unwrap_or_default();
    if !policy.enabled {
        store.configure(scope, false, now_ms(), &policy.limits)?;
    }
    let usage = outcome.usage.clone().unwrap_or_default();
    let failure = match outcome.category {
        ProviderCategory::Completed => {
            if let Some(output) = &outcome.output {
                if let Err(reason) = validate_output(claim, output) {
                    Some(reason)
                } else {
                    // Stale evidence, forget, disable or expiry can invalidate an
                    // otherwise valid response; the transaction never revives it.
                    return match store.complete(
                        scope,
                        &claim.id,
                        &claim.claim_token,
                        output,
                        &usage,
                    ) {
                        Ok(_) => Ok(()),
                        Err(MemoryError::Conflict | MemoryError::NotFound) => {
                            discarded(store, scope, claim, &usage)
                        }
                        Err(MemoryError::InvalidInput(_)) => store.fail(
                            scope,
                            &claim.id,
                            &claim.claim_token,
                            ObserverFailure::InvalidEvidence,
                            &usage,
                        ),
                        Err(e) => Err(e),
                    };
                }
            } else {
                Some(ObserverFailure::InvalidOutput)
            }
        }
        ProviderCategory::Quota => Some(ObserverFailure::Quota),
        ProviderCategory::Authentication => Some(ObserverFailure::Authentication),
        ProviderCategory::UnsupportedIsolation => Some(ObserverFailure::Isolation),
        ProviderCategory::InvalidOutput => Some(ObserverFailure::InvalidOutput),
        ProviderCategory::UnknownCost => Some(ObserverFailure::Unknown),
        ProviderCategory::Transport => Some(ObserverFailure::Provider),
    };
    match store.fail(
        scope,
        &claim.id,
        &claim.claim_token,
        failure.expect("failure category"),
        &usage,
    ) {
        Ok(()) => Ok(()),
        Err(MemoryError::Conflict | MemoryError::NotFound) => {
            discarded(store, scope, claim, &usage)
        }
        Err(e) => Err(e),
    }
}
fn discarded(
    store: &mut ObserverStore,
    scope: &Scope,
    claim: &ClaimedObservation,
    usage: &super::observer_model::ProviderUsage,
) -> Result<()> {
    match store.finalize_discarded(scope, &claim.id, &claim.claim_token, usage) {
        Ok(()) | Err(MemoryError::NotFound) => Ok(()),
        Err(e) => Err(e),
    }
}
/// Foreground diagnostic; normal operation uses the worker's nonblocking tick.
pub fn run_once(db: &Path, scope: &Scope) -> Result<()> {
    let policy = load_policy(scope)?;
    let mut store = ObserverStore::open(db)?;
    store.configure(scope, policy.enabled, now_ms(), &policy.limits)?;
    store.recover_global_expired()?;
    store.recover(scope)?;
    store.expire(scope)?;
    store.enqueue(scope, 32)?;
    if let Some(claim) = store.claim(scope, 120)? {
        let active = start(db, scope.clone(), claim, &policy)?;
        let result = active.rx.recv().map_err(|_| MemoryError::Storage)?;
        finish(&mut store, scope, &active.claim, &result)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "observer_tests.rs"]
mod tests;
