"""Hybrid memory through the real Rust CLI and MCP, using disposable data only."""
import argparse
from datetime import datetime, timezone
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import uuid

from memory_protocol import DEFAULT_BINARY, ROOT, McpClient, initialize_project, require


def verify(binary, base):
    a, b = base / "project-a", base / "project-b"
    initialize_project(a)
    initialize_project(b)
    db = base / "memory.sqlite3"
    env = dict(os.environ, CODEX_HOME=str(base / "home"), PLUGIN_DATA="",
               CDX_MEM_CAPTURE="0", CDX_MEM_CONTEXT="0")
    with McpClient(binary, db, b, env=env) as client:
        outside = client.call("memory_save", {"title": "Other tenant", "text": "Synthetic private fact for project B.",
            "files": ["src/auth.rs"], "concepts": ["tls"]})["memory"]
    with McpClient(binary, db, a, env=env) as client:
        tools = client.request("tools/list")["tools"]
        require(any(t["name"] == "memory_related" for t in tools), "Graph tool is missing")
        cert = client.call("memory_save", {"title": "Rotation window", "text": "Renew before expiry.",
            "files": ["certs/server.pem"], "concepts": [" TLS "]})["memory"]
        gateway = client.call("memory_save", {"title": "Gateway rule", "text": "Use the approved login path.",
            "files": ["src/auth.rs"], "concepts": ["authentication"],
            "relations": [{"memory_id": cert["id"], "kind": "depends_on"}]})["memory"]
        peer = client.call("memory_save", {"title": "Fallback policy", "text": "Reject stale sessions.",
            "files": ["./src\\./auth.rs"], "concepts": ["availability"]})["memory"]
        search = client.call("memory_search", {"query": "Gateway"})
        require([m["id"] for m in search["memories"]] == [gateway["id"]], "FTS ranking or lexical membership changed")
        require({m["id"] for m in search["related"]} == {cert["id"], peer["id"]}, "Hybrid search omitted nonlexical context")
        require(all(m["path"] and m["distance"] <= 2 for m in search["related"]), "Related hits lack bounded provenance")
        concept = client.call("memory_related", {"concept": "TLS"})
        require([m["id"] for m in concept["memories"]] == [cert["id"]], "Concept lookup leaked another project")
        paths = client.call("memory_related", {"id": cert["id"], "depth": 2})
        require({m["id"] for m in paths["memories"]} == {gateway["id"], peer["id"]}, "Two-hop traversal failed")
        require(outside["id"] not in json.dumps(search), "Graph leaked a foreign memory")
        before = client.call("memory_status")["status"]
        for arguments in ({"title": "Reject", "text": "No commit", "relations": [{"memory_id": outside["id"], "kind": "depends_on"}]},
                          {"title": "Reject", "text": "No commit", "concepts": ["x"] * 9},
                          {"title": "Reject", "text": "No commit", "concepts": ["token=synthetic-secret"]}):
            require(client.call_result("memory_save", arguments).get("isError"), "Invalid graph write was accepted")
        after = client.call("memory_status")["status"]
        require(before["active"] == after["active"] and before["graph"] == after["graph"], "Rejected graph write left partial data")
        revised = client.call("memory_update", {"id": cert["id"], "title": "Rotation revised", "text": "Renew every fortnight.",
            "files": ["certs/current.pem"], "concepts": ["tls-v2"]})["memory"]
        read = client.call("memory_get", {"id": gateway["id"]})["memory"]
        require(read["relations"][0]["memory_id"] == revised["id"], "Relation did not follow the current revision")
        require(not client.call("memory_related", {"concept": "tls"})["memories"], "Superseded concept remains reachable")
        client.call("memory_forget", {"id": cert["id"]})
        read = client.call("memory_get", {"id": gateway["id"]})["memory"]
        require(not read.get("relations"), "Forgotten dependency remains linked")
        require(not client.call("memory_related", {"concept": "tls-v2"})["memories"], "Forgotten graph content is reachable")
        final = client.call("memory_status")["status"]
    command = [str(binary), "--db", str(db), "--project", str(a), "related", "--file", "src/auth.rs"]
    cli = subprocess.run(command, env=env, capture_output=True, text=True, encoding="utf-8", check=True, timeout=20)
    result = json.loads(cli.stdout)
    require({m["id"] for m in result["memories"]} == {gateway["id"], peer["id"]}, "CLI does not expose the same graph")
    with McpClient(binary, db, b, env=env) as client:
        require(client.call("memory_get", {"id": outside["id"]})["memory"]["text"] == outside["text"], "Project A mutated project B")
    return {"passed": True, "provider": "none_no_inference", "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
            "checks": ["real_mcp_catalog", "fts_preserved", "nonlexical_graph_context", "normalized_files", "concepts",
                       "dependency_paths", "two_hops", "project_isolation", "atomic_rejection", "current_versions",
                       "forgotten_edges_removed", "persistent_cli_graph"], "final_status": final, "example_search": search}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    base = (args.artifacts or ROOT / "target/memory-hybrid" / ("e2e-" + uuid.uuid4().hex)).resolve()
    base.mkdir(parents=True, exist_ok=False)
    report = verify(args.binary.resolve(strict=True), base)
    report["created_at_utc"] = datetime.now(timezone.utc).isoformat()
    (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"passed": True, "checks": report["checks"], "artifacts": str(base)}, ensure_ascii=False))


if __name__ == "__main__":
    main()
