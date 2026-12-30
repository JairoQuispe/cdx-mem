"""Real CLI install/update/uninstall/purge in disposable profiles; no models.

Legacy tests briefly keep a genuine 0.5 memory server alive. Run this suite alone
because the migration guard deliberately refuses unattributed legacy processes.
"""
import argparse
from contextlib import closing
import ctypes
from ctypes import wintypes
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from memory_e2e import codex_path, safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, McpClient, decode_result, initialize_project, require
from memory_worker import worker_state

OLD_BINARY = ROOT / "target/memory-phase5/final-b797c38c/codex-memory.exe"
OLD_SHA256 = "b797c38c39bb485cd8ece60e87fbdfa19ebb33bbddf7abea865d79816c96e939"
OLD_PACKAGE = ROOT / "target/memory-baseline/phase5-20261226T184555Z/plugins/codex-memory"
PRIOR_MODERN_PACKAGE = ROOT / "target/memory-checkpoint/903335d2e0/original-package"
PRIOR_MODERN_VERSION = "0.7.0"
PRIOR_MODERN_SHA256 = "5c5736b4cf1de9c47abda8566b54079b4e582ade9a42a5fda5785e4153ffbe69"
PACKAGE = ROOT / "plugins/cdx-mem"
CURRENT_VERSION = "0.10.0"
MANAGER = ROOT / "manage-memory.ps1"
MARKETPLACE = "memory-lifecycle-fixture"
SELECTOR = "cdx-mem@" + MARKETPLACE


def result_field(value, *fields):
    if isinstance(value, dict):
        if all(field in value for field in fields):
            return value
        for child in value.values():
            if isinstance(child, dict):
                found = result_field(child, *fields)
                if found is not None:
                    return found
    return None


def metadata(project, session="lifecycle-fixture"):
    return {"threadId": session, "codex/sandbox-state": {"sandboxCwd": project.resolve().as_uri()}}


def hook_input(template, event):
    """Match native MCP templates: preserve whole-value types; reject missing paths."""
    def field(path):
        value = event
        for key in path.split("."):
            require(isinstance(value, dict) and key in value, "Missing hook input placeholder: " + path)
            value = value[key]
        return value

    if isinstance(template, dict):
        return {key: hook_input(value, event) for key, value in template.items()}
    if isinstance(template, list):
        return [hook_input(value, event) for value in template]
    if not isinstance(template, str):
        return template
    pattern = r"\$\{([^{}]+)\}"
    whole = re.fullmatch(pattern, template)
    if whole:
        return field(whole[1])

    def embedded(match):
        value = field(match[1])
        return value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, separators=(",", ":"))
    return re.sub(pattern, embedded, template)


