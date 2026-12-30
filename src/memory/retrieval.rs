//! Bounded local lexical retrieval. The caller owns the snapshot and final
//! rendered-context budget. Scores are heuristics, not probabilities.
use super::{
    model::{Memory, MemoryError, MemoryKind, Result},
    scope::Scope,
    store::{MemoryStore, read_active_memory},
};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const MAX_QUERY_BYTES: usize = 4096;
const MAX_QUERY_TERMS: usize = 32;
const MAX_CANDIDATES: usize = 64;
const MAX_MEMORIES: usize = 5;
const MIN_COVERAGE: f64 = 0.45;
const MIN_SCORE: f64 = 0.40;
const RELATIVE_SCORE: f64 = 0.65;
const UNKNOWN_TERM_WEIGHT: f64 = 0.10;
const MAX_UNKNOWN_PENALTY: f64 = 1.0;

#[derive(Debug, Clone, Serialize)]
pub struct ScoredMemory {
    pub memory: Memory,
    pub score: f64,
    pub matched_terms: Vec<String>,
}

/// Startup titles deliberately contain no bodies, excerpts or evidence quotes.
#[derive(Debug, Clone, Serialize)]
pub struct IndexMemory {
    pub id: String,
    pub branch: Option<String>,
    pub kind: MemoryKind,
    pub title: String,
    pub revision: u32,
    pub source_session: Option<String>,
}

struct Term {
    key: String,
    variants: BTreeSet<String>,
    technical: bool,
}

fn check_limit(limit: usize) -> Result<()> {
    if !(1..=MAX_MEMORIES).contains(&limit) {
        return Err(MemoryError::InvalidInput(
            "Automatic retrieval accepts between one and five memories.",
        ));
    }
    Ok(())
}

fn bounded_query(query: &str) -> &str {
    let mut end = query.len().min(MAX_QUERY_BYTES);
    while !query.is_char_boundary(end) {
        end -= 1;
    }
    &query[..end]
}

fn fold(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter_map(|value| {
            Some(match value {
                'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
                'é' | 'è' | 'ê' | 'ë' => 'e',
                'í' | 'ì' | 'î' | 'ï' => 'i',
                'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
                'ú' | 'ù' | 'û' | 'ü' => 'u',
                'ñ' => 'n',
                'ç' => 'c',
                '\u{0300}'..='\u{036f}' => return None,
                other => other,
            })
        })
        .collect()
}

fn singular(word: &str) -> &str {
    if matches!(word, "windows" | "postgres" | "analysis" | "status") {
        return word;
    }
    if word.len() > 7 && word.ends_with("iones") {
        return &word[..word.len() - 2];
    }
    if word.len() > 6 && (word.ends_with("res") || word.ends_with("les")) {
        return &word[..word.len() - 2];
    }
    if word.len() > 5 && word.ends_with('s') && !word.ends_with("ss") {
        return &word[..word.len() - 1];
    }
    word
}

/// Explicit spelling/language equivalents only; no open-ended synonym lookup.
fn aliases(word: &str) -> &'static [&'static str] {
    match word {
        "fts" | "fts5" => &["fts", "fts5"],
        "escritorio" | "desktop" => &["escritorio", "desktop"],
        "observador" | "observer" => &["observador", "observer"],
        "cuota" | "quota" => &["cuota", "quota"],
        "presupuesto" | "budget" => &["presupuesto", "budget"],
        "ventana" | "window" => &["ventana", "window"],
        "busqueda" | "buscar" | "search" => &["busqueda", "buscar", "search"],
        "olvido" | "olvidar" | "borrado" | "borrar" => &["olvido", "olvidar", "borrado", "borrar"],
        _ => &[],
    }
}

fn canonical(word: &str) -> String {
    let folded = fold(word);
    let word = singular(&folded);
    aliases(word).first().copied().unwrap_or(word).to_owned()
}

