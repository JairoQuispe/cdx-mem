"""Native cold empty/populated hooks and hot capture; loopback, no real model."""
import argparse
from collections import Counter, defaultdict, deque
from datetime import datetime, timezone
from hashlib import sha256
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
from queue import Queue
import shutil
import sqlite3
import subprocess
import sys
from threading import Thread
import time

from memory_context_e2e import Responses, Trial, catalog as tool_catalog, envelopes, message
from memory_e2e import safe_mock_environment
from memory_evaluation import isolation_flags, package_inventory, process_identity, save
from memory_latency_phase7 import summary
from memory_progressive import PUBLIC, context_absent, disabled_context_override
from memory_protocol import ROOT, McpClient, initialize_project, require
from memory_schema_cost import call_item
from memory_worker import json_command

PACKAGE = ROOT / "target/memory-phase7/candidate-da26269e-provider-snapshot/package"
CORE_SHA = "da26269e8d1db1882fa24a6665dcda20fdf0d4930998d754655491acb978c718"
INVENTORY_SHA = "7b56c6fc76f04e1c7b161344fb2750e0330b030fd541fee2a29c189c362e5c64"
CATALOG = ROOT / "target/memory-phase7/context-63151875-cli-0174/codex/direct-catalog.json"
SAMPLES = 20
PROMPT = "NATIVE_EMPTY_COLD_CONTROL. Return the scripted fixture response."
HOT_PROMPT = "HOT_CAPTURE_CONTROL. Execute the scripted public fixture calls."
POPULATED_PROMPT = "Recuerda el acuerdo sintético latencia citrino."
PROMPTS = {"empty": PROMPT, "hot-capture": HOT_PROMPT, "populated": POPULATED_PROMPT}
RUNTIME_STAGES = ("runtime_absent_after_install", "runtime_absent_before_measured_app",
                  "runtime_absent_before_thread_start", "runtime_absent_after_thread_start")
FIXTURE = ROOT / "tests/memory_capture_e2e.py"


def require_fresh_runtime(result):
    require(all(result.get(key) is True for key in RUNTIME_STAGES[:2]),
            "Populated profile had a runtime before installation or its measured first app")


def pair_hooks(rows):
    pending, result = defaultdict(deque), []
    for row in rows:
        value = row["message"]
        if value.get("method") not in {"hook/started", "hook/completed"}:
            continue
        params, run = value["params"], value["params"]["run"]
        key = (params["threadId"], params.get("turnId"), run["id"])
        if value["method"] == "hook/started":
            pending[key].append(row)
        else:
            require(pending[key], "Completion without hook start")
            start = pending[key].popleft()
            require(type(run.get("durationMs")) is int and run["durationMs"] >= 0, "Missing native monotonic duration")
            result.append({"run": run, "thread_id": params["threadId"], "turn_id": params.get("turnId"),
                           "start_receive_index": start["index"], "completed_receive_index": row["index"],
                           "runtime_exists_on_started_receive": start["runtime_exists"]})
    require(not any(pending.values()), "Unfinished hook notifications")
    return result


class EmptyTrial(Trial):
    def __init__(self, name):
        super().__init__(name, "empty")
        self.first_input_ns = None

    def item(self, request):
        if self.first_input_ns is None:
            self.first_input_ns = time.monotonic_ns()
        return super().item(request)


class PopulatedTrial(EmptyTrial):
    def __init__(self, name, memory):
        super().__init__(name)
        self.memory, self.context_proof = memory, None

    def item(self, request):
        if self.first_input_ns is None:
            self.first_input_ns = time.monotonic_ns()
        self.requests.append(request)
        require(len(self.requests) == 1, "Unexpected populated generation loop")
        context_absent(request)
        require(request.get("tools") is None and any(row.get("type") == "additional_tools" for row in request.get("input", [])),
                "The actual populated request did not use the Lite additional-tools layout")
        require({tool["name"] for tool, namespace in tool_catalog(request) if namespace == "mcp__codex_memory"} == PUBLIC,
                "Populated request changed the seven public memory tools")
        blocks = envelopes(request)
        require(len(blocks) == 2 and {block["mode"] for block in blocks} == {"index", "query"},
                "Populated request lacks its actual startup index and prompt detail")
        for block in blocks:
            require(block["epoch"] == 1 and len(block["memories"]) == 1, "Unexpected populated epoch or memory count")
            row = block["memories"][0]
            require(all(row.get(key) == self.memory[key] for key in ("id", "revision", "title")),
                    "Populated request contains a stale or different memory")
            if block["mode"] == "query":
                require(row.get("text") == self.memory["text"], "Populated detail changed its UTF-8 body")
        self.context_proof = {"memory_id": self.memory["id"], "revision": self.memory["revision"],
                              "index_metadata_only": True, "detail_exact_utf8": True, "epoch": 1}
        return message("POPULATED_CONTEXT_VERIFIED", 1), 100