class Fixture:
    def __init__(self, base, binary, codex_exe, *, mock_port=1):
        self.base, self.binary = base, binary
        self.codex_exe = codex_exe
        self.env = safe_mock_environment(base, mock_port)
        self.home = Path(self.env["CODEX_HOME"])
        self.db = self.home / "memory/cdx-mem/memory.sqlite3"
        self.env["CDX_MEM_DB"] = str(self.db)
        self.env["CODEX_MEMORY_DB"] = str(self.db)
        self.projects = {key: base / key / "repo con espacios" for key in ("alpha", "beta")}
        for project in self.projects.values():
            project.parent.mkdir()
            initialize_project(project)
            (project / ".codex").mkdir()
            (project / ".codex/memory.json").write_text(json.dumps({"capture": {"enabled": True}, "context": {"enabled": False}, "observer": {"enabled": False}}), encoding="utf-8")
        self.project = self.projects["alpha"]
        self.market = base / "marketplace"
        (self.market / ".agents/plugins").mkdir(parents=True)
        (self.market / ".agents/plugins/marketplace.json").write_text(json.dumps({"name": MARKETPLACE, "plugins": [{"name": "cdx-mem",
            "source": {"source": "local", "path": "./plugins/cdx-mem"}, "policy": {"installation": "AVAILABLE", "authentication": "ON_INSTALL"}}]}), encoding="utf-8")
        self.source_package = self.market / "plugins/cdx-mem"
        self.source_package.parent.mkdir()
        self.log, self.clients = [], []
        self.old_runtime = None
        self.manager_calls = 0

    def process(self, command, *, data=None, expected=0, cwd=None, timeout=70, env=None):
        result = subprocess.run([str(item) for item in command], cwd=cwd or self.project, env=env or self.env,
            input=data, capture_output=True, timeout=timeout)
        self.log.append({"command": ["<maintenance-token>" if n and str(command[n-1]) == "--token" else str(item) for n, item in enumerate(command)],
                         "exit_code": result.returncode, "stdout_bytes": len(result.stdout), "stderr_bytes": len(result.stderr),
                         **({"failure_stderr": result.stderr.decode("utf-8", "replace")[-2000:]} if result.returncode else {})})
        if expected is not None:
            require(result.returncode == expected, f"Fixture command failed: {result.stderr.decode('utf-8','replace')[-1500:]}")
        return result

    def cli(self, *args, project=None, binary=None, data=None, expected=0):
        result = self.process([binary or self.binary, "--db", self.db, "--project", project or self.project, *args],
                              data=json.dumps(data, ensure_ascii=False).encode() if data is not None else None, expected=expected)
        return json.loads(result.stdout) if result.returncode == 0 else result

    def manage(self, action, *, expected=0, confirm=None, codex_exe=None, marketplace_root=None, env=None):
        command = [shutil.which("pwsh"), "-NoLogo", "-NoProfile", "-NonInteractive", "-File", MANAGER, "-Action", action,
                   "-CodexHome", self.home, "-CodexExe", codex_exe or self.codex_exe, "-DatabasePath", self.db, "-Project", self.project,
                   "-MarketplaceRoot", marketplace_root or self.market, "-Json"]
        require(command[0], "The management script requires PowerShell 7")
        if confirm is not None:
            command += ["-ConfirmProjectId", confirm]
        result = self.process(command, expected=None, env=env)
        outcome = json.loads(result.stdout) if result.stdout else {}
        self.manager_calls += 1
        self.write("manager-%02d-%s" % (self.manager_calls, action), {"exit_code": result.returncode, "outcome": outcome,
                   "stderr": result.stderr.decode("utf-8", "replace")[-2000:]})
        require(isinstance(outcome, dict) and "ok" in outcome,
                "Manager did not emit its JSON contract: " + result.stderr.decode("utf-8", "replace")[-2000:])
        if expected is not None:
            require(result.returncode == expected, "Manager command failed: " + json.dumps(outcome))
        if expected is None:
            outcome["fixture_exit_code"] = result.returncode
        return outcome

    def installed(self, outcome):
        selected = result_field(outcome, "installedPath")
        require(selected and selected["installedPath"], "Native install result omitted installedPath")
        installed = Path(selected["installedPath"]).resolve()
        require(installed.is_relative_to(self.home.resolve()), "Installed path escaped fake HOME")
        self.active_package = installed
        return installed

    def open_mcp(self, installed, server="cdx_mem"):
        spec = json.loads((installed / ".mcp.json").read_bytes())["mcpServers"][server]
        env = {**self.env, **spec.get("env", {})}
        client = McpClient(self.binary, self.db, self.project, command=[spec["command"], *spec["args"]], env=env, cwd=installed)
        client.__enter__()
        self.clients.append(client)
        return client

    def close_mcp(self, client):
        client.__exit__(None, None, None)
        self.clients.remove(client)

    def call(self, client, name, arguments, *, project=None, session="lifecycle-fixture"):
        return client.call_result(name, arguments, metadata=metadata(project or self.project, session))

    def rows(self, *ids):
        with closing(sqlite3.connect("file:" + self.db.as_posix() + "?mode=ro", uri=True)) as connection:
            return connection.execute("SELECT id,project_id,title,text FROM memories WHERE id IN (" + ",".join("?" for _ in ids) + ") ORDER BY id", ids).fetchall()

    def cleanup(self):
        errors = []
        for client in list(self.clients):
            try:
                self.close_mcp(client)
            except Exception as error:
                errors.append(str(error))
        if self.db.exists():
            try:
                value = worker_state(self.cli("worker", "stop", binary=self.old_runtime or self.binary))
                require(not value["running"] and not value["lock_held"], "Lifecycle worker did not stop")
            except Exception as error:
                errors.append(str(error))
            finally:
                self.write("cleanup", {"passed": not errors, "errors": errors})
        self.write("commands", self.log)
        return errors

    def write(self, name, value):
        (self.base / (name + ".json")).write_text(json.dumps(value, ensure_ascii=False, indent=2), encoding="utf-8")

    def lifecycle(self, *args):
        return self.cli("lifecycle", *args)["lifecycle"]

    def worker(self, action="status"):
        return worker_state(self.cli("worker", action))

    def hook(self, session, kind="SessionStart", **fields):
        event = {"hook_event_name": kind, "session_id": session, "cwd": str(self.project), **fields}
        package = self.active_package
        groups = json.loads((package / "hooks/hooks.json").read_bytes())["hooks"][kind]
        require(len(groups) == 1 and len(groups[0]["hooks"]) == 1,
                "Installed hook must have exactly one reviewed handler")
        hook = groups[0]["hooks"][0]
        require((package / "bin/cdx-mem.cjs").read_bytes() == (PACKAGE / "bin/cdx-mem.cjs").read_bytes(), "Installed hook bootstrap changed")
        if hook["type"] == "mcp_tool":
            common = {"transcript_path": None, "model": "lifecycle-fixture", "permission_mode": "default"}
            if kind == "SessionStart":
                common["source"] = "startup"
            arguments = hook_input(hook["input"], {**common, **event})
            client = self.open_mcp(package, server=hook["server"])
            try:
                return decode_result(self.call(client, hook["tool"], arguments, project=Path(event["cwd"]),
                                               session=event.get("agent_id") or event["session_id"]))
            finally:
                self.close_mcp(client)
        require(hook["type"] == "command" and hook["commandWindows"] == 'node.exe "$env:PLUGIN_ROOT/bin/cdx-mem.cjs" hook', "Unreviewed command hook")
        result = self.process([shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-Command", hook["commandWindows"]],
                    data=json.dumps(event, ensure_ascii=False).encode(), env={**self.env, "PLUGIN_ROOT": str(package)})
        return json.loads(result.stdout)


def hook_dispatch_self_check():
    """Exercise installed dispatch without a process, database, model or native API."""
    from tempfile import TemporaryDirectory
    from types import SimpleNamespace
    from unittest.mock import MagicMock, Mock, patch
    from memory_capture_e2e import HOOK_COMMAND, MCP_EVENTS, review_product_hooks

    def rejected(action):
        try:
            action()
        except AssertionError:
            return
        raise AssertionError("Invalid hook input/result was accepted")

    with TemporaryDirectory(prefix="memory-lifecycle-pure-hook-") as temporary, \
            patch("subprocess.Popen", side_effect=AssertionError("Native Popen forbidden")), \
            patch("subprocess.run", side_effect=AssertionError("Native run forbidden")):
        base = Path(temporary)
        installed = base / "installed"
        for relative in (".mcp.json", "hooks/hooks.json", "bin/cdx-mem.cjs"):
            destination = installed / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes((PACKAGE / relative).read_bytes())
        hooks = json.loads((installed / "hooks/hooks.json").read_bytes())
        review_product_hooks(hooks["hooks"])
        for kind in MCP_EVENTS:
            duplicate = json.loads(json.dumps(hooks["hooks"]))
            duplicate[kind][0]["hooks"].append({"type": "command", "commandWindows": HOOK_COMMAND + "-bootstrap",
                                                  "async": True, "timeout": 2, "additionalContextLimit": 0})
            rejected(lambda: review_product_hooks(duplicate))
        servers = json.loads((installed / ".mcp.json").read_bytes())
        servers["mcpServers"]["fixture_chosen"] = {"command": "not-executed-mcp", "args": ["chosen"],
                                                   "env": {"CHOSEN_SERVER": "yes"}}
        probe_input = {"typed": "${tool_input}", "array": ["${tool_input.count}"],
                       "text": "n=${tool_input.count}; stop=${stop_hook_active}", "nil": "${transcript_path}"}
        hooks["hooks"]["FixtureProbe"] = [{"hooks": [{"type": "mcp_tool", "server": "fixture_chosen",
                                                        "tool": "fixture_chosen_tool", "input": probe_input}]}]
        hooks["hooks"]["FixtureError"] = [{"hooks": [{"type": "mcp_tool", "server": "fixture_chosen",
                                                        "tool": "fixture_error", "input": {}}]}]
        (installed / ".mcp.json").write_text(json.dumps(servers), encoding="utf-8")
        (installed / "hooks/hooks.json").write_text(json.dumps(hooks), encoding="utf-8")
        fixture = Fixture.__new__(Fixture)
        fixture.active_package, fixture.binary, fixture.db = installed, base / "unused.exe", base / "unused.sqlite3"
        fixture.project, fixture.env, fixture.clients = base / "project", {"FIXTURE_ONLY": "yes"}, []
        fixture.project.mkdir()
        opened, expected = [], {"continue": True}
        fixture.process = Mock(side_effect=AssertionError("MCP probe used command fallback"))

        def make_client(*args, **kwargs):
            client = MagicMock()
            client.__enter__.return_value = client

            def result(name, arguments, metadata):
                return {"content": [{"type": "text", "text": json.dumps(expected)}],
                        "isError": name == "fixture_error"}
            client.call_result.side_effect = result
            opened.append((kwargs, client))
            return client

        with patch(__name__ + ".McpClient", side_effect=make_client):
            for kind, fields in (("SessionStart", {"source": "startup"}),
                                 ("UserPromptSubmit", {"turn_id": "stale-turn", "prompt": "limón 🧪"})):
                require(fixture.hook("stale-root", kind, **fields) == expected, "Installed MCP hook response changed")
                options, client = opened[-1]
                spec = servers["mcpServers"]["cdx_mem"]
                event = {"hook_event_name": kind, "session_id": "stale-root", "cwd": str(fixture.project),
                         "model": "lifecycle-fixture", "transcript_path": None, "permission_mode": "default", **fields}
                call = client.call_result.call_args
                require(options["command"] == [spec["command"], *spec["args"]] and options["cwd"] == installed
                        and call.args == ("hook_event", {"event": event})
                        and call.kwargs["metadata"] == metadata(fixture.project, "stale-root"), "MCP scope/input changed")
            require(fixture.hook("parent-root", "FixtureProbe", agent_id="child-actor", tool_input={"count": 3},
                                 stop_hook_active=False) == expected, "Text-only MCP probe response was not decoded")
            options, client = opened[-1]
            require(options["command"] == ["not-executed-mcp", "chosen"] and options["env"]["CHOSEN_SERVER"] == "yes"
                    and options["cwd"] == installed and client.call_result.call_args.args ==
                    ("fixture_chosen_tool", {"typed": {"count": 3}, "array": [3], "text": "n=3; stop=false", "nil": None})
                    and client.call_result.call_args.kwargs["metadata"] == metadata(fixture.project, "child-actor"),
                    "Installed server/tool/input or typed template was ignored")
            require(hook_input("${prompt}", {"prompt": "literal ${session_id}"}) == "literal ${session_id}",
                    "Substituted event text was recursively expanded")
            rejected(lambda: hook_input({"bad": "${missing.path}"}, {}))
            rejected(lambda: fixture.hook("failed-root", "FixtureError"))
            require(not fixture.clients and all(client.__exit__.call_count == 1 for _, client in opened),
                    "MCP hook client was not closed, including error response")
            fixture.process = Mock(return_value=SimpleNamespace(stdout=json.dumps(expected).encode()))
            with patch("shutil.which", return_value="not-executed-pwsh"):
                require(fixture.hook("command-root", "SessionEnd", reason="other") == expected, "Command fallback changed")
            command = fixture.process.call_args
            event = json.loads(command.kwargs["data"])
            require(command.args[0] == ["not-executed-pwsh", "-NoProfile", "-NonInteractive", "-Command",
                                       hooks["hooks"]["SessionEnd"][0]["hooks"][0]["commandWindows"]]
                    and event == {"hook_event_name": "SessionEnd", "session_id": "command-root",
                                  "cwd": str(fixture.project), "reason": "other"}
                    and command.kwargs["env"]["PLUGIN_ROOT"] == str(installed), "Command payload/flags changed")
    return {"passed": True, "checks": 7, "reviewed_product_handlers": 9, "primary_mcp_hooks": 4,
            "command_hooks": 5, "native_subprocesses": 0, "real_model_inferences": 0}


class ProcessIdentity:
    """Stable read-only Windows handle; no name-based or PID-only termination."""
    def __init__(self, record, binary):
        self.kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self.kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
        self.kernel.OpenProcess.restype = wintypes.HANDLE
        self.kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
        self.kernel.QueryFullProcessImageNameW.argtypes = (wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD))
        self.kernel.GetProcessTimes.argtypes = (wintypes.HANDLE, ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME), ctypes.POINTER(wintypes.FILETIME))
        self.kernel.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
        self.kernel.WaitForSingleObject.restype = wintypes.DWORD
        self.handle = self.kernel.OpenProcess(0x1000 | 0x00100000, False, record["pid"])
        require(self.handle, "Cannot inspect fixture worker")
        try:
            image, size = ctypes.create_unicode_buffer(32768), wintypes.DWORD(32768)
            require(self.kernel.QueryFullProcessImageNameW(self.handle, 0, image, ctypes.byref(size)), "Worker image unavailable")
            require(os.path.samefile(image.value, binary), "Worker image differs from deployed runtime")
            times = [wintypes.FILETIME() for _ in range(4)]
            require(self.kernel.GetProcessTimes(self.handle, *[ctypes.byref(item) for item in times]), "Worker birth unavailable")
            birth = times[0].dwLowDateTime | (times[0].dwHighDateTime << 32)
            require(birth == record["birth"], "Worker PID was reused")
            self.record = {"pid": record["pid"], "birth": birth, "image": image.value}
        except BaseException:
            self.close()
            raise

    def alive(self):
        state = self.kernel.WaitForSingleObject(self.handle, 0)
        require(state in (0, 258), "Cannot inspect the verified worker handle")
        return state == 258

    def close(self):
        if self.handle:
            self.kernel.CloseHandle(self.handle)
            self.handle = None