fn stop_word(word: &str) -> bool {
    matches!(
        word,
        "a" | "al"
            | "an"
            | "and"
            | "are"
            | "as"
            | "at"
            | "about"
            | "be"
            | "by"
            | "como"
            | "con"
            | "cual"
            | "cuales"
            | "de"
            | "del"
            | "dime"
            | "el"
            | "en"
            | "era"
            | "es"
            | "esta"
            | "estas"
            | "este"
            | "esto"
            | "estos"
            | "for"
            | "from"
            | "ha"
            | "hay"
            | "how"
            | "in"
            | "is"
            | "it"
            | "la"
            | "las"
            | "le"
            | "les"
            | "lo"
            | "los"
            | "me"
            | "mi"
            | "mis"
            | "necesito"
            | "no"
            | "nos"
            | "o"
            | "of"
            | "on"
            | "or"
            | "our"
            | "para"
            | "please"
            | "por"
            | "puede"
            | "puedes"
            | "que"
            | "quiero"
            | "se"
            | "si"
            | "sin"
            | "sobre"
            | "son"
            | "su"
            | "sus"
            | "that"
            | "the"
            | "this"
            | "to"
            | "un"
            | "una"
            | "unas"
            | "uno"
            | "unos"
            | "was"
            | "we"
            | "were"
            | "what"
            | "which"
            | "with"
            | "y"
            | "ya"
            | "you"
            | "hola"
            | "gracias"
            | "ok"
            | "okay"
    )
}

