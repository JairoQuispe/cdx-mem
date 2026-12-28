use super::*;
use crate::memory::model::{Memory, MemoryKind, RelationKind};
use tempfile::{TempDir, tempdir};

struct Fixture {
    _temp: TempDir,
    a: Scope,
    b: Scope,
    store: MemoryStore,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempdir().unwrap();
        std::fs::create_dir(temp.path().join("a")).unwrap();
        std::fs::create_dir(temp.path().join("b")).unwrap();
        let a = Scope::resolve(&temp.path().join("a")).unwrap();
        let b = Scope::resolve(&temp.path().join("b")).unwrap();
        let store = MemoryStore::open(&temp.path().join("memory.sqlite3")).unwrap();
        Self {
            _temp: temp,
            a,
            b,
            store,
        }
    }
    fn save(&mut self, input: SaveInput) -> Memory {
        self.store.save(&self.a, &input).unwrap()
    }
    fn related(&self, id: &str, depth: usize) -> RelatedResult {
        self.store
            .related(
                &self.a,
                &RelatedRequest {
                    id: Some(id.into()),
                    depth: Some(depth),
                    limit: Some(20),
                    ..Default::default()
                },
            )
            .unwrap()
    }
}

fn input(title: &str) -> SaveInput {
    SaveInput {
        title: title.into(),
        text: "Durable evidence supplied by the user.".into(),
        ..Default::default()
    }
}

fn dependency(id: &str) -> MemoryRelation {
    MemoryRelation {
        memory_id: id.into(),
        kind: RelationKind::DependsOn,
    }
}

