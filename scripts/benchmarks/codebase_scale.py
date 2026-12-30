"""Native Phase 6 scale measurements; fixtures and profiles stay in artifacts."""
import ctypes
from ctypes import wintypes
from hashlib import sha256
import json
import math
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
from memory_codebase_incremental import (canonical, log, prepare_generated,
                                         semantic_snapshot)
from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, McpClient, decode_result, require


def write(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def summary(values):
    ordered = sorted(values)
    require(bool(ordered), "No timing samples")
    return {"samples": len(values), "p50_ms": round(ordered[math.ceil(len(values) * .5) - 1], 3),
            "p95_ms": round(ordered[math.ceil(len(values) * .95) - 1], 3),
            "max_ms": round(ordered[-1], 3), "percentile": "nearest_rank"}


class ProcessMemory:
    """Query the Popen-owned Windows process handle, including the OS peak RSS."""
    def __init__(self, process):
        require(os.name == "nt", "This reference benchmark requires Windows process-memory counters")
        self.process = process
        self.done = threading.Event()
        self.error = None
        self.samples = 0
        self.result = None
        self.peak_working_set = self.peak_private = 0

        class Counters(ctypes.Structure):
            _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD)] + [
                (name, ctypes.c_size_t) for name in ("PeakWorkingSetSize", "WorkingSetSize",
                "QuotaPeakPagedPoolUsage", "QuotaPagedPoolUsage", "QuotaPeakNonPagedPoolUsage",
                "QuotaNonPagedPoolUsage", "PagefileUsage", "PeakPagefileUsage", "PrivateUsage")]
        self.counters_type = Counters
        self.query = ctypes.WinDLL("psapi", use_last_error=True).GetProcessMemoryInfo
        self.query.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
        self.query.restype = wintypes.BOOL
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def sample(self):
        counters = self.counters_type()
        counters.cb = ctypes.sizeof(counters)
        if not self.query(wintypes.HANDLE(int(self.process._handle)), ctypes.byref(counters), counters.cb):
            if self.process.poll() is None:
                raise ctypes.WinError(ctypes.get_last_error())
            return
        self.samples += 1
        self.peak_working_set = max(self.peak_working_set, counters.PeakWorkingSetSize)
        self.peak_private = max(self.peak_private, counters.PrivateUsage)

    def run(self):
        try:
            while not self.done.is_set():
                self.sample()
                self.done.wait(.02)
        except Exception as error:
            self.error = str(error)

    def close(self):
        if self.result is not None:
            return self.result
        self.done.set()
        self.thread.join(timeout=3)
        self.sample()
        require(self.error is None and self.samples > 0, "Native RAM measurement failed: " + str(self.error))
        self.result = {"peak_working_set_bytes": self.peak_working_set,
                "peak_sampled_private_bytes": self.peak_private, "samples": self.samples,
                "sampling_interval_ms": 20,
                "scope": "owned native process; excludes Git children and the Python harness"}
        return self.result

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


def start_index(fixture, database=None):
    command = [str(fixture.binary), "--db", str(database or fixture.db),
               "--project", str(fixture.project), "code", "index"]
    started = time.monotonic()
    process = subprocess.Popen(command, cwd=fixture.project, env=fixture.env,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    return process, ProcessMemory(process), started


def finish_index(operation, fixture, label, expected_read, expected_analyzed, timeout, expected_enumerated):
    process, monitor, started = operation
    try:
        output, error = process.communicate(timeout=timeout)
        require(process.returncode == 0, f"{label} failed: {error.decode('utf-8', 'replace')[-3000:]}")
        value = json.loads(output)
        require(value["state"] == "ready", label + " never reached Ready")
        require(value["read_files"] == expected_read and value["analyzed_files"] == expected_analyzed,
                f"{label} counters differ: {value}")
        require(value.get("enumerated_files") == expected_enumerated
                and value.get("last_index_enumerated_files") == expected_enumerated,
                f"{label} raw Git enumeration counter differs: {value}")
        return {"result": value, "elapsed_seconds": round(time.monotonic() - started, 4),
                "memory": monitor.close()}
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=10)
        if monitor.thread.is_alive():
            monitor.close()


