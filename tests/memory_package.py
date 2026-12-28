"""Install the real memory plugin in a disposable profile; use only a local mock model."""
import argparse
from hashlib import sha256
from http.server import HTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import tomllib
import uuid

from memory_e2e import (LocalResponses, SessionTrial, assert_no_other_tools, codex_path,
                        run_session, safe_mock_environment, save_session_evidence)
from memory_protocol import ROOT, initialize_project, require

PLUGIN = "cdx-mem@alias-local"
PACKAGE = ROOT / "plugins/cdx-mem"


def run(command, env, project):
    result = subprocess.run([str(item) for item in command], cwd=project, env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True,
                            encoding="utf-8", errors="replace", timeout=60)
    require(result.returncode == 0, f"Command failed: {result.stderr[-4000:]} {result.stdout[-4000:]}")
    return result.stdout


def installed_package(home, *, env=None, project=None):
    cfg = tomllib.loads((home / "config.toml").read_text(encoding="utf-8"))
    require("mcp_servers" not in cfg and "hooks" not in cfg, "Unexpected MCP/hook override")
    require(cfg.get("plugins") == {PLUGIN: {"enabled": True}}, "Unexpected enabled plugins")
    expected = json.loads((PACKAGE / ".codex-plugin/plugin.json").read_bytes())
    manifests = [p for p in (home / "plugins/cache").rglob("plugin.json")
                 if p.parent.name == ".codex-plugin" and json.loads(p.read_bytes()) == expected]
    require(len(manifests) == 1, "Expected exactly one installed memory manifest")
    installed = manifests[0].parent.parent
    manifest = json.loads(manifests[0].read_bytes())
    require(manifest.get("mcpServers") == "./.mcp.json" and manifest.get("skills") == "./skills/", "Wrong manifest")
    for path in ("skills/memory-checkpoint/SKILL.md", "skills/memory-checkpoint/agents/openai.yaml"):
        require((installed / path).read_bytes() == (PACKAGE / path).read_bytes(), "Installed checkpoint skill changed")
    spec = json.loads((installed / ".mcp.json").read_bytes())
    require(spec == json.loads((PACKAGE / ".mcp.json").read_bytes()), "Installed MCP declaration was changed")
    server = spec.get("mcpServers", {}).get("cdx_mem", {})
    require(server.get("cwd") == ".", "MCP must resolve the launcher from the installed package")
    args = server.get("args", [])
    require(args[-2:] == ["serve", "--require-codex-project"], "Launcher must require the Codex host's project metadata")
    metadata_path = installed / "bin/runtime.json"
    if metadata_path.is_file():
        metadata = json.loads(metadata_path.read_bytes())
        require(metadata == json.loads((PACKAGE / "bin/runtime.json").read_bytes()) and metadata["schema_version"] == 2 and
                metadata["version"] == manifest["version"] and metadata["worker_protocol"] == 2 and
                metadata["memory_schema"] == 4 and metadata["context_schema"] == 1 and metadata["relay_abi"] == 1,
                "Installed runtime metadata mismatch")
        require(all(isinstance(metadata.get(key), str) and len(metadata[key]) == 64 and
                    all(c in "0123456789abcdef" for c in metadata[key]) for key in ("relay_sha256", "relay_source_sha256")) and
                metadata["relay_file"] == "relay-" + metadata["relay_sha256"][:16] + ".dll", "Invalid relay identity")
        require(Path(server.get("command", "")).name.lower() == "node.exe" and
                args == [".\\bin\\cdx-mem.cjs", "serve", "--require-codex-project"],
                "MCP must use the reviewed Node bootstrap without an outer shell")
        require((installed / "bin/cdx-mem.cjs").read_bytes() == (PACKAGE / "bin/cdx-mem.cjs").read_bytes(), "Installed MCP bootstrap changed")
        require((installed / "bin/cdx-mem.ps1").read_bytes() == (PACKAGE / "bin/cdx-mem.ps1").read_bytes(), "Installed launcher changed")
        runtime_id = metadata["version"] + "-" + metadata["sha256"][:16]
        payload = installed / "bin/runtime" / runtime_id / "cdx-mem.exe"
        require(payload.is_file() and sha256(payload.read_bytes()).hexdigest() == metadata["sha256"], "Bundled runtime hash mismatch")
        relay = payload.parent / metadata["relay_file"]
        require(relay.is_file() and sha256(relay.read_bytes()).hexdigest() == metadata["relay_sha256"], "Bundled relay hash mismatch")
        require(sha256((installed / "scripts/relay.cs").read_bytes()).hexdigest() == metadata["relay_source_sha256"], "Packaged relay source differs from the build metadata")
        if env is None:
            env = {key: value for key, value in os.environ.items() if key.upper() in
                   {"PATH", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "TEMP", "TMP", "PROGRAMDATA"}}
            env.update(CODEX_HOME=str(home), USERPROFILE=str(home.parent), PLUGIN_DATA="")
        require(Path(env["CODEX_HOME"]).resolve() == home.resolve(), "Runtime staging profile differs from the fixture")
        run([server["command"], args[0], "--version"], env, installed)
        binary = home / "memory/cdx-mem/runtimes" / runtime_id / "cdx-mem.exe"
        require(binary.is_file() and not binary.resolve().is_relative_to(installed.resolve()) and
                sha256(binary.read_bytes()).hexdigest() == metadata["sha256"], "External runtime was not deployed immutably")
        require((binary.parent / metadata["relay_file"]).is_file() and
                sha256((binary.parent / metadata["relay_file"]).read_bytes()).hexdigest() == metadata["relay_sha256"], "External relay was not deployed immutably")
    else:
        require(manifest.get("version") == "0.5.0", "Versioned package is missing its runtime metadata")
        require(server.get("command") == "cmd.exe" and args == ["/d", "/c", ".\\bin\\cdx-mem.exe", "serve", "--require-codex-project"], "Unexpected legacy launcher")
        binary = installed / "bin/cdx-mem.exe"
        require(binary.is_file() and sha256(binary.read_bytes()).digest() == sha256((PACKAGE / "bin/cdx-mem.exe").read_bytes()).digest(), "Installed binary differs from package")
    return installed, binary


