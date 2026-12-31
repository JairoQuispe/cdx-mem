"""Phase 4: real incremental/background indexing at 10k and 100k files.

Uses disposable Git repositories and databases, no models or native user profile.
The scale generator is the public Phase 0 development generator, not its reserved
evaluation corpus. Every fresh comparison uses a new database on the same tree.
"""
import argparse
from contextlib import closing
from hashlib import sha1, sha256
import importlib.util
import json
import math
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import time
from types import SimpleNamespace
from unittest.mock import patch
import uuid

from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, McpClient, decode_result, require
from memory_worker import fixture_events, terminate_verified_worker, worker_state
from memory_lifecycle_e2e import ProcessIdentity


SEMANTIC_TABLES = {
    "codebase_files": ("path", "hash", "diagnostic"),
    "codebase_symbols": ("path", "ordinal", "name", "qualified_name", "kind", "signature", "start_line", "end_line"),
    "codebase_edges": ("source_path", "source_ordinal", "source_name", "source_line", "source_crate",
                       "target_path", "target_ordinal", "target_name", "target_crate", "lookup_name",
                       "kind", "resolution", "reason"),
    "codebase_fts": ("path", "ordinal", "name_terms", "qualified_terms", "path_terms"),
}
BARRIER_ENV = "CDX_MEM_CODEBASE_TEST_BARRIER"
PAUSE_ENV = "CDX_MEM_CODEBASE_TEST_PAUSE_AFTER_BATCH_MS"
HEARTBEAT_FRESH_MS = 10_000
BUSY_ERROR = "cdx-mem: Memory storage is temporarily busy; retry this request."


