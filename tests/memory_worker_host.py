"""Synthetic Windows scheduled worker launch; no installed task or real profile.

The owned MCP process is put in a non-breakaway, kill-on-close Job. The worker
must be started by Task Scheduler, survive that Job's termination, retain its
PID/birth, then exit through the normal stop API. Timings are diagnostic.
"""
import argparse
from contextlib import closing
import csv
import ctypes
from ctypes import wintypes
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
import uuid

from memory_e2e import safe_mock_environment
from memory_lifecycle_e2e import ProcessIdentity, metadata
from memory_protocol import DEFAULT_BINARY, McpClient, decode_result, initialize_project, require
from memory_worker import json_command, wait_until, worker_state
from memory_worker_ipc import read_manifest_when_available


class ContainedJob:
    def __init__(self, process):
        class BASIC(ctypes.Structure):
            _fields_ = [("ProcessTime", ctypes.c_int64), ("JobTime", ctypes.c_int64),
                        ("Flags", wintypes.DWORD), ("Min", ctypes.c_size_t), ("Max", ctypes.c_size_t),
                        ("Processes", wintypes.DWORD), ("Affinity", ctypes.c_size_t),
                        ("Priority", wintypes.DWORD), ("Scheduling", wintypes.DWORD)]
        class IO(ctypes.Structure):
            _fields_ = [(name, ctypes.c_uint64) for name in
                        ("ReadOps", "WriteOps", "OtherOps", "ReadBytes", "WriteBytes", "OtherBytes")]
        class EXTENDED(ctypes.Structure):
            _fields_ = [("Basic", BASIC), ("IO", IO), ("ProcessMemory", ctypes.c_size_t),
                        ("JobMemory", ctypes.c_size_t), ("PeakProcess", ctypes.c_size_t),
                        ("PeakJob", ctypes.c_size_t)]
        self.kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self.kernel.CreateJobObjectW.argtypes = (ctypes.c_void_p, wintypes.LPCWSTR)
        self.kernel.CreateJobObjectW.restype = wintypes.HANDLE
        self.kernel.SetInformationJobObject.argtypes = (wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD)
        self.kernel.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
        self.kernel.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
        self.kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
        self.handle = self.kernel.CreateJobObjectW(None, None)
        require(self.handle, "Cannot create the fixture Job")
        try:
            limits = EXTENDED()
            limits.Basic.Flags = 0x2000  # KILL_ON_JOB_CLOSE, deliberately no BREAKAWAY_OK.
            require(self.kernel.SetInformationJobObject(self.handle, 9, ctypes.byref(limits), ctypes.sizeof(limits)),
                    "Cannot configure the fixture Job")
            require(self.kernel.AssignProcessToJobObject(self.handle, wintypes.HANDLE(int(process._handle))),
                    "Cannot contain the owned MCP process")
        except BaseException:
            self.close()
            raise

    def terminate(self):
        require(self.kernel.TerminateJobObject(self.handle, 1), "Cannot terminate the fixture Job")

    def close(self):
        if self.handle:
            self.kernel.CloseHandle(self.handle)
            self.handle = None


def task_names():
    result = subprocess.run([str(Path(os.environ["SystemRoot"]) / "System32/schtasks.exe"),
                             "/Query", "/FO", "CSV", "/NH"], capture_output=True, timeout=8,
                            creationflags=subprocess.CREATE_NO_WINDOW)
    require(result.returncode == 0, "Cannot inventory scheduler tasks")
    rows = csv.reader(io.StringIO(result.stdout.decode("oem", "replace")))
    return {row[0] for row in rows if row and row[0].lstrip("\\").startswith("cdx-mem-worker-")}


def owned_windows(pid):
    user = ctypes.WinDLL("user32", use_last_error=True)
    callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    user.GetWindowThreadProcessId.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.DWORD))
    user.IsWindowVisible.argtypes = (wintypes.HWND,)
    user.GetClassNameW.argtypes = (wintypes.HWND, wintypes.LPWSTR, ctypes.c_int)
    windows = []
    @callback
    def visit(window, _):
        owner = wintypes.DWORD()
        user.GetWindowThreadProcessId(window, ctypes.byref(owner))
        if owner.value == pid:
            kind = ctypes.create_unicode_buffer(256)
            user.GetClassNameW(window, kind, len(kind))
            windows.append({"hwnd": int(window), "visible": bool(user.IsWindowVisible(window)), "class": kind.value})
        return True
    user.EnumWindows(visit, 0)
    return windows


