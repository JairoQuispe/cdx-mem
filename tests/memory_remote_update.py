"""Run the Windows updater offline with a real package and disposable Codex home."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile, ZIP_DEFLATED

from memory_e2e import safe_mock_environment
from memory_protocol import ROOT


# Replace external boundaries in a temporary script only. Production always uses GitHub.
FIXTURE = r"""
function Get-ReleaseBytes($Uri, $Limit) {
    Add-Content requests.txt $Uri
    if ($Uri -eq 'https://api.github.com/repos/JairoQuispe/cdx-mem/releases/latest') {
        return ,([IO.File]::ReadAllBytes((Join-Path $Project 'release.json')))
    }
    return ,([IO.File]::ReadAllBytes((Join-Path $Project 'payload.zip')))
}
function Invoke-Codex($Arguments) {
    switch ($Arguments[1]) {
        'list' { return Get-Content installed.json -Raw }
        'marketplace' { return '{"marketplaces":[]}' }
        'add' {
            $dest = Join-Path $CodexHome "plugins/cache/alias-local/cdx-mem/$($taskCandidate.version)"
            Copy-Item -Recurse -LiteralPath $taskSourcePackage -Destination $dest
            return @{installedPath=$dest;pluginId=$taskPluginId;version=$taskCandidate.version} | ConvertTo-Json
        }
        default { throw 'unexpected_codex_call' }
    }
}
function Invoke-Lifecycle($Runtime,$Arguments) {
    if (Test-Path busy) { throw 'previous_clients_active' }
    if ($Arguments[0] -eq 'prepare-update') { return @{worker_stopped=$true;token='test'} }
    if ($Arguments[0] -eq 'activate' -and $Arguments[2] -eq 'test') { return @{state='active'} }
    throw 'unexpected_lifecycle_call'
}
"""


def check(base):
    env = safe_mock_environment(base, 1)
    home = Path(env["CODEX_HOME"])
    package = ROOT / "plugins/cdx-mem"
    version = json.loads((package / "bin/runtime.json").read_bytes())["version"]
    folder = f"cdx-mem-{version}-windows-x64"
    url = f"https://github.com/JairoQuispe/cdx-mem/releases/download/v{version}/{folder}.zip"
    script = (ROOT / "manage-memory.ps1").read_text(encoding="utf-8")
    marker = "\ntry {\n    $taskOriginalDirectory"
    assert script.count(marker) == 1
    manager = base / "manager.ps1"
    manager.write_text(script.replace(marker, FIXTURE + marker), encoding="utf-8")
    codex = base / "codex.exe"
    codex.touch()
    old = home / "plugins/cache/alias-local/cdx-mem/0.9.9/.codex-plugin/plugin.json"
    old.parent.mkdir(parents=True)
    old.write_text('{"name":"cdx-mem","version":"0.9.9"}')
    payload = base / "payload.zip"
    requests = base / "requests.txt"

    def run(action="UpdateRemote", installed="0.9.9", enabled=True, reason=None, **changes):
        local = dict(pluginId="cdx-mem@alias-local", enabled=enabled, version=installed)
        (base / "installed.json").write_text(json.dumps({"installed": [local]}))
        asset = dict(name=folder + ".zip", state="uploaded", browser_download_url=url,
                     size=payload.stat().st_size, digest="sha256:" + sha256(payload.read_bytes()).hexdigest())
        release = dict(tag_name="v" + version, prerelease=False, draft=False, assets=[asset])
        for key, value in changes.items():
            (asset if key in asset else release)[key] = value
        (base / "release.json").write_text(json.dumps(release))
        requests.write_text("")
        result = subprocess.run(["pwsh", "-NoProfile", "-File", manager, "-Action", action, "-CodexExe", codex,
                                 "-CodexHome", home, "-Project", base, "-Json"], cwd=base, env=env,
                                capture_output=True, timeout=35)
        data = json.loads(result.stdout)
        assert result.returncode == int(reason is not None) and data.get("reason") == reason, data
        assert data["ok"] == (reason is None) and data["action"] == action, data
        return data

    with ZipFile(payload, "w") as archive:
        archive.writestr(folder + "/manage-memory.ps1", b"fixture")
        archive.writestr(folder + "/../escaped", b"bad")
    assert run("CheckUpdate")["updateAvailable"] and len(requests.read_text().splitlines()) == 1
    for current in (version, "1.0.0"):
        assert not run(installed=current)["updated"] and len(requests.read_text().splitlines()) == 1
    run(enabled=False, reason="disabled_plugin_requires_explicit_install")
    assert not requests.read_text()
    run(prerelease=True, reason="invalid_stable_release")
    run(draft=True, reason="invalid_stable_release")
    run(browser_download_url="https://example.invalid/fake.zip", reason="invalid_release_asset")
    run(digest=None, reason="invalid_release_asset")
    run(digest="sha256:" + "0" * 64, reason="release_hash_mismatch")
    run(reason="invalid_release_archive")
    assert not (home / "memory").exists()

    with ZipFile(payload, "w", compression=ZIP_DEFLATED) as archive:
        for path in [ROOT / ".agents/plugins/marketplace.json", ROOT / "manage-memory.ps1", *package.rglob("*")]:
            if path.is_file():
                archive.write(path, folder + "/" + path.relative_to(ROOT).as_posix())
    (base / "busy").touch()
    blocked = run(reason="previous_clients_active")
    assert not blocked["updated"] and (Path(blocked["preparedRoot"]) / "manage-memory.ps1").is_file()
    assert "UpdateRemote" not in blocked["resumeCommand"] and "cdx update '' " in blocked["resumeCommand"]
    assert old.is_file()
    (base / "busy").unlink()
    result = run()
    assert result["updated"] and result["packageVersion"] == version and result["dataPreserved"]
    assert requests.read_text().splitlines()[-1] == url


if __name__ == "__main__":
    with TemporaryDirectory(prefix="cdx update ' ") as temp:
        check(Path(temp))
    print("Remote update checks passed.")
