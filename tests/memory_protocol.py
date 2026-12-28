"""Real memory executable, separate MCP processes, no model or user database.

Build first, then run: py -3 tests/memory_protocol.py
"""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
from queue import Empty, Queue
import subprocess
import tempfile
from threading import Thread
import time
import uuid


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BINARY = ROOT / "target/release" / ("cdx-mem.exe" if os.name == "nt" else "cdx-mem")


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def memory_record(data):
    if isinstance(data, dict) and isinstance(data.get("memory"), dict):
        data = data["memory"]
    require(isinstance(data, dict) and isinstance(data.get("id"), str), "Expected a memory record")
    return data


def memory_hits(data):
    if isinstance(data, dict):
        data = data.get("memories")
    require(isinstance(data, list), "Expected a list of search hits")
    return data


def decode_result(result):
    require(not result.get("isError", False), f"MCP tool returned an error: {result}")
    if "structuredContent" in result:
        return result["structuredContent"]
    texts = [item["text"] for item in result.get("content", []) if item.get("type") == "text"]
    require(len(texts) == 1, "Expected one JSON text result")
    return json.loads(texts[0])


class McpClient:
    """Each instance owns a separate stdio process and closes it before returning."""

    def __init__(self, binary, db, project, require_host_scope=False, *, command=None, env=None, cwd=None):
        self.stderr = tempfile.TemporaryFile(mode="w+b")
        if command is None:
            arguments = [str(binary), "--db", str(db)]
            arguments += ["serve", "--require-codex-project"] if require_host_scope else ["--project", str(project), "serve"]
        else:
            arguments = [str(value) for value in command]
        self.process = subprocess.Popen(
            arguments,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.stderr,
            text=True, encoding="utf-8", errors="strict", cwd=cwd or project, env=env,
        )
        self.lines = Queue()
        self.next_id = 0

        def read_lines():
            try:
                for line in self.process.stdout:
                    self.lines.put(line)
            finally:
                self.lines.put(None)

        self.reader = Thread(target=read_lines, daemon=True)
        self.reader.start()

    def request_reply(self, method, params=None):
        self.next_id += 1
        message = {"jsonrpc": "2.0", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = params
        self.process.stdin.write(json.dumps(message, ensure_ascii=False) + "\n")
        self.process.stdin.flush()
        deadline = time.monotonic() + 15
        while True:
            try:
                line = self.lines.get(timeout=max(0.01, deadline - time.monotonic()))
            except Empty as error:
                raise RuntimeError(f"MCP did not answer {method} within 15 seconds") from error
            if line is None:
                self.stderr.seek(0)
                raise RuntimeError(f"MCP closed before replying: {self.stderr.read().decode('utf-8', 'replace')}")
            self.last_reply_bytes = len(line.encode("utf-8"))
            reply = json.loads(line)
            if "id" not in reply:
                continue
            require(reply["id"] == self.next_id, "MCP response ID differs from the request")
            return reply

    def request(self, method, params=None):
        reply = self.request_reply(method, params)
        require("error" not in reply, f"MCP protocol error: {reply.get('error')}")
        return reply["result"]

    def call_result(self, name, arguments=None, session="protocol", metadata=None):
        return self.request("tools/call", {
            "name": name, "arguments": arguments or {}, "_meta": {"threadId": session} if metadata is None else metadata,
        })

    def call(self, name, arguments=None, session="protocol"):
        return decode_result(self.call_result(name, arguments, session))

    def invalid_line(self, line, code):
        self.process.stdin.write(line + "\n")
        self.process.stdin.flush()
        reply = self.lines.get(timeout=15)
        require(reply is not None, "MCP closed after invalid input")
        reply = json.loads(reply)
        require(reply.get("id") is None and reply.get("error", {}).get("code") == code,
                "Invalid input did not produce the expected JSON-RPC error")
        require(self.request("ping") == {}, "MCP did not recover after invalid input")

    def __enter__(self):
        try:
            result = self.request("initialize", {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "memory-protocol-test", "version": "1"},
            })
            require(result.get("capabilities", {}).get("tools") == {}, "MCP tools capability missing")
            self.process.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
            self.process.stdin.flush()
            return self
        except BaseException:
            self.__exit__(Exception, None, None)
            raise

    def __exit__(self, exc_type, exc, traceback):
        if self.process.stdin and not self.process.stdin.closed:
            self.process.stdin.close()
        try:
            return_code = self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=5)
            if exc_type is None:
                raise RuntimeError("MCP server did not stop after stdin closed")
        else:
            if exc_type is None:
                require(return_code == 0, f"MCP process exited with code {return_code}")
        finally:
            self.reader.join(timeout=2)
            self.process.stdout.close()
            self.stderr.close()