def run(binary, base):
    require(os.name == "nt", "This suite requires Windows Task Scheduler")
    base.mkdir(parents=True, exist_ok=False)
    db, project = base / "memory.sqlite3", base / "project"
    initialize_project(project)
    (project / ".codex").mkdir()
    (project / ".codex/memory.json").write_text(json.dumps({"capture": {"enabled": True},
        "context": {"enabled": False}, "observer": {"enabled": False}, "codebase": {"enabled": False}}))
    env = safe_mock_environment(base, 1)
    env.update(CDX_MEM_DB=str(db), CDX_MEM_CAPTURE="1", CDX_MEM_CONTEXT="0", CDX_MEM_OBSERVER="0",
               CODEX_MEMORY_CONTEXT="1", GIT_ALLOW_PROTOCOL="file", GIT_TERMINAL_PROMPT="0",
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    cli = lambda *args, **kw: json_command(binary, db, project, *args, env=env, **kw)
    report = {"passed": False, "qualification": False, "binary_sha256": sha256(binary.read_bytes()).hexdigest()}
    before = task_names()
    client = identity = job = None
    error = None
    try:
        cli("save", input_data={"kind": "decision", "title": "Scheduled synthetic worker",
            "text": "We retain one synthetic memory in this owned project."})
        initial = worker_state(cli("worker", "status"))
        require(initial["enabled"] and not initial["stop_requested"] and not initial["running"],
                "Cold fixture must permit work without an existing worker")
        client = McpClient(binary, db, project, require_host_scope=True, env=env)
        job = ContainedJob(client.process)  # No hook has been sent before containment.
        client.__enter__()
        session = "scheduled-" + uuid.uuid4().hex
        event = {"hook_event_name": "SessionStart", "session_id": session, "cwd": str(project), "source": "startup"}
        started = time.perf_counter_ns()
        decode_result(client.call_result("hook_event", {"event": event}, metadata=metadata(project, session)))
        report["hook_roundtrip_ms"] = (time.perf_counter_ns() - started) / 1e6
        state = wait_until(lambda: (value if (value := worker_state(cli("worker", "status")))["running"] else None),
                           "scheduled worker readiness", seconds=12)
        report["worker_ready_observed_ms"] = (time.perf_counter_ns() - started) / 1e6
        identity = ProcessIdentity(state["worker"], binary)
        report["worker"] = identity.record
        report["owned_windows"] = owned_windows(identity.record["pid"])
        require(not any(window["visible"] for window in report["owned_windows"]), "Worker has a visible owned window")
        manifest = wait_until(lambda: read_manifest_when_available(db.with_suffix(".hook-ipc.json")),
                              "scheduled worker endpoint publication", seconds=10)
        require(manifest["options"]["context"] == "0", "Scheduled environment lost new-over-legacy precedence")
        require(Path(manifest["home"]).samefile(Path(env["CODEX_HOME"])), "Scheduled worker used a different CODEX_HOME")
        report["window_observation_limit"] = "EnumWindows covers windows owned by this PID; console-host windows require a separate probe."
        require(not list(base.glob("*.hook-ipc.worker-host-*")), "Launch sidecar or task XML remains after entry")
        require(task_names() == before, "Ephemeral scheduled definition was not removed at entry")
        job.terminate()
        client.process.wait(timeout=5)
        client.__exit__(Exception, None, None)
        client = None
        time.sleep(0.3)
        require(identity.alive(), "Scheduled worker died with the MCP Job")
        after = worker_state(cli("worker", "status"))
        require(after["worker"]["pid"] == identity.record["pid"] and
                after["worker"]["birth"] == identity.record["birth"], "Worker ownership changed after MCP death")
        with closing(sqlite3.connect("file:" + db.as_posix() + "?mode=ro", uri=True)) as connection:
            report["capture_events"] = connection.execute("SELECT count(*) FROM capture_events").fetchone()[0]
        require(report["capture_events"] == 1, "Scheduler duplicated or lost admitted capture")
        report["autonomy_after_mcp_job_termination"] = True
    except BaseException as caught:
        error = caught
        report["error"] = f"{type(caught).__name__}: {caught}"
    finally:
        cleanup_errors = []
        if client:
            try:
                client.__exit__(Exception, None, None)
            except Exception as caught:
                cleanup_errors.append(str(caught))
        if job:
            job.close()
        try:
            state = worker_state(cli("worker", "stop"))
            require(not state["running"] and not state["lock_held"], "Owned worker failed to stop")
            if identity:
                wait_until(lambda: not identity.alive(), "owned worker process exit", seconds=5)
            require(task_names() == before, "Owned scheduler task leaked")
            require(not list(base.glob("*.hook-ipc.worker-host-*")), "Owned scheduler sidecar leaked")
        except Exception as caught:
            cleanup_errors.append(str(caught))
        finally:
            if identity:
                identity.close()
        report["cleanup"] = {"passed": not cleanup_errors, "errors": cleanup_errors}
        report["passed"] = error is None and not cleanup_errors
        (base / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    require(report["passed"], report.get("error") or "; ".join(report["cleanup"]["errors"]))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    if args.artifacts:
        result = run(binary, args.artifacts.resolve())
    else:
        with tempfile.TemporaryDirectory(prefix="cdx-mem-worker-host-") as temp:
            result = run(binary, Path(temp) / "fixture")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
