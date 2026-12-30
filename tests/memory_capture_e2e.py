"""Probe real Codex hook inputs, then exercise automatic capture without memory_save.

The hook probe uses a scripted local Responses provider, a disposable Codex home,
reviewed command hooks and synthetic visible data. It does not use model quota.
"""

import argparse
from contextlib import closing
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from memory_e2e import codex_path, json_values, run_session, safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, initialize_project, require
from memory_worker import capture_value, json_command, wait_until, worker_state


HOOK_EVENTS = ("SessionStart", "UserPromptSubmit", "PostToolUse", "Stop", "PreCompact",
               "PostCompact", "SubagentStart", "SubagentStop", "SessionEnd")
MCP_EVENTS = ("SessionStart", "UserPromptSubmit", "PostToolUse", "Stop")
HOOK_COMMAND = 'node.exe "$env:PLUGIN_ROOT/bin/cdx-mem.cjs" hook'
PROBE_WRITER = r'''import json, pathlib, sys, time, uuid
raw = json.load(sys.stdin)
keys = ("hook_event_name", "session_id", "agent_id", "tool_name", "tool_use_id", "turn_id",
        "prompt_id", "event_id", "source", "reason", "trigger", "stop_hook_active", "prompt",
        "last_assistant_message", "tool_input", "tool_response", "error")
row = {key: raw[key] for key in keys if key in raw}
row["event_keys"] = sorted(raw)
row["field_types"] = {key: type(value).__name__ for key, value in raw.items()}
row["observed_at_ns"] = time.time_ns()
destination = pathlib.Path(sys.argv[1])
destination.mkdir(parents=True, exist_ok=True)
(destination / (str(row["observed_at_ns"]) + "-" + uuid.uuid4().hex + ".json")).write_text(
    json.dumps(row, ensure_ascii=False), encoding="utf-8")
print("{}")
'''


def powershell_literal(value):
    return "'" + str(value).replace("'", "''") + "'"


def hook_configuration(writer, output):
    command = "& " + " ".join(powershell_literal(value) for value in
                                 (sys.executable, "-I", "-B", writer, output))
    specification = {"hooks": {event: [{"hooks": [{"type": "command", "command": command,
                                                   "commandWindows": command, "timeout": 8}]}]
                              for event in HOOK_EVENTS}}
    specification["hooks"]["PostToolUse"][0]["hooks"].append({
        "type": "mcp_tool", "server": "capture_probe", "tool": "probe_observe", "timeout": 8,
        "input": {"event": {"hook_event_name": "${hook_event_name}", "session_id": "${session_id}",
                  "cwd": "${cwd}", "tool_use_id": "${tool_use_id}", "tool_name": "${tool_name}",
                  "turn_id": "${turn_id}",
                  "tool_input": "${tool_input}", "tool_response": "${tool_response}"}},
    })
    return specification


def verify_only_reviewed_hooks(home, project, specification, writer):
    require(json.loads((home / "hooks.json").read_text(encoding="utf-8")) == specification,
            "The hook fixture changed before trust review")
    require(writer.read_text(encoding="utf-8") == PROBE_WRITER, "The reviewed hook writer changed")
    config = tomllib.loads((home / "config.toml").read_text(encoding="utf-8"))
    require("hooks" not in config and not config.get("plugins"), "Unreviewed profile hooks or plugins")
    system_root = Path(os.environ.get("ProgramData", "C:/ProgramData")) / "OpenAI/Codex"
    require(not system_root.exists(), "System Codex configuration prevents isolated hook trust")
    for ancestor in (project, *project.parents):
        require(not (ancestor / ".codex/hooks.json").exists(), "Unreviewed ancestor hooks")
        for file in (ancestor / ".codex/config.toml", ancestor / ".codex/requirements.toml"):
            if file.exists():
                layer = tomllib.loads(file.read_text(encoding="utf-8"))
                require("hooks" not in layer and not layer.get("plugins"), "Unreviewed inline hooks or plugins")
    require(not (home / "requirements.toml").exists(), "Unexpected managed profile configuration")
    return {"reviewed_hook_sha256": sha256((home / "hooks.json").read_bytes()).hexdigest(),
            "reviewed_writer_sha256": sha256(writer.read_bytes()).hexdigest(),
            "other_hook_sources_checked": True}


def probe_mcp(metadata_dir=None):
    for line in sys.stdin:
        message = json.loads(line)
        if "id" not in message:
            continue
        result = {}
        if message["method"] == "initialize":
            result = {"protocolVersion": message["params"]["protocolVersion"],
                      "capabilities": {"tools": {}, "experimental": {"codex/sandbox-state": {}}},
                      "serverInfo": {"name": "capture_probe", "version": "1"}}
        elif message["method"] == "tools/list":
            result = {"tools": [{"name": "probe_echo", "description": "Return a synthetic visible marker.",
                                  "annotations": {"readOnlyHint": True, "destructiveHint": False, "openWorldHint": False},
                                  "inputSchema": {"type": "object", "properties": {}}},
                                 {"name": "probe_observe", "description": "Internal hook metadata probe.",
                                  "_meta": {"ui": {"visibility": ["app"]}},
                                  "inputSchema": {"type": "object"}}]}
        elif message["method"] == "tools/call":
            if metadata_dir:
                metadata_dir.mkdir(parents=True, exist_ok=True)
                (metadata_dir / (uuid.uuid4().hex + ".json")).write_text(json.dumps({
                    "tool": message["params"]["name"], "metadata": message["params"].get("_meta"),
                    "arguments": message["params"].get("arguments")}, ensure_ascii=False), encoding="utf-8")
            result = {"content": [{"type": "text", "text": "MCP_VISIBLE_MARKER"}]}
        print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)


