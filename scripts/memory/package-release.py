"""Package the reviewed Windows build and the committed sources for GitHub Releases."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZIP_DEFLATED, ZipFile


ROOT = Path(__file__).resolve().parents[2]
PLUGIN = ROOT / "plugins/cdx-mem"


def package():
    manifest = json.loads((PLUGIN / ".codex-plugin/plugin.json").read_bytes())
    meta = json.loads((PLUGIN / "bin/runtime.json").read_bytes())
    version = manifest["version"]
    name = f"cdx-mem-{version}-windows-x64"
    runtime = f"bin/runtime/{version}-{meta['sha256'][:16]}"
    output = ROOT / "target/packages"
    output.mkdir(parents=True, exist_ok=True)
    archive = output / (name + ".zip")
    checksum = output / (name + ".zip.sha256")
    if archive.exists() or checksum.exists():
        raise FileExistsError(f"Release already packaged: {name}")

    subprocess.run(["git", "diff", "--quiet", "HEAD", "--", "Cargo.toml", "Cargo.lock", "src",
                    "plugins/cdx-mem", ".agents", "build.ps1", "manage-memory.ps1", "scripts/memory",
                    "docs/reference", "LICENSE"], cwd=ROOT, check=True)
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    tracked = subprocess.check_output(["git", "ls-files", "-z", "plugins/cdx-mem"], cwd=ROOT)
    files = {path: ROOT / path for path in tracked.decode().split("\0") if path}
    for path in ("bin/cdx-mem.ps1", "bin/cdx-mem.cjs", "bin/runtime.json", runtime + "/cdx-mem.exe",
                 runtime + "/" + meta["relay_file"], "scripts/manage-memory.ps1", "scripts/relay.cs"):
        files["plugins/cdx-mem/" + path] = PLUGIN / path
    for path in (".agents/plugins/marketplace.json", "manage-memory.ps1", "LICENSE"):
        files[path] = ROOT / path
    files["INSTALAR.md"] = ROOT / "docs/reference/windows-defender.md"
    for kind in ("odoo", "desktop"):
        example = f"codebase.{kind}.config.example.json"
        files["ejemplos/" + example] = ROOT / "docs/reference" / example

    with TemporaryDirectory(dir=output) as work:
        source = Path(work) / f"cdx-mem-{version}-source.zip"
        subprocess.run(["git", "archive", "--format=zip", f"--prefix={source.stem}/", "--output", source, commit],
                       cwd=ROOT, check=True)
        files["fuentes/" + source.name] = source
        hashes = {key: sha256(path.read_bytes()).hexdigest() for key, path in files.items()}
        binary = PLUGIN / runtime / "cdx-mem.exe"
        if (meta["version"] != version or
                hashes[f"plugins/cdx-mem/{runtime}/cdx-mem.exe"] != meta["sha256"] or
                hashes[f"plugins/cdx-mem/{runtime}/{meta['relay_file']}"] != meta["relay_sha256"] or
                hashes["plugins/cdx-mem/scripts/relay.cs"] != meta["relay_source_sha256"] or
                hashes["plugins/cdx-mem/scripts/manage-memory.ps1"] != hashes["manage-memory.ps1"] or
                subprocess.check_output([binary, "--version"], text=True).strip() != f"cdx-mem {version}"):
            raise ValueError("Package and build disagree. Run build.ps1 again.")
        sums = dict(algorithm="SHA-256", version=version, source_base_commit=commit,
                    source_worktree_modified=False, runtime_sha256=meta["sha256"], files=hashes)
        temporary = Path(work) / archive.name
        with ZipFile(temporary, "x", compression=ZIP_DEFLATED, compresslevel=9) as release:
            for relative, path in files.items():
                release.write(path, f"{name}/{relative}")
            release.writestr(name + "/SHA256SUMS.json", json.dumps(sums, indent=2) + "\n")
        with ZipFile(temporary) as release:
            for key, digest in hashes.items():
                if sha256(release.read(f"{name}/{key}")).hexdigest() != digest:
                    raise ValueError(f"Archive content changed: {key}")
        temporary.rename(archive)
    digest = sha256(archive.read_bytes()).hexdigest()
    checksum.write_text(f"{digest}  {archive.name}\n", encoding="ascii", newline="\n")
    print(f"{archive}\n{digest}")


if __name__ == "__main__":
    package()
