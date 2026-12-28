//! Bounded, project-scoped progressive access to active memory revisions.
use super::{
    MAX_QUERY_BYTES, MAX_RESULTS, MemoryStore, SELECT_MEMORY, check_text, decode_memory,
    valid_identifier,
};
use crate::memory::{
    model::{
        HybridSearchResult, Memory, MemoryError, MemoryFilter, MemoryHit, MemoryKind, Result,
        TimelinePage, TimelineRequest, approximate_tokens, truncate_chars,
    },
    scope::Scope,
};
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde::{Deserialize, Serialize};

const PAGE_BYTES: usize = 32 * 1024;
const CURSOR_BYTES: usize = 2048;

const FILTER:&str="m.state='active' AND m.project_id=:scope
 AND (:kind IS NULL OR m.kind=:kind)
 AND (:since IS NULL OR m.created_at>=:since) AND (:until IS NULL OR m.created_at<:until)
 AND (:file IS NULL OR EXISTS (
 WITH RECURSIVE refs(path) AS (
 SELECT replace(CAST(value AS TEXT),char(92),'/') FROM json_each(m.files)
 UNION ALL SELECT CASE WHEN substr(path,1,2)='./' THEN substr(path,3)
 WHEN substr(path,-2)='/.' THEN substr(path,1,length(path)-2) ELSE replace(path,'/./','/') END FROM refs
 WHERE substr(path,1,2)='./' OR substr(path,-2)='/.' OR instr(path,'/./')>0
 ) SELECT 1 FROM refs WHERE path=:file))";

const HIT_COLUMNS: &str =
    "m.id,m.kind,m.title,substr(m.text,1,321),m.created_at,m.revision,s.session_id,m.branch";

pub(super) fn normalize_filter(filter: &MemoryFilter) -> Result<MemoryFilter> {
    if filter.since.is_some_and(|v| v < 0)
        || filter.until.is_some_and(|v| v < 0)
        || matches!((filter.since,filter.until),(Some(a),Some(b)) if a>=b)
    {
        return Err(MemoryError::InvalidInput(
            "Date bounds must be nonnegative Unix seconds with since before until.",
        ));
    }
    let mut normalized = filter.clone();
    if let Some(file) = &filter.file {
        check_text(
            file,
            256,
            "The file filter exceeds its limit or contains control characters.",
        )?;
        let mut file = file.replace('\\', "/");
        loop {
            if file.starts_with("./") {
                file = file[2..].to_owned();
            } else if file.ends_with("/.") {
                file.truncate(file.len() - 2);
            } else if file.contains("/./") {
                file = file.replace("/./", "/");
            } else {
                break;
            }
        }
        if file.is_empty() || file.trim().is_empty() {
            return Err(MemoryError::InvalidInput(
                "The file filter must not be empty.",
            ));
        }
        normalized.file = Some(file);
    }
    Ok(normalized)
}

fn limit(value: usize) -> Result<usize> {
    if (1..=MAX_RESULTS).contains(&value) {
        Ok(value)
    } else {
        Err(MemoryError::InvalidInput(
            "The result limit must be between one and twenty.",
        ))
    }
}

fn hit_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryHit> {
    let kind: String = row.get(1)?;
    let kind = serde_json::from_value(serde_json::Value::String(kind))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let title: String = row.get(2)?;
    let excerpt: String = row.get(3)?;
    let excerpt = truncate_chars(&excerpt, 320);
    Ok(MemoryHit {
        id: row.get(0)?,
        branch: row.get(7)?,
        kind,
        title: title.clone(),
        excerpt: excerpt.clone(),
        created_at: row.get(4)?,
        revision: row.get(5)?,
        source_session: row.get(6)?,
        estimated_tokens: approximate_tokens(&title) + approximate_tokens(&excerpt),
    })
}

