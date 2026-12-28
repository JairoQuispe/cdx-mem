"""Rebrand compatibility against an immutable previous executable, in a temporary profile."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess

from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, McpClient, initialize_project, require
from memory_retrieval_corpus import additional_context


def verify(binary, previous, base):
    env = safe_mock_environment(base, 1)
    env = {k: v for k, v in env.items() if not k.startswith(("CDX_MEM_", "CODEX_MEMORY_"))}
    project = base / "project"
    initialize_project(project)
    old_db = Path(env["CODEX_HOME"]) / "memory/codex-memory/memory.sqlite3"
    new_db = Path(env["CODEX_HOME"]) / "memory/cdx-mem/memory.sqlite3"

    def cli(*args, executable=binary, settings=env, body=None, expected=0):
        result = subprocess.run([str(executable), "--project", str(project), *map(str, args)],
                                input=json.dumps(body, ensure_ascii=False) if body is not None else None,
                                text=True, encoding="utf-8", capture_output=True, env=settings, timeout=15)
        require(result.returncode == expected, f"CLI failed: {result.stderr}")
        return json.loads(result.stdout) if expected == 0 else result

    decision = {"kind": "decision", "title": "Conservar la memoria al renombrar", "text": "Mantener los identificadores de proyecto y recuerdo.",
                "files": ["src/memory/scope.rs"], "concepts": ["continuidad"], "source": {"session_id": "before-rename", "evidence": "Decisión confirmada en la prueba."}, "idempotency_key": "rename-decision"}
    old = cli("save", executable=previous, body=decision)["memory"]
    require(old_db.is_file() and not new_db.exists(), "Previous executable did not use its original namespace")
    current = cli("save", body=decision)["memory"]
    require(current == old, "Rebrand changed scope, saved ID, provenance or idempotency")
    require(cli("get", old["id"])["memory"] == old, "Default database did not reuse the previous store")
    require(cli("search", "renombrar")["memories"][0]["id"] == old["id"], "Previous memory is not searchable")
    pending = cli("save", executable=previous, body={"kind": "pending", "title": "Validar el nombre nuevo", "text": "Comprobar cdx-mem sin duplicar recuerdos.",
                  "source": {"session_id": "before-rename", "evidence": "Siguiente paso de la prueba."}, "concepts": ["continuidad"],
                  "relations": [{"memory_id": old["id"], "kind": "depends_on"}]})["memory"]
    related = cli("related", "--id", pending["id"])
    require(old["id"] in json.dumps(related), "Existing graph link was lost")

    with McpClient(previous, old_db, project, env=env):
        refused = cli("lifecycle", "prepare-update", expected=1)
        require("Close memory clients" in refused.stderr or "Close unverified legacy" in refused.stderr,
                "New name bypassed the previous-runtime maintenance guard")
    prepared = cli("lifecycle", "prepare-update")["lifecycle"]["token"]
    cli("lifecycle", "activate", "--token", prepared)
    require(cli("get", pending["id"])["memory"]["source"]["session_id"] == "before-rename", "Maintenance changed provenance")

    event = {"cwd": str(project), "hook_event_name": "SessionStart", "source": "startup", "session_id": "rename-check"}
    for key in ("CONTEXT", "CAPTURE"):
        require(not additional_context(cli("hook", body=event, settings={**env, "CODEX_MEMORY_" + key: "0"})), "Legacy opt-out was ignored")
    allowed = cli("hook", body=event, settings={**env, "CODEX_MEMORY_CONTEXT": "0", "CDX_MEM_CONTEXT": "1"})
    require(pending["id"] in additional_context(allowed) and '"source":"cdx-mem"' in additional_context(allowed), "New setting did not override the legacy alias")
    require(cli("get", old["id"], settings={**env, "CODEX_MEMORY_DB": str(old_db)})["memory"] == old, "Legacy database override was ignored")
    other = base / "explicit.sqlite3"
    cli("status", settings={**env, "CDX_MEM_DB": str(other), "CODEX_MEMORY_DB": str(old_db)})
    require(other.exists(), "New database override did not take precedence")
    cli("--db", new_db, "status")
    missing = cli("get", old["id"], expected=1)
    require("no encontrada" in missing.stderr.lower(), "Existing new namespace was overridden by the previous store")
    with sqlite3.connect(old_db) as c:
        require(c.execute("select count(*) from memories").fetchone()[0] == 2, "Rebrand duplicated or removed existing memories")
        require(c.execute("pragma integrity_check").fetchone()[0] == "ok" and not c.execute("pragma foreign_key_check").fetchall(), "Existing store integrity failed")
    return {"passed": True, "checks": ["stable_project_and_memory_ids", "idempotency", "previous_default_database", "existing_graph_and_provenance",
            "previous_process_guard", "legacy_optouts", "new_variable_precedence", "new_database_precedence", "sqlite_integrity"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--previous-binary", type=Path, required=True)
    parser.add_argument("--artifacts", type=Path, required=True)
    args = parser.parse_args()
    args.artifacts.mkdir(parents=True, exist_ok=False)
    report = verify(args.binary.resolve(strict=True), args.previous_binary.resolve(strict=True), args.artifacts.resolve())
    (args.artifacts / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