class CaptureTrial:
    def __init__(self, artifacts=None, compact=False):
        self.counts = {"parent": 0, "child": 0}
        self.failure = None
        self.child_id = None
        self.native_edit = None
        self.tools = None
        self.outputs = {}
        self.lock = threading.Lock()
        self.artifacts = artifacts
        self.compact = compact
        self.compactions = 0

    def next(self, request):
        users = [item for item in request.get("input", []) if item.get("role") == "user"]
        if "CAPTURE_COMPACT_PROBE" in json.dumps(users):
            self.compactions += 1
            require(self.compactions <= 5, "Compaction fixture loop exceeded its limit")
            return self.message("Resumen visible de la prueba aislada de compactación.", "compact")
        role = "child" if "CHILD_CAPTURE_PROBE" in json.dumps(users) else "parent"
        with self.lock:
            self.counts[role] += 1
            number = self.counts[role]
        if role == "child":
            if number == 1:
                item = self.call(request, "probe_echo", {}, number)
                item["call_id"] = "child_capture_1"
                item["id"] = "child_capture_item_1"
                return item
            return self.message("CHILD_VISIBLE_FINAL: decidimos usar la cola durable.", "child")
        for item in request.get("input", []):
            if item.get("type", "").endswith("call_output"):
                self.outputs[item.get("call_id", "")] = item.get("output")
        if self.compact and number == 2:
            return self.message("PARENT_VISIBLE_FINAL: terminó la prueba de compactación.", "parent")
        if number == 1:
            self.tools = request.get("tools", [])
            if self.artifacts:
                (self.artifacts / "provider-tools.json").write_text(json.dumps(self.tools, ensure_ascii=False, indent=2), encoding="utf-8")
            return self.call(request, "exec_command", {"cmd": "Write-Error -Message SHELL_VISIBLE_ERROR"}, number)
        if number == 2:
            patch = "*** Begin Patch\n*** Add File: capture-probe.txt\n+EDIT_VISIBLE_MARKER\n*** End Patch"
            self.native_edit = self.find_tool(request, "apply_patch") is not None or self.find_tool(request, "exec") is not None
            if self.native_edit:
                return self.call(request, "apply_patch", patch, number)
            return self.call(request, "exec_command", {"cmd": "Set-Content -LiteralPath capture-probe.txt -Value EDIT_VISIBLE_MARKER"}, number)
        if number == 3:
            return self.call(request, "probe_echo", {}, number)
        if number == 4:
            return self.call(request, "spawn_agent", {"message": "CHILD_CAPTURE_PROBE. Responde con una decisión visible breve sin herramientas.",
                                                        "fork_context": False}, number)
        if number == 5:
            output = next(item["output"] for item in request.get("input", [])
                          if item.get("call_id") == "capture_4" and item.get("type") == "function_call_output")
            candidates = [item["agent_id"] for item in json_values(output)
                          if isinstance(item, dict) and isinstance(item.get("agent_id"), str)]
            require(candidates, "Spawn output did not expose an agent ID")
            self.child_id = candidates[0]
            return self.call(request, "wait_agent", {"targets": [self.child_id], "timeout_ms": 10000}, number)
        if number == 6:
            return self.call(request, "close_agent", {"target": self.child_id}, number)
        require(number == 7, "Unexpected additional parent request")
        return self.message("PARENT_VISIBLE_FINAL: decidimos conservar eventos y lotes entre sesiones.", "parent")

    @staticmethod
    def message(text, role):
        return {"id": "message_" + role, "type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": text}]}

    @staticmethod
    def find_tool(request, name):
        for tool in request.get("tools", []):
            if tool.get("name") == name and tool.get("type") in ("function", "custom"):
                return tool, None
            if tool.get("type") == "namespace":
                for child in tool.get("tools", []):
                    if child.get("name") == name:
                        return child, tool["name"]
        return None

    def call(self, request, name, args, number):
        found = self.find_tool(request, name)
        if not found and name in ("exec_command", "apply_patch"):
            executor = self.find_tool(request, "exec")
            require(executor, f"Code Mode executor unavailable for {name}")
            tool, namespace = executor
            item = {"id": f"capture_item_{number}", "call_id": f"capture_{number}", "name": tool["name"],
                    "type": "custom_tool_call", "input": f"text(await tools.{name}({json.dumps(args)}))"}
            if namespace:
                item["namespace"] = namespace
            return item
        require(found, f"Probe tool not available: {name}")
        tool, namespace = found
        item = {"id": f"capture_item_{number}", "call_id": f"capture_{number}", "name": name}
        if namespace:
            item["namespace"] = namespace
        if tool["type"] == "custom":
            item.update(type="custom_tool_call", input=args)
        else:
            item.update(type="function_call", arguments=json.dumps(args, ensure_ascii=False))
        return item


