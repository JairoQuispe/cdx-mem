"""Atomic capture/code admission through real initialized MCP; no provider/model.

A fixture-only SQLite trigger consumes the existing admission deadline. Accepted
SessionStart must retain both its event and code request before the first prompt.
"""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import threading
import time

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "tests"))
from memory_e2e import safe_mock_environment
from memory_codebase_autocontext import POLICY, READY_WAITER, ROUTES
from memory_lifecycle_e2e import ProcessIdentity
from memory_protocol import McpClient, decode_result, initialize_project, require
from memory_worker import json_command, worker_state

BLOCK = re.compile(r"<cdx-mem-context>\s*(.*?)\s*</cdx-mem-context>", re.S)
SLOW_SQL = "WITH RECURSIVE slow(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM slow WHERE n<?) SELECT count(*) FROM slow"


def encoded(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True)


def calibrate(base):
    with closing(sqlite3.connect(base / "calibration.sqlite3")) as connection:
        samples = []
        count = 2_000_000
        started = time.monotonic()
        connection.execute(SLOW_SQL, (count,)).fetchone()
        elapsed = time.monotonic() - started
        samples.append({"iterations": count, "elapsed_ms": elapsed * 1000})
        count = math.ceil(count * 1.20 / elapsed)
        started = time.monotonic()
        connection.execute(SLOW_SQL, (count,)).fetchone()
        elapsed = time.monotonic() - started
        samples.append({"iterations": count, "elapsed_ms": elapsed * 1000})
    result = {"sqlite_version": sqlite3.sqlite_version, "target_seconds": 1.20,
              "iterations": count, "samples": samples,
              "limit": "Python SQLite calibration; actual original-binary hook time is measured independently."}
    (base / "calibration.json").write_text(encoded(result) + "\n", encoding="utf-8")
    return count


def snapshot(db, project_id, actor, identity=None):
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.025)) as connection:
        connection.row_factory = sqlite3.Row
        connection.execute("BEGIN")
        row = connection.execute("SELECT j.phase,j.requested,j.request_seq,j.consumed_seq,j.next_scan,j.completed,j.total,j.generation,j.last_error,s.generation AS snapshot_generation,s.indexed_at,c.generation AS context_generation,c.truncated FROM codebase_jobs j LEFT JOIN codebase_state s ON s.project_id=j.project_id LEFT JOIN codebase_context_state c ON c.project_id=j.project_id WHERE j.project_id=?", (project_id,)).fetchone()
        control = connection.execute("SELECT enabled,stop_requested,pid,birth,token,heartbeat_at_ms FROM capture_worker_control WHERE id=1").fetchone()
        state = connection.execute("SELECT state,generation FROM lifecycle_meta WHERE id=1").fetchone()
        lease = connection.execute("SELECT w.pid,w.birth,w.generation,m.generation AS current_generation FROM lifecycle_worker w JOIN lifecycle_meta m ON m.id=1 WHERE w.token=(SELECT token FROM capture_worker_control WHERE id=1)").fetchone()
        project = connection.execute("SELECT generation,blocked FROM lifecycle_projects WHERE project_id=?", (project_id,)).fetchone()
        actor_rows = connection.execute("SELECT COUNT(*) FROM codebase_sessions WHERE project_id=? AND session_id=?", (project_id, actor)).fetchone()[0]
        event_rows = [dict(value) for value in connection.execute("SELECT kind,received_at_ms FROM capture_events WHERE session_id=? ORDER BY seq", (actor,))]
    wall = time.time_ns() // 1_000_000
    return {"wall_ms": wall, "job": dict(row) if row is not None else None,
            "actor_codebase_sessions": actor_rows, "capture_events": event_rows,
            "worker_control": dict(control) if control is not None else None,
            "worker_verified_alive": identity.alive() if identity is not None else None,
            "lifecycle": dict(state) if state is not None else None,
            "worker_lifecycle": dict(lease) if lease is not None else None,
            "project_lifecycle": dict(project) if project is not None else None,
            "read_snapshot": "one read-only SQLite transaction for event, actor, job and lifecycle metadata",
            "note": "Lifecycle flags are recorded; no internal client-ticket authorization result is invented."}


