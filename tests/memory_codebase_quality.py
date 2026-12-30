"""Evaluate the external held-out corpus without exposing queries or labels in reports."""
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import runpy
import sqlite3
import subprocess
import time
import zipfile

from memory_e2e import safe_mock_environment
from memory_protocol import ROOT, McpClient, decode_result, initialize_project, require
from memory_worker import worker_state


BLOCK = re.compile(r"<cdx-mem-context>\s*(.*?)\s*</cdx-mem-context>", re.S)


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def score(required, forbidden, paths):
    require(len(paths) <= 10 and len(paths) == len(set(paths)), "Invalid top-ten paths")
    found = len(set(paths) & set(required))
    return {"required_count": len(required), "returned_count": len(paths), "correct_count": found,
            "recall_at_10": found / len(required) if required else None,
            "precision_at_10": found / len(paths) if paths else None,
            "forbidden_count": len(set(paths) & set(forbidden))}


def metrics(rows, has_code=True):
    positives = [row for row in rows if row["required_count"]]
    predictions = [row for row in positives if row["returned_count"]]
    return {"positive_tasks": len(positives),
            "positive_tasks_with_results": len(predictions),
            "macro_recall_at_10": sum(row["recall_at_10"] for row in positives) / len(positives) if has_code else None,
            "macro_precision_at_10": sum(row["precision_at_10"] for row in predictions) / len(predictions) if predictions and has_code else None,
            "micro_recall_at_10": sum(row["correct_count"] for row in positives) / sum(row["required_count"] for row in positives) if has_code else None,
            "micro_precision_at_10": sum(row["correct_count"] for row in positives) / sum(row["returned_count"] for row in positives) if predictions and has_code else None,
            "forbidden_results": sum(row["forbidden_count"] for row in rows),
            "negative_tasks": sum(not row["required_count"] for row in rows),
            "negative_tasks_with_automatic_hints": sum(not row["required_count"] and row["automatic_hint_count"] > 0 for row in rows)}


def observe_explicit(diagnostics, style, transport, response):
    """Only aggregate state/counters; never copy queries, paths or task IDs."""
    style = style if isinstance(style, str) and style in {"identifier", "natural_language", "negative"} else "other"
    group = diagnostics.setdefault("by_style", {}).setdefault(style, {}).setdefault(
        transport, {"queries": 0, "ready_queries": 0, "state_counts": {}})
    state = response.get("state")
    state = state if isinstance(state, str) and state in {"ready", "needs_reindex", "stale", "not_indexed", "disabled", "failed"} else "missing" if state is None else "other"
    group["queries"] += 1
    group["ready_queries"] += state == "ready"
    group["state_counts"][state] = group["state_counts"].get(state, 0) + 1
    for field, value in (
        ("returned_count", len(response["results"]) if isinstance(response.get("results"), list) else None),
        ("examined_candidates", response.get("examined_candidates")),
        ("examined_edges", response.get("examined_edges")),
    ):
        values = group.setdefault(field, {"count": 0, "missing_or_invalid": 0,
            "sum": 0, "min": None, "max": None, "mean": None})
        if type(value) is not int or value < 0:
            values["missing_or_invalid"] += 1
            continue
        values["count"] += 1
        values["sum"] += value
        values["min"] = value if values["min"] is None else min(values["min"], value)
        values["max"] = value if values["max"] is None else max(values["max"], value)
        values["mean"] = values["sum"] / values["count"]


def self_check():
    partial = score(["a.rs", "b.rs"], ["c.rs"], ["a.rs", "c.rs"])
    require(partial["recall_at_10"] == partial["precision_at_10"] == 0.5 and partial["forbidden_count"] == 1,
            "Partial score self-check failed")
    empty = score(["a.rs"], [], [])
    require(empty["precision_at_10"] is None, "Empty precision must remain undefined")
    negative = score([], ["c.rs"], [])
    rows = [{**row, "automatic_hint_count": 0} for row in (partial, empty, negative)]
    require(metrics(rows)["macro_recall_at_10"] == 0.25, "Macro scoring self-check failed")
    require(metrics(rows, False)["macro_recall_at_10"] is None, "Absent capability must remain NA")
    try:
        score(["a.rs"], [], ["a.rs", "a.rs"])
    except AssertionError:
        pass
    else:
        raise AssertionError("Repeated paths accepted")
    diagnostics = {}
    for state, candidates in (("needs_reindex", 7), ("ready", 5)):
        observe_explicit(diagnostics, "natural_language", "mcp", {
            "state": state, "results": [], "examined_candidates": candidates, "examined_edges": 0})
    group = diagnostics["by_style"]["natural_language"]["mcp"]
    require(group["queries"] == 2 and group["ready_queries"] == 1 and
            group["state_counts"] == {"needs_reindex": 1, "ready": 1} and
            group["examined_candidates"]["mean"] == 6, "Explicit diagnostics lost state/counter observations")
    observe_explicit(diagnostics, "identifier", "cli", {"state": "ready", "results": []})
    require(diagnostics["by_style"]["identifier"]["cli"]["examined_edges"]["mean"] is None,
            "Missing query counters must remain NA")