class HotTrial(EmptyTrial):
    def __init__(self, name, database):
        super().__init__(name)
        self.database, self.tool, self.db_ready_before_calls = database, None, False

    def item(self, request):
        if self.first_input_ns is None:
            self.first_input_ns = time.monotonic_ns()
        self.requests.append(request)
        number = len(self.requests)
        require(number <= SAMPLES + 1, "Unexpected hot capture generation loop")
        context_absent(request)
        require(not any(block.get("memories") for block in envelopes(request)), "Empty hot fixture received memory")
        if number == 1:
            tools = tool_catalog(request)
            visible = {(namespace, tool["name"]) for tool, namespace in tools}
            expected = {("mcp__codex_memory", name) for name in PUBLIC}
            expected |= {("functions", name) for name in ("list_mcp_resources", "list_mcp_resource_templates", "read_mcp_resource", "apply_patch")}
            expected |= {("clock", "curr_time"), ("mcp__capture_probe", "probe_echo")}
            require(visible == expected, "Unexpected hot public tool catalog")
            self.tool, = [(tool, namespace) for tool, namespace in tools if namespace == "mcp__capture_probe" and tool["name"] == "probe_echo"]
            with sqlite3.connect(self.database.as_uri() + "?mode=ro", uri=True) as connection:
                require(connection.execute("SELECT COUNT(*) FROM context_sessions").fetchone()[0] == 1
                        and connection.execute("SELECT COUNT(*) FROM capture_events WHERE kind='PostToolUse'").fetchone()[0] == 0,
                        "Hot database was not initialized before the first real tool call")
            self.db_ready_before_calls = True
        else:
            outputs = [item.get("output") for item in request.get("input", [])
                       if item.get("call_id") == f"schema_call_{number - 1}" and item.get("type", "").endswith("call_output")]
            require(outputs and "MCP_VISIBLE_MARKER" in json.dumps(outputs), "Real fixture tool result was not delivered")
        if number <= SAMPLES:
            return call_item(*self.tool, number, {}), 100
        return message("HOT_CAPTURE_CONTROL_COMPLETE", number), 100


class Native:
    def __init__(self, command, env, project, directory, runtime):
        self.rows, self.queue, self.number = [], Queue(), 0
        self.started_ns = time.monotonic_ns()
        self.log = (directory / "stderr.log").open("w", encoding="utf-8")
        self.process = subprocess.Popen(command, cwd=project, env=env, stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=self.log, text=True,
                                        encoding="utf-8", creationflags=subprocess.CREATE_NO_WINDOW)
        self.identity = process_identity(self.process, command[0])
        require(self.identity["birth_filetime"] is not None, "Missing process birth")
        save(directory / "launcher.json", self.identity)

        def read():
            try:
                with (directory / "rpc-received.jsonl").open("w", encoding="utf-8") as wire:
                    for line in self.process.stdout:
                        value = json.loads(line)
                        row = {"index": len(self.rows), "client_monotonic_ns": time.monotonic_ns(),
                               "runtime_exists": runtime.exists(), "message": value}
                        self.rows.append(row)
                        wire.write(json.dumps(row) + "\n")
                        wire.flush()
                        self.queue.put(value)
            finally:
                self.queue.put(None)
        self.reader = Thread(target=read, daemon=True)
        self.reader.start()

    def send(self, value):
        self.process.stdin.write(json.dumps(value) + "\n")
        self.process.stdin.flush()

    def rpc(self, method, params):
        self.number += 1
        self.send({"id": self.number, "method": method, "params": params})
        end = time.monotonic() + 60
        while True:
            value = self.queue.get(timeout=max(.01, end - time.monotonic()))
            require(value is not None, "Native app-server closed during " + method)
            if value.get("id") == self.number and "method" not in value:
                require("error" not in value, "Native RPC failed: " + method)
                return value["result"]
            require(time.monotonic() < end, "Native RPC timed out")

    def initialize(self):
        self.rpc("initialize", {"clientInfo": {"name": "native_hook_latency", "version": "1"},
                                "capabilities": {"experimentalApi": True}})
        self.send({"method": "initialized", "params": {}})

    def close(self):
        if hasattr(self, "cleanup"):
            return self.cleanup
        if not self.process.stdin.closed:
            self.process.stdin.close()
        terminated = False
        try:
            code = self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.terminate()
            terminated = True
            code = self.process.wait(timeout=5)
        self.reader.join(timeout=5)
        self.process.stdout.close()
        self.log.close()
        self.cleanup = {**self.identity, "exit_code": code, "terminated": terminated, "reader_alive": self.reader.is_alive()}
        return self.cleanup


def approve(command, env, project, directory, runtime, cache, config):
    client = Native(command, env, project, directory, runtime)
    try:
        client.initialize()
        listed = client.rpc("hooks/list", {"cwds": [str(project)]})
        hooks = [hook for entry in listed["data"] for hook in entry["hooks"]]
        require(len(hooks) == 9 and all(hook.get("pluginId") == "codex-memory@alias-local" for hook in hooks), "Unexpected hook source")
        states = {}
        for hook in hooks:
            require(Path(hook["sourcePath"]).resolve().is_relative_to(cache.resolve()), "Hook escapes private cache")
            declaration, content = hook["currentHash"].split("/")
            states[hook["key"]] = {"enabled": True, "trusted_hash": declaration, "trusted_content_hash": content}
        client.rpc("config/batchWrite", {"filePath": str(config), "reloadUserConfig": True,
                                         "edits": [{"keyPath": "hooks.state", "mergeStrategy": "replace", "value": states}]})
        checked = client.rpc("hooks/list", {"cwds": [str(project)]})
        require(all(hook["trustStatus"] == "trusted" for entry in checked["data"] for hook in entry["hooks"]), "Exact private hook approval failed")
    finally:
        cleanup = client.close()
        save(directory / "cleanup.json", cleanup)
    require(cleanup["exit_code"] == 0 and not cleanup["terminated"] and not cleanup["reader_alive"], "Review cleanup failed")