def fixture_decision():
    nonce = uuid.uuid4().hex
    return {
        "kind": "decision", "title": "Política de respaldo del catálogo",
        "text": f"Decidimos conservar el respaldo del catálogo durante 17 días. Comprobante {nonce}.",
        "files": ["src/catalog.rs"], "idempotency_key": f"protocol-{nonce}",
        "source": {
            "session_id": "forged-session", "event_id": f"decision-{nonce}",
            "agent_id": "fixture-agent", "evidence": "Decisión explícita del usuario en la prueba aislada.",
        },
    }


def initialize_project(path):
    path.mkdir()
    result = subprocess.run(["git", "init", "--quiet", str(path)], capture_output=True,
                            text=True, encoding="utf-8", errors="replace", check=False)
    require(result.returncode == 0, "Could not initialize an isolated Git project fixture")


def verify(binary, directory):
    project_a, project_b = directory / "project-a", directory / "project-b"
    initialize_project(project_a)
    initialize_project(project_b)
    db = directory / "memory.sqlite3"
    decision = fixture_decision()
    sessions = []
    with McpClient(binary, db, project_a) as client:
        sessions.append(client.process.pid)
        tools = client.request("tools/list")["tools"]
        names = {tool["name"] for tool in tools}
        require({"memory_save", "memory_search", "memory_get", "memory_update", "memory_forget", "memory_status"} <= names,
                "The public memory tool set is incomplete")
        for tool in tools:
            properties = tool.get("inputSchema", {}).get("properties", {})
            require("project" not in properties and "project_id" not in properties,
                    "Public tool arguments must not select another project")
        client.invalid_line("{", -32700)
        client.invalid_line("x" * (1024 * 1024 + 1), -32600)
        saved = memory_record(client.call("memory_save", decision, "fixture-session-a"))
        same = memory_record(client.call("memory_save", decision, "fixture-session-a"))
        require(saved["id"] == same["id"], "A repeated source created another memory")
        require(saved["text"] == decision["text"], "Saving changed the decision content")
        require(saved["source"]["session_id"] == "fixture-session-a" and
                saved["source"]["session_id"] != decision["source"]["session_id"],
                "Caller-supplied provenance overrode the host session metadata")
        rejected = client.call_result("memory_get", {"id": saved["id"], "project": str(project_b)})
        require(rejected.get("isError", False), "Unexpected project argument was accepted")
    require(db.exists(), "Saving did not create a persistent database")
    with McpClient(binary, db, project_a) as client:
        sessions.append(client.process.pid)
        hits = memory_hits(client.call("memory_search", {"query": "respaldo catálogo", "limit": 5}, "fixture-session-b"))
        require(any(hit["id"] == saved["id"] for hit in hits), "A new process did not find the prior decision")
        recalled = memory_record(client.call("memory_get", {"id": saved["id"]}, "fixture-session-b"))
        require(recalled["text"] == decision["text"], "A new process did not recover the exact prior decision")
        require(recalled["source"]["session_id"] == "fixture-session-a", "Provenance was not preserved")
    with McpClient(binary, db, project_b) as client:
        require(memory_hits(client.call("memory_search", {"query": "respaldo catálogo"})) == [],
                "Search leaked a memory from another project")
        result = client.call_result("memory_get", {"id": saved["id"]})
        require(result.get("isError", False), "A known ID bypassed project scope")
    with McpClient(binary, db, project_a) as client:
        corrected = {**decision, "text": "Decidimos conservar el respaldo del catálogo durante 23 días.",
                     "idempotency_key": "correction-" + uuid.uuid4().hex, "id": saved["id"]}
        updated = memory_record(client.call("memory_update", corrected))
        require(updated["text"] == corrected["text"] and updated["id"] != saved["id"],
                "A correction did not produce the new memory version")
        hits = memory_hits(client.call("memory_search", {"query": "respaldo catálogo"}))
        require(any(hit["id"] == updated["id"] for hit in hits) and all(hit["id"] != saved["id"] for hit in hits),
                "Search still exposes the superseded version")
        client.call("memory_forget", {"id": updated["id"]})
    with McpClient(binary, db, project_a) as client:
        require(memory_hits(client.call("memory_search", {"query": "respaldo catálogo"})) == [],
                "A forgotten memory resurfaced after another restart")
        replay = client.call_result("memory_save", decision)
        if not replay.get("isError", False):
            memory_record(decode_result(replay))
        require(memory_hits(client.call("memory_search", {"query": "respaldo catálogo"})) == [],
                "Replaying an old event revived a forgotten or superseded memory")
    return {
        "suite": "memory_protocol", "provider": "none", "passed": True,
        "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
        "writer_pid": sessions[0], "reader_pid": sessions[1], "memory_id": saved["id"],
        "decision_sha256": sha256(decision["text"].encode()).hexdigest(),
        "checks": ["save", "deduplicate", "close_all_writer_processes", "new_process_search_get",
                   "provenance", "project_isolation", "update", "forget", "no_resurrection",
                   "malformed_json", "oversized_frame", "unexpected_project_argument",
                   "host_session_overrides_forged_source"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="memory-protocol-") as temporary:
        report = verify(binary, Path(temporary))
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
