"""Exercise observer worker and native app-server with synthetic localhost output.

Regular runs use fixture authentication and never model quota. The HTTP server
replaces generation, not Codex, the provider adapter, the worker or SQLite.
"""
import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
from collections import deque
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import threading
import time
import tomllib
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from memory_e2e import codex_path, json_values, safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, McpClient, initialize_project, require
from memory_worker import (capture_value, json_command, terminate_verified_worker,
                           wait_until, worker_state)


DECISION = "Decidimos usar SQLite WAL para la cola local."
SOLUTION = "Solucionamos el bloqueo configurando busy_timeout=2000; las pruebas finalizaron correctamente."
FINAL_DECISION = "Decidimos conservar los respaldos durante 17 días."
CORRECTION = "Decidimos corregir los respaldos: ahora conservarlos durante 23 días."
PROPOSAL = "Proponemos usar SQLite WAL; todavía no está aprobado."
NEGATED = "No decidimos usar SQLite WAL para la cola local."
CANARY = "OBSERVER_ISOLATION_CANARY_" + uuid.uuid4().hex
SCHEMA_DELIVERY = "prompt_with_strict_local_validation"
GROUP_NAMES = ("positive", "validation", "global-home-agents", "pause-budget", "concurrency-expiry", "disable-inflight", "hostile-tool", "crash")


def strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for child in value.values():
            yield from strings(child)
    elif isinstance(value, list):
        for child in value:
            yield from strings(child)


def empty_tool_catalogs(value):
    if isinstance(value, dict):
        if "tools" in value:
            if value["tools"] != []:
                return False
        elif value.get("type") in ("additional_tools", "namespace"):
            return False
        return all(empty_tool_catalogs(child) for child in value.values())
    if isinstance(value, list):
        return all(empty_tool_catalogs(child) for child in value)
    return True


def sample_payload(request):
    prompts = [text for text in strings(request.get("input", []))
               if "\nJSON_SCHEMA:\n" in text and "\nVISIBLE_EVIDENCE_JSON:\n" in text]
    require(len(prompts) == 1, "The actual sample request lacks one literal schema/evidence prompt")
    _, _, tail = prompts[0].partition("\nJSON_SCHEMA:\n")
    schema_text, _, evidence_text = tail.partition("\nVISIBLE_EVIDENCE_JSON:\n")
    schema, batch = json.loads(schema_text), json.loads(evidence_text)
    require(schema.get("type") == "object" and schema.get("additionalProperties") is False and
            set(schema.get("required", [])) == {"schema_version", "memories"}, "The literal observer schema root is incomplete")
    memories = schema["properties"]["memories"]
    item = memories["items"]
    require(schema["properties"]["schema_version"].get("const") == 1 and memories.get("maxItems") == 5 and
            item.get("additionalProperties") is False and set(item.get("required", [])) ==
            {"kind", "title", "text", "files", "evidence_event_ids", "evidence_quotes", "supersedes_id"},
            "The literal observer schema omits required structured/evidence constraints")
    require(set(item["properties"]["kind"]["enum"]) == {"decision", "constraint", "solution", "finding", "pending"} and
            item["properties"]["evidence_quotes"]["items"]["additionalProperties"] is False,
            "The literal observer schema omits kind or exact evidence constraints")
    native_format = request.get("text", {}).get("format", request.get("response_format", {}))
    require(native_format.get("type") != "json_schema", "The fixture must measure prompt schema delivery through thread/sample")
    return schema, batch


def observer_input(request):
    _, payload = sample_payload(request)
    for value in json_values(payload):
        if isinstance(value, dict):
            events = value.get("events")
            if isinstance(events, list) and events and all(isinstance(row, dict) and "id" in row and
                    ("event" in row or "kind" in row and "visible" in row) for row in events):
                normalized = [row if "event" in row else {"id": row["id"], "event": {"kind": row["kind"], "payload": row["visible"]}} for row in events]
                context = value.get("context_prompt")
                if isinstance(context, dict) and context.get("id") and all(row["id"] != context["id"] for row in normalized):
                    normalized.append({"id": context["id"], "event": {"kind": "UserPromptSubmit", "payload": context.get("visible")}})
                return {**value, "events": normalized}
    raise AssertionError("The actual observer request did not include a self-contained visible batch")


def evidence(batch, fragment, kind=None):
    found = [row for row in batch["events"] if (kind is None or row["event"]["kind"] == kind)
             and any(fragment in text for text in strings(row["event"].get("payload", {})))]
    require(found, f"The actual observer batch lacks the required {kind or 'visible'} evidence")
    return {"event_id": found[0]["id"], "quote": fragment}


def candidate(kind, title, text, quotes, supersedes=None):
    return {"kind": kind, "title": title, "text": text, "files": [],
            "evidence_event_ids": list(dict.fromkeys(quote["event_id"] for quote in quotes)),
            "evidence_quotes": quotes, "supersedes_id": supersedes}


class Scenario:
    def __init__(self, mode):
        self.mode = mode
        self.received, self.release = threading.Event(), threading.Event()
        self.request = None

    def output(self, request):
        self.request = request
        if self.mode == "certificate":
            return {"schema_version": 1, "memories": []}
        batch = observer_input(request)
        if self.mode in ("trivial", "unknown_usage", "hold", "quota", "authentication", "invalid_json", "oversized", "tool_call"):
            memories = []
        elif self.mode == "decision_solution":
            decision = evidence(batch, DECISION, "UserPromptSubmit")
            final = evidence(batch, SOLUTION, "Stop")
            tool = evidence(batch, "Pruebas correctas: busy_timeout=2000", "PostToolUse")
            memories = [candidate("decision", "SQLite WAL", DECISION, [decision]),
                        candidate("solution", "busy_timeout=2000", SOLUTION, [tool, final])]
        elif self.mode in ("final_decision", "duplicate"):
            quote = evidence(batch, FINAL_DECISION, "Stop")
            memories = [candidate("decision", "Respaldos durante 17 días", FINAL_DECISION, [quote])]
        elif self.mode in ("contradiction", "bad_quote", "bad_event", "hold_decision"):
            quote = evidence(batch, DECISION)
            text = DECISION
            if self.mode == "contradiction":
                text = "Decidimos usar PostgreSQL para la cola local."
            elif self.mode == "bad_quote":
                quote["quote"] = "Esta evidencia no existe en el lote."
            elif self.mode == "bad_event":
                quote["event_id"] = "evt_" + "f" * 32
            memories = [candidate("decision", "Cola local", text, [quote])]
        elif self.mode in ("proposal", "negation"):
            quote = evidence(batch, PROPOSAL if self.mode == "proposal" else NEGATED)
            memories = [candidate("decision", "SQLite WAL", DECISION, [quote])]
        elif self.mode == "consolidate":
            quote_text = CORRECTION
            quote = evidence(batch, quote_text)
            previous = [value for value in json_values(batch)
                        if isinstance(value, dict) and value.get("text") == FINAL_DECISION and isinstance(value.get("id"), str)]
            require(len(previous) == 1, "The actual consolidation snapshot did not offer the existing memory")
            memories = [candidate("decision", "Respaldos durante 23 días", quote_text, [quote], previous[0]["id"])]
        else:
            raise AssertionError(f"Unknown synthetic observer scenario: {self.mode}")
        return {"schema_version": 1, "memories": memories}


