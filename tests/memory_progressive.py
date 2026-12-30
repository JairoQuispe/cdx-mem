"""Memory 0.3 protocol and progressive retrieval through fresh real Codex threads.

The Responses provider is scripted localhost code; no model, authentication or
quota is used. Assertions inspect actual MCP results delivered by Codex.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from http.server import HTTPServer
import json
from pathlib import Path
import sys
import threading
import time
import uuid

from memory_e2e import (LocalResponses, SessionTrial, assert_no_other_tools, codex_path,
                        find_record, json_values, run_session,
                        safe_mock_environment, save_session_evidence)
from memory_package import PLUGIN, installed_package, run
from memory_protocol import (DEFAULT_BINARY, ROOT, McpClient, decode_result,
                             initialize_project, memory_record, require)

PUBLIC = {"memory_save", "memory_search", "memory_timeline", "memory_get",
          "memory_update", "memory_forget", "memory_status", "memory_related", "memory_branches", "memory_code"}
INTERNAL = {"capture_event", "hook_event"}


def disabled_context_override():
    return (f"mcp_servers.context_mode={{command={json.dumps(sys.executable)},"
            'args=["-I","-c","raise SystemExit(1)"],enabled=false}')


def context_absent(tools):
    names = [item["name"].lower() for item in json_values(tools) if isinstance(item, dict) and isinstance(item.get("name"), str)]
    require(not any("context_mode" in name or "context-mode" in name or name.startswith("ctx_") or "__ctx_" in name for name in names),
            "Development Context Mode tools contaminated the fixture catalog")


def records(value):
    for item in json_values(value):
        if isinstance(item, dict) and isinstance(item.get("memories"), list):
            return item["memories"]
    raise AssertionError("No memories envelope reached the provider")


def index_only(hits, private_markers=()):
    require(all("text" not in item and len(item.get("excerpt", "")) <= 321 for item in hits),
            "Index result contains full text or an unbounded excerpt")
    require(not any(marker in json.dumps(hits, ensure_ascii=False) for marker in private_markers),
            "An index disclosed a detail-only marker")


def timeline_index(value):
    for item in json_values(value):
        if isinstance(item, dict) and isinstance(item.get("memories"), list) and ("anchor_id" in item or "next_cursor" in item):
            require(set(item) <= {"memories", "anchor_id", "next_cursor"}, "Timeline disclosed raw events or unexpected payload fields")
            return item["memories"]
    raise AssertionError("No timeline index reached the caller")


def expect_error(client, name, arguments):
    result = client.call_result(name, arguments)
    require(result.get("isError") is True, f"Expected a domain error for {name}")
    require("structuredContent" not in result or "memories" not in result["structuredContent"],
            "An error returned partial memory records")
    return result


def protocol(binary, base):
    base.mkdir()
    project, other = base / "project", base / "other"
    initialize_project(project)
    initialize_project(other)
    db = base / "memory.sqlite3"
    client = McpClient(binary, db, project)
    try:
        require("error" in client.request_reply("tools/list"), "Tools were available before initialize")
        initialization = {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "progressive-protocol", "version": "1"}}
        require(client.request("initialize", initialization).get("capabilities", {}).get("tools") == {}, "Initialization did not advertise tools")
        require("error" in client.request_reply("tools/list"), "Tools were available before notifications/initialized")
        client.process.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
        client.process.stdin.flush()
        require("error" in client.request_reply("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                     "clientInfo": {"name": "duplicate", "version": "1"}}), "Duplicate initialization succeeded")
        tools = client.request("tools/list")["tools"]
        public = {t["name"] for t in tools if t.get("_meta", {}).get("ui", {}).get("visibility") != ["app"]}
        require(public == PUBLIC, f"Unexpected public tools: {public}")
        require({t["name"] for t in tools} == PUBLIC | INTERNAL, "Internal tools missing or extra tools exposed")
        status = client.call("memory_status")
        require(status["usage"]["available"] is False and all(status["usage"][key] is None for key in ("input_tokens", "output_tokens", "cached_input_tokens")),
                "Unknown provider usage was represented as measured zero")
        require(status["observer"]["enabled"] is False and status["limits"]["tool_payload_bytes"] == 64 * 1024 and
                status["limits"]["response_frame_bytes"] == 256 * 1024 and "capture" in status,
                "Status omitted its observer, limits or scoped capture metadata")
        client.invalid_line("[]", -32600)
        unknown = client.request_reply("tools/call", {"name": "not_a_memory_tool", "arguments": {}})
        require(unknown.get("error", {}).get("code") == -32602, "Unknown tool did not return -32602")
        seed = []
        for number in range(7):
            value = {"kind": "decision" if number % 2 == 0 else "finding", "title": f"Catálogo orden {number}",
                     "text": f"Catálogo observación {number}. " + "Información visible de relleno. " * 25 + f"DETALLE_{number}",
                     "files": ["src/catalog.rs" if number % 2 == 0 else "src/other.rs"],
                     "source": {"event_id": f"seed-{number}"}, "idempotency_key": f"seed-{number}"}
            seed.append(memory_record(client.call("memory_save", value, "protocol-source")))
        decision_hits = records(client.call("memory_search", {"query": "Catálogo", "kind": "decision", "file": "src/./catalog.rs", "limit": 20}))
        require({hit["id"] for hit in decision_hits} == {row["id"] for row in seed if row["kind"] == "decision"}, "Search filters or lexical file normalization failed")
        index_only(decision_hits, [f"DETALLE_{n}" for n in range(7)])
        stamp = seed[0]["created_at"]
        bounded = records(client.call("memory_search", {"query": "Catálogo", "since": stamp, "until": stamp + 1, "limit": 20}))
        require({hit["id"] for hit in bounded} == {row["id"] for row in seed if stamp <= row["created_at"] < stamp + 1},
                "Date bounds are not [since, until) in Unix seconds")
        for arguments in ({"query": "Catálogo", "limit": 0}, {"query": "Catálogo", "limit": 21},
                          {"query": "Catálogo", "unexpected": True}, {"query": "Catálogo", "kind": "unknown"},
                          {"query": "Catálogo", "project": str(other)}):
            expect_error(client, "memory_search", arguments)
        anchor = client.call("memory_timeline", {"anchor_id": seed[3]["id"], "before": 1, "after": 1})
        index_only(timeline_index(anchor), [f"DETALLE_{n}" for n in range(7)])
        require(anchor.get("anchor_id") == seed[3]["id"] and seed[3]["id"] in {h["id"] for h in anchor["memories"]}
                and len(anchor["memories"]) <= 3, "Anchor neighborhood is invalid")
        require([(h["created_at"], h["id"]) for h in anchor["memories"]] == sorted((h["created_at"], h["id"]) for h in anchor["memories"]),
                "Timeline is not ordered by (created_at, id)")
        missing = "mem_" + "f" * 32
        for arguments in ({"id": missing}, {"ids": [seed[0]["id"], missing]}, {"ids": []},
                          {"ids": [seed[0]["id"]] * 2}, {"id": seed[0]["id"], "ids": [seed[0]["id"]]},
                          {"ids": [row["id"] for row in seed[:6]]}):
            expect_error(client, "memory_get", arguments)
        chosen = [seed[2]["id"], seed[0]["id"]]
        detail = client.call("memory_get", {"ids": chosen})
        require([row["id"] for row in detail["memories"]] == chosen, "Batch get did not preserve requested order")
        require(len(json.dumps(detail, ensure_ascii=False).encode()) <= 64 * 1024, "Domain response exceeds 64 KiB")
        for arguments in ({"anchor_id": missing}, {"anchor_id": seed[0]["id"], "before": 10},
                          {"anchor_id": seed[0]["id"], "since": 0}, {"since": 0, "limit": 21},
                          {"cursor": "invalid-cursor"}, {"since": 0, "project_id": "foreign"}):
            expect_error(client, "memory_timeline", arguments)
        page = client.call("memory_timeline", {"since": 0, "until": int(time.time()) + 60, "limit": 2})
        timeline_index(page)
        require(len(page["memories"]) == 2 and page.get("next_cursor"), "Range did not return a bounded continuation")
        cursor = page["next_cursor"]
        with McpClient(binary, db, other) as outside:
            require(records(outside.call("memory_search", {"query": "Catálogo"})) == [], "Cross-project search leaked")
            expect_error(outside, "memory_timeline", {"anchor_id": seed[0]["id"]})
            expect_error(outside, "memory_timeline", {"cursor": cursor})
            expect_error(outside, "memory_get", {"ids": [seed[0]["id"], seed[1]["id"]]})
        expect_error(client, "memory_timeline", {"cursor": cursor, "kind": "constraint"})
        first_ids = {h["id"] for h in page["memories"]}
        unvisited = [row for row in seed if row["id"] not in first_ids]
        replacement = memory_record(client.call("memory_update", {"id": unvisited[0]["id"], "kind": "decision",
                                      "title": "Catálogo corregido", "text": "Nueva versión fuera de la cerca del cursor."}))
        client.call("memory_forget", {"id": unvisited[1]["id"]})
        added = memory_record(client.call("memory_save", {"kind": "finding", "title": "Catálogo nuevo", "text": "Inserción posterior al cursor."}))
        all_hits = page["memories"][:]
        for _ in range(10):
            if not cursor:
                break
            page = client.call("memory_timeline", {"cursor": cursor, "limit": 2})
            timeline_index(page)
            all_hits.extend(page["memories"])
            cursor = page.get("next_cursor")
        require(not cursor, "Timeline continuation did not terminate")
        expected = {row["id"] for row in seed} - {unvisited[0]["id"], unvisited[1]["id"]}
        require({h["id"] for h in all_hits} == expected and len(all_hits) == len(expected), "Cursor lost, duplicated or resurrected records")
        require(not {replacement["id"], added["id"]} & {h["id"] for h in all_hits}, "Cursor fence admitted later insertions")
        require([(h["created_at"], h["id"]) for h in all_hits] == sorted((h["created_at"], h["id"]) for h in all_hits), "Cursor order changed")
        before_active = client.call("memory_status")["status"]["active"]
        maximum = {"kind": "finding", "title": '"' * 300, "text": "\\" * 5800,
                   "files": [f"docs/{n}" + '"' * 145 for n in range(8)], "source": {"evidence": '"' * 100},
                   "idempotency_key": "large-save"}
        large_result = client.call_result("memory_save", maximum)
        require(not large_result.get("isError"), "An admitted maximum mutation returned an error after commit")
        require(client.last_reply_bytes <= 256 * 1024 and len(json.dumps(decode_result(large_result), ensure_ascii=False).encode()) <= 64 * 1024,
                "Maximum mutation exceeded the result or JSON-RPC budget")
        largest = memory_record(decode_result(large_result))
        require(client.call("memory_status")["status"]["active"] == before_active + 1, "Maximum save committed an unexpected number of memories")
        corrected = {**maximum, "id": largest["id"], "text": maximum["text"][:-1] + "Z", "idempotency_key": "large-update"}
        revised = memory_record(client.call("memory_update", corrected))
        require(revised["text"] == corrected["text"] and client.call("memory_status")["status"]["active"] == before_active + 1,
                "Maximum correction failed or left duplicate active versions")
    finally:
        client.__exit__(None, None, None)
    barrier = threading.Barrier(2)
    shared = {"kind": "decision", "title": "Concurrencia", "text": "Decisión única entre dos escritores.",
              "idempotency_key": "concurrent", "source": {"event_id": "concurrent"}}
    def writer(_):
        with McpClient(binary, db, project) as connection:
            barrier.wait(timeout=10)
            return memory_record(connection.call("memory_save", shared, "concurrent-session"))["id"]
    with ThreadPoolExecutor(max_workers=2) as pool:
        simultaneous = list(pool.map(writer, range(2)))
    require(simultaneous[0] == simultaneous[1], "Concurrent idempotent writers created duplicate memories")
    with McpClient(binary, db, project) as reopened:
        require(memory_record(reopened.call("memory_get", {"id": simultaneous[0]}))["text"] == shared["text"], "Reinitialization lost committed state")
        require(len(records(reopened.call("memory_search", {"query": "Concurrencia"}))) == 1, "Concurrent write duplicated the search index")
    with McpClient(binary, db, project, require_host_scope=True) as scoped:
        meta = lambda path: {"threadId": "scope-fixture", "codex/sandbox-state": {"sandboxCwd": path.resolve().as_uri()}}
        def host(name, arguments, path):
            return scoped.call_result(name, arguments, metadata=meta(path))
        require(memory_record(decode_result(host("memory_get", {"id": simultaneous[0]}, project)))["id"] == simultaneous[0], "Host scope A was not used")
        require(host("memory_get", {"id": simultaneous[0]}, other).get("isError"), "Same-connection scope switch leaked A into B")
        require(records(decode_result(host("memory_search", {"query": "Concurrencia"}, other))) == [], "Same-connection search retained prior scope")
        outside = memory_record(decode_result(host("memory_save", {"kind": "finding", "title": "Otro proyecto", "text": "FOREIGN_DETAIL_MUST_NOT_LEAK"}, other)))
        mixed = host("memory_get", {"ids": [simultaneous[0], outside["id"]]}, project)
        require(mixed.get("isError") and "FOREIGN_DETAIL_MUST_NOT_LEAK" not in json.dumps(mixed), "Atomic get disclosed a foreign record")
        for injected in ("project", "project_id", "cwd", "_meta"):
            require(host("memory_get", {"id": simultaneous[0], injected: str(other)}, project).get("isError"), "Tool arguments overrode host scope")
        for metadata in ({}, {"threadId": "bad"}, {"codex/sandbox-state": {"sandboxCwd": "https://invalid.example/"}}):
            require(scoped.call_result("memory_get", {"id": simultaneous[0]}, metadata=metadata).get("isError"), "Absent or invalid host scope was accepted")
        require(not host("memory_get", {"id": simultaneous[0]}, project).get("isError"), "Invalid metadata poisoned later valid calls")
    with McpClient(binary, db, project) as connection:
        old = memory_record(connection.call("memory_save", {"kind": "decision", "title": "Update race", "text": "Original."}))
    update_barrier = threading.Barrier(2)
    def update(number):
        with McpClient(binary, db, project) as connection:
            update_barrier.wait(timeout=10)
            return connection.call_result("memory_update", {"id": old["id"], "kind": "decision", "title": "Update race", "text": f"Replacement {number}."})
    with ThreadPoolExecutor(max_workers=2) as pool:
        updates = list(pool.map(update, range(2)))
    require(sum(not result.get("isError", False) for result in updates) == 1, "Conflicting updates did not have exactly one winner")
    winner = memory_record(decode_result(next(result for result in updates if not result.get("isError", False))))
    forget_barrier = threading.Barrier(2)
    def forget_or_read(number):
        with McpClient(binary, db, project) as connection:
            forget_barrier.wait(timeout=10)
            return connection.call_result("memory_forget", {"id": winner["id"]}) if number == 0 else connection.call_result("memory_get", {"ids": [simultaneous[0], winner["id"]]})
    with ThreadPoolExecutor(max_workers=2) as pool:
        forgotten, reader = list(pool.map(forget_or_read, range(2)))
    require(not forgotten.get("isError"), "Concurrent forget failed")
    if not reader.get("isError"):
        require([row["id"] for row in decode_result(reader)["memories"]] == [simultaneous[0], winner["id"]], "Concurrent reader returned a partial batch")
    with McpClient(binary, db, project) as connection:
        expect_error(connection, "memory_get", {"id": winner["id"]})
        expect_error(connection, "memory_get", {"id": old["id"]})
        require(records(connection.call("memory_search", {"query": "Update race"})) == [], "Forgotten update resurfaced")
    return {"passed": True, "public_tools": sorted(PUBLIC), "concurrent_writer_ids": simultaneous,
            "checks": ["initialization_state", "ten_public_tools", "hidden_capture", "typed_errors", "normalized_file_filter",
                       "unix_second_bounds", "bounded_index", "anchor_timeline", "atomic_ordered_batch_get", "cross_project_denial",
                       "cursor_scope_and_filter_binding", "cursor_insertion_fence", "updates_and_forget_visible", "concurrent_idempotency", "reopen",
                       "same_connection_host_scope_switch", "invalid_metadata_and_argument_denial", "atomic_foreign_id_rejection",
                       "conflicting_updates_one_winner", "concurrent_forget_reader_no_partial_or_resurrection", "large_mutations_no_postcommit_budget_error",
                       "status_unknown_usage_not_zero"]}


class ProgressiveTrial(SessionTrial):
    def __init__(self, name, seeds, artifacts):
        super().__init__(name, seeds[0], "", artifacts)
        self.seeds, self.saved = seeds, []
        self.private_markers = [seed["text"].split("DETAIL_ONLY_")[1] for seed in seeds]
        self.selected_ids = []

    def item(self, request):
        self.requests.append(request)
        number = len(self.requests)
        if number == 1:
            context_absent(request.get("tools", []))
            (self.artifacts / f"tools-{self.name}.json").write_text(json.dumps(request.get("tools", []), ensure_ascii=False, indent=2), encoding="utf-8")
            require(all(name not in json.dumps(request.get("tools", [])) for name in INTERNAL),
                    "App-only tool entered the actual model catalog")
            exposed = set()
            for tool in request.get("tools", []):
                if tool.get("type") == "namespace" and "cdx_mem" in tool.get("name", ""):
                    exposed.update(child["name"] for child in tool.get("tools", []))
                elif tool.get("type") == "function" and tool.get("name", "").split("__")[-1] in PUBLIC:
                    exposed.add(tool["name"].split("__")[-1])
            require(exposed == PUBLIC, "Actual provider catalog does not expose exactly ten public memory tools")
            if self.name != "writer":
                require(not any(marker in json.dumps(request) for marker in self.private_markers), "Fresh reader contains the expected detail before retrieval")
        output = None
        if number > 1:
            outputs = [row["output"] for row in request.get("input", []) if row.get("type") == "function_call_output" and row.get("call_id") == f"memory_{self.name}_{number - 1}"]
            require(len(outputs) == 1, "The actual MCP output did not reach the next provider request")
            output = outputs[0]
            self.delivered.append(output)
            (self.artifacts / f"delivered-{self.name}-{number - 1}.json").write_text(json.dumps(output, ensure_ascii=False, indent=2), encoding="utf-8")
        if self.name in ("empty", "outside"):
            if number == 1:
                return self.call(request, "memory_search", {"query": "Catálogo", "limit": 5}, number)
            require(number == 2 and records(output) == [], "Empty/other-project control returned a memory")
            return self.message("SIN_MEMORIA")
        if self.name == "writer":
            if output is not None:
                self.saved.append(find_record(output))
                require(self.saved[-1]["text"] == self.seeds[number - 2]["text"], "Save changed visible input")
            if number <= len(self.seeds):
                return self.call(request, "memory_save", self.seeds[number - 1], number)
            return self.message("GUARDADAS")
        if number == 1:
            return self.call(request, "memory_search", {"query": "Catálogo", "limit": 5}, number)
        if number == 2:
            hits = records(output)
            index_only(hits, self.private_markers)
            target, = [row for row in hits if row["title"] == "Catálogo política principal"]
            self.saved_id = target["id"]
            return self.call(request, "memory_timeline", {"anchor_id": self.saved_id, "before": 1, "after": 1}, number)
        if number == 3:
            hits = timeline_index(output)
            index_only(hits, self.private_markers)
            neighbor = next(row["id"] for row in hits if row["id"] != self.saved_id)
            self.selected_ids = [self.saved_id, neighbor]
            return self.call(request, "memory_get", {"ids": self.selected_ids}, number)
        require(number == 4, "Unexpected progressive provider request")
        details = records(output)
        require([row["id"] for row in details] == self.selected_ids, "Selective get returned unexpected details")
        require(details[0]["text"] == self.seeds[0]["text"], "Recalled principal decision differs from the writer input")
        self.saved_record = details[0]
        return self.message(details[0]["text"])


class CodeContextTrial(SessionTrial):
    def __init__(self, name, checkpoint, artifacts, expected=None):
        super().__init__(name, checkpoint, "", artifacts)
        self.expected = expected

    def item(self, request):
        self.requests.append(request)
        number = len(self.requests)
        if number == 1:
            tools = request.get("tools", [])
            context_absent(tools)
            require(not any(name in json.dumps(tools) for name in INTERNAL), "A code reader saw an internal receiver")
            (self.artifacts / f"tools-{self.name}.json").write_text(json.dumps(tools, ensure_ascii=False, indent=2), encoding="utf-8")
            if self.name == "code-writer":
                return self.call(request, "memory_save", self.decision, number)
            require("src/queue.rs" not in json.dumps(request), "The code reader already knew the target path")
            return self.call(request, "memory_code", {"action": "context", "query": "¿Dónde se priorizan los pendientes al abrir un chat?"}, number)
        require(number == 2, "Code context required an unexpected provider request")
        outputs = [row["output"] for row in request.get("input", []) if row.get("type") == "function_call_output"
                   and row.get("call_id") == f"memory_{self.name}_1"]
        require(len(outputs) == 1, "The actual code result did not reach the next provider request")
        output = outputs[0]
        self.delivered.append(output)
        (self.artifacts / f"delivered-{self.name}-1.json").write_text(json.dumps(output, ensure_ascii=False, indent=2), encoding="utf-8")
        if self.name == "code-writer":
            self.saved_record = find_record(output)
            require(self.saved_record["files"] == ["src/queue.rs"], "The checkpoint lost its file association")
            return self.message("CHECKPOINT_GUARDADO")
        self.code_result = next((value for value in json_values(output) if isinstance(value, dict)
                                and isinstance(value.get("results"), list) and "analyzed_files" in value), None)
        require(self.code_result is not None and self.code_result["state"] == "ready" and
                self.code_result["analyzed_files"] == 0 and len(self.code_result["results"]) <= 10,
                "Code context did not return a bounded persisted result")
        rows = self.code_result["results"]
        if self.name == "code-empty":
            require(rows == [], "A Spanish task with no supporting identifiers or memory should abstain")
            return self.message("SIN_CONTEXTO")
        require(rows and rows[0]["path"] == "src/queue.rs", "The checkpoint did not bridge the Spanish task to code")
        require(all(row["start_line"] >= 1 and row["end_line"] >= row["start_line"] for row in rows),
                "Code context omitted the ranges needed to read source bodies")
        refs = rows[0].get("memory_refs", [])
        require(any(ref["id"] == self.expected["id"] and ref["revision"] == self.expected["revision"] for ref in refs),
                "The code explanation omitted the current checkpoint reference")
        return self.message(rows[0]["path"])


def mock_sessions(binary, base):
    base.mkdir()
    project, other = base / "project", base / "other-project"
    initialize_project(project)
    initialize_project(other)
    nonce = uuid.uuid4().hex
    seeds = [{"kind": "decision", "title": "Catálogo política principal" if n == 0 else f"Catálogo nota {n}",
              "text": "Catálogo: decisión visible. " + "Contexto secundario para consulta selectiva. " * 30 + f"DETAIL_ONLY_{nonce}_{n}.",
              "idempotency_key": f"progressive-{nonce}-{n}"} for n in range(5)]
    with HTTPServer(("127.0.0.1", 0), LocalResponses) as server:
        env = safe_mock_environment(base, server.server_port)
        cli = codex_path()
        cli_version = run([cli, "--version"], env, project).strip()
        run([cli, "plugin", "marketplace", "add", ROOT], env, project)
        run([cli, "plugin", "add", PLUGIN], env, project)
        installed, packaged_binary = installed_package(Path(env["CODEX_HOME"]))
        require(sha256(binary.read_bytes()).digest() == sha256(packaged_binary.read_bytes()).digest(), "Package executable differs from tested binary")
        threading.Thread(target=server.serve_forever, daemon=True).start()
        sessions, trials = {}, {}
        try:
            for name, cwd, prompt, permitted in (("empty", project, "Consulta el índice del catálogo.", {"memory_search"}),
                                               ("writer", project, "Guarda explícitamente estos recuerdos: " + json.dumps(seeds, ensure_ascii=False), {"memory_save"}),
                                               ("reader", project, "Recupera la política principal del catálogo usando primero índice, después contexto cercano y solo los detalles elegidos.", {"memory_search", "memory_timeline", "memory_get"}),
                                               ("outside", other, "Consulta el índice del catálogo.", {"memory_search"})):
                args = [str(cli), "exec", "--ephemeral", "--json", "--sandbox", "read-only", "--disable", "hooks", "--disable", "code_mode", "--cd", str(cwd), "-c", disabled_context_override()]
                trial = server.trial = ProgressiveTrial(name, seeds, base)
                trials[name] = trial
                try:
                    session = run_session(args, prompt, env, cwd, 90)
                except Exception:
                    if trial.failure:
                        raise trial.failure
                    raise
                assert_no_other_tools(session, permitted)
                save_session_evidence(base, name, session)
                sessions[name] = session
            require(len({session["thread_id"] for session in sessions.values()}) == 4, "A conversation reused another thread")
            require(sessions["empty"]["final"] == sessions["outside"]["final"] == "SIN_MEMORIA", "Empty or outside control failed")
            require(sessions["reader"]["final"] == seeds[0]["text"], "Final answer was not derived from the exact retrieved decision")
            require(trials["reader"].saved_record["source"]["session_id"] == sessions["writer"]["thread_id"], "Provenance differs from the actual writer thread")
            require(len(trials["reader"].requests) == 4, "Progressive reader did not execute exactly search, timeline, get")
            source = project / "src"
            source.mkdir()
            (source / "lib.rs").write_text("mod queue; mod presentation;\n", encoding="utf-8")
            (source / "queue.rs").write_text("pub fn resume_inbox() {}\n", encoding="utf-8")
            (source / "presentation.rs").write_text("pub fn render_inbox() { crate::queue::resume_inbox(); }\n", encoding="utf-8")
            env["CDX_MEM_DB"] = str(base / "code.sqlite3")
            indexed = json.loads(run([binary, "--project", project, "code", "index"], env, project))
            checkpoint = {"kind": "decision", "title": "Prioridad de pendientes al abrir un chat",
                          "text": "Decidimos priorizar los pendientes al abrir un chat mediante la cola de inicio.",
                          "files": ["src/queue.rs"], "idempotency_key": "code-checkpoint"}
            for name in ("code-empty", "code-writer", "code-reader"):
                prompt = ("Guarda este checkpoint explícito: " + json.dumps(checkpoint, ensure_ascii=False)
                          if name == "code-writer" else "¿Dónde se priorizan los pendientes al abrir un chat?")
                args = [str(cli), "exec", "--ephemeral", "--json", "--sandbox", "read-only", "--disable", "hooks",
                        "--disable", "code_mode", "--cd", str(project), "-c", disabled_context_override()]
                expected = trials["code-writer"].saved_record if name == "code-reader" else None
                trials[name] = server.trial = CodeContextTrial(name, checkpoint, base, expected)
                try:
                    session = run_session(args, prompt, env, project, 90)
                except Exception:
                    if trials[name].failure:
                        raise trials[name].failure
                    raise
                assert_no_other_tools(session, {"memory_save"} if name == "code-writer" else {"memory_code"})
                save_session_evidence(base, name, session)
                sessions[name] = session
            require(len({session["thread_id"] for session in sessions.values()}) == 7, "A code conversation reused another thread")
            require(trials["code-writer"].saved_record["source"]["session_id"] == sessions["code-writer"]["thread_id"],
                    "The code checkpoint did not originate in the real writer thread")
            after = json.loads(run([binary, "--project", project, "code", "status"], env, project))
            require(after["generation"] == indexed["generation"], "A code read or checkpoint unexpectedly rebuilt the snapshot")
            cli_context = json.loads(run([binary, "--project", project, "code", "context", "¿Dónde se priorizan los pendientes al abrir un chat?"], env, project))
            require([row["path"] for row in cli_context["results"]] ==
                    [row["path"] for row in trials["code-reader"].code_result["results"]], "CLI and real Codex received differently ordered code paths")
        finally:
            server.shutdown()
    return {"passed": True, "provider": "scripted_local_responses_no_model", "codex_version": cli_version, "installed_root": str(installed),
            "thread_ids": {name: row["thread_id"] for name, row in sessions.items()}, "selected_ids": trials["reader"].selected_ids,
            "checks": ["installed_package_unmodified", "new_reader_thread", "no_answer_in_reader_prompt", "actual_search_timeline_get_outputs",
                       "index_before_detail", "only_selected_details", "exact_final_from_mcp", "real_writer_provenance", "empty_and_other_project_controls",
                       "ten_public_tools_in_real_request", "hidden_capture_not_in_real_request", "fresh_code_threads",
                       "spanish_code_abstention_without_checkpoint", "checkpoint_bridges_code_task", "actual_memory_code_output",
                       "code_file_ranges", "current_memory_refs", "code_checkpoint_writer_provenance", "code_cli_mcp_parity", "no_code_reindex_on_read", "no_quota"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path, required=True)
    args = parser.parse_args()
    args.artifacts.mkdir(parents=True, exist_ok=False)
    base, binary = args.artifacts.resolve(), args.binary.resolve(strict=True)
    report = {"suite": "memory_progressive", "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
              "protocol": protocol(binary, base / "protocol"), "codex": mock_sessions(binary, base / "codex")}
    report["passed"] = True
    (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
