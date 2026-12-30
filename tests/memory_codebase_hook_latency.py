"""Native 0.174 handler durations on fresh synthetic Codebase Intelligence sessions."""
import argparse
from hashlib import sha256
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from threading import Thread
import time

from memory_capture_e2e import HOOK_COMMAND, MCP_EVENTS, powershell_literal, review_product_hooks
from memory_codebase_autocontext import POLICY, READY_WAITER
from memory_context_e2e import COMPACT_MARKER, CodeTrial, Responses, catalog
from memory_e2e import codex_path, safe_mock_environment
from memory_evaluation import isolation_flags, package_inventory, save
from memory_latency_phase7 import summary
from memory_native_hook_latency import Native, pair_hooks
from memory_observer_e2e import selected_metadata
from memory_progressive import PUBLIC, disabled_context_override
from memory_protocol import DEFAULT_BINARY, ROOT, initialize_project, require
from memory_worker import json_command, worker_state


SAMPLES = 20
PACKAGE = ROOT / "plugins/cdx-mem"
CLI_SHA256 = "943ad74573ce3d54e8d052600ce1a43e2aeeba8b9622743915ec4505c94409c4"
SYMBOL = "phase6_latency_route"
ROUTES = {f"src/route_{letter}.rs" for letter in "abc"}


class MeasuredTrial(CodeTrial):
    def __init__(self, name, memory, trace):
        super().__init__(name, count=3, paths=ROUTES, symbol=SYMBOL, memory_id=memory["id"],
                         compact=True, ready_trace=trace, ready_after_ms=0)
        self.first_input_ns = None
        self.last_received_request = None

    def item(self, request):
        self.last_received_request = request
        if self.first_input_ns is None:
            self.first_input_ns = time.monotonic_ns()
        public = {tool["name"] for tool, namespace in catalog(request) if namespace == "mcp__cdx_mem"}
        if not any(COMPACT_MARKER in json.dumps(row) for row in request.get("input", []) if row.get("role") == "user"):
            require(public == PUBLIC, "Provider did not receive the ten current public MCP tools")
        return super().item(request)


def approve(command, env, project, directory, runtime, installed, config, expected):
    directory.mkdir()
    client = Native(command, env, project, directory, runtime)
    try:
        client.initialize()
        listed = client.rpc("hooks/list", {"cwds": [str(project)]})
        hooks = [hook for entry in listed["data"] for hook in entry["hooks"]]
        require(len(hooks) == expected and all(hook.get("pluginId") == "cdx-mem@alias-local" for hook in hooks),
                "Native hooks include an unexpected source")
        states = {}
        for hook in hooks:
            require(Path(hook["sourcePath"]).resolve().is_relative_to(installed.resolve()), "Hook escaped private cache")
            declaration, content = hook["currentHash"].split("/")
            states[hook["key"]] = {"enabled": True, "trusted_hash": declaration, "trusted_content_hash": content}
        client.rpc("config/batchWrite", {"filePath": str(config), "reloadUserConfig": True,
            "edits": [{"keyPath": "hooks.state", "mergeStrategy": "replace", "value": states}]})
        checked = client.rpc("hooks/list", {"cwds": [str(project)]})
        reviewed = [hook for entry in checked["data"] for hook in entry["hooks"]]
        require(all(hook["trustStatus"] == "trusted" for hook in reviewed),
                "Private hook approval failed")
    finally:
        cleanup = client.close()
        save(directory / "cleanup.json", cleanup)
    require(cleanup["exit_code"] == 0 and not cleanup["terminated"] and not cleanup["reader_alive"], "Review app did not stop")
    return reviewed


def same_handler(row, declaration):
    run = row["run"]
    return all(run[key] == declaration[key] for key in ("eventName", "handlerType", "displayOrder")) and \
        Path(run["sourcePath"]).resolve() == Path(declaration["sourcePath"]).resolve()


def memory_ready(rows, thread):
    return [row["message"]["params"] for row in rows
            if row["message"].get("method") == "mcpServer/startupStatus/updated"
            and row["message"]["params"].get("threadId") == thread
            and row["message"]["params"].get("environmentId") == "local"
            and row["message"]["params"].get("name") == "cdx_mem"
            and row["message"]["params"].get("status") == "ready"]


