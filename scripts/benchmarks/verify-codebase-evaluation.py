"""Validate frozen evaluation evidence against versioned Rust files under src/."""
import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys

if not __debug__:
    raise RuntimeError("Assertions must remain enabled; run this verifier without -O")


def git(root, *args):
    return subprocess.check_output(["git", "-C", str(root), *args], encoding="utf-8")


def check_labels(queries, labels, sources):
    assert len(queries) == len(labels) == 25, "Expected 25 independent tasks"
    assert len({row["id"] for row in queries}) == 25, "Repeated query IDs"
    assert {row["id"] for row in queries} == {row["id"] for row in labels}, "Task mismatch"
    assert Counter(row["expected"] for row in labels) == {"positive": 20, "negative": 5}
    positive_ids = {row["id"] for row in labels if row["expected"] == "positive"}
    assert Counter((row["language"], row["style"]) for row in queries
                   if row["id"] in positive_ids) == {
                       (language, style): 5 for language in ("es", "en")
                       for style in ("identifier", "natural_language")}
    assert all(row["query"].strip() for row in queries)
    for row in labels:
        required, forbidden = set(row["required_paths"]), set(row["forbidden_paths"])
        assert forbidden and not required & forbidden, "Invalid path labels"
        assert required | forbidden <= sources.keys(), "Path absent at frozen commit"
        assert row["reason"].strip(), "Missing reason"
        if row["expected"] == "positive":
            assert required, "Positive needs indispensable paths"
            assert {item["path"] for item in row["evidence"]} == required
            for item in row["evidence"]:
                assert isinstance(item["symbol"], str) and item["symbol"].strip(), "Empty evidence symbol"
                assert isinstance(item["quote"], str) and item["quote"].strip(), "Empty evidence quote"
                assert type(item["line"]) is int, "Evidence line must be an integer"
                actual = sources[item["path"]].splitlines()
                start = item["line"] - 1
                quote = item["quote"].splitlines()
                assert 0 <= start < len(actual) and start + len(quote) <= len(actual), "Evidence range outside file"
                assert actual[start:start + len(quote)] == quote, "Evidence mismatch"
                assert item["symbol"] in item["quote"], "Symbol missing from quote"
        else:
            assert not required and not row["evidence"], "Negative must expect abstention"
            assert row["absent_markers"], "Negative needs absence evidence"
            for marker in row["absent_markers"]:
                assert all(marker not in source for source in sources.values()), "Marker exists"


def verify(root, directory):
    root, directory = root.resolve(), directory.resolve()
    assert not directory.is_relative_to(root), "Evaluation must stay outside indexed tree"
    manifest = json.loads((directory / "manifest.json").read_text(encoding="utf-8"))
    commit = manifest["source_commit"]
    assert git(root, "rev-parse", commit).strip() == commit, "Commit is not pinned"
    assert git(root, "cat-file", "-t", commit).strip() == "commit", "Source object must be a commit"
    assert set(manifest["sha256"]) == {"queries.json", "labels.json", "README.md"}
    for name, digest in manifest["sha256"].items():
        assert Path(name).name == name, "Manifest path must be a basename"
        assert sha256((directory / name).read_bytes()).hexdigest() == digest, "Artifact hash mismatch"
    paths = git(root, "ls-tree", "-r", "--name-only", commit, "src").splitlines()
    sources = {path: git(root, "show", commit + ":" + path) for path in paths if path.endswith(".rs")}
    queries = json.loads((directory / "queries.json").read_text(encoding="utf-8"))["tasks"]
    label_document = json.loads((directory / "labels.json").read_text(encoding="utf-8"))
    assert label_document["source_commit"] == commit, "Labels refer to another revision"
    labels = label_document["tasks"]
    check_labels(queries, labels, sources)
    return {"passed": True, "source_commit": commit, "positive": 20, "negative": 5,
            "rust_files": len(sources), "source_scope": "src/**/*.rs", "sha256": manifest["sha256"]}


def self_check(root=Path(__file__).resolve().parents[2]):
    # Exercise invalid counts and altered citations independently of retrieval.
    from copy import deepcopy
    queries = [{"id": str(i), "query": "q", "language": "es" if i % 10 < 5 else "en",
                "style": "identifier" if i < 10 else "natural_language"} for i in range(25)]
    labels = [{"id": str(i), "expected": "positive" if i < 20 else "negative",
               "required_paths": ["a.rs"] if i < 20 else [], "forbidden_paths": ["b.rs"],
               "reason": "r", "evidence": [{"path": "a.rs", "line": 1, "symbol": "f",
               "quote": "fn f() {}"}] if i < 20 else [], "absent_markers": ["absent"]}
              for i in range(25)]
    sources = {"a.rs": "fn f() {}", "b.rs": "fn g() {}"}
    check_labels(queries, labels, sources)
    mutations = ("quote", "overlap", "missing_path", "positive_without_evidence",
                 "empty_quote", "empty_symbol", "outside_range", "empty_outside_range")
    for kind in mutations:
        changed = deepcopy(labels)
        if kind == "quote":
            changed[0]["evidence"][0]["quote"] = "fn invented() {}"
        elif kind == "overlap":
            changed[0]["forbidden_paths"] = ["a.rs"]
        elif kind == "missing_path":
            changed[0]["forbidden_paths"] = ["outside.rs"]
        elif kind == "positive_without_evidence":
            changed[0]["evidence"] = []
        elif kind == "empty_quote":
            changed[0]["evidence"][0]["quote"] = ""
        elif kind == "empty_symbol":
            changed[0]["evidence"][0]["symbol"] = ""
        elif kind == "outside_range":
            changed[0]["evidence"][0]["line"] = 999
        else:
            changed[0]["evidence"][0].update(quote="", symbol="", line=999)
        try:
            check_labels(queries, changed, sources)
        except AssertionError:
            continue
        raise AssertionError("Invalid labels accepted: " + kind)
    optimized = subprocess.run([sys.executable, "-O", "-B", str(Path(__file__).resolve()),
                                "--self-check"], capture_output=True, text=True, timeout=15)
    assert optimized.returncode != 0 and "Assertions must remain enabled" in optimized.stderr
    assert not optimized.stdout, "Optimized verifier emitted results"
    import tempfile
    with tempfile.TemporaryDirectory(prefix="ci-eval-object-") as temporary:
        directory = Path(temporary)
        tree = git(root, "rev-parse", "HEAD^{tree}").strip()
        (directory / "manifest.json").write_text(json.dumps({"source_commit": tree}), encoding="utf-8")
        try:
            verify(root, directory)
        except AssertionError as error:
            assert str(error) == "Source object must be a commit"
        else:
            raise AssertionError("Tree accepted as source commit")
    return {"self_check": "passed", "rejected_mutations": len(mutations),
            "optimized_execution_rejected": True, "tree_object_rejected": True}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--evaluation-root", type=Path)
    parser.add_argument("--self-check", action="store_true")
    args = parser.parse_args()
    if args.self_check:
        print(json.dumps(self_check(args.source_root)))
    if args.evaluation_root:
        print(json.dumps(verify(args.source_root, args.evaluation_root), indent=2))
    if not args.self_check and not args.evaluation_root:
        parser.error("Use --evaluation-root or --self-check")
