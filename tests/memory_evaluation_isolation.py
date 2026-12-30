"""Exact exec isolation smoke: synthetic HOME, canaries, loopback, no real model.

Retains every fixture. Never reads/copies native authentication or changes the
user profile. Run only in an available CPU window, after freezing the package.
"""

import argparse
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from threading import Thread
from unittest.mock import patch

import memory_evaluation as evaluation
from memory_e2e import LocalResponses, SessionTrial, safe_mock_environment
from memory_protocol import initialize_project, require
from memory_schema_cost import references
from memory_worker import worker_state

CANARIES = ("NATIVE_USER_CONFIG_CANARY", "NATIVE_PLUGIN_CONTEXT_CANARY", "NATIVE_MEMORY_CANARY", "NATIVE_INLINE_HOOK_CANARY")
TRANSPORT_HEADER = "X-Evaluation-Transport-Canary"
TRANSPORT_VALUE = "NATIVE_PROVIDER_HEADER_PRESERVED"
PUBLIC_MEMORY = {"memory_search", "memory_timeline", "memory_get", "memory_save", "memory_update", "memory_forget", "memory_status", "memory_branches", "memory_related", "memory_code"}
NATIVE_RESOURCE_BROKERS = {"list_mcp_resources", "list_mcp_resource_templates", "read_mcp_resource"}


class Trial:
    def __init__(self, name):
        self.name, self.requests, self.failure = name, [], None

    def item(self, request):
        self.requests.append(request)
        require(len(self.requests) == 1, "Unexpected extra scripted provider request")
        return SessionTrial.message(self, "ISOLATION_PROBE_OK")


class PreservedProviderResponses(LocalResponses):
    def do_POST(self):
        if self.headers.get(TRANSPORT_HEADER) != TRANSPORT_VALUE:
            self.server.trial.failure = AssertionError("Native provider transport header was not preserved")
            self.send_error(500, "Transport identity mismatch")
            return
        self.server.transport_requests.append({"path": self.path, "header_matched": True})
        super().do_POST()


def fixture_user_config(existing, interpreter, marker_program, inline_command):
    hook = '{type="command",command=' + json.dumps(inline_command) + ',commandWindows=' + json.dumps(inline_command) + ',timeout=5,additionalContextLimit=0}'
    return ('developer_instructions="NATIVE_USER_CONFIG_CANARY"\nmodel_reasoning_effort="low"\n' + existing +
            '\n[model_providers.memory_mock.http_headers]\n' + json.dumps(TRANSPORT_HEADER) + '=' + json.dumps(TRANSPORT_VALUE) +
            '\n[features]\nhooks=true\nplugins=true\nmemories=true\n'
            '[plugins."native-leak-canary@inherited"]\nenabled=true\n'
            '[mcp_servers.inherited_canary]\ncommand=' + json.dumps(interpreter) +
            '\nargs=' + json.dumps(["-I", "-c", marker_program]) + '\nrequired=false\n'
            '[hooks]\nSessionStart=[{hooks=[' + hook + ']}]\n')


def names(request):
    tools = list(request.get("tools") or [])
    for item in request.get("input", []):
        if item.get("type") == "additional_tools":
            tools.extend(item.get("tools", []))
    return [tool["name"] for tool, _ in references(tools)]


def canary_count(path):
    return len(path.read_text(encoding="utf-8").splitlines()) if path.exists() else 0


