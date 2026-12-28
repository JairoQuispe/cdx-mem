"""Private Node staging diagnostic; a hardlink shares the runtime file inode."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil

from memory_e2e import safe_mock_environment
from memory_protocol import McpClient, initialize_project, require
from memory_worker import json_command, worker_state


EXPECTED_SHA = "38963a5390b9a8769b6ad63223953aea4dc52f56751adc612b4b1a062c3cceed"


def verify(package, base):
    base.mkdir(parents=True, exist_ok=False)
    package = package.resolve(strict=True)
    meta = json.loads((package / "bin/runtime.json").read_bytes())
    require(meta["sha256"] == EXPECTED_SHA, "Unexpected frozen candidate")
    runtime_id = meta["version"] + "-" + EXPECTED_SHA[:16]
    original_exe = package / "bin/runtime" / runtime_id / "codex-memory.exe"
    require(sha256(original_exe.read_bytes()).hexdigest() == EXPECTED_SHA, "Frozen executable mismatch")
    cache = base / "private-cache"
    shutil.copytree(package, cache)
    bootstrap = cache / "bin/codex-memory.cjs"
    source = bootstrap.read_text(encoding="utf-8")
    for name, destination in [("bundledExe", "path.join(stage, 'codex-memory.exe')"), ("bundledRelay", "path.join(stage, meta.relay_file)")]:
        previous = f"fs.copyFileSync({name}, {destination}, fs.constants.COPYFILE_EXCL);"
        require(source.count(previous) == 1, "Unexpected staging source")
        source = source.replace(previous, f"fs.linkSync({name}, {destination});")
    bootstrap.write_text(source, encoding="utf-8")
    project = base / "project"
    initialize_project(project)
    profile = base / "profile"
    profile.mkdir()
    env = safe_mock_environment(profile, 1)
    db = profile / "memory.sqlite3"
    env.update(CODEX_MEMORY_DB=str(db), PLUGIN_ROOT=str(cache), CODEX_MEMORY_CAPTURE="1", CODEX_MEMORY_OBSERVER="", CODEX_MEMORY_WORKER_BACKGROUND="")
    bundled = cache / "bin/runtime" / runtime_id
    stopped = worker_state(json_command(bundled / "codex-memory.exe", db, project, "worker", "stop", env=env))
    require(not stopped["running"], "Fixture worker running")
    external = Path(env["CODEX_HOME"]) / "memory/codex-memory/runtimes" / runtime_id
    proof = {"suite": "hardlink_staging_compatibility", "binary_sha256": EXPECTED_SHA,
             "physical_independence": False, "candidate_accepted": False, "benchmark_allowed": False,
             "limitation": "Hardlinks share the inode, mutations and Windows image-file constraints.",
             "scope": "Private package copy and profile only; Node bootstrap staging"}
    client = McpClient(None, db, project, command=[shutil.which("node.exe"), bootstrap, "--db", db, "--project", project, "serve"], env=env)
    with client:
        links = {}
        for name, expected in [("codex-memory.exe", EXPECTED_SHA), (meta["relay_file"], meta["relay_sha256"])]:
            require(sha256((bundled / name).read_bytes()).hexdigest() == expected, "Cache hash mismatch")
            require(sha256((external / name).read_bytes()).hexdigest() == expected, "External hash mismatch")
            require(os.path.samefile(bundled / name, external / name), "Expected hardlink staging")
            links[name] = {"same_file": True, "cache_link_count": (bundled / name).stat().st_nlink, "external_link_count": (external / name).stat().st_nlink}
        proof["hardlink_identity"] = links
        require(client.request("ping") == {}, "Initial MCP ping failed")
        text = "Prueba hardlink: limón 🧪 漢字; persistencia exacta."
        saved = client.call("memory_save", {"kind": "decision", "title": "Prueba hardlink Unicode", "text": text}, session="hardlink-fixture")["memory"]
        proof["mcp_alive_before_cache_retirement"] = client.process.poll() is None
        try:
            (bundled / "codex-memory.exe").unlink()
            (bundled / meta["relay_file"]).unlink()
            retired = base / "private-cache-retired"
            require(cache.resolve().is_relative_to(base.resolve()) and retired.resolve().is_relative_to(base.resolve()), "Cache retirement escaped fixture")
            cache.rename(retired)
            shutil.rmtree(retired)
        except OSError as error:
            proof.update(cache_retirement_passed=False, rejection="private_cache_retirement_failed", windows_error=getattr(error, "winerror", None), error=str(error), tamper_tests="not_run_retirement_failed")
        else:
            require(client.request("ping") == {}, "MCP ping failed after cache deletion")
            memories = client.call("memory_get", {"ids": [saved["id"]]}, session="hardlink-fixture")["memories"]
            require(len(memories) == 1 and memories[0]["text"] == text, "Unicode changed after cache deletion")
            proof["status_after_cache_deletion"] = client.call("memory_status", session="hardlink-fixture")
            for name, expected in [("codex-memory.exe", EXPECTED_SHA), (meta["relay_file"], meta["relay_sha256"])]:
                require(sha256((external / name).read_bytes()).hexdigest() == expected, "Retirement changed external runtime")
            proof.update(cache_retirement_passed=True, ping_unicode_status_after_deletion=True, tamper_tests="pending_before_any_benchmark")
    proof["owned_mcp_closed"] = client.process.poll() is not None
    if not proof.get("cache_retirement_passed"):
        cache_exe = bundled / "codex-memory.exe"
        require(cache_exe.resolve().is_relative_to(base.resolve()), "Cache control escaped fixture")
        if cache_exe.exists():
            proof["cache_readonly_attribute"] = bool(getattr(cache_exe.stat(), "st_file_attributes", 0) & 1)
            try:
                cache_exe.unlink()
                proof["same_cache_alias_unlinked_after_mcp_close"] = True
            except OSError as error:
                proof["after_close_control_error"] = str(error)
        require(sha256((external / "codex-memory.exe").read_bytes()).hexdigest() == EXPECTED_SHA, "Unlinking alias altered runtime")
    status = worker_state(json_command(external / "codex-memory.exe", db, project, "worker", "status", env=env))
    require(not status["running"] and not status.get("lock_held", False), "Fixture left a worker")
    require(sha256(original_exe.read_bytes()).hexdigest() == EXPECTED_SHA, "Frozen package changed")
    proof.update(worker_running=False, frozen_package_unchanged=True, diagnostic_completed=True)
    (base / "result.json").write_text(json.dumps(proof, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return proof


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, required=True)
    parser.add_argument("--artifacts", type=Path, required=True)
    args = parser.parse_args()
    proof = verify(args.package, args.artifacts.resolve())
    print(json.dumps({k: proof[k] for k in ["diagnostic_completed", "cache_retirement_passed", "candidate_accepted", "benchmark_allowed", "owned_mcp_closed"]}))


if __name__ == "__main__":
    main()
