//! Active, project-scoped graph. Relationships are explicit evidence, not inference.
use super::{MemoryStore, access, check_text, valid_identifier};
use crate::memory::{
    model::{
        GraphStatus, GraphStep, MemoryError, MemoryFilter, MemoryHit, MemoryRelation,
        RelatedMemory, RelatedRequest, RelatedResult, Result, SaveInput,
    },
    scope::Scope,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const MAX_DEPTH: usize = 2;
pub const MAX_EDGES: usize = 256;
const MAX_NODES: usize = 64;
const MAX_LABELS: usize = 8;
const MAX_CONCEPT_BYTES: usize = 96;

const SCHEMA: &str = "
CREATE UNIQUE INDEX graph_memory_scope ON memories(project_id,id);
CREATE TABLE graph_entities (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('file','concept')), name TEXT NOT NULL,
    PRIMARY KEY(project_id,kind,name)
) WITHOUT ROWID;
CREATE TABLE graph_memberships (
    project_id TEXT NOT NULL, memory_id TEXT NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL,
    PRIMARY KEY(project_id,memory_id,kind,name),
    FOREIGN KEY(project_id,memory_id) REFERENCES memories(project_id,id) ON DELETE CASCADE,
    FOREIGN KEY(project_id,kind,name) REFERENCES graph_entities(project_id,kind,name) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX graph_entity_memories ON graph_memberships(project_id,kind,name,memory_id);
CREATE TABLE graph_relations (
    project_id TEXT NOT NULL, memory_id TEXT NOT NULL, target_root_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('related_to','depends_on')),
    PRIMARY KEY(project_id,memory_id,target_root_id,kind),
    FOREIGN KEY(project_id,memory_id) REFERENCES memories(project_id,id) ON DELETE CASCADE,
    FOREIGN KEY(project_id,target_root_id) REFERENCES memories(project_id,id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX graph_incoming ON graph_relations(project_id,target_root_id,memory_id,kind);
CREATE TRIGGER graph_entity_cleanup AFTER DELETE ON graph_memberships BEGIN
    DELETE FROM graph_entities WHERE project_id=old.project_id AND kind=old.kind AND name=old.name
      AND NOT EXISTS(SELECT 1 FROM graph_memberships
        WHERE project_id=old.project_id AND kind=old.kind AND name=old.name);
END;
CREATE TRIGGER graph_memory_inactive AFTER UPDATE OF state ON memories WHEN new.state!='active' BEGIN
    DELETE FROM graph_memberships WHERE project_id=old.project_id AND memory_id=old.id;
    DELETE FROM graph_relations WHERE project_id=old.project_id AND memory_id=old.id;
    DELETE FROM graph_relations WHERE project_id=old.project_id AND target_root_id=old.root_id AND new.state='forgotten';
END;
";

fn invalid(message: &'static str) -> MemoryError {
    MemoryError::InvalidInput(message)
}

fn concept_key(value: &str) -> Result<String> {
    check_text(
        value,
        MAX_CONCEPT_BYTES,
        "A concept exceeds its UTF-8 limit or contains control characters.",
    )?;
    let key = value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if key.is_empty() || key.len() > MAX_CONCEPT_BYTES || value.chars().any(char::is_control) {
        return Err(invalid(
            "Concepts must be nonempty and at most 96 UTF-8 bytes.",
        ));
    }
    if super::redact_visible(value).1 || super::redact_visible(&key).1 || key.contains("[redacted")
    {
        return Err(invalid(
            "Concepts must not contain credentials or redaction placeholders.",
        ));
    }
    Ok(key)
}

fn file_key(value: &str) -> Result<String> {
    access::normalize_filter(&MemoryFilter {
        file: Some(value.to_owned()),
        ..Default::default()
    })?
    .file
    .ok_or_else(|| invalid("The file reference must not be empty."))
}

pub(super) fn admit(input: &SaveInput) -> Result<(Vec<String>, Vec<MemoryRelation>)> {
    if input.concepts.len() > MAX_LABELS || input.relations.len() > MAX_LABELS {
        return Err(invalid(
            "A memory accepts at most eight concepts and eight relations.",
        ));
    }
    let mut concepts = Vec::new();
    for value in &input.concepts {
        let key = concept_key(value)?;
        if !concepts.contains(&key) {
            concepts.push(key);
        }
    }
    let mut relations = Vec::new();
    for relation in &input.relations {
        if !valid_identifier(&relation.memory_id) {
            return Err(invalid("A related memory identifier is invalid."));
        }
        if !relations.contains(relation) {
            relations.push(relation.clone());
        }
    }
    Ok((concepts, relations))
}

fn membership(conn: &Connection, project: &str, id: &str, kind: &str, name: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO graph_entities VALUES(?,?,?)",
        params![project, kind, name],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO graph_memberships VALUES(?,?,?,?)",
        params![project, id, kind, name],
    )?;
    Ok(())
}

pub(super) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    let mut statement =
        conn.prepare("SELECT project_id,id,files FROM memories WHERE state='active'")?;
    for row in statement.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (project, id, files) = row?;
        let files: Vec<String> = serde_json::from_str(&files).map_err(|_| MemoryError::Storage)?;
        for file in files {
            if !file.to_lowercase().contains("[redacted")
                && let Ok(key) = file_key(&file)
            {
                membership(conn, &project, &id, "file", &key)?;
            }
        }
    }
    Ok(())
}

