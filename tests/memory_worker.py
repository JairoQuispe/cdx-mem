"""Exercise the real capture worker, including a process killed after a durable claim.

No provider is enabled. Expiry checks use explicitly labelled timestamp fixtures;
the crash check kills a verified live worker and does not simulate a crash with SQL.
"""

import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
from hashlib import sha256
import json
import os
from pathlib import Path
import math
from statistics import median
import sqlite3
import subprocess
import tempfile
import time

from memory_protocol import DEFAULT_BINARY, ROOT, McpClient, decode_result, initialize_project, require
from memory_e2e import safe_mock_environment


def json_command(binary, database, project, *arguments, input_data=None, env=None, timeout=12):
    result = subprocess.run([str(binary), "--db", str(database), "--project", str(project), *arguments],
                            input=json.dumps(input_data, ensure_ascii=False) if input_data is not None else None,
                            capture_output=True, text=True, encoding="utf-8", errors="replace",
                            cwd=project, env=env, timeout=timeout)
    require(result.returncode == 0, f"Memory command failed ({arguments}): {result.stderr[-1000:]}")
    return json.loads(result.stdout)


def worker_state(value):
    if isinstance(value, dict) and "state" in value and "running" in value:
        return value
    for key in ("worker", "status"):
        if isinstance(value.get(key), dict) and "state" in value[key]:
            return value[key]
    raise AssertionError("Expected a serialized WorkerStatus")


def capture_value(value, key):
    if key in value:
        return value[key]
    if isinstance(value.get("capture"), dict) and key in value["capture"]:
        return value["capture"][key]
    raise AssertionError(f"Missing capture response field {key}")


def wait_until(check, label, seconds=20):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.12)
    raise AssertionError(f"Timed out waiting for {label}")


def fixture_events(project, session, label):
    common = {"session_id": session, "cwd": str(project)}
    turn = {**common, "turn_id": session + "-turn"}
    return [
        {**common, "hook_event_name": "SessionStart", "source": "startup"},
        {**turn, "hook_event_name": "UserPromptSubmit", "prompt": f"Decidimos usar SQLite WAL para {label}."},
        {**turn, "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_use_id": session + "-tool",
         "tool_input": {"command": "Write-Error -Message SYNTHETIC_VISIBLE_FAILURE"},
         "tool_response": {"exit_code": 7, "output": f"SYNTHETIC_VISIBLE_FAILURE_{label}"}},
        {**turn, "hook_event_name": "Stop", "stop_hook_active": False,
         "last_assistant_message": f"VISIBLE_FINAL_{label}: usar SQLite WAL con un worker local."},
        {**common, "hook_event_name": "SessionEnd", "reason": "other"},
    ]


def terminate_verified_worker(binary, record):
    """Use a stable Windows process handle and verify image plus creation time."""
    require(os.name == "nt", "This process-identity test currently targets Windows")
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    kernel.QueryFullProcessImageNameW.argtypes = (wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD))
    kernel.GetProcessTimes.argtypes = (wintypes.HANDLE, ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME),
                                      ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME))
    kernel.TerminateProcess.argtypes = (wintypes.HANDLE, wintypes.UINT)
    kernel.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    handle = kernel.OpenProcess(0x1000 | 0x0001 | 0x00100000, False, record["pid"])
    require(handle, "Cannot open the fixture worker process")
    try:
        image, size = ctypes.create_unicode_buffer(32768), wintypes.DWORD(32768)
        require(kernel.QueryFullProcessImageNameW(handle, 0, image, ctypes.byref(size)), "Cannot verify the worker executable")
        require(os.path.normcase(str(Path(image.value).resolve())) == os.path.normcase(str(binary.resolve())),
                "Worker PID points to a different executable")
        created, exited, system, user = (wintypes.FILETIME() for _ in range(4))
        require(kernel.GetProcessTimes(handle, ctypes.byref(created), ctypes.byref(exited), ctypes.byref(system), ctypes.byref(user)),
                "Cannot verify the worker creation time")
        birth = (created.dwHighDateTime << 32) | created.dwLowDateTime
        require(birth == record["birth"], "Worker PID has been reused")
        require(kernel.TerminateProcess(handle, 99), "Could not terminate the verified fixture worker")
        require(kernel.WaitForSingleObject(handle, 5000) == 0, "Fixture worker did not terminate")
    finally:
        kernel.CloseHandle(handle)