def verify(base, codex_exe=None):
    require(os.name == "nt", "The current bundle targets Windows")
    project, other = base / "project", base / "other-project"
    initialize_project(project)
    initialize_project(other)
    cli = Path(codex_exe).resolve(strict=True) if codex_exe is not None else codex_path()
    nonce = uuid.uuid4().hex
    decision = {"kind": "decision", "title": "Política de respaldo del catálogo",
                "text": f"Decidimos conservar el respaldo del catálogo durante 17 días. Comprobante {nonce}.",
                "idempotency_key": f"package-{nonce}",
                "source": {"session_id": "package-source", "event_id": f"decision-{nonce}"}}
    prompt_a = "$cdx-mem:memory-checkpoint Guarda explícitamente esta decisión mediante memory_save: " + json.dumps(decision, ensure_ascii=False)
    prompt_b = "Recupera mediante memory_search y memory_get la política de respaldo del catálogo."
    sessions = {}
    with HTTPServer(("127.0.0.1", 0), LocalResponses) as server:
        env = safe_mock_environment(base, server.server_port)
        require("CDX_MEM_DB" not in env and "PLUGIN_DATA" not in env, "Database discovery was overridden")
        home = Path(env["CODEX_HOME"])
        version = run([cli, "--version"], env, project).strip()
        run([cli, "plugin", "marketplace", "add", ROOT], env, project)
        run([cli, "plugin", "add", PLUGIN], env, project)
        listing = json.loads(run([cli, "plugin", "list", "--json"], env, project))
        (base / "plugin-list.json").write_text(json.dumps(listing, indent=2), encoding="utf-8")
        installed, binary = installed_package(home, env=env, project=project)
        threading.Thread(target=server.serve_forever, daemon=True).start()

        def session(label, name, cwd, prompt, permitted):
            trial = SessionTrial(name, decision, nonce)
            server.trial = trial
            args = [str(cli), "exec", "--ephemeral", "--json", "--sandbox", "read-only",
                    "--disable", "hooks", "--disable", "code_mode", "--cd", str(cwd)]
            require(not any("mcp_servers" in str(arg) for arg in args), "MCP override in invocation")
            try:
                result = run_session(args, prompt, env, cwd, 90)
            except Exception:
                if trial.failure:
                    raise trial.failure
                raise
            assert_no_other_tools(result, permitted)
            save_session_evidence(base, label, result)
            (base / f"provider-{label}.json").write_text(json.dumps(trial.requests, ensure_ascii=False, indent=2), encoding="utf-8")
            sessions[label] = result
            return trial, result

        try:
            empty_trial, empty = session("empty", "empty", project, prompt_b, {"memory_search"})
            require(empty["final"] == "SIN_MEMORIA" and len(empty_trial.requests) == 2, "Empty control failed")
            writer, _ = session("a", "a", project, prompt_a, {"memory_save"})
            require(len(writer.requests) == 2 and writer.saved_id, "Save did not persist")
            skill = (installed / "skills/memory-checkpoint/SKILL.md").read_text(encoding="utf-8").strip()
            def loaded(trial):
                return any(skill in part.get("text", "").replace("\r\n", "\n")
                           for row in trial.requests[0]["input"] for part in row.get("content", []))
            require(loaded(writer) and not loaded(empty_trial), "Native explicit skill invocation failed with hooks disabled")
            reader, recalled = session("b", "b", project, prompt_b, {"memory_search", "memory_get"})
            require(len(reader.requests) == 3 and reader.saved_id == writer.saved_id, "New session did not share memory")
            require(recalled["final"] == decision["text"], "Tool result was not delivered to the model")
            outsider, isolated = session("other-project", "empty", other, prompt_b, {"memory_search"})
            require(isolated["final"] == "SIN_MEMORIA" and len(outsider.requests) == 2, "Package cwd leaked another project")
        finally:
            server.shutdown()
    require(len({s["thread_id"] for s in sessions.values()}) == 4, "A previous thread was reused")
    databases = list(home.rglob("memory.sqlite3"))
    require(len(databases) == 1, f"Expected one database; found {databases}")
    db = databases[0]
    def status(scope):
        return json.loads(run([binary, "--db", db, "--project", scope, "status"], env, scope))["status"]
    current = status(project)
    require(current["active"] == 1, "Saved scope is not the conversation workspace")
    require(status(other)["active"] == 0, "Other project shares the memory")
    require(status(installed)["active"] == 0, "Memory was scoped to the plugin cache")
    require(not (home / "auth.json").exists(), "No-authentication test created auth.json")
    report = {"suite": "memory_installed_package", "passed": True, "provider": "scripted_local_responses_no_model",
              "codex_version": version, "codex_exe": str(cli), "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
              "installed_root": str(installed), "database": str(db), "database_count": len(databases),
              "memory_id": writer.saved_id, "project_id": current["project_id"], "session_count": len(sessions),
              "checks": ["installed_binary_sha256_matches", "unchanged_package_mcp_configuration",
                         "relative_plugin_launcher_started", "host_sandbox_cwd_scopes_workspace", "one_persistent_database",
                         "four_fresh_threads", "explicit_checkpoint_skill", "new_session_recalls_decision", "other_project_isolated",
                         "plugin_cache_not_project", "no_authentication_or_model_quota"]}
    (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--codex-exe", type=Path, help="Native Codex executable; defaults to the existing CLI discovery")
    args = parser.parse_args()
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=False)
        report = verify(args.artifacts.resolve(), args.codex_exe)
    else:
        with tempfile.TemporaryDirectory(prefix="memory-package-") as directory:
            report = verify(Path(directory), args.codex_exe)
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