#[test]
fn files_concepts_and_dependencies_are_persistent_and_explainable() {
    let mut f = Fixture::new();
    let certificate = f.save(SaveInput {
        concepts: vec![" Certificado  TLS ".into()],
        ..input("Certificate rotation")
    });
    let login = f.save(SaveInput {
        files: vec!["./src\\./auth.rs".into()],
        concepts: vec!["Autenticación".into()],
        relations: vec![dependency(&certificate.id)],
        ..input("Login gateway")
    });
    let code = f.save(SaveInput {
        files: vec!["src/auth.rs".into()],
        ..input("Gateway fallback")
    });
    assert_eq!(certificate.concepts, ["certificado tls"]);
    assert_eq!(login.relations, [dependency(&certificate.id)]);
    let result = f.related(&login.id, 1);
    assert_eq!(result.memories.len(), 2);
    let cert = result
        .memories
        .iter()
        .find(|m| m.memory.id == certificate.id)
        .unwrap();
    assert_eq!(cert.path[0].kind, "outgoing");
    assert_eq!(cert.path[0].value, "depends_on");
    let file = result
        .memories
        .iter()
        .find(|m| m.memory.id == code.id)
        .unwrap();
    assert_eq!(file.path[0].kind, "file");
    assert_eq!(file.path[0].value, "src/auth.rs");
    let incoming = f.related(&certificate.id, 1);
    assert_eq!(incoming.memories[0].memory.id, login.id);
    assert_eq!(incoming.memories[0].path[0].kind, "incoming");
    let by_concept = f
        .store
        .related(
            &f.a,
            &RelatedRequest {
                concept: Some("CERTIFICADO TLS".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(by_concept.memories[0].memory.id, certificate.id);
    let by_file = f
        .store
        .related(
            &f.a,
            &RelatedRequest {
                file: Some("./src/auth.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(by_file.memories.len(), 2);
    let path = f._temp.path().join("memory.sqlite3");
    let reopened = MemoryStore::open(&path).unwrap();
    assert_eq!(
        reopened
            .related(
                &f.a,
                &RelatedRequest {
                    id: Some(login.id),
                    ..Default::default()
                }
            )
            .unwrap()
            .memories
            .len(),
        2
    );
}

#[test]
fn hybrid_preserves_fts_ranking_and_adds_nonlexical_context_with_intersected_filters() {
    let mut f = Fixture::new();
    let target = f.save(SaveInput {
        kind: MemoryKind::Decision,
        concepts: vec!["tls".into()],
        ..input("Certificate rotation")
    });
    let intermediate = f.save(SaveInput {
        relations: vec![dependency(&target.id)],
        ..input("Transport settings")
    });
    let seed = f.save(SaveInput {
        kind: MemoryKind::Decision,
        relations: vec![dependency(&intermediate.id)],
        ..input("uniqueseed gateway")
    });
    let filter = MemoryFilter {
        kind: Some(MemoryKind::Decision),
        ..Default::default()
    };
    let lexical = f
        .store
        .search_filtered(&f.a, "uniqueseed", 5, &filter)
        .unwrap();
    let hybrid = f
        .store
        .search_hybrid_filtered(&f.a, "uniqueseed", 5, &filter)
        .unwrap();
    assert_eq!(
        serde_json::to_value(&hybrid.memories).unwrap(),
        serde_json::to_value(&lexical).unwrap()
    );
    assert_eq!(hybrid.memories[0].id, seed.id);
    assert_eq!(hybrid.related.len(), 1);
    assert_eq!(hybrid.related[0].memory.id, target.id);
    assert_eq!(hybrid.related[0].distance, 2);
    assert_eq!(hybrid.related[0].path.len(), 2);
    let entities = f
        .store
        .search_hybrid_filtered(&f.a, "TLS", 5, &MemoryFilter::default())
        .unwrap();
    assert!(entities.memories.is_empty());
    assert!(entities.related.iter().any(|m| m.memory.id == target.id));
    let excluded = f
        .store
        .search_hybrid_filtered(
            &f.a,
            "uniqueseed",
            5,
            &MemoryFilter {
                kind: Some(MemoryKind::Decision),
                file: Some("missing.rs".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(excluded.memories.is_empty() && excluded.related.is_empty());
}

#[test]
fn graph_writes_are_atomic_scoped_and_validate_untrusted_labels_and_targets() {
    let mut f = Fixture::new();
    let other = f
        .store
        .save(
            &f.b,
            &SaveInput {
                concepts: vec!["private".into()],
                ..input("Other project")
            },
        )
        .unwrap();
    assert!(
        f.store
            .save(
                &f.a,
                &SaveInput {
                    concepts: vec!["uncommitted".into()],
                    relations: vec![dependency(&other.id)],
                    ..input("Reject cross project")
                }
            )
            .is_err()
    );
    assert_eq!(f.store.status(&f.a).unwrap().active, 0);
    assert_eq!(f.store.status(&f.a).unwrap().graph.concepts, 0);
    assert!(
        f.store
            .related(
                &f.a,
                &RelatedRequest {
                    id: Some(other.id.clone()),
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert!(
        f.store
            .related(
                &f.a,
                &RelatedRequest {
                    concept: Some("private".into()),
                    ..Default::default()
                }
            )
            .unwrap()
            .memories
            .is_empty()
    );
    for concepts in [
        vec![" ".into()],
        vec!["á".repeat(49)],
        vec!["token=very-secret".into()],
        vec!["AKIA1234567890123456".into()],
        vec!["a\nb".into()],
        vec!["x".into(); 9],
    ] {
        assert!(
            f.store
                .save(
                    &f.a,
                    &SaveInput {
                        concepts,
                        ..input("Invalid label")
                    }
                )
                .is_err()
        );
    }
    assert_eq!(f.store.status(&f.a).unwrap().active, 0);
    f.save(SaveInput {
        concepts: vec!["private".into()],
        ..input("Local memory")
    });
    assert!(
        f.store
            .conn
            .execute(
                "INSERT INTO graph_memberships VALUES (?,?,'concept','private')",
                params![f.a.id(), other.id]
            )
            .is_err()
    );
    assert!(f.store.related(&f.a, &RelatedRequest::default()).is_err());
    assert!(
        f.store
            .related(
                &f.a,
                &RelatedRequest {
                    file: Some("x".into()),
                    concept: Some("x".into()),
                    ..Default::default()
                }
            )
            .is_err()
    );
    for depth in [0, 3, usize::MAX] {
        assert!(
            f.store
                .related(
                    &f.a,
                    &RelatedRequest {
                        concept: Some("x".into()),
                        depth: Some(depth),
                        ..Default::default()
                    }
                )
                .is_err()
        );
    }
}

#[test]
fn corrections_follow_target_versions_and_forget_removes_edges_and_orphan_labels() {
    let mut f = Fixture::new();
    let old = f.save(SaveInput {
        concepts: vec!["obsolete".into()],
        ..input("Old certificate")
    });
    let owner = f.save(SaveInput {
        relations: vec![dependency(&old.id)],
        ..input("Authentication")
    });
    let new = f
        .store
        .update(
            &f.a,
            &old.id,
            &SaveInput {
                concepts: vec!["current".into()],
                ..input("Renewed certificate")
            },
        )
        .unwrap();
    assert_eq!(f.related(&owner.id, 1).memories[0].memory.id, new.id);
    assert_eq!(
        f.store.get(&f.a, &owner.id).unwrap().unwrap().relations[0].memory_id,
        new.id
    );
    assert!(
        f.store
            .related(
                &f.a,
                &RelatedRequest {
                    concept: Some("obsolete".into()),
                    ..Default::default()
                }
            )
            .unwrap()
            .memories
            .is_empty()
    );
    f.store.forget(&f.a, &old.id).unwrap();
    assert!(f.related(&owner.id, 2).memories.is_empty());
    assert!(
        f.store
            .get(&f.a, &owner.id)
            .unwrap()
            .unwrap()
            .relations
            .is_empty()
    );
    let graph = f.store.status(&f.a).unwrap().graph;
    assert_eq!(
        (graph.concepts, graph.memberships, graph.relations),
        (0, 0, 0)
    );
    assert!(
        f.store
            .save(
                &f.a,
                &SaveInput {
                    relations: vec![dependency(&new.id)],
                    ..input("Cannot link a forgotten target")
                }
            )
            .is_err()
    );
    assert!(
        f.store
            .conn
            .query_row(
                "SELECT count(*) FROM graph_entities WHERE name IN ('obsolete','current')",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap()
            == 0
    );
}

#[test]
fn dense_shared_entities_and_cycles_have_bounded_work_and_unique_paths() {
    let mut f = Fixture::new();
    let mut ids = Vec::new();
    for i in 0..10 {
        let saved = f.save(SaveInput {
            concepts: (0..8).map(|j| format!("concept {j}")).collect(),
            files: (0..8).map(|j| format!("src/{j}.rs")).collect(),
            ..input(&format!("Dense {i}"))
        });
        ids.push(saved.id);
    }
    let result = f.related(&ids[0], 2);
    assert_eq!(result.memories.len(), 9);
    assert_eq!(result.examined_edges, MAX_EDGES);
    assert!(result.truncated);
    assert_eq!(
        result
            .memories
            .iter()
            .map(|m| &m.memory.id)
            .collect::<BTreeSet<_>>()
            .len(),
        9
    );
    assert!(
        result
            .memories
            .iter()
            .all(|m| m.path.len() <= 2 && m.distance == m.path.len())
    );
    assert!(
        f.store
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap()
            == "ok"
    );
    assert!(
        f.store
            .conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_none()
    );
}

#[test]
fn empty_graph_fields_preserve_legacy_fingerprints_and_redacted_paths_do_not_link() {
    let mut f = Fixture::new();
    let saved = f.save(SaveInput {
        title: "plain".into(),
        text: "original".into(),
        ..Default::default()
    });
    let legacy = br#"{"kind":"finding","title":"plain","text":"original","files":[],"source":null,"redacted":false}"#;
    let fingerprint: Vec<u8> = f
        .store
        .conn
        .query_row(
            "SELECT request_hash FROM memories WHERE id=?",
            [&saved.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fingerprint, blake3::hash(legacy).as_bytes());
    let first = f.save(SaveInput {
        files: vec!["token=secret-value".into()],
        ..input("Redacted first")
    });
    let second = f.save(SaveInput {
        files: vec!["token=secret-value".into()],
        ..input("Redacted second")
    });
    assert!(first.redacted && second.redacted);
    assert!(f.related(&first.id, 1).memories.is_empty());
    assert!(
        f.save(SaveInput {
            files: vec!["./".into()],
            ..input("Legacy directory reference")
        })
        .concepts
        .is_empty()
    );
}

#[test]
fn v3_backfill_preserves_fts_and_rolls_back_graph_ddl_on_invalid_legacy_json() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("v3.sqlite3");
    let mut conn = Connection::open(&db).unwrap();
    conn.execute_batch(super::super::SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO projects VALUES ('a','root','canonical_worktree',1)",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO memories VALUES('mem_00000000000000000000000000000001','a','decision','Original','Preserve SQLite','[\"./src/./old.rs\"]',1,1,1,NULL,'mem_00000000000000000000000000000001','active',X'01',0)", []).unwrap();
    conn.pragma_update(None, "user_version", 3).unwrap();
    {
        let tx = conn.transaction().unwrap();
        migrate(&tx).unwrap();
        assert_eq!(
            tx.query_row("SELECT name FROM graph_entities", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "src/old.rs"
        );
        assert_eq!(
            tx.query_row(
                "SELECT count(*) FROM memory_fts WHERE memory_fts MATCH 'SQLite'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        // Dropping the transaction also rolls back every graph table and index.
    }
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name LIKE 'graph_%'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    conn.execute("UPDATE memories SET files='invalid-json'", [])
        .unwrap();
    {
        let tx = conn.transaction().unwrap();
        assert!(migrate(&tx).is_err());
    }
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        3
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name LIKE 'graph_%'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    conn.execute("UPDATE memories SET files='[\"./src/./old.rs\"]'", [])
        .unwrap();
    let tx = conn.transaction().unwrap();
    migrate(&tx).unwrap();
    tx.pragma_update(None, "user_version", 4).unwrap();
    tx.commit().unwrap();
    drop(conn);
    let reopened = Connection::open(&db).unwrap();
    assert_eq!(
        reopened
            .query_row("SELECT name FROM graph_entities", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "src/old.rs"
    );
    assert_eq!(
        reopened
            .query_row("SELECT text FROM memories", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "Preserve SQLite"
    );
    assert_eq!(
        reopened
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        4
    );
}

#[test]
fn project_purge_removes_its_graph_and_preserves_other_projects_shared_labels() {
    let mut f = Fixture::new();
    let target = f.save(SaveInput {
        concepts: vec!["shared".into()],
        files: vec!["src/shared.rs".into()],
        ..input("A target")
    });
    f.save(SaveInput {
        relations: vec![dependency(&target.id)],
        ..input("A owner")
    });
    let other = f
        .store
        .save(
            &f.b,
            &SaveInput {
                concepts: vec!["shared".into()],
                files: vec!["src/shared.rs".into()],
                ..input("B target")
            },
        )
        .unwrap();
    let before = serde_json::to_value(f.store.status(&f.b).unwrap().graph).unwrap();
    let tx = f.store.conn.transaction().unwrap();
    let counts = purge(&tx, &f.a).unwrap();
    assert_eq!(counts["graph_relations"], 1);
    tx.commit().unwrap();
    let a = f.store.status(&f.a).unwrap().graph;
    assert_eq!(
        (a.files, a.concepts, a.memberships, a.relations),
        (0, 0, 0, 0)
    );
    assert_eq!(
        serde_json::to_value(f.store.status(&f.b).unwrap().graph).unwrap(),
        before
    );
    assert_eq!(
        f.store.get(&f.b, &other.id).unwrap().unwrap().concepts,
        ["shared"]
    );
}
