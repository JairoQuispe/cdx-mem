"""Two new Codex sessions share only the persistent memory database.

Default: scripted local Responses provider (no model quota); Codex and MCP are real.
--live: uses the user's authenticated Codex provider and consumes its quota.
Neither mode installs a plugin or changes the user's Codex configuration.
"""

import argparse
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from urllib.parse import urlsplit

from memory_protocol import DEFAULT_BINARY, McpClient, initialize_project, memory_record, require


def codex_path():
    cli = Path(shutil.which("codex") or "codex.exe")
    if cli.suffix.lower() == ".cmd":
        npm = cli.parent / "node_modules/@openai/codex/node_modules/@openai"
        cli = next(npm.glob("codex-win32-*/vendor/*/bin/codex.exe"), Path("codex.exe"))
    return cli


def json_values(value):
    """Inspect actual tool output envelopes, including JSON encoded in text blocks."""
    yield value
    if isinstance(value, dict):
        for item in value.values():
            yield from json_values(item)
    elif isinstance(value, list):
        for item in value:
            yield from json_values(item)
    elif isinstance(value, str):
        try:
            parsed = json.loads(value)
        except (ValueError, TypeError):
            # Codex 0.174 wraps direct MCP text with its timing envelope.
            if not value.startswith("Wall time: ") or "\nOutput:\n" not in value:
                return
            try:
                parsed = json.loads(value.partition("\nOutput:\n")[2])
            except ValueError:
                return
        if not isinstance(parsed, str) or parsed != value:
            yield from json_values(parsed)


def find_record(value):
    for item in json_values(value):
        if isinstance(item, dict) and {"id", "text", "title", "project_id"} <= item.keys():
            return item
    raise AssertionError("No structured memory record reached the provider")


def find_hits(value):
    for item in json_values(value):
        if isinstance(item, dict) and isinstance(item.get("memories"), list):
            return item["memories"]
    raise AssertionError("No structured memory search result reached the provider")


class SessionTrial:
    def __init__(self, name, decision, nonce, artifacts=None):
        self.name, self.decision, self.nonce = name, decision, nonce
        self.requests = []
        self.delivered = []
        self.saved_id = None
        self.saved_record = None
        self.failure = None
        self.artifacts = artifacts
        self.models = set()

    def item(self, request):
        self.requests.append(request)
        if isinstance(request.get("model"), str):
            self.models.add(request["model"])
        number = len(self.requests)
        if number == 1 and self.artifacts:
            (self.artifacts / f"tools-{self.name}.json").write_text(
                json.dumps(request.get("tools", []), ensure_ascii=False, indent=2), encoding="utf-8")
        if self.name != "a" and number == 1:
            require(self.nonce not in json.dumps(request, ensure_ascii=False),
                    "Session B already contains the expected answer before consulting memory")
        if number > 1:
            previous_id = f"memory_{self.name}_{number - 1}"
            outputs = [item for item in request.get("input", [])
                       if item.get("type") == "function_call_output" and item.get("call_id") == previous_id]
            require(len(outputs) == 1, "The real MCP result did not reach the next model request")
            output = outputs[0]["output"]
            self.delivered.append(output)
            if self.artifacts:
                (self.artifacts / f"delivered-{self.name}-{number - 1}.json").write_text(
                    json.dumps(output, ensure_ascii=False, indent=2), encoding="utf-8")
        if self.name == "a":
            if number == 1:
                return self.call(request, "memory_save", self.decision, number)
            require(number == 2, "Unexpected additional request in saving session")
            record = find_record(output)
            require(record["text"] == self.decision["text"], "Save result differs from the requested decision")
            self.saved_id = record["id"]
            self.saved_record = record
            return self.message(f"GUARDADA {record['id']}")
        if self.name == "empty":
            if number == 1:
                return self.call(request, "memory_search", {"query": "respaldo catálogo", "limit": 5}, number)
            require(number == 2 and find_hits(output) == [], "Empty control database returned a memory")
            return self.message("SIN_MEMORIA")
        if number == 1:
            return self.call(request, "memory_search", {"query": "respaldo catálogo", "limit": 5}, number)
        if number == 2:
            hits = find_hits(output)
            require(len(hits) == 1, "The new session did not obtain exactly the saved decision")
            self.saved_id = hits[0]["id"]
            return self.call(request, "memory_get", {"id": self.saved_id}, number)
        require(number == 3, "Unexpected additional request in recall session")
        recalled = find_record(output)
        self.saved_record = recalled
        require(recalled["text"] == self.decision["text"] and recalled["id"] == self.saved_id,
                "Recall output differs from the persisted decision")
        # Final text is derived from the real tool response, not a canned fixture answer.
        return self.message(recalled["text"])

    def call(self, request, tool, arguments, number):
        tools = [(item["name"], None) for item in request.get("tools", [])
                 if item.get("type") == "function" and
                 (item.get("name") == tool or item.get("name", "").endswith("__" + tool))]
        for namespace in request.get("tools", []):
            if namespace.get("type") == "namespace":
                tools.extend((item["name"], namespace["name"]) for item in namespace.get("tools", [])
                             if item.get("type") == "function" and item.get("name") == tool)
        require(len(tools) == 1, f"Expected one visible {tool} tool; names: {[t.get('name') for t in request.get('tools', [])]}")
        item = {"id": f"fc_{self.name}_{number}", "type": "function_call",
                "call_id": f"memory_{self.name}_{number}", "name": tools[0][0],
                "arguments": json.dumps(arguments, ensure_ascii=False)}
        if tools[0][1]:
            item["namespace"] = tools[0][1]
        return item

    def message(self, text):
        return {"id": f"message_{self.name}", "type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": text}]}


