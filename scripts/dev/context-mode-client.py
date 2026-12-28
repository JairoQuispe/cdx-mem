"""Exercise the official, isolated Context Mode stdio server; no host config edits."""
import json
import argparse
import os
from pathlib import Path
import queue
import subprocess
import shutil
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
parser = argparse.ArgumentParser()
parser.add_argument("--path", type=Path, default=ROOT / "src" / "memory" / "store.rs")
parser.add_argument("--source", default="phase0-source-store")
parser.add_argument("--query", action="append", default=[])
parser.add_argument("--output", default="context-mode-evidence.json")
parser.add_argument("--node", type=Path)
args = parser.parse_args()
selected_path = args.path if args.path.is_absolute() else ROOT / args.path
source_queries = args.query or ["WAL"]
RUNTIME = ROOT / "target" / "context-mode-runtime"
OUT = ROOT / "target" / "memory-phase0"
OUT.mkdir(parents=True, exist_ok=True)
PORTABLE_NODE = RUNTIME / "node_modules" / "node" / "bin" / "node.exe"
NODE = args.node or (PORTABLE_NODE if PORTABLE_NODE.exists() else Path(shutil.which("node") or "node"))
SERVER = RUNTIME / "node_modules" / "context-mode" / "server.mjs"
env = os.environ.copy()
env["CONTEXT_MODE_DATA_DIR"] = str(RUNTIME / "data")
env["CODEX_HOME"] = str(RUNTIME / "isolated-codex-home")
env["NO_COLOR"] = "1"
p = subprocess.Popen([str(NODE), str(SERVER), "--agent", "codex"], cwd=ROOT,
                     env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.PIPE, text=True, encoding="utf-8")
messages = queue.Queue()
stderr = []
transcript = []

def read_stdout():
    for line in p.stdout:
        try:
            messages.put(json.loads(line))
        except json.JSONDecodeError:
            messages.put({"non_json_stdout": line.rstrip()})

def read_stderr():
    for line in p.stderr:
        stderr.append(line.rstrip())

threading.Thread(target=read_stdout, daemon=True).start()
threading.Thread(target=read_stderr, daemon=True).start()
counter = 0

def send(obj):
    transcript.append({"direction": "client", "message": obj})
    p.stdin.write(json.dumps(obj, ensure_ascii=False) + "\n")
    p.stdin.flush()

def call(method, params):
    global counter
    counter += 1
    wanted = counter
    send({"jsonrpc": "2.0", "id": wanted, "method": method, "params": params})
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        msg = messages.get(timeout=max(0.01, deadline-time.monotonic()))
        transcript.append({"direction": "server", "message": msg})
        if msg.get("id") == wanted and ("result" in msg or "error" in msg):
            if "error" in msg:
                raise RuntimeError(json.dumps(msg["error"]))
            return msg["result"]
        if msg.get("method") == "roots/list" and "id" in msg:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": {"roots": [{"uri": ROOT.as_uri(), "name": ROOT.name}]}})
    raise TimeoutError(method)

try:
    init = call("initialize", {"protocolVersion": "2025-11-25", "capabilities": {"roots": {"listChanged": False}}, "clientInfo": {"name": "cdx-mem-phase0", "version": "0.1.0"}})
    send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    tools = call("tools/list", {})
    (OUT / "context-mode-tools.json").write_text(json.dumps(tools, ensure_ascii=False, indent=2), encoding="utf-8")
    indexed_source = call("tools/call", {"name": "ctx_index", "arguments": {"path": str(selected_path), "source": args.source}})
    searched_source = call("tools/call", {"name": "ctx_search", "arguments": {"queries": source_queries, "scope": "project", "source": args.source}})
    evidence = {"server": init["serverInfo"], "protocol": init["protocolVersion"], "node": subprocess.check_output([str(NODE), "--version"], text=True).strip(), "data_dir": str(RUNTIME / "data"), "indexed_path": str(selected_path), "index_source": indexed_source, "search_source": searched_source, "global_config_changed": False}
    (OUT / args.output).write_text(json.dumps(evidence, ensure_ascii=False, indent=2), encoding="utf-8")
    assert all(not evidence[name].get("isError", False) for name in ("index_source", "search_source")), "Context Mode returned a tool error"
    print(json.dumps(evidence, ensure_ascii=False, indent=2))
finally:
    (OUT / "context-mode-transcript.json").write_text(json.dumps(transcript, ensure_ascii=False, indent=2), encoding="utf-8")
    p.stdin.close()
    try:
        p.wait(timeout=8)
    except subprocess.TimeoutExpired:
        p.terminate()
        p.wait(timeout=5)
    (OUT / "context-mode-stderr.txt").write_text("\n".join(stderr), encoding="utf-8")