def bind_handlers(reviewed, waiter):
    bindings = {}
    for name in MCP_EVENTS:
        event = name[0].lower() + name[1:]
        primary, = [h for h in reviewed if h["eventName"] == event and h["handlerType"] == "mcpTool"]
        require(primary["server"] == "cdx_mem" and primary["tool"] == "hook_event", "Unexpected installed handler")
        require(not any(h["eventName"] == event and h["handlerType"] == "command" and
                        h.get("command") != waiter for h in reviewed), "Unexpected auxiliary command")
        bindings[name] = primary
    for name, command in (("PreCompact", HOOK_COMMAND), ("PostCompact", HOOK_COMMAND), ("SessionStart", waiter)):
        event = name[0].lower() + name[1:]
        hook, = [h for h in reviewed if h["eventName"] == event and h.get("command") == command]
        require(hook["handlerType"] == "command" and not hook["async"], "Expected synchronous command")
        bindings["waiter" if command == waiter else name] = hook
    require(len({(h["eventName"], h["displayOrder"]) for h in bindings.values()}) == len(bindings),
            "Ambiguous native handler identity")
    return bindings


def duration_upper_ms(value):
    match = re.fullmatch(r"(\d+(?:\.\d+)?)\s*(ns|us|µs|μs|ms|s)", value)
    require(match is not None, "Unsupported native trace duration")
    number, unit = match.groups()
    # Count one full unit of printed precision to bound rounding in the SDK trace.
    return (float(number) + 10 ** -len(number.partition(".")[2])) * {
        "ns": 1e-6, "us": .001, "µs": .001, "μs": .001, "ms": 1, "s": 1000}[unit]


def command_traces(log, bindings):
    # 0.174 sends started/completed RPCs only for synchronous handlers.
    observed = {}
    for line in log.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        span, fields = row.get("span", {}), row.get("fields", {})
        if span.get("name") != "codex.hooks.command" or fields.get("message") not in {"new", "close"}:
            continue
        name = span["hook.event_name"]
        require(span["hook.execution_mode"] != "async", "Unexpected asynchronous product command")
        if name not in ("PreCompact", "PostCompact"):
            continue
        binding = bindings[name]
        require(row["target"] == "codex_hooks::engine::command_runner" and
                span["hook.handler_type"] == binding["handlerType"] == "command" and
                span["hook.execution_mode"] == ("async" if binding["async"] else "sync") and
                span["hook.source"] == binding["source"] == "plugin" and
                span["hook.display_order"] == binding["displayOrder"], "Unbound native command trace")
        events = observed.setdefault(name, [])
        opened = fields["message"] == "new"
        require(opened == (len(events) % 2 == 0), "Unpaired or overlapping command traces")
        if opened:
            events.append(None)
        else:
            require(span.get("hook.command_outcome") == "completed", "Native command did not complete")
            events.append(duration_upper_ms(fields["time.busy"]) + duration_upper_ms(fields["time.idle"]))
    return observed


def complete_timings(log, bindings, pairs):
    traces = command_traces(log, bindings)
    for name in (*MCP_EVENTS, "PreCompact", "PostCompact"):
        runs = [pair["run"] for pair in pairs if same_handler(pair, bindings[name])]
        count = 2 if name == "SessionStart" else 0 if name == "PostToolUse" and not runs else 1
        require(len(runs) == count, "Missing or extra native handler")
        if name not in MCP_EVENTS:
            require(len(traces.get(name, [])) == count * 2 and runs[0]["durationMs"] <= traces[name][1],
                    "Command trace failed synchronous calibration")
    return {key: events[1::2] for key, events in traces.items()}