def set_package(fixture, legacy=False, source=None):
    if fixture.source_package.exists():
        target = fixture.market / ("preserved-source-" + uuid.uuid4().hex)
        require(fixture.source_package.resolve().is_relative_to(fixture.base.resolve()) and
                target.resolve().is_relative_to(fixture.base.resolve()), "Source move escaped fixture")
        fixture.source_package.rename(target)
    shutil.copytree(source or (OLD_PACKAGE if legacy else PACKAGE), fixture.source_package)
    if legacy:
        require(sha256(OLD_BINARY.read_bytes()).hexdigest() == OLD_SHA256, "Historical executable changed")
        (fixture.source_package / "bin").mkdir(exist_ok=True)
        shutil.copy2(OLD_BINARY, fixture.source_package / "bin/cdx-mem.exe")
    if legacy or source:
        # Rebrand only fixture wrappers; historical executable bytes remain immutable.
        for path in fixture.source_package.rglob("*"):
            if path.is_file() and path.suffix in {".json", ".ps1", ".cjs", ".md"}:
                text = path.read_text(encoding="utf-8")
                for old, new in (("Codex Memory", "cdx-mem"), ("codex-memory", "cdx-mem"), ("codex_memory", "cdx_mem")):
                    text = text.replace(old, new)
                path.write_text(text, encoding="utf-8")
        for path in list(fixture.source_package.rglob("codex-memory*")):
            renamed = path.with_name(path.name.replace("codex-memory", "cdx-mem"))
            require(path.resolve().is_relative_to(fixture.base.resolve()) and renamed.resolve().is_relative_to(fixture.base.resolve()), "Historical fixture rename escaped sandbox")
            path.rename(renamed)
        mcp = fixture.source_package / ".mcp.json"
        specification = json.loads(mcp.read_bytes())
        for server in specification["mcpServers"].values():
            server.setdefault("env_vars", []).append("CODEX_MEMORY_DB")
        mcp.write_text(json.dumps(specification), encoding="utf-8")


def legacy_upgrade(fixture):
    print("Legacy exclusive window: native0.5 install and refusal checks", flush=True)
    set_package(fixture, legacy=True)
    fixture.process([fixture.codex_exe, "plugin", "marketplace", "add", fixture.market, "--json"])
    result = fixture.process([fixture.codex_exe, "plugin", "add", SELECTOR, "--json"])
    installed = fixture.installed(json.loads(result.stdout))
    old = installed / "bin/cdx-mem.exe"
    require(sha256(old.read_bytes()).hexdigest() == OLD_SHA256, "Native legacy install did not copy genuine0.5")
    fixture.old_runtime = old
    memories = {}
    for key, project in fixture.projects.items():
        body = {"kind": "decision", "title": "Conservar datos " + key,
                "text": "Decidimos conservar café, 決定 y 🧠 para " + key + " " + uuid.uuid4().hex,
                "source": {"session_id": "legacy-" + key}, "idempotency_key": "lifecycle-" + key}
        memories[key] = fixture.cli("save", binary=old, project=project, data=body)["memory"]
    before = fixture.rows(*[item["id"] for item in memories.values()])
    worker = worker_state(fixture.cli("worker", "start", binary=old))
    require(worker["running"] and worker["enabled"], "Legacy worker was not active before refusal")
    client = fixture.open_mcp(installed)
    require(decode_result(fixture.call(client, "memory_get", {"id": memories["alpha"]["id"]}))["memory"]["text"] == memories["alpha"]["text"], "Legacy MCP could not read its data")
    compatibility = fixture.lifecycle("status")
    require(not compatibility["compatible"] and compatibility["legacy_clients"], "Active legacy clients were not detected")
    set_package(fixture)
    rejected = fixture.manage("Update", expected=None)
    require(rejected["fixture_exit_code"] != 0 and not rejected["ok"], "Update accepted active legacy clients")
    require(fixture.rows(*[item["id"] for item in memories.values()]) == before, "Refused legacy update changed memories")
    fixture.close_mcp(client)
    stopped = worker_state(fixture.cli("worker", "stop", binary=old))
    require(not stopped["running"] and not stopped["lock_held"], "Legacy worker did not stop explicitly")
    fixture.old_runtime = None
    print("Legacy exclusive window closed: all0.5 clients stopped", flush=True)
    upgraded = fixture.manage("Update")
    installed = fixture.installed(upgraded)
    runtime = Path(upgraded["runtimePath"]).resolve()
    require(upgraded["packageVersion"] == CURRENT_VERSION and runtime.is_relative_to(fixture.home.resolve()) and
            not runtime.is_relative_to(installed.resolve()) and sha256(runtime.read_bytes()).digest() == sha256(fixture.binary.read_bytes()).digest(), "Upgrade did not deploy the final immutable runtime")
    fixture.binary = runtime
    require(fixture.rows(*[item["id"] for item in memories.values()]) == before, "Upgrade changed stored memories")
    report = {"passed": True, "legacy_sha256": OLD_SHA256, "compatibility": compatibility,
              "refusal": rejected, "upgrade": upgraded, "preserved_ids": [m["id"] for m in memories.values()]}
    fixture.write("legacy-upgrade", report)
    return installed, memories


