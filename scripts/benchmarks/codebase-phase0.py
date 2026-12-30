"""Freeze the 0.9.0 package and repeat literal development searches on its source commit."""

import argparse
from datetime import datetime, timezone
from hashlib import sha256
import json
import os
from pathlib import Path
import platform
import shutil
import stat
import subprocess
import sys
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[2]
COMMIT = "fe1148bbde580325e35d1c29aafd06bc56f037a4246aa0857b9418cdeaf964bf"
CASES = [
    ("pending-priority", ["*retrieval.rs", "*context.rs"],
     ["latest_pending", "startup_reserves_one_title_for_the_latest_visible_pending",
      'start == "resume"', 'start == "compact"',
      "index_only_delivery_is_not_promoted_to_detail_by_compact_or_resume"]),
    ("sensitive-paths", ["*events.rs", "*context.rs"],
     ["sensitive_target", "sensitive_and_excluded_memory_files_never_enter_index_detail_or_reinjection"]),
    ("project-purge", ["*lifecycle.rs", "*graph.rs", "*graph_tests.rs"],
     ["purge_project", "graph::purge", "pub(in crate::memory) fn purge",
      "project_purge_removes_its_graph_and_preserves_other_projects_shared_labels"]),
]


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def source_bytes(path):
    return path.read_bytes().replace(b"\r\n", b"\n")


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def inventory(root):
    rows = []
    for path in sorted(root.rglob("*")):
        if path.is_symlink() or getattr(path.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError(f"Link or reparse point rejected: {path}")
        if path.is_file():
            rows.append({"path": path.relative_to(root).as_posix(),
                         "bytes": path.stat().st_size, "sha256": digest(path)})
    return rows


def run(args, cwd):
    result = subprocess.run(args, cwd=cwd, capture_output=True, encoding="utf-8", timeout=60)
    if result.returncode:
        raise RuntimeError(f"{args[0]} returned {result.returncode}: {result.stderr}")
    return {"argv": args, "exit_code": result.returncode,
            "stdout": result.stdout, "stderr": result.stderr}


def searches(root):
    results = []
    for case, globs, terms in CASES:
        paths = ["rg", "--files", "--sort", "path"]
        for pattern in globs:
            paths.extend(["--glob", pattern])
        paths.append("src")
        identifiers = ["rg", "--line-number", "--with-filename", "--fixed-strings", "--color", "never", "--sort", "path"]
        for pattern in globs:
            identifiers.extend(["--glob", pattern])
        for term in terms:
            identifiers.extend(["-e", term])
        identifiers.append("src")
        result = {"id": case, "paths": run(paths, root), "identifiers": run(identifiers, root)}
        for term in terms:
            assert term in result["identifiers"]["stdout"], (case, term)
        results.append(result)
    return results


def freeze(output):
    output = output.resolve()
    if output == ROOT or ROOT in output.parents:
        raise ValueError("Evidence must be outside the indexed repository")
    output.mkdir(parents=True, exist_ok=False)
    run(["git", "rev-parse", "--verify", COMMIT + "^{commit}"], ROOT)
    archive = output / "source.zip"
    run(["git", "archive", "--format=zip", "--output=" + str(archive), COMMIT], ROOT)
    source = output / "clean-source"
    with zipfile.ZipFile(archive) as zipped:
        for item in zipped.namelist():
            target = (source / item).resolve()
            assert source in target.parents or target == source, item
        zipped.extractall(source)
    source_files = inventory(source)
    write_json(output / "source-inventory.json", source_files)

    package_source = ROOT / "plugins/cdx-mem"
    package_files = inventory(package_source)
    for row in package_files:
        filename = Path(row["path"]).name.lower()
        if filename in {"auth.json", "config.toml", "credentials.json"} or ".sqlite" in filename:
            raise ValueError("Unexpected private data inside the distributable package")
    package = output / "package-0.9.0"
    shutil.copytree(package_source, package)
    assert inventory(package) == package_files, "Package changed during copy"
    metadata = json.loads((package / "bin/runtime.json").read_text(encoding="utf-8-sig"))
    assert metadata["version"] == "0.9.0"
    assert json.loads((package / ".codex-plugin/plugin.json").read_text(encoding="utf-8"))["version"] == "0.9.0"
    runtimes = package / "bin/runtime"
    runtime = runtimes / (metadata["version"] + "-" + metadata["sha256"][:16])
    executable = runtime / "cdx-mem.exe"
    assert digest(executable) == metadata["sha256"]
    assert digest(runtime / metadata["relay_file"]) == metadata["relay_sha256"]
    assert digest(package / "scripts/relay.cs") == metadata["relay_source_sha256"]
    validation = (source / "docs/testing/memory-branches-0.9.0.md").read_text(encoding="utf-8")
    assert metadata["sha256"] in validation, "Binary identity is absent from the pinned validation report"
    for original in (source / "plugins/cdx-mem").rglob("*"):
        if original.is_file():
            copied = package / original.relative_to(source / "plugins/cdx-mem")
            assert source_bytes(original) == source_bytes(copied), str(copied)
    for filename in ["cdx-mem.ps1", "cdx-mem.cjs"]:
        launcher = (package / "bin" / filename).read_text(encoding="utf-8")
        assert metadata["sha256"] in launcher and metadata["relay_sha256"] in launcher
    assert source_bytes(package / "scripts/manage-memory.ps1") == source_bytes(source / "manage-memory.ps1")
    version = run([str(executable), "--version"], source)
    assert version["stdout"].strip() == "cdx-mem 0.9.0"
    write_json(output / "package-inventory.json", package_files)
    write_json(output / "runtime.json", metadata)
    write_json(output / "version.json", version)

    first = searches(source)
    write_json(output / "literal-searches-1.json", first)
    with tempfile.TemporaryDirectory(prefix="codebase-phase0-clean-") as tmp:
        second_source = Path(tmp) / "source"
        with zipfile.ZipFile(archive) as zipped:
            zipped.extractall(second_source)
        assert inventory(second_source) == source_files
        second = searches(second_source)
    write_json(output / "literal-searches-2.json", second)
    assert first == second, "Clean-source searches are not reproducible"
    write_json(output / "reference.json", {
        "schema_version": 1, "source_commit": COMMIT,
        "captured_at_utc": datetime.now(timezone.utc).isoformat(),
        "source_archive_sha256": digest(archive),
        "source_inventory_sha256": digest(output / "source-inventory.json"),
        "package_inventory_sha256": digest(output / "package-inventory.json"),
        "binary_sha256": metadata["sha256"], "package_files": len(package_files),
        "source_files": len(source_files), "rust_files": sum(row["path"].endswith(".rs") for row in source_files),
        "literal_searches_equal": first == second,
        "literal_searches_sha256": digest(output / "literal-searches-1.json"),
        "machine": {"hostname": platform.node(), "platform": platform.platform(),
                    "architecture": platform.machine(), "cpu": os.environ.get("PROCESSOR_IDENTIFIER"),
                    "logical_cpus": os.cpu_count(), "python": sys.version,
                    "git": run(["git", "--version"], ROOT)["stdout"].strip(),
                    "rg": run(["rg", "--version"], ROOT)["stdout"].splitlines()[0]},
        "conditions": {"read_only_commands": ["git archive", "git rev-parse", "rg", "cdx-mem --version"],
                       "live_database_accessed": False, "global_profile_accessed": False,
                       "model_inference_calls": 0, "indexer_implemented": False,
                       "performance_measured": False,
                       "tracked_sources_comparison": "Identical after normalizing CRLF to LF; package inventory hashes preserve exact bytes",
                       "binary_commit_link": "SHA attested by validation document in pinned source; build not repeated"},
    })
    return {"passed": True, "reference": str(output / "reference.json"),
            "package_files": len(package_files), "source_files": len(source_files),
            "binary_sha256": metadata["sha256"], "repeated_cases": len(first)}


def self_check():
    with tempfile.TemporaryDirectory(prefix="codebase-phase0-check-") as tmp:
        root = Path(tmp)
        original = root / "original"
        original.mkdir()
        (original / "sample.rs").write_text("fn sample() {}\n", encoding="utf-8")
        copied = root / "copy"
        shutil.copytree(original, copied)
        assert inventory(original) == inventory(copied)
        (copied / "sample.rs").write_text("fn changed() {}\n", encoding="utf-8")
        assert inventory(original) != inventory(copied)
        try:
            freeze(ROOT / "target/unsafe-phase0")
        except ValueError:
            pass
        else:
            raise AssertionError("Evidence destination inside indexed repository accepted")
    return {"passed": True, "checks": ["identical_copy", "tamper_detection", "reject_indexed_destination"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--self-check", action="store_true")
    args = parser.parse_args()
    if args.self_check:
        result = self_check()
    elif args.output:
        result = freeze(args.output)
    else:
        parser.error("--output or --self-check is required")
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
