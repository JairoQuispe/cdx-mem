"""Phase 5 fixtures for memory_context_e2e's real local Responses requests.

Synthetic development sources only; no reserved Phase 0 evaluation corpus.
Run the native suite through memory_context_e2e.py after building its package.
"""
import argparse
from contextlib import closing
import copy
import difflib
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid

from memory_protocol import McpClient, decode_result, require
from memory_retrieval_corpus import additional_context
from memory_worker import worker_state


QUERY = "organizar ventanas nocturnas"
ANCHOR = "src/phase5_anchor.rs"
ROUTES = [f"src/phase5_{letter}.rs" for letter in "abcd"]
POLICY = {"capture": {"enabled": True}, "context": {"enabled": True}, "observer": {"enabled": False}}
READY_WAITER = '''from contextlib import closing
import json, pathlib, sqlite3, sys, time
event = json.load(sys.stdin)
database = pathlib.Path(sys.argv[1]).resolve(strict=True)
deadline = time.monotonic() + 12
def trace(kind):
    with pathlib.Path(sys.argv[2]).open("a", encoding="utf-8") as output:
        output.write(json.dumps({"kind":kind,"session_id":event["session_id"],"wall_ms":time.time_ns()//1000000,"elapsed_ms":(time.monotonic()-(deadline-12))*1000})+"\\n")
trace("start")
while time.monotonic() < deadline:
    try:
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=0.025)) as connection:
            ready = connection.execute("SELECT EXISTS(SELECT 1 FROM codebase_sessions a JOIN codebase_jobs j ON j.project_id=a.project_id JOIN codebase_state s ON s.project_id=j.project_id JOIN codebase_context_state c ON c.project_id=s.project_id AND c.generation=s.generation WHERE a.session_id=? AND j.phase='ready' AND j.requested=0 AND j.next_scan>? AND c.truncated=0)", (event["session_id"], time.time_ns() // 1000000)).fetchone()[0]
        if ready:
            trace("ready")
            print("{}")
            break
    except sqlite3.OperationalError:
        pass
    time.sleep(0.025)
else:
    trace("timeout")
    raise SystemExit("The synthetic fixture index did not become ready")
'''