def launcher_bytes(fixture, installed, memories):
    prefix = ["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", str(installed / "bin/cdx-mem.ps1")]
    body = {"kind": "finding", "title": "E/S Unicode café 決定 🧠", "text": "Cuerpo exacto: línea uno\nlínea dos \\\"quoted\\\" / fin🧠",
            "idempotency_key": "unicode-stdio", "source": {"session_id": "unicode-stdio"}}
    saved = fixture.process([*prefix, "--db", fixture.db, "--project", fixture.project, "save"], cwd=installed, data=json.dumps(body, ensure_ascii=False).encode())
    memory = json.loads(saved.stdout)["memory"]
    require(memory["text"] == body["text"] and memory["title"] == body["title"], "PowerShell changed Unicode stdin")
    equal = []
    for args in (["get", memory["id"]], ["get", "mem_missing_lifecycle_fixture"]):
        arguments = ["--db", fixture.db, "--project", fixture.project, *args]
        direct = fixture.process([fixture.binary, *arguments], expected=None)
        relayed = fixture.process([*prefix, *arguments], cwd=installed, expected=None)
        require((direct.returncode, direct.stdout, direct.stderr) == (relayed.returncode, relayed.stdout, relayed.stderr), "PowerShell relay changed bytes or exit status")
        equal.append({"arguments": args, "exit_code": direct.returncode, "stdout_bytes": len(direct.stdout), "stderr_bytes": len(direct.stderr)})
    require(equal[0]["exit_code"] == 0 and equal[1]["exit_code"] != 0, "Relay controls did not exercise success and failure")
    fixture.write("launcher-bytes", {"passed": True, "stdin_unicode_exact": True, "raw_stream_controls": equal})
    memories["unicode"] = memory


def modern_refresh_case(fixture, seed_memories):
    meta = json.loads((PRIOR_MODERN_PACKAGE / "bin/runtime.json").read_bytes())
    prior_payload = PRIOR_MODERN_PACKAGE / "bin/runtime" / (meta["version"] + "-" + meta["sha256"][:16]) / "codex-memory.exe"
    binding = (PRIOR_MODERN_PACKAGE / "bin/codex-memory.ps1").read_text(encoding="utf-8")
    require(meta == {"worker_protocol": 2, "memory_schema": 4, "context_schema": 1, "schema_version": 2, "version": PRIOR_MODERN_VERSION, "sha256": PRIOR_MODERN_SHA256,
                     "relay_abi": 1, "relay_file": "relay-03919ddc5a4b3877.dll", "relay_sha256": "03919ddc5a4b387753ca89ae77ad3bb887294c23f6cb1431426563736eb590ab",
                     "relay_source_sha256": "bd3bb098050152341693d000f9866de56013f7c11a97e5e3da73f85d10083d07"} and
            sha256(prior_payload.read_bytes()).hexdigest() == PRIOR_MODERN_SHA256 and
            "$taskRuntimeBinding = '" + PRIOR_MODERN_VERSION + ":" + PRIOR_MODERN_SHA256 + ":" + meta["relay_sha256"] + "' # RUNTIME_BINDING" in binding,
            "Prior package metadata, binding or payload changed")
    final_digest = sha256(fixture.binary.read_bytes()).hexdigest()
    require(final_digest != PRIOR_MODERN_SHA256, "Modern update control uses an identical runtime")
    print("Modern prior-runtime exclusive window: install genuine prior package and open its MCP/worker", flush=True)
    set_package(fixture, source=PRIOR_MODERN_PACKAGE)
    prior_install = fixture.manage("Install")
    installed = fixture.installed(prior_install)
    prior_runtime = Path(prior_install["runtimePath"]).resolve()
    require(sha256(prior_runtime.read_bytes()).hexdigest() == PRIOR_MODERN_SHA256, "Prior runtime deployment changed image")
    fixture.binary = prior_runtime
    memories = {}
    for key, memory in seed_memories.items():
        project = fixture.projects["beta" if key == "beta" else "alpha"]
        body = {"kind": memory["kind"], "title": memory["title"], "text": memory["text"],
                "source": {"session_id": "modern-prior-" + key}, "idempotency_key": "modern-prior-" + key}
        memories[key] = fixture.cli("save", project=project, data=body)["memory"]
    with closing(sqlite3.connect("file:" + fixture.db.as_posix() + "?mode=ro", uri=True)) as connection:
        prior_schema = connection.execute("PRAGMA user_version").fetchone()[0]
    require(prior_schema == 4, "Prior data was not created by the genuine schema4 runtime")
    client = fixture.open_mcp(installed)
    decode_result(fixture.call(client, "memory_get", {"id": memories["alpha"]["id"]}))
    worker = fixture.worker("start")
    require(worker["running"] and worker["enabled"], "Modern update did not begin with an active worker")
    require(worker["owner_protocol_version"] == 2 and worker["owner_runtime_version"] == PRIOR_MODERN_VERSION and worker["owner_compatibility_verified"], "Worker status did not attest the real protocol/runtime owner")
    owner = ProcessIdentity(worker["worker"], fixture.binary)
    before = fixture.rows(*[item["id"] for item in memories.values()])
    try:
        set_package(fixture)
        refused = fixture.manage("Update", expected=1)
        require(refused.get("error") == "lifecycle_prepare" and refused.get("dataPreserved") and
                client.process.poll() is None and client.request("ping") == {} and owner.alive(),
                "Update did not preserve and reject the live prior runtime")
        fixture.close_mcp(client)
        stopped = fixture.worker("stop")
        require(not stopped["running"] and not stopped["lock_held"] and not owner.alive(), "Prior worker did not stop with its verified identity")
        updated = fixture.manage("Update")
        next_runtime = Path(updated["runtimePath"]).resolve()
        require(next_runtime != prior_runtime and sha256(next_runtime.read_bytes()).hexdigest() == final_digest, "Update did not switch to the distinct final immutable runtime")
        fixture.binary = next_runtime
        require(not updated["lifecycle"]["worker_enabled_restored"], "Update changed the explicit prior worker stop")
        require(not owner.alive(), "Update acknowledged before the prior worker process exited")
        require(fixture.rows(*[item["id"] for item in memories.values()]) == before, "Refresh changed prior memories")
        print("Modern prior-runtime exclusive window closed: prior clients and worker stopped", flush=True)
        replacement = fixture.worker("start")
        require(replacement["running"] and replacement["worker"]["pid"] != owner.record["pid"] and replacement["owner_protocol_version"] == 2 and replacement["owner_runtime_version"] == CURRENT_VERSION and replacement["owner_compatibility_verified"], "New runtime worker did not take over with verified identity")
        successor = ProcessIdentity(replacement["worker"], fixture.binary)
        successor_record = successor.record
        successor.close()
        installed = fixture.installed(updated)
        fresh = fixture.open_mcp(installed)
        require(decode_result(fixture.call(fresh, "memory_get", {"id": memories["alpha"]["id"]}))["memory"]["text"] == memories["alpha"]["text"], "Fresh MCP could not read preserved data")
        fixture.close_mcp(fresh)
        with closing(sqlite3.connect("file:" + fixture.db.as_posix() + "?mode=ro", uri=True)) as connection:
            next_schema = connection.execute("PRAGMA user_version").fetchone()[0]
        require(next_schema == 6, "Current runtime did not migrate the prior schema4 fixture to schema6")
        fixture.write("modern-refresh", {"passed": True, "prior_worker": owner.record, "prior_worker_exited": True,
                      "live_prior_update_refused": True, "old_client_closed_before_update": True, "update": updated,
                      "prior_runtime_sha256": PRIOR_MODERN_SHA256, "next_runtime_sha256": final_digest,
                      "prior_runtime": str(prior_runtime), "next_runtime": str(next_runtime), "replacement_worker": successor_record,
                      "distinct_real_images": True, "prior_version": PRIOR_MODERN_VERSION, "next_version": CURRENT_VERSION,
                      "prior_schema": prior_schema, "next_schema": next_schema, "prior_runtime_created_data": True})
        return installed
    finally:
        owner.close()