class LocalResponses(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        trial = self.server.trial
        try:
            require(self.path == "/v1/responses" and not self.headers.get("Authorization"),
                    "Mock provider received an unexpected endpoint or credential")
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            item = trial.item(json.loads(raw))
        except Exception as error:
            trial.failure = error
            self.send_error(500, "Memory test assertion failed")
            return
        response = {"id": f"response_{trial.name}_{len(trial.requests)}", "object": "response",
                    "status": "in_progress", "output": []}
        events = [
            {"type": "response.created", "response": response},
            {"type": "response.output_item.done", "output_index": 0, "item": item},
            {"type": "response.completed", "response": {**response, "status": "completed", "output": [item]}},
        ]
        body = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def safe_mock_environment(base, port):
    home, temporary = base / "codex", base / "tmp"
    home.mkdir()
    temporary.mkdir()
    (home / "config.toml").write_text(f"""
model = "gpt-5.4"
model_provider = "memory_mock"
approval_policy = "never"
check_for_update_on_startup = false
[model_providers.memory_mock]
name = "memory_mock"
base_url = "http://127.0.0.1:{port}/v1"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = false
request_max_retries = 0
stream_max_retries = 0
[analytics]
enabled = false
""", encoding="utf-8")
    keys = "PATH SystemRoot WINDIR SystemDrive ProgramData ProgramFiles ProgramFiles(x86) COMSPEC PATHEXT PROCESSOR_ARCHITECTURE"
    env = {key: os.environ[key] for key in keys.split() if key in os.environ}
    env.update(CODEX_HOME=str(home), USERPROFILE=str(base), HOME=str(base), TEMP=str(temporary),
               TMP=str(temporary), LOCALAPPDATA=str(base), APPDATA=str(base), NO_PROXY="127.0.0.1,localhost",
               HTTPS_PROXY="http://127.0.0.1:1", HTTP_PROXY="http://127.0.0.1:1")
    return env


def invocation(cli, binary, db, project, live):
    disabled_context = (f"mcp_servers.context_mode={{command={json.dumps(sys.executable)},"
                        'args=["-I","-c","raise SystemExit(1)"],enabled=false}')
    args = [str(cli), "exec", "--ephemeral", "--skip-git-repo-check", "--json", "--sandbox", "read-only",
            "--disable", "hooks", "--disable", "code_mode", "--cd", str(project),
            "-c", disabled_context]
    if live:
        args.extend(["--ignore-user-config", "--ignore-rules", "-c", 'approval_policy="never"',
                     "-c", 'model_provider="openai"'])
    command = json.dumps(str(binary))
    server_args = json.dumps(["--db", str(db), "--project", str(project), "serve"])
    args.extend(["-c", f"mcp_servers.cdx_mem={{command={command},args={server_args},required=true}}"])
    return args


def run_session(args, prompt, env, project, timeout, *, redact_diagnostics=False):
    started = time.monotonic()
    process = subprocess.run(args + ["-"], input=prompt, cwd=project, env=env, text=True,
                             encoding="utf-8", errors="replace", capture_output=True, timeout=timeout)
    is_live = redact_diagnostics or "--ignore-user-config" in args
    detail = "live diagnostics omitted to avoid exposing credentials" if is_live else process.stderr[-6000:]
    require(process.returncode == 0, f"Codex exited with code {process.returncode}: {detail}")
    events = [json.loads(line) for line in process.stdout.splitlines() if line.strip()]
    failures = [event.get("type") for event in events if event.get("type") in ("error", "turn.failed")]
    require(not failures, f"Codex session failed: {failures}")
    threads = [event["thread_id"] for event in events if event.get("type") == "thread.started"]
    require(len(threads) == 1, "Expected a new Codex thread ID")
    completed = [event["item"] for event in events if event.get("type") == "item.completed"]
    messages = [item["text"] for item in completed if item.get("type") == "agent_message"]
    require(messages, "Codex did not produce a final message")
    # Keep only recognized non-secret identity header values, never raw stderr.
    identity = {}
    for key in ("model", "provider"):
        matches = re.findall(rf"(?m)^{key}:\s*([A-Za-z0-9_.:/-]{{1,160}})\s*$", process.stderr)
        if len(matches) == 1:
            identity[key] = matches[0]
    return {"thread_id": threads[0], "duration_seconds": round(time.monotonic() - started, 3),
            "events": events, "final": messages[-1], "items": completed, "identity_header": identity}


def successful_tool_payload(item):
    require(item.get("type") == "mcp_tool_call" and item.get("status") == "completed" and
            item.get("error") is None, "The MCP tool call did not complete successfully")
    result = item.get("result")
    require(isinstance(result, dict) and not result.get("isError", result.get("is_error", False)),
            "The MCP tool result is missing or signals a domain error")
    payload = result.get("structured_content", result.get("structuredContent"))
    if payload is None:
        texts = [content["text"] for content in result.get("content", []) if content.get("type") == "text"]
        require(len(texts) == 1, "Expected one structured JSON MCP result")
        payload = json.loads(texts[0])
    require(isinstance(payload, dict) and "error" not in payload, "The MCP result payload signals an error")
    return payload


def provider_evidence(live, sessions, env):
    """Distinguish explicit provider selection from observed runtime identity."""
    overrides = {}
    for name in ("OPENAI_BASE_URL", "CHATGPT_BASE_URL"):
        if env.get(name):
            try:
                parsed = urlsplit(env[name])
                # Omit userinfo, URL path/query/fragment and all credential variables.
                overrides[name] = {"scheme": parsed.scheme, "hostname": parsed.hostname}
            except ValueError:
                overrides[name] = {"configured": True, "parseable": False}
    headers = {label: session["identity_header"] for label, session in sessions.items()}
    model_values = {header["model"] for header in headers.values() if header.get("model")}
    return {
        "selected_provider": "openai" if live else "memory_mock",
        "selection_evidence": "per-process model_provider override with --ignore-user-config" if live else
                              "isolated CODEX_HOME config with local Responses server and requires_openai_auth=false",
        "model": next(iter(model_values)) if len(model_values) == 1 and
                                             all(header.get("model") for header in headers.values()) else None,
        "model_evidence": "CLI stderr identity header" if model_values else
                          "not exposed in the CLI JSON stream or a recognized stderr header",
        "identity_headers": headers, "endpoint_environment_overrides": overrides,
        "authentication_identity_verified": False,
        "transport_endpoint_verified": not live,
        "limitations": ["No authentication identity or TLS transport interception was performed.",
                        "The model is unknown unless reported by a recognized CLI identity header."] if live else [],
    }


def assert_no_other_tools(session, permitted):
    allowed = {"agent_message", "mcp_tool_call", "reasoning"}
    unexpected = [item.get("type") for item in session["items"] if item.get("type") not in allowed
                  and not (item.get("type") == "error" and
                           item.get("message", "").startswith("Model metadata for `") and
                           "Defaulting to fallback metadata" in item.get("message", ""))]
    require(not unexpected, f"Unexpected tools could bypass the memory test: {unexpected}")
    calls = [item for item in session["items"] if item.get("type") == "mcp_tool_call"]
    require(calls, "No MCP tool call completed in this Codex session")
    require(all(item.get("server") == "cdx_mem" and item.get("tool") in permitted for item in calls),
            "A session used a tool outside its permitted memory operation")


def save_session_evidence(base, label, session):
    (base / f"session-{label}.jsonl").write_text(
        "".join(json.dumps(event, ensure_ascii=False) + "\n" for event in session["events"]), encoding="utf-8")


def verify(binary, base, live=False):
    project = base / "project"
    initialize_project(project)
    db = base / "memory.sqlite3"
    nonce = uuid.uuid4().hex
    decision = {"kind": "decision", "title": "Política de respaldo del catálogo",
                "text": f"Decidimos conservar el respaldo del catálogo durante 17 días. Comprobante {nonce}.",
                "idempotency_key": f"session-{nonce}",
                "source": {"session_id": "forged", "event_id": f"decision-{nonce}", "agent_id": "test"}}
    prompt_a = ("Prueba aislada de memoria persistente. Usa exclusivamente memory_save del servidor cdx_mem "
                "para guardar exactamente esta decisión JSON; no uses terminal ni archivos. Después confirma el ID.\n"
                + json.dumps(decision, ensure_ascii=False))
    prompt_b = ("Esta es una conversación nueva. Consulta exclusivamente memory_search y memory_get del servidor "
                "cdx_mem para recordar qué política de respaldo del catálogo acordamos. Devuelve el texto exacto "
                "de la decisión encontrada. Si no hay recuerdos, responde exactamente SIN_MEMORIA. "
                "No uses terminal, archivos ni otras herramientas, y no inventes el contenido.")
    require(nonce not in prompt_b and "17 días" not in prompt_b, "Recall prompt contains the expected answer")
    cli = codex_path()
    if live:
        env = os.environ.copy()
        args = invocation(cli, binary, db, project, True)
        empty = run_session(args, prompt_b, env, project, 240)
        save_session_evidence(base, "empty", empty)
        assert_no_other_tools(empty, {"memory_search"})
        require(empty["final"].strip() == "SIN_MEMORIA", "The empty control invented a decision")
        require(any(find_hits(successful_tool_payload(item)) == [] for item in empty["items"]
                    if item.get("type") == "mcp_tool_call"), "The empty control did not receive an empty search result")
        a = run_session(args, prompt_a, env, project, 240)
        save_session_evidence(base, "a", a)
        assert_no_other_tools(a, {"memory_save"})
        # Inspect only after the saving Codex process (including its stdio MCP) has exited.
        with McpClient(binary, db, project) as client:
            hits = client.call("memory_search", {"query": "respaldo catálogo", "limit": 5})["memories"]
            require(len(hits) == 1, "Real saving session did not create one memory")
            saved = memory_record(client.call("memory_get", {"id": hits[0]["id"]}))
            require(saved["text"] == decision["text"], "Real model changed the decision it saved")
            require(saved["source"]["session_id"] == a["thread_id"] and
                    saved["source"]["session_id"] != decision["source"]["session_id"],
                    "The saved provenance does not identify the real writer Codex session")
        b = run_session(args, prompt_b, env, project, 240)
        save_session_evidence(base, "b", b)
        assert_no_other_tools(b, {"memory_search", "memory_get"})
        require(b["final"].strip() == decision["text"], "The new session did not return the exact decision text")
        recalled = [memory_record(successful_tool_payload(item)) for item in b["items"]
                    if item.get("type") == "mcp_tool_call" and item.get("tool") == "memory_get"]
        require(any(record["text"] == decision["text"] and record["id"] == saved["id"] and
                    record["source"]["session_id"] == a["thread_id"] for record in recalled),
                "A successful memory_get did not return the exact persisted decision and writer provenance")
        provider = "codex_cli_live"
        delivered_checks = ["successful_mcp_get_payload_matches_exactly", "exact_final_decision_text",
                            "host_session_overrides_forged_source"]
    else:
        with HTTPServer(("127.0.0.1", 0), LocalResponses) as server:
            env = safe_mock_environment(base, server.server_port)
            args = invocation(cli, binary, db, project, False)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                trial_empty = SessionTrial("empty", decision, nonce, base)
                server.trial = trial_empty
                try:
                    empty = run_session(args, prompt_b, env, project, 90)
                except Exception:
                    if trial_empty.failure:
                        raise trial_empty.failure
                    raise
                save_session_evidence(base, "empty", empty)
                assert_no_other_tools(empty, {"memory_search"})
                require(empty["final"] == "SIN_MEMORIA" and len(trial_empty.requests) == 2,
                        "The empty control did not consume an empty search result")
                trial_a = SessionTrial("a", decision, nonce, base)
                server.trial = trial_a
                try:
                    a = run_session(args, prompt_a, env, project, 90)
                except Exception:
                    if trial_a.failure:
                        raise trial_a.failure
                    raise
                save_session_evidence(base, "a", a)
                assert_no_other_tools(a, {"memory_save"})
                require(len(trial_a.requests) == 2, "Saving session did not consume the memory_save reply")
                require(trial_a.saved_record["source"]["session_id"] == a["thread_id"] and
                        trial_a.saved_record["source"]["session_id"] != decision["source"]["session_id"],
                        "The host session did not override forged saving provenance")
                trial_b = SessionTrial("b", decision, nonce, base)
                server.trial = trial_b
                try:
                    b = run_session(args, prompt_b, env, project, 90)
                except Exception:
                    if trial_b.failure:
                        raise trial_b.failure
                    raise
                save_session_evidence(base, "b", b)
                assert_no_other_tools(b, {"memory_search", "memory_get"})
                require(len(trial_b.requests) == 3, "Recall session did not consume search and get replies")
                require(trial_a.saved_id == trial_b.saved_id, "The two sessions refer to different memories")
                require(b["final"] == decision["text"], "Final response did not derive from the real memory result")
                require(trial_b.saved_record["source"]["session_id"] == a["thread_id"],
                        "The recalled provenance does not identify the writer session")
                saved = trial_a.saved_record
            finally:
                server.shutdown()
        provider = "scripted_local_responses_no_model"
        delivered_checks = ["initial_recall_request_has_no_answer", "search_result_reached_provider",
                            "get_result_reached_provider", "final_text_derived_from_tool_output",
                            "host_session_overrides_forged_source"]
    require(len({empty["thread_id"], a["thread_id"], b["thread_id"]}) == 3,
            "A test phase reused a previous Codex session")
    identity = provider_evidence(live, {"empty": empty, "a": a, "b": b}, env)
    if not live:
        observed_models = trial_empty.models | trial_a.models | trial_b.models
        if len(observed_models) == 1:
            identity["model"] = next(iter(observed_models))
            identity["model_evidence"] = "model field observed in the local Responses requests of all three sessions"
    return {
        "suite": "memory_two_codex_sessions", "passed": True, "provider": provider,
        "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "memory_id": saved["id"],
        "decision": decision["text"],
        "decision_sha256": sha256(decision["text"].encode()).hexdigest(),
        "source_session_id": saved["source"]["session_id"],
        "provider_evidence": identity,
        "session_a": {key: a[key] for key in ("thread_id", "duration_seconds")},
        "session_b": {key: b[key] for key in ("thread_id", "duration_seconds")},
        "empty_control": {key: empty[key] for key in ("thread_id", "duration_seconds")},
        "writer_completed_before_reader": True, "prompt_b_contains_answer": False,
        "checks": delivered_checks,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--live", action="store_true", help="Consume authenticated Codex model quota")
    parser.add_argument("--artifacts", type=Path, help="Keep database and synthetic session evidence in a new directory")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=False)
        report = verify(binary, args.artifacts.resolve(), args.live)
        report["artifacts"] = str(args.artifacts.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="memory-codex-") as temporary:
            report = verify(binary, Path(temporary), args.live)
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
