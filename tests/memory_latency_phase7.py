"""Isolated Windows hook timings; exact commandWindows remains the acceptance metric."""

import argparse
from hashlib import sha256
import json
import math
import re
from pathlib import Path
import shutil
import sqlite3
from statistics import median
import subprocess
import time

from memory_e2e import safe_mock_environment
from memory_protocol import ROOT, McpClient, initialize_project, require
from memory_worker import json_command, worker_state


FROZEN_SHA = "1a796977652d58f5c40156e75dd9be518c1fcf4dd03e41662c1d6f981cbbf0f6"
DEFAULT_PACKAGE = ROOT / "target/memory-phase6/final-1a796977/package"
PRELOAD = r"""'use strict';
const started = process.uptime() * 1000;
const fs = require('node:fs'), crypto = require('node:crypto');
const cp = require('node:child_process');
const now = () => Number(process.hrtime.bigint()) / 1e6;
const metrics = {node_uptime_at_preload_ms: started, integrity_io_hash_ms: 0,
  stage_fs_ms: 0, integrity_calls: 0, bytes_read: 0, copies: 0};
for (const name of ['statSync', 'openSync', 'readSync', 'closeSync']) {
  const original = fs[name];
  fs[name] = function(...args) { const t = now(); try {
    const result = original.apply(this, args);
    if (name === 'readSync') metrics.bytes_read += result;
    return result;
  } finally { metrics.integrity_io_hash_ms += now() - t; metrics.integrity_calls++; } };
}
for (const name of ['mkdirSync', 'mkdtempSync', 'copyFileSync', 'renameSync', 'rmSync', 'linkSync', 'unlinkSync']) {
  const original = fs[name];
  fs[name] = function(...args) { const t = now(); try {
    if (name === 'copyFileSync') metrics.copies++;
    return original.apply(this, args);
  } finally { metrics.stage_fs_ms += now() - t; } };
}
const hash = crypto.createHash;
crypto.createHash = function(...args) {
  const value = hash.apply(this, args);
  for (const name of ['update', 'digest']) {
    const original = value[name];
    value[name] = function(...args) { const t = now(); try {
      return original.apply(this, args);
    } finally { metrics.integrity_io_hash_ms += now() - t; } };
  }
  return value;
};
const spawn = cp.spawn;
cp.spawn = function(...args) {
  metrics.node_uptime_before_rust_spawn_ms = process.uptime() * 1000;
  const t = now(), child = spawn.apply(this, args);
  child.once('spawn', () => { metrics.child_spawn_event_ms = now() - t; });
  child.once('exit', () => { metrics.rust_child_lifetime_ms = now() - t; });
  return child;
};
process.once('exit', () => {
  metrics.node_uptime_at_exit_ms = process.uptime() * 1000;
  fs.writeFileSync(process.env.MEMORY_LATENCY_PROFILE, JSON.stringify(metrics));
});
"""


def summary(values):
    return {"samples": len(values), "p50_ms": round(median(values), 3),
            "p95_ms": round(sorted(values)[math.ceil(len(values) * .95) - 1], 3),
            "values_ms": [round(value, 3) for value in values]}