def modern_refresh(fixture, installed, memories):
    # The genuine prior executable creates its own database; never reopen schema6 with0.7.
    before = {"rows": fixture.rows(*[item["id"] for item in memories.values()]),
              "config": (fixture.home / "config.toml").read_bytes(), "cache": tree_hash(installed),
              "binary": fixture.binary, "old_runtime": fixture.old_runtime, "active_package": fixture.active_package,
              "memories": json.dumps(memories, ensure_ascii=False, sort_keys=True)}
    base = fixture.base / "modern-prior-profile"
    base.mkdir()
    prior = Fixture(base, fixture.binary, fixture.codex_exe)
    error = None
    try:
        modern_refresh_case(prior, memories)
    except BaseException as caught:
        error = caught
    finally:
        cleanup_errors = prior.cleanup()
        main_unchanged = (fixture.rows(*[item["id"] for item in memories.values()]) == before["rows"] and
            (fixture.home / "config.toml").read_bytes() == before["config"] and tree_hash(installed) == before["cache"] and
            (fixture.binary, fixture.old_runtime, fixture.active_package) ==
                (before["binary"], before["old_runtime"], before["active_package"]) and
            json.dumps(memories, ensure_ascii=False, sort_keys=True) == before["memories"])
        report_path = prior.base / "modern-refresh.json"
        report = json.loads(report_path.read_bytes()) if report_path.exists() else {"passed": False}
        report.update(profile=str(prior.home), database=str(prior.db), cleanup_passed=not cleanup_errors,
                      cleanup_errors=cleanup_errors, main_profile_unchanged=main_unchanged)
        report["passed"] = report["passed"] and not cleanup_errors and main_unchanged
        fixture.write("modern-refresh", report)
    if error is not None:
        raise error
    require(report["passed"], "Isolated prior-runtime refresh or cleanup failed")
    return installed


def disabled_update(fixture, memories):
    config = fixture.home / "config.toml"
    original = config.read_text(encoding="utf-8")
    section = '[plugins."' + SELECTOR + '"]'
    require(section in original, "Native plugin config section missing")
    prefix, suffix = original.split(section, 1)
    require("enabled = true" in suffix, "Native installation was not enabled")
    disabled = prefix + section + suffix.replace("enabled = true", "enabled = false", 1)
    before = fixture.lifecycle("status")
    rows = fixture.rows(*[item["id"] for item in memories.values()])
    config.write_text(disabled, encoding="utf-8")
    try:
        denied = fixture.manage("Update", expected=None)
        require(denied["fixture_exit_code"] != 0 and not denied["ok"] and denied["error"] == "disabled_plugin_requires_explicit_install", "Disabled plugin update did not fail before mutation")
        require(config.read_text(encoding="utf-8") == disabled and fixture.lifecycle("status")["generation"] == before["generation"] and fixture.rows(*[item["id"] for item in memories.values()]) == rows, "Update re-enabled or mutated a disabled plugin")
        fixture.write("disabled-update", {"passed": True, "refusal": denied, "generation_unchanged": True, "enabled_remained_false": True})
    finally:
        config.write_text(original, encoding="utf-8")


def node_preflight(fixture, installed, memories):
    directory = fixture.base / "node20-fixture"
    directory.mkdir()
    source = directory / "node20.cs"
    source.write_text('public static class Node20Fixture { public static int Main(string[] args) { if(args.Length==1 && args[0]=="--version") { System.Console.WriteLine("v20.0.0"); return 0; } return 74; } }', encoding="utf-8")
    compile_script = directory / "compile.ps1"
    compile_script.write_text("param([string]$Source,[string]$Output)\n$ErrorActionPreference='Stop'\nAdd-Type -Path $Source -OutputAssembly $Output -OutputType ConsoleApplication\n", encoding="utf-8")
    fixture.process(["powershell.exe", "-NoProfile", "-NonInteractive", "-File", compile_script, "-Source", source, "-Output", directory / "node.exe"])
    system = Path(os.environ["SystemRoot"])
    missing = {**fixture.env, "PATH": os.pathsep.join(map(str, (system / "System32", system)))}
    require(shutil.which("node.exe", path=missing["PATH"]) is None, "Node-missing fixture contains another Node")
    old = {**missing, "PATH": str(directory) + os.pathsep + missing["PATH"]}
    require(fixture.process([directory / "node.exe", "--version"], env=old).stdout.strip() == b"v20.0.0", "Node20 fixture is not version20")
    before = {"config": (fixture.home / "config.toml").read_bytes(), "generation": fixture.lifecycle("status")["generation"],
              "cache": tree_hash(installed), "rows": fixture.rows(*[item["id"] for item in memories.values()])}
    checks = {}
    for label, env in (("missing", missing), ("version20", old)):
        denied = fixture.manage("Update", expected=None, env=env)
        require(denied["fixture_exit_code"] != 0 and not denied["ok"] and denied["error"] == "preflight", "Unsupported Node was not rejected during preflight")
        require((fixture.home / "config.toml").read_bytes() == before["config"] and fixture.lifecycle("status")["generation"] == before["generation"] and tree_hash(installed) == before["cache"] and fixture.rows(*[item["id"] for item in memories.values()]) == before["rows"], "Node preflight refusal mutated installation or project data")
        checks[label] = {"refusal": denied, "premutation": True}
    require(fixture.manage("Status", env=missing)["ok"], "Status requires Node unnecessarily")
    fixture.node_missing_env = missing
    fixture.write("node-preflight", {"passed": True, "cases": checks, "status_without_node": True})


def concurrent_launchers(fixture, installed):
    base = fixture.base / "concurrent-launchers"
    base.mkdir()
    env = safe_mock_environment(base, 1)
    env["PLUGIN_DATA"] = ""
    spec = json.loads((installed / ".mcp.json").read_bytes())["mcpServers"]["cdx_mem"]
    require(spec["command"] == "node.exe" and spec["args"] == [".\\bin\\cdx-mem.cjs", "serve", "--require-codex-project"], "Unexpected current MCP bootstrap")
    prefix = [spec["command"], spec["args"][0]]
    children = []
    try:
        for _ in range(2):
            children.append(subprocess.Popen([*prefix, "--version"], cwd=installed, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE))
        outputs = [child.communicate(timeout=25) for child in children]
        require(all(child.returncode == 0 for child in children) and all(out == f"cdx-mem {CURRENT_VERSION}\n".encode() and not err for out, err in outputs), "Concurrent first launches changed bytes or failed staging")
        root = Path(env["CODEX_HOME"]) / "memory/cdx-mem/runtimes"
        runtimes = list(root.glob("*/cdx-mem.exe"))
        require(len(runtimes) == 1 and sha256(runtimes[0].read_bytes()).digest() == sha256(fixture.binary.read_bytes()).digest() and not list(root.glob(".stage-*")), "Concurrent deployment produced a partial or duplicate runtime")
        meta = json.loads((installed / "bin/runtime.json").read_bytes())
        relay = runtimes[0].parent / meta["relay_file"]
        require(meta["schema_version"] == 2 and meta["relay_abi"] == 1 and relay.is_file() and sha256(relay.read_bytes()).hexdigest() == meta["relay_sha256"], "Concurrent deployment changed the bound external relay")
        require({p.name for p in runtimes[0].parent.iterdir()} == {"cdx-mem.exe", meta["relay_file"]}, "Concurrent staging left unexpected runtime files")
        fixture.write("concurrent-launchers", {"passed": True, "launches": 2, "external_runtime": str(runtimes[0]),
                      "relay_sha256": meta["relay_sha256"], "external_relay": str(relay), "stage_residue": 0})
    finally:
        for child in children:
            if child.poll() is None:
                child.kill()
                child.communicate(timeout=5)


