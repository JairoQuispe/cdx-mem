"""Native Lite hook recall, compaction, resume and CodeMode; scripted provider."""
import argparse
from contextlib import closing
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import threading
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from memory_capture_e2e import install_capture_package
from memory_e2e import codex_path, find_record, json_values, run_session
from memory_observer_e2e import selected_metadata
from memory_progressive import context_absent, disabled_context_override
from memory_protocol import DEFAULT_BINARY, initialize_project, require
from memory_retrieval_corpus import additional_context
from memory_schema_cost import call_item, references
from memory_worker import json_command, worker_state

COMPACT_MARKER = "PRIVATE_MEMORY_CONTEXT_COMPACT"
BLOCK = re.compile(r"<cdx-mem-context>\s*(.*?)\s*</cdx-mem-context>", re.S)
VALUE = re.compile(r"CONTINUITY_[0-9a-f]{32}")


def envelopes(request):
    found = []
    for item in request.get("input", []):
        if item.get("role") == "developer":
            for part in item.get("content", []):
                for match in BLOCK.finditer(part.get("text", "")):
                    value = json.loads(match.group(1))
                    require(value.get("source") == "cdx-mem" and isinstance(value.get("epoch"), int), "Malformed native envelope")
                    if value.get("mode") == "index":
                        require(all("text" not in row and "excerpt" not in row for row in value["memories"]), "Native startup index disclosed body/excerpt")
                    found.append(value)
    return found


def catalog(request):
    tools = list(request.get("tools", []))
    for item in request.get("input", []):
        if item.get("type") == "additional_tools":
            tools.extend(item.get("tools", []))
    return list(references(tools))


