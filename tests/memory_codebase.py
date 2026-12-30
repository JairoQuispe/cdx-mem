"""Quick CLI acceptance or the externally frozen Phase 6 quality evaluation."""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import zipfile

from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, initialize_project, require


def verify(binary, base):
    env = safe_mock_environment(base, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    commands = []

    def git(project, *args):
        result = subprocess.run(
            ["git", "-C", str(project), "-c", "user.name=Fixture",
             "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false",
             "-c", "core.hooksPath=" + str(base / "no-hooks"), *args],
            env=env, capture_output=True, text=True, encoding="utf-8", timeout=30)
        require(result.returncode == 0, result.stderr)
        return result.stdout.strip()

    db = base / "memory.sqlite3"

    def cli(project, *args, data=None, success=True):
        result = subprocess.run(
            [str(binary), "--db", str(db), "--project", str(project), *args],
            env=env, input=json.dumps(data) if data is not None else None,
            capture_output=True, text=True, encoding="utf-8", timeout=60)
        commands.append({"arguments": list(args), "exit_code": result.returncode})
        if success:
            require(result.returncode == 0, result.stderr)
            return json.loads(result.stdout)
        require(result.returncode != 0, "Invalid request succeeded")
        return result

    def hits(project, query):
        value = cli(project, "code", "context", query)
        require(value["analyzed_files"] == 0, "Query reparsed files")
        return value["results"]

    left, right = base / "left", base / "right"
    for project in (left, right):
        initialize_project(project)
        git(project, "symbolic-ref", "HEAD", "refs/heads/main")
        (project / "src").mkdir()
    (left / "src/lib.rs").write_text(
        'pub fn keep_me(value: &str) -> usize { let password = "BODY_SECRET"; value.len() }\n'
        'pub struct Thing; impl Thing { pub fn work(&self) -> u32 { 9 } }\n'
        '#[test] fn regression() { assert_eq!(1, 1); }\n', encoding="utf-8")
    (right / "src/lib.rs").write_text("pub fn foreign_only() {}\n", encoding="utf-8")
    (left / "src/broken.rs").write_text("fn incomplete( {", encoding="utf-8")
    (left / "src/binary.rs").write_bytes(b"\0\x01fn binary_hidden() {}")
    for folder in ("private", "credentials", "target", "node_modules"):
        (left / folder).mkdir()
        (left / folder / "hidden.rs").write_text("pub fn forbidden_symbol() {}")
    (left / ".env").write_text("PRIVATE_KEY=FIXTURE_ONLY")
    (left / ".codex").mkdir()
    config = left / ".codex/memory.json"
    config.write_text(json.dumps({"capture": {"exclude_paths": ["private/"]}}))
    git(left, "add", "--all")
    git(left, "commit", "-m", "fixture")
    git(right, "add", "--all")
    git(right, "commit", "-m", "fixture")

    # Junctions need no symlink privilege on Windows. Their targets stay outside the project.
    outside = base / "outside"
    outside.mkdir()
    (outside / "leak.rs").write_text("pub fn external_secret() {}")
    git(outside, "init", "--quiet")
    git(outside, "add", "--all")
    git(outside, "commit", "-m", "external")
    git(left, "-c", "protocol.file.allow=always", "submodule", "add",
        str(outside), "nested")
    junction = left / "jump"
    if os.name == "nt":
        link = subprocess.run(["cmd.exe", "/c", "mklink", "/J", str(junction), str(outside)],
                              capture_output=True, text=True, env=env, timeout=15)
        require(link.returncode == 0, "Could not create the junction fixture")
    else:
        junction.symlink_to(outside, target_is_directory=True)

    indexed = cli(left, "code", "index")
    require(indexed["state"] == "ready", "Index was not published")
    found = hits(left, "keep_me")
    require(found and found[0]["path"] == "src/lib.rs", "Exact symbol not found")
    require(found[0]["start_line"] == 1, "Symbol range is incorrect")
    require("BODY_SECRET" not in json.dumps(found), "Function body leaked into signature")
    require(not hits(left, "forbidden_symbol"), "Excluded content was indexed")
    require(not hits(left, "binary_hidden"), "Binary content was indexed")
    require(not hits(left, "external_secret"), "External junction target was indexed")
    require(cli(left, "code", "status")["analyzed_files"] == 0, "Status reparsed files")
    cli(right, "code", "index")
    require(not hits(right, "keep_me"), "Index leaked across projects")
    require(not hits(left, "foreign_only"), "Index leaked from another project")

    with closing(sqlite3.connect(db)) as connection:
        require(connection.execute("PRAGMA user_version").fetchone()[0] == 6,
                "Code index did not use schema 6")
        require(connection.execute(
            "SELECT COUNT(*) FROM codebase_files WHERE diagnostic IS NOT NULL").fetchone()[0] > 0,
            "Malformed Rust did not retain a bounded diagnostic")
        require(connection.execute(
            "SELECT COUNT(*) FROM codebase_files WHERE path LIKE 'nested/%'").fetchone()[0] == 0,
            "Submodule contents entered the parent index")
        for table in ("codebase_symbols", "codebase_files"):
            require("BODY_SECRET" not in str(connection.execute(f"SELECT * FROM {table}").fetchall()),
                    "Raw function content persisted")

    # The next process must reject the old branch even when HEAD stays identical.
    git(left, "switch", "-c", "feature/test")
    require(not hits(left, "keep_me"), "Old branch index was served")
    cli(left, "code", "index")
    git(left, "commit", "--allow-empty", "-m", "new-head")
    require(not hits(left, "keep_me"), "Old commit index was served")
    cli(left, "code", "index")
    config.write_text(json.dumps({"capture": {"exclude_paths": ["src/"]}}))
    require(not hits(left, "keep_me"), "Changed exclusion policy leaked old symbols")
    config.write_text("{invalid")
    cli(left, "code", "context", "keep_me", success=False)
    config.write_text("{}")
    cli(left, "code", "context", "keep_me", "--limit", "0", success=False)
    cli(left, "code", "index")
    git(left, "switch", "--detach", "HEAD")
    require(not hits(left, "keep_me"), "Detached HEAD reused a branch index")
    cli(left, "code", "index")
    require(hits(left, "keep_me"), "Detached HEAD could not be indexed")
    worktree = base / "worktree"
    git(left, "worktree", "add", "-b", "worktree-test", str(worktree))
    require(not hits(worktree, "keep_me"), "A worktree reused another directory's index")
    cli(worktree, "code", "index")
    require(hits(worktree, "keep_me"), "Worktree index was not independently usable")

    # The archive excludes local edits and all reserved evaluation data.
    clean = base / "clean-source"
    initialize_project(clean)
    archive = base / "source.zip"
    subprocess.run(["git", "-C", str(ROOT), "archive", "--format=zip",
                    "--output=" + str(archive), "HEAD"], check=True, env=env)
    with zipfile.ZipFile(archive) as source:
        source.extractall(clean)
    git(clean, "add", "--all")
    git(clean, "commit", "-m", "clean-source")
    cli(clean, "code", "index")
    result = hits(clean, "latest_pending")
    expected = (clean / "src/memory/retrieval.rs").read_text(encoding="utf-8").splitlines()
    definition = next(i + 1 for i, text in enumerate(expected) if "fn latest_pending(" in text)
    require(result and result[0]["path"] == "src/memory/retrieval.rs", "Closure target not first")
    require(result[0]["start_line"] <= definition <= result[0]["end_line"],
            "Closure definition outside returned range")
    return {"passed": True, "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
            "closure": result[0], "query_analyzed_files": 0, "commands": commands,
            "checks": ["persistent_cli", "exact_symbol", "privacy", "incomplete_rust",
                       "schema6", "project_isolation", "branch_and_head", "changed_policy",
                       "invalid_policy", "invalid_limit", "external_junction", "submodule",
                       "detached_head", "worktree_isolation", "clean_source_closure"],
            "model_calls": 0}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--suite", choices=("quick", "quality"), default="quick")
    parser.add_argument("--phase0", type=Path,
                        default=ROOT.parent / "codebase-intelligence-evidence/phase0-0.10.0")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    run = verify
    if args.suite == "quality":
        from memory_codebase_quality import evaluate
        run = lambda candidate, base: evaluate(candidate, base, args.phase0.resolve(strict=True))
    else:
        from memory_codebase_smoke import verify as smoke

        def run(candidate, base):
            result = verify(candidate, base)
            result["phase6_smoke"] = smoke(candidate, base / "phase6-smoke")
            return result
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=False)
        result = run(binary, args.artifacts.resolve())
        (args.artifacts / "result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    else:
        with tempfile.TemporaryDirectory(prefix="memory-codebase-") as temporary:
            result = run(binary, Path(temporary))
    print(json.dumps(result, indent=2))
    if not result["passed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