def durable(db, project, thread, turn, *, scenario="empty", memory=None):
    with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as connection:
        rows = connection.execute("SELECT project_id,session_id,agent_id,turn_id,kind,body FROM capture_events ORDER BY seq").fetchall()
        counts, problems = Counter(row[4] for row in rows), []
        for kind in ("SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"):
            if counts[kind] != 1:
                problems.append("Capture count: " + kind)
        for project_id, session, actor, event_turn, kind, body in rows:
            if session != thread or actor != "":
                problems.append("Actor/session mismatch")
            if not Path(connection.execute("SELECT root FROM projects WHERE id=?", (project_id,)).fetchone()[0]).samefile(project):
                problems.append("Physical project mismatch")
            value = json.loads(body)
            if kind == "UserPromptSubmit" and (event_turn != turn or value["payload"].get("prompt") != PROMPTS[scenario]):
                problems.append("Prompt/turn mismatch")
            if kind == "SessionStart" and value["payload"].get("source") != "startup":
                problems.append("Startup source mismatch")
        post_ids = []
        for _, _, _, event_turn, kind, body in rows:
            if kind != "PostToolUse":
                continue
            event = json.loads(body)
            post_ids.append(event.get("tool_use_id"))
            payload = event["payload"]
            if (event_turn != turn or payload.get("tool_name") != "mcp__capture_probe__probe_echo"
                    or payload.get("tool_input") != {} or "MCP_VISIBLE_MARKER" not in json.dumps(payload.get("tool_response"))):
                problems.append("Public fixture PostToolUse payload/turn mismatch")
        if scenario == "hot-capture" and (len(post_ids) != SAMPLES or len(set(post_ids)) != SAMPLES or not all(post_ids)):
            problems.append("Hot PostToolUse IDs missing or duplicated")
        deliveries = connection.execute("SELECT COUNT(*) FROM context_deliveries").fetchone()[0]
        delivery_rows = connection.execute("SELECT memory_id,revision,detail,epoch FROM context_deliveries WHERE session_id=? AND agent_id=''", (thread,)).fetchall()
        session_rows = connection.execute("SELECT epoch,compact_phase,last_start_source,closed_at_ms FROM context_sessions WHERE session_id=? AND agent_id=''", (thread,)).fetchall()
        sessions = len(session_rows)
        kinds = dict(connection.execute("SELECT kind,COUNT(*) FROM context_events WHERE session_id=? GROUP BY kind", (thread,)))
        memories = connection.execute("SELECT COUNT(*) FROM memories").fetchone()[0]
        integrity, fk = connection.execute("PRAGMA integrity_check").fetchone()[0], connection.execute("PRAGMA foreign_key_check").fetchall()
        # Startup without event_id has no dedupe key; its state is in context_sessions.
        if (sessions != 1 or kinds != {"UserPromptSubmit": 1}
                or session_rows[0][:3] != (1, "idle", "startup") or session_rows[0][3] is None):
            problems.append("Context session/epoch mismatch")
        if scenario == "populated":
            if memory is None or memories != 1 or deliveries != 1 or delivery_rows != [(memory["id"], memory["revision"], 1, 1)]:
                problems.append("Populated detail did not upgrade its single index ledger row")
        elif deliveries or memories:
            problems.append("Empty context/ledger mismatch")
        if integrity != "ok" or fk:
            problems.append("SQLite integrity failure")
    return {"capture_counts": dict(counts), "context_sessions": sessions, "context_session_state": session_rows,
            "context_event_counts": kinds,
            "post_tool_use_ids": post_ids,
            "context_deliveries": deliveries, "context_delivery_rows": delivery_rows,
            "memories": memories, "integrity": integrity, "foreign_key_errors": fk, "problems": problems}