def run(args, project, env, event=None, expected_memory=None, expected_mode="query"):
    started = time.perf_counter()
    completed = subprocess.run([str(value) for value in args], cwd=project, env=env,
                               input=json.dumps(event, ensure_ascii=False) if event else None,
                               capture_output=True, text=True, encoding="utf-8",
                               errors="replace", timeout=12)
    elapsed = (time.perf_counter() - started) * 1000
    require(completed.returncode == 0, f"Latency subprocess failed: {completed.stderr[-1000:]}")
    if event:
        payload = json.loads(completed.stdout)
        if expected_memory is None:
            require(payload == {}, "Empty fixture emitted unexpected hook context")
        else:
            context = payload.get("hookSpecificOutput", {}).get("additionalContext", "")
            match = re.search(r"<codex-memory-context>\s*(.*?)\s*</codex-memory-context>", context, re.S)
            require(match, "Populated hook did not deliver native additionalContext")
            envelope = json.loads(match.group(1))
            require(envelope["mode"] == expected_mode, "Populated hook returned the wrong context mode")
            rows = [row for row in envelope["memories"] if row["id"] == expected_memory["id"]]
            require(len(rows) == 1, "Populated hook did not select the MCP fixture")
            if expected_mode == "index":
                require(rows[0]["title"] == expected_memory["title"] and all("text" not in row and "excerpt" not in row for row in envelope["memories"]), "Startup index changed or exposed the Unicode body")
            else:
                require(rows[0].get("text") == expected_memory["text"], "Populated detail differs from the exact MCP Unicode fixture")
            require(math.ceil(len(context) / 3) <= (300 if expected_mode == "index" else 1200), "Populated context exceeded its configured budget")
        require(not completed.stderr.strip(), f"Hook failed open: {completed.stderr[-1000:]}")
    return elapsed


def verify_inline(binary, database, project, env, runtime, meta, probes):
    text = "Acuerdo citrino Unicode: limón 🧪 漢字; bytes exactos."
    saved = json_command(binary, database, project, "save", env=env,
                         input_data={"kind": "decision", "title": "Acuerdo citrino Unicode", "text": text})["memory"]
    proofs = []
    for label, args in probes:
        session = "unicode-" + label
        event = {"hook_event_name": "UserPromptSubmit", "session_id": session, "turn_id": session,
                 "cwd": str(project), "prompt": "Recuerda el acuerdo citrino Unicode: limón 🧪 漢字."}
        started = time.perf_counter()
        result = subprocess.run([str(value) for value in args], cwd=project, env=env, input=json.dumps(event, ensure_ascii=False),
                                capture_output=True, text=True, encoding="utf-8", errors="strict", timeout=12)
        elapsed = (time.perf_counter() - started) * 1000
        require(result.returncode == 0 and not result.stderr.strip() and elapsed <= 2000, "Unicode hook failed or exceeded 2s")
        context = json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"]
        payload = json.loads(re.search(r"<codex-memory-context>\s*(.*?)\s*</codex-memory-context>", context, re.S).group(1))
        require(any(row.get("text") == text and row["id"] == saved["id"] for row in payload["memories"]), "Unicode output changed")
        with sqlite3.connect(database) as connection:
            body = connection.execute("SELECT body FROM capture_events WHERE session_id=?", (session,)).fetchone()[0]
            detail = connection.execute("SELECT detail FROM context_deliveries WHERE session_id=? AND memory_id=?", (session, saved["id"])).fetchone()[0]
        require("limón 🧪 漢字" in json.dumps(json.loads(body), ensure_ascii=False) and detail == 1, "Unicode capture/detail ledger failed")
        proofs.append({"variant": label, "unicode_input_output_and_ledger": True, "elapsed_ms": round(elapsed, 3)})
    with sqlite3.connect(database) as connection:
        before = connection.execute("SELECT COUNT(*) FROM capture_events").fetchone()[0]
    for name in ["codex-memory.exe", meta["relay_file"]]:
        target = runtime / name
        original = target.read_bytes()
        try:
            target.write_bytes(bytes([original[0] ^ 1]) + original[1:])
            for label, args in probes:
                event = {"hook_event_name": "SessionStart", "session_id": "tamper-" + label + "-" + name, "cwd": str(project), "source": "startup"}
                result = subprocess.run([str(value) for value in args], cwd=project, env=env, input=json.dumps(event),
                                        capture_output=True, text=True, encoding="utf-8", timeout=12)
                require(result.returncode == 0 and json.loads(result.stdout) == {} and result.stderr.strip(), "Integrity corruption was not rejected")
                proofs.append({"variant": label, "tampered_file": name, "rejected": True})
        finally:
            target.write_bytes(original)
    with sqlite3.connect(database) as connection:
        require(connection.execute("SELECT COUNT(*) FROM capture_events").fetchone()[0] == before, "Tampered runtime captured an event")
    return proofs