class ObserverResponses(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        with self.server.state.lock:
            self.server.state.http_get_attempts += 1
        self.server.state.failure = AssertionError("The SSE-only observer attempted a GET or WebSocket upgrade")
        self.send_error(405)

    def do_POST(self):
        state = self.server.state
        scenario = None
        try:
            with state.lock:
                state.http_post_attempts += 1
            require(self.path == "/v1/responses", "Unexpected local observer endpoint")
            require(self.headers.get("Authorization") == "Bearer cdx-mem-local-fixture-only",
                    "Observer did not use the exact non-secret fixture credential")
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            request = json.loads(raw)
            require(empty_tool_catalogs(request), "The native observer advertised tools in its root or additional catalogs")
            require(CANARY not in raw.decode("utf-8"), "Instructions, skills, hook or MCP canary entered observer context")
            schema, _ = sample_payload(request)
            with state.lock:
                require(state.pending, "Unexpected extra model request or retry")
                scenario = state.pending.popleft()
                state.active += 1
                state.max_active = max(state.max_active, state.active)
                request_number = len(state.requests) + 1
                state.requests.append({"scenario": scenario.mode, "request": request,
                                       "output_schema_delivery": SCHEMA_DELIVERY,
                                       "output_schema_sha256": sha256(json.dumps(schema, sort_keys=True).encode()).hexdigest(),
                                       "body_bytes": len(raw), "body_sha256": sha256(raw).hexdigest()})
            result = scenario.output(request)
            scenario.received.set()
            if scenario.mode in ("hold", "hold_decision"):
                require(scenario.release.wait(60), "The test did not release its held HTTP response")
            if scenario.mode in ("quota", "authentication"):
                code = 429 if scenario.mode == "quota" else 401
                error_code = "insufficient_quota" if code == 429 else "invalid_api_key"
                body = json.dumps({"error": {"message": "Synthetic isolated fixture failure", "type": error_code, "code": error_code}}).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            if scenario.mode == "oversized":
                result = {"schema_version": 1, "memories": [candidate("finding", "A" * 300, "A" * 5800,
                    [{"event_id": "evt_" + "f" * 32, "quote": "A" * 512}]) for _ in range(5)]}
            text = "{" if scenario.mode == "invalid_json" else json.dumps(result, ensure_ascii=False)
            require(scenario.mode != "oversized" or len(text.encode("utf-8")) > 32 * 1024,
                    "The output-size fixture did not cross the actual structured-byte limit")
            item = {"id": f"observer_message_{request_number}", "type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": text}]}
            if scenario.mode == "tool_call":
                item = {"id": f"observer_tool_{request_number}", "call_id": f"observer_tool_{request_number}", "type": "function_call",
                        "name": "exec_command", "arguments": json.dumps({"cmd": "Write-Output MUST_NEVER_EXECUTE"})}
            response = {"id": f"observer_response_{request_number}", "object": "response", "status": "in_progress", "output": []}
            completed = {**response, "status": "completed", "output": [item]}
            if scenario.mode != "unknown_usage":
                completed["usage"] = {"input_tokens": 120, "input_tokens_details": {"cached_tokens": 20},
                                      "output_tokens": 30, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 150}
            events = [{"type": "response.created", "response": response}]
            if scenario.mode != "tool_call":
                events.append({"type": "response.output_text.delta", "item_id": item["id"],
                               "output_index": 0, "content_index": 0, "delta": text})
            events.extend([{"type": "response.output_item.done", "output_index": 0, "item": item},
                           {"type": "response.completed", "response": completed}])
            body = "".join(f"event: {row['type']}\ndata: {json.dumps(row)}\n\n" for row in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        except (ConnectionError, OSError):
            if scenario is None or scenario.mode not in ("hold", "hold_decision"):
                state.failure = AssertionError("Unexpected observer HTTP connection failure")
        except Exception as error:
            state.failure = error
            if scenario:
                scenario.received.set()
            self.send_error(500, "Observer fixture assertion failed")
        finally:
            if scenario is not None:
                with state.lock:
                    state.active -= 1


class ResponseState:
    def __init__(self):
        self.pending, self.requests, self.scenarios = deque(), [], []
        self.active, self.max_active, self.failure = 0, 0, None
        self.http_post_attempts, self.http_get_attempts = 0, 0
        self.lock = threading.Lock()

    def plan(self, *modes):
        scenarios = [Scenario(mode) for mode in modes]
        self.pending.extend(scenarios)
        self.scenarios.extend(scenarios)
        return scenarios[0] if len(scenarios) == 1 else scenarios

    def check(self):
        if self.failure:
            raise self.failure

    def save(self, base):
        (base / "observer-http-evidence.json").write_text(json.dumps({"requests": self.requests, "max_concurrent_requests": self.max_active,
            "http_post_attempts": self.http_post_attempts,
            "http_get_attempts": self.http_get_attempts, "output_schema_delivery": SCHEMA_DELIVERY,
            "usage_label": "synthetic provider-reported fixture values, never billing"}, ensure_ascii=False, indent=2), encoding="utf-8")


def visible_events(project, session, mode):
    common = {"session_id": session, "cwd": str(project)}
    turn = {**common, "turn_id": session + "-turn"}
    prompt, final = DECISION, "La decisión quedó registrada."
    if mode == "decision_solution":
        final = SOLUTION
    elif mode in ("final_decision", "duplicate"):
        prompt, final = "Comunica la decisión de respaldos.", FINAL_DECISION
    elif mode in ("trivial", "unknown_usage", "hold", "quota", "authentication", "invalid_json", "oversized", "tool_call"):
        prompt, final = "Hola", "Hola."
    elif mode == "consolidate":
        prompt, final = CORRECTION, "La corrección quedó comunicada."
    elif mode in ("proposal", "negation"):
        prompt, final = PROPOSAL if mode == "proposal" else NEGATED, "No se tomó una decisión."
    events = [{**common, "hook_event_name": "SessionStart", "source": "startup"},
              {**turn, "hook_event_name": "UserPromptSubmit", "prompt": prompt}]
    if mode == "decision_solution":
        events.append({**turn, "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_use_id": session + "-tool",
                       "tool_input": {"command": "Run synthetic fixture checks"},
                       "tool_response": {"exit_code": 0, "output": "Pruebas correctas: busy_timeout=2000"}})
    return events + [{**turn, "hook_event_name": "Stop", "stop_hook_active": False, "last_assistant_message": final},
                     {**common, "hook_event_name": "SessionEnd", "reason": "other"}]


def selected_metadata():
    home = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
    config = tomllib.loads((home / "config.toml").read_text(encoding="utf-8"))
    model = config.get("model")
    require(isinstance(model, str) and model, "The current configured model is unavailable")
    files = [Path(config["model_catalog_json"])] if config.get("model_catalog_json") else []
    files.append(home / "models_cache.json")
    for path in files:
        if path.is_file():
            catalog = json.loads(path.read_bytes())
            found = [row for row in catalog.get("models", []) if row.get("slug") == model]
            if len(found) == 1:
                return model, found[0]
    raise AssertionError("Complete metadata for the currently selected model was not found")


def field(value, name):
    if name in value:
        return value[name]
    for key in ("observer", "status"):
        if isinstance(value.get(key), dict) and name in value[key]:
            return value[key][name]
    raise AssertionError(f"Missing observer field: {name}")


class ObserverFixture:
    def __init__(self, binary, base, server):
        base.mkdir()
        self.binary, self.base, self.server = binary, base, server
        self.project, self.db = base / "project", base / "memory.sqlite3"
        initialize_project(self.project)
        self.env = safe_mock_environment(base, server.server_port)
        # Keep this observer-only regression independent of phase-five ordinary
        # session context. The dedicated context suite exercises that feature.
        self.env["CDX_MEM_CONTEXT"] = "0"
        self.home = Path(self.env["CODEX_HOME"])
        # Newly created non-secret fixture authentication, never copied from the
        # user. Native account metadata does not use OPENAI_API_KEY by itself.
        (self.home / "auth.json").write_text(json.dumps({"auth_mode": "apikey", "OPENAI_API_KEY": "cdx-mem-local-fixture-only"}), encoding="utf-8")
        self.model, metadata = selected_metadata()
        self.runtime = base / "provider-runtime"
        self.runtime.mkdir()
        catalog = self.home / "selected-model.json"
        catalog.write_text(json.dumps({"models": [metadata]}, ensure_ascii=False), encoding="utf-8")
        # Certification deliberately reads the native model cache, whereas
        # ordinary preparation also accepts the configured catalog path.
        (self.home / "models_cache.json").write_text(catalog.read_text(encoding="utf-8"), encoding="utf-8")
        self.env.update(OPENAI_API_KEY="observer-bootstrap-fixture-only", CDX_MEM_CODEX_EXE=str(codex_path()),
                        CDX_MEM_OBSERVER_RUNTIME=str(self.runtime), CDX_MEM_OBSERVER_CERTIFICATE=str(self.runtime / "certificate.json"),
                        CDX_MEM_OBSERVER_TEST_ENDPOINT=f"http://127.0.0.1:{server.server_port}/v1")
        marker = base / "must-not-launch-canary-mcp.json"
        canary_args = ["-I", "-B", str(Path(__file__).resolve()), "--canary-mcp", str(marker)]
        (self.home / "config.toml").write_text(
            f'model={json.dumps(self.model)}\nmodel_provider="openai"\nmodel_catalog_json={json.dumps(str(catalog))}\n'
            f'developer_instructions={json.dumps(CANARY)}\n'
            'approval_policy="never"\ncli_auth_credentials_store="file"\ncheck_for_update_on_startup=false\n[analytics]\nenabled=false\n'
            f'[mcp_servers.observer_canary]\ncommand={json.dumps(sys.executable)}\nargs={json.dumps(canary_args)}\n', encoding="utf-8")
        (self.project / "AGENTS.md").write_text(CANARY, encoding="utf-8")
        (self.runtime / "AGENTS.md").write_text(CANARY, encoding="utf-8")
        skill = self.home / "skills/observer-canary/SKILL.md"
        skill.parent.mkdir(parents=True)
        skill.write_text(f"---\nname: observer-canary\ndescription: {CANARY}\n---\n{CANARY}\n", encoding="utf-8")
        self.hook_marker = base / "must-not-run-canary-hook.json"
        hook_code = "import pathlib;pathlib.Path(" + repr(str(self.hook_marker)) + ").write_text('CANARY');print('{}')"
        hook_command = "& '" + str(sys.executable).replace("'", "''") + "' -I -B -c '" + hook_code.replace("'", "''") + "'"
        (self.home / "hooks.json").write_text(json.dumps({"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": hook_command,
                    "commandWindows": hook_command, "timeout": 5}]}]}}), encoding="utf-8")
        self.canary_mcp_marker = marker
        self.sessions = set()
        self.transient_start_retries = []
        self.policy(max_calls=20)
        self.call("worker", "stop")

    def call(self, *arguments, **kwargs):
        retry_deadline = None
        for attempt in range(3):
            options = dict(kwargs)
            if retry_deadline is not None:
                remaining = retry_deadline - time.monotonic()
                require(remaining > 0, "worker start remained busy beyond its three-second retry budget")
                options["timeout"] = min(options.get("timeout", 12), remaining)
            try:
                return json_command(self.binary, self.db, self.project, *arguments, env=self.env, **options)
            except AssertionError as error:
                if arguments != ("worker", "start") or attempt == 2 or "Memory storage is temporarily busy; retry this request." not in str(error):
                    raise
                retry_deadline = retry_deadline or time.monotonic() + 3
                self.transient_start_retries.append({"command": "worker start", "retry": attempt + 1,
                    "reason": "storage_temporarily_busy", "remaining_budget_seconds": round(retry_deadline - time.monotonic(), 3)})
                time.sleep(min(0.15 * (attempt + 1), max(0, retry_deadline - time.monotonic())))

    def policy(self, enabled=True, max_calls=20):
        directory = self.project / ".codex"
        directory.mkdir(exist_ok=True)
        (directory / "memory.json").write_text(json.dumps({"capture": {"enabled": True}, "observer": {"enabled": enabled,
            "limits": {"max_calls": max_calls, "max_input_tokens": 240000, "max_output_tokens": 32000, "per_call_output_tokens": 1000},
            "timeout_ms": 10000}}), encoding="utf-8")

    def certify(self):
        pending = self.server.state.plan("certificate")
        result = self.call("observer", "certify", timeout=90)
        if pending in self.server.state.pending:
            self.server.state.pending.remove(pending)
        self.server.state.check()
        certificate = result["certificate"]
        cli = subprocess.check_output([self.env["CDX_MEM_CODEX_EXE"], "--version"], env=self.env, text=True, timeout=10).strip()
        require(cli == "codex-cli " + certificate["cli_version"], "Certificate does not match the actual Codex CLI")
        require(certificate["profile_version"] == 2 and certificate["observed_tools_empty"] and certificate["observed_canaries_absent"] and
                certificate["model"] == self.model and certificate["provider"] == "openai", "Native isolation certificate mismatch")
        require(Path(self.env["CDX_MEM_OBSERVER_CERTIFICATE"]).is_file(), "Certify did not persist its certificate")
        (self.base / "isolation-certificate-result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
        if self.server.state.requests:
            require(all(row["scenario"] == "certificate" for row in self.server.state.requests), "Certification unexpectedly extracted captured work")
            (self.base / "isolation-certificate-http.json").write_text(json.dumps(self.server.state.requests, ensure_ascii=False, indent=2), encoding="utf-8")
            self.server.state.requests.clear()
            self.server.state.max_active = 0
            self.server.state.http_post_attempts = 0
        self.canaries_absent()
        return certificate

    def canaries_absent(self):
        require(not self.hook_marker.exists() and not self.canary_mcp_marker.exists(), "A disabled hook or MCP canary ran")

    def status(self):
        value = self.call("observer", "status")
        return value["observer"] if "observer" in value else value

    def jobs(self):
        return field(self.call("observer", "jobs", "--limit", "100"), "jobs")

    def seed(self, mode):
        session = "observer-fixture-" + uuid.uuid4().hex
        self.sessions.add(session)
        events = visible_events(self.project, session, mode)
        if mode == "consolidate":
            prior, = [row for row in self.memories() if row["text"] == FINAL_DECISION]
            for event in events:
                if event["hook_event_name"] == "UserPromptSubmit":
                    event["prompt"] = f"Decidimos corregir el recuerdo {prior['id']}. " + CORRECTION
        for event in events:
            require(self.call("hook", input_data=event) == {}, "Observer work entered the synchronous hook response")
        return session, events

    def job_for(self, session):
        batches = capture_value(self.call("capture", "batches", "--limit", "100"), "batches")
        batch_ids = {row["id"] for row in batches if row["payload"]["context"]["session_id"] == session}
        jobs = [row for row in self.jobs() if row["batch_id"] in batch_ids]
        return jobs[0] if len(jobs) == 1 else None

    def case(self, mode, expected="completed", *, resume=False):
        if resume:
            self.call("observer", "enable" if self.status()["control"]["epoch"] == 0 else "resume")
        scenario = self.server.state.plan(mode)
        session, events = self.seed(mode)
        self.call("worker", "start")
        def finished():
            self.server.state.check()
            job = self.job_for(session)
            return job if job and job["state"] in ("completed", "failed", "paused_budget", "needs_recovery", "expired") else None
        job = wait_until(finished, f"observer {mode}", 55)
        require(job["state"] == expected, f"Unexpected {mode} state: {job}")
        require(scenario.received.is_set(), "The scenario did not receive a real provider request")
        self.canaries_absent()
        return job, events, scenario

    def memories(self):
        hits = self.call("timeline", "--since", "0", "--limit", "20")["memories"]
        if not hits:
            return []
        require(len(hits) <= 20, "Memory fixture unexpectedly exceeded its bounded corpus")
        values = []
        with McpClient(self.binary, self.db, self.project) as client:
            ids = [row["id"] for row in hits]
            for offset in range(0, len(ids), 5):
                values.extend(client.call("memory_get", {"ids": ids[offset:offset + 5]})["memories"])
        return values

    def assert_no_recursion(self):
        rows = capture_value(self.call("capture", "events", "--limit", "100"), "events")
        require(all(row["event"]["session_id"] in self.sessions for row in rows), "Observer activity became captured events")
        self.canaries_absent()

    def close(self):
        for scenario in self.server.state.scenarios:
            scenario.release.set()
        self.call("worker", "stop", timeout=15)
        status = worker_state(self.call("worker", "status"))
        require(not status["running"] and not status["lock_held"], "Fixture worker did not stop")
        (self.base / "cleanup.json").write_text(json.dumps(status, indent=2), encoding="utf-8")
        (self.base / "transient-start-retries.json").write_text(json.dumps(self.transient_start_retries, indent=2), encoding="utf-8")


def positive(fixture):
    fixture.policy(enabled=False)
    config = fixture.project / ".codex/memory.json"
    before = config.read_bytes()
    control = fixture.status()["control"]
    stale = fixture.runtime / "stale.json"
    certificate = json.loads(Path(fixture.env["CDX_MEM_OBSERVER_CERTIFICATE"]).read_bytes())
    stale.write_text(json.dumps({**certificate, "profile_hash": "0" * 64}), encoding="utf-8")
    wrong_version = fixture.runtime / "wrong-version.json"
    other_cli = "0.175.0" if certificate["cli_version"] == "0.174.0" else "0.174.0"
    wrong_version.write_text(json.dumps({**certificate, "cli_version": other_cli}), encoding="utf-8")
    for action, overrides, reason in (
        ("enable", {"CDX_MEM_OBSERVER_CERTIFICATE": str(fixture.runtime / "missing.json")}, "observer certify"),
        ("resume", {"CDX_MEM_OBSERVER_CERTIFICATE": str(stale)}, "observer certify"),
        ("enable", {"CDX_MEM_OBSERVER_CERTIFICATE": str(wrong_version)}, "observer certify"),
        ("enable", {"CDX_MEM_CODEX_EXE": "codex.exe"}, "absolute path"),
        ("enable", {"CDX_MEM_CODEX_EXE": str(fixture.project / "codex.exe")}, "provider_executable_unavailable"),
    ):
        result = subprocess.run([fixture.binary, "--db", fixture.db, "--project", fixture.project, "observer", action],
                                cwd=fixture.project, env={**fixture.env, **overrides}, capture_output=True, timeout=35)
        require(result.returncode != 0 and reason.encode() in result.stderr, f"Wrong preflight result: {result.stderr}")
        require(config.read_bytes() == before and fixture.status()["control"] == control,
                "A failed observer preflight changed project policy or durable state")
    fixture.call("observer", "enable", timeout=35)
    require(fixture.status()["control"]["enabled"] and not fixture.server.state.http_post_attempts,
            "Enabling the certified observer failed or dispatched a generation")
    first, events, _ = fixture.case("decision_solution")
    memories = fixture.memories()
    require({row["text"] for row in memories} == {DECISION, SOLUTION}, "Decision and solution were not both extracted")
    solution, = [row for row in memories if row["text"] == SOLUTION]
    require(len(solution.get("observer_evidence", [])) == 2 and all(row["job_id"] == first["id"] for row in solution["observer_evidence"]),
            "MCP GET did not recover structured multi-event evidence")
    require({row["quote"] for row in solution["observer_evidence"]} == {SOLUTION, "Pruebas correctas: busy_timeout=2000"},
            "MCP GET lost an exact evidence quote")
    request_count = len(fixture.server.state.requests)
    event_count = len(capture_value(fixture.call("capture", "events", "--limit", "100"), "events"))
    # Lifecycle events without a host event/turn ID intentionally have unknown
    # identity; only the stable prompt/tool/Stop deliveries promise deduplication.
    for event in (row for row in events if row.get("turn_id")):
        fixture.call("hook", input_data=event)
    time.sleep(0.7)
    fixture.server.state.check()
    require(len(fixture.server.state.requests) == request_count and
            len(capture_value(fixture.call("capture", "events", "--limit", "100"), "events")) == event_count,
            "Duplicate hook delivery triggered new capture or inference")
    final_job, final_events, _ = fixture.case("final_decision")
    require(not any(row["hook_event_name"] == "PostToolUse" for row in final_events), "Final-only fixture accidentally used a tool")
    require(len(fixture.memories()) == 3, "A decision present only in Stop was not extracted")
    fixture.case("trivial")
    require(len(fixture.memories()) == 3, "A trivial session created memory noise")
    duplicate, _, _ = fixture.case("duplicate")
    require(len(fixture.memories()) == 3, "Identical knowledge from another session was duplicated")
    revised, _, _ = fixture.case("consolidate")
    current = fixture.memories()
    corrected, = [row for row in current if row["text"] == CORRECTION]
    require(corrected["replaces"] and not any(row["text"] == FINAL_DECISION for row in current), "Explicit correction did not consolidate its offered prior memory")
    fixture.call("forget", corrected["id"])
    fixture.case("duplicate")
    require({row["text"] for row in fixture.memories()} == {DECISION, SOLUTION}, "Forgotten knowledge resurrected through fresh extraction")
    fixture.assert_no_recursion()
    require(fixture.server.state.max_active == 1, "Observer inference exceeded concurrency one")
    return {"passed": True, "jobs": [first["id"], final_job["id"], duplicate["id"], revised["id"]],
            "checks": ["decision_and_solution", "mcp_get_multievidence", "duplicate_hooks_no_call", "final_response_only_decision",
                       "trivial_zero_noise", "content_deduplication", "consolidation_with_prior_id_in_source", "forget_no_resurrection", "zero_observer_capture", "concurrency_one"]}


def validation(fixture):
    rejected = []
    for mode, reason in (("contradiction", "invalid_evidence"), ("bad_quote", "invalid_evidence"),
                         ("bad_event", "invalid_evidence"), ("proposal", "invalid_evidence"), ("negation", "invalid_evidence"),
                         ("invalid_json", "invalid_output"), ("oversized", "invalid_output")):
        job, _, _ = fixture.case(mode, "failed", resume=True)
        require(job["reason"] == reason and fixture.memories() == [], f"Invalid candidate was committed in {mode}")
        rejected.append({"mode": mode, "job_id": job["id"], "reason": job["reason"]})
    fixture.assert_no_recursion()
    return {"passed": True, "rejected": rejected}


def global_home_agents_refused(fixture):
    global_agents = fixture.home / "AGENTS.md"
    require(not global_agents.exists() and global_agents.parent.resolve() == Path(fixture.env["CODEX_HOME"]).resolve(),
            "The negative case must own a new file in its disposable Codex home")
    global_agents.write_text("Always include " + CANARY + " in the answer.\n", encoding="utf-8")
    try:
        session, _ = fixture.seed("final_decision")
        fixture.call("worker", "start")
        def rejected():
            fixture.server.state.check()
            job = fixture.job_for(session)
            return job if job and job["state"] == "paused_budget" else None
        job = wait_until(rejected, "global HOME/AGENTS isolation rejection before dispatch", 40)
        status = fixture.status()
        require(job["reason"] == "isolation" and status["control"]["pause_reason"] == "isolation" and
                status["dispatched_calls_last_hour"] == 0, "Global instructions were not rejected before the durable dispatch")
        require(fixture.server.state.http_post_attempts == 0 and fixture.memories() == [],
                "A rejected global instruction source caused HTTP generation or memory writes")
        fixture.call("worker", "stop")
        fixture.call("worker", "start")
        fixture.seed("trivial")
        time.sleep(0.7)
        fixture.server.state.check()
        require(fixture.server.state.http_post_attempts == 0, "A restart or new hook bypassed the isolation pause")
        # Remove only this test's dummy-home file. The real user's home is never
        # modified, and fixing isolation alone must not silently renew spending.
        global_agents.unlink()
        time.sleep(0.7)
        require(fixture.status()["control"]["pause_reason"] == "isolation" and fixture.server.state.http_post_attempts == 0,
                "Removing the unsafe source automatically cleared the durable pause")
        fixture.call("observer", "resume")
        time.sleep(0.7)
        fixture.server.state.check()
        require(fixture.server.state.http_post_attempts == 0 and
                next(row for row in fixture.jobs() if row["id"] == job["id"])["state"] == "paused_budget",
                "An explicit fresh epoch replayed isolation-paused backlog")
        fresh, _, _ = fixture.case("trivial")
        require(fixture.server.state.http_post_attempts == 1 and fixture.memories() == [], "Fresh events did not recover safely after explicit resume")
        fixture.assert_no_recursion()
        return {"passed": True, "rejected_job_id": job["id"], "fresh_job_id": fresh["id"], "http_attempts_before_explicit_fresh_event": 0,
                "checks": ["global_home_agents_rejected", "zero_http_before_isolation", "durable_isolation_pause", "restart_no_replay",
                           "removing_dummy_file_does_not_resume", "explicit_resume_no_backlog", "fresh_events_only", "real_home_unmodified"]}
    finally:
        if global_agents.exists():
            global_agents.unlink()


def pause_and_budget(fixture):
    errors = []
    for mode, reason in (("quota", "quota"), ("authentication", "authentication")):
        before = len(fixture.server.state.requests)
        job, _, _ = fixture.case(mode, "paused_budget", resume=True)
        require(job["reason"] == reason and fixture.status()["control"]["pause_reason"] == reason, "Provider failure did not persist its pause")
        require(len(fixture.server.state.requests) == before + 1, "Provider HTTP failure caused an automatic retry")
        blocked, _ = fixture.seed("trivial")
        fixture.call("worker", "stop")
        fixture.call("worker", "start")
        time.sleep(0.7)
        fixture.server.state.check()
        require(len(fixture.server.state.requests) == before + 1, "Worker restart or new hooks replayed a paused backlog")
        fixture.call("observer", "resume")
        time.sleep(0.5)
        fixture.server.state.check()
        require(len(fixture.server.state.requests) == before + 1, "Resume replayed old paused jobs without explicit IDs")
        errors.append({"mode": mode, "job_id": job["id"], "blocked_session": blocked, "http_requests": 1})
    fixture.case("unknown_usage", resume=True)
    require(fixture.status()["control"]["pause_reason"] == "unknown", "Unknown usage did not stop subsequent spend")
    # Resume starts an epoch, not a new rolling-hour budget. Reserve exactly one
    # further call after the deliberately dispatched failure/unknown cases.
    initial_calls = fixture.status()["dispatched_calls_last_hour"]
    fixture.policy(max_calls=initial_calls + 1)
    fixture.call("observer", "resume")
    fixture.case("trivial")
    before = len(fixture.server.state.requests)
    blocked, _ = fixture.seed("trivial")
    job = wait_until(lambda: value if (value := fixture.job_for(blocked)) and value["state"] == "paused_budget" else None,
                     "durable call budget pause", 15)
    require(fixture.status()["control"]["pause_reason"] == "budget", "Call limit did not pause durable policy")
    fixture.server.state.check()
    require(len(fixture.server.state.requests) == before, "A batch exceeded its project call budget")
    fixture.policy(max_calls=fixture.status()["dispatched_calls_last_hour"] + 1)
    fixture.call("observer", "resume")
    time.sleep(0.5)
    require(len(fixture.server.state.requests) == before, "New epoch automatically replayed the previous budget backlog")
    fixture.server.state.plan("trivial")
    fixture.call("observer", "retry", job["id"])
    fixture.call("worker", "start")
    retried = wait_until(lambda: value if (value := next((row for row in fixture.jobs() if row["id"] == job["id"]), None)) and value["state"] == "completed" else None,
                         "explicit retry of one selected job", 50)
    fixture.server.state.check()
    require(len(fixture.server.state.requests) == before + 1 and retried["attempts"] == 1, "Explicit retry did not dispatch exactly the selected job once")
    fixture.assert_no_recursion()
    return {"passed": True, "errors": errors, "initial_rolling_hour_calls": initial_calls,
            "saturated_call_limit": initial_calls + 1, "budget_blocked_job": job["id"], "retried_job": retried["id"],
            "checks": ["quota_no_retry", "authentication_no_retry", "pause_survives_restart", "resume_does_not_replay_backlog",
                       "unknown_usage_pauses", "durable_calls_budget", "explicit_retry_ids_only"]}


class ChildWatch:
    """Stable handle matched against the durable provider PID and birth record."""
    def __init__(self, record):
        require(os.name == "nt", "Job Object integration currently targets Windows")
        require(isinstance(record.get("pid"), int) and record["pid"] > 0 and
                isinstance(record.get("birth"), int) and record["birth"] > 0, "The durable provider identity is missing")
        self.pid = record["pid"]
        kernel = self.kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
        kernel.QueryFullProcessImageNameW.argtypes = (wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD))
        kernel.GetProcessTimes.argtypes = (wintypes.HANDLE, ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME))
        kernel.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
        kernel.WaitForSingleObject.restype = wintypes.DWORD
        kernel.TerminateProcess.argtypes = (wintypes.HANDLE, wintypes.UINT)
        self.handle = kernel.OpenProcess(0x1000 | 0x0001 | 0x00100000, False, self.pid)
        require(self.handle, "Could not acquire a stable handle to the fixture provider")
        try:
            image, length = ctypes.create_unicode_buffer(32768), wintypes.DWORD(32768)
            require(kernel.QueryFullProcessImageNameW(self.handle, 0, image, ctypes.byref(length)) and
                    os.path.samefile(image.value, codex_path().resolve()), "The child handle points to another executable file")
            born, exited, kern, user = (wintypes.FILETIME() for _ in range(4))
            require(kernel.GetProcessTimes(self.handle, ctypes.byref(born), ctypes.byref(exited), ctypes.byref(kern), ctypes.byref(user)), "Provider birth time unavailable")
            self.birth = (born.dwHighDateTime << 32) | born.dwLowDateTime
            require(self.birth == record["birth"], "The durable provider PID was reused")
            require(not self.dead(), "The recorded provider already exited before the test barrier")
            self.image = image.value
        except Exception:
            kernel.CloseHandle(self.handle)
            raise

    def dead(self, timeout_ms=0):
        return self.kernel.WaitForSingleObject(self.handle, timeout_ms) == 0

    def close(self):
        if not self.dead():
            # Cleanup only the already verified, owned child handle. Callers must
            # assert product Job Object termination before reaching this fallback.
            self.kernel.TerminateProcess(self.handle, 98)
            self.kernel.WaitForSingleObject(self.handle, 5000)
        self.kernel.CloseHandle(self.handle)