def sample(index, out, inventory, meta, bundled, cli, server, catalog, model, *, scenario="empty"):
    directory = out / "samples" / f"{index:02d}"
    directory.mkdir(parents=True)
    result = {"index": index, "passed": False, "setup_started_ns": time.monotonic_ns()}
    client, trial = None, None
    try:
        project = directory / "project"
        initialize_project(project)
        env = safe_mock_environment(directory, server.server_port)
        home = Path(env["CODEX_HOME"])
        (home / "auth.json").write_text(json.dumps({"OPENAI_API_KEY": "native-latency-loopback-dummy-only"}), encoding="utf-8")
        config = home / "config.toml"
        config.write_text(config.read_text(encoding="utf-8") + '\n[features]\nhooks=true\nplugins=true\n' +
                          '\n[projects.' + json.dumps(str(project.resolve())) + ']\ntrust_level="trusted"\n', encoding="utf-8")
        (project / ".codex").mkdir()
        (project / ".codex/memory.json").write_text(json.dumps({"capture": {"enabled": True}, "context": {"enabled": True}, "observer": {"enabled": False}}), encoding="utf-8")
        for args in [("plugin", "marketplace", "add", str(out / "marketplace")), ("plugin", "add", "codex-memory@alias-local")]:
            installed = subprocess.run([str(cli), *args], cwd=project, env=env, capture_output=True, text=True, timeout=60)
            require(installed.returncode == 0, "Private native installation failed")
        caches = [p.parent.parent for p in (home / "plugins/cache").rglob("plugin.json")
                  if p.parent.name == ".codex-plugin" and json.loads(p.read_bytes()).get("name") == "codex-memory"]
        require(len(caches) == 1 and package_inventory(caches[0])[0] == inventory, "Installed cache differs from frozen package")
        runtime = home / "memory/codex-memory/runtimes" / (meta["version"] + "-" + meta["sha256"][:16])
        result["runtime_absent_after_install"] = not runtime.exists()
        require(result["runtime_absent_after_install"], "New HOME did not start without runtime")
        db = home / "memory/codex-memory/memory.sqlite3"
        env.update(CODEX_MEMORY_DB=str(db), CODEX_MEMORY_CAPTURE="1", CODEX_MEMORY_CONTEXT="1")
        json_command(bundled, db, project, "worker", "stop", env=env)
        memory = None
        if scenario == "populated":
            with McpClient(bundled, db, project, env=env) as seed_client:
                memory = seed_client.call("memory_save", {"kind": "decision", "title": "Acuerdo sintético latencia citrino",
                    "text": "Acordamos persistencia citrino con SQLite WAL. Comprobante Unicode limón 🧪 漢字."},
                    session="phase7-populated-mcp-save")["memory"]
            with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as connection:
                has_ledger = connection.execute("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='context_deliveries')").fetchone()[0]
                require(connection.execute("SELECT COUNT(*) FROM memories").fetchone()[0] == 1
                        and (not has_ledger or connection.execute("SELECT COUNT(*) FROM context_deliveries").fetchone()[0] == 0),
                        "Populated seed changed memory count or prefilled context deliveries")
            result["populated_seed"] = {"saved_via": "bundled McpClient.memory_save", "memory": memory,
                                        "context_deliveries_before_app": 0, "model_inferences": 0}
        require(not runtime.exists(), "Fixture setup prewarmed the external MCP runtime")
        command = [str(cli), "app-server", *isolation_flags(), "--disable", "code_mode", "-c", "model=" + json.dumps(model),
                   "-c", "model_catalog_json=" + json.dumps(str(catalog)), "-c", disabled_context_override()]
        if scenario == "hot-capture":
            fixture_args = ["-I", "-B", str(FIXTURE), "--fixture-mcp"]
            command += ["-c", "mcp_servers.capture_probe={command=" + json.dumps(sys.executable)
                        + ",args=" + json.dumps(fixture_args) + ",required=true}"]
        review = directory / "review"
        review.mkdir()
        approve(command, env, project, review, runtime, caches[0], config)
        result["runtime_absent_before_measured_app"] = not runtime.exists()
        trial = server.trial = (HotTrial(f"native-hot-{index}", db) if scenario == "hot-capture" else
                                PopulatedTrial(f"native-populated-{index}", memory) if scenario == "populated" else
                                EmptyTrial(f"native-cold-{index}"))
        client = Native(command, env, project, directory, runtime)
        client.initialize()
        result["runtime_absent_before_thread_start"] = not runtime.exists()
        result["thread_start_send_ns"] = time.monotonic_ns()
        thread = client.rpc("thread/start", {"cwd": str(project), "model": model, "modelProvider": "memory_mock",
                                              "sandbox": "read-only", "approvalPolicy": "never"})["thread"]["id"]
        result["runtime_absent_after_thread_start"] = not runtime.exists()
        if scenario == "populated":
            require_fresh_runtime(result)
        result["turn_start_send_ns"] = time.monotonic_ns()
        turn = client.rpc("turn/start", {"threadId": thread, "input": [{"type": "text", "text": PROMPTS[scenario]}]})["turn"]["id"]
        end = time.monotonic() + 90
        while True:
            value = client.queue.get(timeout=max(.01, end - time.monotonic()))
            require(value is not None, "Native app-server closed before turn completion")
            if value.get("method") == "turn/completed" and value["params"]["turn"]["id"] == turn:
                require(value["params"]["turn"]["status"] == "completed", "Native turn failed")
                break
            require(time.monotonic() < end, "Native turn timed out")
        result["turn_completed_ns"] = time.monotonic_ns()
        result["cleanup"] = client.close()
        result["app_started_ns"] = client.started_ns
        rows = client.rows
        client = None
        expected_requests = SAMPLES + 1 if scenario == "hot-capture" else 1
        require(not trial.failure and len(trial.requests) == expected_requests and trial.first_input_ns is not None,
                "Unexpected scripted loopback request count/failure")
        save(directory / "requests.json", trial.requests)
        if scenario == "populated":
            require(trial.context_proof is not None, "Populated wire context was not verified")
            result["populated_context"] = trial.context_proof
        else:
            require(not any(block.get("memories") for block in envelopes(trial.requests[0])), "Empty fixture received memory")
        result["first_model_input_ns"] = trial.first_input_ns
        result["startup_ms"] = {name: round((trial.first_input_ns - result[key]) / 1e6, 3) for name, key in (
            ("setup_to_first_model_input", "setup_started_ns"), ("app_to_first_model_input", "app_started_ns"),
            ("thread_to_first_model_input", "thread_start_send_ns"), ("turn_to_first_model_input", "turn_start_send_ns"))}
        result["hook_pairs"] = pair_hooks(rows)
        ready = [row for row in rows if row["message"].get("method") == "mcpServer/startupStatus/updated"
                 and row["message"]["params"].get("name") == "codex_memory"
                 and row["message"]["params"].get("status") == "ready"]
        require(len(ready) == 1 and type(ready[0]["message"]["params"].get("durationMs")) is int,
                "Missing native MCP readiness duration")
        result["mcp_startup_ms"] = ready[0]["message"]["params"]["durationMs"]
        for hook in result["hook_pairs"]:
            hook["mcp_ready_before_started_notification"] = ready[0]["index"] < hook["start_receive_index"]
        counts = Counter(row["run"]["eventName"] for row in result["hook_pairs"])
        require(all(counts[k] == 1 for k in ("sessionStart", "userPromptSubmit", "stop")), "Missing/duplicate visible primary hook")
        result["session_end_notification_observed"] = counts["sessionEnd"] > 0
        require(all(row["run"]["handlerType"] == "mcpTool" for row in result["hook_pairs"]
                    if row["run"]["eventName"] in ("sessionStart", "userPromptSubmit")), "Context hooks are not MCP")
        result["durability"] = durable(db, project, thread, turn, scenario=scenario, memory=memory)
        if scenario == "hot-capture":
            starts = [row for row in rows if row["message"].get("method") == "item/started"
                      and row["message"]["params"]["item"].get("type") == "mcpToolCall"
                      and row["message"]["params"]["item"].get("server") == "capture_probe"
                      and row["message"]["params"]["item"].get("tool") == "probe_echo"]
            calls = [row["message"]["params"]["item"] for row in rows if row["message"].get("method") == "item/completed"
                     and row["message"]["params"]["item"].get("type") == "mcpToolCall"
                     and row["message"]["params"]["item"].get("server") == "capture_probe"
                     and row["message"]["params"]["item"].get("tool") == "probe_echo"]
            fixture_ready = [row for row in rows if row["message"].get("method") == "mcpServer/startupStatus/updated"
                             and row["message"]["params"].get("name") == "capture_probe"
                             and row["message"]["params"].get("status") == "ready"]
            posts = [row for row in result["hook_pairs"] if row["run"]["eventName"] == "postToolUse"]
            require(len(starts) == len(calls) == len(posts) == SAMPLES, "Missing real fixture calls or native PostToolUse hooks")
            require(len(fixture_ready) == 1 and ready[0]["index"] < starts[0]["index"]
                    and fixture_ready[0]["index"] < starts[0]["index"] and trial.db_ready_before_calls,
                    "Hot servers/database were not ready before the first real call")
            require(all(call.get("status") == "completed" and call.get("error") is None
                        and "MCP_VISIBLE_MARKER" in json.dumps(call.get("result")) for call in calls),
                    "Public fixture calls did not complete with the real visible result")
            require({call["id"] for call in calls} == set(result["durability"]["post_tool_use_ids"]),
                    "Captured tool-use IDs differ from the native public calls")
            require(all(row["run"]["handlerType"] == "mcpTool" for row in posts), "Hot capture did not use the MCP hook")
            result["hot_capture"] = {"definition": "PostToolUse capture_event; servers and database ready before the first call; no RAG",
                                     "first_call_included": True, "discarded_samples": 0,
                                     "native_tool_call_ids": [call["id"] for call in calls],
                                     "timings": summary([row["run"]["durationMs"] for row in posts]),
                                     "fixture_startup_duration_ms": fixture_ready[0]["message"]["params"]["durationMs"],
                                     "database_ready_before_first_call": trial.db_ready_before_calls,
                                     "both_mcp_ready_before_first_call": True}
        result["worker"] = json_command(bundled, db, project, "worker", "status", env=env)["worker"]
        require(not result["worker"]["running"] and not result["worker"]["lock_held"] and result["worker"]["stop_requested"], "Worker was not disabled")
        result["hook_failures"] = [row["run"] for row in result["hook_pairs"] if row["run"]["status"] != "completed"]
        require(result["cleanup"]["exit_code"] == 0 and not result["cleanup"]["terminated"] and not result["cleanup"]["reader_alive"], "Native cleanup failed")
        result.update(passed=not result["durability"]["problems"] and not result["hook_failures"], thread_id=thread,
                      turn_id=turn, local_scripted_requests=expected_requests, real_inferences=0)
    except BaseException as error:
        result["failure"] = {"type": type(error).__name__, "message": str(error)}
        raise
    finally:
        if client is not None:
            result["cleanup"] = client.close()
        if trial is not None:
            result["observed_loopback_requests"] = len(trial.requests)
        save(directory / "result.json", result)
    return result


