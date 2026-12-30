"""Measure Codebase Intelligence on deterministic, isolated Git repositories.

Run with --sizes 10000 100000 --artifacts NEW_DIRECTORY, or --self-check.
Use --generate-only for the original Phase 0 generator without native measurements.
Manifests stay beside each repository, outside the tree the indexer will read.
"""

import argparse
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
import platform
import random
import re
import subprocess
import tempfile
from time import perf_counter


def canonical(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def git_environment():
    return {key: value for key, value in os.environ.items()
            if not key.upper().startswith("GIT_")}


def generate(directory, count, seed):
    if count < 32:
        raise ValueError("A repository requires at least 32 files")
    directory.mkdir(parents=True, exist_ok=False)
    repo = directory / "repo"
    repo.mkdir()
    started = perf_counter()
    rng = random.Random(seed)
    groups = min(64, max(2, (count - 2) // 100))
    leaf_count = (count - 2 - groups) * 4 // 5
    group_paths = ["/".join([f"src/area_{g:03d}"] +
                              [f"layer_{d}" for d in range(g % 6)])
                   for g in range(groups)]
    leaves = [[i for i in range(g, leaf_count, groups)] for g in range(groups)]
    totals = Counter(files=0, rust_files=0, bytes=0, function_definitions=0,
                     direct_call_references=0, module_declarations=0,
                     test_functions=0)
    digest = sha256()
    sizes, depths, fanouts = set(), set(), set()
    inventory = directory / "files.jsonl"
    with inventory.open("w", encoding="utf-8", newline="\n") as records:
        def write(relative, content, functions=(), calls=(), modules=0, tests=0):
            data = content.encode("utf-8")
            path = repo / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            row = {"path": relative, "bytes": len(data), "sha256": sha256(data).hexdigest(),
                   "functions": list(functions), "calls": list(calls),
                   "module_declarations": modules, "test_functions": tests}
            encoded = canonical(row)
            records.write(encoded + "\n")
            digest.update((encoded + "\n").encode("utf-8"))
            totals.update(files=1, rust_files=int(relative.endswith(".rs")), bytes=len(data),
                          function_definitions=len(functions), direct_call_references=len(calls),
                          module_declarations=modules, test_functions=tests)
            sizes.add(len(data))
            depths.add(len(Path(relative).parts) - 1)
            if "process" in functions:
                fanouts.add(sum(call["from"] == "process" for call in calls))

        write("Cargo.toml", '[package]\nname = "codebase-scale-fixture"\nversion = "0.0.0"\nedition = "2021"\n')
        root = "\n".join(f'#[path = "{path[4:]}/mod.rs"]\npub mod area_{g:03d};'
                         for g, path in enumerate(group_paths)) + "\n"
        write("src/lib.rs", root, modules=groups)
        for g, members in enumerate(leaves):
            write(f"{group_paths[g]}/mod.rs",
                  "".join(f"pub mod item_{i:06d};\n" for i in members), modules=len(members))
            for offset, i in enumerate(members):
                targets = [members[(offset + step + 1) % len(members)]
                           for step in range(i % 7)]
                targets = list(dict.fromkeys(target for target in targets if target != i))
                calls = [{"from": "process", "target_path": f"{group_paths[g]}/item_{target:06d}.rs",
                          "target_symbol": f"value_{target:06d}"} for target in targets]
                expression = " + ".join(f"super::item_{target:06d}::value_{target:06d}()"
                                        for target in targets) or "0"
                body = (f"pub fn value_{i:06d}() -> u64 {{ {i} }}\n"
                        f"pub fn process() -> u64 {{ {expression} }}\n")
                functions = [f"value_{i:06d}", "process"]
                test = i % 5 == 0
                if test:
                    body += ("#[cfg(test)]\nmod tests {\n    #[test]\n"
                             f"    fn verifies_value() {{ assert_eq!(super::value_{i:06d}(), {i}); }}\n}}\n")
                    functions.append("tests::verifies_value")
                    calls.append({"from": "tests::verifies_value",
                                  "target_path": f"{group_paths[g]}/item_{i:06d}.rs",
                                  "target_symbol": f"value_{i:06d}"})
                padding = rng.choices([0, 80, 400, 1800, 10000, 32000], [45, 20, 15, 10, 8, 2])[0]
                if padding:
                    body += "// " + (f"fixture{rng.randrange(1000000):06d} " * ((padding + 13) // 14)) + "\n"
                write(f"{group_paths[g]}/item_{i:06d}.rs", body, functions, calls,
                      modules=int(test), tests=int(test))
        for i in range(count - totals["files"]):
            if i % 2:
                write(f"config/area_{i % groups:03d}/settings_{i:06d}.json",
                      canonical({"module": f"area_{i % groups:03d}", "enabled": i % 3 != 0,
                                 "seed": seed, "limits": [i % 13, i % 17]}) + "\n")
            else:
                write(f"docs/area_{i % groups:03d}/guide_{i:06d}.md",
                      f"# Area {i % groups}\n\nSynthetic module documentation {i}.\n" +
                      ("Reference to process and configuration.\n" * (1 + i % 41)))
    assert totals["files"] == count
    subprocess.run(["git", "-C", str(repo), "init", "--quiet"], check=True,
                   env=git_environment(), capture_output=True)
    manifest = {"schema_version": 1, "kind": "synthetic_scale_fixture", "seed": seed,
                "repository": "repo", "expected": dict(totals), "analyzed_files": 0,
                "analysis_status": "not_run_phase0",
                "variation": {"file_size_range": [min(sizes), max(sizes)],
                              "distinct_file_sizes": len(sizes), "depths": sorted(depths),
                              "process_fanouts": sorted(fanouts)}, "repeated_symbol": "process",
                "inventory": inventory.name, "inventory_sha256": digest.hexdigest(),
                "count_excludes": [".git", "external_manifests"],
                "generator_sha256": sha256(Path(__file__).read_bytes()).hexdigest()}
    (directory / "manifest.json").write_text(canonical(manifest) + "\n", encoding="utf-8")
    return {"directory": str(directory), "seed": seed, **totals,
            "inventory_sha256": digest.hexdigest(), "analyzed_files": 0,
            "elapsed_seconds": round(perf_counter() - started, 3)}


def verify(directory):
    manifest = json.loads((directory / "manifest.json").read_text(encoding="utf-8"))
    repo = directory / manifest["repository"]
    totals = Counter(files=0, rust_files=0, bytes=0, function_definitions=0,
                     direct_call_references=0, module_declarations=0, test_functions=0)
    digest = sha256()
    definitions, targets = {}, set()
    sizes, depths, fanouts = set(), set(), set()
    with (directory / manifest["inventory"]).open(encoding="utf-8") as records:
        for line in records:
            digest.update(line.encode("utf-8"))
            row = json.loads(line)
            if row["path"] in definitions:
                raise ValueError("Duplicate inventory path")
            definitions[row["path"]] = set(row["functions"])
            data = (repo / row["path"]).read_bytes()
            assert len(data) == row["bytes"] and sha256(data).hexdigest() == row["sha256"]
            if row["path"].endswith(".rs"):
                text = data.decode("utf-8")
                actual_functions = set(re.findall(r"pub fn (\w+)\(", text))
                if "fn verifies_value()" in text:
                    actual_functions.add("tests::verifies_value")
                assert actual_functions == definitions[row["path"]]
                explicit_calls = len(re.findall(r"super::(?:item_\d+::)?value_\d+\(\)", text))
                assert explicit_calls == len(row["calls"])
            for call in row["calls"]:
                assert call["from"] in definitions[row["path"]]
                targets.add((call["target_path"], call["target_symbol"]))
            sizes.add(len(data))
            depths.add(len(Path(row["path"]).parts) - 1)
            if "process" in row["functions"]:
                fanouts.add(sum(call["from"] == "process" for call in row["calls"]))
            totals.update(files=1, rust_files=int(row["path"].endswith(".rs")), bytes=len(data),
                          function_definitions=len(row["functions"]),
                          direct_call_references=len(row["calls"]),
                          module_declarations=row["module_declarations"], test_functions=row["test_functions"])
    assert dict(totals) == manifest["expected"]
    for target_path, target_symbol in targets:
        assert target_symbol in definitions[target_path]
    assert digest.hexdigest() == manifest["inventory_sha256"]
    actual = {path.relative_to(repo).as_posix() for path in repo.rglob("*")
              if path.is_file() and ".git" not in path.relative_to(repo).parts}
    assert actual == set(definitions)
    variation = {"file_size_range": [min(sizes), max(sizes)], "distinct_file_sizes": len(sizes),
                 "depths": sorted(depths), "process_fanouts": sorted(fanouts)}
    assert variation == manifest["variation"]
    assert manifest["analyzed_files"] == 0
    return {"verified": True, "files": len(definitions), "rust_files": totals["rust_files"],
            "bytes": totals["bytes"], "direct_call_references": totals["direct_call_references"],
            "variation": variation, "analyzed_files": 0,
            "inventory_sha256": digest.hexdigest()}


def self_check():
    with tempfile.TemporaryDirectory(prefix="codebase-generator-") as temp:
        root = Path(temp)
        first = generate(root / "first", 96, 17)
        second = generate(root / "second", 96, 17)
        different = generate(root / "different", 96, 18)
        assert first["inventory_sha256"] == second["inventory_sha256"]
        assert first["inventory_sha256"] != different["inventory_sha256"]
        for path in (root / "first", root / "second", root / "different"):
            verify(path)
        try:
            generate(root / "first", 96, 17)
        except FileExistsError:
            pass
        else:
            raise AssertionError("Existing destination was overwritten")
        protected = root / "first/repo/src/lib.rs"
        protected.write_text("changed", encoding="utf-8")
        try:
            verify(root / "first")
        except AssertionError:
            pass
        else:
            raise AssertionError("Corrupted content was accepted")
    return {"self_check": "passed", "checks": ["same_seed", "different_seed", "exact_counts",
            "hashes", "call_targets_exist", "existing_destination", "tamper_detection"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sizes", type=int, nargs="+", default=[10000, 100000])
    parser.add_argument("--seed", type=int, default=2026100, help="Seed for --generate-only; native acceptance uses 2026100")
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--self-check", action="store_true")
    parser.add_argument("--verify", type=Path)
    parser.add_argument("--generate-only", action="store_true")
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--tokenizer", type=Path)
    parser.add_argument("--samples", type=int, default=100)
    args = parser.parse_args()
    if args.self_check:
        from codebase_scale import self_check as scale_self_check
        print(canonical({**self_check(), "scale_harness": scale_self_check()}))
        return
    if args.verify:
        print(canonical(verify(args.verify.resolve(strict=True))))
        return
    if args.artifacts is None or min(args.sizes) < 32 or len(set(args.sizes)) != len(args.sizes):
        parser.error("Provide --artifacts NEW_DIRECTORY and unique --sizes of at least 32")
    if not args.generate_only and args.seed != 2026100:
        parser.error("Native acceptance uses the fixed seed 2026100; --seed applies to --generate-only")
    args.artifacts.mkdir(parents=True, exist_ok=False)
    if not args.generate_only:
        from codebase_scale import benchmark
        if not benchmark(args)["passed"]:
            raise SystemExit(1)
        return
    results = []
    for size in args.sizes:
        result = generate(args.artifacts / f"files-{size}", size, args.seed)
        result["verification"] = verify(args.artifacts / f"files-{size}")
        results.append(result)
        print(canonical(result), flush=True)
    summary = {"phase": 0, "machine": platform.platform(), "python": platform.python_version(),
               "generator_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
               "results": results}
    (args.artifacts / "summary.json").write_text(canonical(summary) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