class EchoTrial(CaptureTrial):
    """One genuine non-memory MCP operation exercises both hook transports."""
    def next(self, request):
        self.counts["parent"] += 1
        number = self.counts["parent"]
        if number == 1:
            return self.call(request, "probe_echo", {}, number)
        require(number == 2, "Unexpected request in capture opt-out fixture")
        outputs = [item["output"] for item in request.get("input", []) if item.get("type") == "function_call_output"
                   and item.get("call_id") == "capture_1"]
        require(len(outputs) == 1 and "MCP_VISIBLE_MARKER" in json.dumps(outputs[0]), "Capture changed the original MCP output")
        return self.message(getattr(self, "final_text", "IGNORED_CAPTURE_VISIBLE_FINAL"), "parent")


class AbortTrial(CaptureTrial):
    def __init__(self):
        super().__init__()
        self.after_ack = threading.Event()
        self.release = threading.Event()

    def next(self, request):
        self.counts["parent"] += 1
        if self.counts["parent"] == 1:
            return self.call(request, "probe_echo", {}, 1)
        require(self.counts["parent"] == 2, "Unexpected request in pre-Stop abort fixture")
        outputs = [item.get("output") for item in request.get("input", []) if item.get("type") == "function_call_output"]
        require("MCP_VISIBLE_MARKER" in json.dumps(outputs), "The abort barrier preceded the actual tool result")
        self.after_ack.set()
        require(self.release.wait(60), "Abort fixture was not released")
        return self.message("THIS_FINAL_RESPONSE_MUST_NEVER_BE_CAPTURED", "aborted")