def aggregate(samples):
    durations = defaultdict(list)
    for item in samples:
        for hook in item.get("hook_pairs", []):
            durations[hook["run"]["eventName"]].append(hook["run"]["durationMs"])
    stats = {kind: summary(values) for kind, values in durations.items()}
    failed = [kind for kind, values in stats.items() if values["p95_ms"] > 750]
    missing = [kind for kind in ("sessionStart", "userPromptSubmit", "stop", "sessionEnd") if kind not in stats]
    qualified = len(samples) == SAMPLES and all(item["passed"] for item in samples)
    primary = ("sessionStart", "userPromptSubmit")
    primary_complete = all(kind in stats and stats[kind]["samples"] == SAMPLES for kind in primary)
    primary_within = all(kind in stats and stats[kind]["p95_ms"] <= 750 for kind in primary)
    return {"hook_timings": stats, "observed_hooks_over_750_ms": failed, "hooks_without_native_duration": missing,
            "cold_target_passed": qualified and primary_complete and primary_within,
            "cold_target_scope": "SessionStart/UserPromptSubmit initialization and injection; other hooks remain diagnostics by explicit user decision",
            "all_hooks_cold_target_passed": qualified and not failed and not missing,
            "critical_context_hooks_within_750_ms": primary_within,
            "runtime_publication_stages": {key: {"absent": sum(item.get(key) is True for item in samples),
                                                  "present": sum(item.get(key) is False for item in samples),
                                                  "unknown": sum(item.get(key) is not True and item.get(key) is not False for item in samples)}
                                           for key in RUNTIME_STAGES},
            "startup_timings": {kind: summary([item["startup_ms"][kind] for item in samples])
                                for kind in samples[0].get("startup_ms", {})} if samples else {},
            "mcp_startup": summary([item["mcp_startup_ms"] for item in samples]) if samples and "mcp_startup_ms" in samples[0] else None}