def compile_failure_proxy(fixture):
    source = fixture.base / "native-failure-fixture.cs"
    executable = fixture.base / "native-failure-fixture.exe"
    source.write_text(r'''
using System;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Threading.Tasks;
public static class NativeFailureFixture {
  private static string Quote(string value) {
    var result = new StringBuilder("\""); int slashes=0;
    foreach(char c in value) {
      if(c=='\\') { slashes++; continue; }
      if(c=='"') { result.Append('\\',slashes*2+1).Append(c); slashes=0; continue; }
      result.Append('\\',slashes).Append(c); slashes=0;
    }
    return result.Append('\\',slashes*2).Append('"').ToString();
  }
  public static int Main(string[] args) {
    var quoted = new string[args.Length];
    for(int i=0;i<args.Length;i++) quoted[i]=Quote(args[i]);
    var start = new ProcessStartInfo(Environment.GetEnvironmentVariable("MEMORY_LIFECYCLE_NATIVE_CODEX"),String.Join(" ",quoted));
    start.UseShellExecute=false; start.CreateNoWindow=true;
    start.RedirectStandardInput=true; start.RedirectStandardOutput=true; start.RedirectStandardError=true;
    using(var process=Process.Start(start)) {
      process.StandardInput.Close();
      var output=process.StandardOutput.BaseStream.CopyToAsync(Console.OpenStandardOutput());
      var error=process.StandardError.BaseStream.CopyToAsync(Console.OpenStandardError());
      process.WaitForExit();
      Task.WaitAll(output,error);
      if(process.ExitCode==0 && args.Length>=3 && args[0]=="plugin" && args[1]=="add") {
        File.AppendAllText(Environment.GetEnvironmentVariable("MEMORY_LIFECYCLE_FAIL_LOG"),"native_add_completed_then_exit73\n");
        return 73;
      }
      return process.ExitCode;
    }
  }
}
''', encoding="utf-8")
    script = fixture.base / "compile-failure-fixture.ps1"
    script.write_text("param([string]$Source,[string]$Output)\n$ErrorActionPreference='Stop'\nAdd-Type -Path $Source -OutputAssembly $Output -OutputType ConsoleApplication\n", encoding="utf-8")
    fixture.process(["powershell.exe", "-NoProfile", "-NonInteractive", "-File", script, "-Source", source, "-Output", executable])
    require(executable.is_file(), "Native failure proxy did not compile")
    fixture.env["MEMORY_LIFECYCLE_NATIVE_CODEX"] = str(fixture.codex_exe)
    fixture.env["MEMORY_LIFECYCLE_FAIL_LOG"] = str(fixture.base / "injected-native-failures.log")
    direct = fixture.process([fixture.codex_exe, "--version"])
    delegated = fixture.process([executable, "--version"])
    require((direct.returncode, direct.stdout, direct.stderr) == (delegated.returncode, delegated.stdout, delegated.stderr), "Failure proxy changed its native --version control")
    inventory = json.loads(fixture.process([executable, "plugin", "list", "--json"]).stdout)
    require(any(item.get("pluginId") == SELECTOR for item in inventory.get("installed", [])), "Failure proxy did not relay the installed native inventory")
    return executable


def rollback_controls(fixture, installed, memories):
    source_switch_guard(fixture, installed)
    proxy = compile_failure_proxy(fixture)
    candidate = fixture.base / "rollback-candidate-root"
    (candidate / ".agents/plugins").mkdir(parents=True)
    shutil.copy2(fixture.market / ".agents/plugins/marketplace.json", candidate / ".agents/plugins/marketplace.json")
    (candidate / "plugins").mkdir()
    shutil.copytree(fixture.source_package, candidate / "plugins/cdx-mem")
    before = fixture.rows(*[item["id"] for item in memories.values()])
    manifest_path = fixture.source_package / ".codex-plugin/plugin.json"
    original = manifest_path.read_bytes()
    cache_manifest = (installed / ".codex-plugin/plugin.json").read_bytes()
    stable = fixture.manage("Update", expected=None, codex_exe=proxy, marketplace_root=candidate)
    require(stable["fixture_exit_code"] != 0 and not stable["ok"] and stable["error"] == "native_install" and stable["rolledBack"] and not stable["rollbackFailed"], "Stable prior source did not restore and reactivate after injected post-commit failure")
    require(fixture.lifecycle("status")["state"] == "active" and fixture.rows(*[item["id"] for item in memories.values()]) == before, "Stable rollback left maintenance or changed data")
    changed = json.loads(original)
    changed["description"] += " Synthetic overwritten marketplace fixture."
    manifest_path.write_text(json.dumps(changed, ensure_ascii=False, indent=2), encoding="utf-8")
    try:
        unstable = fixture.manage("Update", expected=None, codex_exe=proxy, marketplace_root=candidate)
        require(unstable["fixture_exit_code"] != 0 and not unstable["ok"] and unstable["error"] == "native_install" and unstable["rollbackFailed"] and not unstable["rolledBack"] and unstable.get("maintenanceToken") and unstable.get("backupPath"), "Overwritten prior source did not retain explicit maintenance evidence")
        require(fixture.lifecycle("status")["state"] == "maintenance" and (installed / ".codex-plugin/plugin.json").read_bytes() == cache_manifest and fixture.rows(*[item["id"] for item in memories.values()]) == before, "Unsafe rollback activated mutable source or failed to restore cached data")
    finally:
        manifest_path.write_bytes(original)
    # Explicit recovery after proving the source and restored cache match.
    require(tree_hash(installed) == tree_hash(fixture.source_package), "Recovery cache differs from restored source")
    activated = fixture.lifecycle("activate", "--token", unstable["maintenanceToken"])
    require(fixture.lifecycle("status")["state"] == "active", "Explicit recovery did not activate the audited rollback")
    skill = fixture.source_package / "skills/memory-manage/SKILL.md"
    preserved = fixture.base / "removed-source-SKILL-preserved.md"
    require(skill.resolve().is_relative_to(fixture.base.resolve()) and preserved.resolve().is_relative_to(fixture.base.resolve()), "Skill fixture move escaped owned directory")
    skill.rename(preserved)
    try:
        missing = fixture.manage("Update", expected=None, codex_exe=proxy, marketplace_root=candidate)
        require(missing["fixture_exit_code"] != 0 and not missing["ok"] and missing["error"] == "native_install" and missing["rollbackFailed"] and not missing["rolledBack"] and missing.get("maintenanceToken") and missing.get("backupPath"), "Missing SKILL.md was incorrectly treated as an unchanged source")
        require(fixture.lifecycle("status")["state"] == "maintenance" and (installed / "skills/memory-manage/SKILL.md").read_bytes() == preserved.read_bytes() and fixture.rows(*[item["id"] for item in memories.values()]) == before, "Missing-source rollback reactivated or failed to restore the complete cache")
    finally:
        preserved.rename(skill)
    require(tree_hash(installed) == tree_hash(fixture.source_package), "Missing-file recovery cache differs from the complete restored source")
    missing_activated = fixture.lifecycle("activate", "--token", missing["maintenanceToken"])
    require(fixture.lifecycle("status")["state"] == "active", "Missing-file rollback explicit recovery failed")
    injections = Path(fixture.env["MEMORY_LIFECYCLE_FAIL_LOG"]).read_text().splitlines()
    require(injections == ["native_add_completed_then_exit73"] * 3, "Rollback controls did not actually inject all three post-commit failures")
    fixture.write("rollback-controls", {"passed": True, "failure_mode": "real_native_plugin_add_completed_then_proxy_exit73", "stable_source": stable,
                  "overwritten_source": unstable, "missing_skill_source": missing, "explicit_recovery": activated,
                  "missing_skill_explicit_recovery": missing_activated, "actual_injections": len(injections)})


