"""Real Windows junction isolation and direct native-hook fail-open, without a model.

The connection-local SQLITE_FULL test lives in capture_store.rs. It does not
claim physical-volume ENOSPC or an end-to-end hook running on a full volume.
"""

import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import uuid

from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, memory_record, require
from memory_worker import json_command


def native_hook(binary, db, bound_project, event, env):
    result = subprocess.run(
        [str(binary), "--db", str(db), "--project", str(bound_project), "hook"],
        input=json.dumps(event, ensure_ascii=False), capture_output=True,
        text=True, encoding="utf-8", errors="strict", cwd=bound_project,
        env=env, timeout=8,
    )
    require(result.returncode == 0, "A hook interrupted the original operation")
    return json.loads(result.stdout)


def prompt(project, session):
    return {
        "hook_event_name": "UserPromptSubmit", "session_id": session,
        "cwd": str(project), "turn_id": "junction-turn",
        "event_id": "junction-event-" + session,
        "prompt": "What is the junction policy code?",
    }


def verify(binary, artifacts):
    require(os.name == "nt", "This test requires a real Windows junction")
    require(binary.is_file(), "Build the memory executable before this test")
    base = artifacts / ("run-" + uuid.uuid4().hex)
    base.mkdir(parents=True)
    project_a, project_b = base / "project-a", base / "project-b"
    for project in (project_a, project_b):
        (project / ".git").mkdir(parents=True)
    alias = base / "project-a-junction"
    env = safe_mock_environment(base, 1)
    env.update(PLUGIN_DATA="", CDX_MEM_OBSERVER="", CDX_MEM_WORKER_BACKGROUND="")
    db = base / "memory.sqlite3"
    creation = subprocess.run(
        ["cmd.exe", "/d", "/c", "mklink", "/J", str(alias), str(project_a)],
        capture_output=True, text=True, errors="replace", env=env, timeout=8,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    require(creation.returncode == 0, "Could not create the isolated Windows junction")
    try:
        tag = os.lstat(alias).st_reparse_tag
        require(tag == stat.IO_REPARSE_TAG_MOUNT_POINT, "Fixture is not a junction reparse point")
        require(os.path.samefile(alias, project_a), "Junction does not reference the owned project")
        identity_a = json_command(binary, db, project_a, "status", env=env)["status"]["project_id"]
        identity_alias = json_command(binary, db, alias, "status", env=env)["status"]["project_id"]
        identity_b = json_command(binary, db, project_b, "status", env=env)["status"]["project_id"]
        require(identity_a == identity_alias and identity_a != identity_b,
                "Windows alias identity or project isolation changed")
        json_command(binary, db, project_a, "worker", "stop", env=env)
        marker = "JUNCTION-CODE-7494"
        saved = memory_record(json_command(binary, db, project_a, "save", input_data={
            "kind": "decision", "title": "Junction policy code",
            "text": "The confirmed junction policy code is " + marker + ".",
            "idempotency_key": "junction-policy-code",
        }, env=env))
        alias_hits = json_command(binary, db, alias, "search", "junction policy", env=env)["memories"]
        require(any(hit["id"] == saved["id"] for hit in alias_hits), "Junction lost its project's memory")
        require(json_command(binary, db, project_b, "search", "junction policy", env=env)["memories"] == [],
                "Project B searched project A's memory")
        alias_context = native_hook(binary, db, alias, prompt(alias, "alias-session"), env)
        context = alias_context.get("hookSpecificOutput", {}).get("additionalContext", "")
        require(marker in context and identity_a in context, "Junction did not receive its own automatic context")
        b_context = native_hook(binary, db, project_b, prompt(project_b, "b-session"), env)
        require(b_context == {}, "Project B received foreign automatic context")
        mismatch = native_hook(binary, db, project_a, prompt(project_b, "forged-session"), env)
        require(mismatch == {}, "Mismatched hook scope did not fail open without context")
        with closing(sqlite3.connect(db)) as conn, conn:
            rows = conn.execute(
                "SELECT project_id,session_id FROM capture_events ORDER BY seq"
            ).fetchall()
            require(rows == [(identity_a, "alias-session"), (identity_b, "b-session")],
                    "Mismatched hook persisted an event or alias capture changed scope")
            require(conn.execute("PRAGMA integrity_check").fetchone()[0] == "ok", "Database integrity failed")
            require(conn.execute("PRAGMA foreign_key_check").fetchall() == [], "Foreign-key integrity failed")
        require(json_command(binary, db, project_a, "get", saved["id"], env=env)["memory"]["text"]
                == saved["text"], "Isolation checks changed the original evidence")
        report = {
            "binary": str(binary), "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
            "fixture": str(base), "junction_reparse_tag": tag,
            "project_a": identity_a, "project_alias": identity_alias, "project_b": identity_b,
            "checks": ["real_windows_junction", "same_directory_identity", "distinct_project_identity",
                       "alias_search", "cross_project_search_isolation", "alias_automatic_context",
                       "cross_project_context_isolation", "mismatched_scope_hook_fail_open",
                       "no_mismatched_event_persisted", "evidence_unchanged", "integrity_and_foreign_keys"],
            "limits": ["Direct native hook; no Codex dispatcher or desktop UI exercised.",
                       "SQLITE_FULL is tested separately with a connection-local page limit, not physical-volume ENOSPC."],
        }
    finally:
        # Remove only our verified junction, never recursively delete its target.
        require(alias.parent.resolve() == base.resolve(), "Junction cleanup escaped its fixture")
        require(os.lstat(alias).st_reparse_tag == stat.IO_REPARSE_TAG_MOUNT_POINT
                and os.path.samefile(alias, project_a), "Junction changed before cleanup")
        os.rmdir(alias)
    require(not os.path.lexists(alias), "Junction cleanup did not finish")
    report["junction_removed"] = True
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path, default=ROOT / "target/memory-phase7/reliability")
    args = parser.parse_args()
    artifacts = args.artifacts.resolve()
    artifacts.mkdir(parents=True, exist_ok=True)
    report = verify(args.binary.resolve(), artifacts)
    (artifacts / "result.json").write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