def benchmark(package, base, samples, deploy_samples, profile_samples, expected_sha=FROZEN_SHA, inline=False, reflection=False, populated=False):
    require(samples >= 8 and deploy_samples >= 4 and profile_samples >= 2, "Insufficient timing samples")
    require(not (inline and populated), "Keep inline diagnostics and populated acceptance in separate runs")
    base.mkdir(parents=True, exist_ok=False)
    frozen = base / "package"
    shutil.copytree(package, frozen)
    original_ps1_sha = sha256((frozen / "bin/codex-memory.ps1").read_bytes()).hexdigest()
    if reflection:
        require(inline, "Reflection candidate requires --compare-inline")
        launcher = frozen / "bin/codex-memory.ps1"
        source = launcher.read_text(encoding="utf-8")
        previous = "    $taskTypes = @(Add-Type -Path $taskRuntimeRelay -PassThru)\n    $taskHasRelay = $false\n    foreach ($taskType in $taskTypes) { if ($taskType.FullName -eq 'CodexMemory.RawProcessRelay') { $taskHasRelay = $true; break } }"
        replacement = "    $taskRelayAssembly = [Reflection.Assembly]::LoadFrom($taskRuntimeRelay)\n    $taskHasRelay = $null -ne $taskRelayAssembly.GetType('CodexMemory.RawProcessRelay',$false,$false)"
        require(source.count(previous) == 1, "Unexpected PS1 candidate source")
        launcher.write_text(source.replace(previous, replacement), encoding="utf-8")
    metadata = json.loads((frozen / "bin/runtime.json").read_bytes())
    require(metadata["sha256"] == expected_sha, "Unexpected frozen runtime")
    runtime_id = metadata["version"] + "-" + metadata["sha256"][:16]
    bundled = frozen / "bin/runtime" / runtime_id
    binary = bundled / "codex-memory.exe"
    require(sha256(binary.read_bytes()).hexdigest() == expected_sha, "Frozen executable hash mismatch")
    relay = bundled / metadata["relay_file"]
    require(sha256(relay.read_bytes()).hexdigest() == metadata["relay_sha256"], "Frozen relay hash mismatch")
    command = json.loads((frozen / "hooks/hooks.json").read_bytes())["hooks"]["SessionStart"][0]["hooks"][0]["commandWindows"]
    require(command == 'node.exe "$env:PLUGIN_ROOT/bin/codex-memory.cjs" hook', "Frozen commandWindows changed")
    powershell, node = shutil.which("pwsh"), shutil.which("node.exe")
    require(powershell and node, "PowerShell 7 and Node are required")
    project = base / "project"
    initialize_project(project)
    preload = base / "profile-preload.cjs"
    preload.write_text(PRELOAD, encoding="utf-8")
    event_count = {}
    environments = {}
    memory_seed = None
    seeds = {}
    expected_deliveries = {}

    def fixture(name, preinstall):
        directory = base / name
        directory.mkdir()
        env = safe_mock_environment(directory, 1)
        database = directory / "memory.sqlite3"
        env.update(CODEX_MEMORY_DB=str(database), PLUGIN_ROOT=str(frozen), CODEX_MEMORY_CAPTURE="1",
                   CODEX_MEMORY_OBSERVER="", CODEX_MEMORY_WORKER_BACKGROUND="")
        stopped = json_command(binary, database, project, "worker", "stop", env=env)
        require(not worker_state(stopped)["running"], "Fixture worker unexpectedly running")
        event_count[name] = 0
        expected_deliveries[name] = {"index": 0, "detail": 0}
        environments[name] = (env, database)
        hook(name, [binary, "--project", project, "hook"], "prepare")
        runtime = Path(env["CODEX_HOME"]) / "memory/codex-memory/runtimes" / runtime_id
        if preinstall:
            shutil.copytree(bundled, runtime)
        return env, runtime

    def hook(name, args, label, env_override=None):
        env = environments[name][0]
        expected = seeds.get(name)
        mode = "index" if "index" in label else "query"
        detail = expected is not None and mode == "query"
        event = {"hook_event_name": "UserPromptSubmit" if detail else "SessionStart", "session_id": f"phase7-{name}-{label}-{event_count[name]}",
                 "cwd": str(project), **({"prompt": "Recuerda el acuerdo sintético latencia citrino.", "turn_id": f"turn-{event_count[name]}"} if detail else {"source": "startup"})}
        elapsed = run(args, project, env_override or env, event, expected, mode)
        event_count[name] += 1
        if expected:
            expected_deliveries[name]["detail" if detail else "index"] += 1
        return elapsed

    def seed(name):
        fixture_env, db = environments[name]
        with McpClient(binary, db, project, env=fixture_env) as client:
            seeds[name] = client.call("memory_save", {"kind": "decision", "title": "Acuerdo sintético latencia citrino",
                                     "text": "Acordamos persistencia citrino con SQLite WAL. Comprobante Unicode limón 🧪 漢字."}, session="phase7-populated-mcp-save")["memory"]
        return seeds[name]

    env, runtime = fixture("preinstalled", True)
    if populated:
        memory_seed = seed("preinstalled")
    shell_prefix = [powershell, "-NoProfile", "-NonInteractive", "-Command"]
    exact = shell_prefix + [command]
    timings = {"exact_command_windows_preinstalled": [], "exact_command_windows_first_deploy": [],
               "powershell_startup_empty": [], "node_startup_empty": [], "powershell_node_empty": [],
               "node_bootstrap_preinstalled": [], "native_rust_hook_process_cold": []}
    # Alternate component order; every hook uses a fresh session and durable event.
    probes = [("exact_command_windows_preinstalled", exact),
              ("node_bootstrap_preinstalled", [node, frozen / "bin/codex-memory.cjs", "hook"]),
              ("native_rust_hook_process_cold", [runtime / "codex-memory.exe", "--project", project, "hook"])]
    if inline:
        timings = {"exact_command_windows_preinstalled": [], "candidate_inline_powershell": [],
                   "powershell_startup_empty": [], "powershell_load_precompiled_relay": []}
        probes = [("exact_command_windows_preinstalled", exact),
                  ("candidate_inline_powershell", shell_prefix + ['& "$env:PLUGIN_ROOT/bin/codex-memory.ps1" hook'])]
        env["MEMORY_LATENCY_RELAY"] = str(runtime / metadata["relay_file"])
    elif populated:
        timings = {"exact_command_windows_preinstalled": [], "exact_command_windows_startup_index": [],
                   "exact_command_windows_first_deploy": [], "exact_command_windows_first_deploy_index": []}
        probes = [("exact_command_windows_startup_index", exact), ("exact_command_windows_preinstalled", exact)]
    for number in range(samples):
        for label, args in probes[::1 if number % 2 == 0 else -1]:
            elapsed = hook("preinstalled", args, label)
            timings[label].append(elapsed)
            (base / "timings.partial.json").write_text(json.dumps(timings, indent=2) + "\n", encoding="utf-8")
            require(not inline or elapsed <= 2000, f"{label} exceeded the unchanged 2s hook budget: {elapsed:.3f}ms")
        controls = [("powershell_startup_empty", shell_prefix + ["$null = 1"]),
                            ("node_startup_empty", [node, "-e", "void 0"]),
                            ("powershell_node_empty", shell_prefix + ["node.exe -e 'void 0'"])]
        if inline:
            load_relay = "[Reflection.Assembly]::LoadFrom($env:MEMORY_LATENCY_RELAY) | Out-Null" if reflection else "Add-Type -Path $env:MEMORY_LATENCY_RELAY | Out-Null"
            controls = [("powershell_startup_empty", shell_prefix + ["$null = 1"]),
                        ("powershell_load_precompiled_relay", shell_prefix + [load_relay])]
        elif populated:
            controls = []
        for label, args in controls:
            timings[label].append(run(args, project, env))
        (base / "timings.partial.json").write_text(json.dumps(timings, indent=2) + "\n", encoding="utf-8")
        print(f"preinstalled {number + 1}/{samples}", flush=True)
    for number in range(0 if inline or populated else deploy_samples):
        name = f"deploy-{number}"
        fixture(name, False)
        timings["exact_command_windows_first_deploy"].append(hook(name, exact, "exact"))
        (base / "timings.partial.json").write_text(json.dumps(timings, indent=2) + "\n", encoding="utf-8")
        print(f"first-deploy {number + 1}/{deploy_samples}", flush=True)
    if populated:
        for number in range(deploy_samples):
            for kind in ["index", "detail"]:
                name = f"deploy-{kind}-{number}"
                fixture(name, False)
                seed(name)
                label = "exact_command_windows_first_deploy_index" if kind == "index" else "exact_command_windows_first_deploy"
                timings[label].append(hook(name, exact, label))
            (base / "timings.partial.json").write_text(json.dumps(timings, indent=2) + "\n", encoding="utf-8")
            print(f"populated first-deploy pair {number + 1}/{deploy_samples}", flush=True)

    profiles = {} if inline or populated else {"preinstalled": [], "first_deploy": []}
    for kind in profiles:
        for number in range(profile_samples):
            name = f"profile-{kind}-{number}"
            profile_env, _ = fixture(name, kind == "preinstalled")
            profile_path = base / name / "node-profile.json"
            instrumented_env = {**profile_env, "NODE_OPTIONS": '--require="' + preload.as_posix() + '"',
                                "MEMORY_LATENCY_PROFILE": str(profile_path)}
            elapsed = hook(name, exact, "instrumented", instrumented_env)
            value = json.loads(profile_path.read_bytes())
            value["instrumented_exact_command_windows_ms"] = elapsed
            require(value["bytes_read"] > binary.stat().st_size, "Profiler did not observe integrity reads")
            require(value["copies"] == (0 if kind == "preinstalled" else 2), "Unexpected staging path")
            profiles[kind].append(value)
    proofs = []
    functional = None
    if inline:
        functional = verify_inline(binary, database=environments["preinstalled"][1], project=project,
                                   env=env, runtime=runtime, meta=metadata, probes=probes)
        event_count["preinstalled"] += 2
    for name, (fixture_env, database) in environments.items():
        with sqlite3.connect(f"file:{database.as_posix()}?mode=ro", uri=True) as connection:
            actual = connection.execute("SELECT COUNT(*) FROM capture_events").fetchone()[0]
            sessions = connection.execute("SELECT COUNT(*) FROM context_sessions").fetchone()[0]
            if populated:
                delivered = dict(connection.execute("SELECT detail,COUNT(*) FROM context_deliveries WHERE memory_id=? GROUP BY detail", (seeds[name]["id"],)))
                require(delivered.get(0, 0) == expected_deliveries[name]["index"] and delivered.get(1, 0) == expected_deliveries[name]["detail"], "A populated sample lacks its durable index/detail ledger")
        require(actual == event_count[name] and sessions == actual, f"Durability mismatch in {name}")
        state = worker_state(json_command(binary, database, project, "worker", "status", env=fixture_env))
        require(not state["running"] and not state.get("lock_held", False), "Fixture left a worker")
        proofs.append({"fixture": name, "durable_capture_events": actual, "context_sessions": sessions,
                       "worker_running": False, "worker_lock_held": False})
    results = {label: summary(values) for label, values in timings.items()}
    report = {"suite": "memory_latency_phase7_baseline", "passed": True, "provider": "none",
              "frozen_binary_sha256": expected_sha,
              "bootstrap_sha256": sha256((frozen / "bin/codex-memory.cjs").read_bytes()).hexdigest(),
              "command_windows": command, "powershell_executable": powershell, "node_executable": node,
              "node_version": subprocess.check_output([node, "--version"], text=True).strip(),
              "acceptance_metric": "exact_command_windows_preinstalled", "cold_target_p95_ms": 750,
              "cold_target_passed": results["exact_command_windows_preinstalled"]["p95_ms"] <= 750,
              "timings": results, "diagnostic_profiles": profiles, "durability_proofs": proofs,
              "percentile_method": "p50 sample median; p95 nearest rank",
              "conditions": {"runtime_preinstalled": "Copied before timing; full bootstrap verification remains enabled",
                             "first_deploy": "Fresh isolated CODEX_HOME runtime directory; prepared empty database",
                             "database": "Prepared empty memory/context schemas, worker persistently disabled",
                             "diagnostic_profiles": "Each profile uses a fresh runtime path, including first execution of the preinstalled copy",
                             "cold": "Fresh processes; filesystem/OS cache not flushed", "command_windows_unchanged": True},
              "limitations": ["Component test, not the complete native Codex dispatcher or desktop latency.",
                              "First deployment and preinstalled process cold are reported separately.",
                              "Preload profiles instrument filesystem/hash functions and add diagnostic overhead; they never replace the acceptance metric.",
                              "Rust child lifetime includes process creation and hook work; direct native runs estimate that component separately.",
                              "No inference, tokens, semantic quality or savings measured."]}
    if inline:
        report["suite"] = "memory_latency_inline_candidate"
        report["inline_candidate_command"] = '& "$env:PLUGIN_ROOT/bin/codex-memory.ps1" hook'
        report["candidate_promoted"] = False
        report["reflection_candidate"] = reflection
        report["ps1_baseline_sha256"] = original_ps1_sha
        report["relay_loading_method"] = "Reflection.Assembly.LoadFrom" if reflection else "Add-Type"
        report["inline_functional_proofs"] = functional
        report["conditions"]["first_deploy"] = "Not sampled in the inline comparison"
        report["bootstrap_powershell_sha256"] = sha256((frozen / "bin/codex-memory.ps1").read_bytes()).hexdigest()
    if populated:
        report["suite"] = "memory_latency_populated_context"
        report["populated_fixture"] = {"saved_via": "McpClient.memory_save", "memory_id": memory_seed["id"],
                                       "text_sha256": sha256(memory_seed["text"].encode()).hexdigest(),
                                       "fixtures": len(seeds), "index_deliveries_verified": sum(x["index"] for x in expected_deliveries.values()),
                                       "detail_deliveries_verified": sum(x["detail"] for x in expected_deliveries.values())}
        report["conditions"]["database"] = "One identical synthetic decision per isolated DB saved through MCP; timed SessionStart must emit its title-only index and UserPromptSubmit its exact Unicode detail"
        report["conditions"]["diagnostic_profiles"] = "Not run for the populated acceptance case"
        report["cold_target_passed"] = all(value["p95_ms"] <= 750 for value in results.values())
    (base / "result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument("--expected-sha", default=FROZEN_SHA)
    parser.add_argument("--compare-inline", action="store_true")
    parser.add_argument("--reflection-candidate", action="store_true")
    parser.add_argument("--populated", action="store_true")
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=20)
    parser.add_argument("--deploy-samples", type=int, default=8)
    parser.add_argument("--profile-samples", type=int, default=4)
    args = parser.parse_args()
    require(summary([1, 2, 3, 4])["p95_ms"] == 4, "Nearest-rank percentile self-check failed")
    try:
        report = benchmark(args.package.resolve(strict=True), args.artifacts.resolve(), args.samples,
                           args.deploy_samples, args.profile_samples, args.expected_sha, args.compare_inline, args.reflection_candidate, args.populated)
    except Exception as error:
        if args.artifacts.is_dir():
            (args.artifacts / "failure.json").write_text(json.dumps({"passed": False, "error": str(error)}, indent=2) + "\n", encoding="utf-8")
        raise
    print(json.dumps({"passed": report["passed"], "cold_target_passed": report["cold_target_passed"],
                      "timings": report["timings"]}, indent=2))


if __name__ == "__main__":
    main()