def sample(index, base, binary, cli, inventory, meta, server, model, model_catalog):
    directory = base / "samples" / f"{index:02}"
    directory.mkdir(parents=True)
    result = {"sample": index, "passed": False}
    client = None
    trial = None
    env = safe_mock_environment(directory, server.server_port)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
               GIT_ALLOW_PROTOCOL="file", GIT_TERMINAL_PROMPT="0")
    home, project = Path(env["CODEX_HOME"]), directory / "project"
    initialize_project(project)
    db = home / "memory/cdx-mem/memory.sqlite3"
    runtime = home / "memory/cdx-mem/runtimes" / (meta["version"] + "-" + meta["sha256"][:16])
    config = home / "config.toml"
    config.write_text(config.read_text(encoding="utf-8") + '\n[features]\nhooks=true\nplugins=true\n' +
        '\n[projects.' + json.dumps(str(project.resolve())) + ']\ntrust_level="trusted"\n', encoding="utf-8")
    (project / ".codex").mkdir()
    (project / ".codex/memory.json").write_text(json.dumps(POLICY), encoding="utf-8")
    (project / "src").mkdir()
    for route in ROUTES:
        (project / route).write_text("pub fn " + SYMBOL + "() {}\n", encoding="utf-8")
    for arguments in (("add", "--all"), ("commit", "-m", "native latency synthetic source")):
        completed = subprocess.run(["git", "-C", str(project), "-c", "user.name=Fixture", "-c",
            "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "-c",
            "core.hooksPath=" + str(directory / "no-hooks"), *arguments], env=env, capture_output=True, timeout=30)
        require(completed.returncode == 0, "Could not commit native synthetic source")
    for args in (("plugin", "marketplace", "add", str(ROOT)), ("plugin", "add", "cdx-mem@alias-local")):
        completed = subprocess.run([str(cli), *args], cwd=project, env=env, capture_output=True, timeout=60)
        require(completed.returncode == 0, "Disposable native plugin install failed")
    manifests = [p for p in (home / "plugins/cache").rglob("plugin.json")
                 if p.parent.name == ".codex-plugin" and json.loads(p.read_bytes()).get("name") == "cdx-mem"]
    require(len(manifests) == 1, "Expected one installed cdx-mem")
    installed = manifests[0].parent.parent
    require(package_inventory(installed)[0] == inventory, "Installed current package differs from source")
    hook_path = installed / "hooks/hooks.json"
    original = hook_path.read_bytes()
    waiter, trace = directory / "readiness.py", directory / "readiness.jsonl"
    waiter.write_text(READY_WAITER, encoding="utf-8")
    command = "& " + " ".join(powershell_literal(value) for value in (sys.executable, "-I", "-B", waiter, db, trace))
    hooks = json.loads(original)
    review_product_hooks(hooks["hooks"])
    hooks["hooks"]["SessionStart"][0]["hooks"].append({"type": "command", "command": command,
        "commandWindows": command, "timeout": 15, "additionalContextLimit": 0})
    save(hook_path, hooks)
    save(directory / "fixture-hook-review.json", {"original_sha256": sha256(original).hexdigest(),
        "fixture_sha256": sha256(hook_path.read_bytes()).hexdigest(), "waiter_sha256": sha256(waiter.read_bytes()).hexdigest(),
        "change": "Append a separate read-only SessionStart index waiter after the installed handlers"})
    env.update(CDX_MEM_DB=str(db), CDX_MEM_CAPTURE="1", CDX_MEM_CONTEXT="1", CDX_MEM_OBSERVER="0")
    call = lambda *args, **kwargs: json_command(binary, db, project, *args, env=env, timeout=30, **kwargs)
    try:
        call("worker", "stop")
        memory = call("save", input_data={"kind": "decision", "title": "Acuerdo sintético latencia citrino",
            "text": "Acordamos persistencia citrino. CONTINUITY_NATIVE_LATENCY", "files": sorted(ROUTES)})["memory"]
        require(call("code", "index")["state"] == "ready", "Synthetic initial index is not ready")
        require(worker_state(call("worker", "start"))["running"], "Native fixture worker did not start")
        app = [str(cli), "app-server", *isolation_flags(), "--disable", "code_mode",
            "-c", "model=" + json.dumps(model), "-c", "model_catalog_json=" + json.dumps(str(model_catalog)),
            "-c", disabled_context_override(), "-c", "model_auto_compact_token_limit=50000",
            "-c", "compact_prompt=" + json.dumps(COMPACT_MARKER)]
        reviewed = approve(app, env, project, directory / "review", runtime, installed, config,
                           sum(len(group["hooks"]) for groups in hooks["hooks"].values() for group in groups))
        bindings = result["handler_binding"] = bind_handlers(reviewed, command)
        require(not runtime.exists(), "Setup prewarmed the external native MCP runtime")
        result["external_runtime_absent_before_measured_app"] = True
        trial = server.trial = MeasuredTrial(f"native-codebase-{index}", memory, trace)
        env.update(RUST_LOG="codex_hooks::engine::command_runner=trace", LOG_FORMAT="json")
        client = Native(app, env, project, directory, runtime)
        client.initialize()
        thread_started = time.monotonic_ns()
        thread = client.rpc("thread/start", {"cwd": str(project), "model": model, "modelProvider": "memory_mock",
            "sandbox": "read-only", "approvalPolicy": "never"})["thread"]["id"]
        # Codex snapshots optional tools at turn start. Keep cold startup in the app timer.
        pending = time.monotonic_ns()
        while not memory_ready(client.rows, thread):
            require(time.monotonic_ns() - pending < 30_000_000_000, "Installed MCP did not become ready")
            require(client.process.poll() is None, "Native app closed during startup")
            time.sleep(.01)
        result["thread_response_to_mcp_ready_ms"] = (time.monotonic_ns() - pending) / 1e6
        turn_started = time.monotonic_ns()
        turn = client.rpc("turn/start", {"threadId": thread,
            "input": [{"type": "text", "text": "Recuerda el acuerdo latencia citrino y revisa " + SYMBOL}]})["turn"]["id"]
        deadline = time.monotonic() + 120
        while True:
            value = client.queue.get(timeout=max(0.01, deadline - time.monotonic()))
            require(value is not None, "Native app closed before completing the turn")
            if value.get("method") == "turn/completed" and value["params"]["turn"]["id"] == turn:
                require(value["params"]["turn"]["status"] == "completed", "Native compacting turn failed")
                break
            require(time.monotonic() < deadline, "Native compacting turn timed out")
        log = directory / "stderr.log"
        result["cleanup"] = client.close()
        require(result["cleanup"]["exit_code"] == 0 and not result["cleanup"]["terminated"] and not result["cleanup"]["reader_alive"],
                "Measured native app did not stop")
        require(not trial.failure and trial.compactions == 1 and len(trial.requests) == 3 and len(trial.derived) == 2,
                "Native provider did not verify one compaction and reinjection")
        save(directory / "requests.json", trial.requests)
        pairs = pair_hooks(client.rows)
        require(all(row["run"]["status"] == "completed" for row in pairs), "A native handler failed")
        starts = [row for row in pairs if same_handler(row, bindings["SessionStart"])]
        prompts = [row for row in pairs if same_handler(row, bindings["UserPromptSubmit"])]
        waiters = [row for row in pairs if same_handler(row, bindings["waiter"])]
        require(len(starts) == 2 and len(prompts) == 1 and len(waiters) == 2, "Missing native primary handlers or separate waiters")
        require(starts[0]["completed_receive_index"] < prompts[0]["start_receive_index"] < starts[1]["start_receive_index"],
                "Native startup/query/compact ordering changed")
        ready = memory_ready(client.rows, thread)
        require(len(ready) == 1 and type(ready[0].get("durationMs")) is int, "Missing native MCP startup duration")
        timings = complete_timings(log, bindings, pairs)
        primary = {"SessionStart_startup": starts[0]["run"]["durationMs"],
                   "UserPromptSubmit": prompts[0]["run"]["durationMs"],
                   "SessionStart_compact": starts[1]["run"]["durationMs"]}
        result.update(passed=True, thread_id=thread, turn_id=turn, hook_pairs=pairs,
            primary_ms=primary, command_upper_ms=timings, handlers_ms=primary,
            waiter_ms=[row["run"]["durationMs"] for row in waiters],
            mcp_startup_ms=ready[0]["durationMs"],
            cold_ms={"app_to_first_provider": (trial.first_input_ns - client.started_ns) / 1e6,
                     "thread_to_first_provider": (trial.first_input_ns - thread_started) / 1e6,
                     "turn_to_first_provider": (trial.first_input_ns - turn_started) / 1e6},
            provider_requests=len(trial.requests), derived=trial.derived, model_inferences=0)
        client = None
    except BaseException as error:
        result["failure"] = {"type": type(error).__name__, "message": str(error)}
        raise
    finally:
        if client is not None:
            result["cleanup"] = client.close()
        stopped = worker_state(call("worker", "stop"))
        result["worker_stopped"] = not stopped["running"] and not stopped["lock_held"]
        require(result["worker_stopped"], "Native fixture worker did not stop")
        if trial is not None:
            result["provider_diagnostic"] = {"requests_received": len(trial.requests),
                "compactions": trial.compactions, "derived_count": len(trial.derived),
                "failure": None if trial.failure is None else {
                    "type": type(trial.failure).__name__, "message": str(trial.failure)}}
            try:
                save(directory / "requests.json", trial.requests)
                if trial.last_received_request is not None:
                    save(directory / "last-received-request.json", trial.last_received_request)
            except Exception as diagnostic_error:
                result["provider_diagnostic_error"] = {
                    "type": type(diagnostic_error).__name__, "message": str(diagnostic_error)}
                result["passed"] = False
        save(directory / "result.json", result)
        if result.get("provider_diagnostic_error") and "failure" not in result:
            raise AssertionError("Could not preserve native provider diagnostics")
    return result