class ProbeResponses(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        trial = self.server.trial
        try:
            require(self.path == "/v1/responses" and not self.headers.get("Authorization"), "Unexpected endpoint or credential")
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            users = [value for value in request.get("input", []) if value.get("role") == "user"]
            if getattr(self.server, "abort_trial", None) and "ABORT_CAPTURE_PROBE" in json.dumps(users):
                trial = self.server.abort_trial
            item = trial.next(request)
        except Exception as error:
            trial.failure = error
            self.send_error(500, "Capture probe failed")
            return
        response = {"id": "capture_response_" + uuid.uuid4().hex, "object": "response", "status": "in_progress", "output": []}
        usage = {"input_tokens": 0 if item["id"] == "message_compact" else 50000,
                 "output_tokens": 1, "total_tokens": 1 if item["id"] == "message_compact" else 50001}
        events = [{"type": "response.created", "response": response},
                  {"type": "response.output_item.done", "output_index": 0, "item": item},
                  {"type": "response.completed", "response": {**response, "status": "completed", "output": [item],
                                                              **({"usage": usage} if trial.compact else {})}}]
        data = "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        try:
            self.wfile.write(data)
        except (ConnectionError, OSError):
            if not isinstance(trial, AbortTrial) or not trial.release.is_set():
                raise


def probe_hooks(base, compact=False):
    require(os.name == "nt", "The hook launcher probe currently targets Windows")
    project = base / "project"
    initialize_project(project)
    writer, output = base / "reviewed_hook_writer.py", base / "hook-events"
    writer.write_text(PROBE_WRITER, encoding="utf-8")
    with ThreadingHTTPServer(("127.0.0.1", 0), ProbeResponses) as server:
        env = safe_mock_environment(base, server.server_port)
        home = Path(env["CODEX_HOME"])
        config_path = home / "config.toml"
        config = config_path.read_text(encoding="utf-8")
        config_path.write_text(config + '\n[features]\nhooks = true\n', encoding="utf-8")
        rules = home / "rules"
        rules.mkdir()
        shell_script = 'print("SHELL_VISIBLE_BEFORE_ERROR"); raise SystemExit(7)'
        (rules / "capture-probe.rules").write_text(
            f"prefix_rule(pattern={json.dumps([sys.executable, '-I', '-c', shell_script])}, decision=\"allow\")\n"
            'prefix_rule(pattern=["Write-Error","-Message","SHELL_VISIBLE_ERROR"], decision="allow")\n'
            'prefix_rule(pattern=["Set-Content","-LiteralPath","capture-probe.txt","-Value","EDIT_VISIBLE_MARKER"], decision="allow")\n',
            encoding="utf-8")
        specification = hook_configuration(writer, output)
        (home / "hooks.json").write_text(json.dumps(specification, indent=2), encoding="utf-8")
        review = verify_only_reviewed_hooks(home, project, specification, writer)
        disabled_context = (f"mcp_servers.context_mode={{command={json.dumps(sys.executable)},"
                            'args=["-I","-c","raise SystemExit(1)"],enabled=false}')
        metadata_dir = base / "mcp-metadata"
        fixture_server = (f"mcp_servers.capture_probe={{command={json.dumps(sys.executable)},"
                          f"args={json.dumps(['-I', '-B', str(Path(__file__).resolve()), '--fixture-mcp', '--metadata-dir', str(metadata_dir)])},required=true}}")
        args = [str(codex_path()), "exec", "--ephemeral", "--json", "--sandbox", "workspace-write", "--disable", "code_mode",
                "--trust", "--dangerously-bypass-hook-trust", "-c", disabled_context, "-c", fixture_server,
                "--cd", str(project)]
        if compact:
            args += ["-c", "model_auto_compact_token_limit=200", "-c", 'compact_prompt="CAPTURE_COMPACT_PROBE: resume la prueba visible."']
        server.trial = trial = CaptureTrial(base, compact=compact)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            try:
                session = run_session(args, "PARENT_CAPTURE_PROBE. Usa herramientas locales y un subagente para la prueba aislada.", env, project, 120)
            except Exception:
                if trial.failure:
                    raise trial.failure
                raise
        finally:
            server.shutdown()
    rows = [json.loads(path.read_text(encoding="utf-8")) for path in sorted(output.glob("*.json"))]
    visible = [item for item in session["items"] if item.get("type") != "reasoning"]
    (base / "visible-session.json").write_text(json.dumps(visible, ensure_ascii=False, indent=2), encoding="utf-8")
    (base / "tool-outputs.json").write_text(json.dumps(trial.outputs, ensure_ascii=False, indent=2), encoding="utf-8")
    metadata = [json.loads(path.read_text(encoding="utf-8")) for path in metadata_dir.glob("*.json")]
    by_event = {event: [row for row in rows if row.get("hook_event_name") == event] for event in HOOK_EVENTS}
    report = {"suite": "memory_hook_fields_probe", "provider": "scripted_local_responses_no_model",
              "codex_version": subprocess.check_output([str(codex_path()), "--version"], text=True).strip(),
              "thread_id": session["thread_id"], "event_counts": {event: len(items) for event, items in by_event.items()},
              "observed_fields": {event: sorted({key for row in items for key in row["event_keys"]}) for event, items in by_event.items()},
              "tool_names": sorted({row.get("tool_name", "") for row in rows if row.get("tool_name")}),
              "native_edit_available": trial.native_edit, "provider_requests": trial.counts,
              "compaction_requests": trial.compactions,
              "native_edit_observed": any(item.get("type") == "file_change" for item in visible),
              "mcp_metadata": metadata,
              "limitations": [] if compact else ["Compaction is not forced by this probe; absence is not a support claim."], **review}
    if compact:
        require(by_event["PreCompact"] and by_event["PostCompact"], "The forced compaction did not produce both hooks")
    (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return report


def install_capture_package(base, binary, port):
    package = ROOT / "plugins/cdx-mem"
    project, other = base / "project", base / "other-project"
    initialize_project(project)
    initialize_project(other)
    env = safe_mock_environment(base, port)
    home = Path(env["CODEX_HOME"])
    config = home / "config.toml"
    config.write_text(config.read_text(encoding="utf-8") + '\n[features]\nhooks = true\n', encoding="utf-8")
    rules = home / "rules"
    rules.mkdir()
    (rules / "capture.rules").write_text('prefix_rule(pattern=["Write-Error","-Message","SHELL_VISIBLE_ERROR"], decision="allow")\n'
                                         'prefix_rule(pattern=["Set-Content","-LiteralPath","capture-probe.txt","-Value","EDIT_VISIBLE_MARKER"], decision="allow")\n', encoding="utf-8")
    for arguments in (("plugin", "marketplace", "add", ROOT), ("plugin", "add", "cdx-mem@alias-local")):
        completed = subprocess.run([str(codex_path()), *map(str, arguments)], cwd=project, env=env,
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                   encoding="utf-8", errors="replace", timeout=60)
        require(completed.returncode == 0, f"Fixture plugin installation failed: {completed.stderr[-1000:]}")
    profile = tomllib.loads(config.read_text(encoding="utf-8"))
    require(profile.get("plugins") == {"cdx-mem@alias-local": {"enabled": True}}, "Unreviewed plugin enabled")
    require("hooks" not in profile and not (home / "hooks.json").exists(), "Unexpected profile hooks")
    require(not (Path(os.environ.get("ProgramData", "C:/ProgramData")) / "OpenAI/Codex").exists(), "System hook sources are not isolated")
    for ancestor in (project, *project.parents):
        require(not (ancestor / ".codex/hooks.json").exists(), "Unexpected ancestor hooks")
        for layer_path in (ancestor / ".codex/config.toml", ancestor / ".codex/requirements.toml"):
            if layer_path.exists():
                layer = tomllib.loads(layer_path.read_text(encoding="utf-8"))
                require("hooks" not in layer and not layer.get("plugins"), "Unexpected inline hooks or plugins")
    return _review_capture_install(package, binary, env, home, project, other)


def review_product_hooks(hooks):
    require(set(hooks) == set(HOOK_EVENTS), "Unexpected lifecycle hook set")
    for event, groups in hooks.items():
        require(len(groups) == 1 and len(groups[0]["hooks"]) == 1,
                "Each product event must have exactly one reviewed handler")
        group, = groups
        if event in MCP_EVENTS:
            primary, = group["hooks"]
            require(primary["type"] == "mcp_tool" and primary["server"] == "cdx_mem" and
                    primary["tool"] == "hook_event" and not primary.get("async") and
                    primary["input"]["event"]["hook_event_name"] == event, "Unreviewed MCP hook")
        else:
            command, = group["hooks"]
            require(command["type"] == "command" and command["commandWindows"] == HOOK_COMMAND
                    and not command.get("async"), "Unreviewed command hook")


def _review_capture_install(package, binary, env, home, project, other):
    manifests = [path for path in (home / "plugins/cache").rglob("plugin.json")
                 if path.parent.name == ".codex-plugin" and json.loads(path.read_bytes()).get("name") == "cdx-mem"]
    require(len(manifests) == 1, "Expected one installed memory plugin")
    installed = manifests[0].parent.parent
    manifest = json.loads(manifests[0].read_bytes())
    require(manifest == json.loads((package / ".codex-plugin/plugin.json").read_bytes()), "Installed manifest changed")
    hook_path = (installed / manifest["hooks"]).resolve()
    require(hook_path.is_relative_to(installed.resolve()), "Hook file escapes its package")
    require(hook_path.read_bytes() == (package / manifest["hooks"]).read_bytes(), "Installed hooks changed")
    review_product_hooks(json.loads(hook_path.read_bytes())["hooks"])
    require((installed / ".mcp.json").read_bytes() == (package / ".mcp.json").read_bytes(), "Package MCP declaration changed")
    from memory_package import installed_package
    reviewed_root, installed_binary = installed_package(home, env=env, project=project)
    require(reviewed_root == installed, "Package review selected another installed root")
    require(sha256(installed_binary.read_bytes()).digest() == sha256(binary.read_bytes()).digest(), "Package executable is stale")
    bootstrap = (installed / "bin/cdx-mem.cjs").resolve()
    require(bootstrap.is_relative_to(installed.resolve()) and bootstrap.read_bytes() == (package / "bin/cdx-mem.cjs").read_bytes(), "Unreviewed installed hook bootstrap")
    (home.parent / "capture-package-review.json").write_text(json.dumps({
        "reviewed_installed_hook_sha256": sha256(hook_path.read_bytes()).hexdigest(),
        "reviewed_installed_bootstrap_sha256": sha256(bootstrap.read_bytes()).hexdigest(),
        "bootstrap_matches_source": True, "only_fixture_profile_and_installed_commands_trusted": True,
    }, indent=2), encoding="utf-8")
    return env, home, project, other, installed_binary, hook_path


def capture_package(base, binary, abort_before_stop=False):
    with ThreadingHTTPServer(("127.0.0.1", 0), ProbeResponses) as server:
        env, home, project, other, installed, hook_path = install_capture_package(base, binary, server.server_port)
        disabled = (f"mcp_servers.context_mode={{command={json.dumps(sys.executable)},"
                    'args=["-I","-c","raise SystemExit(1)"],enabled=false}')
        fixture = (f"mcp_servers.capture_probe={{command={json.dumps(sys.executable)},"
                   f"args={json.dumps(['-I', '-B', str(Path(__file__).resolve()), '--fixture-mcp'])},required=true}}")
        args = [str(codex_path()), "exec", "--ephemeral", "--json", "--sandbox", "workspace-write", "--disable", "code_mode",
                "--trust", "--dangerously-bypass-hook-trust", "-c", disabled, "-c", fixture, "--cd", str(project)]
        require(not any("mcp_servers.cdx_mem" in argument for argument in args), "Memory MCP was overridden")
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            if abort_before_stop:
                env["CDX_MEM_WORKER_HOST"] = "scheduled"
                return _capture_aborted_sequence(base, binary, installed, env, home, project, server, args)
            sessions = []
            for label in ("a", "b"):
                server.trial = trial = CaptureTrial(base)
                try:
                    session = run_session(args, f"PARENT_CAPTURE_PROBE {label}. Prueba sintética con un subagente; sin memoria manual.", env, project, 120)
                except Exception:
                    if trial.failure:
                        raise trial.failure
                    raise
                sessions.append(session)
                visible = [item for item in session["items"] if item.get("type") != "reasoning"]
                require(not any(item.get("type") == "mcp_tool_call" and item.get("tool") == "memory_save" for item in visible), "Automatic capture called memory_save")
                (base / f"visible-session-{label}.json").write_text(json.dumps(visible, ensure_ascii=False, indent=2), encoding="utf-8")
            report = _inspect_automatic_capture(base, binary, installed, env, home, project, other, hook_path, sessions)
            report["opt_out_checks"] = _check_capture_opt_out(base, server, args, env, home, project, installed)
            (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            return report
        finally:
            server.shutdown()
            for database in home.rglob("memory.sqlite3"):
                try:
                    json_command(installed, database, project, "worker", "stop", env=env, timeout=8)
                except (OSError, AssertionError, subprocess.TimeoutExpired):
                    pass


def _capture_aborted_sequence(base, binary, installed, env, home, project, server, args):
    aborted = server.abort_trial = AbortTrial()
    healthy = server.trial = EchoTrial()
    healthy.final_text = "HEALTHY_B_VISIBLE_FINAL"
    visible_events = []
    worker_start = {"timeout_seconds": 5, "verified": False, "samples": []}
    errors = tempfile.TemporaryFile()
    process = subprocess.Popen(args + ["-"], cwd=project, env=env, stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, stderr=errors, text=True, encoding="utf-8", errors="replace")

    def read_visible():
        for line in process.stdout:
            row = json.loads(line)
            if row.get("item", {}).get("type") != "reasoning":
                visible_events.append(row)

    reader = threading.Thread(target=read_visible, daemon=True)
    reader.start()
    try:
        process.stdin.write("ABORT_CAPTURE_PROBE. Decidimos usar SQLite WAL. Consulta únicamente el eco MCP.\n")
        process.stdin.close()
        require(aborted.after_ack.wait(20), "The abort session did not reach its post-tool ACK barrier")
        if aborted.failure:
            raise aborted.failure
        session_a = wait_until(lambda: next((row["thread_id"] for row in visible_events if row.get("type") == "thread.started"), None), "aborted thread ID", 3)
        database, = home.rglob("memory.sqlite3")
        call = lambda *arguments: json_command(installed, database, project, *arguments, env=env)
        started_waiting = time.monotonic()
        def verified_initial_worker():
            sample = {"after_ack_ms": round((time.monotonic() - started_waiting) * 1000)}
            try:
                status = worker_state(json_command(installed, database, project, "worker", "status", env=env, timeout=3))
                sample["status"] = status
            except (OSError, AssertionError, subprocess.TimeoutExpired) as error:
                sample["error"] = str(error)[:1000]
                status = None
            worker_start["samples"].append(sample)
            worker_start["verified"] = bool(status and status["running"] and status["process_identity_verified"])
            (base / "worker-start-status.json").write_text(json.dumps(worker_start, indent=2), encoding="utf-8")
            return status if worker_start["verified"] else None
        initial = wait_until(verified_initial_worker, "a running worker with verified identity after the hook ACK", worker_start["timeout_seconds"])
        events = capture_value(call("capture", "events", "--limit", "100"), "events")
        require(any(row["event"]["session_id"] == session_a and row["event"]["kind"] == "PostToolUse" and
                    "MCP_VISIBLE_MARKER" in json.dumps(row["event"]["payload"].get("tool_response")) for row in events),
                "The first session's tool result was not durably acknowledged before the kill")
        require(process.poll() is None, "The first CLI already exited before the concurrency check")
        second = run_session(args, "Consulta solamente el eco MCP en esta segunda conversación.", env, project, 60)
        if healthy.failure:
            raise healthy.failure
        require(second["thread_id"] != session_a and second["final"] == "HEALTHY_B_VISIBLE_FINAL" and process.poll() is None,
                "The second independent Codex conversation did not overlap the live first CLI")
        with closing(sqlite3.connect(f"file:{database.as_posix()}?mode=ro", uri=True)) as connection:
            no_batch = connection.execute("SELECT COUNT(*) FROM capture_batches b JOIN capture_jobs j ON j.id=b.job_id WHERE j.session_id=?", (session_a,)).fetchone()[0] == 0
            lease_deadline = connection.execute("SELECT MIN(expires_at_ms) FROM capture_clients WHERE session_id=?", (session_a,)).fetchone()[0]
        pre_kill_at = time.time_ns() // 1_000_000
        require(no_batch, "The abandoned batch was already prepared before the kill, invalidating this fixture")
        require(lease_deadline is not None and lease_deadline > pre_kill_at + 1000,
                "The abandoned client lease has insufficient lifetime before the kill")
        process.kill()  # Own Popen process handle, never a PID looked up from user state.
        kill_requested_at = time.time_ns() // 1_000_000
        process.wait(timeout=5)
        require(kill_requested_at < lease_deadline, "The kill raced the client lease deadline")
        killed_at = time.monotonic()
        aborted.release.set()
        reader.join(timeout=3)
        (base / "aborted-visible-events.jsonl").write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in visible_events), encoding="utf-8")
        pre_kill = {"no_batch": no_batch, "checked_at_ms": pre_kill_at, "lease_deadline_ms": lease_deadline,
                    "lease_remaining_ms": lease_deadline - pre_kill_at, "kill_requested_at_ms": kill_requested_at}
        return _inspect_aborted_capture(base, binary, database, call, initial, session_a, second, process.pid, killed_at, pre_kill)
    except Exception as error:
        (base / "abort-failure.json").write_text(json.dumps({"error": str(error)[:2000],
            "owned_cli_pid": process.pid, "owned_cli_exit_code": process.poll(), "worker_start": worker_start}, indent=2), encoding="utf-8")
        raise
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)
        aborted.release.set()
        reader.join(timeout=3)
        if not reader.is_alive():
            process.stdout.close()
            (base / "aborted-visible-events.jsonl").write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in visible_events), encoding="utf-8")
        errors.seek(0)
        (base / "abort-cli.stderr.log").write_bytes(errors.read())
        errors.close()