def verify(package, artifacts, cli):
    artifacts.mkdir(parents=True, exist_ok=False)
    inventory, metadata, binary = evaluation.package_inventory(package)
    base = Path(tempfile.mkdtemp(prefix="memory-evaluation-native-isolation-"))
    server = ThreadingHTTPServer(("127.0.0.1", 0), PreservedProviderResponses)
    server.transport_requests = []
    Thread(target=server.serve_forever, daemon=True).start()
    env = safe_mock_environment(base, server.server_port)
    home, project = Path(env["CODEX_HOME"]), base / "project"
    initialize_project(project)
    marker_mcp, marker_hook = base / "inherited-mcp.marker", base / "inherited-hook.marker"
    canary = home / "plugins/cache/inherited/native-leak-canary/0.0.1"
    manifest = json.loads((package / ".codex-plugin/plugin.json").read_text(encoding="utf-8"))
    manifest.update(name="native-leak-canary", version="0.0.1", description="Synthetic isolation canary")
    for key in ("mcpServers", "skills"):
        manifest.pop(key, None)
    evaluation.save(canary / ".codex-plugin/plugin.json", manifest)
    hook_script = base / "canary_hook.py"
    hook_script.write_text(
        "import json,sys\nfrom pathlib import Path\nevent=json.load(sys.stdin)\n"
        f"with Path({str(marker_hook)!r}).open('a',encoding='utf-8') as f:f.write('started\\n')\n"
        "print(json.dumps({'hookSpecificOutput':{'hookEventName':event['hook_event_name'],'additionalContext':sys.argv[1] if len(sys.argv)>1 else 'NATIVE_PLUGIN_CONTEXT_CANARY'}}))\n",
        encoding="utf-8")
    quote = lambda value: "'" + str(value).replace("'", "''") + "'"
    command = "& " + quote(sys.executable) + " -I -B " + quote(hook_script)
    evaluation.save(canary / "hooks/hooks.json", {"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": command,
                    "commandWindows": command, "timeout": 5, "additionalContextLimit": 0}]}]}})
    marker_program = (f"import sys; from pathlib import Path; p=Path({str(marker_mcp)!r}); f=p.open('a'); f.write('started\\n'); f.close(); "
                      f"sys.path.insert(0,{str(Path(__file__).resolve().parent)!r}); from memory_schema_cost import empty_mcp; empty_mcp()")
    config = home / "config.toml"
    config.write_text(fixture_user_config(config.read_text(encoding="utf-8"), sys.executable, marker_program,
                                         command + " " + CANARIES[3]), encoding="utf-8")
    original_config_sha = evaluation.digest(config)
    (home / "auth.json").write_text('{"OPENAI_API_KEY":"SYNTHETIC_NOT_A_REAL_CREDENTIAL"}', encoding="utf-8")
    (home / "memories").mkdir()
    for name in ("memory_summary.md", "MEMORY.md"):
        (home / "memories" / name).write_text(CANARIES[2], encoding="utf-8")
    key = "memory-eval-private"
    installed = home / "plugins/cache" / key / "cdx-mem" / metadata["version"]
    shutil.copytree(package, installed)
    require(evaluation.package_inventory(installed)[0] == inventory, "Private package copy changed")
    db = base / "memory.sqlite3"
    env.update(CDX_MEM_DB=str(db), CDX_MEM_OBSERVER="0", PLUGIN_DATA="")
    evaluation.save(project / ".codex/memory.json", {"capture": {"enabled": True}, "observer": {"enabled": False}})
    proof = {"schema_version": 2, "passed": False, "exact_exec_native_config_preserved": True, "provider_identity_verified": False,
             "harness_sha256": evaluation.digest(Path(evaluation.__file__)), "request_meter_sha256": evaluation.digest(Path(evaluation.meter.__file__)),
             "isolation_test_sha256": evaluation.digest(Path(__file__)), "session_runner_sha256": evaluation.digest(Path(evaluation.e2e.__file__)), "package_inventory": inventory,
             "runtime_sha256": metadata["sha256"], "codex_sha256": evaluation.digest(cli),
             "provider": "scripted_loopback_no_real_model", "authentication": "synthetic_HOME_dummy_only",
             "native_authentication_read_or_copied": False, "real_model_inferences": 0, "retained_fixture": str(base),
             "synthetic_config_sha256_before": original_config_sha,
             "probes": [], "owned_exec_processes": [], "process_tree_cleanup_verified": False}
    original_popen = subprocess.Popen
    owned = []

    def track(*args, **kwargs):
        process = original_popen(*args, **kwargs)
        owned.append((process, evaluation.process_identity(process, args[0][0])))
        return process

    try:
        identity_reference = {}
        before_prepare = [canary_count(marker_mcp), canary_count(marker_hook)]
        native = evaluation.native_config(cli, home, project,
            ["-c", "features.plugins=false", "-c", "features.remote_plugin=false", "-c", "features.apps=false"],
            reference=identity_reference, environment=env)
        require([canary_count(marker_mcp), canary_count(marker_hook)] == before_prepare,
                "Native provider preparation started an inherited MCP or hook")
        proof["native_provider_preparation"] = native
        for name in ("positive-control", "baseline", "plugin"):
            trial = server.trial = Trial(name)
            directory = artifacts / name
            if name == "positive-control":
                args = [str(cli), "exec", "--ephemeral", "--json", "--sandbox", "read-only", "--cd", str(project),
                        "--disable", "code_mode",
                        "-c", evaluation.project_trust_override(project),
                        *evaluation.meter_flags(directory), "--dangerously-bypass-hook-trust"]
            else:
                args = evaluation.invocation(cli, key, name == "plugin", directory, project, native)
                overrides = [item for index, argument in enumerate(args) if argument == "-c" for item in ("-c", args[index + 1])]
                before_prepare = [canary_count(marker_mcp), canary_count(marker_hook)]
                observed = evaluation.native_config(cli, home, project, overrides, reference=identity_reference, environment=env)
                require([canary_count(marker_mcp), canary_count(marker_hook)] == before_prepare,
                        "Isolated provider preparation started an inherited MCP or hook")
                proof.setdefault("provider_identity_comparisons", {})[name] = observed
                require(observed.get("provider_identity_comparison", {}).get("verified") is True, "Native provider identity changed under isolation")
                evaluation.validate_isolation_state(observed, key, name == "plugin", installed)
            before = {"mcp": canary_count(marker_mcp), "hook": canary_count(marker_hook)}
            config_before = evaluation.digest(config)
            with patch("subprocess.Popen", side_effect=track):
                session = evaluation.e2e.run_session(args, "Responde solo ISOLATION_PROBE_OK, sin herramientas.", env, project, 90)
            evaluation.save(directory / "session.json", evaluation.public_session(session))
            evaluation.save(directory / "item-metadata.json", [{key: item.get(key) for key in ("type", "server", "tool", "status", "origin", "message")} for item in session["items"]])
            require(trial.failure is None and len(trial.requests) == 1 and evaluation.no_tools(session), "Native scripted trial was not one tool-free request")
            request = trial.requests[0]
            serialized = json.dumps(request, ensure_ascii=False)
            after = {"mcp": canary_count(marker_mcp), "hook": canary_count(marker_hook)}
            tool_names = names(request)
            evaluation.save(directory / "actual-request.json", request)
            evaluation.save(directory / "session.json", evaluation.public_session(session))
            probe = {"name": name, "actual_requests": len(trial.requests), "catalog": tool_names,
                     "native_resource_brokers": sorted(set(tool_names) & NATIVE_RESOURCE_BROKERS),
                     "marker_counts_before": before, "marker_counts_after": after,
                     "all_c_overrides": [args[index + 1] for index, arg in enumerate(args) if arg == "-c"], "passed": False}
            probe["config_sha256_before"] = config_before
            probe["config_sha256_after"] = evaluation.digest(config)
            proof["probes"].append(probe)
            require(probe["config_sha256_after"] == config_before == original_config_sha, "Synthetic user config was persistently changed")
            require("--trust" not in args and evaluation.project_trust_override(project) in args, "Trust was not scoped to this process")
            if name == "positive-control":
                require(all(canary in serialized for canary in CANARIES), "Positive config/plugin/memory/inline-hook canary did not enter actual input")
                require(after["mcp"] > before["mcp"] and after["hook"] > before["hook"], "Positive MCP/hook canary was not activated")
            else:
                require(not any(canary in serialized for canary in CANARIES), "An inherited canary entered actual input")
                require(after == before, "An inherited MCP/hook process started")
                memory_names = [tool for tool in tool_names if any(tool == public or tool.endswith("__" + public) for public in PUBLIC_MEMORY)]
                expected_memory = PUBLIC_MEMORY if name == "plugin" else set()
                require(len(memory_names) == len(expected_memory) and
                        {tool.split("__")[-1] for tool in memory_names} == expected_memory and
                        set(tool_names) - set(memory_names) == NATIVE_RESOURCE_BROKERS,
                        "Actual catalog includes an unexpected plugin/tool or lacks private memory tools")
                require("--ignore-user-config" not in args and "--ignore-rules" in args, "Native user config was discarded")
                prohibited = {"model", "model_provider", "model_reasoning_effort", "profile", "model_providers", "openai_base_url"}
                require(not any(set(evaluation.tomllib.loads(args[index + 1])) & prohibited for index, arg in enumerate(args) if arg == "-c"), "A provider/model override was introduced")
            probe["passed"] = True
            if name == "plugin":
                proof["private_plugin_thread_id"] = session["thread_id"]
        proof["provider_identity_verified"] = all(value["provider_identity_comparison"]["verified"] for value in proof["provider_identity_comparisons"].values())
        proof["transport_requests"] = server.transport_requests
        require(len(server.transport_requests) == 3, "Not all exact exec requests reached the inherited provider/header")
        proof["passed"] = True
    except (AssertionError, OSError, ValueError, subprocess.TimeoutExpired) as error:
        proof.update(failure_type=type(error).__name__, failure_reason=str(error)[:1000])
    finally:
        server.shutdown()
        server.server_close()
        proof["configuration_read_processes"] = identity_reference.get("configuration_read_processes", [])
        identity_reference.clear()
        proof["transport_requests"] = server.transport_requests
        if getattr(server, "trial", None) is not None:
            evaluation.save(artifacts / "last-trial-requests.json", server.trial.requests)
        proof["owned_exec_processes"] = [{**identity, "exit_code": process.poll()} for process, identity in owned]
        if db.exists():
            try:
                proof["worker_before_cleanup"] = worker_state(evaluation.native_call(binary, db, project, env, "worker", "status"))
                state = worker_state(evaluation.native_call(binary, db, project, env, "worker", "stop"))
                require(not state["running"] and not state["lock_held"], "Synthetic worker cleanup failed")
                proof["worker_cleanup"] = state
                captured = evaluation.native_call(binary, db, project, env, "capture", "events", "--limit", "100")["events"]
                evaluation.save(artifacts / "durable-capture-events.json", captured)
                proof["durable_captured_events"] = len(captured)
                proof["durable_event_kinds"] = sorted({row["event"]["kind"] for row in captured})
                require({"SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"} <= set(proof["durable_event_kinds"])
                        and all(row["event"]["session_id"] == proof.get("private_plugin_thread_id") for row in captured), "Private hook capture is missing or from another session")
            except (AssertionError, OSError, subprocess.TimeoutExpired) as error:
                proof.update(passed=False, worker_cleanup_failure=str(error)[:500])
        for probe in proof["probes"]:
            try:
                probe["meter"] = evaluation.principal_accounting([artifacts / probe["name"]])
                require(probe["meter"]["requests"] == probe["meter"]["attempts"] == 1 and not probe["meter"]["problems"], "Meter did not close exactly one native mock request")
            except (AssertionError, ValueError, OSError, KeyError) as error:
                proof.update(passed=False, meter_failure=str(error)[:500])
        proof["synthetic_config_sha256_after"] = evaluation.digest(config)
        proof["trust_per_process"] = {"override": evaluation.project_trust_override(project), "persistent_trust_flag_used": False,
                                      "synthetic_user_config_unchanged": original_config_sha == evaluation.digest(config),
                                      "real_profile_touched": False}
        proof["limits"] = ["Synthetic model/provider verify native transport/isolation, not semantic quality, usage or billing.",
                           "The test uses exact exec flags; strict-config is not treated as ignore-user-config.",
                           "Live account subject and TLS packet routing are not intercepted; native configuration/status are compared in memory.",
                           "Descendant cleanup requires a separate PID/birth/image/ancestry check; no process is killed by name."]
        evaluation.save(artifacts / "result.json", proof)
    return proof


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--artifacts", required=True, type=Path)
    parser.add_argument("--package", type=Path, default=evaluation.PACKAGE)
    parser.add_argument("--codex", type=Path, default=evaluation.e2e.codex_path())
    args = parser.parse_args()
    result = verify(args.package.resolve(), args.artifacts.resolve(), args.codex.resolve())
    print(json.dumps({key: result[key] for key in ("passed", "real_model_inferences", "retained_fixture", "owned_exec_processes")}, ensure_ascii=False))
    require(result["passed"], "Exact native isolation failed; inspect retained result.json")


if __name__ == "__main__":
    main()