def message(text, number):
    return {"id": f"context_message_{number}", "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}


class Trial:
    def __init__(self, name, mode, memory=None):
        self.name, self.mode, self.memory = name, mode, memory
        self.requests, self.failure, self.saved = [], None, None
        self.compactions, self.ordinary, self.derived = 0, 0, []

    def item(self, request):
        self.requests.append(request)
        number = len(self.requests)
        require(number <= 5, "Unexpected generation/compaction loop")
        users = [row for row in request.get("input", []) if row.get("role") == "user"]
        if COMPACT_MARKER in json.dumps(users):
            self.compactions += 1
            require(self.compactions == 1, "Repeated compaction")
            return message("Resumen sintético sin la decisión ni su código.", number), 100
        self.ordinary += 1
        context_absent(request)
        require(request.get("tools") is None and any(row.get("type") == "additional_tools" for row in request.get("input", [])),
                "The actual native request did not use the Lite additional-tools layout")
        if self.mode == "save":
            if self.ordinary == 1:
                choices = [(tool, ns) for tool, ns in catalog(request) if tool["name"].endswith("memory_save")]
                require(len(choices) == 1, "A did not expose one memory_save")
                return call_item(*choices[0], number, self.memory), 100
            outputs = [row.get("output") for row in request.get("input", []) if row.get("type", "").endswith("call_output")]
            saved = [find_record(value) for value in outputs if any(isinstance(row, dict) and "memory" in row for row in json_values(value))]
            require(len(saved) == 1 and saved[0]["text"] == self.memory["text"], "A did not receive durable save bytes")
            self.saved = saved[0]
            return message("Recuerdo guardado.", number), 100
        visible = envelopes(request)
        details = [row for block in visible for row in block.get("memories", []) if isinstance(row.get("text"), str)]
        if self.mode == "continue":
            if self.ordinary == 1:
                index = [row for block in visible if block["mode"] == "index" for row in block["memories"]]
                require(not details and index and index[0]["kind"] == "pending", "Fresh chat did not prioritize a pending title")
                tool, = [(tool, ns) for tool, ns in catalog(request) if tool["name"].endswith("memory_get")]
                return call_item(*tool, number, {"id": index[0]["id"]}), 100
            output, = [row["output"] for row in request["input"] if row.get("type", "").endswith("call_output")]
            return message(find_record(output)["text"], number), 100
        if self.mode == "empty":
            require(not details, "Negative control received detail bodies")
            return message("SIN_MEMORIA", number), 100
        require(details, "Actual request lacks automatic hook detail")
        newest = max(block["epoch"] for block in visible)
        current = [row for block in visible if block["epoch"] == newest for row in block.get("memories", []) if "text" in row]
        values = {value for row in current for value in VALUE.findall(row["text"])}
        require(len(values) == 1, "Current envelope lacks one source-derived continuity value")
        value, = values
        self.derived.append({"epoch": newest, "value": value, "ids": [row["id"] for row in current]})
        if self.mode == "compact" and self.ordinary == 1:
            choices = [(tool, ns) for tool, ns in catalog(request) if tool["name"].endswith("memory_status")]
            require(len(choices) == 1, "Status tool for continuation absent")
            return call_item(*choices[0], number, {}), 100000
        if self.mode == "codemode" and self.ordinary == 1:
            choices = [(tool, ns) for tool, ns in catalog(request) if tool.get("type") == "custom" and tool["name"] == "exec"]
            require(len(choices) == 1, "Native CodeMode executor absent")
            return call_item(*choices[0], number, code='text("CONTEXT_CODEMODE_EXECUTED");'), 100
        if self.mode == "codemode":
            outputs = [row.get("output") for row in request.get("input", []) if row.get("type", "").endswith("call_output")]
            require(any("CONTEXT_CODEMODE_EXECUTED" in [line.strip() for line in value.splitlines()]
                        for value in json_values(outputs) if isinstance(value, str)), "Real CodeMode stdout marker not delivered")
        if self.mode == "compact":
            require(self.compactions == 1 and len(self.derived) == 2 and self.derived[-1]["epoch"] == self.derived[0]["epoch"] + 1, "Compaction did not reinsert in exactly one new epoch")
        return message("DECISIÓN_RECUPERADA " + value, number), 100


class CodeTrial(Trial):
    """Assert the automatic code envelope received by the native provider."""
    def __init__(self, name, *, hints=True, count=None, paths=None, symbol=None, reason=None,
                 memory_id=None, budget=1200, compact=False, after_epoch=None, guide=None,
                 ready_trace=None, ready_after_ms=None):
        super().__init__(name, "code")
        self.expected_hints, self.count, self.paths, self.reason = hints, count, paths, reason
        self.symbol = symbol
        self.memory_id, self.budget, self.compact = memory_id, budget, compact
        self.after_epoch, self.guide = after_epoch, guide
        self.ready_trace, self.ready_after_ms = ready_trace, ready_after_ms

    def item(self, request):
        self.requests.append(request)
        number = len(self.requests)
        require(number <= 5, "Unexpected code context/compaction loop")
        users = [row for row in request.get("input", []) if row.get("role") == "user"]
        if COMPACT_MARKER in json.dumps(users):
            self.compactions += 1
            require(self.compact and self.compactions == 1, "Unexpected code context compaction")
            return message("Resumen sintético sin rutas ni símbolos de código.", number), 100
        self.ordinary += 1
        if self.ready_trace is not None:
            rows = [json.loads(line) for line in self.ready_trace.read_text(encoding="utf-8").splitlines()] if self.ready_trace.exists() else []
            exits = [row for row in rows if row["wall_ms"] >= self.ready_after_ms and row["kind"] in ("ready", "timeout")]
            require(exits and exits[-1]["kind"] == "ready", "Native prerequisite failed: readiness waiter did not record success")
        context_absent(request)
        require(request.get("tools") is None and any(row.get("type") == "additional_tools" for row in request.get("input", [])),
                "Code context did not reach a native Lite request")
        visible = envelopes(request)
        sizes = []
        for row in request.get("input", []):
            if row.get("role") != "developer":
                continue
            for part in row.get("content", []):
                for match in BLOCK.finditer(part.get("text", "")):
                    payload = json.loads(match.group(1))
                    tokens = math.ceil(len(match.group(0)) / 3)
                    limit = min(300, self.budget) if payload["mode"] == "index" else self.budget
                    require(tokens <= limit, "Memories, code hints and wrapper exceeded their shared budget")
                    sizes.append({"mode": payload["mode"], "epoch": payload["epoch"], "approximate_tokens": tokens, "limit": limit})
        require(all(not block.get("code_hints") for block in visible if block["mode"] in ("index", "compact", "resume")),
                "Startup, compaction or resume replayed code hints")
        epoch = max((block["epoch"] for block in visible), default=None)
        if self.after_epoch is not None:
            require(epoch is not None and epoch > self.after_epoch, "Resume did not revalidate into a new epoch")
        current = [block for block in visible if block["epoch"] == epoch]
        hints = [hint for block in current for hint in block.get("code_hints", [])]
        require(len(hints) <= 3 and len({row["path"] for row in hints}) == len(hints), "Automatic code hints exceeded three unique paths")
        for hint in hints:
            require(isinstance(hint.get("path"), str) and hint["path"] and not Path(hint["path"]).is_absolute()
                    and ".." not in hint["path"].replace("\\", "/").split("/"), "Code hint escaped the project")
            require(hint.get("symbol") is None or isinstance(hint["symbol"], str), "Code hint has no explicit symbol field")
            require("symbol" in hint and hint.get("reason") in {"exact_match", "exact_path", "relevant_memory", "task_terms"}
                    and hint.get("confidence") == "high", "Automatic code hint lacks high-confidence evidence")
        expect_hints = self.expected_hints and not (self.compact and self.ordinary > 1)
        if self.expected_hints is not None or self.compact and self.ordinary > 1:
            require(bool(hints) == expect_hints, "Actual provider request has unexpected code hints")
        if expect_hints:
            if self.count is not None:
                require(len(hints) == self.count, "Strong candidates did not exercise the three-hint bound")
            if self.paths is not None:
                require({row["path"] for row in hints} == set(self.paths), "Automatic hints chose unexpected routes")
            if self.reason is not None:
                require(all(row["reason"] == self.reason for row in hints), "Automatic hints lost their evidence reason")
            if self.symbol is not None:
                require(all(isinstance(row["symbol"], str) and (row["symbol"] == self.symbol or row["symbol"].endswith("::" + self.symbol)) for row in hints),
                        "Code hints delivered another symbol")
        memories = [row for block in current for row in block.get("memories", [])]
        if self.memory_id is not None:
            require(any(row["id"] == self.memory_id and "text" in row for row in memories), "Code hints displaced a selected memory body")
        if self.guide is not None:
            require(any(self.guide in part.get("text", "").replace("\r\n", "\n")
                        for row in request.get("input", []) if row.get("role") == "developer" for part in row.get("content", [])),
                    "Checkpoint did not take precedence over automatic code context")
        self.derived.append({"epoch": epoch, "hints": hints, "memory_ids": [row["id"] for row in memories], "budgets": sizes})
        if self.compact and self.ordinary == 1:
            choices = [(tool, ns) for tool, ns in catalog(request) if tool["name"].endswith("memory_status")]
            require(len(choices) == 1, "Code compaction continuation has no status tool")
            return call_item(*choices[0], number, {}), 100000
        if self.compact:
            require(self.compactions == 1 and self.derived[-1]["epoch"] > self.derived[0]["epoch"], "Native code compaction did not advance epoch")
        return message("\n".join(row["path"] + " " + str(row["symbol"]) + " " + row["reason"] for row in hints) or "SIN_PISTAS", number), 100


class Responses(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        trial = self.server.trial
        try:
            require(self.path == "/v1/responses" and not self.headers.get("Authorization"), "Unexpected endpoint/auth")
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            item, tokens = trial.item(request)
            response = {"id": f"context_{trial.name}_{len(trial.requests)}", "object": "response", "status": "in_progress", "output": []}
            usage = {"input_tokens": tokens, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 10, "total_tokens": tokens + 10}
            events = [{"type": "response.created", "response": response}]
            if item["type"] == "message":
                events.append({"type": "response.output_text.delta", "item_id": item["id"], "output_index": 0, "content_index": 0, "delta": item["content"][0]["text"]})
            events += [{"type": "response.output_item.done", "output_index": 0, "item": item}, {"type": "response.completed", "response": {**response, "status": "completed", "output": [item], "usage": usage}}]
            body = "".join(f"event: {row['type']}\ndata: {json.dumps(row)}\n\n" for row in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        except Exception as error:
            trial.failure = error
            self.send_error(500, "Private context assertion failed")


def hook_contract(binary, db, project, env):
    call = lambda *args, **kw: json_command(binary, db, project, *args, env=env, **kw)
    common = {"cwd": str(project), "session_id": "contract-" + uuid.uuid4().hex}
    hook = lambda kind, **kw: call("hook", input_data={**common, "hook_event_name": kind, **kw})
    index = additional_context(hook("SessionStart", source="startup"))
    require(math.ceil(len(index) / 3) <= 300, "Startup budget exceeded")
    first = additional_context(hook("UserPromptSubmit", turn_id="steer-turn", prompt="persistencia citrino"))
    require(first and math.ceil(len(first) / 3) <= 1200, "Index prevented bounded detail")
    require(not additional_context(hook("UserPromptSubmit", turn_id="steer-turn", prompt="persistencia citrino")), "Duplicate prompt reinjected")
    second = additional_context(hook("UserPromptSubmit", turn_id="steer-turn", prompt="pruebas mostaza"))
    require(second and "MOSTAZA" in second, "Different same-turn steering was suppressed")
    child = additional_context(hook("UserPromptSubmit", turn_id="steer-turn", prompt="persistencia citrino", agent_id="child-" + uuid.uuid4().hex))
    require(child and "CONTINUITY_" in child, "A different actor inherited the parent's delivery suppression")
    hook("PreCompact", turn_id="steer-turn", trigger="manual")
    hook("PostCompact", turn_id="steer-turn", trigger="manual")
    compacted = additional_context(hook("SessionStart", source="compact"))
    prior = json.loads(BLOCK.search(first).group(1))["epoch"]
    require(json.loads(BLOCK.search(compacted).group(1))["epoch"] == prior + 1, "Compaction advanced epoch twice")
    with closing(sqlite3.connect(db, timeout=1)) as lock, lock:
        lock.execute("BEGIN IMMEDIATE")
        started = time.monotonic()
        busy = hook("UserPromptSubmit", turn_id="busy-turn", prompt="persistencia citrino")
        elapsed = time.monotonic() - started
        lock.rollback()
    require(busy == {} and elapsed <= 2, "Busy hook did not fail open within two seconds")
    for flag, value in (("CDX_MEM_CONTEXT", "0"), ("CDX_MEM_CAPTURE", "0"), ("CDX_MEM_OBSERVER", "1")):
        disabled = json_command(binary, db, project, "hook", env={**env, flag: value}, input_data={**common,
            "hook_event_name": "UserPromptSubmit", "turn_id": flag, "prompt": "persistencia citrino"})
        require(disabled == {}, "An opt-out/observer environment still injected context")
    disabled_compactions = []
    for flag in ("CDX_MEM_CONTEXT", "CDX_MEM_CAPTURE"):
        actor = {"cwd": str(project), "session_id": "disabled-compact-" + uuid.uuid4().hex}
        invoke = lambda kind, event_env=env, **kw: json_command(binary, db, project, "hook", env=event_env,
            input_data={**actor, "hook_event_name": kind, **kw})
        invoke("SessionStart", source="startup")
        original = additional_context(invoke("UserPromptSubmit", turn_id="before", prompt="persistencia citrino"))
        require(original, "Disabled-compaction fixture lacks an initial detail delivery")
        original_epoch = json.loads(BLOCK.search(original).group(1))["epoch"]
        disabled_env = {**env, flag: "0"}
        for kind, extra in (("PreCompact", {"turn_id": "compact", "trigger": "manual"}),
                            ("PostCompact", {"turn_id": "compact", "trigger": "manual"}),
                            ("SessionStart", {"source": "compact"})):
            require(invoke(kind, event_env=disabled_env, **extra) == {}, "Disabled compaction exposed a context payload")
        fresh = additional_context(invoke("UserPromptSubmit", turn_id="after", prompt="persistencia citrino"))
        require(fresh and "CONTINUITY_" in fresh, "Re-enabling after disabled compaction suppressed fresh detail")
        new_epoch = json.loads(BLOCK.search(fresh).group(1))["epoch"]
        require(new_epoch > original_epoch, "Disabled compaction did not invalidate the old context epoch")
        invoke("SessionEnd", reason="other")
        disabled_compactions.append({"flag": flag, "before_epoch": original_epoch, "after_epoch": new_epoch})
    hook("SessionEnd", reason="other")
    unicode_rows = []
    for number in range(2):
        text = "Control Unicode limón: " + "🍋" * 1300 + " UNICODE_END_" + uuid.uuid4().hex
        row = call("save", input_data={"kind": "finding", "title": "Control Unicode limón " + str(number), "text": text})["memory"]
        unicode_rows.append(row)
    unicode_session = {"cwd": str(project), "session_id": "unicode-" + uuid.uuid4().hex}
    call("hook", input_data={**unicode_session, "hook_event_name": "SessionStart", "source": "startup"})
    unicode_block = additional_context(call("hook", input_data={**unicode_session, "hook_event_name": "UserPromptSubmit", "turn_id": "unicode", "prompt": "unicode limón"}))
    unicode_payload = json.loads(BLOCK.search(unicode_block).group(1))
    require(all(any(row["id"] == expected["id"] and row.get("text") == expected["text"] for row in unicode_payload["memories"]) for expected in unicode_rows), "Unicode body was truncated or lost")
    require(math.ceil(len(unicode_block) / 3) <= 1200 and 10000 < len(unicode_block.encode()) <= 16384, "Unicode output did not exercise the intended bounded multibyte case")
    call("hook", input_data={**unicode_session, "hook_event_name": "SessionEnd", "reason": "other"})
    return {"passed": True, "busy_elapsed_ms": round(elapsed * 1000), "disabled_compactions": disabled_compactions,
            "unicode": {"characters": len(unicode_block), "utf8_bytes": len(unicode_block.encode()), "approximate_tokens": math.ceil(len(unicode_block) / 3)},
            "checks": ["index_then_detail", "prompt_digest_steering", "duplicate_prompt_suppressed", "actor_isolation", "single_compact_epoch", "busy_fail_open_without_mcp", "environment_optouts", "disabled_compaction_invalidates_epoch"]}


def verify(binary, base):
    reports, trials = {}, {}
    with ThreadingHTTPServer(("127.0.0.1", 0), Responses) as server:
        server.daemon_threads = True
        env, home, project, other, installed, hook_path = install_capture_package(base, binary, server.server_port)
        db = home / "memory/cdx-mem/memory.sqlite3"
        env["CDX_MEM_DB"] = str(db)
        model, metadata = selected_metadata()
        metadata["multi_agent_version"] = "disabled"
        metadata["supports_search_tool"] = False
        require(metadata.get("use_responses_lite") is True, "Selected metadata does not exercise Lite")
        catalogs = {}
        for mode, tool_mode in (("direct", "direct"), ("codemode", "code_mode_only")):
            path = home / (mode + "-catalog.json")
            path.write_text(json.dumps({"models": [{**metadata, "tool_mode": tool_mode}]}, ensure_ascii=False), encoding="utf-8")
            catalogs[mode] = path
        policy = {"capture": {"enabled": True}, "context": {"enabled": True}, "observer": {"enabled": False}}
        for path in (project, other):
            (path / ".codex").mkdir(exist_ok=True)
            (path / ".codex/memory.json").write_text(json.dumps(policy), encoding="utf-8")
        same_name = base / "sibling/project"
        same_name.parent.mkdir()
        initialize_project(same_name)
        (same_name / ".codex").mkdir()
        (same_name / ".codex/memory.json").write_text(json.dumps(policy), encoding="utf-8")
        call = lambda *args, **kw: json_command(binary, db, project, *args, env=env, **kw)
        call("worker", "stop")
        cli_version = subprocess.check_output([str(codex_path()), "--version"], env=env, cwd=project, text=True, timeout=5).strip()
        require(cli_version in {"codex-cli 0.174.0", "codex-cli 0.180.0-alpha.5.1"},
                "Native context fixture requires the pinned CLI or desktop backend")
        threading.Thread(target=server.serve_forever, daemon=True).start()

        def session(name, mode, prompt, *, resume=None, cwd=project, tools="direct", compact=False, memory=None, code=None, event_env=None):
            trial = server.trial = CodeTrial(name, **code) if code is not None else Trial(name, mode, memory)
            trials[name] = trial
            args = [str(codex_path()), "exec", "--json", "--sandbox", "read-only", "--trust", "--dangerously-bypass-hook-trust", "--cd", str(cwd),
                    "--enable" if tools == "codemode" else "--disable", "code_mode", "-c", disabled_context_override(),
                    "-c", "model=" + json.dumps(model), "-c", "model_catalog_json=" + json.dumps(str(catalogs[tools]))]
            if compact:
                args += ["-c", "model_auto_compact_token_limit=50000", "-c", "compact_prompt=" + json.dumps(COMPACT_MARKER)]
            if resume:
                args += ["resume", resume]
            try:
                result = run_session(args, prompt, event_env or env, cwd, 120)
            except Exception:
                if trial.failure:
                    raise trial.failure
                raise
            require(not trial.failure, "Native context provider failed")
            (base / (name + "-visible.json")).write_text(json.dumps([row for row in result["items"] if row.get("type") != "reasoning"], ensure_ascii=False, indent=2), encoding="utf-8")
            reports[name] = {"thread_id": result["thread_id"], "request_count": len(trial.requests), "compactions": trial.compactions, "derived": trial.derived, "final": result["final"]}
            return result, trial

        try:
            nonce = "CONTINUITY_" + uuid.uuid4().hex
            memory = {"kind": "decision", "title": "Acuerdo de persistencia citrino", "text": "Decidimos usar SQLite WAL para persistencia citrino; código acordado " + nonce + "."}
            a, seed = session("a", "save", "Guarda la decisión sintética de persistencia citrino.", memory=memory)
            require(seed.saved and seed.saved["source"]["session_id"] == a["thread_id"], "A provenance differs from real thread")
            b, recall = session("b", "compact", "Recuerda el acuerdo de persistencia citrino.", compact=True)
            require(a["thread_id"] != b["thread_id"] and nonce in b["final"], "Fresh B failed to recover A")
            require(recall.compactions == 1 and all(row["value"] == nonce for row in recall.derived), "Compaction continuity not source-derived")
            replacement_nonce = "CONTINUITY_" + uuid.uuid4().hex
            updated = {**memory, "text": memory["text"].replace(nonce, replacement_nonce)}
            revised = call("update", seed.saved["id"], input_data=updated)["memory"]
            c, resumed = session("c-resume", "recall", "Continúa con el acuerdo actual de persistencia citrino.", resume=b["thread_id"])
            require(c["thread_id"] == b["thread_id"] and replacement_nonce in c["final"] and nonce not in c["final"], "Reopened B ignored current revision")
            require(all(revised["id"] in row["ids"] for row in resumed.derived), "Resume used only historical context")
            d, fresh = session("d-new-revision", "recall", "Recuerda persistencia citrino.")
            require(replacement_nonce in d["final"] and nonce not in json.dumps(fresh.requests), "Fresh B received an obsolete memory body")
            e, _ = session("e-codemode", "codemode", "Recuerda persistencia citrino.", tools="codemode")
            require(replacement_nonce in e["final"], "CodeMode did not recover the current revision")
            session("f-weak", "empty", "¿Qué desayuno prefirió el capitán?")
            session("g-empty", "empty", "Recuerda persistencia citrino.", cwd=other)
            session("h-same-name", "empty", "Recuerda persistencia citrino.", cwd=same_name)
            policy["context"]["enabled"] = False
            (project / ".codex/memory.json").write_text(json.dumps(policy), encoding="utf-8")
            session("i-disabled", "empty", "Recuerda persistencia citrino.")
            policy["context"]["enabled"] = True
            (project / ".codex/memory.json").write_text(json.dumps(policy), encoding="utf-8")
            call("save", input_data={"kind": "solution", "title": "Pruebas mostaza", "text": "Solucionamos las pruebas mostaza: MOSTAZA."})
            contract = hook_contract(binary, db, project, env)
            call("forget", revised["id"])
            session("j-forgotten", "empty", "Recuerda persistencia citrino.")
            pending = {"kind": "pending", "title": "Validar copia aislada", "text": "Probar el perfil " + uuid.uuid4().hex,
                       "files": ["tests/copia.py"], "concepts": ["respaldo"], "source": {"evidence": "El usuario pidió validar la copia."}}
            k, checkpoint = session("k-checkpoint", "save", "$memory-checkpoint Guarda el progreso para continuar mañana. Queda validar la copia aislada. " + pending["text"], memory=pending)
            guide = (hook_path.parent.parent / "skills/memory-checkpoint/SKILL.md").read_text(encoding="utf-8").strip()
            require(any(guide in part.get("text", "").replace("\r\n", "\n") for row in checkpoint.requests[0]["input"]
                        if row.get("role") == "developer" for part in row.get("content", [])), "Short invocation did not deliver the packaged skill")
            require(checkpoint.saved["source"]["session_id"] == k["thread_id"] and
                    checkpoint.saved["source"]["evidence"] == pending["source"]["evidence"], "Checkpoint lost provenance")
            for i in range(6):
                call("save", input_data={"kind": "finding", "title": f"Hallazgo {i}", "text": "Otro tema."})
            resumed, continuation = session("l-continue", "continue", "¿Dónde lo dejamos?")
            require(resumed["thread_id"] != k["thread_id"] and pending["text"] not in json.dumps(continuation.requests[0]) and
                    resumed["final"] == pending["text"], "Continuation was not recovered from the new session's index")
            from memory_codebase_autocontext import verify_codebase_autocontext
            codebase = verify_codebase_autocontext(binary, db, project, env, session, hook_path, call)
            return {"suite": "memory_context_native_e2e", "passed": True, "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "model": model,
                    "codex_version": cli_version, "codex_sha256": sha256(codex_path().read_bytes()).hexdigest(),
                    "provider": "scripted_local_responses_no_model", "lite": True, "sessions": reports, "hook_contract": contract, "codebase_autocontext": codebase,
                    "limitations": ["Responses are scripted; no semantic model quality/billing is measured.", "Native resumed history can retain old context; current-envelope revision/new nonce proves fresh reinjection.", "Compaction is native; its summary backend and usage counters are synthetic."]}
        finally:
            server.shutdown()
            clean = worker_state(call("worker", "stop"))
            require(not clean["running"] and not clean["lock_held"], "Context worker did not stop")
            (base / "cleanup.json").write_text(json.dumps(clean, indent=2), encoding="utf-8")
            for name, trial in trials.items():
                (base / (name + "-requests.json")).write_text(json.dumps(trial.requests, ensure_ascii=False, indent=2), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", required=True, type=Path)
    args = parser.parse_args()
    args.artifacts.mkdir(parents=True, exist_ok=False)
    report = verify(args.binary.resolve(strict=True), args.artifacts.resolve())
    (args.artifacts / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