pub(super) fn filtered_hit(
    conn: &Connection,
    scope: &Scope,
    id: &str,
    filter: &MemoryFilter,
) -> Result<Option<MemoryHit>> {
    let sql = format!(
        "SELECT {HIT_COLUMNS} FROM visible_memories m LEFT JOIN memory_sources s ON s.memory_id=m.id WHERE m.id=:id AND {FILTER}"
    );
    Ok(conn
        .query_row(
            &sql,
            named_params! {":id":id,":scope":scope.id(),":kind":filter.kind.map(MemoryKind::as_str),
            ":file":filter.file,":since":filter.since,":until":filter.until},
            hit_row,
        )
        .optional()?)
}

fn search_rows(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    count: usize,
    filter: &MemoryFilter,
) -> Result<Vec<MemoryHit>> {
    limit(count)?;
    check_text(
        query,
        MAX_QUERY_BYTES,
        "The search query exceeds its limit or contains control characters.",
    )?;
    let mut words: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(16)
        .map(|word| format!("\"{word}\""))
        .collect();
    words.dedup();
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let expression = words.join(" OR ");
    let sql=format!("SELECT m.id,m.kind,m.title,snippet(memory_fts,3,'','',' … ',24),m.created_at,m.revision,s.session_id,m.branch
        FROM memory_fts JOIN visible_memories m ON m.id=memory_fts.memory_id LEFT JOIN memory_sources s ON s.memory_id=m.id
        WHERE memory_fts MATCH :query AND {FILTER} ORDER BY bm25(memory_fts,0.0,0.0,4.0,1.0),m.created_at DESC,m.id LIMIT :limit");
    let mut statement = conn.prepare(&sql)?;
    Ok(statement.query_map(named_params!{":query":expression,":scope":scope.id(),":kind":filter.kind.map(MemoryKind::as_str),
        ":file":filter.file,":since":filter.since,":until":filter.until,":limit":count as i64},hit_row)?
        .collect::<std::result::Result<Vec<_>,_>>()?)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageCursor {
    version: u8,
    project: String,
    #[serde(default)]
    branch: Option<String>,
    filter: MemoryFilter,
    fence: i64,
    last_at: i64,
    last_id: String,
}

fn cursor_error() -> MemoryError {
    MemoryError::InvalidInput("The timeline cursor is invalid or belongs to another query.")
}

fn decode_cursor(value: &str, scope: &Scope) -> Result<PageCursor> {
    if value.len() > CURSOR_BYTES {
        return Err(cursor_error());
    }
    let hex = value.strip_prefix("tl1_").ok_or_else(cursor_error)?;
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return Err(cursor_error());
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().as_chunks::<2>().0 {
        let a = (pair[0] as char).to_digit(16).ok_or_else(cursor_error)?;
        let b = (pair[1] as char).to_digit(16).ok_or_else(cursor_error)?;
        bytes.push((a * 16 + b) as u8);
    }
    let cursor: PageCursor = serde_json::from_slice(&bytes).map_err(|_| cursor_error())?;
    if cursor.version != 1
        || cursor.project != scope.id()
        || cursor.branch != crate::memory::branches::current(scope)?.current
        || cursor.fence < 0
        || cursor.last_at < 0
        || !valid_identifier(&cursor.last_id)
        || (cursor.filter.since.is_none() && cursor.filter.until.is_none())
    {
        return Err(cursor_error());
    }
    if normalize_filter(&cursor.filter).map_err(|_| cursor_error())? != cursor.filter {
        return Err(cursor_error());
    }
    Ok(cursor)
}

fn encode_cursor(cursor: &PageCursor) -> Result<String> {
    use std::fmt::Write;
    let bytes = serde_json::to_vec(cursor).map_err(|_| MemoryError::Storage)?;
    let mut encoded = String::from("tl1_");
    for byte in bytes {
        write!(&mut encoded, "{byte:02x}").map_err(|_| MemoryError::Storage)?;
    }
    if encoded.len() > CURSOR_BYTES {
        return Err(cursor_error());
    }
    Ok(encoded)
}

fn query_filter(request: &TimelineRequest) -> MemoryFilter {
    MemoryFilter {
        kind: request.kind,
        file: request.file.clone(),
        since: request.since,
        until: request.until,
    }
}

fn timeline_around(
    conn: &Connection,
    scope: &Scope,
    request: &TimelineRequest,
    filter: &MemoryFilter,
) -> Result<TimelinePage> {
    let anchor_id = request.anchor_id.as_deref().ok_or_else(cursor_error)?;
    if !valid_identifier(anchor_id) {
        return Err(MemoryError::InvalidInput(
            "The anchor identifier is invalid.",
        ));
    }
    let before = request.before.unwrap_or(2);
    let after = request.after.unwrap_or(2);
    if before > 9 || after > 9 {
        return Err(MemoryError::InvalidInput(
            "An anchor accepts at most nine neighbors on each side.",
        ));
    }
    let sql = format!(
        "SELECT {HIT_COLUMNS} FROM visible_memories m LEFT JOIN memory_sources s ON s.memory_id=m.id WHERE {FILTER} AND m.id=:anchor"
    );
    let anchor=conn.query_row(&sql,named_params!{":scope":scope.id(),":kind":filter.kind.map(MemoryKind::as_str),":file":filter.file,
        ":since":filter.since,":until":filter.until,":anchor":anchor_id},hit_row).optional()?.ok_or(MemoryError::NotFound)?;
    let mut memories = neighbors(conn, scope, filter, &anchor, before, false)?;
    memories.reverse();
    memories.push(anchor.clone());
    memories.extend(neighbors(conn, scope, filter, &anchor, after, true)?);
    let page = TimelinePage {
        memories,
        anchor_id: Some(anchor_id.to_owned()),
        next_cursor: None,
    };
    if serde_json::to_vec(&page)
        .map_err(|_| MemoryError::Storage)?
        .len()
        > PAGE_BYTES
    {
        return Err(MemoryError::InvalidInput(
            "The anchor window exceeds its output budget; request fewer neighbors.",
        ));
    }
    Ok(page)
}

fn neighbors(
    conn: &Connection,
    scope: &Scope,
    filter: &MemoryFilter,
    anchor: &MemoryHit,
    count: usize,
    ascending: bool,
) -> Result<Vec<MemoryHit>> {
    let (operator, direction) = if ascending {
        (">", "ASC")
    } else {
        ("<", "DESC")
    };
    let sql=format!("SELECT {HIT_COLUMNS} FROM visible_memories m LEFT JOIN memory_sources s ON s.memory_id=m.id WHERE {FILTER}
        AND (m.created_at{operator}:at OR (m.created_at=:at AND m.id{operator}:id)) ORDER BY m.created_at {direction},m.id {direction} LIMIT :limit");
    let mut statement = conn.prepare(&sql)?;
    Ok(statement.query_map(named_params!{":scope":scope.id(),":kind":filter.kind.map(MemoryKind::as_str),":file":filter.file,
        ":since":filter.since,":until":filter.until,":at":anchor.created_at,":id":anchor.id,":limit":count as i64},hit_row)?.collect::<std::result::Result<Vec<_>,_>>()?)
}

fn timeline_range(
    conn: &Connection,
    scope: &Scope,
    request: &TimelineRequest,
) -> Result<TimelinePage> {
    let count = limit(request.limit.unwrap_or(5))?;
    let maximum: i64 = conn.query_row(
        "SELECT COALESCE(MAX(rowid),0) FROM memories WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    let (filter, fence, last_at, last_id) = if let Some(encoded) = &request.cursor {
        let cursor = decode_cursor(encoded, scope)?;
        if cursor.fence > maximum {
            return Err(cursor_error());
        }
        (
            cursor.filter,
            cursor.fence,
            Some(cursor.last_at),
            Some(cursor.last_id),
        )
    } else {
        let filter = normalize_filter(&query_filter(request))?;
        if filter.since.is_none() && filter.until.is_none() {
            return Err(MemoryError::InvalidInput(
                "A timeline range requires since or until.",
            ));
        }
        (filter, maximum, None, None)
    };
    let sql=format!("SELECT {HIT_COLUMNS} FROM visible_memories m LEFT JOIN memory_sources s ON s.memory_id=m.id WHERE {FILTER} AND m.rowid<=:fence
        AND (:last_at IS NULL OR m.created_at>:last_at OR (m.created_at=:last_at AND m.id>:last_id))
        ORDER BY m.created_at ASC,m.id ASC LIMIT :limit");
    let mut statement = conn.prepare(&sql)?;
    let candidates=statement.query_map(named_params!{":scope":scope.id(),":kind":filter.kind.map(MemoryKind::as_str),":file":filter.file,
        ":since":filter.since,":until":filter.until,":fence":fence,":last_at":last_at,":last_id":last_id,":limit":(count+1) as i64},hit_row)?
        .collect::<std::result::Result<Vec<_>,_>>()?;
    let available = candidates.len();
    let mut memories = Vec::new();
    for candidate in candidates.into_iter().take(count) {
        memories.push(candidate);
        if serde_json::to_vec(&memories)
            .map_err(|_| MemoryError::Storage)?
            .len()
            + CURSOR_BYTES
            + 128
            > PAGE_BYTES
        {
            memories.pop();
            break;
        }
    }
    if available > 0 && memories.is_empty() {
        return Err(MemoryError::InvalidInput(
            "A timeline summary exceeds the output budget.",
        ));
    }
    let next_cursor = if memories.len() < available {
        let last = memories.last().ok_or(MemoryError::Storage)?;
        Some(encode_cursor(&PageCursor {
            version: 1,
            project: scope.id().to_owned(),
            branch: crate::memory::branches::selected(conn, scope.id())?,
            filter,
            fence,
            last_at: last.created_at,
            last_id: last.id.clone(),
        })?)
    } else {
        None
    };
    Ok(TimelinePage {
        memories,
        anchor_id: None,
        next_cursor,
    })
}

impl MemoryStore {
    pub fn timeline(&self, scope: &Scope, request: &TimelineRequest) -> Result<TimelinePage> {
        let has_filter = request.kind.is_some()
            || request.file.is_some()
            || request.since.is_some()
            || request.until.is_some();
        if request.cursor.is_some()
            && (request.anchor_id.is_some()
                || request.before.is_some()
                || request.after.is_some()
                || has_filter)
        {
            return Err(MemoryError::InvalidInput(
                "Continue a timeline using only cursor and optional limit.",
            ));
        }
        if request.anchor_id.is_some()
            && (request.since.is_some() || request.until.is_some() || request.limit.is_some())
        {
            return Err(MemoryError::InvalidInput(
                "An anchor cannot be combined with range bounds or limit.",
            ));
        }
        if request.anchor_id.is_none() && (request.before.is_some() || request.after.is_some()) {
            return Err(MemoryError::InvalidInput(
                "Neighbors require an anchor identifier.",
            ));
        }
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(TimelinePage {
                memories: Vec::new(),
                anchor_id: None,
                next_cursor: None,
            });
        }
        crate::memory::branches::bind(&tx, scope)?;
        let page = if request.anchor_id.is_some() {
            timeline_around(
                &tx,
                scope,
                request,
                &normalize_filter(&query_filter(request))?,
            )?
        } else {
            timeline_range(&tx, scope, request)?
        };
        tx.commit()?;
        Ok(page)
    }

    #[cfg(test)]
    pub fn search_filtered(
        &self,
        scope: &Scope,
        query: &str,
        count: usize,
        filter: &MemoryFilter,
    ) -> Result<Vec<MemoryHit>> {
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(Vec::new());
        }
        crate::memory::branches::bind(&tx, scope)?;
        let memories = search_rows(&tx, scope, query, count, &normalize_filter(filter)?)?;
        tx.commit()?;
        Ok(memories)
    }

    pub fn search_hybrid_filtered(
        &self,
        scope: &Scope,
        query: &str,
        count: usize,
        filter: &MemoryFilter,
    ) -> Result<HybridSearchResult> {
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(HybridSearchResult {
                memories: Vec::new(),
                related: Vec::new(),
                graph_truncated: false,
            });
        }
        crate::memory::branches::bind(&tx, scope)?;
        let filter = normalize_filter(filter)?;
        let memories = search_rows(&tx, scope, query, count, &filter)?;
        let graph = super::graph::search_related(&tx, scope, query, &memories, count, &filter)?;
        tx.commit()?;
        Ok(HybridSearchResult {
            memories,
            related: graph.memories,
            graph_truncated: graph.truncated,
        })
    }

    pub fn get_many(&self, scope: &Scope, ids: &[String]) -> Result<Vec<Memory>> {
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(Vec::new());
        }
        crate::memory::branches::bind(&tx, scope)?;
        if !(1..=5).contains(&ids.len()) {
            return Err(MemoryError::InvalidInput(
                "Select between one and five memory identifiers.",
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            if !valid_identifier(id) {
                return Err(MemoryError::InvalidInput("A memory identifier is invalid."));
            }
            if !seen.insert(id) {
                return Err(MemoryError::InvalidInput(
                    "Repeated memory identifiers are not allowed.",
                ));
            }
        }
        let requested = serde_json::to_string(ids).map_err(|_| MemoryError::Storage)?;
        let sql = format!(
            "{SELECT_MEMORY} JOIN json_each(?1) requested ON m.id=requested.value
            WHERE m.project_id=?2 AND m.state='active' ORDER BY CAST(requested.key AS INTEGER)"
        );
        let mut statement = tx.prepare(&sql)?;
        let memories = statement
            .query_map(params![requested, scope.id()], decode_memory)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(statement);
        if memories.len() != ids.len() {
            return Err(MemoryError::NotFound);
        }
        tx.commit()?;
        Ok(memories)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::model::{SaveInput, SourceInput};
    use std::{
        fs,
        sync::{Arc, Barrier},
        thread,
        time::Duration,
    };
    use tempfile::tempdir;

    fn save(
        store: &mut MemoryStore,
        scope: &Scope,
        index: usize,
        kind: MemoryKind,
        time: i64,
        files: &[&str],
    ) -> Memory {
        let mut memory = store
            .save(
                scope,
                &SaveInput {
                    kind,
                    title: format!("SQLite record {index}"),
                    text: format!("SQLite visible evidence {index}."),
                    files: files.iter().map(|file| (*file).to_owned()).collect(),
                    source: None,
                    idempotency_key: Some(format!("event-{index}")),
                    ..Default::default()
                },
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE memories SET created_at=? WHERE id=?",
                params![time, memory.id],
            )
            .unwrap();
        memory.created_at = time;
        memory
    }

    #[test]
    fn search_filters_intersect_before_limit_and_normalize_dot_segments_without_case_folding() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let a = save(
            &mut store,
            &scope,
            1,
            MemoryKind::Decision,
            20,
            &[".\\src\\.\\catalog.rs"],
        );
        save(
            &mut store,
            &scope,
            2,
            MemoryKind::Finding,
            20,
            &["src/catalog.rs"],
        );
        save(
            &mut store,
            &scope,
            3,
            MemoryKind::Decision,
            30,
            &["src/catalog.rs"],
        );
        save(
            &mut store,
            &scope,
            4,
            MemoryKind::Decision,
            25,
            &["src/Catalog.rs"],
        );
        let parent = save(
            &mut store,
            &scope,
            5,
            MemoryKind::Decision,
            22,
            &["../catalog.rs"],
        );
        let filter = MemoryFilter {
            kind: Some(MemoryKind::Decision),
            file: Some("src/./catalog.rs".to_owned()),
            since: Some(20),
            until: Some(30),
        };
        let hits = store.search_filtered(&scope, "SQLite", 1, &filter).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, a.id);
        assert_eq!(
            store
                .search_filtered(
                    &scope,
                    "SQLite",
                    20,
                    &MemoryFilter {
                        file: Some("../catalog.rs".to_owned()),
                        ..Default::default()
                    }
                )
                .unwrap()[0]
                .id,
            parent.id
        );
        assert!(
            store
                .search_filtered(
                    &scope,
                    "SQLite",
                    20,
                    &MemoryFilter {
                        since: Some(30),
                        until: Some(20),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert!(
            store
                .search_filtered(
                    &scope,
                    "SQLite",
                    20,
                    &MemoryFilter {
                        since: Some(-1),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert!(
            store
                .search_filtered(
                    &scope,
                    "SQLite",
                    20,
                    &MemoryFilter {
                        file: Some("././".to_owned()),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert_eq!(store.search(&scope, "SQLite", 20).unwrap().len(), 5);
    }

    #[test]
    fn anchor_neighbors_use_timestamp_and_id_ties_and_never_fall_back_for_unavailable_anchors() {
        let temporary = tempdir().unwrap();
        let project = temporary.path().join("a");
        let other = temporary.path().join("b");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&other).unwrap();
        let scope = Scope::resolve(&project).unwrap();
        let foreign = Scope::resolve(&other).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut records = (0..7)
            .map(|index| save(&mut store, &scope, index, MemoryKind::Decision, 100, &[]))
            .collect::<Vec<_>>();
        records.sort_by(|a, b| a.id.cmp(&b.id));
        let request = TimelineRequest {
            anchor_id: Some(records[3].id.clone()),
            ..Default::default()
        };
        let page = store.timeline(&scope, &request).unwrap();
        assert_eq!(
            page.memories
                .iter()
                .map(|hit| hit.id.as_str())
                .collect::<Vec<_>>(),
            records[1..6]
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>()
        );
        assert!(page.next_cursor.is_none());
        assert_eq!(page.anchor_id, request.anchor_id);
        assert!(matches!(
            store.timeline(&foreign, &request),
            Err(MemoryError::NotFound)
        ));
        let mut invalid = request.clone();
        invalid.before = Some(10);
        assert!(store.timeline(&scope, &invalid).is_err());
        invalid = request.clone();
        invalid.since = Some(0);
        assert!(store.timeline(&scope, &invalid).is_err());
        store
            .update(
                &scope,
                &records[3].id,
                &SaveInput {
                    title: "Corrected".to_owned(),
                    text: "Corrected visible evidence.".to_owned(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(matches!(
            store.timeline(&scope, &request),
            Err(MemoryError::NotFound)
        ));
        let forgotten = TimelineRequest {
            anchor_id: Some(records[4].id.clone()),
            ..Default::default()
        };
        store.forget(&scope, &records[4].id).unwrap();
        assert!(matches!(
            store.timeline(&scope, &forgotten),
            Err(MemoryError::NotFound)
        ));
    }

    #[test]
    fn range_cursor_preserves_ties_and_excludes_later_insertions_while_revalidating_active_state() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let mut records = (0..12)
            .map(|index| save(&mut store, &scope, index, MemoryKind::Decision, 100, &[]))
            .collect::<Vec<_>>();
        records.sort_by(|a, b| a.id.cmp(&b.id));
        let first = store
            .timeline(
                &scope,
                &TimelineRequest {
                    since: Some(100),
                    until: Some(101),
                    limit: Some(3),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut ids = first
            .memories
            .iter()
            .map(|hit| hit.id.clone())
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 3);
        let new = save(&mut store, &scope, 99, MemoryKind::Decision, 100, &[]);
        let replacement = store
            .update(
                &scope,
                &records[5].id,
                &SaveInput {
                    title: "New revision".to_owned(),
                    text: "Current revision evidence.".to_owned(),
                    ..Default::default()
                },
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE memories SET created_at=100 WHERE id=?",
                [&replacement.id],
            )
            .unwrap();
        store.forget(&scope, &records[7].id).unwrap();
        let mut cursor = first.next_cursor;
        while let Some(value) = cursor {
            let page = store
                .timeline(
                    &scope,
                    &TimelineRequest {
                        cursor: Some(value),
                        limit: Some(3),
                        ..Default::default()
                    },
                )
                .unwrap();
            ids.extend(page.memories.iter().map(|hit| hit.id.clone()));
            cursor = page.next_cursor;
        }
        let expected = records
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 5 && *i != 7)
            .map(|(_, m)| m.id.clone())
            .collect::<Vec<_>>();
        assert_eq!(ids, expected);
        assert!(!ids.contains(&new.id));
        assert!(!ids.contains(&replacement.id));
        let fresh = store
            .timeline(
                &scope,
                &TimelineRequest {
                    since: Some(100),
                    until: Some(101),
                    limit: Some(20),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(fresh.memories.iter().any(|hit| hit.id == new.id));
        assert!(fresh.memories.iter().any(|hit| hit.id == replacement.id));
    }

    #[test]
    fn cursor_is_bounded_and_cannot_change_scope_filters_or_mode() {
        let temporary = tempdir().unwrap();
        let a = temporary.path().join("a");
        let b = temporary.path().join("b");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        let scope = Scope::resolve(&a).unwrap();
        let foreign = Scope::resolve(&b).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        for index in 0..4 {
            save(&mut store, &scope, index, MemoryKind::Decision, 100, &[]);
        }
        let cursor = store
            .timeline(
                &scope,
                &TimelineRequest {
                    since: Some(0),
                    limit: Some(1),
                    ..Default::default()
                },
            )
            .unwrap()
            .next_cursor
            .unwrap();
        let continuation = TimelineRequest {
            cursor: Some(cursor.clone()),
            ..Default::default()
        };
        assert!(store.timeline(&scope, &continuation).is_ok());
        assert!(store.timeline(&foreign, &continuation).is_err());
        let changed = TimelineRequest {
            cursor: Some(cursor.clone()),
            kind: Some(MemoryKind::Decision),
            ..Default::default()
        };
        assert!(store.timeline(&scope, &changed).is_err());
        for bad in [
            "not-a-cursor".to_owned(),
            "tl1_0".to_owned(),
            "x".repeat(2049),
        ] {
            assert!(
                store
                    .timeline(
                        &scope,
                        &TimelineRequest {
                            cursor: Some(bad),
                            ..Default::default()
                        }
                    )
                    .is_err()
            );
        }
        let mut forged = decode_cursor(&cursor, &scope).unwrap();
        forged.fence = i64::MAX;
        assert!(
            store
                .timeline(
                    &scope,
                    &TimelineRequest {
                        cursor: Some(encode_cursor(&forged).unwrap()),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert!(store.timeline(&scope, &TimelineRequest::default()).is_err());
    }

    #[test]
    fn get_many_is_all_or_nothing_in_requested_order_and_rejects_repeated_ids() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        let a = save(&mut store, &scope, 1, MemoryKind::Decision, 1, &[]);
        let b = save(&mut store, &scope, 2, MemoryKind::Decision, 2, &[]);
        let ids = vec![b.id.clone(), a.id.clone()];
        let got = store.get_many(&scope, &ids).unwrap();
        assert_eq!(got.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), ids);
        assert!(store.get_many(&scope, &[]).is_err());
        assert!(store.get_many(&scope, &vec![a.id.clone(); 6]).is_err());
        assert!(
            store
                .get_many(&scope, &[a.id.clone(), a.id.clone()])
                .is_err()
        );
        assert!(matches!(
            store.get_many(
                &scope,
                &[
                    a.id.clone(),
                    "mem_00000000000000000000000000000000".to_owned()
                ]
            ),
            Err(MemoryError::NotFound)
        ));
        let foreign_path = temporary.path().join("foreign");
        fs::create_dir(&foreign_path).unwrap();
        let foreign = Scope::resolve(&foreign_path).unwrap();
        let foreign_memory = save(&mut store, &foreign, 99, MemoryKind::Decision, 3, &[]);
        assert!(matches!(
            store.get_many(&scope, &[a.id.clone(), foreign_memory.id]),
            Err(MemoryError::NotFound)
        ));
        store
            .update(
                &scope,
                &b.id,
                &SaveInput {
                    title: "New".to_owned(),
                    text: "New current evidence.".to_owned(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(matches!(
            store.get_many(&scope, &ids),
            Err(MemoryError::NotFound)
        ));
        store.forget(&scope, &a.id).unwrap();
        assert!(matches!(
            store.get_many(&scope, &[a.id]),
            Err(MemoryError::NotFound)
        ));
    }

    #[test]
    fn get_many_observes_one_sqlite_read_snapshot_during_atomic_writes() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let db = temporary.path().join("memory.sqlite3");
        let mut store = MemoryStore::open(&db).unwrap();
        let a = save(&mut store, &scope, 1, MemoryKind::Decision, 1, &[]);
        let b = save(&mut store, &scope, 2, MemoryKind::Decision, 2, &[]);
        let ids = vec![a.id, b.id];
        store
            .conn
            .execute(
                "UPDATE memories SET text='state-one' WHERE id IN (?1,?2)",
                params![ids[0], ids[1]],
            )
            .unwrap();
        let gate = Arc::new(Barrier::new(2));
        let writer_gate = gate.clone();
        let writer_ids = ids.clone();
        let writer = thread::spawn(move || {
            let connection = Connection::open(&db).unwrap();
            connection.busy_timeout(Duration::from_secs(3)).unwrap();
            writer_gate.wait();
            for turn in 0..80 {
                let text = if turn % 2 == 0 {
                    "state-one"
                } else {
                    "state-two"
                };
                connection
                    .execute(
                        "UPDATE memories SET text=?1 WHERE id IN (?2,?3)",
                        params![text, writer_ids[0], writer_ids[1]],
                    )
                    .unwrap();
                thread::yield_now();
            }
        });
        gate.wait();
        for _ in 0..80 {
            let memories = store.get_many(&scope, &ids).unwrap();
            assert_eq!(memories[0].text, memories[1].text);
            thread::yield_now();
        }
        writer.join().unwrap();
    }

    #[test]
    fn budget_limited_timeline_pages_resume_without_losing_entries() {
        let temporary = tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        let mut store = MemoryStore::open(&temporary.path().join("memory.sqlite3")).unwrap();
        for index in 0..20 {
            store
                .save(
                    &scope,
                    &SaveInput {
                        title: "pwd=x\n".repeat(50),
                        text: "💡".repeat(1500),
                        source: Some(SourceInput {
                            session_id: Some("pwd=x\n".repeat(25)),
                            ..Default::default()
                        }),
                        idempotency_key: Some(format!("budget-{index}")),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let first = store
            .timeline(
                &scope,
                &TimelineRequest {
                    since: Some(0),
                    limit: Some(20),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(first.memories.len() < 20);
        assert!(!first.memories.is_empty());
        assert!(first.next_cursor.is_some());
        let mut ids = first
            .memories
            .iter()
            .map(|hit| hit.id.clone())
            .collect::<Vec<_>>();
        let mut cursor = first.next_cursor;
        while let Some(value) = cursor {
            let page = store
                .timeline(
                    &scope,
                    &TimelineRequest {
                        cursor: Some(value),
                        limit: Some(20),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES);
            assert!(!page.memories.is_empty());
            ids.extend(page.memories.iter().map(|hit| hit.id.clone()));
            cursor = page.next_cursor;
        }
        assert_eq!(ids.len(), 20);
        let unique = ids.iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(unique.len(), 20);
        assert!(
            store
                .timeline(
                    &scope,
                    &TimelineRequest {
                        anchor_id: Some(ids[10].clone()),
                        before: Some(9),
                        after: Some(9),
                        ..Default::default()
                    }
                )
                .is_err()
        );
    }
}
