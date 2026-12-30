"""Measure MCP schema and actual localhost Codex request representations.

UTF-8 bytes and o200k_base text counts are not provider billing or savings.
"""
import argparse
from contextlib import closing
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import threading
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from memory_e2e import (SessionTrial, codex_path, json_values, run_session,
                        safe_mock_environment, save_session_evidence)
from memory_package import PLUGIN, installed_package, run
from memory_progressive import INTERNAL, PUBLIC, context_absent, disabled_context_override, records
from memory_protocol import DEFAULT_BINARY, ROOT, McpClient, initialize_project, require


def canonical(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def references(tools, namespace=None):
    for tool in tools:
        if tool.get("type") == "namespace":
            yield from references(tool.get("tools", []), tool["name"])
        elif tool.get("type") in ("function", "custom"):
            yield tool, namespace


def call_item(tool, namespace, number, arguments=None, code=None):
    item = {"id": f"schema_call_{number}", "call_id": f"schema_call_{number}", "name": tool["name"]}
    if namespace:
        item["namespace"] = namespace
    if code is not None:
        require(tool.get("type") == "custom", "CodeMode executor is not a custom tool")
        item.update(type="custom_tool_call", input=code)
    else:
        item.update(type="function_call", arguments=canonical(arguments))
    return item


def marked_json(output, marker):
    for value in json_values(output):
        if isinstance(value, str) and marker in value:
            try:
                return json.JSONDecoder().raw_decode(value.split(marker, 1)[1])[0]
            except ValueError:
                pass
    raise AssertionError(f"The actual executor output did not include {marker}")


class CatalogTrial:
    def __init__(self, mode):
        self.name, self.mode = mode, mode
        self.requests, self.delivered, self.failure = [], [], None
        self.raw_first = None
        self.probe = {"requested": mode == "codemode", "completed": False, "reason": None}

    def item(self, request):
        self.requests.append(request)
        number = len(self.requests)
        if number == 1:
            tools = request.get("tools", [])
            if self.mode in ("baseline", "empty"):
                return SessionTrial.message(self, "CATALOG_MEASURED")
            if self.mode == "plugin":
                found = [(tool, ns) for tool, ns in references(tools) if tool["name"] == "memory_search" or tool["name"].endswith("__memory_search")]
                require(len(found) == 1, "Actual request does not expose memory_search exactly once")
                return call_item(*found[0], number, {"query": "catalogo"})
            executors = [(tool, ns) for tool, ns in references(tools) if tool["name"] == "exec" and tool.get("type") == "custom"]
            if len(executors) != 1:
                self.probe["reason"] = "Actual mock-model catalog does not expose one custom exec tool."
                return SessionTrial.message(self, "CODEMODE_NOT_AVAILABLE")
            self.executor = executors[0]
            # Discovery probes bindings only; full descriptions are measured from native and initial catalogs.
            code = ('const own=new Set(' + canonical(sorted(PUBLIC | INTERNAL)) + ');'
                    'text("MEMORY_DISCOVERY:"+JSON.stringify(ALL_TOOLS.filter(x=>own.has(x.name.split(/__|\\./).pop()))'
                    '.map(x=>({name:x.name,callable:typeof tools[x.name]==="function"}))));')
            return call_item(*self.executor, number, code=code)
        outputs = [row["output"] for row in request.get("input", [])
                   if row.get("type") in ("function_call_output", "custom_tool_call_output") and row.get("call_id") == f"schema_call_{number - 1}"]
        require(len(outputs) == 1, "Actual tool output was not delivered to the next request")
        output = outputs[0]
        self.delivered.append(output)
        if self.mode == "plugin":
            require(number == 2 and records(output) == [], "Plugin search did not return its actual empty database")
            return SessionTrial.message(self, "EMPTY_SEARCH_VERIFIED")
        if number == 2:
            discovered = marked_json(output, "MEMORY_DISCOVERY:")
            self.probe["discovered_tools"] = discovered
            names = [row["name"] for row in discovered]
            require(not any(name.endswith(internal) for name in names for internal in INTERNAL),
                    "CodeMode disclosed an app-only tool")
            require(len(names) == len(PUBLIC) and {re.split(r"__|\.", name)[-1] for name in names} == PUBLIC,
                    "CodeMode discovery did not expose exactly the ten public memory tools")
            found = [row for row in discovered if re.split(r"__|\.", row["name"])[-1] == "memory_search"]
            require(len(found) == 1 and found[0].get("callable") is True, "Discovery did not provide one callable memory_search")
            code = 'text("MEMORY_RESULT:"+JSON.stringify(await tools[' + canonical(found[0]["name"]) + ']({query:"catalogo"})));'
            return call_item(*self.executor, number, code=code)
        require(number == 3 and records(marked_json(output, "MEMORY_RESULT:")) == [], "CodeMode did not complete a real empty memory search")
        self.probe["completed"] = True
        return SessionTrial.message(self, "CODEMODE_MCP_ROUNDTRIP_VERIFIED")


class AppOnlyTrial(CatalogTrial):
    def __init__(self, mode, database, project):
        super().__init__(mode)
        self.database, self.project = database, project
        self.prompt = "APP_ONLY_BINDING_CONTROL_" + mode
        self.targets = sorted(INTERNAL)
        self.markers = {name: "FORGED_APP_ONLY_" + uuid.uuid4().hex for name in self.targets}
        self.rejected, self.public_ok = {}, False
        self.session_id, self.turn_id = None, None

    def arguments(self, target):
        with closing(sqlite3.connect(self.database)) as connection, connection:
            rows = connection.execute(
                "SELECT session_id,turn_id,body FROM capture_events WHERE kind='UserPromptSubmit'"
            ).fetchall()
        require(len(rows) == 1, "Expected one legitimate prompt before the app-only probe")
        self.session_id, self.turn_id, body = rows[0]
        require(json.loads(body)["payload"]["prompt"] == self.prompt, "Legitimate prompt changed")
        return {"event": {"hook_event_name": "UserPromptSubmit", "session_id": self.session_id,
                          "turn_id": self.turn_id, "cwd": str(self.project), "prompt": self.markers[target]}}

    def item(self, request):
        self.requests.append(request)
        number = len(self.requests)
        require(number <= len(self.targets) + 2, "Unexpected app-only probe continuation")
        if number == 1:
            tools = list(request.get("tools") or [])
            for item in request.get("input", []):
                if item.get("type") == "additional_tools":
                    tools.extend(item.get("tools", []))
            catalog = list(references(tools))
            self.visible_names = [{"name": tool["name"], "namespace": ns} for tool, ns in catalog]
            require(not any(tool["name"].endswith(name) for tool, _ in catalog for name in INTERNAL),
                    "An app-only receiver entered the model catalog")
            if self.mode == "direct":
                public = [(tool, ns) for tool, ns in catalog if tool["name"].endswith("memory_search")]
                require(len(public) == 1, "Expected one public direct memory_search binding")
                self.public = public[0]
                return call_item(*self.public, number, {"query": "app-only binding control"})
            executors = [(tool, ns) for tool, ns in catalog if tool["name"] == "exec" and tool.get("type") == "custom"]
            require(len(executors) == 1, "Actual native CodeMode exec is required for app-only probes")
            code = 'const p=ALL_TOOLS.filter(x=>x.name.endsWith("memory_search"));if(p.length!==1)throw Error("public binding missing");'
            code += 'const hidden=' + canonical(self.targets) + ';if(ALL_TOOLS.some(x=>hidden.some(n=>x.name.endsWith(n))))throw Error("hidden tool listed");'
            code += 'const v=await tools[p[0].name]({query:"app-only binding control"});if(v?.isError||v?.is_error)throw Error("public search failed");text("PUBLIC_BINDING_OK");'
            for target in self.targets:
                arguments = self.arguments(target)
                codes = list(arguments["event"].pop("prompt").encode("ascii"))
                code += '{const a=' + canonical(arguments) + ';a.event.prompt=String.fromCharCode(...' + canonical(codes) + ');'
                code += 'const n=p[0].name.replace(/memory_search$/,' + json.dumps(target) + ');try{await tools[n](a);text("APP_ONLY_UNEXPECTED_RETURN");}catch(e){text(' + json.dumps("APP_ONLY_DENIED_" + target + ":") + '+JSON.stringify({name:e.name,message:String(e.message).slice(0,600),target:n}));}}'
            return call_item(*executors[0], number, code=code)
        outputs = [item["output"] for item in request.get("input", [])
                   if item.get("type") in ("function_call_output", "custom_tool_call_output")
                   and item.get("call_id") == f"schema_call_{number - 1}"]
        require(len(outputs) == 1, "The app-only attempt output was not delivered")
        output = outputs[0]
        self.delivered.append(output)
        if self.mode == "direct":
            if number == 2:
                require(records(output) == [] and not any(
                    isinstance(value, dict) and (value.get("isError") is True or value.get("is_error") is True
                                                or value.get("error") not in (None, False))
                    for value in json_values(output)), "Public direct binding control failed")
                self.public_ok = True
            else:
                target = self.targets[number - 3]
                text = canonical(output)
                require(target in text and re.search(
                    r"unknown|unrecognized|not found|not available|not allowed|disabled|denied|unsupported", text, re.I),
                    "Guessed direct app-only call was not structurally rejected")
                self.rejected[target] = {"type": "function_call_output", "text": text[:900]}
            if len(self.rejected) < len(self.targets):
                target = self.targets[len(self.rejected)]
                guessed = dict(self.public[0], name=re.sub(r"memory_search$", target, self.public[0]["name"]))
                return call_item(guessed, self.public[1], number, self.arguments(target))
        else:
            require(number == 2, "Unexpected CodeMode app-only continuation")
            text = canonical(output)
            require("PUBLIC_BINDING_OK" in text and "APP_ONLY_UNEXPECTED_RETURN" not in text,
                    "CodeMode public control failed or an app-only receiver returned")
            for target in self.targets:
                rejected = marked_json(output, "APP_ONLY_DENIED_" + target + ":")
                require(rejected.get("target", "").endswith(target) and rejected.get("name") == "TypeError"
                        and re.search(r"not a function|undefined", rejected.get("message", ""), re.I),
                        "CodeMode did not reject the receiver absent from its real binding")
                self.rejected[target] = rejected
            self.public_ok = True
        require(set(self.rejected) == INTERNAL, "Not every app-only receiver was rejected")
        return SessionTrial.message(self, "APP_ONLY_BINDINGS_REJECTED")


class CatalogResponses(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        trial = self.server.trial
        try:
            require(self.path == "/v1/responses" and not self.headers.get("Authorization"), "Unexpected endpoint or credentials")
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            if not trial.requests:
                trial.raw_first = raw
            item = trial.item(json.loads(raw))
        except Exception as error:
            trial.failure = error
            self.send_error(500, "Schema assertion failed")
            return
        response = {"id": f"schema_{trial.name}_{len(trial.requests)}", "object": "response", "status": "in_progress", "output": []}
        events = [{"type": "response.created", "response": response},
                  {"type": "response.output_item.done", "output_index": 0, "item": item},
                  {"type": "response.completed", "response": {**response, "status": "completed", "output": [item]}}]
        body = "".join(f"event: {row['type']}\ndata: {json.dumps(row)}\n\n" for row in events).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def empty_mcp():
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        if request["method"] == "initialize":
            result = {"protocolVersion": request["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "empty-control", "version": "1"}}
        elif request["method"] == "tools/list":
            result = {"tools": []}
        else:
            result = {}
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)


def token_counts(binary, texts):
    result = subprocess.run([str(binary)], input=json.dumps(texts, ensure_ascii=False),
                            capture_output=True, text=True, encoding="utf-8", errors="strict", timeout=30)
    require(result.returncode == 0, f"Existing tokenizer failed: {result.stderr[-1000:]}")
    counts = json.loads(result.stdout)
    require(len(counts) == len(texts) and all(isinstance(n, int) and n >= 0 for n in counts), "Invalid tokenizer result")
    return counts


def app_only_rejections(binary, base):
    from memory_capture_e2e import install_capture_package
    from memory_observer_e2e import selected_metadata
    from memory_worker import json_command, worker_state

    reports = {}
    for mode in ("direct", "codemode"):
        directory = base / ("app-only-" + mode)
        directory.mkdir()
        with HTTPServer(("127.0.0.1", 0), CatalogResponses) as server:
            env, home, project, _, _, _ = install_capture_package(directory, binary, server.server_port)
            database = home / "memory/cdx-mem/memory.sqlite3"
            env.update(CDX_MEM_DB=str(database), CDX_MEM_CAPTURE="1", CDX_MEM_CONTEXT="0")
            policy = project / ".codex/memory.json"
            policy.parent.mkdir(exist_ok=True)
            policy.write_text(canonical({"capture": {"enabled": True}, "context": {"enabled": False},
                                         "observer": {"enabled": False}}), encoding="utf-8")
            json_command(binary, database, project, "worker", "stop", env=env)
            model, metadata = selected_metadata()
            catalog = directory / "model-catalog.json"
            catalog.write_text(canonical({"models": [{**metadata, "multi_agent_version": "disabled",
                "supports_search_tool": False, "tool_mode": "direct" if mode == "direct" else "code_mode_only"}]}), encoding="utf-8")
            args = [str(codex_path()), "exec", "--ephemeral", "--json", "--sandbox", "read-only",
                    "--trust", "--dangerously-bypass-hook-trust", "--cd", str(project), "--enable", "hooks",
                    "--enable" if mode == "codemode" else "--disable", "code_mode", "-c", disabled_context_override(),
                    "-c", "model=" + json.dumps(model), "-c", "model_catalog_json=" + json.dumps(str(catalog))]
            server.trial = trial = AppOnlyTrial(mode, database, project)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            proof = {"passed": False, "markers": trial.markers, "public_binding_succeeded": False,
                     "rejected_receivers": {}, "scope": "native_model_and_CodeMode_bindings_not_local_client_authentication"}
            try:
                result = run_session(args, trial.prompt, env, project, 90)
                require(not trial.failure, "App-only scripted provider failed: " + str(trial.failure))
                save_session_evidence(directory, mode, result)
                public_calls = [item for item in result["items"]
                                if item.get("type") == "mcp_tool_call" and item.get("tool") == "memory_search"]
                require(len(public_calls) == 1 and public_calls[0].get("status") == "completed"
                        and public_calls[0].get("error") is None, "Public binding did not complete a native MCP search")
                payload = public_calls[0]["result"].get("structured_content", public_calls[0]["result"].get("structuredContent"))
                require(isinstance(payload, dict) and payload.get("memories") == [], "Public binding did not read the real empty database")
                require(result["thread_id"] == trial.session_id, "The forgery did not use the actual native session")
                with closing(sqlite3.connect(database)) as connection, connection:
                    events = connection.execute("SELECT id,kind,body FROM capture_events").fetchall()
                    counts = {kind: sum(row[1] == kind for row in events) for kind in {row[1] for row in events}}
                    hits = [{"id": row[0], "kind": row[1], "target": target}
                            for target, marker in trial.markers.items() for row in events if marker in row[2]]
                    memory_count = connection.execute("SELECT COUNT(*) FROM memories").fetchone()[0]
                    integrity = connection.execute("PRAGMA integrity_check").fetchone()[0]
                    foreign_keys = connection.execute("PRAGMA foreign_key_check").fetchall()
                proof.update(thread_id=result["thread_id"], legitimate_session_id=trial.session_id,
                             turn_id=trial.turn_id, request_count=len(trial.requests), visible_catalog=trial.visible_names,
                             public_binding_succeeded=trial.public_ok, rejected_receivers=trial.rejected,
                             native_public_binding={"server": public_calls[0]["server"], "tool": "memory_search", "payload": payload},
                             legitimate_event_counts=counts, observed_attempt_traces=hits, memory_count=memory_count,
                             sqlite_integrity=integrity, foreign_key_errors=foreign_keys)
                require(trial.public_ok and set(trial.rejected) == INTERNAL, "Not all app-only bindings were rejected")
                require(counts.get("SessionStart", 0) >= 1 and counts.get("UserPromptSubmit", 0) == 1,
                        "Legitimate hooks are missing or a forged prompt was accepted")
                require(all(hit["kind"] == "PostToolUse" for hit in hits) and memory_count == 0,
                        "A forged marker became an event or memory instead of an observed blocked-tool attempt")
                require(integrity == "ok" and not foreign_keys, "App-only probe damaged SQLite integrity")
                proof["passed"] = True
            except Exception as error:
                proof["failure"] = {"type": type(error).__name__, "message": str(error)}
                if trial.failure:
                    raise trial.failure
                raise
            finally:
                server.shutdown()
                scenario_passed, proof["passed"] = proof["passed"], False
                try:
                    worker = worker_state(json_command(binary, database, project, "worker", "stop", env=env))
                    proof["worker_cleanup"] = worker
                    proof["passed"] = scenario_passed and not worker["running"] and not worker["lock_held"]
                    require(not worker["running"] and not worker["lock_held"], "App-only fixture left a worker active")
                finally:
                    (directory / "requests.json").write_text(json.dumps(trial.requests, ensure_ascii=False, indent=2), encoding="utf-8")
                    (directory / "result.json").write_text(json.dumps(proof, ensure_ascii=False, indent=2), encoding="utf-8")
        reports[mode] = proof
    return reports


def measure(binary, tokenizer, base):
    samples, cases, catalogs = {}, {}, {}
    native_project = base / "native-project"
    initialize_project(native_project)
    with McpClient(binary, base / "native.sqlite3", native_project) as client:
        native = client.request("tools/list")
    public = [tool for tool in native["tools"] if tool["name"] in PUBLIC]
    require({tool["name"] for tool in public} == PUBLIC, "Native catalog is not the ten-tool API")
    require({tool["name"] for tool in native["tools"]} == PUBLIC | INTERNAL, "Unexpected native entries")
    code = next(tool for tool in public if tool["name"] == "memory_code")
    require(code["annotations"]["readOnlyHint"] is True and code["annotations"]["destructiveHint"] is False,
            "memory_code is not advertised as a read-only operation")
    (base / "native-tools-list.json").write_text(json.dumps(native, ensure_ascii=False, indent=2), encoding="utf-8")
    samples["native_public_catalog"] = canonical({"tools": public})
    samples["native_hidden_capture"] = canonical(next(tool for tool in native["tools"] if tool["name"] == "capture_event"))
    samples["native_hidden_hook"] = canonical(next(tool for tool in native["tools"] if tool["name"] == "hook_event"))
    samples["native_complete_tools_list"] = canonical(native)
    for mode in ("baseline", "empty", "plugin", "codemode"):
        directory = base / mode
        directory.mkdir()
        project = directory / "project"
        initialize_project(project)
        with HTTPServer(("127.0.0.1", 0), CatalogResponses) as server:
            env = safe_mock_environment(directory, server.server_port)
            cli = codex_path()
            cli_version = run([cli, "--version"], env, project).strip()
            if mode in ("plugin", "codemode"):
                run([cli, "plugin", "marketplace", "add", ROOT], env, project)
                run([cli, "plugin", "add", PLUGIN], env, project)
                _, packaged = installed_package(Path(env["CODEX_HOME"]))
                require(sha256(packaged.read_bytes()).digest() == sha256(binary.read_bytes()).digest(), "Installed binary differs from native catalog binary")
            args = [str(cli), "exec", "--ephemeral", "--json", "--sandbox", "read-only", "--disable", "hooks", "--cd", str(project), "-c", disabled_context_override()]
            args += ["--enable" if mode == "codemode" else "--disable", "code_mode"]
            if mode == "empty":
                server_args = ["-B", "-I", str(Path(__file__).resolve()), "--empty-mcp"]
                args += ["-c", f'mcp_servers.empty_control={{command={json.dumps(sys.executable)},args={json.dumps(server_args)},required=true}}']
            server.trial = trial = CatalogTrial(mode)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                result = run_session(args, "Consulta el catálogo de memoria si está disponible; responde al terminar.", env, project, 60)
            except Exception:
                (directory / "failed-probe.json").write_text(
                    json.dumps({"probe": trial.probe, "delivered": trial.delivered}, ensure_ascii=False, indent=2), encoding="utf-8")
                if trial.failure:
                    raise trial.failure
                raise
            finally:
                server.shutdown()
        require(trial.raw_first is not None, "No real model request was received")
        first = trial.requests[0]
        require(not any(item.get("type") == "reasoning" for item in first.get("input", [])), "Unexpected reasoning in initial request")
        tools = first.get("tools", [])
        catalogs[mode] = tools
        context_absent(tools)
        if mode == "baseline":
            require(not any("mcp__" in item.get("name", "") for item in json_values(tools) if isinstance(item, dict)),
                    "The no-MCP baseline exposed an MCP tool or namespace")
        own = [tool for tool in tools if "cdx_mem" in tool.get("name", "")]
        own += [tool for tool in tools if tool.get("type") == "function" and tool.get("name") in PUBLIC]
        require(all(name not in canonical(tools) for name in INTERNAL), "App-only tool entered the model catalog")
        if mode == "plugin":
            names = {tool["name"].split("__")[-1] for tool, _ in references(own)}
            require(names == PUBLIC, f"Provider catalog differs from the ten public tools: {names}")
        for component, value in (("tools", tools), ("memory_tool_component", own),
                                 ("instructions", first.get("instructions", "")), ("initial_input", first.get("input", []))):
            samples[f"{mode}.{component}"] = canonical(value)
            (directory / f"first-request-{component}.json").write_text(json.dumps(value, ensure_ascii=False, indent=2), encoding="utf-8")
        save_session_evidence(directory, mode, result)
        for n, output in enumerate(trial.delivered, 1):
            (directory / f"actual-delivered-{n}.json").write_text(json.dumps(output, ensure_ascii=False, indent=2), encoding="utf-8")
        samples[f"{mode}.raw_initial_request"] = trial.raw_first.decode("utf-8")
        cases[mode] = {"thread_id": result["thread_id"], "codex_version": cli_version, "first_request_sha256": sha256(trial.raw_first).hexdigest(),
                       "request_count": len(trial.requests), "tool_inventory": [{"type": row.get("type"), "name": row.get("name")} for row in tools],
                       "code_mode_probe": trial.probe if mode == "codemode" else None}
    generic = {"list_mcp_resources", "list_mcp_resource_templates", "read_mcp_resource"}
    require([tool for tool in catalogs["empty"] if tool.get("name") not in generic] == catalogs["baseline"],
            "The empty MCP control differs from baseline beyond generic MCP resource tools")
    require([tool for tool in catalogs["plugin"] if tool.get("name") != "mcp__cdx_mem"] == catalogs["empty"],
            "The plugin control differs from empty MCP beyond its own namespace")
    keys = list(samples)
    counts = token_counts(tokenizer, [samples[key] for key in keys])
    metrics = {key: {"utf8_bytes": len(samples[key].encode("utf-8")), "o200k_base_tokens": count,
                     "serialization": "actual request UTF-8 body" if key.endswith("raw_initial_request") else "canonical JSON (sorted keys, compact separators, literal Unicode)"}
               for key, count in zip(keys, counts)}
    def delta(left, right):
        return {metric: metrics[left][metric] - metrics[right][metric] for metric in ("utf8_bytes", "o200k_base_tokens")}
    rejections = app_only_rejections(binary, base)
    return {"suite": "memory_schema_cost", "passed": True, "provider": "scripted_local_responses_no_model",
            "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "tokenizer_binary_sha256": sha256(tokenizer.read_bytes()).hexdigest(),
            "encoding": "o200k_base", "cases": cases, "metrics": metrics,
             "app_only_rejections": rejections,
            "component_isolation": {"empty_minus_generic_equals_baseline": True, "plugin_minus_own_namespace_equals_empty": True,
                                    "generic_mcp_tools": sorted(generic)},
            "contrasts": {"empty_mcp_minus_baseline_tools": delta("empty.tools", "baseline.tools"),
                          "plugin_minus_empty_mcp_tools": delta("plugin.tools", "empty.tools"),
                          "plugin_minus_baseline_tools": delta("plugin.tools", "baseline.tools")},
            "limitations": ["Text serialization counts do not represent provider billing or reported token usage.",
                            "Mock model metadata can affect the tool catalog; only captured requests are measured.",
                            "Initial input and request bodies contain fixture paths and identifiers; their difference is not a pure plugin overhead delta.",
                            "Token counts are not additive across JSON boundaries; marginal and isolated-component counts can differ.",
                             "CodeMode is verified only if compact name/binding discovery and the MCP roundtrip complete; discovery does not measure lazy descriptions. Full native and initial request catalogs remain the schema-cost samples.",
                             "App-only rejection scenarios are separate from schema-cost contrasts and do not authenticate arbitrary local MCP clients."]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--empty-mcp", action="store_true")
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--tokenizer", type=Path, default=ROOT / "target/release/examples" / ("memory-token-counts.exe" if os.name == "nt" else "memory-token-counts"))
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    if args.empty_mcp:
        return empty_mcp()
    require(args.artifacts is not None, "--artifacts is required")
    args.artifacts.mkdir(parents=True, exist_ok=False)
    report = measure(args.binary.resolve(strict=True), args.tokenizer.resolve(strict=True), args.artifacts.resolve())
    (args.artifacts / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