def hot_report(item):
    timings = item["hot_capture"]["timings"]
    return {"hot_capture_timings": timings, "hot_target_p95_ms": 100,
            "hot_target_passed": item["passed"] and timings["samples"] == SAMPLES and timings["p95_ms"] <= 100,
            "cold_target_passed": False, "cold_target_scope": "Not requalified by this hot-capture scenario",
            "startup_hook_durations": [{"event": row["run"]["eventName"], "duration_ms": row["run"]["durationMs"]}
                                       for row in item["hook_pairs"] if row["run"]["eventName"] != "postToolUse"],
            "hooks_without_native_duration": [] if item["session_end_notification_observed"] else ["sessionEnd"]}


def self_check():
    require(summary(list(range(1, 21)))["p95_ms"] == 19, "Nearest-rank p95 changed")
    def row(index, method):
        return {"index": index, "runtime_exists": True, "message": {"method": method, "params": {
            "threadId": "thread", "turnId": "turn", "run": {"id": "handler", "eventName": "stop", "durationMs": 1}}}}
    require(len(pair_hooks([row(0, "hook/started"), row(1, "hook/completed"), row(2, "hook/started"), row(3, "hook/completed")])) == 2,
            "Repeated handler IDs lost an occurrence")
    try:
        pair_hooks([row(0, "hook/started")])
    except AssertionError:
        pass
    else:
        raise AssertionError("Unfinished hook was accepted")
    item = {"passed": True, "hook_pairs": [{"run": {"eventName": k, "durationMs": v}} for k, v in (
        ("sessionStart", 200), ("userPromptSubmit", 90), ("stop", 900))]}
    value = aggregate([item] * SAMPLES)
    require(value["critical_context_hooks_within_750_ms"] and value["cold_target_passed"]
            and not value["all_hooks_cold_target_passed"]
            and value["observed_hooks_over_750_ms"] == ["stop"] and value["hooks_without_native_duration"] == ["sessionEnd"],
            "Slow Stop or missing SessionEnd was hidden")
    incomplete = {"passed": True, "hook_pairs": item["hook_pairs"][:1]}
    require(not aggregate([item] * (SAMPLES - 1) + [incomplete])["cold_target_passed"],
            "Nineteen prompt samples qualified as twenty")
    publication = dict.fromkeys(RUNTIME_STAGES, False)
    publication.update(dict.fromkeys(RUNTIME_STAGES[:2], True))
    require_fresh_runtime(publication)
    for key in RUNTIME_STAGES[:2]:
        try:
            require_fresh_runtime(dict(publication, **{key: False}))
        except AssertionError:
            pass
        else:
            raise AssertionError("Preexisting runtime qualified as a fresh first app")
    observed = aggregate([dict(item, **publication), dict(item)])
    require(observed["runtime_publication_stages"][RUNTIME_STAGES[0]] == {"absent": 1, "present": 0, "unknown": 1}
            and observed["runtime_publication_stages"][RUNTIME_STAGES[-1]] == {"absent": 0, "present": 1, "unknown": 1},
            "Runtime publication observations discarded unknown/present values")
    hot = {"passed": True, "hot_capture": {"timings": summary([200, 101] + [50] * 18)},
           "hook_pairs": [], "session_end_notification_observed": False}
    require(not hot_report(hot)["hot_target_passed"] and hot_report(hot)["hot_capture_timings"]["values_ms"][0] == 200,
            "First hot PTU/outliers were discarded")
    from unittest.mock import patch
    groups = {"functions": ["list_mcp_resources", "list_mcp_resource_templates", "read_mcp_resource", "apply_patch"],
              "clock": ["curr_time"], "mcp__codex_memory": sorted(PUBLIC), "mcp__capture_probe": ["probe_echo"]}
    tools = [{"type": "namespace", "name": namespace, "tools": [{"type": "function", "name": name} for name in names]}
             for namespace, names in groups.items()]
    trial = HotTrial("pure-hot-sequence", ROOT / "target/nonexistent-pure-hot.sqlite3")
    with patch("sqlite3.connect") as connect:
        connect.return_value.__enter__.return_value.execute.return_value.fetchone.side_effect = [(1,), (0,)]
        for number in range(1, SAMPLES + 2):
            previous = [] if number == 1 else [{"type": "function_call_output", "call_id": f"schema_call_{number - 1}",
                                               "output": "MCP_VISIBLE_MARKER"}]
            result, _ = trial.item({"tools": tools, "input": previous})
            require(result["type"] == ("function_call" if number <= SAMPLES else "message"), "Wrong hot tool sequence")
        require(len(trial.requests) == 21 and trial.db_ready_before_calls, "Hot scenario did not preserve all twenty calls")
    memory = {"id": "pure-memory", "revision": 1, "title": "Acuerdo sintético latencia citrino",
              "text": "Comprobante Unicode limón 🧪 漢字."}
    def populated_request(*, index_body=False, detail_body=None):
        blocks = []
        for mode in ("index", "query"):
            record = {key: memory[key] for key in ("id", "revision", "title")}
            if mode == "query" or index_body:
                record["text"] = memory["text"] if detail_body is None or mode == "index" else detail_body
            blocks.append("<codex-memory-context>" + json.dumps({"source": "codex-memory", "epoch": 1,
                          "mode": mode, "memories": [record]}, ensure_ascii=False) + "</codex-memory-context>")
        return {"input": [{"role": "developer", "content": [{"type": "input_text", "text": "\n".join(blocks)}]},
                          {"type": "additional_tools", "tools": [{"type": "namespace", "name": "mcp__codex_memory",
                            "tools": [{"type": "function", "name": name} for name in sorted(PUBLIC)]}]}]}
    populated = PopulatedTrial("pure-populated", memory)
    require(populated.item(populated_request())[0]["type"] == "message" and populated.context_proof["detail_exact_utf8"],
            "Actual populated index/detail envelopes were rejected")
    for request in (populated_request(index_body=True), populated_request(detail_body="stale body")):
        try:
            PopulatedTrial("pure-invalid-populated", memory).item(request)
        except AssertionError:
            pass
        else:
            raise AssertionError("Populated context accepted index disclosure or stale detail")
    from contextlib import nullcontext
    connection = sqlite3.connect(":memory:")
    try:
        connection.executescript("""
            CREATE TABLE projects (id TEXT, root TEXT);
            CREATE TABLE capture_events (seq INTEGER, project_id TEXT, session_id TEXT, agent_id TEXT, turn_id TEXT, kind TEXT, body TEXT);
            CREATE TABLE context_sessions (session_id TEXT, agent_id TEXT, epoch INTEGER, compact_phase TEXT, last_start_source TEXT, closed_at_ms INTEGER);
            CREATE TABLE context_events (session_id TEXT, kind TEXT);
            CREATE TABLE context_deliveries (session_id TEXT, agent_id TEXT, memory_id TEXT, revision INTEGER, detail INTEGER, epoch INTEGER);
            CREATE TABLE memories (id TEXT);
        """)
        connection.execute("INSERT INTO projects VALUES (?,?)", ("pure-project", str(ROOT)))
        for number, kind in enumerate(("SessionStart", "UserPromptSubmit", "Stop", "SessionEnd")):
            payload = {"source": "startup"} if kind == "SessionStart" else {"prompt": POPULATED_PROMPT} if kind == "UserPromptSubmit" else {}
            connection.execute("INSERT INTO capture_events VALUES (?,?,?,?,?,?,?)",
                               (number, "pure-project", "pure-session", "", "pure-turn", kind, json.dumps({"payload": payload})))
        connection.execute("INSERT INTO context_sessions VALUES ('pure-session','',1,'idle','startup',1)")
        connection.execute("INSERT INTO context_events VALUES ('pure-session','UserPromptSubmit')")
        connection.execute("INSERT INTO memories VALUES (?)", (memory["id"],))
        connection.execute("INSERT INTO context_deliveries VALUES ('pure-session','',?,1,1,1)", (memory["id"],))
        with patch("sqlite3.connect", side_effect=lambda *args, **kwargs: nullcontext(connection)):
            ledger = durable(ROOT / "pure-unused.sqlite3", ROOT, "pure-session", "pure-turn", scenario="populated", memory=memory)
            require(not ledger["problems"] and ledger["context_deliveries"] == 1, "Single upgraded index/detail ledger was rejected")
            connection.execute("UPDATE context_deliveries SET detail=0")
            require(durable(ROOT / "pure-unused.sqlite3", ROOT, "pure-session", "pure-turn", scenario="populated", memory=memory)["problems"]
                    == ["Populated detail did not upgrade its single index ledger row"], "Index-only ledger accepted as prompt detail")
    finally:
        connection.close()
    return {"passed": True, "checks": 12, "subprocesses": 0}


