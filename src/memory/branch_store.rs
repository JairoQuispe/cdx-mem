use super::*;
use crate::memory::branches::{self, BranchAction, BranchRequest};
use serde_json::{Value, json};

impl MemoryStore {
    pub fn branches(
        &mut self,
        scope: &Scope,
        request: &BranchRequest,
        session: Option<&str>,
        payload_limit: usize,
    ) -> Result<Value> {
        let BranchRequest {
            action,
            id,
            branch,
            limit,
            before_row,
        } = request;
        let count = limit.unwrap_or(10);
        if !(1..=20).contains(&count)
            || before_row.is_some_and(|v| v <= 0)
            || branch.as_deref().is_some_and(|v| !branches::valid_name(v))
            || id.as_deref().is_some_and(|v| !valid_identifier(v))
        {
            return Err(MemoryError::InvalidInput(
                "Invalid branch history arguments.",
            ));
        }
        let valid = match action {
            BranchAction::Status => {
                id.is_none() && branch.is_none() && limit.is_none() && before_row.is_none()
            }
            BranchAction::History => id.is_none() && branch.is_some(),
            BranchAction::Get | BranchAction::Promote => {
                id.is_some() && branch.is_none() && limit.is_none() && before_row.is_none()
            }
        };
        if !valid {
            return Err(MemoryError::InvalidInput(
                "Use status, history with branch, or get/promote with id.",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let writing = matches!(action, BranchAction::Promote);
        if !self.ticket.in_connection(&tx, scope, writing)? {
            return Err(MemoryError::NotFound);
        }
        if writing && let Some(session) = session {
            super::super::lifecycle::guard_actor(&tx, scope, session, None, true)?;
        }
        let git = branches::bind(&tx, scope)?;
        // History is an explicit project-scoped read, including archived versions.
        let history_select = SELECT_MEMORY
            .replace("FROM visible_memories m", "FROM memories m")
            .replace("JOIN visible_memories t", "JOIN memories t");
        let result = match action {
            BranchAction::Status => {
                let mut statement = tx.prepare("SELECT branch,archived,COUNT(*) FROM memories WHERE project_id=? AND branch IS NOT NULL AND state!='forgotten' GROUP BY branch,archived ORDER BY branch,archived LIMIT 129")?;
                let mut groups = statement.query_map([scope.id()], |r| Ok(json!({"branch":r.get::<_,String>(0)?,"archived":r.get::<_,bool>(1)?,"versions":r.get::<_,i64>(2)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
                let truncated = groups.len() > 128;
                groups.truncate(128);
                json!({"current":git.current,"detached":git.detached,"branches":groups,"truncated":truncated})
            }
            BranchAction::History => {
                let mut statement = tx.prepare("SELECT rowid,id,kind,title,branch,archived,state,revision,replaces,created_at FROM memories WHERE project_id=?1 AND branch=?2 AND state!='forgotten' AND (?3 IS NULL OR rowid<?3) ORDER BY rowid DESC LIMIT ?4")?;
                let rows = statement.query_map(params![scope.id(),branch,before_row,(count+1) as i64], |r| Ok((r.get::<_,i64>(0)?,json!({"id":r.get::<_,String>(1)?,"kind":r.get::<_,String>(2)?,"title":r.get::<_,String>(3)?,"branch":r.get::<_,String>(4)?,"archived":r.get::<_,bool>(5)?,"state":r.get::<_,String>(6)?,"revision":r.get::<_,u32>(7)?,"replaces":r.get::<_,Option<String>>(8)?,"created_at":r.get::<_,i64>(9)?}))))?.collect::<std::result::Result<Vec<_>,_>>()?;
                let next = (rows.len() > count).then(|| rows[count - 1].0);
                json!({"memories":rows.into_iter().take(count).map(|(_,v)|v).collect::<Vec<_>>(),"next_before_row":next})
            }
            BranchAction::Get => {
                let sql = format!(
                    "{history_select} WHERE m.project_id=? AND m.id=? AND m.state!='forgotten'"
                );
                let memory = tx
                    .query_row(&sql, params![scope.id(), id], decode_memory)
                    .optional()?
                    .ok_or(MemoryError::NotFound)?;
                json!({"memory":memory})
            }
            BranchAction::Promote => {
                let sql = format!(
                    "{history_select} WHERE m.project_id=?1 AND m.root_id=(SELECT root_id FROM memories WHERE project_id=?1 AND id=?2) AND m.state='active'"
                );
                let old = tx
                    .query_row(&sql, params![scope.id(), id], decode_memory)
                    .optional()?
                    .ok_or(MemoryError::NotFound)?;
                if old.branch.is_none() {
                    json!({"memory":old})
                } else {
                    // Keep every dependency. A shared fact may only depend on shared facts.
                    for relation in &old.relations {
                        let shared:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM memories WHERE project_id=? AND id=? AND state='active' AND branch IS NULL AND archived=0)",params![scope.id(),relation.memory_id],|r|r.get(0))?;
                        if !shared {
                            return Err(MemoryError::InvalidInput(
                                "Promote the related branch memories first.",
                            ));
                        }
                    }
                    let input = SaveInput {
                        kind: old.kind,
                        title: old.title,
                        text: old.text,
                        files: old.files,
                        concepts: old.concepts,
                        relations: old.relations,
                        source: old.source,
                        ..Default::default()
                    };
                    let admitted = admit(&input)?;
                    let fingerprint = blake3::hash(
                        &serde_json::to_vec(&admitted).map_err(|_| MemoryError::Storage)?,
                    );
                    let new_id = identifier(
                        b"cdx-mem/promote/v1",
                        &[scope.id().as_bytes(), old.id.as_bytes()],
                    );
                    let root: String =
                        tx.query_row("SELECT root_id FROM memories WHERE id=?", [&old.id], |r| {
                            r.get(0)
                        })?;
                    super::super::capture_store::invalidate_memory_chain(&tx, scope.id(), &root)?;
                    super::super::observer_store::invalidate_memory_chain(
                        &tx,
                        scope.id(),
                        &root,
                        None,
                    )?;
                    tx.execute(
                        "UPDATE memories SET state='superseded',updated_at=? WHERE id=?",
                        params![now(), old.id],
                    )?;
                    insert_memory(
                        &tx,
                        scope,
                        &admitted,
                        fingerprint.as_bytes(),
                        Version {
                            id: &new_id,
                            revision: old.revision.checked_add(1).ok_or(MemoryError::Conflict)?,
                            replaces: Some(&old.id),
                            root: &root,
                        },
                    )?;
                    tx.execute("INSERT INTO observer_memory_evidence(memory_id,event_id,job_id,quote) SELECT ?1,event_id,job_id,quote FROM observer_memory_evidence WHERE memory_id=?2",params![new_id,old.id])?;
                    json!({"memory":read_active_memory(&tx,scope,&new_id)?.ok_or(MemoryError::NotFound)?})
                }
            }
        };
        if serde_json::to_vec(&result)
            .map_err(|_| MemoryError::Storage)?
            .len()
            > payload_limit
        {
            return Err(MemoryError::InvalidInput(
                "The branch result exceeds the output budget; no promotion was committed.",
            ));
        }
        tx.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_purge_removes_its_branch_registry_and_archives_only() {
        let temp = tempfile::tempdir().unwrap();
        let other_root = temp.path().join("other");
        std::fs::create_dir(&other_root).unwrap();
        let scope = Scope::resolve(temp.path()).unwrap();
        let other = Scope::resolve(&other_root).unwrap();
        let db = temp.path().join("memory.sqlite3");
        let mut store = MemoryStore::open(&db).unwrap();
        let input = SaveInput {
            title: "Shared fact".into(),
            text: "Visible evidence.".into(),
            ..Default::default()
        };
        store.save(&scope, &input).unwrap();
        let archived = store
            .save(
                &scope,
                &SaveInput {
                    title: "Old experiment".into(),
                    ..input.clone()
                },
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE memories SET branch='experiment',archived=1 WHERE id=?",
                [archived.id],
            )
            .unwrap();
        let foreign = store.save(&other, &input).unwrap();
        for project in [scope.id(), other.id()] {
            store
                .conn
                .execute(
                    "INSERT INTO memory_branches VALUES(?,'experiment',1,1)",
                    [project],
                )
                .unwrap();
        }
        crate::memory::lifecycle::purge_project(&db, &scope, scope.id()).unwrap();
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM memory_branches WHERE project_id=?",
                    [scope.id()],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM memories WHERE project_id=?",
                    [scope.id()],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM memory_branches WHERE project_id=?",
                    [other.id()],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert!(
            MemoryStore::open(&db)
                .unwrap()
                .get(&other, &foreign.id)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn promotion_rolls_back_when_its_acknowledgement_cannot_fit() {
        let temp = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(temp.path()).unwrap();
        let mut store = MemoryStore::open(&temp.path().join("memory.sqlite3")).unwrap();
        let memory = store
            .save(
                &scope,
                &SaveInput {
                    title: "Verified feature".into(),
                    text: "Visible evidence.".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE memories SET branch='deleted-feature' WHERE id=?",
                [&memory.id],
            )
            .unwrap();
        let request = BranchRequest {
            action: BranchAction::Promote,
            id: Some(memory.id.clone()),
            branch: None,
            limit: None,
            before_row: None,
        };
        assert!(store.branches(&scope, &request, None, 1).is_err());
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM memories", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT state FROM memories WHERE id=?", [&memory.id], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            "active"
        );
        let promoted = store.branches(&scope, &request, None, 64 * 1024).unwrap();
        assert!(promoted["memory"]["branch"].is_null());
        assert_eq!(promoted["memory"]["replaces"], memory.id);
        assert_eq!(
            store.branches(&scope, &request, None, 64 * 1024).unwrap(),
            promoted
        );
        store.forget(&scope, &memory.id).unwrap();
        assert!(store.branches(&scope, &request, None, 64 * 1024).is_err());
    }

    #[test]
    fn v4_migration_preserves_shared_data_and_rolls_back_failed_ddl() {
        let temp = tempfile::tempdir().unwrap();
        for fail in [false, true] {
            let db = temp
                .path()
                .join(if fail { "fail.sqlite3" } else { "good.sqlite3" });
            let scope = Scope::resolve(temp.path()).unwrap();
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(crate::memory::capture_store::SCHEMA_V2)
                .unwrap();
            conn.execute_batch(crate::memory::observer_store::SCHEMA_V3)
                .unwrap();
            graph::migrate(&conn).unwrap();
            conn.execute(
                "INSERT INTO projects VALUES(?,?,'canonical_worktree',1)",
                params![scope.id(), scope.root().to_string_lossy()],
            )
            .unwrap();
            let id = "mem_00000000000000000000000000000001";
            conn.execute("INSERT INTO memories VALUES(?1,?2,'decision','Legacy decision','Keep SQLite','[]',1,1,1,NULL,?1,'active',X'01',0)",params![id,scope.id()]).unwrap();
            conn.pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            conn.pragma_update(None, "user_version", 4).unwrap();
            if fail {
                conn.execute_batch("CREATE INDEX memory_branch ON memories(title)")
                    .unwrap();
            }
            drop(conn);
            if fail {
                assert!(MemoryStore::open(&db).is_err());
                let conn = Connection::open(&db).unwrap();
                assert_eq!(
                    conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                        .unwrap(),
                    4
                );
                assert_eq!(conn.query_row("SELECT count(*) FROM pragma_table_info('memories') WHERE name IN ('branch','archived')",[],|r|r.get::<_,i32>(0)).unwrap(),0);
            } else {
                let store = MemoryStore::open(&db).unwrap();
                let old = store.get(&scope, id).unwrap().unwrap();
                assert_eq!(old.id, id);
                assert_eq!(old.text, "Keep SQLite");
                assert!(old.branch.is_none() && !old.archived);
                let mut snapshot = serde_json::to_value(&old).unwrap();
                snapshot.as_object_mut().unwrap().remove("branch");
                snapshot.as_object_mut().unwrap().remove("archived");
                let restored: Memory = serde_json::from_value(snapshot).unwrap();
                assert!(restored.branch.is_none() && !restored.archived);
                assert_eq!(store.status(&scope).unwrap().schema_version, SCHEMA_VERSION);
                assert_eq!(store.search(&scope, "SQLite", 5).unwrap()[0].id, id);
            }
        }
    }

    #[test]
    fn codebase_migration_from_v4_and_v5_is_atomic_and_preserves_memory_graph() {
        let temp = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(temp.path()).unwrap();
        for version in [4, 5] {
            for fail in [false, true] {
                let db = temp.path().join(format!("v{version}-{fail}.sqlite3"));
                let conn = Connection::open(&db).unwrap();
                conn.execute_batch(SCHEMA).unwrap();
                conn.execute_batch(crate::memory::capture_store::SCHEMA_V2)
                    .unwrap();
                conn.execute_batch(crate::memory::observer_store::SCHEMA_V3)
                    .unwrap();
                graph::migrate(&conn).unwrap();
                if version == 5 {
                    branches::migrate(&conn).unwrap();
                }
                conn.execute(
                    "INSERT INTO projects VALUES(?,?,'canonical_worktree',1)",
                    params![scope.id(), scope.root().to_string_lossy()],
                )
                .unwrap();
                let ids: Vec<_> = (1..=3).map(|n| format!("mem_{n:032x}")).collect();
                for id in &ids {
                    conn.execute("INSERT INTO memories(id,project_id,kind,title,text,files,created_at,updated_at,revision,replaces,root_id,state,request_hash,redacted) VALUES(?1,?2,'decision','Legacy SQLite','Keep SQLite across upgrades','[\"src/legacy.rs\"]',1,2,1,NULL,?1,'active',X'01',0)",params![id,scope.id()]).unwrap();
                }
                conn.execute(
                    "INSERT INTO memory_sources VALUES(?,'legacy-session',NULL,NULL,'approved before upgrade')",
                    [&ids[0]],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO graph_entities VALUES(?,'concept','storage')",
                    [scope.id()],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO graph_memberships VALUES(?,?,'concept','storage')",
                    params![scope.id(), ids[0]],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO graph_relations VALUES(?,?,?,'depends_on')",
                    params![scope.id(), ids[1], ids[0]],
                )
                .unwrap();
                if version == 5 {
                    conn.execute(
                        "UPDATE memories SET branch='feature/legacy' WHERE id=?",
                        [&ids[2]],
                    )
                    .unwrap();
                }
                conn.pragma_update(None, "application_id", APPLICATION_ID)
                    .unwrap();
                conn.pragma_update(None, "user_version", version).unwrap();
                if fail {
                    conn.execute_batch("CREATE TABLE codebase_files(unexpected TEXT)")
                        .unwrap();
                }
                drop(conn);

                if fail {
                    assert!(MemoryStore::open(&db).is_err());
                    let conn = Connection::open(&db).unwrap();
                    assert_eq!(
                        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                            .unwrap(),
                        version
                    );
                    assert_eq!(
                        conn.query_row(
                            "SELECT COUNT(*) FROM sqlite_master WHERE name='codebase_state'",
                            [],
                            |r| r.get::<_, i64>(0)
                        )
                        .unwrap(),
                        0
                    );
                    let columns = conn.query_row(
                        "SELECT COUNT(*) FROM pragma_table_info('memories') WHERE name IN ('branch','archived')",
                        [],
                        |r| r.get::<_, i64>(0),
                    ).unwrap();
                    assert_eq!(columns, if version == 5 { 2 } else { 0 });
                } else {
                    let store = MemoryStore::open(&db).unwrap();
                    let old = store.get(&scope, &ids[0]).unwrap().unwrap();
                    assert_eq!(old.id, ids[0]);
                    assert_eq!(old.revision, 1);
                    assert_eq!(old.files, vec!["src/legacy.rs"]);
                    assert_eq!(old.concepts, vec!["storage"]);
                    assert_eq!(
                        old.source.unwrap().evidence.as_deref(),
                        Some("approved before upgrade")
                    );
                    let dependent = store.get(&scope, &ids[1]).unwrap().unwrap();
                    assert_eq!(dependent.relations[0].memory_id, ids[0]);
                    assert_eq!(
                        store.search(&scope, "SQLite", 5).unwrap().len(),
                        if version == 5 { 2 } else { 3 }
                    );
                    assert_eq!(store.status(&scope).unwrap().schema_version, 6);
                    drop(store);
                    // A second open must not repeat either migration.
                    assert!(MemoryStore::open(&db).is_ok());
                }
                let conn = Connection::open(&db).unwrap();
                assert_eq!(
                    conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get::<_, i64>(0))
                        .unwrap(),
                    3
                );
                assert_eq!(
                    conn.query_row("SELECT COUNT(*) FROM graph_relations", [], |r| r
                        .get::<_, i64>(0))
                        .unwrap(),
                    1
                );
                if version == 5 {
                    assert_eq!(
                        conn.query_row("SELECT branch FROM memories WHERE id=?", [&ids[2]], |r| {
                            r.get::<_, String>(0)
                        })
                        .unwrap(),
                        "feature/legacy"
                    );
                }
            }
        }
    }

    #[test]
    fn genuine_v090_fixture_preserves_user_tables_when_migrated_to_six() {
        fn snapshot(conn: &Connection) -> Vec<(&'static str, Vec<Vec<rusqlite::types::Value>>)> {
            [
                "memories",
                "memory_sources",
                "graph_entities",
                "graph_memberships",
                "graph_relations",
                "memory_branches",
                "memory_fts",
            ]
            .into_iter()
            .map(|table| {
                let mut query = conn
                    .prepare(&format!("SELECT * FROM {table} ORDER BY 1,2,3"))
                    .unwrap();
                let columns = query.column_count();
                let rows = query
                    .query_map([], |row| {
                        (0..columns)
                            .map(|column| row.get(column))
                            .collect::<rusqlite::Result<Vec<rusqlite::types::Value>>>()
                    })
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                (table, rows)
            })
            .collect()
        }

        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("from-0.9.0.sqlite3");
        std::fs::write(
            &db,
            include_bytes!("../../tests/fixtures/memory-v5.sqlite3"),
        )
        .unwrap();
        let conn = Connection::open(&db).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            5
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE branch IS NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM memories WHERE branch='fixture/legacy'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM memory_fts WHERE memory_fts MATCH 'SQLite'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        let before = snapshot(&conn);
        assert_eq!(before[4].1.len(), 1);
        drop(conn);
        drop(MemoryStore::open(&db).unwrap());
        let conn = Connection::open(&db).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            6
        );
        assert_eq!(snapshot(&conn), before);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM memory_fts WHERE memory_fts MATCH 'SQLite'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            0
        );
    }
}