def canonical(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def log(stage, **fields):
    print(canonical({"stage": stage, **fields}), flush=True)


def scale_watchdog(files, measured_10k_seconds=None):
    """Allow slow hardware without weakening responsiveness or correctness gates."""
    floors = {"initial": 1200, "recovery": 1200, "index": 900, "fresh": 900}
    estimate = 0 if measured_10k_seconds is None else math.ceil(3 * measured_10k_seconds * files / 10000)
    return {"formula": "max(floor, ceil(3 * measured_10k_max_engine_seconds * files / 10000))",
            "files": files, "reference_files": 10000, "measured_10k_max_engine_seconds": measured_10k_seconds,
            "margin": 3, "budgets_seconds": {kind: max(floor, estimate) for kind, floor in floors.items()}}


def heartbeat_age(record, now_ms, observation=None):
    require(record is not None and record["id"] == 1 and record["enabled"] in (0, 1)
            and record["stop_requested"] in (0, 1) and isinstance(record["token"], str) and record["token"]
            and int(record["pid"] or 0) > 0 and int(record["birth"] or 0) > 0
            and 0 < int(record["started_at_ms"] or 0) <= int(record["heartbeat_at_ms"] or 0),
            "Busy diagnostic has no complete worker identity")
    age = max(0, now_ms - record["heartbeat_at_ms"])
    if observation is not None:
        observation.update(heartbeat_age_ms=age, heartbeat_fresh_ms=HEARTBEAT_FRESH_MS,
                           worker_pid=record["pid"], worker_birth=int(record["birth"]), identity_verified=False)
    require(age <= HEARTBEAT_FRESH_MS, f"Code indexing starved the worker heartbeat: {age}ms")
    return age


def check_ro_heartbeat(event, owner, alive):
    row = event.get("control")
    require(row is not None, "RO heartbeat monitor control row is missing")
    fields = [row.get(key) is not None for key in ("pid", "birth", "token", "started_at_ms", "heartbeat_at_ms")]
    require(all(fields) or not any(fields), "RO heartbeat monitor observed a partial worker identity")
    released = not any(fields)
    same = row is not None and all(str(row.get(key)) == str(owner[key]) for key in ("pid", "birth", "token"))
    event.update(identity_verified=same, process_alive=alive, owner_released=released)
    active = row["enabled"] and not row["stop_requested"] and not released
    event["heartbeat_required"] = bool(active and alive and same)
    event["ignored_reason"] = "released" if released else "stopped" if not active else "dead" if not alive else None
    if active:
        require(same, "RO heartbeat monitor observed a different worker owner")
    if active and alive:
        event["heartbeat_age_ms"] = max(0, event["read_end_unix_ms"] - row["heartbeat_at_ms"])
        heartbeat_age(row, event["read_end_unix_ms"])
    require(event.get("read_gap_ms", 0) < HEARTBEAT_FRESH_MS,
            "RO heartbeat monitor lacks observations for at least 10000ms")


class HeartbeatMonitor:
    """One short RO/autocommit snapshot per 100 ms; the first failure is sticky."""
    def __init__(self, fixture, label):
        self.fixture, self.label = fixture, label
        self.finished, self.latest, self.error = threading.Event(), None, None
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.summary = {"label": label, "samples": 0, "interval_ms": 100,
                        "max_query_ms": 0, "max_schedule_lag_ms": 0, "max_read_gap_ms": 0,
                        "max_active_heartbeat_age_ms": 0}

    def __enter__(self):
        require(self.fixture.owner is not None, "RO heartbeat monitor has no verified fixture owner")
        self.last_read_ms = time.time_ns() // 1_000_000
        self.thread.start()
        return self

    def check(self):
        if self.error is not None:
            raise AssertionError(self.error)

    def run(self):
        identity, connection = None, None
        try:
            identity = ProcessIdentity(self.fixture.owner, self.fixture.binary)
            connection = sqlite3.connect(self.fixture.db.resolve().as_uri() + "?mode=ro", uri=True,
                                         timeout=0.25, isolation_level=None)
            connection.row_factory = sqlite3.Row
            next_sample = time.monotonic()
            with (self.fixture.base / ("heartbeat-" + self.label + ".jsonl")).open("x", encoding="utf-8") as ledger:
                while not self.finished.is_set():
                    started = time.monotonic()
                    event = {"read_begin_unix_ms": time.time_ns() // 1_000_000, "worker_image": identity.record["image"],
                             "schedule_lag_ms": max(0, (started - next_sample) * 1000)}
                    try:
                        cursor = connection.execute(
                            "SELECT c.*,j.phase,j.completed,j.total,j.generation,j.job_id "
                            "FROM capture_worker_control c LEFT JOIN codebase_jobs j ON j.project_id=? WHERE c.id=1",
                            (self.fixture.project_id,))
                        try:
                            row = cursor.fetchone()
                        finally:
                            cursor.close()
                        event.update(read_end_unix_ms=time.time_ns() // 1_000_000,
                                     query_elapsed_ms=(time.monotonic() - started) * 1000,
                                     connection_in_transaction=connection.in_transaction,
                                     control=dict(row) if row is not None else None)
                        event["read_gap_ms"] = event["read_end_unix_ms"] - self.last_read_ms
                        self.last_read_ms = event["read_end_unix_ms"]
                        if event["control"] is not None and event["control"]["birth"] is not None:
                            event["control"]["birth"] = str(event["control"]["birth"])
                        require(not connection.in_transaction, "RO heartbeat sampler retained a transaction")
                        check_ro_heartbeat(event, self.fixture.owner, identity.alive())
                    except Exception as error:
                        event.update(error=str(error), read_end_unix_ms=time.time_ns() // 1_000_000,
                                     query_elapsed_ms=(time.monotonic() - started) * 1000)
                        self.error = self.error or str(error)
                    self.summary["samples"] += 1
                    for target, source in (("max_query_ms", "query_elapsed_ms"),
                                           ("max_read_gap_ms", "read_gap_ms"),
                                           ("max_schedule_lag_ms", "schedule_lag_ms")):
                        self.summary[target] = max(self.summary[target], event.get(source, 0))
                    if event.get("heartbeat_required"):
                        self.summary["max_active_heartbeat_age_ms"] = max(
                            self.summary["max_active_heartbeat_age_ms"], event.get("heartbeat_age_ms", 0))
                    ledger.write(canonical(event) + "\n")
                    ledger.flush()
                    self.latest = event
                    next_sample = max(next_sample + 0.1, time.monotonic())
                    self.finished.wait(max(0, next_sample - time.monotonic()))
        except Exception as error:
            self.error = self.error or str(error)
        finally:
            if connection is not None:
                connection.close()
            if identity is not None:
                identity.close()

    def __exit__(self, *_):
        self.finished.set()
        self.thread.join(30)
        require(not self.thread.is_alive(), "RO heartbeat monitor did not close")
        if time.time_ns() // 1_000_000 - self.last_read_ms >= HEARTBEAT_FRESH_MS:
            self.error = self.error or "RO heartbeat monitor closed after at least 10000ms without observation"
        self.error = self.error or (None if self.latest else "RO heartbeat monitor closed without an observation")
        self.summary["first_error"] = self.error
        self.fixture.heartbeat_monitors.append(self.summary)
        (self.fixture.base / ("heartbeat-" + self.label + "-summary.json")).write_text(
            json.dumps(self.summary, indent=2), encoding="utf-8")
        self.check()


def heartbeat_monitor_self_check():
    owner = {"pid": 7, "birth": 134429705351859140, "token": "synthetic"}
    row = {"id": 1, "enabled": 1, "stop_requested": 0, **owner, "birth": str(owner["birth"]),
           "started_at_ms": 900, "heartbeat_at_ms": 1000}
    released = {key: None for key in ("pid", "birth", "token", "started_at_ms", "heartbeat_at_ms")}
    for changes, alive, age, gap, rejected in [({}, True, 10000, 0, False), ({}, True, 10001, 0, True),
            ({"stop_requested": 1}, True, 10001, 0, False), ({"enabled": 0}, True, 10001, 0, False),
            ({}, False, 10001, 0, False), ({"pid": 8}, False, 10000, 0, True),
            ({"stop_requested": 1}, True, 10001, 10000, True), ({"enabled": 0}, True, 10001, 10000, True),
            ({}, False, 10001, 10000, True), ({**released, "phase": "ready"}, False, 10001, 0, False),
            ({**released, "phase": "ready"}, True, 10001, 0, False),
            ({"birth": None}, False, 10000, 0, True), ({"started_at_ms": None}, True, 10000, 0, True),
            ({"heartbeat_at_ms": None}, False, 10000, 0, True), ({**released}, False, 10001, 10000, True)]:
        event = {"control": {**row, **changes}, "read_end_unix_ms": 1000 + age, "read_gap_ms": gap}
        try:
            check_ro_heartbeat(event, owner, alive)
        except AssertionError:
            require(rejected, "RO heartbeat monitor rejected a stopped/dead worker or the threshold")
        else:
            require(not rejected, "RO heartbeat monitor accepted a real stale live worker")
    monitor = HeartbeatMonitor(None, "pure-self-check")
    monitor.error = "first stale heartbeat"
    monitor.latest = {"control": row, "read_end_unix_ms": 1001}
    try:
        monitor.check()
    except AssertionError as error:
        require(str(error) == "first stale heartbeat", "Later freshness hid the first RO failure")
    else:
        raise AssertionError("A later Ready/fresh response cleared a stale heartbeat")
    try:
        check_ro_heartbeat({"control": row, "read_end_unix_ms": 1001, "read_gap_ms": 10000}, owner, True)
    except AssertionError as error:
        require("lacks observations" in str(error), "A monitor gap failed for the wrong reason")
    else:
        raise AssertionError("A fresh row hid 10000ms without observation")
    for reason in ("stopped", "dead"):
        closed = HeartbeatMonitor(SimpleNamespace(base=Path("."), heartbeat_monitors=[]), "pure-close")
        closed.thread = SimpleNamespace(join=lambda _: None, is_alive=lambda: False)
        closed.latest, closed.last_read_ms = {"heartbeat_required": False, "ignored_reason": reason}, 1
        with patch.object(time, "time_ns", return_value=10_001_000_000), patch.object(Path, "write_text"):
            try:
                closed.__exit__()
            except AssertionError as error:
                require("closed after" in str(error), "Closing a monitor gap failed for the wrong reason")
            else:
                raise AssertionError("A stopped/dead row hid the observation gap at Ready/close")
    return {"passed": True, "checks": 19}


def capture_receipt(rows, session, event_id, turn, prompt):
    require(len(rows) == 1, "Busy capture probe was not durably stored exactly once")
    saved = dict(rows[0])
    event = json.loads(saved["body"])
    require(saved["seq"] > 0 and saved["id"].startswith("evt_") and saved["identity_known"] == 1
            and saved["content_cleared"] == 0 and saved["kind"] == "UserPromptSubmit"
            and saved["session_id"] == session and saved["turn_id"] == turn
            and event["kind"] == "UserPromptSubmit" and event["session_id"] == session
            and event["turn_id"] == turn and event["event_id"] == event_id
            and event["payload"] == {"prompt": prompt} and not event["redacted"] and not event["truncated"],
            "Busy capture probe receipt does not match the submitted event")
    return {"id": saved["id"], "sequence": saved["seq"], "stored_body": event,
            "expected_event": {"kind": "UserPromptSubmit", "session_id": session, "event_id": event_id,
                               "turn_id": turn, "payload": {"prompt": prompt}}}


def require_stopped(value):
    require(not value["enabled"] and value["stop_requested"] and not value["running"]
            and not value["lock_held"] and value.get("worker") is None and value.get("pid") is None,
            "Worker did not finish disabled with no PID or lock")


def bounded_poll(invoke, on_busy, record, seconds):
    started, attempt = time.monotonic(), 0
    deadline = started + seconds
    while True:
        remaining = deadline - time.monotonic()
        require(remaining > 0, "Diagnostic polling exhausted its total budget")
        attempt += 1
        attempt_started = time.monotonic()
        event = {"attempt": attempt, "budget_seconds": seconds, "started_at_ms": int(time.time() * 1000),
                 "heartbeat_age_ms": None}
        try:
            value = invoke(remaining)
            event["exit_code"] = value.returncode
            if value.returncode == 0:
                result = json.loads(value.stdout)
                worker = result.get("worker", {}) if isinstance(result, dict) else {}
                if isinstance(worker, dict) and isinstance(worker.get("worker"), dict):
                    owner = worker["worker"]
                    event.update(heartbeat_age_ms=max(0, int(time.time() * 1000) - owner["heartbeat_at_ms"]),
                                 worker_pid=owner["pid"], worker_birth=owner["birth"],
                                 identity_verified=worker.get("process_identity_verified"))
            else:
                event["stderr"] = value.stderr[-2000:]
                require(value.returncode == 1 and value.stderr.strip() == BUSY_ERROR,
                        f"Diagnostic command failed: {value.stderr[-2000:]}")
                on_busy(max(0.001, deadline - time.monotonic()), event)
        except BaseException as error:
            event["error"] = str(error)
            raise
        finally:
            event["elapsed_seconds"] = round(time.monotonic() - started, 4)
            event["attempt_elapsed_seconds"] = round(time.monotonic() - attempt_started, 4)
            record(event)
        require(time.monotonic() <= deadline, "Diagnostic polling exhausted its total budget")
        if value.returncode == 0:
            return result
        time.sleep(min(0.05, max(0, deadline - time.monotonic())))


def record_completed_stats(observations, value):
    stats = {key: value.get(key, 0) for key in (
        "last_index_read_files", "last_index_analyzed_files", "last_index_skipped_files")}
    if any(stats.values()) and stats not in observations:
        observations.append(stats)


def generator_module():
    path = ROOT / "scripts/benchmarks/codebase.py"
    spec = importlib.util.spec_from_file_location("incremental_scale_generator", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def table_digest(connection, table, columns, project_id):
    fields = ",".join(columns)
    digest, count = sha256(), 0
    for row in connection.execute(
            f"SELECT {fields} FROM {table} WHERE project_id=? ORDER BY {fields}", (project_id,)):
        digest.update((canonical(list(row)) + "\n").encode("utf-8"))
        count += 1
    return {"rows": count, "sha256": digest.hexdigest()}


def semantic_snapshot(database, project_id):
    with closing(sqlite3.connect(database, timeout=30)) as connection:
        result = {table: table_digest(connection, table, columns, project_id)
                  for table, columns in SEMANTIC_TABLES.items()}
        require(connection.execute(
            "SELECT COUNT(*) FROM (SELECT path,ordinal,COUNT(*) n FROM codebase_fts "
            "WHERE project_id=? GROUP BY path,ordinal HAVING n>1)", (project_id,)).fetchone()[0] == 0,
            "Restart or incremental publication duplicated FTS documents")
        require(connection.execute(
            "SELECT COUNT(*) FROM codebase_edges e WHERE e.project_id=? AND e.resolution='resolved' "
            "AND NOT EXISTS(SELECT 1 FROM codebase_files f WHERE f.project_id=e.project_id "
            "AND f.path=e.target_path)", (project_id,)).fetchone()[0] == 0,
            "A resolved reference still points to a deleted file")
    return result


def self_check():
    heartbeat_monitor_self_check()
    capture_oracle_proof = capture_oracle_self_check()
    require("const HEARTBEAT_FRESH_MS: i64 = 10_000;" in (ROOT / "src/memory/worker.rs").read_text(),
            "Harness heartbeat freshness differs from production")
    busy = SimpleNamespace(returncode=1, stdout="", stderr=BUSY_ERROR)
    success = SimpleNamespace(returncode=0, stdout="{}", stderr="")
    attempts, pending = [], [busy, success]
    stale = {"id": 1, "enabled": 1, "stop_requested": 0, "token": "fixture", "pid": 1,
             "birth": 1, "started_at_ms": 1, "heartbeat_at_ms": 1}
    try:
        bounded_poll(lambda _: pending.pop(0), lambda _, event: heartbeat_age(stale, 10002, event),
                     attempts.append, 30)
    except AssertionError as error:
        require("starved" in str(error) and len(pending) == 1 and len(attempts) == 1,
                "Stale heartbeat was hidden by a later successful status")
    else:
        raise AssertionError("Busy polling accepted a stale worker heartbeat")
    attempts, pending = [], [busy, success]
    bounded_poll(lambda _: pending.pop(0), lambda _, event: heartbeat_age(stale, 10001, event),
                 attempts.append, 30)
    require(len(attempts) == 2 and attempts[0]["heartbeat_age_ms"] == HEARTBEAT_FRESH_MS,
            "Healthy Busy polling lost an attempt or changed the production threshold")
    attempts, pending = [], [busy, success]
    def missing_capture(_, observation):
        heartbeat_age(stale, 10001, observation)
        capture_receipt([], "session", "event", "turn", "prompt")
    try:
        bounded_poll(lambda _: pending.pop(0), missing_capture, attempts.append, 30)
    except AssertionError as error:
        require("durably" in str(error) and len(pending) == 1 and len(attempts) == 1,
                "Missing durable capture was hidden by a later successful status")
    else:
        raise AssertionError("Busy polling accepted a missing durable capture")
    stopped = {"enabled": False, "stop_requested": True, "running": False, "lock_held": False, "worker": None}
    require_stopped(stopped)
    for key, invalid in [("enabled", True), ("stop_requested", False), ("running", True),
                         ("lock_held", True), ("worker", {"pid": 1}), ("pid", 1)]:
        try:
            require_stopped({**stopped, key: invalid})
        except AssertionError:
            pass
        else:
            raise AssertionError(f"Stop accepted invalid final {key}")
    clock, timeouts, attempts = [0.0], [], []
    def busy_stop(remaining):
        timeouts.append(remaining)
        clock[0] += min(4, remaining)
        return busy
    with patch.object(time, "monotonic", side_effect=lambda: clock[0]), \
            patch.object(time, "sleep", side_effect=lambda duration: clock.__setitem__(0, clock[0] + duration)):
        try:
            bounded_poll(busy_stop, lambda *_: None, attempts.append, 15)
        except AssertionError as error:
            require("budget" in str(error), "Stop polling failed for an unexpected reason")
        else:
            raise AssertionError("Stop Busy retries reset the total deadline")
    require(abs(clock[0] - 15) < 1e-8 and len(timeouts) == len(attempts) == 4
            and all(a > b for a, b in zip(timeouts, timeouts[1:])),
            "Stop retries did not share one decreasing 15s budget")
    require(scale_watchdog(10000, 10)["budgets_seconds"] ==
            {"initial": 1200, "recovery": 1200, "index": 900, "fresh": 900},
            "The scale watchdog reduced an existing timeout floor")
    require(set(scale_watchdog(100000, 200.01)["budgets_seconds"].values()) == {6001},
            "The scale watchdog lost its measured 10k baseline, scale factor, or 3x margin")
    completed = []
    zero = {"last_index_read_files": 0, "last_index_analyzed_files": 0, "last_index_skipped_files": 0}
    record_completed_stats(completed, {**zero, "state": "updating", "phase": "publishing",
                                      "read_files": 100000, "analyzed_files": 80012})
    require(not completed, "Provisional counters were accepted as a completed index")
    first_completed = {**zero, "last_index_read_files": 100000, "last_index_analyzed_files": 80012}
    record_completed_stats(completed, {**first_completed, "state": "queued"})
    record_completed_stats(completed, {**first_completed, "state": "updating"})
    record_completed_stats(completed, {**zero, "state": "ready"})
    require(completed == [first_completed], "A later reconciliation lost or duplicated completed counters")
    with closing(sqlite3.connect(":memory:")) as connection, connection:
        connection.execute("CREATE TABLE sample(project_id TEXT,id INTEGER,path TEXT,value TEXT)")
        connection.executemany("INSERT INTO sample VALUES(?,?,?,?)", [
            ("a", 1, "b.rs", "second"), ("a", 2, "a.rs", "first"), ("b", 1, "other.rs", "other")])
        first = table_digest(connection, "sample", ("path", "value"), "a")
        connection.execute("UPDATE sample SET id=id+10")
        require(first == table_digest(connection, "sample", ("path", "value"), "a"),
                "The semantic oracle included volatile IDs")
        connection.execute("UPDATE sample SET value='changed' WHERE path='a.rs'")
        require(first != table_digest(connection, "sample", ("path", "value"), "a"),
                "The semantic oracle failed to detect a content change")
    base = ROOT / "target" / f"incremental-seed-selfcheck-{uuid.uuid4().hex}"
    project = base / "repo"
    project.mkdir(parents=True)
    env = generator_module().git_environment()
    fixture = Fixture(None, base, project, env)
    fixture.git("init", "--quiet")
    fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
    records = []
    for relative, content in [("space name.rs", b"pub fn first() {}\n"), ("src/unicode_\u00fc.rs", "pub fn \u00fcber() {}\n".encode())]:
        path = fixture.checked_path(relative)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
        records.append({"path": relative, "bytes": len(content), "sha256": sha256(content).hexdigest()})
    seeded = packed_seed(fixture, records)
    fixture.checked_path("space name.rs").write_text("pub fn changed() {}\n", encoding="utf-8")
    require(fixture.git("status", "--porcelain", "--untracked-files=all"), "Packed seed hid a real working-tree edit")
    return {"passed": True, "checks": ["semantic_order", "volatile_id_independence", "content_change_detection",
            "packed_git_seed_exact_paths_and_blobs", "packed_seed_clean_index", "packed_seed_real_dirty_detection",
            "watchdog_floors", "watchdog_measured_scale_margin", "busy_stale_heartbeat_immediate_rejection",
            "busy_healthy_bounded_retry_recorded", "busy_missing_capture_immediate_rejection",
            "stop_final_flags", "stop_busy_single_15s_deadline", "completed_counters_exclude_provisional",
            "completed_counters_survive_followup_reconciliation", "ro_heartbeat_monitor_nineteen_pure_checks",
            "capture_oracle_nullable_event_job_id_regression"],
            "seed_proof": seeded, "capture_oracle_proof": capture_oracle_proof, "retained_fixture": str(base)}


class Fixture:
    def __init__(self, binary, base, project, env, database=None):
        self.binary, self.base, self.project = binary, base, project
        self.env, self.db = env, database or base / "memory.sqlite3"
        self.commands, self.progress, self.hooks = [], [], []
        self.polls = []
        self.index_timings = []
        self.completed_stats = {}
        self.watchdog = scale_watchdog(10000)
        self.project_id = None
        self.owner, self.initial_capture = None, None
        self.heartbeat_monitors = []

    def cli(self, *arguments, data=None, env=None, success=True, timeout=900, project=None, database=None):
        started = time.monotonic()
        completed = subprocess.run(
            [str(self.binary), "--db", str(database or self.db), "--project", str(project or self.project), *arguments],
            input=canonical(data) if data is not None else None, env=env or self.env,
            cwd=project or self.project, capture_output=True, text=True, encoding="utf-8", timeout=timeout)
        self.commands.append({"arguments": list(arguments), "exit_code": completed.returncode,
                              "elapsed_seconds": round(time.monotonic() - started, 4)})
        if success is None:
            return completed
        if not success:
            require(completed.returncode != 0, f"Unexpected successful command: {arguments}")
            return completed
        require(completed.returncode == 0,
                f"Command failed: {arguments}: {completed.stderr[-2000:]}")
        return json.loads(completed.stdout)

    def git(self, *arguments, project=None):
        completed = subprocess.run(
            ["git", "-C", str(project or self.project), "-c", "user.name=Incremental Fixture",
             "-c", "user.email=incremental@example.invalid", "-c", "commit.gpgsign=false",
             "-c", "core.hooksPath=" + str(self.base / "no-hooks"), *arguments],
            env=self.env, capture_output=True, text=True, encoding="utf-8", timeout=900)
        require(completed.returncode == 0, f"Git {arguments}: {completed.stderr[-2000:]}")
        return completed.stdout.strip()

    def identify(self):
        self.project_id = self.cli("status")["status"]["project_id"]
        return self.project_id

    def busy_health(self, timeout, observation):
        with closing(sqlite3.connect(self.db.resolve().as_uri() + "?mode=ro", uri=True, timeout=min(0.25, timeout))) as connection:
            connection.row_factory = sqlite3.Row
            row = connection.execute("SELECT * FROM capture_worker_control WHERE id=1").fetchone()
        record = dict(row) if row is not None else None
        heartbeat_age(record, int(time.time() * 1000), observation)
        record["birth"] = int(record["birth"])
        identity = ProcessIdentity(record, self.binary)
        try:
            require(identity.alive(), "Busy diagnostic worker process has exited")
            observation["identity_verified"] = True
        finally:
            identity.close()

    def busy_capture(self, seconds, observation, label="busy", publication_before=None):
        started = time.monotonic()
        budget = min(2, seconds)
        identity = "phase4-" + label + "-" + uuid.uuid4().hex
        event_id, turn = identity + "-event", identity + "-turn"
        prompt = "Synthetic Phase 4 capture durability probe " + identity
        observation.update(capture_probe_label=label, capture_event_id=event_id, capture_session=identity,
                           capture_durable=False, publication_before=publication_before)
        try:
            self.hook("UserPromptSubmit", identity, event_id=event_id, turn_id=turn,
                      prompt=prompt, _timeout=budget)
            observation["capture_hook_seconds"] = self.hooks[-1]["elapsed_seconds"]
            remaining = budget - (time.monotonic() - started)
            require(remaining > 0, "Busy capture probe exhausted the diagnostic budget")
            with closing(sqlite3.connect(self.db.resolve().as_uri() + "?mode=ro", uri=True,
                                         timeout=min(0.25, remaining), isolation_level=None)) as connection:
                connection.row_factory = sqlite3.Row
                rows = connection.execute("SELECT e.*,j.phase AS code_phase,j.completed AS code_completed,j.total AS code_total,"
                                          "j.generation AS code_generation,j.job_id AS code_job_id,"
                                          "c.pid AS worker_pid,c.birth AS worker_birth,c.token AS worker_token "
                                          "FROM capture_events e LEFT JOIN codebase_jobs j ON j.project_id=e.project_id "
                                          "CROSS JOIN capture_worker_control c WHERE e.project_id=? AND e.session_id=? AND c.id=1",
                                          (self.project_id, identity)).fetchall()
            observation["capture_receipt"] = capture_receipt(rows, identity, event_id, turn, prompt)
            if publication_before is not None:
                after = {key: rows[0]["code_" + key] for key in ("phase", "completed", "total", "generation", "job_id")}
                after.update({key: rows[0]["worker_" + key] for key in ("pid", "birth", "token")})
                after["birth"] = str(after["birth"])
                observation["publication_after"] = after
                require(after["phase"] == "publishing" and publication_before["completed"] <= after["completed"] < after["total"]
                        and all(str(after[key]) == str(publication_before[key]) for key in
                                ("total", "generation", "job_id", "pid", "birth", "token")),
                        "Initial live capture did not remain in publication with the same worker/job")
            require(time.monotonic() - started < budget, "Busy capture probe exceeded its 2s total budget")
            observation["capture_durable"] = True
        finally:
            observation["capture_elapsed_seconds"] = round(time.monotonic() - started, 4)

    def poll(self, *arguments, seconds=30, env=None, stopping=False):
        def on_busy(remaining, event):
            if stopping:
                return
            started = time.monotonic()
            self.busy_health(remaining, event)
            if arguments[-1] == "status":
                remaining -= time.monotonic() - started
                require(remaining > 0, "Busy diagnostic exhausted its budget before capture")
                self.busy_capture(remaining, event)
        def record(event):
            event["arguments"] = list(arguments)
            event["stopping"] = stopping
            self.polls.append(event)
            with (self.base / "diagnostic-polls.jsonl").open("a", encoding="utf-8") as output:
                output.write(canonical(event) + "\n")
        return bounded_poll(lambda remaining: self.cli(*arguments, success=None, env=env, timeout=remaining),
                            on_busy, record, seconds)

    def status(self):
        value = self.poll("code", "status")
        require(value["analyzed_files"] == 0, "A status query analyzed source files")
        if "progress" in value:
            progress = value["progress"]
            require(all(key in progress for key in ("completed", "total", "pending")),
                    "Status does not expose complete progress")
            require(0 <= progress["completed"] <= progress["total"], "Invalid indexing progress")
            entry = {"state": value["state"], "progress": progress,
                     "last_error": value.get("last_error")}
            if not self.progress or self.progress[-1] != entry:
                self.progress.append(entry)
        if value.get("last_error") is not None:
            require(len(str(value["last_error"]).encode("utf-8")) <= 4096, "Unbounded index error")
        return value

    def worker(self, action="status", env=None, seconds=30, stopping=False):
        if action in ("status", "stop"):
            return worker_state(self.poll("worker", action, seconds=seconds, env=env, stopping=stopping))
        value = worker_state(self.cli("worker", action, env=env, timeout=30))
        if action == "start" and value["running"] and value["process_identity_verified"]:
            self.owner = value["worker"]
        return value

    def stop(self):
        deadline = time.monotonic() + 15
        value = self.worker("stop", seconds=15, stopping=True)
        while value["running"] and time.monotonic() < deadline:
            time.sleep(min(0.1, max(0, deadline - time.monotonic())))
            value = self.worker(seconds=max(0, deadline - time.monotonic()), stopping=True)
        require_stopped(value)
        return value

    def hook(self, kind, session, _timeout=30, **fields):
        started = time.monotonic()
        value = self.cli("hook", data={"hook_event_name": kind, "session_id": session,
                                      "cwd": str(self.project), **fields}, timeout=_timeout)
        elapsed = time.monotonic() - started
        require(value == {}, "The Phase 4 hook unexpectedly injected context")
        require(elapsed < 2.0, f"A hook blocked on repository indexing for {elapsed:.3f}s")
        self.hooks.append({"kind": kind, "elapsed_seconds": round(elapsed, 4)})

    def wait_ready(self, label, minimum_generation=None, seconds=None):
        if seconds is None:
            kind = "recovery" if label == "crash-recovery" else "initial"
            seconds = self.watchdog["budgets_seconds"][kind]
        deadline, last_notice = time.monotonic() + seconds, 0.0
        with HeartbeatMonitor(self, label) as monitor:
            while time.monotonic() < deadline:
                monitor.check()
                value = self.status()
                monitor.check()
                record_completed_stats(self.completed_stats.setdefault(label, []), value)
                before = (monitor.latest or {}).get("control")
                if label == "initial-index" and self.initial_capture is None and value["state"] != "ready" \
                        and before and before["phase"] == "publishing" and before["total"] > 0 \
                        and before["total"] / 2 <= before["completed"] < before["total"]:
                    self.initial_capture = {"label": "initial-publication", "busy_attempt": False,
                                            "publication_before_observation": monitor.latest}
                    try:
                        self.busy_capture(2, self.initial_capture, "initial-publication", before)
                    finally:
                        (self.base / "initial-publication-capture.json").write_text(
                            json.dumps(self.initial_capture, indent=2), encoding="utf-8")
                    monitor.check()
                if value["state"] == "ready" and (minimum_generation is None or value["generation"] > minimum_generation):
                    require(label != "initial-index" or self.initial_capture is not None,
                            "Initial indexing reached Ready without a durable live publication capture")
                    require("progress" in value and not value["progress"]["pending"],
                            "Ready index retains pending work")
                    return value
                if time.monotonic() - last_notice > 5:
                    log(label, state=value["state"], progress=value.get("progress"))
                    last_notice = time.monotonic()
                running = self.worker()
                monitor.check()
                require(running["running"] and running["process_identity_verified"],
                        f"Background worker stopped before {label}: {running['state']}")
                require(running["heartbeat_fresh"], "Code indexing starved the worker heartbeat")
                time.sleep(0.25)
        raise AssertionError(f"Indexing did not finish: {label}")

    def index(self, expected_analyzed=None, expected_read=None):
        value = self.cli("code", "index", timeout=self.watchdog["budgets_seconds"]["index"])
        self.index_timings.append({"elapsed_seconds": self.commands[-1]["elapsed_seconds"],
                                   "analyzed_files": value.get("analyzed_files"),
                                   "read_files": value.get("read_files")})
        require(value["state"] == "ready", "Synchronous incremental indexing did not finish")
        if expected_analyzed is not None:
            require(value["analyzed_files"] == expected_analyzed,
                    f"Expected {expected_analyzed} analyzed files, got {value['analyzed_files']}")
        if expected_read is not None:
            require(value["read_files"] == expected_read,
                    f"Expected {expected_read} read files, got {value['read_files']}")
        state = self.status()
        for output, saved in (("analyzed_files", "last_index_analyzed_files"),
                              ("read_files", "last_index_read_files"),
                              ("skipped_files", "last_index_skipped_files")):
            require(state[saved] == value[output], f"Status lost the completed counter {output}")
        return value

    def queued_rows(self):
        with closing(sqlite3.connect(self.db)) as connection:
            return connection.execute("SELECT COUNT(*) FROM codebase_jobs WHERE project_id=?",
                                      (self.project_id,)).fetchone()[0]

    def compare_fresh(self, label):
        fresh = self.base / f"fresh-{label}.sqlite3"
        require(not fresh.exists(), "A fresh oracle database was reused")
        oracle = self.cli("code", "index", database=fresh, timeout=self.watchdog["budgets_seconds"]["fresh"])
        elapsed = self.commands[-1]["elapsed_seconds"]
        require(oracle["state"] == "ready", "Fresh reference indexing failed")
        left, right = semantic_snapshot(self.db, self.project_id), semantic_snapshot(fresh, self.project_id)
        require(left == right, f"Incremental state differs from a new index ({label}): {left} != {right}")
        result = {"passed": True, "tables": left, "fresh_analyzed_files": oracle["analyzed_files"],
                  "fresh_index_seconds": elapsed}
        (self.base / f"equivalence-{label}.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
        return result

    def checked_path(self, relative):
        path = self.project / relative
        require(path.resolve().is_relative_to(self.project.resolve()), "Fixture mutation escaped its project")
        return path


def capture_oracle_self_check():
    """Exercise the real probe with the nullable event job_id that shadows j.job_id."""
    checks = []
    with tempfile.TemporaryDirectory(prefix="phase4-capture-oracle-") as directory:
        base = Path(directory)
        fixture = Fixture(Path("not-executed.exe"), base, base, {})
        fixture.project_id = "synthetic-project"
        before = {"phase": "publishing", "completed": 6000, "total": 10000, "generation": 1,
                  "job_id": "code_fixture", "pid": 7, "birth": "134429705351859140", "token": "fixture"}
        with closing(sqlite3.connect(fixture.db)) as connection:
            connection.row_factory = sqlite3.Row
            connection.executescript(
                "CREATE TABLE capture_events(project_id TEXT,session_id TEXT,id TEXT,seq INTEGER,"
                "identity_known INTEGER,content_cleared INTEGER,kind TEXT,turn_id TEXT,body TEXT,job_id TEXT);"
                "CREATE TABLE codebase_jobs(project_id TEXT,phase TEXT,completed INTEGER,total INTEGER,generation INTEGER,job_id TEXT);"
                "CREATE TABLE capture_worker_control(id INTEGER,pid INTEGER,birth TEXT,token TEXT);")
            cases = [("matching_publication", None), ("changed_job", "UPDATE codebase_jobs SET job_id='other'"),
                     ("changed_pid", "UPDATE capture_worker_control SET pid=8"),
                     ("changed_birth", "UPDATE capture_worker_control SET birth='134429705351859141'"),
                     ("changed_token", "UPDATE capture_worker_control SET token='successor'"),
                     ("changed_phase", "UPDATE codebase_jobs SET phase='ready'"), ("changed_body", None)]
            for case, mutation in cases:
                connection.execute("DELETE FROM codebase_jobs")
                connection.execute("DELETE FROM capture_worker_control")
                connection.execute("INSERT INTO codebase_jobs VALUES(?,'publishing',6000,10000,1,'code_fixture')",
                                   (fixture.project_id,))
                connection.execute("INSERT INTO capture_worker_control VALUES(1,7,?,'fixture')", (before["birth"],))
                connection.commit()
                def hook(kind, session, _timeout=30, **fields):
                    event = {"kind": kind, "session_id": session, "event_id": fields["event_id"],
                             "turn_id": fields["turn_id"], "payload": {"prompt": fields["prompt"]},
                             "redacted": False, "truncated": False}
                    if case == "changed_body":
                        event["payload"]["prompt"] += " changed"
                    if mutation:
                        connection.execute(mutation)
                    connection.execute("INSERT INTO capture_events VALUES(?,?,?,1,1,0,?,?,?,NULL)",
                                       (fixture.project_id, session, "evt_" + fields["event_id"], kind,
                                        fields["turn_id"], canonical(event)))
                    connection.commit()
                    fixture.hooks.append({"kind": kind, "elapsed_seconds": 0})
                fixture.hook = hook
                observation = {}
                try:
                    fixture.busy_capture(2, observation, "initial-publication", before)
                except AssertionError as error:
                    expected = "receipt does not match" if case == "changed_body" else "same worker/job"
                    require(case != "matching_publication" and expected in str(error),
                            "Capture oracle regression failed for the wrong reason: " + str(error))
                else:
                    require(case == "matching_publication" and observation["capture_durable"],
                            "Capture oracle accepted a changed job, owner, phase or body")
                    cursor = connection.execute(
                        "SELECT e.*,j.job_id FROM capture_events e JOIN codebase_jobs j ON j.project_id=e.project_id "
                        "WHERE e.session_id=?", (observation["capture_session"],))
                    try:
                        ambiguous = cursor.fetchone()["job_id"]
                        require(sum(column[0] == "job_id" for column in cursor.description) == 2 and ambiguous is None
                                and observation["publication_after"]["job_id"] == before["job_id"],
                                "Regression did not reproduce the original NULL event/job collision")
                    finally:
                        cursor.close()
                    checks.append("old_query_reproduces_null_job_id_collision")
                checks.append(case)
    return {"passed": True, "checks": checks, "native_product_calls": 0}


def packed_seed(fixture, records):
    """Use real packed Git objects, avoiding one slow filesystem write per blob."""
    started, expected = time.monotonic(), {}
    command = ["git", "-C", str(fixture.project), "-c", "core.hooksPath=" + str(fixture.base / "no-hooks"),
               "fast-import", "--quiet", "--done"]
    process = subprocess.Popen(command, cwd=fixture.project, env=fixture.env,
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        process.stdin.write(b"commit refs/heads/main\ncommitter Incremental Fixture <incremental@example.invalid> 1700000000 +0000\ndata 24\ninitial scale fixture v4\n")
        for row in records:
            relative = row["path"]
            require(relative not in expected, "Duplicate path in fixture inventory")
            data = fixture.checked_path(relative).read_bytes()
            require(len(data) == row["bytes"] and sha256(data).hexdigest() == row["sha256"],
                    f"Fixture changed before Git seeding: {relative}")
            expected[relative] = sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest()
            process.stdin.write(("M 100644 inline " + canonical(relative) + "\ndata " + str(len(data)) + "\n").encode("utf-8"))
            process.stdin.write(data)
            process.stdin.write(b"\n")
        process.stdin.write(b"\ndone\n")
        process.stdin.close()
        process.stdin = None
        output, error = process.communicate(timeout=900)
        require(process.returncode == 0, f"Packed Git seed failed: {error.decode('utf-8', 'replace')[-2000:]}")
    finally:
        if process.poll() is None:
            process.kill()  # Popen's own process handle, never a name or an unverified PID.
            process.wait(timeout=10)
    fixture.git("reset", "--mixed", "HEAD")
    actual = {}
    for entry in fixture.git("ls-tree", "-rz", "--full-tree", "HEAD").split("\0"):
        if not entry:
            continue
        header, relative = entry.split("\t", 1)
        mode, kind, blob = header.split()
        require(mode == "100644" and kind == "blob", "Packed tree contains an unexpected file mode")
        actual[relative] = blob
    require(actual == expected, "Git tree paths or blob hashes differ from the generated files")
    require(fixture.git("status", "--porcelain", "--untracked-files=all") == "", "Seeded Git tree is not clean")
    head = fixture.git("rev-parse", "--verify", "HEAD")
    require(len(head) == 40 and len(actual) == len(expected), "Packed seed did not create a real complete HEAD")
    return {"files": len(expected), "head": head, "clean_status": True,
            "tree_paths_and_blob_hashes_verified": True, "elapsed_seconds": round(time.monotonic() - started, 4),
            "method": "git_fast_import_then_reset_mixed"}


def prepare_generated(binary, base, count, env):
    generator = generator_module()
    started = time.monotonic()
    generated = generator.generate(base, count, 2026100)
    generated_seconds = time.monotonic() - started
    verified_at = time.monotonic()
    verified = generator.verify(base)
    verified_seconds = time.monotonic() - verified_at
    project = base / "repo"
    fixture = Fixture(binary, base, project, env)
    # Auxiliary policy and Cargo metadata are excluded from the exact scale count.
    exclude = project / ".git/info/exclude"
    exclude.write_text(exclude.read_text(encoding="utf-8") + "\n.codex/\nCargo.lock\n", encoding="utf-8")
    policy = project / ".codex/memory.json"
    policy.parent.mkdir()
    # Phase 5 requires context enabled for automatic code indexing.
    policy.write_text(canonical({"capture": {"enabled": True}, "context": {"enabled": True},
                                 "observer": {"enabled": False}}), encoding="utf-8")
    (project / "Cargo.lock").write_text(
        'version = 4\n\n[[package]]\nname = "codebase-scale-fixture"\nversion = "0.0.0"\n', encoding="utf-8")
    fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
    with (base / "files.jsonl").open(encoding="utf-8") as inventory:
        seed = packed_seed(fixture, (json.loads(line) for line in inventory))
    require(seed["files"] == count, "Packed seed changed the exact requested file count")
    log("setup-complete", files=count, generation_seconds=round(generated_seconds, 4),
        verification_seconds=round(verified_seconds, 4), git_seed_seconds=seed["elapsed_seconds"])
    fixture.identify()
    require(fixture.cli("context", "status")["context"]["effective_enabled"],
            "The incremental fixture must enable automatic context and code indexing")
    leaves = []
    analyzed_files = 0
    with (base / "files.jsonl").open(encoding="utf-8") as inventory:
        for line in inventory:
            record = json.loads(line)
            analyzed_files += Path(record["path"]).suffix in {".rs", ".json", ".md"}
            if Path(record["path"]).name.startswith("item_"):
                leaves.append(record["path"])
    groups, independent = set(), []
    for relative in leaves:
        group = str(Path(relative).parent)
        if group not in groups:
            independent.append(relative)
            groups.add(group)
        if len(independent) == 3:
            break
    for relative in leaves:
        if len(independent) == 3:
            break
        if relative not in independent:
            independent.append(relative)
    require(len(independent) == 3, "Scale fixture lacks three separate Rust files")
    return fixture, {"generated": generated, "verified": verified, "packed_seed": seed, "analyzed_files": analyzed_files,
                     "setup_timing": {"generation_seconds": round(generated_seconds, 4),
                                      "verification_seconds": round(verified_seconds, 4),
                                      "git_seed_seconds": seed["elapsed_seconds"],
                                      "total_seconds": round(time.monotonic() - started, 4)}}, leaves, independent


def mcp_call(client, project, action, **arguments):
    metadata = {"threadId": "phase4-incremental-acceptance",
                "codex/sandbox-state": {"sandboxCwd": project.resolve().as_uri()}}
    return decode_result(client.call_result("memory_code", {"action": action, **arguments}, metadata=metadata))


def no_symbol(result, symbol):
    require(all(row.get("name") != symbol for row in result.get("results", [])),
            f"A query delivered a previous-branch symbol: {symbol}")


def scale_case(binary, base, count, env, measured_10k_seconds=None):
    log("generate", files=count)
    fixture, generation, leaves, independent = prepare_generated(binary, base, count, env)
    fixture.watchdog = scale_watchdog(count, measured_10k_seconds)
    log("watchdog", **fixture.watchdog)
    stages, checks = {}, []
    session = f"phase4-scale-{count}"
    try:
        fixture.stop()
        for attempt in range(3):
            fixture.hook("SessionStart", f"{session}-{attempt}", source="startup")
        require(not fixture.worker()["running"], "SessionStart bypassed durable worker stop")
        require(fixture.queued_rows() == 1, "Repeated SessionStart requests were not coalesced by project")
        queued = fixture.status()
        require(queued["state"] in ("queued", "updating") and queued["progress"]["pending"],
                "Queued indexing is not visible in status")
        indexing_at = time.monotonic()
        initial_env = None
        if count < 10000:
            # Tiny functional runs need a visible publication window, not a latency measurement.
            initial_env = {**env, BARRIER_ENV: str(base / "initial-small-batch.json"), PAUSE_ENV: "2000"}
            stages["initial_artificial_pause_ms"] = 2000
        fixture.worker("start", env=initial_env)
        stages["initial"] = fixture.wait_ready("initial-index")
        stages["initial_completed_stats"] = fixture.completed_stats["initial-index"]
        stages["initial_publication_capture"] = fixture.initial_capture
        stages["initial_background_index_seconds"] = round(time.monotonic() - indexing_at, 4)
        require(stages["initial"]["files"] == count, "The indexed scale is not the exact requested file count")
        require({"last_index_read_files": count,
                 "last_index_analyzed_files": generation["analyzed_files"],
                 "last_index_skipped_files": 0} in stages["initial_completed_stats"],
                "Completed initial analysis counters differ from the generated tree")
        fixture.stop()
        stages["unchanged"] = fixture.index(expected_analyzed=0, expected_read=0)
        checks += ["background_session_start", "coalesced_project_requests", "durable_worker_stop",
                   "progress_status", "heartbeat_fairness", "exact_scale", "unchanged_analyzes_zero"]

        for index, relative in enumerate(independent):
            path = fixture.checked_path(relative)
            with path.open("a", encoding="utf-8") as output:
                output.write(f"\npub fn phase4_changed_{index}() -> u64 {{ {index} }}\n")
        fixture.git("add", "--", independent[0])
        stages["three_changed"] = fixture.index(expected_analyzed=3, expected_read=3)
        for index, relative in enumerate(independent):
            result = fixture.cli("code", "context", f"phase4_changed_{index}")
            require(result["results"][0]["path"] == relative, "A changed function was not published")
        checks += ["three_independent_rust_files", "staged_and_unstaged_changes"]
        # Dirty paths are deliberately rehashed; a clean baseline makes later read counts independent.
        fixture.git("add", "--all")
        fixture.git("commit", "-m", "three independent Rust edits")
        stages["three_commit"] = fixture.index(expected_analyzed=0)

        added = "src/phase4_added.rs"
        fixture.checked_path(added).write_text("pub fn phase4_untracked_value() {}\n", encoding="utf-8")
        with (fixture.project / "src/lib.rs").open("a", encoding="utf-8") as output:
            output.write("pub mod phase4_added;\n")
        stages["untracked"] = fixture.index(expected_analyzed=2, expected_read=2)
        require(fixture.cli("code", "context", "phase4_untracked_value")["results"][0]["path"] == added,
                "Untracked Rust file was not indexed")

        deleted = leaves[3]
        require(deleted not in independent, "The deletion fixture accidentally overlaps a changed control")
        deleted_path = fixture.checked_path(deleted)
        deleted_name = deleted_path.stem
        deleted_mod = deleted_path.parent / "mod.rs"
        before = deleted_mod.read_text(encoding="utf-8")
        require(before.count(f"pub mod {deleted_name};\n") == 1, "Deletion module oracle is not unique")
        deleted_mod.write_text(before.replace(f"pub mod {deleted_name};\n", ""), encoding="utf-8")
        deleted_path.unlink()
        renamed = leaves[4]
        require(renamed not in independent, "The rename fixture accidentally overlaps a changed control")
        old = fixture.checked_path(renamed)
        destination = old.with_name("renamed_phase4.rs")
        require(destination.resolve().is_relative_to(fixture.project.resolve()), "Rename escaped the fixture")
        renamed_relative = destination.relative_to(fixture.project).as_posix()
        module = old.parent / "mod.rs"
        before = module.read_text(encoding="utf-8")
        declaration = f"pub mod {old.stem};\n"
        require(before.count(declaration) == 1, "Rename module oracle is not unique")
        module.write_text(before.replace(declaration,
                          f'#[path = "{destination.name}"] pub mod {old.stem};\n'), encoding="utf-8")
        old.rename(destination)
        stages["delete_rename"] = fixture.index()
        with closing(sqlite3.connect(fixture.db)) as connection:
            obsolete = connection.execute(
                "SELECT path FROM codebase_files WHERE project_id=? AND path IN (?,?)",
                (fixture.project_id, deleted, renamed)).fetchall()
            require(not obsolete, "Deleted or renamed paths remained in the snapshot")
        stages["equivalence_mutations"] = fixture.compare_fresh("mutations")
        checks += ["untracked_addition", "deleted_file_removed", "renamed_path_attribute", "references_recomputed",
                   "fresh_equivalence_after_mutations", "fts_without_duplicate_rows"]

        # Keep one MCP process open across both branch switches.
        fixture.git("add", "--all")
        fixture.git("commit", "-m", "incremental mutations")
        stages["commit_only"] = fixture.index(expected_analyzed=0)
        with McpClient(binary, fixture.db, fixture.project, True, env=env) as client:
            require(any(row["name"] == "phase4_changed_0" for row in mcp_call(
                client, fixture.project, "context", query="phase4_changed_0")["results"]),
                "Main-branch marker missing before switch")
            fixture.git("switch", "-c", "phase4-feature")
            path = fixture.checked_path(independent[0])
            text = path.read_text(encoding="utf-8")
            require(text.count("phase4_changed_0") == 1, "Branch marker oracle is not unique")
            path.write_text(text.replace("phase4_changed_0", "phase4_feature_only"), encoding="utf-8")
            fixture.git("add", "--", independent[0])
            fixture.git("commit", "-m", "feature branch marker")
            stale = mcp_call(client, fixture.project, "context", query="phase4_changed_0")
            require(stale["state"] == "stale" and not stale["results"],
                    "Open MCP served main symbols immediately after a branch switch")
            stages["feature_branch"] = fixture.index(expected_analyzed=1)
            current = mcp_call(client, fixture.project, "context", query="phase4_feature_only")
            require(current["results"][0]["name"] == "phase4_feature_only", "Feature symbol was not published")
            no_symbol(mcp_call(client, fixture.project, "context", query="phase4_changed_0"), "phase4_changed_0")
            gone = mcp_call(client, fixture.project, "impact", file=independent[0], symbol="phase4_changed_0")
            require(gone.get("reason") == "target_not_found", "Old branch definition survived impact lookup")
            stages["equivalence_feature"] = fixture.compare_fresh("feature")
            fixture.git("switch", "main")
            stale = mcp_call(client, fixture.project, "context", query="phase4_feature_only")
            require(stale["state"] == "stale" and not stale["results"], "MCP served feature symbols on main")
            stages["main_return"] = fixture.index(expected_analyzed=1)
            no_symbol(mcp_call(client, fixture.project, "context", query="phase4_feature_only"), "phase4_feature_only")
        checks += ["normal_branch_commit_stamp", "persistent_mcp_branch_invalidation",
                   "previous_branch_symbols_hidden", "fresh_equivalence_after_branch_switch"]

        # More than one 32-file batch; kill only the verified worker at its commit barrier.
        fixture.stop()
        crash_files = [path for path in leaves if path not in (deleted, renamed)][:80]
        for index, relative in enumerate(crash_files):
            with fixture.checked_path(relative).open("a", encoding="utf-8") as output:
                output.write(f"\npub fn phase4_crash_{index}() {{}}\n")
        fixture.hook("SessionStart", session + "-crash", source="startup")
        barrier = base / "mid-batch.json"
        pause_env = {**env, BARRIER_ENV: str(barrier), PAUSE_ENV: "30000"}
        before_start = fixture.worker()
        require(not before_start["running"] and not before_start["lock_held"] and not before_start["enabled"],
                "Crash fixture was not isolated from a previously running worker")
        started = fixture.worker("start", env=pause_env)
        require(started["running"] and started["process_identity_verified"],
                "Crash injection did not start and identify its fixture worker process")
        stages["crash_worker_start"] = {"before": before_start, "started": started}
        deadline = time.monotonic() + 1200
        while not barrier.exists() and time.monotonic() < deadline:
            value = fixture.status()
            require(value["state"] != "ready", "Pending crash fixture was reported as ready")
            time.sleep(0.1)
        require(barrier.exists(), "Worker did not reach the committed code-batch barrier")
        claimed = json.loads(barrier.read_text(encoding="utf-8"))
        require(claimed["phase"] == "code_batch_committed" and
                claimed["worker_pid"] == started["worker"]["pid"] and
                0 < claimed["completed"] < claimed["total"], "Crash barrier is not inside the indexing batch")
        interrupted = fixture.status()
        require(interrupted["state"] == "updating" and interrupted["progress"]["pending"],
                "Incomplete snapshot was not explicitly unavailable")
        with McpClient(binary, fixture.db, fixture.project, True, env=env) as client:
            during = mcp_call(client, fixture.project, "context", query="phase4_crash_0")
            require(during["state"] != "ready" and not during["results"], "MCP served a partial batch")
            hint = during["retry_hint"]
            require(during["state"] == "updating" and during["reason"] == "reconciliation_pending"
                    and hint["status_checks"] == hint["max_retries"] == 1,
                    "Pending context did not explain the single retry")
            for result in (mcp_call(client, fixture.project, "status"),
                           mcp_call(client, fixture.project, "impact", file=crash_files[0], symbol="phase4_crash_0")):
                require(result["retry_hint"]["status_checks"] == result["retry_hint"]["max_retries"] == 0,
                        "Pending status or impact restarted the retry loop")
        stages["crash_barrier"] = claimed
        before_worker = fixture.worker()
        require(before_worker["running"] and before_worker["process_identity_verified"],
                "Pending code work was omitted from the worker idle decision")
        initial_heartbeat = before_worker["worker"]["heartbeat_at_ms"]
        initial_prepared = before_worker["capture"]["awaiting_provider"]
        for event in fixture_events(fixture.project, session + "-capture-during-code", "incremental fairness"):
            kind = event.pop("hook_event_name")
            event.pop("cwd")
            capture_session = event.pop("session_id")
            fixture.hook(kind, capture_session, **event)
        deadline = time.monotonic() + 10
        fairness = None
        while time.monotonic() < deadline:
            observed = fixture.worker()
            require(observed["running"] and observed["process_identity_verified"],
                    "Worker exited while code work or capture preparation remained pending")
            if (observed["worker"]["heartbeat_at_ms"] > initial_heartbeat and
                    observed["capture"]["awaiting_provider"] > initial_prepared):
                fairness = observed
                break
            time.sleep(0.1)
        require(fairness is not None, "Code work starved heartbeat or durable capture preparation")
        stages["capture_heartbeat_during_code"] = {
            "heartbeat_before": initial_heartbeat,
            "heartbeat_after": fairness["worker"]["heartbeat_at_ms"],
            "prepared_before": initial_prepared,
            "prepared_after": fairness["capture"]["awaiting_provider"],
        }
        terminate_verified_worker(binary, started["worker"])
        require(not fixture.worker()["running"], "Killed worker still owns its lock")
        require(fixture.queued_rows() == 1, "A crash lost or duplicated its project job")
        recovering_at = time.monotonic()
        fixture.worker("start")
        stages["recovered"] = fixture.wait_ready("crash-recovery")
        stages["recovery_background_index_seconds"] = round(time.monotonic() - recovering_at, 4)
        fixture.stop()
        stages["equivalence_recovery"] = fixture.compare_fresh("recovery")
        fixture.git("add", "--all")
        fixture.git("commit", "-m", "recovered code changes")
        stages["recovery_commit"] = fixture.index(expected_analyzed=0)
        stages["final_unchanged"] = fixture.index(expected_analyzed=0, expected_read=0)
        checks += ["mid_batch_atomic_visibility", "verified_process_crash", "durable_recovery",
                   "fresh_equivalence_after_restart", "recovery_does_not_duplicate_rows",
                   "capture_prepares_while_code_work_is_paused", "heartbeat_advances_while_code_work_is_paused"]
        engine_timings = {"initial": stages["initial_background_index_seconds"],
                          "recovery": stages["recovery_background_index_seconds"],
                          "index_max": max(item["elapsed_seconds"] for item in fixture.index_timings),
                          "fresh_max": max(value["fresh_index_seconds"] for value in stages.values()
                                           if isinstance(value, dict) and "fresh_index_seconds" in value)}
        result = {"passed": True, "files": count, "generation": generation,
                  "independent_changed_paths": independent, "renamed_path": renamed_relative,
                  "stages": stages, "progress": fixture.progress, "hooks": fixture.hooks,
                  "commands": fixture.commands, "index_timings": fixture.index_timings, "checks": checks,
                  "watchdog": fixture.watchdog, "engine_timings_seconds": engine_timings,
                  "maximum_engine_operation_seconds": max(engine_timings.values()),
                  "heartbeat_monitors": fixture.heartbeat_monitors,
                  "diagnostic_poll_attempts": len(fixture.polls),
                  "diagnostic_poll_busy_attempts": sum(event.get("stderr") == BUSY_ERROR for event in fixture.polls)}
        (base / "result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
        return result
    finally:
        if fixture.db.exists():
            fixture.stop()


def controls_case(binary, base, env):
    fixture, generation, leaves, independent = prepare_generated(binary, base, 96, env)
    evidence, checks = {}, []
    session = "phase4-controls"
    try:
        fixture.stop()
        fixture.index()
        provider = fixture.project / "src/phase4_provider.rs"
        consumer = fixture.project / "src/phase4_consumer.rs"
        with (fixture.project / "src/lib.rs").open("a", encoding="utf-8") as output:
            output.write("pub mod phase4_provider;\npub mod phase4_consumer;\n")
        provider.write_text("pub fn target() {}\npub fn target() {}\n", encoding="utf-8")
        consumer.write_text("use crate::phase4_provider::target;\npub fn invoke() { target(); }\n", encoding="utf-8")
        fixture.index()
        with closing(sqlite3.connect(fixture.db)) as connection:
            before = connection.execute(
                "SELECT resolution FROM codebase_edges WHERE project_id=? AND source_path=? "
                "AND kind='call' AND lookup_name='target'", (fixture.project_id, "src/phase4_consumer.rs")).fetchall()
            require(before and all(row[0] == "ambiguous" for row in before), "Ambiguous fixture resolved arbitrarily")
        fixture.git("add", "--all")
        fixture.git("commit", "-m", "ambiguous reference control")
        fixture.index(expected_analyzed=0)
        provider.write_text("pub fn target() {}\n", encoding="utf-8")
        evidence["ambiguity_resolved"] = fixture.index(expected_analyzed=1, expected_read=1)
        impact = fixture.cli("code", "impact", "src/phase4_provider.rs", "--symbol", "target")
        require(any(row["path"] == "src/phase4_consumer.rs" and row["name"] == "invoke"
                    for row in impact["callers"]), "An unchanged consumer was not re-resolved after a definition changed")
        provider.write_text("pub fn replacement() {}\n", encoding="utf-8")
        fixture.index(expected_analyzed=1, expected_read=1)
        missing = fixture.cli("code", "impact", "src/phase4_provider.rs", "--symbol", "target")
        require(missing.get("reason") == "target_not_found", "Removed definition is still exposed")
        with closing(sqlite3.connect(fixture.db)) as connection:
            require(connection.execute(
                "SELECT COUNT(*) FROM codebase_edges WHERE project_id=? AND source_path=? "
                "AND lookup_name='target' AND resolution='resolved'",
                (fixture.project_id, "src/phase4_consumer.rs")).fetchone()[0] == 0,
                "Unchanged source retained an edge to a removed definition")
        provider.write_text("pub fn target() {}\n", encoding="utf-8")
        fixture.index(expected_analyzed=1, expected_read=1)
        evidence["equivalence_references"] = fixture.compare_fresh("references")
        checks += ["previously_ambiguous_target_recomputed", "unchanged_consumers_relinked", "removed_definition_edges_retired"]

        # Activity alone reconciles an external edit; no edit event or code query is sent.
        fixture.hook("SessionStart", session, source="startup")
        fixture.worker("start")
        baseline = fixture.wait_ready("control-start")
        with provider.open("a", encoding="utf-8") as output:
            output.write("pub fn phase4_external_change() {}\n")
        deadline, observed = time.monotonic() + 60, None
        while time.monotonic() < deadline:
            state = fixture.status()
            with closing(sqlite3.connect(fixture.db)) as connection:
                exists = connection.execute(
                    "SELECT EXISTS(SELECT 1 FROM codebase_symbols WHERE project_id=? AND name=?)",
                    (fixture.project_id, "phase4_external_change")).fetchone()[0]
            if state["state"] == "ready" and exists:
                observed = state
                break
            require(fixture.worker()["heartbeat_fresh"], "Periodic reconciliation starved heartbeat")
            time.sleep(0.25)
        require(observed is not None, "Active worker did not reconcile an external edit without a hint")
        evidence["periodic_external_change"] = observed
        with provider.open("a", encoding="utf-8") as output:
            output.write("pub fn phase4_edit_hint() {}\n")
        hinted_at = time.monotonic()
        fixture.hook("PostToolUse", session, turn_id="phase4-controls-turn", tool_name="Write",
                     tool_use_id="phase4-edit-hint", tool_input={"file_path": str(provider), "content": "visible edit"},
                     tool_response={"output": "updated"})
        deadline, hinted = time.monotonic() + 10, None
        while time.monotonic() < deadline:
            state = fixture.status()
            with closing(sqlite3.connect(fixture.db)) as connection:
                exists = connection.execute(
                    "SELECT EXISTS(SELECT 1 FROM codebase_symbols WHERE project_id=? AND name=?)",
                    (fixture.project_id, "phase4_edit_hint")).fetchone()[0]
            if state["state"] == "ready" and exists:
                hinted = state
                break
            time.sleep(0.1)
        require(hinted is not None, "Edit hint did not cause reconciliation")
        evidence["edit_hint"] = {"elapsed_seconds": round(time.monotonic() - hinted_at, 3), "status": hinted}
        fixture.hook("SessionEnd", session, reason="other")
        fixture.stop()
        checks += ["periodic_external_edits_while_active", "post_tool_edit_hint", "hook_avoids_synchronous_indexing"]

        fixture.git("add", "--all")
        fixture.git("commit", "-m", "control reference and periodic changes")
        fixture.index(expected_analyzed=0)
        worktree = base / "worktree"
        fixture.git("worktree", "add", "--quiet", "-b", "phase4-worktree", str(worktree), "HEAD")
        work_index = fixture.cli("code", "index", project=worktree)
        require(work_index["state"] == "ready", "Separate worktree was not indexed")
        work_id = fixture.cli("status", project=worktree)["status"]["project_id"]
        require(work_id != fixture.project_id, "Worktrees share the same code scope")
        with (worktree / "src/phase4_provider.rs").open("a", encoding="utf-8") as output:
            output.write("pub fn phase4_worktree_only() {}\n")
        require(fixture.cli("code", "index", project=worktree)["analyzed_files"] == 1,
                "Worktree edit reanalyzed unrelated source files")
        with McpClient(binary, fixture.db, fixture.project, True, env=env) as client:
            other = mcp_call(client, worktree, "context", query="phase4_worktree_only")
            require(other["results"][0]["name"] == "phase4_worktree_only", "Host-selected worktree was not used")
            no_symbol(mcp_call(client, fixture.project, "context", query="phase4_worktree_only"), "phase4_worktree_only")
        evidence["worktree"] = {"main_project_id": fixture.project_id, "other_project_id": work_id}
        checks.append("worktree_views_are_independent")

        fixture.hook("SessionStart", session + "-queued-old-branch", source="startup")
        require(fixture.queued_rows() == 1, "Old-branch request was not queued")
        fixture.git("switch", "--detach", "HEAD")
        evidence["detached"] = fixture.index(expected_analyzed=0)
        detached_status = fixture.status()
        require(detached_status["branch"] != "main" and detached_status["head"] == fixture.git("rev-parse", "HEAD"),
                "Detached HEAD was not independently stamped")
        evidence["equivalence_detached"] = fixture.compare_fresh("detached")
        fixture.git("switch", "main")
        fixture.index(expected_analyzed=0)
        checks += ["detached_head_stamp", "queued_previous_branch_work_discarded"]

        # Native compatibility guards may refuse mutation while unrelated old runtimes exist.
        # Such a refusal must preserve the queue; unit tests cover the positive guarded TX.
        fixture.hook("SessionStart", session + "-maintenance", source="startup")
        pending_before = fixture.queued_rows()
        maintenance = fixture.cli("lifecycle", "prepare-update", success=None, timeout=30)
        if maintenance.returncode != 0:
            require(fixture.queued_rows() == pending_before, "Refused maintenance damaged a code job")
            evidence["maintenance"] = {"executed": False, "refused": True,
                                       "stderr": maintenance.stderr[-2000:], "queue_preserved": True}
            checks.append("refused_maintenance_preserves_pending_code")
        else:
            report = json.loads(maintenance.stdout)
            token = report["lifecycle"]["token"]
            try:
                denied = fixture.cli("code", "index", success=None, timeout=30)
                require(denied.returncode != 0, "Maintenance allowed code publication")
                denied_start = fixture.cli("worker", "start", success=None, timeout=30)
                require(denied_start.returncode == 1 and denied_start.stderr.strip() ==
                        "cdx-mem: This request conflicts with an existing or forgotten memory.",
                        "Maintenance worker start did not return the expected conflict")
                stopped = fixture.worker()
                require(not stopped["running"] and not stopped["lock_held"],
                        "Maintenance started background code work")
                with closing(sqlite3.connect(fixture.db)) as connection:
                    require(connection.execute("SELECT enabled,stop_requested FROM capture_worker_control WHERE id=1").fetchone() == (0, 1),
                            "Rejected maintenance start reenabled worker control")
            finally:
                fixture.cli("lifecycle", "activate", "--token", token)
            fixture.index()
            evidence["maintenance"] = {"executed": True, "publication_blocked": True,
                                       "worker_start_conflict": True, "worker_control_disabled": True}
            checks.append("maintenance_blocks_code_publication")
        fixture.hook("SessionStart", session + "-purge", source="startup")
        queued_before = fixture.queued_rows()
        purge = fixture.cli("lifecycle", "purge", "--confirm-project-id", fixture.project_id,
                            success=None, timeout=30)
        if purge.returncode != 0:
            require(fixture.queued_rows() == queued_before, "Refused purge damaged a code job")
            evidence["purge"] = {"executed": False, "refused": True,
                                 "stderr": purge.stderr[-2000:], "queue_preserved": True}
            checks.append("refused_purge_preserves_pending_code")
        else:
            with closing(sqlite3.connect(fixture.db)) as connection:
                for table in (*SEMANTIC_TABLES, "codebase_jobs"):
                    require(connection.execute(f"SELECT COUNT(*) FROM {table} WHERE project_id=?",
                                               (fixture.project_id,)).fetchone()[0] == 0,
                            f"Purge left project rows in {table}")
                require(connection.execute("SELECT COUNT(*) FROM codebase_files WHERE project_id=?",
                                           (work_id,)).fetchone()[0] > 0, "Purge deleted a different worktree")
            require(fixture.status()["state"] == "blocked", "Purged project can still deliver code")
            fixture.cli("lifecycle", "reenable-project", "--confirm-project-id", fixture.project_id)
            fixture.index()
            evidence["purge"] = {"executed": True, "scoped": True, "pending_job_removed": True}
            checks.append("purge_removes_pending_code_and_preserves_other_worktrees")
        (base / "result.json").write_text(json.dumps({"passed": True, "checks": checks,
            "evidence": evidence, "commands": fixture.commands, "hooks": fixture.hooks}, indent=2), encoding="utf-8")
        return {"passed": True, "checks": checks, "evidence": evidence}
    finally:
        if fixture.db.exists():
            fixture.stop()


def unborn_case(binary, base, env):
    generator = generator_module()
    generator.generate(base, 96, 2026100)
    project = base / "repo"
    fixture = Fixture(binary, base, project, env)
    fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
    try:
        fixture.stop()
        fixture.identify()
        first = fixture.index()
        require(fixture.status().get("head") is None, "Unborn branch was given an invented commit")
        source = next(project.glob("src/area_*/**/item_*.rs"))
        with source.open("a", encoding="utf-8") as output:
            output.write("\npub fn phase4_unborn_change() {}\n")
        # Unborn files remain untracked: rehashing them is valid, reparsing is not.
        changed = fixture.index(expected_analyzed=1)
        require(changed["read_files"] >= 1, "The changed unborn source was not read")
        fixture.compare_fresh("unborn")
        fixture.git("add", "--all")
        fixture.git("commit", "-m", "first actual commit")
        committed = fixture.index(expected_analyzed=0)
        require(fixture.status().get("head"), "First commit was not captured in the code stamp")
        return {"passed": True, "checks": ["unborn_branch", "unborn_incremental_edit", "first_commit_without_reparse"],
                "initial": first, "changed": changed, "committed": committed}
    finally:
        fixture.stop()


def verify(binary, base, sizes):
    self_check()
    profile = base / "profile"
    profile.mkdir()
    env = safe_mock_environment(profile, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", CARGO_NET_OFFLINE="true",
               RUSTUP_AUTO_INSTALL="0", CDX_MEM_WORKER_TEST_IDLE_MS="300")
    toolchain = subprocess.run(["rustup", "which", "cargo"], capture_output=True, text=True, timeout=30)
    require(toolchain.returncode == 0, "The installed Cargo toolchain could not be located")
    env["PATH"] = str(Path(toolchain.stdout.strip()).parent) + os.pathsep + env["PATH"]
    env["CARGO_HOME"] = str(profile / "cargo")
    Path(env["CARGO_HOME"]).mkdir()
    results = []
    measured_10k_seconds = None
    for count in sizes:
        results.append(scale_case(binary, base / f"files-{count}", count, env, measured_10k_seconds))
        if count == 10000:
            measured_10k_seconds = results[-1]["maximum_engine_operation_seconds"]
        log("scale-complete", files=count, checks=len(results[-1]["checks"]))
    controls = controls_case(binary, base / "controls", env)
    unborn = unborn_case(binary, base / "unborn", env)
    return {"passed": True, "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
            "generator_sha256": sha256((ROOT / "scripts/benchmarks/codebase.py").read_bytes()).hexdigest(),
            "goal_scale_gate_passed": set(sizes) >= {10000, 100000} and sizes.index(10000) < sizes.index(100000),
            "sizes": sizes, "scales": results, "controls": controls, "unborn": unborn, "model_calls": 0}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--sizes", type=int, nargs="+", default=[10000, 100000])
    parser.add_argument("--self-check", action="store_true")
    args = parser.parse_args()
    if args.self_check:
        print(canonical(self_check()))
        return
    require(args.artifacts is not None and min(args.sizes) >= 64 and len(set(args.sizes)) == len(args.sizes),
            "Use a new --artifacts directory and distinct --sizes of at least 64")
    args.artifacts.mkdir(parents=True, exist_ok=False)
    result = verify(args.binary.resolve(strict=True), args.artifacts.resolve(), args.sizes)
    (args.artifacts / "result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(canonical({"passed": result["passed"], "sizes": result["sizes"],
                     "goal_scale_gate_passed": result["goal_scale_gate_passed"],
                     "binary_sha256": result["binary_sha256"]}))


if __name__ == "__main__":
    main()