pub(super) fn index_memory(
    conn: &Connection,
    project: &str,
    id: &str,
    root: &str,
    files: &[String],
    concepts: &[String],
    relations: &[MemoryRelation],
) -> Result<()> {
    for file in files {
        // Redaction placeholders must never connect otherwise unrelated memories.
        if !file.to_lowercase().contains("[redacted")
            && let Ok(key) = file_key(file)
        {
            membership(conn, project, id, "file", &key)?;
        }
    }
    for concept in concepts {
        membership(conn, project, id, "concept", concept)?;
    }
    for relation in relations {
        let target: Option<String> = conn
            .query_row(
                "SELECT root_id FROM visible_memories WHERE project_id=? AND id=? AND state='active' AND (branch IS NULL OR branch=(SELECT branch FROM memories WHERE id=?))",
                params![project, relation.memory_id, id],
                |r| r.get(0),
            )
            .optional()?;
        let target = target.ok_or(MemoryError::NotFound)?;
        if target == root {
            return Err(invalid("A memory cannot relate to its own version chain."));
        }
        conn.execute(
            "INSERT OR IGNORE INTO graph_relations VALUES(?,?,?,?)",
            params![project, id, target, relation.kind.as_str()],
        )?;
    }
    Ok(())
}

pub(super) fn status(conn: &Connection, scope: &Scope) -> Result<GraphStatus> {
    let count = |table, extra: &str| -> Result<u64> {
        let count: i64 = conn.query_row(
            &format!("SELECT count(*) FROM {table} WHERE project_id=? {extra}"),
            [scope.id()],
            |r| r.get(0),
        )?;
        Ok(count as u64)
    };
    Ok(GraphStatus {
        files: count("graph_entities", "AND kind='file'")?,
        concepts: count("graph_entities", "AND kind='concept'")?,
        memberships: count("graph_memberships", "")?,
        relations: count("graph_relations", "")?,
        max_depth: MAX_DEPTH,
        max_examined_edges: MAX_EDGES,
    })
}

pub(in crate::memory) fn purge(conn: &Connection, scope: &Scope) -> Result<BTreeMap<String, i64>> {
    let mut counts = BTreeMap::new();
    for table in ["graph_relations", "graph_memberships", "graph_entities"] {
        counts.insert(
            table.to_owned(),
            conn.execute(
                &format!("DELETE FROM {table} WHERE project_id=?"),
                [scope.id()],
            )? as i64,
        );
    }
    Ok(counts)
}