def aggregate(samples):
    values = {name: summary([row["handlers_ms"][name] for row in samples])
              for name in ("SessionStart_startup", "UserPromptSubmit", "SessionStart_compact")}
    return {"handlers": values, "passed": len(samples) >= SAMPLES and all(row["passed"] for row in samples)
            and all(value["p95_ms"] <= 750 for value in values.values()),
            "mcp_startup": summary([row["mcp_startup_ms"] for row in samples]),
            "catalog_wait": summary([row["thread_response_to_mcp_ready_ms"] for row in samples]),
            "waiters": summary([value for row in samples for value in row["waiter_ms"]]),
            "cold_app_to_provider": summary([row["cold_ms"]["app_to_first_provider"] for row in samples])}


def self_check():
    notice = {"name": "cdx_mem", "status": "ready", "threadId": "this", "environmentId": "local"}
    rows = [{"message": {"method": "mcpServer/startupStatus/updated", "params": {**notice, **change}}}
            for change in ({"threadId": "other"}, {"environmentId": "remote"}, {"name": "probe"}, {})]
    require(memory_ready(rows, "this") == [notice], "A different MCP connection satisfied startup")
    require(duration_upper_ms("1.23s") == 1240 and 0.1 < duration_upper_ms("100µs") < 0.102,
            "SDK trace duration must include its rounding bound")
    declaration = {"eventName": "sessionStart", "handlerType": "command", "displayOrder": 3,
                   "sourcePath": str(ROOT / "plugins/cdx-mem/hooks/hooks.json")}
    require(same_handler({"run": declaration}, declaration), "Observable handler identity did not match")
    require(not same_handler({"run": {**declaration, "displayOrder": 4}}, declaration),
            "Same-type waiter was confused with the original command")
    require(not same_handler({"run": {**declaration, "sourcePath": str(ROOT / "foreign.json")}}, declaration),
            "Foreign hook source matched the measured handler")
    sample = {"passed": True, "handlers_ms": {key: 750 for key in
        ("SessionStart_startup", "UserPromptSubmit", "SessionStart_compact")},
        "mcp_startup_ms": 2000, "thread_response_to_mcp_ready_ms": 1800, "waiter_ms": [3000, 0],
        "cold_ms": {"app_to_first_provider": 5000}}
    require(aggregate([sample] * 20)["passed"], "Separate startup/waiter costs polluted handler gate")
    require(not aggregate([sample])["passed"], "A diagnostic sample qualified the twenty-sample gate")
    slow = {**sample, "handlers_ms": {**sample["handlers_ms"], "UserPromptSubmit": 751}}
    require(not aggregate([slow] * 20)["passed"], "Handler durations above 750 ms qualified")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--samples", type=int, default=SAMPLES, help="Fewer than 20 is diagnostic and cannot pass")
    parser.add_argument("--self-check", action="store_true")
    args = parser.parse_args()
    self_check()
    if args.self_check:
        print("native handler aggregation self-check passed")
        return
    require(args.artifacts is not None and args.samples > 0, "--artifacts and a positive sample count are required")
    base, binary, cli = args.artifacts.resolve(), args.binary.resolve(strict=True), codex_path().resolve(strict=True)
    base.mkdir(parents=True, exist_ok=False)
    inventory, meta, _ = package_inventory(PACKAGE)
    require(sha256(binary.read_bytes()).hexdigest() == meta["sha256"], "Requested binary and current package differ")
    require(meta["version"] == "0.10.0" and meta["memory_schema"] == 6 and
            meta["context_schema"] == meta["worker_protocol"] == 2, "Unexpected Codebase Intelligence package contract")
    require(sha256(cli.read_bytes()).hexdigest() == CLI_SHA256, "This measurement requires the pinned Codex CLI 0.174.0")
    model, metadata = selected_metadata()
    require(metadata.get("use_responses_lite") is True, "Selected metadata is not the native Lite layout")
    model_catalog = base / "model-catalog.json"
    save(model_catalog, {"models": [{**metadata, "multi_agent_version": "disabled", "supports_search_tool": False, "tool_mode": "direct"}]})
    sources = {name: sha256((ROOT / "tests" / name).read_bytes()).hexdigest() for name in
        ("memory_codebase_hook_latency.py", "memory_native_hook_latency.py", "memory_context_e2e.py",
         "memory_codebase_autocontext.py", "memory_capture_e2e.py")}
    report = {"suite": "codebase_native_hook_latency", "passed": False, "samples_required_per_class": SAMPLES,
        "samples_planned_per_class": args.samples, "p95_target_ms": 750, "binary_sha256": meta["sha256"],
        "native_cli_sha256": CLI_SHA256, "package_inventory": inventory, "samples": [], "real_inferences": 0,
        "source_sha256": sources, "model_catalog_sha256": sha256(model_catalog.read_bytes()).hexdigest(),
        "definition": "Gate the complete installed MCP handler duration reported by the native host, including capture, worker admission and context delivery. The measured events have no auxiliary commands. Compact command traces are calibrated against native durations.",
        "limitations": ["OS caches are not flushed; no warmup sample is discarded.",
            "First turn follows the native MCP ready notification. Its wait is reported separately and included in cold app-to-provider time. Immediate turns can see an incomplete catalog.",
            "One synthetic memory and three Rust files qualify this fixture only; no held-out corpus or scale claim.",
            "An appended read-only SessionStart command waits for a current index; its duration is excluded from the original handler and reported separately."]}
    save(base / "status.json", report)
    with ThreadingHTTPServer(("127.0.0.1", 0), Responses) as server:
        server.daemon_threads = True
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            for number in range(1, args.samples + 1):
                report["samples"].append(sample(number, base, binary, cli, inventory, meta, server, model, model_catalog))
                save(base / "status.json", report)
                print(json.dumps({"sample": number, "handlers_ms": report["samples"][-1]["handlers_ms"]}), flush=True)
            report.update(aggregate(report["samples"]))
            require(package_inventory(PACKAGE)[0] == inventory and sha256(binary.read_bytes()).hexdigest() == meta["sha256"],
                    "Package or candidate changed during native measurement")
            require(all(sha256((ROOT / "tests" / name).read_bytes()).hexdigest() == digest for name, digest in sources.items()),
                    "Handler measurement sources changed during execution")
        except BaseException as error:
            report["failure"] = {"type": type(error).__name__, "message": str(error)}
            raise
        finally:
            server.shutdown()
            save(base / "result.json", report)
    require(report["passed"], "Native handler acceptance is incomplete or exceeded 750 ms")


if __name__ == "__main__":
    main()
