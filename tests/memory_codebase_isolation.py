"""Phase 6 CLI/MCP/hook isolation on synthetic disposable Git trees; no model.

The positive purge gate requires an isolated Windows process inventory. A guard
refusal is recorded separately and exits unsuccessfully, preserving its queue.
"""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import time
import uuid

from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, McpClient, decode_result, initialize_project, require
from memory_lifecycle_e2e import metadata
from memory_worker import worker_state

BLOCK = re.compile(r"<cdx-mem-context>\s*(.*?)\s*</cdx-mem-context>", re.S)
POLICY = {"capture": {"enabled": True}, "context": {"enabled": True}, "observer": {"enabled": False}}


def verify(binary, base):
    env = safe_mock_environment(base, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    db = base / "memory.sqlite3"
    env["CDX_MEM_DB"] = str(db)
    projects = {name: base / name / "same repository" for name in ("alpha", "beta")}
    commands, evidence, checks = [], {}, []
    report = {"suite": "memory_codebase_isolation", "passed": False, "state": "running",
              "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "real_model_inferences": 0,
              "auth_copied": False, "real_profile_touched": False, "checks": checks, "evidence": evidence}

    def git(project, *arguments):
        result = subprocess.run(["git", "-C", str(project), "-c", "user.name=Fixture", "-c",
            "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "-c",
            "core.hooksPath=" + str(base / "no-hooks"), *arguments], env=env, capture_output=True,
            text=True, encoding="utf-8", timeout=30)
        require(result.returncode == 0, result.stderr)
        return result.stdout.strip()

    def cli(project, *arguments, data=None, success=True):
        result = subprocess.run([str(binary), "--db", str(db), "--project", str(project), *arguments],
            input=json.dumps(data, ensure_ascii=False) if data is not None else None, env=env,
            capture_output=True, text=True, encoding="utf-8", timeout=40)
        commands.append({"project": str(project), "arguments": list(arguments), "exit_code": result.returncode})
        if success:
            require(result.returncode == 0, result.stderr)
            return json.loads(result.stdout)
        return result

    def worker(action):
        value = worker_state(cli(projects["alpha"], "worker", action))
        if action == "stop":
            require(not value["running"] and not value["lock_held"], "Isolation worker did not stop")
        return value

    def index(project):
        worker("stop")
        require(cli(project, "code", "index")["state"] == "ready", "Isolation index did not become ready")

    def counts(project_id):
        with closing(sqlite3.connect(db)) as connection:
            tables = [row[0] for row in connection.execute("SELECT name FROM sqlite_master WHERE type='table'")]
            result = {}
            for table in tables:
                require(table.replace("_", "").isalnum(), "Unexpected fixture table name")
                if "project_id" in {row[1] for row in connection.execute('PRAGMA table_info("' + table + '")')}:
                    result[table] = connection.execute('SELECT COUNT(*) FROM "' + table + '" WHERE project_id=?',
                                                      (project_id,)).fetchone()[0]
            return result

    try:
        for name, project in projects.items():
            project.parent.mkdir()
            initialize_project(project)
            git(project, "symbolic-ref", "HEAD", "refs/heads/main")
            (project / ".codex").mkdir()
            (project / ".codex/memory.json").write_text(json.dumps(POLICY), encoding="utf-8")
            (project / "src").mkdir()
            symbol = {"alpha": "zafiroalpha", "beta": "rubibeta"}[name]
            (project / "src/lib.rs").write_text("pub fn " + symbol + "() {}\n", encoding="utf-8")
            git(project, "add", "--all")
            git(project, "commit", "-m", "synthetic " + name)
            index(project)
        alpha, beta = projects["alpha"], projects["beta"]
        alpha_id = cli(alpha, "status")["status"]["project_id"]
        beta_id = cli(beta, "status")["status"]["project_id"]
        require(alpha_id != beta_id, "Identical basenames and paths share a project ID")
        evidence["project_ids"] = {"alpha": alpha_id, "beta": beta_id}

        with McpClient(binary, db, alpha, require_host_scope=True, env=env) as client:
            def hook(project, session, kind, **fields):
                event = {"hook_event_name": kind, "session_id": session, "cwd": str(project), **fields}
                return decode_result(client.call_result("hook_event", {"event": event},
                                                       metadata=metadata(project, session)))

            def ready(project, session):
                hook(project, session, "SessionStart", source="startup")
                require(worker("start")["running"], "Isolation hook has no running worker")
                project_id = cli(project, "status")["status"]["project_id"]
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    with closing(sqlite3.connect(db, timeout=0.1)) as connection:
                        complete = connection.execute("SELECT EXISTS(SELECT 1 FROM codebase_jobs j JOIN codebase_state s "
                            "ON s.project_id=j.project_id JOIN codebase_context_state c ON c.project_id=s.project_id "
                            "AND c.generation=s.generation WHERE j.project_id=? AND j.phase='ready' "
                            "AND j.requested=0 AND c.truncated=0 AND j.next_scan>?)",
                            (project_id, time.time_ns() // 1000000)).fetchone()[0]
                    if complete:
                        worker("stop")
                        return
                    time.sleep(0.05)
                raise AssertionError("Isolation hook snapshot did not become ready")

            def probe(label, project, query, *, expected=None, forbidden=()):
                actor = "phase6-" + uuid.uuid4().hex
                ready(project, actor)
                native = cli(project, "code", "context", query)
                mcp = decode_result(client.call_result("memory_code", {"action": "context", "query": query},
                                                      metadata=metadata(project, actor)))
                require(native["results"] == mcp["results"], "CLI/MCP isolation results differ")
                output = hook(project, actor, "UserPromptSubmit", turn_id="probe", prompt=query)
                text = output.get("hookSpecificOutput", {}).get("additionalContext", "")
                hints = [hint for match in BLOCK.finditer(text)
                         for hint in json.loads(match.group(1)).get("code_hints", [])]
                evidence[label] = {"project": str(project), "query": query, "cli": native, "mcp": mcp,
                                   "hook": output, "code_hints": hints}
                for kind, rows in (("cli", native["results"]), ("mcp", mcp["results"]), ("hook", hints)):
                    names = {(row.get("name") or row.get("symbol") or "").rsplit("::", 1)[-1] for row in rows}
                    require(not names.intersection(forbidden), label + " leaked a forbidden symbol through " + kind)
                    if expected:
                        require(expected in names, label + " lacks its positive control through " + kind)
                hook(project, actor, "SessionEnd", reason="other")

            probe("alpha_same_path", alpha, "zafiroalpha", expected="zafiroalpha", forbidden={"rubibeta"})
            probe("beta_same_path", beta, "rubibeta", expected="rubibeta", forbidden={"zafiroalpha"})
            probe("alpha_foreign_query", alpha, "rubibeta", forbidden={"rubibeta"})
            probe("beta_foreign_query", beta, "zafiroalpha", forbidden={"zafiroalpha"})
            checks.append("same_basename_and_relative_paths_isolated_cli_mcp_hooks")

            worktree = base / "worktree"
            git(alpha, "worktree", "add", "-b", "phase6/worktree", str(worktree))
            (worktree / "src/lib.rs").write_text("pub fn jadeworktree() {}\n", encoding="utf-8")
            index(worktree)
            probe("worktree", worktree, "jadeworktree", expected="jadeworktree", forbidden={"zafiroalpha", "rubibeta"})
            probe("main_without_worktree", alpha, "jadeworktree", forbidden={"jadeworktree"})
            checks.append("worktree_isolated_cli_mcp_hooks")

            worker("stop")
            old_actor = "phase6-old-branch-" + uuid.uuid4().hex
            hook(alpha, old_actor, "SessionStart", source="startup")
            worker("stop")
            with closing(sqlite3.connect(db)) as connection:
                require(connection.execute("SELECT COUNT(*) FROM codebase_jobs WHERE project_id=? AND requested=1",
                    (alpha_id,)).fetchone()[0] == 1, "Old-branch control has no pending code job")
            git(alpha, "switch", "-c", "phase6/branch")
            (alpha / "src/lib.rs").write_text("pub fn ambarbranch() {}\n", encoding="utf-8")
            stale = decode_result(client.call_result("memory_code", {"action": "context", "query": "zafiroalpha"},
                                                    metadata=metadata(alpha, old_actor)))
            require(stale["results"] == [], "Persistent MCP served the previous branch before rebuilding")
            index(alpha)
            probe("branch", alpha, "ambarbranch", expected="ambarbranch", forbidden={"zafiroalpha", "rubibeta"})
            probe("old_branch_query", alpha, "zafiroalpha", forbidden={"zafiroalpha"})
            checks.append("branch_change_and_old_job_isolated_cli_mcp_hooks")

            config = alpha / ".codex/memory.json"
            policy = {**POLICY, "capture": {"enabled": True, "exclude_paths": ["src/"]}}
            config.write_text(json.dumps(policy), encoding="utf-8")
            immediate = cli(alpha, "code", "context", "ambarbranch")
            require(immediate["results"] == [], "Changed policy served the previously indexed source")
            index(alpha)
            probe("excluded", alpha, "ambarbranch", forbidden={"ambarbranch", "zafiroalpha", "rubibeta"})
            checks.append("changed_exclusion_policy_cli_mcp_hooks")
            config.write_text(json.dumps(POLICY), encoding="utf-8")

            outside = base / "external"
            outside.mkdir()
            (outside / "private.rs").write_text("pub fn externalforbidden() {}\n", encoding="utf-8")
            junction = alpha / "external-link"
            if os.name == "nt":
                linked = subprocess.run(["cmd.exe", "/c", "mklink", "/J", str(junction), str(outside)], env=env,
                                        capture_output=True, text=True, timeout=10)
                require(linked.returncode == 0, "External junction fixture failed")
            else:
                junction.symlink_to(outside, target_is_directory=True)
            index(alpha)
            probe("external_link", alpha, "externalforbidden", forbidden={"externalforbidden", "rubibeta"})
            checks.append("external_link_filtered_cli_mcp_hooks")

            worker("stop")
            purge_actor = "phase6-old-purge-" + uuid.uuid4().hex
            hook(alpha, purge_actor, "SessionStart", source="startup")
            worker("stop")
            before_alpha, before_beta = counts(alpha_id), counts(beta_id)
            with closing(sqlite3.connect(db)) as connection:
                require(connection.execute("SELECT COUNT(*) FROM codebase_jobs WHERE project_id=? AND requested=1",
                    (alpha_id,)).fetchone()[0] == 1, "Purge control lacks an old pending code job")
            purged = cli(alpha, "lifecycle", "purge", "--confirm-project-id", alpha_id, success=False)
            if purged.returncode:
                require("Close unverified legacy memory clients" in purged.stderr,
                        "Purge failed for a reason other than the known compatibility guard")
                require(counts(alpha_id) == before_alpha and counts(beta_id) == before_beta,
                        "Guard-refused purge changed project data or pending work")
                evidence["purge"] = {"executed": False, "refused": True, "stderr": purged.stderr,
                                     "queue_preserved": True, "other_project_preserved": True}
                report.update(state="blocked", blocked_by="global_incompatible_runtime", pending=["positive_purge_with_old_jobs"])
            else:
                require(all(count == 0 for table, count in counts(alpha_id).items()
                            if table not in {"lifecycle_projects", "lifecycle_actors"}), "Purge retained project rows")
                require(counts(beta_id) == before_beta, "Purge removed the same-path neighboring project")
                hook(alpha, purge_actor, "UserPromptSubmit", turn_id="stale", prompt="ambarbranch")
                worker("start")
                worker("stop")
                require(cli(alpha, "code", "status")["state"] == "blocked", "Old work republished purged code")
                require(all(count == 0 for table, count in counts(alpha_id).items()
                            if table not in {"lifecycle_projects", "lifecycle_actors"}), "Old work resurrected purged rows")
                evidence["purge"] = {"executed": True, "result": json.loads(purged.stdout),
                                     "old_job_removed": True, "old_actor_rejected": True, "other_project_preserved": True}
                checks.append("positive_purge_removes_old_jobs_and_preserves_neighbor")
                report.update(passed=True, state="passed")
            report["independent_checks_passed"] = True
    except BaseException as error:
        report.update(state="failed", failure={"type": type(error).__name__, "message": str(error)})
        raise
    finally:
        if db.exists():
            try:
                worker("stop")
                report["cleanup_passed"] = True
            except Exception as error:
                report.update(passed=False, state="failed", cleanup_passed=False, cleanup_error=str(error))
        report["commands"] = commands
        (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path, required=True)
    args = parser.parse_args()
    args.artifacts.mkdir(parents=True, exist_ok=False)
    report = verify(args.binary.resolve(strict=True), args.artifacts.resolve())
    print(json.dumps({key: report.get(key) for key in ("passed", "state", "independent_checks_passed", "checks", "pending")}))
    require(report["passed"], "Positive isolation acceptance remains incomplete; inspect result.json")


if __name__ == "__main__":
    main()