def case(root, binary, count, name, delayed):
    base = root / name
    base.mkdir(exist_ok=False)
    env = safe_mock_environment(base, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", CDX_MEM_CAPTURE_TRACE="1")
    project = base / "project"
    initialize_project(project)
    (project / ".codex").mkdir()
    (project / ".codex/memory.json").write_text(encoded(POLICY), encoding="utf-8")
    (project / "src").mkdir()
    for relative in ROUTES:
        (project / relative).write_text("pub fn phase5_route() {}\n", encoding="utf-8")
    (project / "src/lib.rs").write_text("".join(f"pub mod {Path(relative).stem};\n" for relative in ROUTES), encoding="utf-8")
    for arguments in (("add","--all"),("commit","-m","Omission diagnostic fixture")):
        result = subprocess.run(["git","-C",str(project),"-c","user.name=Fixture","-c","user.email=fixture@example.invalid","-c","commit.gpgsign=false","-c","core.hooksPath="+str(base/"no-hooks"),*arguments],env=env,capture_output=True,text=True,timeout=30)
        require(result.returncode == 0,"Could not commit isolated fixture")
    db = Path(env["CODEX_HOME"]) / "memory/cdx-mem/memory.sqlite3"
    env["CDX_MEM_DB"] = str(db)
    call = lambda *args, **kwargs: json_command(binary, db, project, *args, env=env, **kwargs)
    call("save", input_data={"kind":"pending","title":"Synthetic diagnostic pending","text":"Synthetic pending body."})
    call("worker","stop")
    index = call("code","index")
    project_id = call("status")["status"]["project_id"]
    actor = "admission-" + name
    if delayed:
        trigger = "CREATE TRIGGER fixture_slow_start AFTER INSERT ON capture_events WHEN NEW.kind='SessionStart' BEGIN SELECT count(*) FROM (WITH RECURSIVE slow(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM slow WHERE n<" + str(count) + ") SELECT n FROM slow); END;"
        with closing(sqlite3.connect(db)) as connection:
            connection.executescript(trigger)
        (base / "injected-trigger.sql").write_text(trigger + "\n", encoding="utf-8")
    waiter = base / "ready-hook.py"
    waiter.write_text(READY_WAITER, encoding="utf-8")
    done = threading.Event()
    identity = None
    report = {"delayed":delayed,"binary_sha256":sha256(binary.read_bytes()).hexdigest(),"index":index,
              "database":str(db),"project_id":project_id,"actor":actor,"cwd":str(project),
              "scope":"Real initialized MCP hook_event plus Python readiness waiter; no Codex provider.",
              "waiter_sha256":sha256(waiter.read_bytes()).hexdigest(),"calls":[]}
    try:
        with McpClient(binary, db, project, require_host_scope=True, env=env) as client:
            worker = worker_state(call("worker","start"))
            require(worker["running"], "Diagnostic worker did not start")
            identity = ProcessIdentity(worker["worker"], binary)
            report["worker_start"] = worker
            metadata = {"threadId":actor,"codex/sandbox-state":{"sandboxCwd":project.resolve().as_uri()}}
            common = {"cwd":str(project),"session_id":actor}

            def monitor():
                with (base / "timeline.jsonl").open("x", encoding="utf-8") as output:
                    while not done.is_set():
                        try:
                            output.write(encoded(snapshot(db, project_id, actor, identity)) + "\n")
                            output.flush()
                        except sqlite3.OperationalError as error:
                            output.write(encoded({"wall_ms":time.time_ns()//1_000_000,"read_error":str(error)}) + "\n")
                        done.wait(0.05)

            monitor_thread = threading.Thread(target=monitor, daemon=True)
            monitor_thread.start()

            def hook(kind, **extra):
                event = {**common,"hook_event_name":kind,**extra}
                before = snapshot(db, project_id, actor, identity)
                started = time.monotonic()
                result = decode_result(client.call_result("hook_event",{"event":event},metadata=metadata))
                elapsed = (time.monotonic()-started)*1000
                row = {"event":event,"metadata":metadata,"before":before,"elapsed_ms":elapsed,
                       "result":result,"after":snapshot(db, project_id, actor, identity)}
                report["calls"].append(row)
                return row

            start = hook("SessionStart",source="startup")
            waiter_started = time.monotonic()
            result = subprocess.run([sys.executable,"-I","-B",str(waiter),str(db),str(base/"waiter.jsonl")],
                input=encoded({**common,"hook_event_name":"SessionStart","source":"startup"}),
                cwd=project,env=env,capture_output=True,text=True,encoding="utf-8",timeout=16)
            report["waiter"] = {"exit_code":result.returncode,"stdout":result.stdout,"stderr":result.stderr,
                                "elapsed_ms":(time.monotonic()-waiter_started)*1000,
                                "after":snapshot(db,project_id,actor,identity)}
            prompt = hook("UserPromptSubmit",turn_id="probe",prompt="phase5_route")
            report["ping"] = client.request("ping")
            context = prompt["result"].get("hookSpecificOutput",{}).get("additionalContext","")
            blocks = [json.loads(m.group(1)) for m in BLOCK.finditer(context)]
            report["prompt_hints"] = [h for b in blocks for h in b.get("code_hints",[])]
            deadline = time.monotonic()+15
            while time.monotonic()<deadline:
                now = snapshot(db,project_id,actor,identity)
                if now["job"]["phase"]=="ready" and now["job"]["requested"]==0:
                    report["ready_after_prompt"] = now
                    break
                time.sleep(0.025)
            hook("SessionEnd",reason="other")
            client.stderr.seek(0)
            (base/"mcp.stderr.log").write_bytes(client.stderr.read())
    finally:
        done.set()
        if "monitor_thread" in locals():monitor_thread.join(timeout=2)
        if identity is not None:identity.close()
        report["cleanup"] = worker_state(call("worker","stop"))
        (base/"result.json").write_text(json.dumps(report,ensure_ascii=False,indent=2)+"\n",encoding="utf-8")
    diagnostics=db.with_suffix(".capture-diagnostics.jsonl")
    rows=[json.loads(line) for line in diagnostics.read_text(encoding="utf-8").splitlines()]
    report["enqueue_failures"] = [row for row in rows if row["code"]=="codebase_enqueue_failed"]
    report["startup_event_count"] = sum(row["kind"]=="SessionStart" for row in report["calls"][0]["after"]["capture_events"])
    report["startup_session_rows"] = report["calls"][0]["after"]["actor_codebase_sessions"]
    report["hook_within_two_seconds"] = report["calls"][0]["elapsed_ms"]<=2000
    (base/"result.json").write_text(json.dumps(report,ensure_ascii=False,indent=2)+"\n",encoding="utf-8")
    require(report["startup_event_count"] == 1 and report["startup_session_rows"] == 1,
            "Accepted SessionStart lost its durable code actor after committing capture")
    require(start["after"]["job"]["request_seq"] > start["before"]["job"]["request_seq"],
            "Accepted SessionStart did not atomically retain its code request")
    require(not report["enqueue_failures"], "Accepted capture still has a post-commit enqueue failure")
    require(report["hook_within_two_seconds"], "Admission exceeded the native two-second hook budget")
    if delayed:
        require(start["elapsed_ms"] > 1000, "Injected admission delay did not cross the original one-second deadline")
    require(report["waiter"]["exit_code"] == 0 and json.loads(report["waiter"]["stdout"]) == {},
            "Readiness prerequisite failed; a waiter timeout is not a positive test")
    require(len(report["prompt_hints"]) == 3 and all(row["confidence"] == "high" and row["reason"] == "exact_match" for row in report["prompt_hints"]),
            "The first prompt did not receive three current high-confidence code hints")
    require(report["ping"] == {} and start["after"]["worker_verified_alive"] and prompt["after"]["worker_verified_alive"],
            "Admission closed MCP or lost the verified worker")
    require(not report["cleanup"]["running"] and not report["cleanup"]["lock_held"], "Admission worker did not stop")
    return {"case":base.name,"start_ms":round(report["calls"][0]["elapsed_ms"]),
            "event_count":report["startup_event_count"],"actor_rows":report["startup_session_rows"],
            "waiter_exit":report["waiter"]["exit_code"],"hints":len(report["prompt_hints"]),
            "enqueue_failures":len(report["enqueue_failures"]),"within_2s":report["hook_within_two_seconds"],
            "worker_running_after_cleanup":report["cleanup"]["running"]}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",required=True,type=Path)
    parser.add_argument("--artifacts",required=True,type=Path)
    args=parser.parse_args()
    args.artifacts=args.artifacts.resolve()
    args.artifacts.mkdir(parents=True,exist_ok=False)
    count=calibrate(args.artifacts)
    binary=args.binary.resolve(strict=True)
    rows=[case(args.artifacts,binary,count,"control",False)]
    for number in range(3):
        rows.append(case(args.artifacts,binary,count,"delayed-"+str(number+1),True))
    (args.artifacts/"summary.json").write_text(json.dumps(rows,indent=2)+"\n",encoding="utf-8")
    print(encoded(rows),flush=True)


if __name__=="__main__":main()