def verify(binary, base):
    project = base / "project"
    initialize_project(project)
    database = base / "memory.sqlite3"
    call = lambda *args, **kwargs: json_command(binary, database, project, *args, **kwargs)
    status = lambda: worker_state(call("worker", "status"))
    idle_env = {**os.environ, "CDX_MEM_WORKER_TEST_IDLE_MS": "300"}
    barrier = base / "after-claim.json"
    pause_env = {**idle_env, "CDX_MEM_WORKER_TEST_PAUSE_AFTER_CLAIM_MS": "30000",
                 "CDX_MEM_WORKER_TEST_BARRIER": str(barrier)}
    evidence = {}
    try:
        disabled = worker_state(call("worker", "stop"))
        require(not disabled["enabled"] and not disabled["running"], "Explicit stop is not durable")
        sources = fixture_events(project, "worker-session-a", "A") + fixture_events(project, "worker-session-b", "B")
        for event in sources:
            require(call("hook", input_data=event) == {}, "Capture hook returned model context unexpectedly")
        before_duplicate = capture_value(call("capture", "events", "--limit", "100"), "events")
        for event in (sources[2], sources[3]):
            call("hook", input_data=event)
        events = capture_value(call("capture", "events", "--limit", "100"), "events")
        require(len(events) == len(before_duplicate), "Duplicate delivery appended another event")
        require(len({row["id"] for row in events}) == len(events), "Capture event IDs are not unique")
        require(not status()["running"] and not status()["enabled"], "A hook restarted a manually disabled worker")
        expected_jobs = status()["capture"]["pending"]
        require(expected_jobs >= 2, "The two sessions did not seal durable jobs")
        (base / "seeded-events.json").write_text(json.dumps(events, ensure_ascii=False, indent=2), encoding="utf-8")

        started = worker_state(call("worker", "start", env=pause_env))
        require(started["running"] and started["process_identity_verified"], "Worker start was not verified")
        wait_until(lambda: barrier.exists(), "the real after-claim barrier")
        claimed = json.loads(barrier.read_text(encoding="utf-8"))
        require(claimed["phase"] == "capture_claimed" and claimed["worker_pid"] == started["worker"]["pid"],
                "The barrier does not belong to this worker")
        require(status()["capture"]["running"] >= 1, "No durable running job exists at the crash barrier")
        competing = worker_state(call("worker", "run", env=idle_env))
        require(competing["running"] and competing["worker"]["pid"] == started["worker"]["pid"],
                "A competing worker did not observe the original OS-lock owner")
        evidence["crashed_worker"] = started["worker"]
        terminate_verified_worker(binary, started["worker"])
        after_crash = status()
        require(not after_crash["running"] and not after_crash["lock_held"], "A dead process still owns the worker lock")
        require(after_crash["capture"]["running"] >= 1, "Killing the worker lost its durable claim")

        restarted = worker_state(call("worker", "start", env=idle_env))
        require(restarted["running"] and restarted["process_identity_verified"], "Restart did not acquire worker ownership")
        prepared = wait_until(lambda: (value if (value := status())["capture"]["pending"] == 0 and
                                      value["capture"]["running"] == 0 and value["capture"]["awaiting_provider"] >= 2 else None),
                              "expired-lease recovery and durable preparation")
        batches = capture_value(call("capture", "batches", "--limit", "100"), "batches")
        require(len({batch["job_id"] for batch in batches}) == len(batches), "A recovered job produced duplicate batches")
        require(len(batches) == expected_jobs and sum(batch["job_id"] == claimed["job_id"] for batch in batches) == 1,
                "The exact job claimed before the crash was lost or duplicated")
        with closing(sqlite3.connect(database)) as connection:
            attempts, state = connection.execute("SELECT attempts,state FROM capture_jobs WHERE id=?", (claimed["job_id"],)).fetchone()
        require(attempts >= 2 and state == "completed", "The interrupted lease was not reclaimed and completed")
        require(all(batch["state"] == "awaiting_provider" and batch["payload"]["context"]["captured_from"] == "visible_hooks"
                    for batch in batches), "The worker did not prepare visible-hook batches")
        serialized = json.dumps(batches, ensure_ascii=False)
        require("VISIBLE_FINAL_A" in serialized and "VISIBLE_FINAL_B" in serialized, "Prepared batches lost visible session content")
        require(not prepared["observer_enabled"] and not prepared["capture"]["observer_enabled"], "The phase-2 worker enabled a provider")
        require(call("status")["status"]["active"] == 0, "Capture preparation silently created semantic memories")
        (base / "prepared-batches.json").write_text(json.dumps(batches, ensure_ascii=False, indent=2), encoding="utf-8")
        last_idle_status = {}
        def idle_completed():
            value = status()
            last_idle_status.clear()
            last_idle_status.update(value)
            return value if not value["running"] and not value["lock_held"] else None
        try:
            idle = wait_until(idle_completed, "idle worker shutdown and OS-lock release", 20)
        finally:
            (base / "idle-shutdown-last-status.json").write_text(json.dumps(last_idle_status, indent=2), encoding="utf-8")
        require(idle["enabled"] and not idle["lock_held"], "Idle shutdown disabled capture or kept the OS lock")
        stopped = worker_state(call("worker", "stop"))
        require(not stopped["enabled"] and not stopped["running"], "Manual stop did not persist")

        # Explicit time fixtures, not a claim that five minutes or 24 hours elapsed.
        with closing(sqlite3.connect(database)) as connection, connection:
            past = int(time.time() * 1000) - 1
            connection.execute("UPDATE capture_jobs SET expires_at_ms=?", (past,))
            connection.execute("UPDATE capture_batches SET expires_at_ms=?", (past,))
            connection.execute("UPDATE capture_events SET expires_at_ms=?", (past,))
            connection.execute("UPDATE capture_clients SET expires_at_ms=?", (past,))
        call("worker", "start", env=idle_env)

        def retention_completed():
            with closing(sqlite3.connect(database)) as connection:
                remaining = connection.execute("SELECT COUNT(*) FROM capture_events WHERE content_cleared=0").fetchone()[0]
                job_payloads = connection.execute("SELECT COUNT(*) FROM capture_jobs WHERE payload!='{}' OR state!='expired'").fetchone()[0]
                batch_payloads = connection.execute("SELECT COUNT(*) FROM capture_batches WHERE payload!='{}' OR state!='expired'").fetchone()[0]
            return remaining == job_payloads == batch_payloads == 0

        wait_until(retention_completed, "expiry maintenance clearing retained fixture content")
        require(capture_value(call("capture", "events", "--limit", "100"), "events") == [], "Expired event content is still inspectable")
        require(capture_value(call("capture", "batches", "--limit", "100"), "batches") == [], "Expired batch content is still inspectable")
        evidence["capture_after_retention"] = status()["capture"]
        call("worker", "stop")

        lock_event = fixture_events(project, "locked-session", "LOCK")[1]
        with closing(sqlite3.connect(database, timeout=1)) as connection, connection:
            connection.execute("BEGIN IMMEDIATE")
            start = time.monotonic()
            require(call("hook", input_data=lock_event, timeout=5) == {}, "A storage lock changed hook behavior")
            evidence["locked_database_hook_ms"] = round((time.monotonic() - start) * 1000, 3)
            require(evidence["locked_database_hook_ms"] < 3000, "A locked database blocked a hook for too long")
            connection.rollback()
        blocker = base / "not-a-directory"
        blocker.write_text("fixture", encoding="utf-8")
        require(json_command(binary, blocker / "memory.sqlite3", project, "hook", input_data=lock_event) == {},
                "An unavailable storage path changed hook behavior")
        evidence["checks"] = ["manual_stop_survives_hooks", "two_sessions", "duplicate_delivery", "real_claim_barrier",
                              "verified_process_termination", "durable_running_claim_survives_crash", "lease_recovery",
                              "os_lock_singleton", "one_batch_per_job", "visible_content_preserved", "no_semantic_inference",
                              "idle_shutdown", "expiry_timestamp_fixture", "retention_content_clear", "locked_database_fail_open",
                              "unavailable_storage_fail_open"]
        report = {"suite": "memory_worker", "passed": True, "provider": "none", "observer_enabled": False,
                  "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "database": str(database), **evidence,
                  "limitations": ["Expiry uses explicit past-timestamp SQLite fixtures; no wall-clock wait for 24 hours.",
                                  "Disk-full was not portably forced; locked and unavailable storage were tested instead."]}
        (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        return report
    finally:
        try:
            cleanup = worker_state(call("worker", "stop", timeout=8))
            if cleanup["running"] and cleanup["process_identity_verified"]:
                terminate_verified_worker(binary, cleanup["worker"])
        except (OSError, AssertionError, subprocess.TimeoutExpired):
            pass


def measure_hooks(binary, base):
    """Internal MCP receiver diagnostics; excludes native dispatch and worker launch."""
    from memory_capture_e2e import review_product_hooks
    project = base / "project"
    initialize_project(project)
    database = base / "memory.sqlite3"
    package = ROOT / "plugins/cdx-mem"
    metadata_path = package / "bin/runtime.json"
    if metadata_path.is_file():
        metadata = json.loads(metadata_path.read_bytes())
        payload = package / "bin/runtime" / (metadata["version"] + "-" + metadata["sha256"][:16]) / "cdx-mem.exe"
    else:
        payload = package / "bin/cdx-mem.exe"
    require(sha256(binary.read_bytes()).digest() == sha256(payload.read_bytes()).digest(), "Stale benchmark package")
    configured = json.loads((package / "hooks/hooks.json").read_text())["hooks"]
    review_product_hooks(configured)
    hooks = [hook for entry in configured["SessionStart"] for hook in entry["hooks"]]
    require(len(hooks) == 1 and hooks[0]["type"] == "mcp_tool" and
            hooks[0]["server"] == "cdx_mem" and hooks[0]["tool"] == "hook_event",
            "The package must retain its single reviewed MCP hook")
    env = {**safe_mock_environment(base, 1), "CDX_MEM_DB": str(database), "PLUGIN_ROOT": str(package),
           "CDX_MEM_CAPTURE": "1", "CDX_MEM_OBSERVER": "", "CDX_MEM_WORKER_BACKGROUND": ""}
    json_command(binary, database, project, "worker", "stop", env=env)
    cold = []
    for number in range(8):
        event = {"hook_event_name": "SessionStart", "session_id": f"latency-cold-{number}", "cwd": str(project), "source": "startup"}
        started = time.perf_counter()
        with McpClient(binary, database, project, True, env=env) as client:
            result = client.request("tools/call", {"name": "hook_event", "arguments": {"event": event},
                                    "_meta": {"threadId": event["session_id"], "codex/sandbox-state": {"sandboxCwd": project.as_uri()}}})
            elapsed = (time.perf_counter() - started) * 1000
            require(decode_result(result) == {}, "Cold MCP hook failed")
            require(elapsed <= 5000, "Cold MCP hook exceeded the existing five-second component budget")
            cold.append(elapsed)
    warm = _measure_warm_mcp(binary, database, project, env)
    events = capture_value(json_command(binary, database, project, "capture", "events", "--limit", "100", env=env), "events")
    require(len(events) == len(cold) + len(warm), "A latency sample did not durably capture its event")
    summary = lambda values: {"samples": len(values), "p50_ms": round(median(values), 3),
                              "p95_ms": round(sorted(values)[math.ceil(len(values) * .95) - 1], 3), "values_ms": [round(x, 3) for x in values]}
    report = {"suite": "memory_hook_component_latency", "provider": "none", "passed": True,
              "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "transport": "internal_mcp_receiver", "tool": "hook_event",
              "configured_hook_transport": "mcp_tool", "qualifies_native_handler_latency": False,
              "hook_event_name": "SessionStart",
              "cold_native_mcp_stdio": summary(cold), "warm_native_mcp_stdio": summary(warm),
              "first_mcp_capture_ms": round(warm[0], 3), "percentile_method": "p50 sample median; p95 nearest rank",
              "durable_events_verified": len(events), "worker_disabled_for_isolation": True,
              "limitations": ["These samples diagnose the internal hook_event receiver over native stdio RPC. The installed hooks are measured separately by memory_codebase_hook_latency.py.",
                              "Cold samples include MCP process startup, initialization and the first internal SessionStart response; shutdown is excluded.",
                              "Worker startup, model processing and total session overhead are outside these component timings."]}
    (base / "result.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return report


def _measure_warm_mcp(binary, database, project, env):
    durations = []
    with McpClient(binary, database, project, True, env=env) as client:
        for number in range(20):
            event = {"hook_event_name": "SessionStart", "session_id": f"latency-hot-{number}",
                     "cwd": str(project), "source": "startup"}
            started = time.perf_counter()
            result = client.request("tools/call", {"name": "hook_event", "arguments": {"event": event},
                                    "_meta": {"threadId": event["session_id"], "codex/sandbox-state": {"sandboxCwd": project.as_uri()}}})
            durations.append((time.perf_counter() - started) * 1000)
            require(decode_result(result) == {}, "Warm MCP hook failed")
    return durations


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--measure-hooks", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    runner = measure_hooks if args.measure_hooks else verify
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=False)
        result = runner(binary, args.artifacts.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="memory-worker-") as directory:
            result = runner(binary, Path(directory))
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