fn tokens(text: &str) -> BTreeSet<String> {
    text.split(|value: char| !value.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(canonical)
        .collect()
}

fn informative(word: &str) -> bool {
    word.chars().any(char::is_alphabetic)
        && !matches!(
            word,
            "proyecto"
                | "project"
                | "sistema"
                | "system"
                | "servicio"
                | "service"
                | "aplicacion"
                | "application"
                | "codigo"
                | "code"
                | "archivo"
                | "file"
                | "dato"
                | "datos"
                | "data"
                | "ejemplo"
                | "example"
                | "prueba"
                | "test"
                | "tarea"
                | "task"
                | "resultado"
                | "result"
                | "problema"
                | "problem"
                | "solucion"
                | "solution"
                | "herramienta"
                | "tool"
                | "memoria"
                | "memory"
                | "sesion"
                | "session"
                | "local"
                | "nuevo"
                | "nueva"
                | "new"
                | "anterior"
                | "previous"
        )
}

fn query_terms(query: &str) -> Vec<Term> {
    let mut terms = BTreeMap::<String, (BTreeSet<String>, bool)>::new();
    for raw in bounded_query(query).split(|value: char| !value.is_alphanumeric()) {
        let folded = fold(raw);
        if folded.is_empty()
            || stop_word(&folded)
            || (folded.chars().count() < 3 && !folded.chars().all(|v| v.is_numeric()))
        {
            continue;
        }
        let key = canonical(&folded);
        if !terms.contains_key(&key) && terms.len() == MAX_QUERY_TERMS {
            break;
        }
        let (variants, technical) = terms.entry(key.clone()).or_default();
        *technical |= raw.chars().any(|value| value.is_ascii_digit())
            || raw.chars().skip(1).any(char::is_uppercase);
        variants.insert(folded);
        variants.insert(key.clone());
        variants.extend(aliases(&key).iter().map(|value| (*value).to_owned()));
    }
    terms
        .into_iter()
        .map(|(key, (variants, technical))| Term {
            key,
            variants,
            technical,
        })
        .collect()
}

fn expression(terms: &[Term]) -> String {
    terms
        .iter()
        .flat_map(|term| &term.variants)
        .map(|word| {
            // Scanner produces alphanumerics only. Prefixes admit plural spellings;
            // scoring still requires an exact canonical token, never prefix alone.
            let prefix = if word.len() >= 4 && word.chars().all(char::is_alphabetic) {
                "*"
            } else {
                ""
            };
            format!("\"{word}\"{prefix}")
        })
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn file_candidates(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    code_only: bool,
) -> Result<Vec<String>> {
    let paths: Vec<String> = bounded_query(query)
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|v: char| {
                matches!(v, '\'' | '"' | '`' | '(' | ')' | ',' | ';' | '?' | '!')
            })
        })
        .filter(|word| {
            word.len() <= 256 && (word.contains('/') || word.contains('\\') || word.contains('.'))
        })
        .take(8)
        .map(|word| word.to_lowercase().replace('\\', "/"))
        .collect();
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let paths = serde_json::to_string(&paths).map_err(|_| MemoryError::Storage)?;
    let mut statement = conn.prepare(
        "SELECT m.id FROM visible_memories m WHERE m.project_id=?1 AND m.state='active'
         AND (?3=0 OR (m.kind IN ('decision','solution') AND json_array_length(m.files)>0)) AND
         EXISTS (SELECT 1 FROM json_each(m.files) f,json_each(?2) p
                     WHERE instr(lower(replace(f.value,'\\','/')),p.value)>0)
         ORDER BY m.updated_at DESC,m.id LIMIT 32",
    )?;
    Ok(statement
        .query_map(params![scope.id(), paths, code_only], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

/// CLI diagnostic wrapper with one deferred read snapshot.
pub fn query(db: &Path, scope: &Scope, text: &str, limit: usize) -> Result<Vec<ScoredMemory>> {
    let mut conn = MemoryStore::open(db)?.into_connection();
    let transaction = conn.transaction()?;
    let selected = select(&transaction, scope, text, limit)?;
    transaction.commit()?;
    Ok(selected)
}

/// At most five active/current memories from the verified scope. The scanner
/// examines at most 4096 UTF-8 bytes and 32 meaningful terms. The caller owns
/// snapshot isolation, output budget and revalidation at context delivery.
pub fn select(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    limit: usize,
) -> Result<Vec<ScoredMemory>> {
    select_candidates(conn, scope, query, limit, false, false, &|_| Ok(true))
}

pub(super) fn code_terms(text: &str) -> Vec<String> {
    // Programming identifiers can be made entirely of domains that are too
    // generic for recalling memories (MemorySession, read_file, test_data).
    // Keep the shared scanner's bounds and spelling rules, but leave the
    // memory-only informative filter in memory candidate selection.
    query_terms(text).into_iter().map(|term| term.key).collect()
}

/// Resolve associations from current visible decisions/solutions, never from cached suggestions.
pub(super) fn code_memories(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    eligible: &dyn Fn(&Memory) -> Result<bool>,
) -> Result<Vec<ScoredMemory>> {
    select_candidates(conn, scope, query, MAX_MEMORIES, true, false, eligible)
}

/// The automatic caller has already bound and verified the current branch snapshot.
pub(super) fn code_memories_in_snapshot(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    eligible: &dyn Fn(&Memory) -> Result<bool>,
) -> Result<Vec<ScoredMemory>> {
    select_candidates(conn, scope, query, MAX_MEMORIES, true, true, eligible)
}

fn select_candidates(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    limit: usize,
    code_only: bool,
    bound: bool,
    eligible: &dyn Fn(&Memory) -> Result<bool>,
) -> Result<Vec<ScoredMemory>> {
    if !bound {
        super::branches::bind(conn, scope)?;
    }
    check_limit(limit)?;
    let terms = query_terms(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = conn.prepare(
        "SELECT m.id FROM memory_fts JOIN visible_memories m ON m.id=memory_fts.memory_id
         WHERE memory_fts MATCH ?1 AND m.project_id=?2 AND memory_fts.project_id=?2 AND m.state='active'
         AND (?4=0 OR (m.kind IN ('decision','solution') AND json_array_length(m.files)>0))
         ORDER BY bm25(memory_fts,0.0,0.0,4.0,1.0),m.updated_at DESC,m.id LIMIT ?3")?;
    let fts_ids = statement
        .query_map(
            params![
                expression(&terms),
                scope.id(),
                MAX_CANDIDATES as i64,
                code_only
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut ids = file_candidates(conn, scope, query, code_only)?;
    for id in fts_ids {
        if ids.len() == MAX_CANDIDATES {
            break;
        }
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut candidates = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(memory) = read_active_memory(conn, scope, &id)?
            && eligible(&memory)?
        {
            let title = tokens(&memory.title);
            let mut body = tokens(&memory.text);
            body.extend(title.iter().cloned());
            for file in &memory.files {
                body.extend(tokens(file));
            }
            candidates.push((memory, title, body));
        }
    }
    let weights: Vec<f64> = terms
        .iter()
        .map(|term| {
            let frequency = candidates
                .iter()
                .filter(|(_, _, body)| body.contains(&term.key))
                .count();
            if frequency == 0 {
                0.0
            } else {
                1.0 + ((candidates.len() + 1) as f64 / (frequency + 1) as f64).ln()
            }
        })
        .collect();
    // Unseen conversational words are not the rarest evidence. They contribute
    // a small bounded uncertainty penalty, rather than receiving maximum IDF.
    // Actual known-but-unmatched concepts retain their full weight.
    let unknown = weights.iter().filter(|weight| **weight == 0.0).count();
    let total: f64 = weights.iter().sum::<f64>()
        + (unknown as f64 * UNKNOWN_TERM_WEIGHT).min(MAX_UNKNOWN_PENALTY);
    let mut scored = Vec::new();
    for (memory, title, body) in candidates {
        let mut matched = 0.0;
        let mut title_matched = 0.0;
        let mut matched_terms = Vec::new();
        let mut informative_matches = 0;
        let mut technical_title = false;
        for (term, weight) in terms.iter().zip(&weights) {
            if body.contains(&term.key) {
                matched += weight;
                matched_terms.push(term.key.clone());
                informative_matches += usize::from(informative(&term.key));
            }
            if title.contains(&term.key) {
                title_matched += weight;
                technical_title |= term.technical && informative(&term.key);
            }
        }
        let coverage = matched / total;
        let score = (0.8 * coverage + 0.2 * title_matched / total).min(1.0);
        // Two supported concepts survive conversational filler. A lone common
        // word never does; a lone informative concept requires a short query,
        // or an explicit technical identifier in the memory's title.
        let evidence = informative_matches > 0
            && (matched_terms.len() >= 2 || terms.len() <= 2 || technical_title);
        if evidence && coverage >= MIN_COVERAGE && score >= MIN_SCORE {
            scored.push(ScoredMemory {
                memory,
                score,
                matched_terms,
            });
        }
    }
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.memory.updated_at.cmp(&a.memory.updated_at))
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    if let Some(best) = scored.first().map(|value| value.score) {
        scored.retain(|value| value.score >= best * RELATIVE_SCORE);
    }
    scored.truncate(limit);
    Ok(scored)
}

/// A new chat has no query yet. Break second-resolution ties by insertion order.
pub(super) fn latest_pending(
    conn: &Connection,
    scope: &Scope,
    eligible: impl Fn(&Memory) -> bool,
) -> Result<Option<Memory>> {
    super::branches::bind(conn, scope)?;
    let mut statement = conn.prepare(
        "SELECT id FROM visible_memories WHERE project_id=?1 AND state='active' AND kind='pending'
         ORDER BY updated_at DESC,rowid DESC LIMIT ?2",
    )?;
    let ids = statement.query_map(params![scope.id(), MAX_CANDIDATES as i64], |row| {
        row.get::<_, String>(0)
    })?;
    for id in ids {
        if let Some(memory) = read_active_memory(conn, scope, &id?)?
            && eligible(&memory)
        {
            return Ok(Some(memory));
        }
    }
    Ok(None)
}

/// Small recent-title index, separate from query-triggered detail retrieval.
pub fn index(conn: &Connection, scope: &Scope, limit: usize) -> Result<Vec<IndexMemory>> {
    super::branches::bind(conn, scope)?;
    check_limit(limit)?;
    let mut statement = conn.prepare("SELECT id FROM visible_memories WHERE project_id=?1 AND state='active' ORDER BY updated_at DESC,id LIMIT ?2")?;
    let ids = statement
        .query_map(params![scope.id(), limit as i64], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut memories = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(memory) = read_active_memory(conn, scope, &id)? {
            memories.push(IndexMemory {
                id: memory.id,
                branch: memory.branch,
                kind: memory.kind,
                title: memory.title,
                revision: memory.revision,
                source_session: memory.source.and_then(|source| source.session_id),
            });
        }
    }
    Ok(memories)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::SaveInput;
    use serde_json::Value;
    use std::{collections::HashMap, fs};
    use tempfile::TempDir;

    #[test]
    fn code_terms_keep_programming_domains_without_changing_memory_informativeness() {
        let domains =
            code_terms("memory session file data test memoria sesion archivo datos prueba");
        for word in [
            "memory", "session", "file", "data", "test", "memoria", "sesion", "archivo", "datos",
            "prueba",
        ] {
            assert!(domains.iter().any(|term| term == word), "{word}");
            assert!(
                !informative(word),
                "Memory retrieval keeps its existing filter: {word}"
            );
        }
        assert!(code_terms("the and de la").is_empty());
        assert!(code_terms(&"meaningful ".repeat(100)).len() <= MAX_QUERY_TERMS);
    }

    #[test]
    fn code_associations_filter_kinds_before_ranking_and_follow_current_revisions() {
        let temporary = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        for index in 0..6 {
            store
                .save(
                    &scope,
                    &SaveInput {
                        kind: MemoryKind::Finding,
                        title: format!("Control transacciones {index}"),
                        text: "Control de transacciones atómicas.".into(),
                        files: vec!["src/decoy.rs".into()],
                        ..SaveInput::default()
                    },
                )
                .unwrap();
        }
        for index in 0..6 {
            store
                .save(
                    &scope,
                    &SaveInput {
                        kind: MemoryKind::Decision,
                        title: format!("Control transacciones ruta ausente {index}"),
                        text: "Control de transacciones atómicas.".into(),
                        files: vec!["src/missing.rs".into()],
                        ..SaveInput::default()
                    },
                )
                .unwrap();
        }
        for index in 0..6 {
            store
                .save(
                    &scope,
                    &SaveInput {
                        kind: MemoryKind::Decision,
                        title: format!("Control transacciones sin ruta {index}"),
                        text: "Control de transacciones atómicas.".into(),
                        ..SaveInput::default()
                    },
                )
                .unwrap();
        }
        let decision = store
            .save(
                &scope,
                &SaveInput {
                    kind: MemoryKind::Decision,
                    title: "Control de transacciones".into(),
                    text: "Control de transacciones atómicas en el almacenamiento.".into(),
                    files: vec!["src/storage.rs".into()],
                    ..SaveInput::default()
                },
            )
            .unwrap();
        let conn = MemoryStore::open(&temporary.path().join("memory.sqlite3"))
            .unwrap()
            .into_connection();
        let eligible = |memory: &Memory| {
            Ok(memory
                .files
                .iter()
                .all(|file| matches!(file.as_str(), "src/storage.rs" | "src/tls.rs")))
        };
        let selected = code_memories(&conn, &scope, "control transacciones", &eligible).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].memory.id, decision.id);
        let replacement = store
            .update(
                &scope,
                &decision.id,
                &SaveInput {
                    kind: MemoryKind::Solution,
                    title: "Renovación de certificados".into(),
                    text: "Rotar certificados TLS del proxy.".into(),
                    files: vec!["src/tls.rs".into()],
                    ..SaveInput::default()
                },
            )
            .unwrap();
        assert!(
            code_memories(&conn, &scope, "control transacciones", &eligible)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            code_memories(&conn, &scope, "certificados TLS", &eligible).unwrap()[0]
                .memory
                .id,
            replacement.id
        );
        store.forget(&scope, &replacement.id).unwrap();
        assert!(
            code_memories(&conn, &scope, "certificados TLS", &eligible)
                .unwrap()
                .is_empty()
        );
    }

    struct Corpus {
        temporary: TempDir,
        connection: Connection,
        scopes: HashMap<String, Scope>,
        ids: HashMap<String, String>,
        fixture: Value,
    }

    fn corpus() -> Corpus {
        let temporary = tempfile::tempdir().unwrap();
        let mut scopes = HashMap::new();
        for name in ["alpha", "beta"] {
            let root = temporary.path().join(name);
            fs::create_dir_all(root.join(".git")).unwrap();
            scopes.insert(name.to_owned(), Scope::resolve(&root).unwrap());
        }
        let fixture: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/retrieval-corpus.json"))
                .unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut ids = HashMap::new();
        let memories = fixture["memories"].as_array().unwrap();
        for item in memories {
            let id = item["fixture_id"].as_str().unwrap();
            if id == "m13" {
                continue;
            }
            let scope = &scopes[item["project"].as_str().unwrap()];
            let input: SaveInput = serde_json::from_value(item["save"].clone()).unwrap();
            let memory = store.save(scope, &input).unwrap();
            ids.insert(id.to_owned(), memory.id.clone());
            if item["state"] == "forgotten" {
                store.forget(scope, &memory.id).unwrap();
            }
        }
        let current = memories
            .iter()
            .find(|item| item["fixture_id"] == "m13")
            .unwrap();
        let input: SaveInput = serde_json::from_value(current["save"].clone()).unwrap();
        let memory = store.update(&scopes["alpha"], &ids["m14"], &input).unwrap();
        ids.insert("m13".to_owned(), memory.id);
        Corpus {
            temporary,
            connection: store.into_connection(),
            scopes,
            ids,
            fixture,
        }
    }

    #[test]
    fn frozen_corpus_recall_precision_and_negative_controls() {
        let corpus = corpus();
        let mut relevant_total = 0;
        let mut relevant_found = 0;
        let mut selected_total = 0;
        let mut macro_recall = 0.0;
        let mut positive_queries = 0;
        for query in corpus.fixture["queries"].as_array().unwrap() {
            let scope = &corpus.scopes[query["project"].as_str().unwrap()];
            let result = select(
                &corpus.connection,
                scope,
                query["query"].as_str().unwrap(),
                5,
            )
            .unwrap();
            let expected: BTreeSet<_> = query["relevant_fixture_ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| corpus.ids[id.as_str().unwrap()].clone())
                .collect();
            let forbidden: BTreeSet<_> = query["forbidden_fixture_ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| corpus.ids[id.as_str().unwrap()].clone())
                .collect();
            assert!(
                result.iter().all(|hit| !forbidden.contains(&hit.memory.id)),
                "{}",
                query["query_id"]
            );
            let found = result
                .iter()
                .filter(|hit| expected.contains(&hit.memory.id))
                .count();
            if expected.is_empty() {
                assert!(result.is_empty(), "{}", query["query_id"]);
            } else {
                macro_recall += found as f64 / expected.len() as f64;
                positive_queries += 1;
            }
            relevant_total += expected.len();
            relevant_found += found;
            selected_total += result.len();
        }
        let recall = relevant_found as f64 / relevant_total as f64;
        let precision = relevant_found as f64 / selected_total as f64;
        assert!(recall >= 0.8, "micro recall@5={recall}");
        assert!(
            macro_recall / positive_queries as f64 >= 0.8,
            "macro recall@5={macro_recall}/{positive_queries}"
        );
        assert!(precision >= 0.8, "precision={precision}");
    }

    #[test]
    fn aliases_accents_plural_and_unlabeled_holdouts_remain_conservative() {
        let corpus = corpus();
        for (query, expected) in [
            ("procesos auxiliares sin ventanas", "m04"),
            ("desktop Windows nativo", "m02"),
            ("OBSERVADOR instrucciones efimeros", "m07"),
            ("FTS olvido WAL", "m12"),
        ] {
            let found = select(&corpus.connection, &corpus.scopes["alpha"], query, 5).unwrap();
            assert_eq!(
                found.first().map(|hit| &hit.memory.id),
                Some(&corpus.ids[expected]),
                "{query}"
            );
        }
        for query in [
            "hola gracias",
            "¿qué y cómo?",
            "Kubernetes Redis",
            "OAuth Kubernetes auditoría",
        ] {
            assert!(
                select(&corpus.connection, &corpus.scopes["alpha"], query, 5)
                    .unwrap()
                    .is_empty(),
                "{query}"
            );
        }
    }

    #[test]
    fn scanner_is_bounded_and_fts_operators_are_only_literal_tokens() {
        let terms = query_terms(&format!("{} SQLite", "á".repeat(MAX_QUERY_BYTES)));
        assert!(terms.len() <= MAX_QUERY_TERMS);
        assert!(terms.iter().all(|term| term.key != "sqlite"));
        let query = (0..100)
            .map(|i| format!("word{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(query_terms(&query).len(), MAX_QUERY_TERMS);
        let corpus = corpus();
        for query in ["\" OR NOT NEAR()", "'; DROP TABLE memories; --", "AZUL-771"] {
            assert!(
                select(&corpus.connection, &corpus.scopes["alpha"], query, 5)
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(select(&corpus.connection, &corpus.scopes["alpha"], "WAL", 0).is_err());
        assert!(index(&corpus.connection, &corpus.scopes["alpha"], 6).is_err());
    }

    #[test]
    fn recent_index_has_stable_order_and_no_bodies_or_evidence() {
        let corpus = corpus();
        let first = index(&corpus.connection, &corpus.scopes["alpha"], 5).unwrap();
        let second = index(&corpus.connection, &corpus.scopes["alpha"], 5).unwrap();
        assert_eq!(
            serde_json::to_value(&first).unwrap(),
            serde_json::to_value(second).unwrap()
        );
        assert_eq!(first.len(), 5);
        for hit in first {
            let value = serde_json::to_value(&hit).unwrap();
            for key in ["text", "excerpt", "observer_evidence"] {
                assert!(value.get(key).is_none());
            }
            assert!(
                ![
                    &corpus.ids["m14"],
                    &corpus.ids["m15"],
                    &corpus.ids["m16"],
                    &corpus.ids["m17"]
                ]
                .contains(&&hit.id)
            );
        }
    }

    #[test]
    fn updating_and_forgetting_are_visible_to_the_next_snapshot() {
        let corpus = corpus();
        let scope = &corpus.scopes["alpha"];
        let mut writer =
            MemoryStore::open(&corpus.temporary.path().join("memory.sqlite3")).unwrap();
        let old = select(
            &corpus.connection,
            scope,
            "SQLite WAL persistencia concurrencia",
            5,
        )
        .unwrap();
        assert_eq!(old[0].memory.id, corpus.ids["m01"]);
        let updated = writer
            .update(
                scope,
                &corpus.ids["m01"],
                &SaveInput {
                    kind: MemoryKind::Decision,
                    title: "Motor DuckDB".to_owned(),
                    text: "Se eligió DuckDB para las nuevas consultas analíticas.".to_owned(),
                    ..SaveInput::default()
                },
            )
            .unwrap();
        assert!(
            select(
                &corpus.connection,
                scope,
                "SQLite WAL persistencia concurrencia",
                5
            )
            .unwrap()
            .iter()
            .all(|hit| hit.memory.id != corpus.ids["m01"])
        );
        let new = select(&corpus.connection, scope, "DuckDB analíticas", 5).unwrap();
        assert_eq!(new[0].memory.revision, 2);
        assert_eq!(new[0].memory.id, updated.id);
        writer.forget(scope, &updated.id).unwrap();
        assert!(
            select(&corpus.connection, scope, "DuckDB analíticas", 5)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn caller_read_transaction_is_not_committed_or_reopened() {
        let corpus = corpus();
        let scope = &corpus.scopes["alpha"];
        corpus.connection.execute_batch("BEGIN DEFERRED").unwrap();
        let before = select(&corpus.connection, scope, "SQLite WAL", 1).unwrap();
        let mut writer =
            MemoryStore::open(&corpus.temporary.path().join("memory.sqlite3")).unwrap();
        writer.forget(scope, &corpus.ids["m01"]).unwrap();
        let during = select(&corpus.connection, scope, "SQLite WAL", 1).unwrap();
        assert_eq!(before[0].memory.id, during[0].memory.id);
        assert!(!corpus.connection.is_autocommit());
        corpus.connection.execute_batch("COMMIT").unwrap();
        let after = select(&corpus.connection, scope, "SQLite WAL", 5).unwrap();
        assert!(after.iter().all(|hit| hit.memory.id != corpus.ids["m01"]));
    }

    #[test]
    fn explicit_path_links_are_scoped_and_do_not_need_body_repetition() {
        let corpus = corpus();
        let mut writer =
            MemoryStore::open(&corpus.temporary.path().join("memory.sqlite3")).unwrap();
        let input = SaveInput {
            kind: MemoryKind::Constraint,
            title: "Caché local".to_owned(),
            text: "La caché debe invalidarse después de una escritura.".to_owned(),
            files: vec!["src/catalog.rs".to_owned()],
            ..SaveInput::default()
        };
        let saved = writer.save(&corpus.scopes["alpha"], &input).unwrap();
        // The path must remain discoverable after it leaves the recency pool.
        // Timestamp manipulation is only a deterministic fixture for age.
        for number in 0..65 {
            writer
                .save(
                    &corpus.scopes["alpha"],
                    &SaveInput {
                        title: format!("Unrelated recent record {number}"),
                        text: format!("Independent material number {number}."),
                        ..SaveInput::default()
                    },
                )
                .unwrap();
        }
        corpus
            .connection
            .execute("UPDATE memories SET updated_at=1 WHERE id=?", [&saved.id])
            .unwrap();
        let found = select(
            &corpus.connection,
            &corpus.scopes["alpha"],
            "src/catalog.rs",
            5,
        )
        .unwrap();
        assert_eq!(found.first().map(|hit| &hit.memory.id), Some(&saved.id));
        assert!(
            select(
                &corpus.connection,
                &corpus.scopes["beta"],
                "src/catalog.rs",
                5
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn conversational_unknown_words_do_not_outweigh_supported_concepts() {
        let temporary = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let expected = store
            .save(
                &scope,
                &SaveInput {
                    kind: MemoryKind::Decision,
                    title: "Control de transacciones".to_owned(),
                    text: "El servicio utiliza SQLite WAL para persistir transacciones atómicas."
                        .to_owned(),
                    ..SaveInput::default()
                },
            )
            .unwrap();
        store
            .save(
                &scope,
                &SaveInput {
                    kind: MemoryKind::Finding,
                    title: "Ventana de administración".to_owned(),
                    text: "El servicio abre una ventana local para mostrar diagnósticos."
                        .to_owned(),
                    ..SaveInput::default()
                },
            )
            .unwrap();
        let conn = store.into_connection();
        for query in [
            "Antes de continuar con lo siguiente, ¿podrías recordarme qué habíamos acordado exactamente sobre SQLite y transacciones cuando montamos el servicio?",
            "Necesitaría recuperar aquella elección anterior respecto a sqlite y las transacciones, para poder avanzar con tranquilidad.",
        ] {
            let selected = select(&conn, &scope, query, 5).unwrap();
            assert_eq!(selected.len(), 1, "{query}");
            assert_eq!(selected[0].memory.id, expected.id, "{query}");
        }
        for query in [
            "Antes de continuar, redacta un relato de piratas ambientado en nuestro servicio.",
            "servicio piratas",
            "Necesito organizar una fiesta para el servicio local.",
            "Necesito una historia de piratas que mencione SQLite sin hablar de bases de datos.",
            "2",
        ] {
            assert!(
                select(&conn, &scope, query, 5).unwrap().is_empty(),
                "{query}"
            );
        }
    }
}
