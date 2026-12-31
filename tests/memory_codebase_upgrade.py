"""0.9 package upgrade acceptance; invoked by memory_lifecycle_e2e --upgrade-package.

Run on a Windows host with no incompatible clients. A global runtime is a blocked
acceptance, never a successful substitute for update, uninstall or purge.
"""
from contextlib import closing
from hashlib import sha256
from http.server import HTTPServer
import json
import os
from pathlib import Path
import shutil
import sqlite3
import threading
import uuid

from memory_e2e import (LocalResponses, SessionTrial, assert_no_other_tools,
                        run_session, save_session_evidence)
from memory_lifecycle_e2e import Fixture, PACKAGE, project_counts
from memory_protocol import decode_result, require

BASELINE_SHA256 = "5dc9a0b3b03ef3742151b14fe098eee79081f69c22493aa6d6b3d57054e24ac2"


def snapshot(fixture, memories):
    with closing(sqlite3.connect(fixture.db)) as connection:
        graph = {table: sorted(connection.execute("SELECT * FROM " + table).fetchall())
                 for table in ("graph_entities", "graph_memberships", "graph_relations")}
        ids = tuple(memory["id"] for memory in memories.values())
        placeholders = ",".join("?" for _ in ids)
        rows = connection.execute("SELECT * FROM memories WHERE id IN (" + placeholders + ") ORDER BY id", ids).fetchall()
        sources = connection.execute("SELECT * FROM memory_sources WHERE memory_id IN (" + placeholders +
                                     ") ORDER BY memory_id", ids).fetchall()
        fts = connection.execute("SELECT * FROM memory_fts ORDER BY memory_id").fetchall()
    return {"memories": rows, "sources": sources, "fts": fts, "graph": graph}


def stage(fixture, package):
    if fixture.source_package.exists():
        preserved = fixture.market / ("preserved-source-" + uuid.uuid4().hex)
        fixture.source_package.rename(preserved)
    shutil.copytree(package, fixture.source_package)
    require(all((fixture.source_package / path.relative_to(package)).read_bytes() == path.read_bytes()
                for path in package.rglob("*") if path.is_file()), "Staging altered the package")


def preflight(fixture):
    # A real fresh schema makes lifecycle status enumerate the global guard.
    fixture.cli("status")
    value = fixture.lifecycle("status")
    fixture.write("preflight", value)
    return value


def save_pair(fixture):
    nonce = uuid.uuid4().hex
    decision = {"kind": "decision", "scope": "project", "title": "Política de respaldo del catálogo",
                "text": "Decidimos conservar el respaldo del catálogo durante 17 días. Comprobante " + nonce,
                "files": ["src/lib.rs"], "concepts": ["upgrade-storage"],
                "source": {"session_id": "upgrade-before", "event_id": "decision-" + nonce}}
    alpha = fixture.cli("save", data=decision)["memory"]
    dependent = fixture.cli("save", data={"kind": "constraint", "title": "Dependencia de almacenamiento",
        "text": "La migración conserva la decisión explícita de almacenamiento.",
        "files": ["src/lib.rs"], "relations": [{"memory_id": alpha["id"], "kind": "depends_on"}],
        "source": {"session_id": "upgrade-before", "event_id": "relation-" + nonce}})["memory"]
    beta = fixture.cli("save", project=fixture.projects["beta"], data={"kind": "decision",
        "title": "Proyecto vecino", "text": "Esta decisión pertenece exclusivamente al proyecto vecino.",
        "source": {"session_id": "upgrade-beta"}})["memory"]
    return {"alpha": alpha, "dependent": dependent, "beta": beta}, decision, nonce


def fresh_session(fixture, server, decision, nonce, label):
    trial = SessionTrial("b", decision, nonce)
    server.trial = trial
    arguments = [str(fixture.codex_exe), "exec", "--ephemeral", "--json", "--sandbox", "read-only",
                 "--disable", "hooks", "--disable", "code_mode", "--cd", str(fixture.project)]
    try:
        result = run_session(arguments, "Recupera mediante memory_search y memory_get la política de respaldo del catálogo.",
                             fixture.env, fixture.project, 90)
    except Exception:
        if trial.failure:
            raise trial.failure
        raise
    if trial.failure:
        raise trial.failure
    assert_no_other_tools(result, {"memory_search", "memory_get"})
    require(result["final"] == decision["text"] and len(trial.requests) == 3,
            "Fresh installed session did not retrieve the exact preserved decision")
    save_session_evidence(fixture.base, label, result)
    fixture.write("provider-" + label, trial.requests)
    return {"thread_id": result["thread_id"], "memory_id": trial.saved_id, "requests": len(trial.requests)}


def prepare_source(fixture):
    fixture.env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    for project in fixture.projects.values():
        (project / "src").mkdir()
        (project / "src/lib.rs").write_text("pub fn upgrade_catalog() {}\n", encoding="utf-8")
        for args in (("add", "--all"), ("commit", "-m", "synthetic upgrade source")):
            fixture.process(["git", "-C", project, "-c", "user.name=Fixture", "-c",
                "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "-c",
                "core.hooksPath=" + str(fixture.base / "no-hooks"), *args])


