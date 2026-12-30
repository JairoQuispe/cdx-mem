"""Small CLI/MCP/hook/incremental smoke; no models or scale corpus."""
from contextlib import closing
from hashlib import sha256
import json
import os
import re
import sqlite3
import subprocess
import time

from memory_codebase_autocontext import POLICY
from memory_codebase_incremental import semantic_snapshot
from memory_e2e import safe_mock_environment
from memory_lifecycle_e2e import metadata
from memory_progressive import INTERNAL, PUBLIC
from memory_protocol import McpClient, decode_result, initialize_project, require
from memory_worker import json_command, worker_state


def verify(binary, base):
    base.mkdir()
    env = safe_mock_environment(base, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    project, db = base / "project", base / "memory.sqlite3"
    initialize_project(project)
    (project / ".codex").mkdir()
    (project / ".codex/memory.json").write_text(json.dumps(POLICY), encoding="utf-8")
    (project / "src").mkdir()
    sources = {"lib.rs": "pub mod a; pub mod b; pub fn smoke_route() { a::smoke_left(); b::smoke_right(); }\n",
               "a.rs": "pub fn smoke_left() {}\n", "b.rs": "pub fn smoke_right() {}\n"}
    for name, text in sources.items():
        (project / "src" / name).write_text(text, encoding="utf-8")
    for arguments in (("add", "--all"), ("commit", "-m", "small smoke source")):
        result = subprocess.run(["git", "-C", str(project), "-c", "user.name=Fixture", "-c",
            "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "-c",
            "core.hooksPath=" + str(base / "no-hooks"), *arguments], env=env,
            capture_output=True, text=True, encoding="utf-8", timeout=30)
        require(result.returncode == 0, "Could not commit smoke source")
    call = lambda *args: json_command(binary, db, project, *args, env=env, timeout=30)
    indexes = [call("code", "index"), call("code", "index")]
    for number, name in enumerate(sources):
        with (project / "src" / name).open("a", encoding="utf-8") as output:
            output.write(f"pub fn smoke_changed_{number}() {{}}\n")
    indexes.extend((call("code", "index"), call("code", "index")))
    require([value["analyzed_files"] for value in indexes] == [3, 0, 3, 0], "Small incremental 0/3 smoke failed")
    native = call("code", "context", "smoke_route")
    actor = "phase6-smoke"
    try:
        with McpClient(binary, db, project, require_host_scope=True, env=env) as client:
            require({tool["name"] for tool in client.request("tools/list")["tools"]} == PUBLIC | INTERNAL,
                    "Smoke public MCP catalog changed")
            invoke = lambda name, args: decode_result(client.call_result(name, args, metadata=metadata(project, actor)))
            explicit = invoke("memory_code", {"action": "context", "query": "smoke_route"})
            require(native["results"] == explicit["results"] and explicit["results"] and
                    explicit["analyzed_files"] == 0, "Smoke CLI/MCP selection differs")
            hook = lambda kind, **extra: invoke("hook_event", {"event": {"hook_event_name": kind,
                "session_id": actor, "cwd": str(project), **extra}})
            hook("SessionStart", source="startup")
            require(worker_state(call("worker", "start"))["running"], "Smoke worker did not start")
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                with closing(sqlite3.connect(db, timeout=0.2)) as connection:
                    ready = connection.execute("SELECT EXISTS(SELECT 1 FROM codebase_sessions a JOIN codebase_jobs j "
                        "ON j.project_id=a.project_id JOIN codebase_state s ON s.project_id=j.project_id "
                        "JOIN codebase_context_state c ON c.project_id=s.project_id AND c.generation=s.generation "
                        "WHERE a.session_id=? AND j.phase='ready' AND j.requested=0 AND j.next_scan>? AND c.truncated=0)",
                        (actor, time.time_ns() // 1000000)).fetchone()[0]
                if ready:
                    break
                time.sleep(0.025)
            require(ready, "Smoke automatic index did not become ready")
            prompt = hook("UserPromptSubmit", turn_id="smoke-turn", prompt="smoke_route")
            text = prompt.get("hookSpecificOutput", {}).get("additionalContext", "")
            blocks = [json.loads(match.group(1)) for match in re.finditer(r"<cdx-mem-context>\s*(.*?)\s*</cdx-mem-context>", text, re.S)]
            hints = [hint for block in blocks for hint in block.get("code_hints", [])]
            require(any(hint["path"] == "src/lib.rs" and hint["symbol"].endswith("smoke_route") for hint in hints),
                    "Smoke hook did not inject its positive code hint")
            with closing(sqlite3.connect(db)) as connection:
                before_epoch = connection.execute("SELECT epoch FROM context_sessions WHERE session_id=? AND agent_id=''", (actor,)).fetchone()[0]
            hook("PreCompact", turn_id="compact", trigger="manual")
            hook("PostCompact", turn_id="compact", trigger="manual")
            compact = hook("SessionStart", source="compact")
            require("code_hints" not in json.dumps(compact), "Compaction replayed transient code hints")
            with closing(sqlite3.connect(db)) as connection:
                require(connection.execute("SELECT epoch FROM context_sessions WHERE session_id=? AND agent_id=''", (actor,)).fetchone()[0] == before_epoch + 1,
                        "Smoke compaction did not advance exactly one epoch")
            hook("SessionEnd", reason="other")
        project_id = call("status")["status"]["project_id"]
        rebuilt = base / "rebuilt.sqlite3"
        json_command(binary, rebuilt, project, "code", "index", env=env, timeout=30)
        require(semantic_snapshot(db, project_id) == semantic_snapshot(rebuilt, project_id),
                "Small incremental facts differ from a clean rebuild")
    finally:
        stopped = worker_state(call("worker", "stop"))
        require(not stopped["running"] and not stopped["lock_held"], "Smoke worker did not stop")
    return {"passed": True, "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
            "checks": ["mcp_catalog_and_cli_equivalence", "positive_hook_rpc",
                       "compaction_epoch_without_code_hint_replay", "incremental_0_and_3", "clean_rebuild_equal"],
            "analyzed_files": [value["analyzed_files"] for value in indexes], "model_calls": 0}