struct Walk<'a> {
    conn: &'a Connection,
    scope: &'a Scope,
    filter: &'a MemoryFilter,
    depth: usize,
    limit: usize,
    seen: BTreeSet<String>,
    queue: VecDeque<(String, Vec<GraphStep>)>,
    result: RelatedResult,
}

impl<'a> Walk<'a> {
    fn new(
        conn: &'a Connection,
        scope: &'a Scope,
        filter: &'a MemoryFilter,
        depth: usize,
        limit: usize,
    ) -> Self {
        Self {
            conn,
            scope,
            filter,
            depth,
            limit,
            seen: BTreeSet::new(),
            queue: VecDeque::new(),
            result: RelatedResult::default(),
        }
    }
    fn remaining(&self) -> usize {
        MAX_EDGES.saturating_sub(self.result.examined_edges)
    }
    fn full(&self) -> bool {
        self.result.memories.len() >= self.limit
            || self.remaining() == 0
            || self.seen.len() >= MAX_NODES
    }
    fn accept(&mut self, id: String, mut path: Vec<GraphStep>, step: GraphStep) -> Result<()> {
        if self.full() {
            self.result.truncated = true;
            return Ok(());
        }
        if !self.seen.insert(id.clone()) {
            return Ok(());
        }
        let active: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM visible_memories WHERE project_id=? AND id=? AND state='active')",
            params![self.scope.id(), id],
            |r| r.get(0),
        )?;
        if !active {
            return Ok(());
        }
        path.push(step);
        if let Some(memory) = access::filtered_hit(self.conn, self.scope, &id, self.filter)? {
            self.result.memories.push(RelatedMemory {
                memory,
                distance: path.len(),
                path: path.clone(),
            });
        }
        if path.len() < self.depth {
            self.queue.push_back((id, path));
        }
        Ok(())
    }
    fn entity(
        &mut self,
        kind: &str,
        name: &str,
        from: Option<&str>,
        path: &[GraphStep],
    ) -> Result<()> {
        if self.full() {
            self.result.truncated = true;
            return Ok(());
        }
        let mut statement = self.conn.prepare("SELECT g.memory_id FROM graph_memberships g JOIN visible_memories m ON m.id=g.memory_id WHERE g.project_id=? AND g.kind=? AND g.name=? AND m.state='active' ORDER BY g.memory_id LIMIT ?")?;
        let ids = statement
            .query_map(
                params![self.scope.id(), kind, name, self.remaining() as i64],
                |r| r.get::<_, String>(0),
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if ids.len() == self.remaining() {
            self.result.truncated = true;
        }
        for id in ids {
            self.result.examined_edges += 1;
            let step = GraphStep {
                from_id: from.map(str::to_owned),
                to_id: id.clone(),
                kind: kind.into(),
                value: name.into(),
            };
            self.accept(id, path.to_vec(), step)?;
            if self.full() {
                self.result.truncated = true;
                break;
            }
        }
        Ok(())
    }
    fn neighbors(&mut self, id: &str, path: &[GraphStep]) -> Result<()> {
        for (sql, direction) in [
            (
                "SELECT t.id,l.kind FROM graph_relations l JOIN visible_memories t ON t.project_id=l.project_id AND t.root_id=l.target_root_id AND t.state='active' WHERE l.project_id=?1 AND l.memory_id=?2 ORDER BY l.target_root_id,l.kind LIMIT ?3",
                "outgoing",
            ),
            (
                "SELECT l.memory_id,l.kind FROM graph_relations l JOIN visible_memories m ON m.id=l.memory_id AND m.state='active' WHERE l.project_id=?1 AND l.target_root_id=(SELECT root_id FROM visible_memories WHERE project_id=?1 AND id=?2 AND state='active') ORDER BY l.memory_id,l.kind LIMIT ?3",
                "incoming",
            ),
        ] {
            if self.full() {
                self.result.truncated = true;
                return Ok(());
            }
            let mut statement = self.conn.prepare(sql)?;
            let rows = statement
                .query_map(params![self.scope.id(), id, self.remaining() as i64], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if rows.len() == self.remaining() {
                self.result.truncated = true;
            }
            for (target, kind) in rows {
                self.result.examined_edges += 1;
                let step = GraphStep {
                    from_id: Some(id.to_owned()),
                    to_id: target.clone(),
                    kind: direction.into(),
                    value: kind,
                };
                self.accept(target, path.to_vec(), step)?;
                if self.full() {
                    self.result.truncated = true;
                    return Ok(());
                }
            }
        }
        let mut statement = self.conn.prepare("SELECT kind,name FROM graph_memberships WHERE project_id=? AND memory_id=? ORDER BY kind,name LIMIT 16")?;
        let entities = statement
            .query_map(params![self.scope.id(), id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (kind, name) in entities {
            self.entity(&kind, &name, Some(id), path)?;
            if self.full() {
                break;
            }
        }
        Ok(())
    }
    fn finish(mut self) -> Result<RelatedResult> {
        while let Some((id, path)) = self.queue.pop_front() {
            if self.full() {
                self.result.truncated = true;
                break;
            }
            self.neighbors(&id, &path)?;
        }
        Ok(self.result)
    }
}

pub(super) fn search_related(
    conn: &Connection,
    scope: &Scope,
    query: &str,
    memories: &[MemoryHit],
    limit: usize,
    filter: &MemoryFilter,
) -> Result<RelatedResult> {
    let mut walk = Walk::new(conn, scope, filter, MAX_DEPTH, limit);
    for memory in memories {
        walk.seen.insert(memory.id.clone());
    }
    for memory in memories.iter().take(5) {
        walk.queue.push_back((memory.id.clone(), Vec::new()));
    }
    if let Ok(key) = concept_key(query) {
        walk.entity("concept", &key, None, &[])?;
    }
    if let Ok(key) = file_key(query) {
        walk.entity("file", &key, None, &[])?;
    }
    walk.finish()
}

impl MemoryStore {
    pub fn related(&self, scope: &Scope, request: &RelatedRequest) -> Result<RelatedResult> {
        let depth = request.depth.unwrap_or(1);
        let limit = request.limit.unwrap_or(5);
        if !(1..=MAX_DEPTH).contains(&depth) || !(1..=20).contains(&limit) {
            return Err(invalid("Related depth must be 1..2 and limit 1..20."));
        }
        if [&request.id, &request.file, &request.concept]
            .iter()
            .filter(|v| v.is_some())
            .count()
            != 1
        {
            return Err(invalid("Supply exactly one of id, file or concept."));
        }
        let tx = self.conn.unchecked_transaction()?;
        if !self.ticket.in_connection(&tx, scope, false)? {
            return Ok(RelatedResult::default());
        }
        crate::memory::branches::bind(&tx, scope)?;
        let filter = MemoryFilter::default();
        let mut walk = Walk::new(&tx, scope, &filter, depth, limit);
        if let Some(id) = &request.id {
            if !valid_identifier(id) {
                return Err(invalid("The memory identifier is invalid."));
            }
            if access::filtered_hit(&tx, scope, id, &filter)?.is_none() {
                return Err(MemoryError::NotFound);
            }
            walk.seen.insert(id.clone());
            walk.queue.push_back((id.clone(), Vec::new()));
        } else if let Some(file) = &request.file {
            walk.entity("file", &file_key(file)?, None, &[])?;
        } else if let Some(concept) = &request.concept {
            walk.entity("concept", &concept_key(concept)?, None, &[])?;
        }
        let result = walk.finish()?;
        tx.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;