def code_reconstruction(fixture):
    from memory_codebase_incremental import semantic_snapshot
    first = fixture.cli("code", "index")
    require(first["state"] == "ready" and first["analyzed_files"] == 2, "Upgrade did not analyze Rust and JSON configuration")
    require(fixture.cli("code", "context", "upgrade_catalog")["results"][0]["path"] == "src/lib.rs",
            "Upgraded code search did not find the fixture symbol")
    require(fixture.cli("code", "index")["analyzed_files"] == 0, "Reindex reparsed unchanged source")
    project_id = fixture.cli("status")["status"]["project_id"]
    rebuilt = fixture.base / "rebuilt.sqlite3"
    fixture.process([fixture.binary, "--db", rebuilt, "--project", fixture.project, "code", "index"])
    require(semantic_snapshot(fixture.db, project_id) == semantic_snapshot(rebuilt, project_id),
            "Upgraded code facts differ from a clean reconstruction")
    return {"first_index": first, "unchanged_analyzed_files": 0, "clean_reconstruction_equal": True}


def purge_separate(binary, base, codex_exe):
    fixture = Fixture(base, binary, codex_exe)
    try:
        check = preflight(fixture)
        require(check["compatible"], "Separate-profile purge blocked by incompatible global clients")
        for project in fixture.projects.values():
            (project / ".codex/memory.json").write_text(json.dumps({"capture": {"enabled": True},
                "context": {"enabled": True}, "observer": {"enabled": False}}), encoding="utf-8")
        prepare_source(fixture)
        stage(fixture, PACKAGE)
        installed = fixture.installed(fixture.manage("Install"))
        memories, _, _ = save_pair(fixture)
        fixture.cli("code", "index")
        project_id = memories["alpha"]["project_id"]
        before_beta = fixture.rows(memories["beta"]["id"])
        actor = "purge-old-" + uuid.uuid4().hex
        fixture.worker("stop")
        fixture.hook(actor)
        with closing(sqlite3.connect(fixture.db)) as connection:
            require(connection.execute("SELECT COUNT(*) FROM codebase_jobs WHERE project_id=? AND requested=1",
                                       (project_id,)).fetchone()[0] == 1, "Purge lacks an old queued code job")
        client = fixture.open_mcp(installed)
        decode_result(fixture.call(client, "memory_get", {"id": memories["alpha"]["id"]}, session=actor))
        purged = fixture.manage("Purge", confirm=project_id)
        require(purged["lifecycle"]["automatic_blocked"], "Purge omitted its generation barrier")
        require(all(count == 0 for table, count in project_counts(fixture, project_id).items()
                    if table not in {"lifecycle_projects", "lifecycle_actors"}), "Purge left project rows")
        require(fixture.rows(memories["beta"]["id"]) == before_beta, "Purge erased the neighboring project")
        require(fixture.call(client, "memory_save", {"kind": "finding", "title": "Stale write",
            "text": "Must never resurrect."}, session=actor).get("isError"), "Purge admitted an old connection")
        fixture.close_mcp(client)
        fixture.hook(actor, "UserPromptSubmit", turn_id="old", prompt="upgrade_catalog")
        fixture.worker("start")
        fixture.worker("stop")
        require(fixture.cli("code", "status")["state"] == "blocked", "Old work republished a purged project")
        require(all(count == 0 for table, count in project_counts(fixture, project_id).items()
                    if table not in {"lifecycle_projects", "lifecycle_actors"}), "Old work resurrected erased rows")
        return {"passed": True, "profile": str(fixture.home), "purge": purged,
                "other_project_preserved": True, "old_code_job_removed": True, "old_actor_rejected": True}
    finally:
        require(not fixture.cleanup(), "Separate purge cleanup failed")


