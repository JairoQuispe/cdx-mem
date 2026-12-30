"""Managed Status must reject incomplete runtimes before invoking Codex or the plugin."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


MANAGER = Path(__file__).resolve().parents[1] / "manage-memory.ps1"


def check(home):
    payload = b"inert runtime fixture"
    digest = sha256(payload).hexdigest()
    runtime_id = "1.0.0-" + digest[:16]
    root = home / "memory/cdx-mem"
    package = home / "plugins/cache/alias-local/cdx-mem/1.0.0"
    external = root / "runtimes" / runtime_id / "cdx-mem.exe"
    cached = package / "bin/runtime" / runtime_id / "cdx-mem.exe"
    record = root / "management/install.json"
    manifest = package / ".codex-plugin/plugin.json"
    for file in (external, cached, record, manifest):
        file.parent.mkdir(parents=True)
    codex = home / "codex.exe"
    codex.touch()
    manifest.write_text(json.dumps(dict(name="cdx-mem", version="1.0.0")), encoding="utf-8")
    record.write_text(json.dumps(dict(installed=True, installedPath=str(package), runtimePath=str(external),
                                      runtimeId=runtime_id, sha256=digest)), encoding="utf-8")
    relay_digest = sha256(b"").hexdigest()
    relay = "relay-" + relay_digest[:16] + ".dll"
    (cached.parent / relay).touch()
    (package / "scripts").mkdir()
    (package / "scripts/relay.cs").touch()
    meta = dict(schema_version=2, version="1.0.0", worker_protocol=2, memory_schema=6, context_schema=2,
                sha256=digest, relay_abi=1, relay_sha256=relay_digest, relay_source_sha256=relay_digest, relay_file=relay)
    (package / "bin/runtime.json").write_text(json.dumps(meta), encoding="utf-8")

    def reject(reason):
        result = subprocess.run(["pwsh", "-NoProfile", "-File", MANAGER, "-Action", "Status", "-Json",
                                 "-CodexHome", home, "-Project", home, "-CodexExe", codex, "-DatabasePath", root / "db"],
                                cwd=home, capture_output=True, timeout=15)
        outcome = json.loads(result.stdout)
        assert result.returncode == 1 and not outcome["ok"] and outcome["dataPreserved"], outcome
        assert outcome["error"] == "preflight" and outcome.get("reason") == reason, outcome
        if "_runtime_" in reason:
            assert "Historial de protección" in outcome["message"], outcome
        assert not (root / "db").exists()

    reject("external_runtime_missing")
    cached.write_bytes(payload)
    reject("external_runtime_missing")
    assert not external.exists()
    external.write_bytes(b"changed")
    reject("external_runtime_hash_mismatch")
    external.write_bytes(payload)
    cached.unlink()
    reject("cached_runtime_missing")
    assert not cached.exists()
    cached.write_bytes(b"changed")
    reject("cached_runtime_hash_mismatch")
    cached.write_bytes(payload)
    reject("invalid_powershell_launcher_binding")
    (package / "bin/cdx-mem.ps1").write_text("# incorrect binding", encoding="utf-8")
    reject("invalid_powershell_launcher_binding")
    record.unlink()
    cached.unlink()
    reject("cached_runtime_missing")
    cached.write_bytes(payload)
    binding = f"1.0.0:{digest}:{relay_digest}"
    (package / "bin/cdx-mem.ps1").write_text(f"$taskRuntimeBinding = '{binding}' # RUNTIME_BINDING", encoding="utf-8")
    (package / "bin/cdx-mem.cjs").write_text(f"const RUNTIME_BINDING = '{binding}'; // RUNTIME_BINDING", encoding="utf-8")
    external.unlink()
    reject("external_runtime_missing")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="memory-integrity-") as directory:
        check(Path(directory))
    print("Managed runtime integrity checks passed.")