def _inspect_aborted_capture(base, binary, database, call, initial, session_a, second, cli_pid, killed_at, pre_kill):
    identity = {key: initial["worker"][key] for key in ("pid", "birth")}
    observed = []

    def prepared_without_a_new_hook():
        sample = {"after_kill_ms": round((time.monotonic() - killed_at) * 1000)}
        try:
            status = worker_state(call("worker", "status"))
            sample["status"] = status
        except (OSError, AssertionError, subprocess.TimeoutExpired) as error:
            sample["error"] = str(error)[:1000]
            observed.append(sample)
            (base / "worker-liveness-after-kill.json").write_text(json.dumps(observed, indent=2), encoding="utf-8")
            raise
        observed.append(sample)
        (base / "worker-liveness-after-kill.json").write_text(json.dumps(observed, indent=2), encoding="utf-8")
        require(status["running"] and status["process_identity_verified"] and
                all(status["worker"][key] == value for key, value in identity.items()),
                "The original worker died or was replaced after its Codex CLI was killed")
        batches = capture_value(call("capture", "batches", "--limit", "100"), "batches")
        return (status, batches) if any(batch["payload"]["context"]["session_id"] == session_a for batch in batches) else None

    status, batches = wait_until(prepared_without_a_new_hook, "autonomous preparation after the abandoned client lease", 35)
    first = [batch for batch in batches if batch["payload"]["context"]["session_id"] == session_a]
    healthy = [batch for batch in batches if batch["payload"]["context"]["session_id"] == second["thread_id"]]
    require(first and all(batch["payload"]["context"]["incomplete"] and
                          "turn_stop_not_captured" in batch["payload"]["context"]["gaps"] for batch in first),
            "The abandoned session was not explicitly marked incomplete with its missing Stop")
    require(healthy and all(not batch["payload"]["context"]["incomplete"] for batch in healthy), "The healthy session was marked incomplete")
    require(all(all(row["event"]["session_id"] == batch["payload"]["context"]["session_id"] for row in batch["payload"]["events"])
                for batch in batches), "A batch mixed two independent sessions")
    events = capture_value(call("capture", "events", "--limit", "100"), "events")
    require(not any(row["event"]["session_id"] == session_a and row["event"]["kind"] in ("Stop", "SessionEnd") for row in events),
            "The aborted CLI emitted Stop/SessionEnd, invalidating the pre-Stop crash scenario")
    require("THIS_FINAL_RESPONSE_MUST_NEVER_BE_CAPTURED" not in json.dumps(events), "A post-mortem response was captured")
    report = {"suite": "memory_codex_death_before_stop", "passed": True, "provider": "scripted_local_responses_no_model",
              "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "database": str(database),
              "aborted_session_id": session_a, "healthy_session_id": second["thread_id"], "killed_own_cli_pid": cli_pid,
              "worker_identity": identity, "initial_worker_status": initial, "final_worker_status": status,
              "same_worker_without_new_hooks_or_start": True,
              "pre_kill": pre_kill,
              "two_root_conversations_overlapped": True, "preparation_after_kill_ms": round((time.monotonic() - killed_at) * 1000),
              "abandoned_batch_ids": [batch["id"] for batch in first], "observer_enabled": status["observer_enabled"],
              "checks": ["tool_ack_verified_durable_before_kill", "no_batch_and_live_lease_immediately_before_kill", "killed_only_owned_popen_handle", "no_stop_or_end_for_aborted_session",
                         "same_worker_pid_and_birth_survived", "inspection_commands_only_after_kill", "lease_expiry_sealed_without_new_hook",
                         "abandoned_batch_incomplete_with_gaps", "healthy_session_complete", "sessions_not_mixed"]}
    (base / "worker-liveness-after-kill.json").write_text(json.dumps(observed, indent=2), encoding="utf-8")
    (base / "abandoned-and-healthy-batches.json").write_text(json.dumps(batches, ensure_ascii=False, indent=2), encoding="utf-8")
    (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return report


def _check_capture_opt_out(base, server, args, env, home, project, installed):
    database, = home.rglob("memory.sqlite3")
    count = lambda: capture_value(json_command(installed, database, project, "capture", "status", env=env), "capture")["events"]
    initial = count()
    policy = project / ".codex/memory.json"
    policy.parent.mkdir(exist_ok=True)
    checks = []
    for label, changes in (("project_disabled", {}), ("environment_disabled", {"CDX_MEM_CAPTURE": "0"}),
                           ("observer_excluded", {"CDX_MEM_OBSERVER": "1"})):
        if label == "project_disabled":
            policy.write_text('{"capture":{"enabled":false}}', encoding="utf-8")
        elif policy.exists():
            policy.unlink()
        server.trial = trial = EchoTrial(base)
        try:
            result = run_session(args, "Consulta solamente el eco MCP de la prueba aislada.", {**env, **changes}, project, 60)
        except Exception:
            if trial.failure:
                raise trial.failure
            raise
        require(result["final"] == "IGNORED_CAPTURE_VISIBLE_FINAL", "Capture opt-out changed the original result")
        require(count() == initial, f"Disabled capture persisted events in {label}")
        visible = [item for item in result["items"] if item.get("type") != "reasoning"]
        (base / f"visible-session-{label}.json").write_text(json.dumps(visible, ensure_ascii=False, indent=2), encoding="utf-8")
        checks.append({"scenario": label, "thread_id": result["thread_id"], "events_added": 0,
                       "command_and_mcp_hooks_exercised": True, "original_result_preserved": True})
    return checks


def _inspect_automatic_capture(base, binary, installed, env, home, project, other, hook_path, sessions):
    require(sessions[0]["thread_id"] != sessions[1]["thread_id"], "Capture reused an earlier thread")
    databases = list(home.rglob("memory.sqlite3"))
    require(len(databases) == 1, "Command hooks and MCP did not share one database")
    database = databases[0]
    call = lambda *arguments: json_command(installed, database, project, *arguments, env=env)
    prepared = wait_until(lambda: (value if (value := worker_state(call("worker", "status")))["capture"]["pending"] == 0 and
                                   value["capture"]["running"] == 0 and value["capture"]["awaiting_provider"] >= 2 else None),
                          "automatic capture preparation", 30)
    events = capture_value(call("capture", "events", "--limit", "100"), "events")
    batches = capture_value(call("capture", "batches", "--limit", "100"), "batches")
    session_ids = {session["thread_id"] for session in sessions}
    require(session_ids <= {row["event"]["session_id"] for row in events}, "An automatic session is missing")
    finals = [row["event"]["payload"].get("last_assistant_message", "") for row in events
              if row["event"]["kind"] in ("Stop", "SubagentStop")]
    require(any("PARENT_VISIBLE_FINAL" in value for value in finals) and any("CHILD_VISIBLE_FINAL" in value for value in finals),
            "Capture lost visible final-response fields")
    posts = [row["event"]["payload"] for row in events if row["event"]["kind"] == "PostToolUse"]
    require(any(payload.get("tool_name") == "Bash" and "SHELL_VISIBLE_ERROR" in json.dumps(payload.get("tool_response"), ensure_ascii=False)
                for payload in posts), "The captured tool_response lost executed-error output")
    require(any(payload.get("tool_name") == "mcp__capture_probe__probe_echo" and
                "MCP_VISIBLE_MARKER" in json.dumps(payload.get("tool_response"), ensure_ascii=False) for payload in posts),
            "The captured tool_response lost the actual MCP output")
    require(all(any(item.get("type") == "mcp_tool_call" and item.get("server") == "capture_probe" and
                    item.get("tool") == "probe_echo" and item.get("status") == "completed" and item.get("error") is None and
                    any(block.get("text") == "MCP_VISIBLE_MARKER" for block in (item.get("result") or {}).get("content", []))
                    for item in session["items"]) for session in sessions), "Capture changed the original MCP result")
    require(all(any(item.get("type") == "command_execution" and item.get("exit_code", 0) != 0 and
                    "SHELL_VISIBLE_ERROR" in item.get("aggregated_output", "") for item in session["items"]) for session in sessions),
            "The CLI did not execute and fail the synthetic error command")
    require((project / "capture-probe.txt").read_text(encoding="utf-8").strip() == "EDIT_VISIBLE_MARKER" and
            any(payload.get("tool_name") == "Bash" and "Set-Content" in json.dumps(payload.get("tool_input")) for payload in posts),
            "An actual fixture edit was not captured")
    kinds = {row["event"]["kind"] for row in events}
    require({"SessionStart", "UserPromptSubmit", "PostToolUse", "Stop", "SubagentStart", "SubagentStop", "SessionEnd"} <= kinds,
            "A demonstrated lifecycle event is absent")
    require(any(row["event"].get("agent_id") and row["event"]["session_id"] in session_ids for row in events), "Subagent attribution lost")
    for session in sessions:
        children = {child for item in session["items"] if item.get("type") == "collab_tool_call" and item.get("tool") == "spawn_agent"
                    for child in item.get("receiver_thread_ids", [])}
        require(children, "The fixture did not create a real Codex subagent")
        for child in children:
            for kind in ("UserPromptSubmit", "PostToolUse"):
                require(any(row["event"]["kind"] == kind and row["event"].get("agent_id") == child and
                            row["event"]["session_id"] == session["thread_id"] and row["event"].get("turn_id") for row in events),
                        f"A subagent's {kind} was attributed to another actor")
            require(any(batch["payload"]["context"].get("agent_id") == child and
                        batch["payload"]["context"]["session_id"] == session["thread_id"] for batch in batches),
                    "Prepared batches lost the subagent's parent-session relationship")
    require(len({row["id"] for row in events}) == len(events), "Automatic event IDs duplicated")
    require(all(batch["state"] == "awaiting_provider" and batch["payload"]["context"]["captured_from"] == "visible_hooks" and
                os.path.samefile(batch["payload"]["context"]["project_root"], project) for batch in batches), "Batch project/source mismatch")
    outsider = json_command(installed, database, other, "capture", "events", "--limit", "100", env=env)
    require(capture_value(outsider, "events") == [], "Capture leaked across projects")
    require(call("status")["status"]["active"] == 0 and not prepared["observer_enabled"], "Capture created inferred memories")
    (base / "captured-events.json").write_text(json.dumps(events, ensure_ascii=False, indent=2), encoding="utf-8")
    (base / "prepared-batches.json").write_text(json.dumps(batches, ensure_ascii=False, indent=2), encoding="utf-8")
    report = {"suite": "memory_automatic_capture_package", "passed": True, "provider": "scripted_local_responses_no_model",
              "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "database": str(database), "session_ids": sorted(session_ids),
              "events": len(events), "batches": len(batches), "event_kinds": sorted(kinds), "observer_enabled": False,
              "reviewed_hook_sha256": sha256(hook_path.read_bytes()).hexdigest(),
              "checks": ["unchanged_installed_hooks_and_mcp", "two_new_sessions_without_memory_save", "one_database", "visible_final_capture",
                         "executed_error_output", "mcp_output", "subagent_attribution", "durable_batches", "project_isolation", "no_semantic_inference"],
              "limitations": ["Native apply_patch is not advertised by the mock metadata; native edit coverage is not claimed.",
                              "PreCompact/PostCompact need a separate forced-compaction probe."]}
    (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe-hooks", action="store_true")
    parser.add_argument("--probe-compact", action="store_true")
    parser.add_argument("--abort-before-stop", action="store_true")
    parser.add_argument("--fixture-mcp", action="store_true")
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--metadata-dir", type=Path)
    args = parser.parse_args()
    if args.fixture_mcp:
        return probe_mcp(args.metadata_dir)
    runner = (lambda base: probe_hooks(base, compact=args.probe_compact)) if (args.probe_hooks or args.probe_compact) else lambda base: capture_package(base, args.binary.resolve(strict=True), args.abort_before_stop)
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=False)
        result = runner(args.artifacts.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="memory-hooks-probe-") as directory:
            result = runner(Path(directory))
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