def source_hashes():
    files = [Path(__file__).resolve(), *(ROOT / "tests" / name for name in (
        "memory_context_e2e.py", "memory_e2e.py", "memory_evaluation.py", "memory_latency_phase7.py",
        "memory_progressive.py", "memory_protocol.py", "memory_worker.py", "memory_capture_e2e.py", "memory_schema_cost.py"))]
    return {str(path.relative_to(ROOT)): sha256(path.read_bytes()).hexdigest() for path in files}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--backend", choices=("0174", "0180"), default="0174")
    parser.add_argument("--scenario", choices=tuple(PROMPTS), default="empty")
    parser.add_argument("--package", type=Path, default=PACKAGE)
    parser.add_argument("--inventory-sha256", default=INVENTORY_SHA)
    parser.add_argument("--self-check", action="store_true")
    args = parser.parse_args()
    if args.self_check:
        print(json.dumps(self_check()))
        return
    require(args.artifacts is not None, "--artifacts is required")
    package = args.package.absolute()
    expected_inventory = args.inventory_sha256.lower()
    require(len(expected_inventory) == 64 and all(value in "0123456789abcdef" for value in expected_inventory),
            "--inventory-sha256 must contain a complete SHA256")
    out = args.artifacts.resolve()
    out.mkdir(parents=True, exist_ok=False)
    case_count = 1 if args.scenario == "hot-capture" else SAMPLES
    report = {"suite": "memory_native_hook_latency", "passed": False, "samples_required": case_count,
              "hook_measurements_required": SAMPLES, "scenario": args.scenario,
              "provider": "scripted_local_responses_no_model", "real_inferences": 0, "samples": [],
              "scope": "one_initialized_thread_twenty_real_foreign_tool_captures" if args.scenario == "hot-capture" else f"fresh_{args.scenario}_native_sessions_first_runtime_publication", "cold_target_p95_ms": 750,
              "populated_memory_count": 1 if args.scenario == "populated" else 0,
              "started_utc": datetime.now(timezone.utc).isoformat(), "source_hashes": source_hashes(),
              "limitations": ["OS caches are not flushed; no warmup sample is discarded and no MCP bootstrap is manually prewarmed.",
                              "Native install/review and persistent worker stop precede the measured fresh app-server.",
                              "Populated setup seeds one memory through the bundled MCP before the measured app; no delivery ledger is seeded."
                              if args.scenario == "populated" else "Worker stop preinitializes capture DB policy state; no memories or delivery ledger are seeded.",
                              "Normal publication between thread and turn is recorded, never erased or repeated to select favorable cases.",
                              "Native durationMs is monotonic; UTC startedAt/completedAt seconds are not latency clocks.",
                              "Runtime existence on notification receipt is an observation, not an exact publication timestamp.",
                              "Startup/setup/MCP intervals overlap and must not be added as independent costs.",
                              "Missing SessionEnd duration is unknown, not zero; Stop/SessionEnd remain reported outside the initialization/injection 750ms target.",
                              "A one-memory populated fixture does not qualify corpus-scale performance; each scenario/backend needs its own coverage."]}
    save(out / "status.json", report)
    for relative, expected in report["source_hashes"].items():
        data = (ROOT / relative).read_bytes()
        require(sha256(data).hexdigest() == expected, "Source changed before its execution snapshot")
        destination = out / "source-executed" / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(data)
    save(out / "source-executed/inventory.json", report["source_hashes"])
    server = ThreadingHTTPServer(("127.0.0.1", 0), Responses)
    server.daemon_threads = True
    Thread(target=server.serve_forever, daemon=True).start()
    try:
        require(sha256((package.parent / "inventory.json").read_bytes()).hexdigest() == expected_inventory, "Frozen inventory changed")
        inventory, meta, bundled = package_inventory(package)
        declared = {row["path"]: row["sha256"] for row in json.loads((package.parent / "inventory.json").read_bytes())}
        require(inventory == declared, "Package files differ from the fixed inventory")
        require(meta["sha256"] == CORE_SHA and len(inventory) == 11, "Frozen candidate changed")
        reference = json.loads((ROOT / "target/memory-phase6" / (
            "lifecycle-cli-0174-final" if args.backend == "0174" else "lifecycle-backend-0180-final") / "result.json").read_bytes())
        cli = Path(reference["native_cli_path"])
        expected_version, expected_sha = {
            "0174": ("codex-cli 0.174.0", "943ad74573ce3d54e8d052600ce1a43e2aeeba8b9622743915ec4505c94409c4"),
            "0180": ("codex-cli 0.180.0-alpha.5.1", "354298e06c4272b6e5413bfd0554bc8f35e7862bc0dabe432909948964751beb"),
        }[args.backend]
        require(reference["native_cli"] == expected_version and reference["native_cli_sha256"] == expected_sha,
                "Native reference differs from the fixed backend")
        require(sha256(cli.read_bytes()).hexdigest() == expected_sha, "Native backend image changed")
        marketplace = out / "marketplace"
        shutil.copytree(package, marketplace / "plugins/codex-memory")
        manifest = json.loads((ROOT / ".agents/plugins/marketplace.json").read_bytes())
        manifest["plugins"] = [value for value in manifest["plugins"] if value["name"] == "codex-memory"]
        save(marketplace / ".agents/plugins/marketplace.json", manifest)
        catalog = out / "model-catalog.json"
        catalog.write_bytes(CATALOG.read_bytes())
        models = json.loads(catalog.read_bytes())["models"]
        require(len(models) == 1 and models[0].get("tool_mode") == "direct", "Unexpected non-secret model fixture")
        report.update(native_cli=reference["native_cli"], native_cli_path=str(cli), native_cli_sha256=reference["native_cli_sha256"],
                      runtime_sha256=CORE_SHA, package=str(package), package_inventory=inventory, inventory_sha256=expected_inventory,
                      model_catalog_sha256=sha256(catalog.read_bytes()).hexdigest(), model=models[0]["slug"])
        for index in range(1, case_count + 1):
            item = sample(index, out, inventory, meta, bundled, cli, server, catalog, report["model"], scenario=args.scenario)
            report["samples"].append(item)
            save(out / "status.json", report)
            print(json.dumps({"sample": index, "passed": item["passed"], "hooks_ms": {
                row["run"]["eventName"]: row["run"]["durationMs"] for row in item["hook_pairs"]}}), flush=True)
        report.update(hot_report(report["samples"][0]) if args.scenario == "hot-capture" else aggregate(report["samples"]))
        require(source_hashes() == report["source_hashes"] and package_inventory(package)[0] == inventory, "Sources changed during qualification")
        report["passed"] = all(item["passed"] for item in report["samples"]) and len(report["samples"]) == case_count
    except BaseException as error:
        report["failure"] = {"type": type(error).__name__, "message": str(error)}
        raise
    finally:
        server.shutdown()
        server.server_close()
        report["finished_utc"] = datetime.now(timezone.utc).isoformat()
        save(out / "result.json", report)
        save(out / "status.json", report)


if __name__ == "__main__":
    main()