def verify_codebase_autocontext(binary, db, project, env, session, hook_path, call):
    checks, evidence = [], {}
    config = project / ".codex/memory.json"
    original = config.read_bytes()
    require(hook_path.resolve().is_relative_to(project.parent.resolve()), "Readiness hook must stay in the disposable profile")
    original_hooks = hook_path.read_bytes()
    waiting = False
    policy = copy.deepcopy(POLICY)
    readiness_trace = project.parent / "phase5-ready-events.jsonl"
    git_env = {**env, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}

    def configure(value):
        encoded = json.dumps(value, ensure_ascii=False).encode("utf-8")
        if config.read_bytes() != encoded:
            config.write_bytes(encoded)

    def write_hooks(value):
        # Replace the fixture entry so an installation hardlink cannot alter source hooks.
        temporary = hook_path.with_name("phase5-hooks-" + uuid.uuid4().hex + ".json")
        temporary.write_bytes(value)
        temporary.replace(hook_path)

    def stop():
        state = worker_state(call("worker", "stop"))
        require(not state["running"] and not state["lock_held"], "Phase 5 worker did not stop")

    def index():
        stop()
        result = call("code", "index")
        require(result["state"] == "ready", "Phase 5 fixture index is not ready")
        if waiting:
            require(worker_state(call("worker", "start"))["running"], "Fixture readiness waiter has no live worker")
        return result

    def ready_waiter():
        nonlocal waiting
        from memory_capture_e2e import powershell_literal
        script = project.parent / "phase5-ready-hook.py"
        script.write_text(READY_WAITER, encoding="utf-8")
        hooks = json.loads(original_hooks)
        command = "& " + " ".join(powershell_literal(value) for value in (sys.executable, "-I", "-B", script, db, readiness_trace))
        hooks["hooks"]["SessionStart"][0]["hooks"].append({"type": "command", "command": command,
            "commandWindows": command, "timeout": 15, "additionalContextLimit": 0})
        replacement = json.dumps(hooks, ensure_ascii=False, indent=2) + "\n"
        write_hooks(replacement.encode("utf-8"))
        require(json.loads(hook_path.read_bytes()) == hooks and script.read_text(encoding="utf-8") == READY_WAITER,
                "The reviewed readiness fixture changed")
        review = {"script_sha256": sha256(script.read_bytes()).hexdigest(),
            "original_hooks_sha256": sha256(original_hooks).hexdigest(), "fixture_hooks_sha256": sha256(hook_path.read_bytes()).hexdigest(),
            "purpose": "Wait for the real SessionStart queue to finish before native UserPromptSubmit; no hook_event replacement.",
            "diff": "".join(difflib.unified_diff(original_hooks.decode("utf-8").splitlines(True), replacement.splitlines(True), fromfile="installed", tofile="fixture"))}
        (project.parent / "phase5-hook-review.json").write_text(json.dumps(review, ensure_ascii=False, indent=2), encoding="utf-8")
        evidence["ready_precondition"] = review
        evidence["ready_precondition"]["events"] = str(readiness_trace)
        waiting = True
        require(worker_state(call("worker", "start"))["running"], "Phase 5 fixture worker did not start")

    def snapshot():
        with closing(sqlite3.connect(db, timeout=1)) as connection:
            return {table: connection.execute(query).fetchall() for table, query in {
                "jobs": "SELECT project_id,phase,requested,request_seq,consumed_seq FROM codebase_jobs ORDER BY project_id",
                "sessions": "SELECT project_id,session_id,active_until FROM codebase_sessions ORDER BY project_id,session_id",
                "hints": "SELECT project_id,path,request_seq FROM codebase_hints ORDER BY project_id,path",
            }.items()}

    def probe(name, prompt, *, settings=None, event_env=None, **code):
        configure(policy if settings is None else settings)
        return session("code-" + name, "code", prompt, code={**code, **ready_fields()}, event_env=event_env)

    def ready_fields():
        return {"ready_trace": readiness_trace, "ready_after_ms": time.time_ns() // 1_000_000} if waiting else {}

    try:
        configure(policy)
        source = project / "src"
        source.mkdir(exist_ok=True)
        for relative in ROUTES:
            (project / relative).write_text('pub fn phase5_route() { let _ = "PHASE5_BODY_NEVER_CONTEXT"; }\n', encoding="utf-8")
        (project / ANCHOR).write_text("pub fn anchor_route() {}\n", encoding="utf-8")
        (source / "limón.rs").write_text("pub fn unicode_probe_zafiro() {}\n", encoding="utf-8")
        (source / "lib.rs").write_text("".join(f"pub mod {Path(path).stem};\n" for path in [*ROUTES, ANCHOR, "src/limón.rs"]), encoding="utf-8")
        for arguments in (("add", "--all"), ("commit", "-m", "Synthetic phase5 automatic context fixture")):
            completed = subprocess.run(["git", "-C", str(project), "-c", "user.name=Fixture",
                "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false",
                "-c", "core.hooksPath=" + str(project.parent / "no-hooks"), *arguments],
                env=git_env, capture_output=True, text=True, encoding="utf-8", timeout=30)
            require(completed.returncode == 0, "Could not commit the synthetic Phase 5 fixture")
        evidence["initial_index"] = index()
        project_id = call("status")["status"]["project_id"]
        probe("fresh-queued-without-wait", "phase5_route", hints=False)
        checks.append("fresh_queued_snapshot_omitted_without_wait")
        ready_waiter()
        a, exact = probe("exact-new", "phase5_route", count=3, symbol="phase5_route", reason="exact_match")
        b, repeated = probe("second-new", "phase5_route", count=3, symbol="phase5_route", reason="exact_match")
        require(a["thread_id"] != b["thread_id"] and exact.derived[0]["hints"] == repeated.derived[0]["hints"],
                "Independent sessions did not get their own current code hints")
        require(all(row["path"] in ROUTES for row in exact.derived[0]["hints"]), "Exact symbol hints selected a weak route")
        require("PHASE5_BODY_NEVER_CONTEXT" not in json.dumps(exact.requests), "Automatic context disclosed source bodies")
        with closing(sqlite3.connect(db)) as connection:
            counters = connection.execute("SELECT last_read,last_analyzed FROM codebase_jobs WHERE project_id=?", (project_id,)).fetchall()
        require(counters and all(row == (0, 0) for row in counters), "Ready hook reconciliation read or parsed unchanged source files")
        evidence["unchanged_hook_counters"] = counters
        probe("irrelevant", "¿Qué desayuno prefirió el capitán?", hints=False)
        probe("unicode", "unicode_probe_zafiro", count=1, paths=["src/limón.rs"], symbol="unicode_probe_zafiro", reason="exact_match")
        checks += ["real_provider_three_high_confidence_hints", "path_symbol_reason", "independent_new_sessions",
                   "irrelevant_prompt_abstains", "unicode_path_budget", "no_source_body"]

        memory = call("save", input_data={"kind": "decision", "title": "Organizar ventanas nocturnas",
            "text": "Acordamos organizar ventanas nocturnas con el ancla local. PHASE5_CURRENT_MEMORY.", "files": [ANCHOR]})["memory"]
        _, linked = probe("memory-link", QUERY, count=1, paths=[ANCHOR], reason="relevant_memory", memory_id=memory["id"])
        require(all(row["symbol"] is None for row in linked.derived[0]["hints"]), "A file-only memory link invented a symbol")
        compacted, compact_trial = session("code-compact", "code", QUERY, compact=True,
            code={"compact": True, "count": 1, "paths": [ANCHOR], "reason": "relevant_memory", "memory_id": memory["id"], **ready_fields()})
        replacement = {"kind": memory["kind"], "title": memory["title"], "files": memory["files"],
                       "text": memory["text"].replace("PHASE5_CURRENT_MEMORY", "PHASE5_REVALIDATED_MEMORY")}
        revised = call("update", memory["id"], input_data=replacement)["memory"]
        resumed, resume_trial = session("code-resume", "code", "¿Qué desayuno prefirió el capitán?", resume=compacted["thread_id"],
            code={"hints": False, "memory_id": revised["id"], "after_epoch": compact_trial.derived[-1]["epoch"], **ready_fields()})
        require(resumed["thread_id"] == compacted["thread_id"], "Code resume opened another thread")
        latest = resume_trial.requests[-1]
        revalidated = [block for item in latest.get("input", []) if item.get("role") == "developer"
                       for part in item.get("content", []) for block in _blocks(part.get("text", ""))
                       if block["epoch"] == resume_trial.derived[-1]["epoch"]]
        require(any(row.get("text") == revised["text"] and row.get("revision") == revised["revision"]
                    for block in revalidated for row in block.get("memories", [])), "Resume did not receive the current memory revision")
        guide = (hook_path.parent.parent / "skills/memory-checkpoint/SKILL.md").read_text(encoding="utf-8").strip()
        probe("checkpoint", "$memory-checkpoint Guarda el progreso de phase5_route.", hints=False, guide=guide)
        checks += ["memory_evidence_and_body_preserved", "native_compaction_discards_code_hints",
                   "native_resume_revalidates_memory_without_replaying_hints", "checkpoint_precedence"]

        budgets = []
        for number in range(5):
            budgets.append(call("save", input_data={"kind": "decision", "title": f"phase5_route presupuesto {number}",
                "text": "phase5_route conserva la decisión " + str(number) + ". " + "x" * 900, "files": [ROUTES[number % 4]]})["memory"])
        for limit in (1200, 2000):
            policy["context"]["max_tokens"] = limit
            configure(policy)
            index()
            _, trial = probe("budget-" + str(limit), "phase5_route", hints=None, budget=limit)
            current = trial.derived[-1]
            require(any(memory["id"] in current["memory_ids"] for memory in budgets), "Hints displaced all budget fixture memories")
            current_memories = [row for request in trial.requests for item in request.get("input", []) if item.get("role") == "developer"
                for part in item.get("content", []) for block in _blocks(part.get("text", "")) if block["epoch"] == current["epoch"]
                and block["mode"] == "query" for row in block.get("memories", [])]
            require(any(row["id"] in {memory["id"] for memory in budgets} and "text" in row for row in current_memories),
                    "Hints displaced every selected memory body")
            if limit == 2000:
                require(any(row["approximate_tokens"] > 1200 for row in current["budgets"] if row["mode"] == "query"),
                        "Maximum-budget request did not exercise more than the default allowance")
            evidence["budget_" + str(limit)] = current
        policy["context"].pop("max_tokens")
        for memory_budget in budgets:
            call("forget", memory_budget["id"])
        checks += ["default_1200_shared_with_wrapper", "configured_maximum_2000_shared_with_wrapper", "memories_keep_budget_priority"]

        # A stopped worker makes queue snapshots deterministic and avoids observer requests.
        write_hooks(original_hooks)
        waiting = False
        configure(policy)
        index()
        controls = [
            ("codebase-config", {**policy, "codebase": {"enabled": False}}, env),
            ("codebase-only-config", {"codebase": {"enabled": False}}, env),
            ("context-config", {**policy, "context": {"enabled": False}}, env),
            ("capture-config", {**policy, "capture": {"enabled": False}}, env),
            ("context-env", policy, {**env, "CDX_MEM_CONTEXT": "0"}),
            ("capture-env", policy, {**env, "CDX_MEM_CAPTURE": "0"}),
            ("observer-env", policy, {**env, "CDX_MEM_OBSERVER": "1"}),
        ]
        for name, settings, event_env in controls:
            configure(settings)
            before = snapshot()
            memory_control = {"memory_id": revised["id"]} if name.startswith("codebase") else {}
            _, trial = probe(name, QUERY if memory_control else "phase5_route", settings=settings,
                event_env=event_env, hints=False, **memory_control)
            require(snapshot() == before, "Disabled/observer automation changed the durable code queue: " + name)
            evidence[name] = {"provider_requests": len(trial.requests), "queue_unchanged": True}
        checks += ["codebase_disabled", "codebase_only_config_parsed", "capture_and_context_controls",
                   "observer_isolation", "disabled_automation_does_not_queue"]

        configure(policy)
        index()
        excluded = copy.deepcopy(policy)
        excluded["capture"]["exclude_paths"] = [ANCHOR]
        probe("new-exclusion", QUERY, settings=excluded, hints=False)
        with closing(sqlite3.connect(db)) as connection:
            require(connection.execute("SELECT COUNT(*) FROM codebase_symbols WHERE path=?", (ANCHOR,)).fetchone()[0] > 0,
                    "Exclusion fixture no longer exercises a pre-existing index")
        checks.append("exclusion_added_after_index_omits_existing_code")

        configure(policy)
        index()
        actor = "phase5-busy-" + uuid.uuid4().hex
        metadata = {"threadId": actor, "codex/sandbox-state": {"sandboxCwd": project.resolve().as_uri()}}
        common = {"cwd": str(project), "session_id": actor}
        with McpClient(binary, db, project, require_host_scope=True, env=env) as client:
            startup = decode_result(client.call_result("hook_event", {"event": {**common, "hook_event_name": "SessionStart", "source": "startup"}}, metadata=metadata))
            require(additional_context(startup), "Persistent MCP busy fixture did not initialize its hook")
            with closing(sqlite3.connect(db, timeout=1)) as lock:
                lock.execute("BEGIN IMMEDIATE")
                started = time.monotonic()
                busy = decode_result(client.call_result("hook_event", {"event": {**common,
                    "hook_event_name": "UserPromptSubmit", "turn_id": "busy", "prompt": "phase5_route"}}, metadata=metadata))
                elapsed = time.monotonic() - started
                lock.rollback()
            require(busy == {} and elapsed <= 2, "Initialized MCP hook did not fail open within two seconds")
            require(client.request("ping") == {}, "Busy hook closed the persistent MCP connection")
        evidence["busy_initialized_mcp"] = {"elapsed_ms": round(elapsed * 1000), "empty_hook": True, "connection_survived": True}
        checks.append("busy_initialized_mcp_fail_open")
        evidence["hint_lookup"] = call("code", "context", "phase5_route")
        require(evidence["hint_lookup"]["analyzed_files"] == 0, "Hook verification caused synchronous source analysis")
        return {"passed": True, "checks": checks, "evidence": evidence,
            "limitations": ["Busy storage is exercised through an already initialized real MCP hook; native provider checks use an unlocked database.",
                "Native resumed history may retain older envelopes; only the current epoch is asserted as fresh delivery.",
                "Positive native payload cases wait for the initial background index in a reviewed disposable hook; that wait is not a product latency measurement or a guarantee of hints on the first prompt.",
                "The provider is scripted and no semantic model or reserved evaluation corpus is used."]}
    finally:
        config.write_bytes(original)
        write_hooks(original_hooks)
        stop()


def _blocks(text):
    from memory_context_e2e import BLOCK
    return [json.loads(match.group(1)) for match in BLOCK.finditer(text)]


def self_check():
    from memory_context_e2e import CodeTrial
    hint = {"path": "src/limón.rs", "symbol": "limón::route", "reason": "exact_match", "confidence": "high"}

    def request(hints, *, mode="query", memories=None):
        payload = {"source": "cdx-mem", "epoch": 1, "mode": mode, "memories": memories or [], "code_hints": hints}
        return {"input": [{"type": "additional_tools", "tools": []}, {"role": "developer", "content": [
            {"type": "input_text", "text": "<cdx-mem-context>\n" + json.dumps(payload, ensure_ascii=False) + "\n</cdx-mem-context>"}]}]}

    trial = CodeTrial("self-check", count=1, paths=[hint["path"]], reason="exact_match")
    trial.item(request([hint]))
    require(trial.derived[0]["hints"] == [hint], "Code assertion self-check lost the actual request payload")
    CodeTrial("file-only-self-check", reason="relevant_memory").item(request([{**hint, "symbol": None, "reason": "relevant_memory"}]))
    failures = [request([hint] * 4), request([{**hint, "confidence": "low"}]),
                request([{**hint, "path": "../outside.rs"}]), request([hint], mode="resume"),
                request([hint], memories=[{"id": "large", "text": "x" * 6000}])]
    for candidate in failures:
        try:
            CodeTrial("negative-self-check").item(candidate)
        except AssertionError:
            continue
        raise AssertionError("Code provider validator accepted an invalid hint or shared budget")
    with tempfile.TemporaryDirectory(prefix="phase5-ready-self-check-") as directory:
        database = Path(directory) / "ready.sqlite3"
        with closing(sqlite3.connect(database)) as connection:
            connection.executescript("CREATE TABLE codebase_sessions(project_id,session_id);"
                "CREATE TABLE codebase_jobs(project_id,phase,requested,next_scan);"
                "CREATE TABLE codebase_state(project_id,generation);"
                "CREATE TABLE codebase_context_state(project_id,generation,truncated);"
                "INSERT INTO codebase_sessions VALUES('p','self-check');"
                "INSERT INTO codebase_jobs VALUES('p','ready',0,9223372036854775807);"
                "INSERT INTO codebase_state VALUES('p',1);"
                "INSERT INTO codebase_context_state VALUES('p',1,0);")
        before = database.read_bytes()
        result = subprocess.run([sys.executable, "-I", "-B", "-c", READY_WAITER, str(database), str(Path(directory) / "waiter.jsonl")],
            input=json.dumps({"session_id": "self-check"}), capture_output=True, text=True, timeout=5)
        require(result.returncode == 0 and json.loads(result.stdout) == {} and database.read_bytes() == before,
                "Read-only readiness fixture failed or mutated its database")
        ready_trace = Path(directory) / "waiter.jsonl"
        CodeTrial("ready-self-check", ready_trace=ready_trace, ready_after_ms=0).item(request([hint]))
        ready_trace.write_text(json.dumps({"kind": "timeout", "wall_ms": 1}) + "\n", encoding="utf-8")
        try:
            CodeTrial("timeout-self-check", ready_trace=ready_trace, ready_after_ms=0).item(request([hint]))
        except AssertionError:
            pass
        else:
            raise AssertionError("Native provider validation accepted a failed readiness prerequisite")
    return {"passed": True, "checks": ["valid_actual_payload", "max_three_unique_paths", "high_confidence",
        "project_relative_path", "resume_does_not_replay", "shared_budget_counts_memories_and_wrapper", "read_only_readiness_fixture", "waiter_timeout_is_explicit_failure"]}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-check", action="store_true", required=True)
    parser.parse_args()
    print(json.dumps(self_check(), ensure_ascii=False))