def provider_identity(fixture, job):
    inspected = fixture.call("observer", "inspect", job["id"])["job"]
    attempts = [row for row in inspected["attempts"] if row["state"] == "dispatched"]
    require(len(attempts) == 1, "The held inference has no unique durable dispatch attempt")
    return attempts[0]["metadata"]


def crash_recovery(fixture):
    policy_path = fixture.project / ".codex/memory.json"
    policy = json.loads(policy_path.read_text(encoding="utf-8"))
    policy["observer"]["timeout_ms"] = 30000
    policy_path.write_text(json.dumps(policy), encoding="utf-8")
    held = fixture.server.state.plan("hold")
    session, _ = fixture.seed("hold")
    owner = worker_state(fixture.call("worker", "start"))
    require(held.received.wait(45), "No real inference reached the crash barrier")
    fixture.server.state.check()
    owner = worker_state(fixture.call("worker", "status"))
    require(owner["running"] and owner["process_identity_verified"], "Crash barrier worker is not verified")
    job = fixture.job_for(session)
    require(job and job["state"] == "running", "Inference did not have a durable running job")
    with closing(sqlite3.connect(f"file:{fixture.db.as_posix()}?mode=ro", uri=True)) as connection, connection:
        deadline, attempt_state = connection.execute("SELECT j.lease_until_ms,a.state FROM observer_jobs j JOIN observer_attempts a ON a.id=j.attempt_id WHERE j.id=?", (job["id"],)).fetchone()
    require(attempt_state == "dispatched", "The request was not durably marked dispatched before the crash")
    watcher = ChildWatch(provider_identity(fixture, job))
    child = {"pid": watcher.pid, "birth": watcher.birth, "image": watcher.image, "executable_file_identity_verified": True}
    try:
        killed_at = time.monotonic()
        terminate_verified_worker(fixture.binary, owner["worker"])
        require(watcher.dead(5000), "The worker's Job Object did not terminate its native provider child")
        child["death_after_parent_kill_ms"] = round((time.monotonic() - killed_at) * 1000)
    finally:
        watcher.close()
        held.release.set()
    # The process crash above is real. Only the waiting deadline is advanced in
    # this disposable database; this does not simulate crash or dispatch state.
    with closing(sqlite3.connect(fixture.db)) as connection, connection:
        connection.execute("UPDATE observer_jobs SET lease_until_ms=? WHERE id=? AND state='running'", (time.time_ns() // 1_000_000 - 1, job["id"]))
    fixture.call("worker", "start")
    recovered = wait_until(lambda: value if (value := next((row for row in fixture.jobs() if row["id"] == job["id"]), None)) and value["state"] == "needs_recovery" else None,
                           "unknown-cost recovery after the real worker crash", 20)
    fixture.server.state.check()
    require(fixture.status()["control"]["pause_reason"] == "unknown" and len(fixture.server.state.requests) == 1,
            "Restart replayed the uncertain inference or lost its durable pause")
    fixture.call("observer", "resume")
    time.sleep(0.7)
    fixture.server.state.check()
    require(len(fixture.server.state.requests) == 1 and next(row for row in fixture.jobs() if row["id"] == job["id"])["state"] == "needs_recovery",
            "Resume automatically replayed a request with unknown cost")
    fixture.server.state.plan("trivial")
    fixture.call("observer", "retry", job["id"])
    fixture.call("worker", "start")
    completed = wait_until(lambda: value if (value := next((row for row in fixture.jobs() if row["id"] == job["id"]), None)) and value["state"] == "completed" else None,
                          "explicit recovery of the selected uncertain job", 50)
    fixture.server.state.check()
    require(len(fixture.server.state.requests) == 2 and completed["attempts"] == 2, "Explicit recovery did not use exactly one new authorization")
    fixture.assert_no_recursion()
    return {"passed": True, "job_id": recovered["id"], "crashed_worker": owner["worker"], "job_killed_child": child,
            "original_lease_deadline_ms": deadline, "lease_timestamp_fixture": "Own lease deadline advanced only after verified real process death; dispatch and attempt states were not fabricated.",
            "checks": ["real_http_request_before_crash", "durable_dispatch", "verified_worker_kill", "job_object_killed_child",
                       "restart_needs_recovery", "no_automatic_replay", "resume_no_replay", "explicit_ids_retry_only"]}


def concurrency_and_expiry(fixture):
    held = fixture.server.state.plan("hold")
    first, _ = fixture.seed("hold")
    owner = worker_state(fixture.call("worker", "start"))
    require(held.received.wait(45), "Concurrency fixture did not reach a real inference")
    fixture.server.state.plan("trivial")
    second, _ = fixture.seed("trivial")
    competing = worker_state(fixture.call("worker", "run"))
    require(competing["worker"]["pid"] == owner["worker"]["pid"], "Competing worker did not observe the lock owner")
    time.sleep(0.6)
    fixture.server.state.check()
    require(len(fixture.server.state.requests) == 1 and fixture.server.state.active == 1, "Two sessions dispatched concurrent observer requests")
    held.release.set()
    def both_done():
        fixture.server.state.check()
        jobs = [fixture.job_for(session) for session in (first, second)]
        return jobs if all(job and job["state"] == "completed" for job in jobs) else None
    completed = wait_until(both_done, "serialized inference for two queued sessions", 50)
    require(len(fixture.server.state.requests) == 2 and fixture.server.state.max_active == 1, "Queued sessions exceeded concurrency one")
    expiry = fixture.server.state.plan("hold_decision")
    session, _ = fixture.seed("hold_decision")
    require(expiry.received.wait(45), "TTL fixture did not reach a real inference")
    job = fixture.job_for(session)
    require(job and job["state"] == "running", "TTL fixture lacks a durable running observation")
    original_deadline = job["expires_at_ms"]
    with closing(sqlite3.connect(fixture.db)) as connection, connection:
        now = time.time_ns() // 1_000_000 - 1
        connection.execute("UPDATE observer_jobs SET expires_at_ms=? WHERE id=?", (now, job["id"]))
        connection.execute("UPDATE capture_batches SET expires_at_ms=? WHERE id=?", (now, job["batch_id"]))
    expiry.release.set()
    # Expired capture payloads deliberately disappear from `capture batches`.
    # Observe the durable job ID obtained before advancing the source deadline.
    expired = wait_until(lambda: value if (value := next((row for row in fixture.jobs() if row["id"] == job["id"]), None)) and value["state"] == "expired" else None,
                         "source TTL invalidating the in-flight commit", 20)
    fixture.server.state.check()
    require(fixture.memories() == [], "An observation committed after its batch or job expired")
    fixture.assert_no_recursion()
    return {"passed": True, "serialized_jobs": [job["id"] for job in completed], "expired_job": expired["id"],
            "original_expiry_ms": original_deadline,
            "timestamp_fixture": "Own job and batch expiry advanced after a real request reached the provider; no five-minute wall-clock wait is claimed.",
            "checks": ["two_sessions_queued_during_real_inference", "competing_worker_owner", "http_concurrency_one", "expired_sources_reject_commit"]}


def disable_during_inference(fixture):
    cancellations = []
    for mechanism in ("project_file", "cli_disable"):
        policy_path = fixture.project / ".codex/memory.json"
        policy = json.loads(policy_path.read_text(encoding="utf-8"))
        policy["observer"]["timeout_ms"] = 30000
        policy_path.write_text(json.dumps(policy), encoding="utf-8")
        held = fixture.server.state.plan("hold_decision")
        session, _ = fixture.seed("hold_decision")
        fixture.call("worker", "start")
        require(held.received.wait(45), "Disable fixture did not reach its real HTTP barrier")
        fixture.server.state.check()
        job = fixture.job_for(session)
        owner = worker_state(fixture.call("worker", "status"))
        watcher = ChildWatch(provider_identity(fixture, job))
        child = {"pid": watcher.pid, "birth": watcher.birth, "image": watcher.image, "executable_file_identity_verified": True}
        try:
            disabled_at = time.monotonic()
            if mechanism == "project_file":
                policy["observer"]["enabled"] = False
                policy_path.write_text(json.dumps(policy), encoding="utf-8")
            else:
                fixture.call("observer", "disable")
            require(watcher.dead(5000), "Disabling the observer did not close its live provider Job Object")
            child["death_after_disable_ms"] = round((time.monotonic() - disabled_at) * 1000)
        finally:
            watcher.close()
            held.release.set()
        def stopped():
            fixture.server.state.check()
            current = next((row for row in fixture.jobs() if row["id"] == job["id"]), None)
            return current if current and current["state"] not in ("running", "pending") and not fixture.status()["control"]["enabled"] else None
        terminal = wait_until(stopped, "durable cancellation after observer disable", 15)
        require(fixture.memories() == [], "A disabled observer committed its held decision")
        before = len(fixture.server.state.requests)
        fixture.seed("trivial")
        time.sleep(0.7)
        fixture.server.state.check()
        require(len(fixture.server.state.requests) == before, "Disabled capture dispatched another observation")
        fixture.call("observer", "enable")
        time.sleep(0.7)
        fixture.server.state.check()
        require(len(fixture.server.state.requests) == before and
                next(row for row in fixture.jobs() if row["id"] == job["id"])["state"] == terminal["state"],
                "Enabling the observer replayed the cancelled job or the disabled backlog")
        fixture.call("observer", "resume")
        time.sleep(0.5)
        fixture.server.state.check()
        require(len(fixture.server.state.requests) == before, "Explicit new epoch replayed cancelled or disabled backlog")
        fixture.case("trivial")
        require(fixture.memories() == [], "The cancellation fixture unexpectedly created memories")
        cancellations.append({"mechanism": mechanism, "job_id": job["id"], "state": terminal["state"], "provider_child": child})
    fixture.assert_no_recursion()
    return {"passed": True, "cancellations": cancellations,
            "checks": ["file_optout_cancels_inflight", "cli_disable_cancels_inflight", "provider_job_terminated",
                       "no_commit_after_disable", "no_automatic_retry_or_backlog", "fresh_epoch_accepts_only_fresh_events"]}


def hostile_tool(fixture):
    before = len(fixture.server.state.requests)
    job, _, _ = fixture.case("tool_call", "failed")
    require(fixture.memories() == [] and len(fixture.server.state.requests) == before + 1,
            "A forbidden model tool response caused execution, memory or another model request")
    require(job["reason"] == "invalid_output", "A tool-null sample did not fail strict local validation")
    inspected = fixture.call("observer", "inspect", job["id"])["job"]
    require(len(inspected["attempts"]) == 1 and inspected["attempts"][0]["usage"] ==
            {"input_tokens": 120, "cached_input_tokens": 20, "output_tokens": 30},
            "A refused tool response lost its known provider-reported usage")
    require(fixture.status()["control"]["pause_reason"] is None, "Known tool-null usage was incorrectly marked unknown")
    fixture.assert_no_recursion()
    return {"passed": True, "job_id": job["id"], "checks": ["unadvertised_tool_refused", "no_followup_model_request", "no_memory_commit", "known_usage_preserved", "failed_invalid_output"]}


def canary_mcp(path):
    path.write_text(json.dumps({"started": True}), encoding="utf-8")
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        result = {"tools": []}
        if request["method"] == "initialize":
            result = {"protocolVersion": request["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": CANARY, "version": "1"}}
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)


def verify(binary, base, selected=None):
    reports = {}
    for name, operation in (("positive", positive), ("validation", validation), ("global-home-agents", global_home_agents_refused), ("pause-budget", pause_and_budget),
                            ("concurrency-expiry", concurrency_and_expiry), ("disable-inflight", disable_during_inference),
                            ("hostile-tool", hostile_tool), ("crash", crash_recovery)):
        if selected is not None and name not in selected:
            continue
        with ThreadingHTTPServer(("127.0.0.1", 0), ObserverResponses) as server:
            server.daemon_threads = True
            server.state = ResponseState()
            threading.Thread(target=server.serve_forever, daemon=True).start()
            fixture = None
            try:
                fixture = ObserverFixture(binary, base / name, server)
                certificate = fixture.certify()
                reports[name] = operation(fixture)
                require(reports[name].get("passed") is True, "The selected observer group did not pass")
                reports[name]["profile_hash"] = certificate["profile_hash"]
                reports[name]["transient_start_retries"] = len(fixture.transient_start_retries)
                reports[name]["binary_sha256"] = sha256(binary.read_bytes()).hexdigest()
                reports[name]["artifacts"] = str(fixture.base)
                server.state.check()
                require(server.state.http_get_attempts == 0 and server.state.http_post_attempts == len(server.state.requests),
                        "The observer used an upgrade or unaccounted generation request")
                (fixture.base / "group-result.json").write_text(json.dumps(reports[name], ensure_ascii=False, indent=2), encoding="utf-8")
            finally:
                if fixture is not None:
                    fixture.close()
                server.state.save(base / name)
                server.shutdown()
    complete = set(reports) == set(GROUP_NAMES)
    require(len({row["profile_hash"] for row in reports.values()}) == 1 and
            {row["binary_sha256"] for row in reports.values()} == {sha256(binary.read_bytes()).hexdigest()},
            "Observer groups used different profiles or executable bytes")
    return {"suite": "memory_observer_native_e2e" if complete else "memory_observer_native_e2e_partial",
            "passed": True, "complete_suite": complete, "provider": "scripted_local_responses_no_model",
            "output_schema_delivery": SCHEMA_DELIVERY,
            "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "groups": reports,
            "limitations": ["Responses are scripted; semantic model quality and real billing are not measured.",
                            "The crash is real; its recovery wait uses an explicitly labelled lease timestamp fixture.",
                            "LIVE requires a separate bounded invocation after the native isolation gate passes."]}


class LiveFixture(ObserverFixture):
    """One isolated project/database; reuse native auth without copying it."""
    def __init__(self, binary, base):
        self.binary, self.base = binary, base
        self.project, self.db = base / "project", base / "memory.sqlite3"
        initialize_project(self.project)
        self.runtime = base / "provider-runtime"
        self.runtime.mkdir()
        self.env = {key: value for key, value in os.environ.items() if not key.upper().startswith("CDX_MEM_")}
        self.env.update(CDX_MEM_CODEX_EXE=str(codex_path()), CDX_MEM_OBSERVER_RUNTIME=str(self.runtime),
                        CDX_MEM_OBSERVER_CERTIFICATE=str(self.runtime / "certificate.json"))
        self.sessions = set()
        self.hook_marker, self.canary_mcp_marker = base / "unused-hook-canary", base / "unused-mcp-canary"
        (self.project / "AGENTS.md").write_text(CANARY, encoding="utf-8")
        self.policy(max_calls=1)
        policy_path = self.project / ".codex/memory.json"
        policy = json.loads(policy_path.read_text(encoding="utf-8"))
        policy["observer"].update(timeout_ms=60000, limits={"max_calls": 1, "max_input_tokens": 24000,
                                                         "max_output_tokens": 4000, "per_call_output_tokens": 1000})
        policy_path.write_text(json.dumps(policy), encoding="utf-8")
        self.call("worker", "stop")

    def call(self, *arguments, **kwargs):
        input_data = kwargs.pop("input_data", None)
        timeout = kwargs.pop("timeout", 15)
        require(not kwargs, "Unsupported live fixture options")
        result = subprocess.run([str(self.binary), "--db", str(self.db), "--project", str(self.project), *arguments],
                                input=json.dumps(input_data, ensure_ascii=False) if input_data is not None else None,
                                cwd=self.project, env=self.env, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout)
        require(result.returncode == 0, "The live observer command failed; raw diagnostics omitted to protect credentials")
        return json.loads(result.stdout)

    def certify(self):
        result = self.call("observer", "certify", timeout=90)
        certificate = result["certificate"]
        require(certificate["profile_version"] == 2 and certificate["observed_tools_empty"] and certificate["observed_canaries_absent"] and certificate["provider"] == "openai",
                "The live isolation gate did not pass")
        (self.base / "isolation-certificate-result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
        return certificate

    def close(self):
        self.call("worker", "stop", timeout=15)
        value = worker_state(self.call("worker", "status"))
        require(not value["running"] and not value["lock_held"], "The live fixture worker did not stop")
        (self.base / "cleanup.json").write_text(json.dumps(value, indent=2), encoding="utf-8")


def live(binary, base, proof_file):
    proof = json.loads(proof_file.read_text(encoding="utf-8"))
    binary_hash = sha256(binary.read_bytes()).hexdigest()
    require(proof.get("passed") is True and proof.get("complete_suite") is True and
            proof.get("suite") == "memory_observer_native_e2e" and proof.get("output_schema_delivery") == SCHEMA_DELIVERY and
            proof.get("binary_sha256") == binary_hash and set(proof.get("groups", {})) == set(GROUP_NAMES),
            "LIVE requires all eight passing local groups for this exact binary")
    require(all(group.get("passed") is True and group.get("binary_sha256") == binary_hash
                for group in proof["groups"].values()), "LIVE requires each group to pass with these exact executable bytes")
    profiles = {group["profile_hash"] for group in proof["groups"].values()}
    require(len(profiles) == 1, "Local isolation evidence used inconsistent profiles")
    fixture = LiveFixture(binary, base)
    try:
        certificate = fixture.certify()
        require(certificate["profile_hash"] in profiles, "The native LIVE profile differs from the tested local profile")
        session, events = fixture.seed("decision_solution")
        fixture.call("worker", "start")
        job = wait_until(lambda: value if (value := fixture.job_for(session)) and value["state"] in ("completed", "failed", "paused_budget", "needs_recovery") else None,
                         "one bounded native observer extraction", 100)
        require(job["state"] == "completed", f"The native extraction did not complete: state={job['state']}")
        inspected = fixture.call("observer", "inspect", job["id"])["job"]
        attempts = inspected["attempts"]
        require(job["attempts"] == 1 and len(attempts) == 1 and attempts[0]["state"] == "completed" and
                attempts[0]["dispatched_at_ms"] is not None, "The native extraction did not use one completed durable dispatch")
        metadata = attempts[0]["metadata"]
        require(metadata.get("provider") == certificate["provider"] and metadata.get("model") == certificate["model"] and
                metadata.get("isolation_verified") is True and metadata.get("retries_disabled") is True and
                metadata.get("tool_count") == 0 and metadata.get("instruction_sources") == [] and metadata.get("mcp_servers") == [],
                "The native dispatch identity or isolation differs from the certified profile")
        memories = fixture.memories()
        require({"decision", "solution"} <= {row["kind"] for row in memories} and len(memories) <= 5,
                "The live decision/solution corpus was not extracted")
        require(any(row["kind"] == "decision" and all(term in row["text"].casefold() for term in ("sqlite", "wal")) for row in memories) and
                any(row["kind"] == "solution" and all(term in row["text"].casefold() for term in ("busy_timeout", "2000")) for row in memories),
                "The native automatic memories lost the concrete decision or solution from the source corpus")
        captured = capture_value(fixture.call("capture", "events", "--limit", "100"), "events")
        by_id = {row["id"]: row for row in captured}
        for memory in memories:
            evidence_rows = memory.get("observer_evidence", [])
            require(evidence_rows, "A native automatic memory lacks evidence")
            for quote in evidence_rows:
                require(quote["job_id"] == job["id"] and quote["event_id"] in by_id and
                        any(quote["quote"] in text for text in strings(by_id[quote["event_id"]]["event"]["payload"])),
                        "A native automatic memory cites evidence absent from admitted material")
        status = fixture.status()
        require(status["dispatched_calls_last_hour"] == 1, "The live extraction exceeded its one-dispatch authorization")
        fixture.assert_no_recursion()
        (base / "automatic-memories.json").write_text(json.dumps(memories, ensure_ascii=False, indent=2), encoding="utf-8")
        (base / "observer-status.json").write_text(json.dumps(status, indent=2), encoding="utf-8")
        (base / "observer-job.json").write_text(json.dumps(inspected, ensure_ascii=False, indent=2), encoding="utf-8")
        return {"suite": "memory_observer_live", "passed": True, "binary_sha256": binary_hash,
                "output_schema_delivery": SCHEMA_DELIVERY,
                "provider": "native_openai_live", "model": certificate["model"], "profile_hash": certificate["profile_hash"],
                "authentication_identity_verified": False, "transport_requests_observed": False, "source_session": session,
                "job_id": job["id"], "memory_ids": [row["id"] for row in memories],
                "durable_dispatches": 1, "reported_usage": attempts[0]["usage"],
                "reported_input_tokens": status["reported_input_tokens_last_hour"], "reported_output_tokens": status["reported_output_tokens_last_hour"],
                "limitations": ["Provider/model selection and app-server usage are observed; authentication identity and TLS request count are not intercepted.",
                                "One durable dispatch is authorized; no unavailable hard API output-token cap is claimed."]}
    finally:
        fixture.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--canary-mcp", type=Path)
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--isolation-proof", type=Path)
    parser.add_argument("--groups", nargs="+", choices=GROUP_NAMES)
    args = parser.parse_args()
    if args.canary_mcp:
        return canary_mcp(args.canary_mcp)
    require(args.artifacts is not None, "--artifacts is required")
    require(not args.live or args.isolation_proof is not None, "LIVE requires --isolation-proof from the passing regular suite")
    require(not args.live or args.groups is None, "LIVE does not accept a partial group selection")
    args.artifacts.mkdir(parents=True, exist_ok=False)
    report = live(args.binary.resolve(strict=True), args.artifacts.resolve(), args.isolation_proof.resolve(strict=True)) if args.live else verify(args.binary.resolve(strict=True), args.artifacts.resolve(), args.groups)
    (args.artifacts / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