def verify_upgrade(binary, base, codex_exe, baseline):
    require(os.name == "nt", "The acceptance requires the real Windows package")
    old = json.loads((baseline / "bin/runtime.json").read_bytes())
    old_payload = baseline / "bin/runtime" / ("0.9.0-" + BASELINE_SHA256[:16]) / "cdx-mem.exe"
    require(old["version"] == "0.9.0" and old["memory_schema"] == 5 and old["sha256"] == BASELINE_SHA256 and
            sha256(old_payload.read_bytes()).hexdigest() == BASELINE_SHA256, "Frozen 0.9 package identity differs")
    current = json.loads((PACKAGE / "bin/runtime.json").read_bytes())
    require(current["version"] == "0.11.2" and current["memory_schema"] == 6 and
            current["context_schema"] == current["worker_protocol"] == 2 and
            sha256(binary.read_bytes()).hexdigest() == current["sha256"], "Candidate/package identity differs")
    report = {"suite": "memory_codebase_upgrade", "passed": False, "state": "running",
              "binary_sha256": current["sha256"], "baseline_sha256": BASELINE_SHA256,
              "real_model_inferences": 0, "auth_copied": False, "real_profile_touched": False, "groups": {}}
    with HTTPServer(("127.0.0.1", 0), LocalResponses) as server:
        fixture = Fixture(base, binary, codex_exe, mock_port=server.server_port)
        error = None
        server_started = False
        try:
            check = preflight(fixture)
            report["preflight"] = check
            baseline_probe = base / "baseline-preflight.sqlite3"
            for action in (("status",), ("lifecycle", "status")):
                checked = fixture.process([old_payload, "--db", baseline_probe, "--project", fixture.project, *action])
            baseline_check = json.loads(checked.stdout)["lifecycle"]
            fixture.write("baseline-preflight", baseline_check)
            report["baseline_preflight"] = baseline_check
            if not check["compatible"] or not baseline_check["compatible"]:
                report.update(state="blocked", blocked_by="global_incompatible_runtime",
                              pending=["install_0.9", "update_0.10", "fresh_session", "reconstruction",
                                       "worker_stop", "uninstall_preserves_database", "separate_profile_purge"])
            else:
                # Preflight owns a separate DB: 0.9 must create its actual schema itself.
                fixture.db.rename(fixture.base / "preflight.sqlite3")
                prepare_source(fixture)
                stage(fixture, baseline)
                installed_old = fixture.installed(fixture.manage("Install"))
                fixture.binary = Path(fixture.manage("Status")["runtimePath"])
                require(sha256(fixture.binary.read_bytes()).hexdigest() == BASELINE_SHA256,
                        "Native installation did not deploy the frozen 0.9 executable")
                memories, decision, nonce = save_pair(fixture)
                with closing(sqlite3.connect(fixture.db)) as connection:
                    require(connection.execute("PRAGMA user_version").fetchone()[0] == 5,
                            "0.9 did not create a schema 5 database")
                before = snapshot(fixture, memories)
                require(before["graph"]["graph_relations"], "0.9 relation fixture is empty")
                related = fixture.cli("related", "--id", memories["alpha"]["id"])
                threading.Thread(target=server.serve_forever, daemon=True).start()
                server_started = True
                prior = fresh_session(fixture, server, decision, nonce, "before-upgrade")
                fixture.worker("stop")
                stage(fixture, PACKAGE)
                updated = fixture.manage("Update")
                fixture.binary = Path(updated["runtimePath"])
                installed = fixture.installed(updated)
                require(installed != installed_old and updated["packageVersion"] == current["version"] and
                        sha256(fixture.binary.read_bytes()).hexdigest() == current["sha256"], "Update did not activate the candidate")
                require(snapshot(fixture, memories) == before, "Update changed memories or explicit graph relations")
                require(fixture.cli("related", "--id", memories["alpha"]["id"]) == related,
                        "Update changed explicit relationship retrieval")
                with closing(sqlite3.connect(fixture.db)) as connection:
                    require(connection.execute("PRAGMA user_version").fetchone()[0] == 6,
                            "Upgrade did not migrate the actual 0.9 database to schema 6")
                after = fresh_session(fixture, server, decision, nonce, "after-upgrade")
                require(prior["thread_id"] != after["thread_id"] and after["memory_id"] == memories["alpha"]["id"],
                        "Update reused a session or changed the recalled memory identity")
                report["groups"]["upgrade"] = {"passed": True, "update": updated, "before": prior, "after": after}
                report["groups"]["reconstruction"] = code_reconstruction(fixture)
                require(snapshot(fixture, memories) == before, "Code reconstruction changed memory/graph data")
                from memory_codebase_incremental import semantic_snapshot
                code_before = semantic_snapshot(fixture.db, memories["alpha"]["project_id"])
                require(fixture.worker("start")["running"], "Upgraded worker failed to start")
                stopped = fixture.worker("stop")
                require(not stopped["running"] and not stopped["lock_held"], "Upgraded worker did not stop")
                removed = fixture.manage("Uninstall")
                require(removed["dataPreserved"] and fixture.db.exists() and not installed.exists() and
                        snapshot(fixture, memories) == before and
                        semantic_snapshot(fixture.db, memories["alpha"]["project_id"]) == code_before,
                        "Uninstall did not preserve the database")
                report["groups"]["uninstall"] = {"passed": True, "worker_stopped": True, "uninstall": removed}
                purge_base = base / "separate-purge"
                purge_base.mkdir()
                report["groups"]["purge"] = purge_separate(binary, purge_base, codex_exe)
                report.update(passed=True, state="passed")
        except BaseException as caught:
            error = caught
            report.update(state="failed", failure={"type": type(caught).__name__, "message": str(caught)})
        finally:
            if server_started:
                server.shutdown()
            cleanup = fixture.cleanup()
            report["cleanup_passed"] = not cleanup
            if cleanup:
                report.update(passed=False, cleanup_errors=cleanup)
            fixture.write("result", report)
        if error:
            raise error
    return report