def query_cases(leaves, samples):
    require(samples >= 100 and samples <= len(leaves), "Use at least 100 distinct native queries")
    chosen = [leaves[index * len(leaves) // samples] for index in range(samples)]
    contexts, impacts = [], []
    for index, path in enumerate(chosen):
        number = Path(path).stem.removeprefix("item_")
        kind = ("identifier", "english", "spanish", "path", "negative")[index % 5]
        query = {"identifier": f"value_{number}", "english": f"process item {number} value",
                 "spanish": f"valor función item {number}", "path": path,
                 "negative": f"astronomy telescope unrelated_{number}"}[kind]
        contexts.append({"action": "context", "query": query, "category": kind})
        impacts.append({"action": "impact", "file": path,
                        "symbol": "process" if index % 5 == 0 else "value_" + number,
                        "category": "homonym" if index % 5 == 0 else "referenced_value"})
    require(len({row["query"] for row in contexts}) == samples, "Context queries are repeated")
    require(len({(row["file"], row["symbol"]) for row in impacts}) == samples, "Impact queries are repeated")
    return {"context": contexts, "impact": impacts}


def measured_call(client, project, case, require_ready=True, ledger=None):
    arguments = {key: value for key, value in case.items() if key != "category"}
    metadata = {"threadId": "phase6-scale", "codex/sandbox-state": {"sandboxCwd": project.resolve().as_uri()}}
    started = time.perf_counter()
    result = client.call_result("memory_code", arguments, metadata=metadata)
    elapsed = (time.perf_counter() - started) * 1000
    row = {"arguments": arguments, "category": case.get("category"), "elapsed_ms": round(elapsed, 4),
           "reply_bytes": client.last_reply_bytes, "result": result}
    try:
        value = row["decoded"] = decode_result(result)
        if require_ready:
            require(value["state"] == "ready", "A ready-only latency query observed " + str(value.get("state")))
        require(value.get("analyzed_files") == 0, "Query analyzed source files")
    except Exception as error:
        row["error"] = str(error)
        raise
    finally:
        if ledger is not None:
            with ledger.open("a", encoding="utf-8") as output:
                output.write(canonical(row) + "\n")
    return row


def database_sizes(database):
    return {suffix or "main": Path(str(database) + suffix).stat().st_size
            for suffix in ("", "-wal", "-shm") if Path(str(database) + suffix).exists()}


def token_budget(tokenizer, rows):
    # Count every textual block returned to the caller, including full status and reasons.
    texts = ["\n".join(block["text"] for block in row["result"].get("content", [])
                       if block.get("type") == "text") for row in rows]
    serialized_results = [canonical(row["result"]) for row in rows]
    completed = subprocess.run([str(tokenizer)], input=json.dumps(texts + serialized_results, ensure_ascii=False),
                               text=True, encoding="utf-8", capture_output=True, check=True, timeout=120)
    counts = json.loads(completed.stdout)
    require(len(counts) == 2 * len(rows), "Tokenizer lost explicit responses")
    text_counts, result_counts = counts[:len(rows)], counts[len(rows):]
    for row, count, result_count in zip(rows, text_counts, result_counts):
        row["complete_text_tokens"] = count
        row["complete_result_tokens"] = result_count
    return {"tokenizer": "bundled o200k_base via examples/memory-token-counts.rs",
            "tokenizer_sha256": sha256(tokenizer.read_bytes()).hexdigest(),
            "response_count": len(rows), "max_complete_text_tokens": max(text_counts),
            "max_complete_result_tokens": max(result_counts),
            "max_complete_reply_bytes": max(row["reply_bytes"] for row in rows),
            "token_target": 2000, "mcp_limit_bytes": 65536,
            "token_target_passed": max(result_counts) <= 2000,
            "mcp_limit_passed": all(row["reply_bytes"] <= 65536 for row in rows),
            "scope": "all memory_code text blocks and complete serialized MCP result including its envelope; entire JSON-RPC bytes separately"}


def scale_case(binary, tokenizer, base, count, samples, env):
    fixture, generation, leaves, independent = prepare_generated(binary, base, count, env)
    # No automatic worker is needed to measure synchronous engine and persistent MCP.
    fixture.stop()
    raw_git_entries = sum(bool(path) for path in fixture.git(
        "ls-files", "-z", "--cached", "--others", "--exclude-standard").split("\0"))
    timeout = max(1200, count / 10000 * 900)
    stages = {}
    rows = []
    active_operation = None
    try:
        cases = query_cases(leaves, samples)
        log("initial-index", files=count)
        stages["initial"] = finish_index(start_index(fixture), fixture, "initial", count,
                                          generation["generated"]["rust_files"], timeout, raw_git_entries)
        write(base / "partial-stages.json", stages)
        require(stages["initial"]["result"]["files"] == count, "Native indexed count differs from generated scale")
        startup_started = time.perf_counter()
        with McpClient(binary, fixture.db, fixture.project, require_host_scope=True, env=env) as client, ProcessMemory(client.process) as mcp_memory:
            stages["mcp_process_start_and_initialize_ms"] = round((time.perf_counter() - startup_started) * 1000, 4)
            cold = time.perf_counter()
            # The first ready query stays separate from the 100 varied qualification samples.
            first = measured_call(client, fixture.project, cases["context"][0], ledger=base / "responses.jsonl")
            stages["first_ready_request"] = {"elapsed_ms": first["elapsed_ms"],
                                               "wall_after_initialize_ms": round((time.perf_counter() - cold) * 1000, 4)}
            rows.append(first)
            stages["ready"] = {}
            for action in ("context", "impact"):
                action_rows = [measured_call(client, fixture.project, case, ledger=base / "responses.jsonl")
                               for case in cases[action]]
                rows.extend(action_rows)
                write(base / "responses.json", rows)
                stats = summary([row["elapsed_ms"] for row in action_rows])
                stats["target_passed"] = stats["p95_ms"] < 200
                stats["categories"] = sorted({row["category"] for row in action_rows})
                stages["ready"][action] = stats
                write(base / "partial-stages.json", stages)
                log("ready-latency", files=count, action=action, **stats)
            log("unchanged", files=count)
            stages["unchanged"] = finish_index(start_index(fixture), fixture, "unchanged", 0, 0, timeout, raw_git_entries)
            for index, relative in enumerate(independent):
                with fixture.checked_path(relative).open("a", encoding="utf-8") as output:
                    output.write(f"\npub fn phase6_changed_{index}() -> u64 {{ {index} }}\n")
            fixture.git("add", "--", independent[0])
            operation = active_operation = start_index(fixture)
            concurrent = []
            deadline = time.monotonic() + timeout
            observed_updating = False
            while operation[0].poll() is None and time.monotonic() < deadline:
                for action in ("context", "impact"):
                    case = cases[action][len(concurrent) // 2 % samples]
                    row = measured_call(client, fixture.project, case, require_ready=False,
                                        ledger=base / "responses.jsonl")
                    concurrent.append(row)
                    observed_updating |= row["decoded"]["state"] != "ready"
                time.sleep(.25)
            stages["three_changed"] = finish_index(operation, fixture, "three_changed", 3, 3,
                                                     max(.01, deadline - time.monotonic()), raw_git_entries)
            active_operation = None
            require(observed_updating, "Concurrent measurements missed the actual updating interval")
            stages["concurrent_update"] = {action: summary([row["elapsed_ms"] for row in concurrent
                                                             if row["arguments"]["action"] == action])
                                            for action in ("context", "impact")}
            stages["concurrent_update"]["states"] = sorted({row["decoded"]["state"] for row in concurrent})
            stages["concurrent_update"]["sampling_interval_ms"] = 250
            stages["concurrent_update"]["scope"] = "paired queries throughout the whole native update, including admission and publication"
            rows.extend(concurrent)
            stages["persistent_mcp_memory"] = mcp_memory.close()
        # The one clean rebuild validates every semantic row, including the FTS documents.
        fresh = base / "fresh-final.sqlite3"
        log("fresh-rebuild", files=count)
        stages["fresh"] = finish_index(start_index(fixture, fresh), fixture, "fresh", count,
                                        generation["generated"]["rust_files"], timeout, raw_git_entries)
        original = semantic_snapshot(fixture.db, fixture.project_id)
        rebuilt = semantic_snapshot(fresh, fixture.project_id)
        require(original == rebuilt, "Incremental routes, symbols, relationships or FTS differ from clean rebuild")
        stages["fresh_equivalence"] = {"passed": True, "tables": original}
        stages["enumeration"] = {
            "final_publication_progress_total": {label: stages[label]["result"]["progress"]["total"]
                                                  for label in ("initial", "unchanged", "three_changed", "fresh")},
            "raw_git_entries_by_pass": {label: stages[label]["result"]["enumerated_files"]
                                         for label in ("initial", "unchanged", "three_changed", "fresh")},
            "independent_git_raw_entry_count": raw_git_entries,
            "scope": "nonempty raw ls-files entries before policy filters; progress.total is publication work and is not an enumeration/read counter"}
        budget = token_budget(tokenizer, rows)
        result = {"files": count, "generation": generation, "stages": stages, "budget": budget,
                  "database_bytes": database_sizes(fixture.db), "fresh_database_bytes": database_sizes(fresh),
                  "latency_target_passed": all(value["target_passed"] for value in stages["ready"].values()),
                  "budget_target_passed": budget["token_target_passed"] and budget["mcp_limit_passed"],
                  "functional_passed": True, "model_calls": 0}
        write(base / "responses.json", rows)
        write(base / "result.json", result)
        return result
    finally:
        if active_operation is not None:
            process, monitor, _ = active_operation
            if process.poll() is None:
                process.kill()
                process.wait(timeout=10)
            monitor.close()
        write(base / "partial-stages.json", stages)
        stopped = fixture.stop()
        write(base / "cleanup.json", {"worker": stopped, "owned_mcp_closed": True})


def benchmark(args):
    args.artifacts = args.artifacts.resolve(strict=True)
    binary = (args.binary or DEFAULT_BINARY).resolve(strict=True)
    tokenizer = (args.tokenizer or ROOT / "target/release/examples/memory-token-counts.exe").resolve(strict=True)
    require(args.samples >= 100, "Phase 6 requires at least 100 queries per action")
    original_binary = binary
    frozen = args.artifacts / "candidate"
    frozen.mkdir()
    for path in (binary, tokenizer):
        shutil.copy2(path, frozen / path.name)
        require(sha256(path.read_bytes()).digest() == sha256((frozen / path.name).read_bytes()).digest(),
                "Candidate changed while freezing the benchmark")
    binary, tokenizer = frozen / binary.name, frozen / tokenizer.name
    env = safe_mock_environment(args.artifacts, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    source = {"binary": str(binary), "source_binary": str(original_binary),
              "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
              "machine": platform.platform(), "processor": platform.processor(), "logical_processors": os.cpu_count(),
              "python": platform.python_version(), "samples_per_action": args.samples,
              "method": "one initial index, ready persistent MCP, unchanged/3 edits, one clean rebuild per scale",
              "source_sha256": {str(path.relative_to(ROOT)): sha256(path.read_bytes()).hexdigest()
                                for path in (Path(__file__), Path(__file__).with_name("codebase.py"),
                                             ROOT / "tests/memory_codebase_incremental.py", ROOT / "tests/memory_protocol.py",
                                             ROOT / "src/memory/branches.rs", ROOT / "src/memory/codebase.rs",
                                             ROOT / "src/memory/codebase_incremental.rs", ROOT / "src/memory/codebase_context.rs",
                                             ROOT / "examples/memory-token-counts.rs")}}
    write(args.artifacts / "source.json", source)
    results = []
    started = time.monotonic()
    try:
        for count in args.sizes:
            results.append(scale_case(binary, tokenizer, args.artifacts / f"files-{count}", count, args.samples, env))
            write(args.artifacts / "partial-results.json", results)
        report = {"suite": "codebase_phase6_scale", **source, "sizes": args.sizes, "results": results,
                  "functional_passed": all(row["functional_passed"] for row in results),
                  "latency_target_passed": all(row["latency_target_passed"] for row in results),
                  "budget_target_passed": all(row["budget_target_passed"] for row in results),
                  "elapsed_seconds": round(time.monotonic() - started, 4)}
        report["passed"] = report["functional_passed"] and report["latency_target_passed"] and report["budget_target_passed"]
        write(args.artifacts / "summary.json", report)
        log("complete", passed=report["passed"], elapsed_seconds=report["elapsed_seconds"])
        return report
    except BaseException as error:
        write(args.artifacts / "failure.json", {"error": str(error), "type": type(error).__name__,
                                               "elapsed_seconds": round(time.monotonic() - started, 4)})
        raise


def self_check():
    require(summary(list(range(1, 101)))["p95_ms"] == 95, "Wrong p95 rank")
    leaves = [f"src/area_{index % 3:03d}/item_{index:06d}.rs" for index in range(125)]
    cases = query_cases(leaves, 100)
    require(len(cases["context"]) == len(cases["impact"]) == 100, "Wrong query sample size")
    require(len({row["category"] for row in cases["context"]}) == 5, "Missing query variety")
    try:
        query_cases(leaves, 99)
    except AssertionError:
        pass
    else:
        raise AssertionError("Accepted too few queries")
    class FailedClient:
        last_reply_bytes = 99
        def call_result(self, *args, **kwargs):
            return {"isError": True, "content": [{"type": "text", "text": "synthetic failure"}]}
    with tempfile.TemporaryDirectory(prefix="codebase-scale-ledger-") as temporary:
        ledger = Path(temporary) / "failed.jsonl"
        try:
            measured_call(FailedClient(), Path(temporary), cases["context"][0], ledger=ledger)
        except AssertionError:
            failure = json.loads(ledger.read_text())
            require(failure["result"]["isError"] and "error" in failure, "Failed response was lost")
        else:
            raise AssertionError("A failed MCP response was accepted")
    return {"passed": True, "checks": ["nearest_rank_p95", "distinct_100_queries_per_action",
                                         "five_context_categories", "reject_insufficient_samples",
                                         "failed_reply_preserved_and_rejected"]}


def profile_queries(binary, fixture_base, artifacts):
    """Read-only Git Trace2 diagnosis, excluded from qualification timings."""
    artifacts.mkdir(parents=True, exist_ok=False)
    env = safe_mock_environment(artifacts, 1)
    trace = artifacts / "git-trace2.jsonl"
    env.update(GIT_CONFIG_NOSYSTEM="1")
    # Trace2 initializes before local config, using only this disposable HOME.
    (artifacts / ".gitconfig").write_text('[trace2]\n\teventTarget = ' + trace.as_posix() + '\n', encoding="utf-8")
    subprocess.run(["git", "-C", str(fixture_base / "repo"), "rev-parse", "--verify", "HEAD"],
                   env=env, capture_output=True, check=True)
    require(trace.exists() and trace.stat().st_size > 0, "Git Trace2 positive control did not record events")
    (artifacts / "git-trace2-control.jsonl").write_bytes(trace.read_bytes())
    trace.write_text("", encoding="utf-8")
    leaves = [row["path"] for row in map(json.loads, (fixture_base / "files.jsonl").read_text().splitlines())
              if Path(row["path"]).name.startswith("item_")]
    cases = query_cases(leaves, 100)
    rows = []
    with McpClient(binary, fixture_base / "memory.sqlite3", fixture_base / "repo",
                   require_host_scope=True, env=env) as client:
        for action in ("context", "impact"):
            for case in cases[action][:5]:
                before = time.time()
                row = measured_call(client, fixture_base / "repo", case)
                row.update(start_unix=before, end_unix=time.time())
                rows.append(row)
    write(artifacts / "responses.json", rows)
    return {"trace": str(trace), "responses": str(artifacts / "responses.json"),
            "samples": len(rows), "qualification": False, "trace_positive_control": True,
            "native_git_start_events": sum(json.loads(line).get("event") == "start"
                                            for line in trace.read_text().splitlines())}


def ready_only(binary, tokenizer, fixture_base, artifacts):
    """Preserve every baseline sample without repeating an existing index."""
    artifacts.mkdir(parents=True, exist_ok=False)
    env = safe_mock_environment(artifacts, 1)
    leaves = [row["path"] for row in map(json.loads, (fixture_base / "files.jsonl").read_text().splitlines())
              if Path(row["path"]).name.startswith("item_")]
    cases = query_cases(leaves, 100)
    rows, timings = [], {}
    startup = time.perf_counter()
    with McpClient(binary, fixture_base / "memory.sqlite3", fixture_base / "repo",
                   require_host_scope=True, env=env) as client:
        initialized = (time.perf_counter() - startup) * 1000
        for action in ("context", "impact"):
            sampled = [measured_call(client, fixture_base / "repo", case, ledger=artifacts / "responses.jsonl")
                       for case in cases[action]]
            rows.extend(sampled)
            timings[action] = summary([row["elapsed_ms"] for row in sampled])
            log("ready-only", action=action, **timings[action])
    budget = token_budget(tokenizer, rows)
    write(artifacts / "responses.json", rows)
    report = {"binary_sha256": sha256(binary.read_bytes()).hexdigest(), "timings": timings,
              "mcp_process_start_and_initialize_ms": initialized, "budget": budget,
              "fixture": str(fixture_base), "scale_gate": False, "owned_mcp_closed": True}
    write(artifacts / "result.json", report)
    return report
