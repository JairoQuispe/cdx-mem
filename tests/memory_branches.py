"""Git branches through real CLI, MCP and hooks, using disposable projects only."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tempfile

from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, McpClient, initialize_project, require
from memory_retrieval_corpus import additional_context, BLOCK
from memory_worker import json_command


def verify(binary, base, previous_binary=None):
    env = safe_mock_environment(base, 1)
    project, foreign = base / "project", base / "foreign"
    for path in (project, foreign):
        initialize_project(path)

    def git(*args, cwd=project):
        result = subprocess.run(["git", "-C", str(cwd), "-c", "user.name=Fixture",
                                 "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false",
                                 *args], env=env, capture_output=True, text=True, encoding="utf-8", timeout=15)
        require(result.returncode == 0, f"Git fixture failed: {result.stderr}")
        return result.stdout.strip()

    git("symbolic-ref", "HEAD", "refs/heads/main")
    git("commit", "--allow-empty", "-m", "fixture")
    git("branch", "feature/postgresql")
    git("branch", "experiment/redis")
    git("pack-refs", "--all")
    db = base / "memory.sqlite3"

    def cli(*args, data=None, cwd=project, executable=binary):
        return json_command(executable, db, cwd, *args, input_data=data, env=env)

    def hook(session, event, **extra):
        result = cli("hook", data={"cwd": str(project), "session_id": session,
                     "hook_event_name": event, **extra})
        text = additional_context(result)
        return [m for block in BLOCK.finditer(text) for m in json.loads(block.group(1))["memories"]]

    def ids(rows):
        return {row["id"] for row in rows}

    config = project / ".codex/memory.json"
    config.parent.mkdir()
    config.write_text(json.dumps({"observer": {"enabled": False}}), encoding="utf-8")
    legacy = None
    if previous_binary:
        legacy = cli("save", data={"title": "Legacy global fact", "text": "Keep previous memory."}, executable=previous_binary)["memory"]
    cli("worker", "stop")
    try:
        with McpClient(binary, db, project, env=env) as client:
            call = client.call
            require(call("memory_branches", {"action": "status"})["current"] == "main", "Main detection failed")
            if legacy:
                migrated = call("memory_get", {"id": legacy["id"]})["memory"]
                require(migrated["id"] == legacy["id"] and migrated["branch"] is None, "Migration changed IDs or legacy scope")
            shared = call("memory_save", {"scope": "project", "title": "Global convention", "text": "Follow project conventions.", "concepts": ["storage"]})["memory"]
            original = {"kind": "decision", "title": "Storage choice", "text": "The application uses SQLite.", "files": ["src/storage.rs"], "concepts": ["storage"], "idempotency_key": "storage-choice"}
            main = call("memory_save", original)["memory"]
            require(main["branch"] == "main" and not main["archived"] and shared["branch"] is None, "Write scope is incorrect")
            require(call("memory_save", original)["memory"]["id"] == main["id"], "Branch save is not idempotent")
            hook("live-branch", "SessionStart", source="startup")
            require(main["id"] in ids(hook("live-branch", "UserPromptSubmit", turn_id="t1", prompt="Storage choice")), "Main detail missing")

            git("switch", "feature/postgresql")
            require(call("memory_branches", {"action": "status"})["current"] == "feature/postgresql", "Live MCP did not follow switch")
            require(client.call_result("memory_get", {"id": main["id"]}).get("isError"), "Direct get leaked main")
            require(client.call_result("memory_get", {"ids": [shared["id"], main["id"]]}).get("isError"), "Batch get returned cross-branch details")
            require(client.call_result("memory_update", {"id": main["id"], "title": "Wrong branch", "text": "Must fail."}).get("isError"), "Update modified another branch")
            pg = call("memory_save", {**original, "text": "We are migrating to PostgreSQL."})["memory"]
            require(pg["id"] != main["id"], "Idempotency key collided across branches")
            require(ids(call("memory_search", {"query": "Storage"})["memories"]) == {pg["id"]}, "FTS mixed branches")
            connected = call("memory_related", {"concept": "storage"})["memories"]
            require(ids(connected) == {shared["id"], pg["id"]}, "Graph paths mixed branches")
            require(main["id"] not in json.dumps(connected), "Graph path exposed a foreign branch ID")
            retrieved = cli("retrieve", "Storage choice")["memories"]
            require({m["memory"]["id"] for m in retrieved} == {pg["id"]}, "Automatic ranking mixed branches")
            require(main["id"] not in ids(hook("live-branch", "SessionStart", source="resume")), "Resume re-injected main")
            require(pg["id"] in ids(hook("live-branch", "UserPromptSubmit", turn_id="t1", prompt="Storage choice")), "Prompt dedup survived a branch change")
            hook("live-branch", "PreCompact")
            hook("live-branch", "PostCompact")
            require(pg["id"] in ids(hook("live-branch", "SessionStart", source="compact")), "Compaction lost current branch detail")
            require(client.call_result("memory_save", {"scope": "project", "title": "Invalid shared dependency", "text": "Must fail.", "relations": [{"memory_id": pg["id"], "kind": "depends_on"}]}).get("isError"), "Shared memory accepted a branch dependency")
            pg2 = call("memory_update", {"id": pg["id"], "title": "Storage choice", "text": "PostgreSQL validation completed.", "files": ["src/storage.rs"], "concepts": ["storage"]})["memory"]
            require(pg2["branch"] == "feature/postgresql" and pg2["replaces"] == pg["id"], "Update lost branch or revision")
            dependent = call("memory_save", {"title": "Release task", "text": "Release follows validation.", "relations": [{"memory_id": pg2["id"], "kind": "depends_on"}]})["memory"]
            timeline = call("memory_timeline", {"since": 0, "limit": 1})
            cursor = timeline["next_cursor"]

            git("switch", "experiment/redis")
            require(client.call_result("memory_timeline", {"cursor": cursor}).get("isError"), "Cursor continued in another branch")
            redis = call("memory_save", {**original, "text": "Redis is an experiment."})["memory"]
            index = hook("redis-chat", "SessionStart", source="startup")
            require(redis["id"] in ids(index) and main["id"] not in ids(index) and pg2["id"] not in ids(index), "Startup mixed branch titles")

            git("switch", "main")
            git("merge", "--no-edit", "feature/postgresql")
            require(client.call_result("memory_branches", {"action": "promote", "id": dependent["id"]}).get("isError"), "Promotion dropped a branch dependency")
            promoted = call("memory_branches", {"action": "promote", "id": pg2["id"]})["memory"]
            require(promoted["branch"] is None and promoted["revision"] == 3 and promoted["replaces"] == pg2["id"], "Promotion lost revision history")
            require(call("memory_branches", {"action": "promote", "id": pg2["id"]})["memory"]["id"] == promoted["id"], "Promotion is not idempotent")
            parent = call("memory_branches", {"action": "promote", "id": dependent["id"]})["memory"]
            require(parent["relations"][0]["memory_id"] == promoted["id"], "Promotion lost the current dependency")
            require(promoted["id"] in ids(call("memory_search", {"query": "Storage"})["memories"]), "Promoted memory is not shared")
            git("branch", "-D", "feature/postgresql")
            history = call("memory_branches", {"action": "history", "branch": "feature/postgresql", "limit": 1})
            require(history["memories"][0]["archived"] and history["next_before_row"], "Deletion did not archive history")
            second = call("memory_branches", {"action": "history", "branch": "feature/postgresql", "before_row": history["next_before_row"]})
            require(pg["id"] in ids(second["memories"]), "History pagination lost original version")
            old = call("memory_branches", {"action": "get", "id": pg["id"]})["memory"]
            require(old["archived"] and old["text"] == pg["text"] and old["state"] == "superseded", "Archive lost content or state")
            git("branch", "-D", "experiment/redis")
            call("memory_branches", {"action": "status"})
            require(call("memory_branches", {"action": "get", "id": redis["id"]})["memory"]["archived"], "Active memory was not archived")
            git("switch", "-c", "experiment/redis")
            require(client.call_result("memory_get", {"id": redis["id"]}).get("isError"), "Recreated branch revived archived memory")
            fresh = call("memory_save", {**original, "text": "Redis is an experiment."})["memory"]
            require(fresh["id"] != redis["id"] and not fresh["archived"], "Recreated branch cannot save identical content")
            require(promoted["id"] in ids(call("memory_search", {"query": "Storage"})["memories"]), "Shared promotion missing in another branch")
            call("memory_forget", {"id": redis["id"]})
            require(client.call_result("memory_branches", {"action": "get", "id": redis["id"]}).get("isError"), "Archive resurrected forgotten memory")
            require(client.call_result("memory_branches", {"action": "history", "branch": "x", "limit": 21}).get("isError"), "History limit ignored")

            git("switch", "--detach", "HEAD")
            detached = call("memory_save", {"title": "Detached observation", "text": "Commit-specific evidence."})["memory"]
            require(detached["branch"].startswith("@{") and call("memory_branches", {"action": "status"})["detached"], "Detached HEAD leaked to shared scope")
            git("switch", "main")
            require(client.call_result("memory_get", {"id": detached["id"]}).get("isError"), "Detached observation leaked into main")

            worktree = base / "linked"
            git("worktree", "add", "-b", "linked-task", str(worktree))
            require(cli("branches", "status", cwd=worktree)["current"] == "linked-task", "Gitfile worktree detection failed")
            require(not cli("search", "Storage", cwd=worktree)["memories"], "Worktree project isolation changed")
            require(not cli("search", "Storage", cwd=foreign)["memories"], "Another project received branch memory")

        return {"passed": True, "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
                "checks": ["auto_branch", "shared_scope", "live_mcp_switch", "fts_graph_get_isolation",
                           "hook_start_resume_compact", "branch_cursor", "branch_idempotency", "explicit_promotion",
                           "archive_history_pagination", "recreated_branch", "forget_archive", "detached_head",
                           "packed_refs", "worktree_isolation", "legacy_migration" if legacy else "new_database"], "model_inference": False}
    finally:
        cli("worker", "stop")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--previous-binary", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="memory-branches-") as tmp:
        report = verify(args.binary.resolve(strict=True), Path(tmp), args.previous_binary.resolve(strict=True) if args.previous_binary else None)
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