def measure_tokens(binary, base, evaluation):
    """Repeat explicit reads to measure the actual MCP text, never a reconstruction."""
    directory = base / "tokens"
    directory.mkdir()
    env = safe_mock_environment(directory, 1)
    candidate = base / "candidate"
    tasks = json.loads((evaluation / "queries.json").read_text(encoding="utf-8"))["tasks"]
    previous = json.loads((base / "private-results.json").read_text(encoding="utf-8"))["candidate"]
    texts, rows, diagnostics = [], [], {}
    with McpClient(binary, candidate / "memory.sqlite3", candidate / "project", env=env) as client:
        for number, task in enumerate(tasks):
            result = client.call_result("memory_code", {"action": "context", "query": task["query"], "limit": 10})
            decoded = decode_result(result)
            observe_explicit(diagnostics, task["style"], "mcp", decoded)
            (base / "token-replay-diagnostics.json").write_text(json.dumps(diagnostics, indent=2), encoding="utf-8")
            require(decoded.get("state") == "ready", "Token replay was not ready; inspect aggregate query diagnostics")
            require(decoded["results"] == previous[number]["explicit"]["results"], "Token replay changed ordered results")
            content = [item["text"] for item in result["content"] if item["type"] == "text"]
            require(len(content) == 1, "Expected a complete single-text MCP result")
            texts.extend((content[0], json.dumps(result, ensure_ascii=False, separators=(",", ":"))))
            rows.append({"task": f"task-{number + 1:02}", "mcp_reply_bytes": client.last_reply_bytes})
    counter = ROOT / "target/release/examples" / ("memory-token-counts.exe" if os.name == "nt" else "memory-token-counts")
    require(counter.is_file(), "Build examples/memory-token-counts before running quality")
    result = subprocess.run([str(counter)], input=json.dumps(texts, ensure_ascii=False),
                            env=env, capture_output=True, text=True, encoding="utf-8", timeout=60)
    require(result.returncode == 0, "Native token counter failed")
    counts = json.loads(result.stdout)
    require(len(counts) == 2 * len(rows), "Token count mismatch")
    for index, row in enumerate(rows):
        row["content_text_o200k_tokens"], row["full_result_o200k_tokens"] = counts[2 * index:2 * index + 2]
    full_max = max(row["full_result_o200k_tokens"] for row in rows)
    report = {"passed": full_max <= 2000 and max(row["mcp_reply_bytes"] for row in rows) <= 64 * 1024,
              "tokenizer_sha256": digest(counter), "encoding": "o200k_base", "max_full_result_tokens": full_max,
              "max_content_text_tokens": max(row["content_text_o200k_tokens"] for row in rows),
              "token_gate": "Complete MCP result, including content.text and structuredContent when present",
              "max_mcp_reply_bytes": max(row["mcp_reply_bytes"] for row in rows), "tasks": rows}
    (base / "tokens.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return report


def evaluate(binary, base, phase0):
    self_check()
    require(not phase0.is_relative_to(ROOT.resolve()), "Frozen evidence must remain outside the indexed repository")
    evaluation, baseline = phase0 / "evaluation", phase0 / "baseline"
    verifier = runpy.run_path(str(ROOT / "scripts/benchmarks/verify-codebase-evaluation.py"))["verify"]
    before = verifier(ROOT, evaluation)
    before["manifest_sha256"] = digest(evaluation / "manifest.json")
    reference = json.loads((baseline / "reference.json").read_text(encoding="utf-8"))
    require(before["source_commit"] == reference["source_commit"], "Source commits differ")
    require(digest(baseline / "source.zip") == reference["source_archive_sha256"], "Frozen archive changed")
    require(digest(baseline / "package-inventory.json") == reference["package_inventory_sha256"], "Package inventory changed")
    package = baseline / "package-0.9.0"

    def check_package():
        inventory = json.loads((baseline / "package-inventory.json").read_text(encoding="utf-8"))
        require({row["path"] for row in inventory} == {p.relative_to(package).as_posix() for p in package.rglob("*") if p.is_file()},
                "Frozen package file set changed")
        require(all(digest(package / row["path"]) == row["sha256"] and (package / row["path"]).stat().st_size == row["bytes"] for row in inventory),
                "Frozen package bytes changed")

    check_package()
    old_binary = next(package.rglob("cdx-mem.exe"))
    require(digest(old_binary) == reference["binary_sha256"], "Reference executable changed")
    candidate_sha = digest(binary)
    (base / "preflight.json").write_text(json.dumps({"binary_sha256": candidate_sha, "freeze": before,
        "source_archive_sha256": reference["source_archive_sha256"],
        "harness_sha256": {name: digest(ROOT / "tests" / name) for name in ("memory_codebase.py", "memory_codebase_quality.py")}}, indent=2), encoding="utf-8")
    tasks = json.loads((evaluation / "queries.json").read_text(encoding="utf-8"))["tasks"]
    labels = {row["id"]: row for row in json.loads((evaluation / "labels.json").read_text(encoding="utf-8"))["tasks"]}
    private = {}

    def run(executable, name, has_code):
        directory = base / name
        directory.mkdir()
        env = safe_mock_environment(directory, 1)
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        project, db = directory / "project", directory / "memory.sqlite3"
        initialize_project(project)
        with zipfile.ZipFile(baseline / "source.zip") as archive:
            archive.extractall(project)
        config = project / ".codex/memory.json"
        config.parent.mkdir(exist_ok=True)
        config.write_text(json.dumps({"capture": {"enabled": True}, "context": {"enabled": True},
                                      "observer": {"enabled": False}}), encoding="utf-8")
        for arguments in (("add", "--all"), ("commit", "-m", "frozen evaluation source")):
            git = subprocess.run(["git", "-C", str(project), "-c", "user.name=Fixture",
                                  "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false",
                                  "-c", "core.hooksPath=" + str(directory / "no-hooks"), *arguments],
                                 env=env, capture_output=True, text=True, encoding="utf-8", timeout=30)
            require(git.returncode == 0, "Could not commit isolated frozen source")

        def cli(*arguments, data=None):
            result = subprocess.run([str(executable), "--db", str(db), "--project", str(project), *arguments],
                                    input=json.dumps(data, ensure_ascii=False) if data is not None else None,
                                    cwd=project, env=env, capture_output=True, text=True, encoding="utf-8", timeout=60)
            require(result.returncode == 0, f"Quality command failed: {arguments[0]}")
            return json.loads(result.stdout)

        def ready(session):
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                with closing(sqlite3.connect(db, timeout=0.2)) as connection:
                    value = connection.execute("SELECT EXISTS(SELECT 1 FROM codebase_sessions a JOIN codebase_jobs j ON j.project_id=a.project_id JOIN codebase_state s ON s.project_id=j.project_id JOIN codebase_context_state c ON c.project_id=s.project_id AND c.generation=s.generation WHERE a.session_id=? AND j.phase='ready' AND j.requested=0 AND j.next_scan>? AND c.truncated=0)",
                                               (session, time.time_ns() // 1000000)).fetchone()[0]
                if value:
                    return
                time.sleep(0.025)
            raise AssertionError("Automatic index never became ready")

        def hook(session, kind, **extra):
            return cli("hook", data={"cwd": str(project), "session_id": session,
                                     "hook_event_name": kind, **extra})

        def trial_hook(session, query):
            start = hook(session, "SessionStart", source="startup")
            if has_code:
                ready(session)
            prompt = hook(session, "UserPromptSubmit", turn_id=session + "-turn", prompt=query)
            text = prompt.get("hookSpecificOutput", {}).get("additionalContext", "")
            hints = [hint for match in BLOCK.finditer(text) for hint in json.loads(match.group(1)).get("code_hints", [])]
            hook(session, "SessionEnd", reason="other")
            return hints, {"startup": start, "prompt": prompt}

        raw, rows, diagnostics = [], [], {}
        try:
            if has_code:
                require(cli("code", "index")["state"] == "ready", "Explicit index not ready")
                require(worker_state(cli("worker", "start"))["running"], "Worker did not start")
            with McpClient(executable, db, project, env=env) as client:
                tools = {tool["name"] for tool in client.request("tools/list")["tools"]}
                require(("memory_code" in tools) == has_code, "Code capability differs from expected version")
                if has_code:
                    control, control_output = trial_hook("quality-control", "latest_pending")
                    require(control, "Active automatic hints control failed")
                    private[name + "_positive_control"] = control_output
                for number, task in enumerate(tasks, 1):
                    label = labels[task["id"]]
                    anonymous = f"task-{number:02}"
                    if has_code:
                        result = client.call("memory_code", {"action": "context", "query": task["query"], "limit": 10})
                        native = cli("code", "context", task["query"], "--limit", "10")
                        observe_explicit(diagnostics, task["style"], "mcp", result)
                        observe_explicit(diagnostics, task["style"], "cli", native)
                        (base / (name + "-explicit-diagnostics.json")).write_text(json.dumps(diagnostics, indent=2), encoding="utf-8")
                        require(result.get("state") == native.get("state") == "ready",
                                "CLI/MCP explicit query was not ready; inspect aggregate query diagnostics")
                        require(result["results"] == native["results"], "CLI/MCP ordered results differ")
                        require(result["analyzed_files"] == 0 and native["analyzed_files"] == 0, "Query parsed source files")
                        paths = [row["path"] for row in result["results"]]
                    else:
                        result = cli("retrieve", task["query"], "--limit", "5")
                        require(result["memories"] == [], "Empty reference database returned memories")
                        paths = []
                    hints, outputs = trial_hook("quality-" + anonymous, task["query"])
                    hint_paths = [hint["path"] for hint in hints]
                    row = {"task": anonymous, "language": task["language"], "style": task["style"],
                           **score(label["required_paths"], label["forbidden_paths"], paths),
                           "automatic_hint_count": len(hints),
                           "automatic_forbidden_count": len(set(hint_paths) & set(label["forbidden_paths"]))}
                    if not has_code:
                        row["recall_at_10"] = None
                    rows.append(row)
                    raw.append({"task": anonymous, "explicit": result, "hook": outputs})
                    (base / (name + "-progress.json")).write_text(json.dumps({"completed": len(rows)}, indent=2), encoding="utf-8")
            with closing(sqlite3.connect(db)) as connection:
                require(connection.execute("SELECT COUNT(*) FROM memories").fetchone()[0] == 0,
                        "Evaluation created memories")
            summary = {"binary_sha256": digest(executable), "code_capability": "present" if has_code else "capability_absent", "metrics": metrics(rows, has_code),
                    "by_language": {key: metrics([row for row in rows if row["language"] == key], has_code) for key in ("es", "en")},
                    "by_style": {key: metrics([row for row in rows if row["style"] == key], has_code) for key in sorted({row["style"] for row in rows}) if any(row["required_count"] and row["style"] == key for row in rows)},
                    "automatic_forbidden_results": sum(row["automatic_forbidden_count"] for row in rows),
                    "tasks": rows}
            (base / (name + "-summary.json")).write_text(json.dumps(summary, indent=2), encoding="utf-8")
            return summary
        finally:
            private[name] = raw
            (base / "private-results.json").write_text(json.dumps(private, ensure_ascii=False, indent=2), encoding="utf-8")
            stopped = worker_state(cli("worker", "stop"))
            require(not stopped["running"] and not stopped["lock_held"], "Evaluation worker did not stop")

    candidate = run(binary, "candidate", True)
    previous = run(old_binary, "reference-0.9.0", False)
    budget = measure_tokens(binary, base, evaluation)
    after = verifier(ROOT, evaluation)
    after["manifest_sha256"] = digest(evaluation / "manifest.json")
    check_package()
    require(before == after and digest(binary) == candidate_sha and digest(baseline / "source.zip") == reference["source_archive_sha256"],
            "Frozen input or candidate changed during evaluation")
    values = candidate["metrics"]
    return {"suite": "codebase_quality", "passed": values["macro_recall_at_10"] >= 0.9 and values["negative_tasks_with_automatic_hints"] == 0 and values["forbidden_results"] == 0 and candidate["automatic_forbidden_results"] == 0 and budget["passed"],
            "binary_sha256": candidate_sha, "source_commit": before["source_commit"],
            "source_archive_sha256": reference["source_archive_sha256"], "freeze_before": before, "freeze_after": after,
            "candidate": candidate, "reference": previous, "explicit_budget": budget,
            "recall_delta": None,
            "model_calls": 0, "precision_definition": "Required-path hits / returned paths; empty predictions are NA and excluded from macro precision. Labels name indispensable paths, not exhaustive relevance.",
            "reference_definition": "0.9.0 has no memory_code capability; real retrieve and hooks run against an empty isolated database and return no code paths.",
            "automatic_control": "Excluded development identifier latest_pending must produce a code hint before evaluating held-out tasks.",
            "private_evidence": "private-results.json contains native outputs; keep separate from ranking development."}