def tree_hash(path):
    digest = sha256()
    for item in sorted(path.rglob("*")):
        if item.is_file():
            digest.update(item.relative_to(path).as_posix().encode())
            digest.update(sha256(item.read_bytes()).digest())
    return digest.hexdigest()


def source_switch_guard(fixture, installed):
    catalog_path = fixture.market / ".agents/plugins/marketplace.json"
    original = catalog_path.read_bytes()
    catalog = json.loads(original)
    dummy = fixture.market / "plugins/lifecycle-dummy"
    (dummy / ".codex-plugin").mkdir(parents=True)
    (dummy / ".codex-plugin/plugin.json").write_text(json.dumps({"name": "lifecycle-dummy", "version": "1.0.0", "description": "Synthetic fixture without tools or hooks."}), encoding="utf-8")
    catalog["plugins"].append({"name": "lifecycle-dummy", "source": {"source": "local", "path": "./plugins/lifecycle-dummy"}, "policy": {"installation": "AVAILABLE", "authentication": "ON_INSTALL"}})
    catalog_path.write_text(json.dumps(catalog), encoding="utf-8")
    dummy_id = "lifecycle-dummy@" + MARKETPLACE
    added = False
    try:
        fixture.process([fixture.codex_exe, "plugin", "marketplace", "add", fixture.market, "--json"])
        fixture.process([fixture.codex_exe, "plugin", "add", dummy_id, "--json"])
        added = True
        candidate = fixture.base / "different-marketplace-root"
        shutil.copytree(fixture.market, candidate)
        config = (fixture.home / "config.toml").read_bytes()
        generation = fixture.lifecycle("status")["generation"]
        cache_digest = tree_hash(installed)
        denied = fixture.manage("Update", expected=None, marketplace_root=candidate)
        require(denied["fixture_exit_code"] != 0 and not denied["ok"] and denied["error"] == "marketplace_source_has_other_installed_plugins", "Marketplace root switch accepted another installed plugin")
        require((fixture.home / "config.toml").read_bytes() == config and fixture.lifecycle("status")["generation"] == generation and tree_hash(installed) == cache_digest, "Refused root switch mutated configuration, lifecycle generation or memory cache")
        fixture.write("source-switch-other-plugin", {"passed": True, "refusal": denied, "same_marketplace_other_plugin": dummy_id,
                      "generation_unchanged": True, "configuration_unchanged": True, "cache_hash_unchanged": True})
    finally:
        if added:
            fixture.process([fixture.codex_exe, "plugin", "remove", dummy_id, "--json"])
        catalog_path.write_bytes(original)
        fixture.process([fixture.codex_exe, "plugin", "marketplace", "add", fixture.market, "--json"])


def assisted_uninstall(fixture, installed, memories):
    client = fixture.open_mcp(installed)
    decode_result(fixture.call(client, "memory_get", {"id": memories["alpha"]["id"]}))
    fixture.worker("start")
    before = fixture.rows(*[item["id"] for item in memories.values()])
    removed = fixture.manage("Uninstall", env=fixture.node_missing_env)
    require(removed["dataPreserved"] and removed["lifecycle"]["worker_stopped"] and removed["lifecycle"]["data_preserved"], "Assisted uninstall did not verify stop and preservation")
    require(not installed.exists(), "Assisted uninstall retained the installed package tree")
    require(client.process.poll() is None and client.request("ping") == {}, "Assisted uninstall killed the retained MCP transport")
    require(fixture.call(client, "memory_get", {"id": memories["alpha"]["id"]}).get("isError"), "Uninstalled-generation MCP still reads data")
    require(fixture.rows(*[item["id"] for item in memories.values()]) == before, "Assisted uninstall erased persisted data")
    fixture.close_mcp(client)
    require(not fixture.worker()["running"], "Assisted uninstall left a worker running")
    reinstalled = fixture.manage("Install")
    require(fixture.rows(*[item["id"] for item in memories.values()]) == before, "Reinstall did not preserve data")
    fixture.write("assisted-uninstall", {"passed": True, "uninstall": removed, "reinstall": reinstalled,
                  "cache_removed_with_live_mcp": True, "prior_client_fenced": True, "uninstall_without_node": True})
    return fixture.installed(reinstalled)


def native_remove_idle(fixture, installed):
    require(fixture.worker("start")["running"], "Native remove setup could not start its worker")
    client = fixture.open_mcp(installed)
    session = "native-remove-" + uuid.uuid4().hex
    event = {"hook_event_name": "SessionStart", "session_id": session, "cwd": str(fixture.project), "source": "startup"}
    decode_result(fixture.call(client, "capture_event", {"event": event}, session=session))
    worker = fixture.worker()
    require(worker["running"] and worker["capture"]["active_clients"] > 0, "Native remove control lacks worker/client activity")
    owner = ProcessIdentity(worker["worker"], fixture.binary)
    started = time.monotonic()
    zero_at = None
    timeline = []
    try:
        removed = fixture.process([fixture.codex_exe, "plugin", "remove", SELECTOR, "--json"])
        require(not installed.exists(), "Native plugin removal was blocked by live external processes")
        require(client.request("ping") == {} and owner.alive(), "Native remove did not preserve the live external processes")
        decode_result(fixture.call(client, "capture_event", {"event": event}, session=session))
        fixture.close_mcp(client)
        print("Native client closed; observing production lease15s and idle60s without hooks/start", flush=True)
        deadline, next_progress = time.monotonic() + 95, 0
        while time.monotonic() < deadline:
            state = fixture.worker()
            elapsed = time.monotonic() - started
            if state["capture"]["active_clients"] == 0 and zero_at is None:
                zero_at = elapsed
            if not state["running"]:
                require(not owner.alive() and not state["lock_held"], "Idle status preceded actual worker exit")
                break
            require(owner.alive() and state["worker"]["pid"] == owner.record["pid"] and state["worker"]["birth"] == owner.record["birth"], "Idle worker was replaced or died unexpectedly")
            if elapsed >= next_progress:
                timeline.append({"elapsed_seconds": round(elapsed, 3), "active_clients": state["capture"]["active_clients"]})
                print("Native-remove idle observation %.1fs, active clients %s" % (elapsed, state["capture"]["active_clients"]), flush=True)
                next_progress += 10
            time.sleep(.4)
        else:
            raise AssertionError("Worker did not stop after the production idle timeout")
        require(zero_at is not None and elapsed >= 50, "Idle test bypassed the real production timeout")
        fixture.write("native-remove-idle", {"passed": True, "native_remove": json.loads(removed.stdout),
                      "worker": owner.record, "same_worker_survived_cache_removal": True, "client_zero_after_seconds": zero_at,
                      "worker_exit_after_seconds": elapsed, "production_idle_override": False, "timeline": timeline})
    finally:
        owner.close()


def project_counts(fixture, project_id):
    with closing(sqlite3.connect("file:" + fixture.db.as_posix() + "?mode=ro", uri=True)) as connection:
        tables = [row[0] for row in connection.execute("SELECT name FROM sqlite_master WHERE type='table'")]
        counts = {}
        for table in tables:
            require(table.replace("_", "").isalnum(), "Unexpected SQLite table name")
            fields = [row[1] for row in connection.execute('PRAGMA table_info("' + table + '")')]
            if "project_id" in fields:
                counts[table] = connection.execute('SELECT count(*) FROM "' + table + '" WHERE project_id=?', [project_id]).fetchone()[0]
        return counts


