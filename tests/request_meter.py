"""Sonda MCP efímera para una invocación de codex exec. Sólo para pruebas.

Cada intento se mide entre sus hooks, sin distinguir las recuperaciones HTTP/WS
internas del transporte. Los identificadores de Codex se usan sólo en memoria.
"""

from collections import Counter
import json
from pathlib import Path
import sys
from time import perf_counter_ns


SERVER = "local_request_meter"
LOG = "request-meter.jsonl"
KINDS = ("sampling", "foreground_compaction", "background_compaction")
TOKENS = ("input_tokens", "cached_input_tokens", "cache_write_input_tokens",
          "output_tokens", "reasoning_output_tokens", "total_tokens")


def flags(results_dir):
    """Configurar exclusivamente el proceso de prueba. El llamador verifica la confianza."""
    directory = Path(results_dir).resolve()
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / LOG
    path.touch(exist_ok=False)
    args = ["-I", "-B", "-u", str(Path(__file__).resolve()), "--serve", str(path)]
    server = (f"mcp_servers.{SERVER}={{command={json.dumps(sys.executable)},"
              f"args={json.dumps(args)},required=true}}")
    options = ["-c", server]
    for event, tool in (("PreModelRequest", "begin"), ("PostModelRequest", "finish")):
        fields = ["kind", "request_id", "attempt_number", "model"]
        if tool == "finish":
            fields.extend(["status", "token_usage"])
        template = ",".join(f'{key}="${{{key}}}"' for key in fields)
        hook = (f'type="mcp_tool",server="{SERVER}",tool="{tool}",'
                f'timeout=5,input={{{template}}}')
        options.extend(["-c", f"hooks.{event}=[{{hooks=[{{{hook}}}]}}]"])
    return options


class Meter:
    def __init__(self):
        self.requests = {}
        self.open = {}
        self.finished = set()

    def record(self, tool, data):
        now = perf_counter_ns()
        kind, number = data["kind"], data["attempt_number"]
        request = data["request_id"]
        if (not isinstance(request, str) or not request or kind not in KINDS
                or type(number) is not int or number < 1):
            raise ValueError()
        key = (request, number)
        row = dict(kind=kind, attempt=number)
        model = data.get("model")
        if isinstance(model, str) and 0 < len(model) <= 120 and all(
                c.isalnum() or c in ".-_" for c in model):
            row["model"] = model
        if tool == "begin":
            if key in self.open or key in self.finished:
                return dict(row, event="duplicate")
            self.open[key] = now
            first = request not in self.requests
            self.requests.setdefault(request, now)
            return dict(row, event="begin", first=first)
        if tool != "finish" or data["status"] not in ("completed", "failed", "cancelled"):
            raise ValueError()
        if key in self.finished:
            return dict(row, event="duplicate")
        start = self.open.pop(key, None)
        self.finished.add(key)
        if start is None:
            return dict(row, event="orphan")
        usage = data.get("token_usage") or {}
        safe = {k: usage[k] for k in TOKENS if type(usage.get(k)) is int and usage[k] >= 0}
        return dict(row, event="finish", status=data["status"], usage=safe,
                    duration_ms=round((now - start) / 1e6, 3),
                    request_ms=round((now - self.requests[request]) / 1e6, 3))


def serve(path):
    meter = Meter()
    with path.open("a", encoding="utf-8") as log:
        for line in sys.stdin.buffer:
            reply = {"jsonrpc": "2.0", "id": None}
            try:
                msg = json.loads(line)
                if "id" not in msg:
                    continue
                reply["id"] = msg["id"]
                method, params = msg["method"], msg.get("params", {})
                if method == "initialize":
                    result = {"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
                              "serverInfo": {"name": SERVER, "version": "1"}}
                elif method == "tools/list":
                    result = {"tools": []}
                elif method == "tools/call":
                    row = meter.record(params["name"], params["arguments"])
                    print(json.dumps(row), file=log, flush=True)
                    result = {"content": []}
                elif method == "ping":
                    result = {}
                else:
                    raise ValueError()
                reply["result"] = result
            except (KeyError, TypeError, ValueError, AttributeError):
                reply["error"] = {"code": -32601, "message": "Unsupported request"}
            print(json.dumps(reply), flush=True)


def report(results_dir):
    """Resumir intentos observados. Una solicitud corresponde a una generación lógica."""
    path = Path(results_dir) / LOG
    rows = [json.loads(line) for line in path.read_bytes().splitlines()]
    begins = [r for r in rows if r["event"] == "begin"]
    ends = [r for r in rows if r["event"] == "finish"]
    status = Counter(r["status"] for r in ends)
    usage = Counter()
    for row in ends:
        usage.update(row["usage"])
    groups = {k: sum(r["first"] for r in begins if r["kind"] == k) for k in KINDS}
    return dict(requests=sum(groups.values()), sampling=groups["sampling"], by_kind=groups,
                attempts=len(begins), retries=sum(r["attempt"] > 1 for r in begins),
                completed=status["completed"], failed=status["failed"], cancelled=status["cancelled"],
                missing_post=len(begins)-len(ends), orphan=sum(r["event"] == "orphan" for r in rows),
                duplicates=sum(r["event"] == "duplicate" for r in rows),
                usage=dict(usage), with_usage=sum(bool(r["usage"]) for r in ends),
                attempt_ms=[r["duration_ms"] for r in ends],
                request_ms=[r["request_ms"] for r in ends if r["status"] == "completed"])


if __name__ == "__main__" and len(sys.argv) == 3 and sys.argv[1] == "--serve":
    serve(Path(sys.argv[2]))