def purge_scope(fixture, memories):
    # Reinstall creates a fresh connection but preserves the existing database.
    installed = fixture.installed(fixture.manage("Install"))
    actor = "purge-stale-actor-" + uuid.uuid4().hex
    fixture.hook(actor)
    client = fixture.open_mcp(installed)
    decode_result(fixture.call(client, "memory_get", {"id": memories["alpha"]["id"]}, session=actor))
    project_id = memories["alpha"]["project_id"]
    beta_id = memories["beta"]["project_id"]
    require(project_id != beta_id, "Same basename projects were conflated")
    before_beta = fixture.rows(memories["beta"]["id"])
    before_counts = project_counts(fixture, project_id)
    lifecycle_before = fixture.lifecycle("status")
    rejected = fixture.manage("Purge", expected=None, confirm=beta_id, env=fixture.node_missing_env)
    require(rejected["fixture_exit_code"] != 0 and not rejected["ok"], "Purge accepted another project's confirmation")
    require(project_counts(fixture, project_id) == before_counts and fixture.lifecycle("status")["generation"] == lifecycle_before["generation"], "Invalid purge confirmation mutated the project")
    purged = fixture.manage("Purge", confirm=project_id, env=fixture.node_missing_env)
    detail = purged["lifecycle"]
    require(detail["project_id"] == project_id and detail["automatic_blocked"] and detail["counts"]["memories"] >= 2, "Purge omitted its scope, barrier or erased rows")
    after_counts = project_counts(fixture, project_id)
    require(all(value == 0 for table, value in after_counts.items() if table not in {"lifecycle_projects", "lifecycle_actors"}), "Purge left project data outside its barrier metadata")
    require(fixture.rows(memories["beta"]["id"]) == before_beta, "Purge changed the same-basename other project")
    require(fixture.call(client, "memory_save", {"kind": "finding", "title": "Stale purge write", "text": "Must not return."}, session=actor).get("isError"), "Purge did not fence a retained connection")
    fixture.close_mcp(client)
    fixture.hook(actor, "UserPromptSubmit", turn_id="stale-turn", prompt="Decidimos no resucitar datos borrados.")
    require(project_counts(fixture, project_id).get("capture_events", 0) == 0, "A hook resurrected purged events while blocked")
    fresh = fixture.open_mcp(installed)
    require(fixture.call(fresh, "memory_get", {"id": memories["alpha"]["id"]}).get("isError"), "Purged memory remains visible")
    require(decode_result(fixture.call(fresh, "memory_get", {"id": memories["beta"]["id"]}, project=fixture.projects["beta"]))["memory"]["text"] == memories["beta"]["text"], "Other project cannot read after purge")
    restored = fixture.lifecycle("reenable-project", "--confirm-project-id", project_id)
    require(not restored["automatic_blocked"] and restored["project_generation"] > detail["project_generation"], "Explicit re-enable did not advance project generation")
    require(fixture.call(fresh, "memory_save", {"kind": "finding", "title": "Prior project ticket", "text": "Must remain stale."}).get("isError"), "Re-enable reactivated a prior-generation connection")
    fixture.close_mcp(fresh)
    fixture.hook(actor, "UserPromptSubmit", turn_id="stale-after-reenable", prompt="Decidimos conservar un actor antiguo.")
    require(project_counts(fixture, project_id).get("capture_events", 0) == 0, "Re-enable replayed a prior actor's hook")
    fixture.hook("fresh-after-purge-" + uuid.uuid4().hex)
    require(project_counts(fixture, project_id).get("capture_events", 0) == 1, "Fresh actor cannot capture after explicit re-enable")
    require(not fixture.rows(memories["alpha"]["id"], memories["unicode"]["id"]), "Re-enable resurrected erased memories")
    fixture.write("project-purge", {"passed": True, "wrong_confirmation": rejected, "purge": purged,
                  "before_counts": before_counts, "after_counts": after_counts, "other_project_preserved": True,
                  "reenable": restored, "prior_actor_rejected": True, "fresh_actor_admitted": True, "purge_without_node": True,
                  "actual_installed_hook_handler_used": True})


def verify(binary, base, codex_exe):
    require(os.name == "nt", "The native lifecycle bundle currently targets Windows")
    package_meta = json.loads((PACKAGE / "bin/runtime.json").read_bytes())
    require(package_meta["sha256"] == sha256(binary.read_bytes()).hexdigest() and package_meta["schema_version"] == 2 and package_meta["relay_abi"] == 1, "Lifecycle package and requested executable differ")
    require(sha256((PACKAGE / "scripts/relay.cs").read_bytes()).hexdigest() == package_meta["relay_source_sha256"], "Relay source hash differs from reviewed build metadata")
    require(MANAGER.read_bytes() == (PACKAGE / "scripts/manage-memory.ps1").read_bytes(), "Packaged manager differs from the tested source script")
    fixture = Fixture(base, binary, codex_exe)
    report = {"suite": "memory_lifecycle_e2e", "passed": False, "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
              "manager_sha256": sha256(MANAGER.read_bytes()).hexdigest(),
              "launcher_sha256": sha256((PACKAGE / "bin/cdx-mem.ps1").read_bytes()).hexdigest(),
              "mcp_bootstrap_sha256": sha256((PACKAGE / "bin/cdx-mem.cjs").read_bytes()).hexdigest(),
              "runtime_metadata_schema": package_meta["schema_version"], "relay_sha256": package_meta["relay_sha256"],
              "model_inferences": 0, "auth_copied": False, "profile": str(fixture.home), "groups": {}}
    error = None
    try:
        report["native_cli"] = fixture.process([fixture.codex_exe, "--version"]).stdout.decode().strip()
        report["native_cli_path"] = str(fixture.codex_exe)
        report["native_cli_sha256"] = sha256(fixture.codex_exe.read_bytes()).hexdigest()
        installed, memories = legacy_upgrade(fixture)
        report["groups"]["legacy_upgrade"] = True
        launcher_bytes(fixture, installed, memories)
        report["groups"]["launcher_bytes"] = True
        concurrent_launchers(fixture, installed)
        report["groups"]["concurrent_launchers"] = True
        disabled_update(fixture, memories)
        node_preflight(fixture, installed, memories)
        report["groups"]["disabled_update"] = True
        rollback_controls(fixture, installed, memories)
        report["groups"]["rollback_controls"] = True
        installed = modern_refresh(fixture, installed, memories)
        report["groups"]["modern_refresh"] = True
        installed = assisted_uninstall(fixture, installed, memories)
        report["groups"]["assisted_uninstall"] = True
        native_remove_idle(fixture, installed)
        report["groups"]["native_remove_idle"] = True
        purge_scope(fixture, memories)
        report["groups"]["project_purge"] = True
        report["passed"] = True
    except BaseException as caught:
        error = caught
        report["failure"] = {"type": type(caught).__name__, "message": str(caught)}
    finally:
        cleanup_errors = fixture.cleanup()
        report["cleanup_passed"] = not cleanup_errors
        if cleanup_errors:
            report["passed"] = False
            report["cleanup_errors"] = cleanup_errors
        fixture.write("result", report)
    if error is not None:
        raise error
    require(report["passed"], "Lifecycle cleanup failed; inspect artifacts")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--codex-exe", type=Path, default=codex_path(), help="Explicit native backend; never changes PATH or global configuration")
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--upgrade-package", type=Path, help="Run the 0.9 to current Codebase Intelligence acceptance instead of historical lifecycle controls")
    args = parser.parse_args()
    args.artifacts.mkdir(parents=True, exist_ok=False)
    if args.upgrade_package:
        from memory_codebase_upgrade import verify_upgrade
        report = verify_upgrade(args.binary.resolve(strict=True), args.artifacts.resolve(),
                                args.codex_exe.resolve(strict=True), args.upgrade_package.resolve(strict=True))
    else:
        report = verify(args.binary.resolve(strict=True), args.artifacts.resolve(), args.codex_exe.resolve(strict=True))
    print(json.dumps(report, ensure_ascii=False, indent=2))
    require(report["passed"], "Lifecycle acceptance is incomplete; inspect result.json")


if __name__ == "__main__":
    main()
