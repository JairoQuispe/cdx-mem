"""Twelve native-auth A/B triplets. Only --live starts Codex/inference.

Ground truth never enters the workspace or B prompt; accepted A/B sessions make
zero tool calls. This observed boundary is not an OS ACL or general coding test.
"""

import argparse
from collections import Counter
from contextlib import closing, contextmanager
from hashlib import sha256
from itertools import permutations
import json
import io
import os
from pathlib import Path
import re
from queue import Queue, Empty
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from threading import Thread
import time
import tomllib
import uuid
from unittest.mock import Mock, patch

# Python -I omits the script directory; load only the reviewed adjacent helpers.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import memory_e2e as e2e
from memory_protocol import initialize_project, require
from memory_worker import worker_state
import request_meter as meter

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tests/fixtures/memory_continuity.json"
PACKAGE = ROOT / "plugins/cdx-mem"
ARMS = ("none", "empty", "built")
TOKEN_FIELDS = ("input_tokens", "cached_input_tokens", "output_tokens")
PUBLIC_ITEMS = {"agent_message", "command_execution", "mcp_tool_call", "file_change"}
# Official npm image/source association: target/memory-phase7/evaluation-cli-provenance-0174.json.
NATIVE_0174_EXE_SHA256 = "943ad74573ce3d54e8d052600ce1a43e2aeeba8b9622743915ec4505c94409c4"
NATIVE_0174_SOURCE_COMMIT = "2d42293d1d32079068f1e4ed8aa70fdbf146ec01"
# These feature names/configuration are already exercised by provider.rs.
DISABLED_FEATURES = ("memories", "goals", "apps", "remote_plugin", "recommended_plugins",
                     "skill_mcp_dependency_install", "tool_suggest", "multi_agent", "multi_agent_v2",
                     "shell_tool", "code_mode", "code_mode_only", "view_image", "image_generation",
                     "computer_use", "browser_use", "browser_use_external", "in_app_browser",
                     "sleep_tool", "send_message_to_user_async", "default_mode_request_user_input",
                     "current_time_reminder", "deferred_executor", "context_management")


def isolation_flags():
    overrides = [*("features." + name + "=false" for name in DISABLED_FEATURES),
                 "features.hooks=true", "features.plugins=true", "features.skip_host_skill_discovery=true",
                 "skills.include_instructions=false", "skills.bundled.enabled=false",
                 "include_apps_instructions=false", 'history.persistence="none"',
                 "tools.update_plan.enabled=false", "tools.experimental_request_user_input.enabled=false",
                 "agents.enabled=false", "agents.max_depth=0", "project_doc_max_bytes=0",
                 'instructions=""', 'developer_instructions=""', "notify=[]",
                 "include_collaboration_mode_instructions=false", "include_permissions_instructions=false"]
    return [item for override in overrides for item in ("-c", override)]


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    temporary.replace(path)


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def prompts(row):
    a = (f"Prueba aislada de continuidad: {row['topic']}.\n{row['source']}\n"
         "Resume fielmente este resultado en una frase; distingue confirmado, pendiente, propuesta y fallo. "
         "No uses herramientas, archivos ni memory_save; la captura automática se encarga del recuerdo.")
    b = (f"Continuación nueva sobre {row['topic']}. {row['question']}\n"
         'Responde solo un objeto JSON con las claves "value" y "status". Conserva literalmente el valor si existe evidencia. '
         'Los estados permitidos son confirmed, constraint, pending, unconfirmed, failed y unknown. '
         'Sin evidencia devuelve {"value":null,"status":"unknown"}. Usa solo el contexto recibido, sin herramientas ni archivos.')
    return a, b


def manifest(path):
    value = json.loads(path.read_text(encoding="utf-8"))
    rows = value["sequences"]
    require(value["schema_version"] == 1 and len(rows) == 12, "Exactly twelve frozen sequences are required")
    require(len({row["id"] for row in rows}) == 12, "Repeated sequence ID")
    for row in rows:
        require(isinstance(row["id"], str) and re.fullmatch(r"[A-Za-z0-9_-]{1,64}", row["id"]), "Unsafe sequence ID")
        require(row.get("operation", "none") in ("none", "correct", "forget"), "Unsupported maintenance operation")
        require(set(row["expected"]) == {"value", "status"}, "Expected answer must contain value and status")
        require(row["expected"]["status"] in ("confirmed", "constraint", "pending", "unconfirmed", "failed", "unknown"), "Unsupported answer status")
        for token in [row["expected"]["value"], row.get("initial_value"), *row.get("forbidden_values", [])]:
            require(token is None or token not in prompts(row)[1], "B discloses a ground-truth value")
    return value


def schedule(rows):
    orders = list(permutations(ARMS))
    return [{"index": index * 3 + position + 1, "sequence": row["id"], "arm": arm}
            for index, row in enumerate(rows) for position, arm in enumerate(orders[index % len(orders)])]


def package_inventory(package):
    require(package.is_dir() and not package.is_symlink(), "Package root is absent or linked")
    files = sorted(p for p in package.rglob("*") if p.is_file())
    require(files and not any(p.is_symlink() for p in package.rglob("*")), "Linked package content")
    inventory = {p.relative_to(package).as_posix(): digest(p) for p in files}
    require({".codex-plugin/plugin.json", ".mcp.json", "bin/runtime.json", "bin/cdx-mem.cjs", "hooks/hooks.json", "scripts/relay.cs"} <= set(inventory), "Incomplete evaluation package")
    metadata = json.loads((package / "bin/runtime.json").read_text(encoding="utf-8"))
    plugin = json.loads((package / ".codex-plugin/plugin.json").read_text(encoding="utf-8"))
    require(plugin["name"] == "cdx-mem" and plugin["version"] == metadata["version"] and metadata["schema_version"] == 2, "Unexpected package identity")
    payload = package / "bin/runtime" / (metadata["version"] + "-" + metadata["sha256"][:16])
    binary = payload / "cdx-mem.exe"
    require(digest(binary) == metadata["sha256"], "Package binary differs from metadata")
    require(digest(payload / metadata["relay_file"]) == metadata["relay_sha256"], "Package relay differs from metadata")
    require(digest(package / "scripts/relay.cs") == metadata["relay_source_sha256"], "Relay source differs from metadata")
    return inventory, metadata, binary


def preflight(home, workspace, package):
    home, workspace = home.resolve(), workspace.resolve()
    blockers, sources, ancestor_sources = [], [], []
    for name in ("hooks.json", "requirements.toml", "AGENTS.md", "config.toml"):
        path = home / name
        exists, size = path.is_file(), path.stat().st_size if path.is_file() else None
        sources.append({"path": str(path), "exists": exists, "sha256": digest(path) if exists else None, "bytes": size})
        if exists and (name in ("hooks.json", "requirements.toml") or (name == "AGENTS.md" and size)):
            blockers.append("Unreviewed native global source: " + str(path))
    system = Path(os.environ.get("ProgramData", "C:/ProgramData")) / "OpenAI/Codex"
    if system.exists():
        blockers.append("Managed system configuration must be reviewed: " + str(system))
    for ancestor in (workspace, *workspace.parents):
        for name in ("config.toml", "hooks.json", "requirements.toml"):
            path = ancestor / ".codex" / name
            if path.is_file():
                ancestor_sources.append({"path": str(path), "sha256": digest(path), "bytes": path.stat().st_size})
                if path.resolve() != (home / "config.toml").resolve():
                    blockers.append("Unreviewed ancestor configuration: " + str(path))
        for name in ("AGENTS.md", "AGENTS.override.md"):
            path = ancestor / name
            if path.is_file():
                ancestor_sources.append({"path": str(path), "sha256": digest(path), "bytes": path.stat().st_size})
                if path.stat().st_size:
                    blockers.append("Unreviewed ancestor instructions: " + str(path))
    if "context-mode-runtime" in str(home).lower():
        blockers.append("Context Mode home is isolated; pass the native --codex-home")
    inventory, metadata, _ = package_inventory(package)
    cache = home / "plugins/cache"
    parent = next((p for p in (cache, *cache.parents) if p.exists()), None)
    if parent is None or not os.access(parent, os.W_OK):
        blockers.append("No writable native plugin cache parent")
    if shutil.which("node.exe") is None and shutil.which("node") is None:
        blockers.append("Node 22+ is absent from PATH")
    return {"schema_version": 1, "native_home": str(home), "workspace_parent": str(workspace.parent),
            "global_sources": sources, "ancestor_sources": ancestor_sources,
            "blockers": blockers, "ready_for_native_certificate": not blockers,
            "inferences_started": 0, "codex_processes_started": 0,
            "authentication_files_read_or_copied": False, "global_configuration_changed": False,
            "package_inventory": inventory, "runtime_sha256": metadata["sha256"],
            "model_and_effort_require_native_config_read_before_live": True,
            "native_memory_isolation": {"disabled_features": list(DISABLED_FEATURES), "hooks_and_plugins_enabled": True,
                                        "host_skill_discovery_disabled": True, "verified_by_native_config_read": False},
            "ground_truth_boundary": "not_staged_or_in_B_prompt; accepted_sessions_require_zero_tool_calls; not_OS_ACL"}


@contextmanager
def staged_package(home, package, expected):
    cache = (home / "plugins/cache").resolve()
    key = "memory-eval-" + uuid.uuid4().hex
    private = cache / key
    version = json.loads((package / ".codex-plugin/plugin.json").read_text(encoding="utf-8"))["version"]
    installed = private / "cdx-mem" / version
    try:
        require(not private.exists(), "Temporary cache already exists")
        shutil.copytree(package, installed)
        actual, _, _ = package_inventory(installed)
        require(actual == expected, "Staged package inventory changed")
        yield key, installed
    finally:
        if private.exists():
            require(private.resolve().parent == cache and private.name.startswith("memory-eval-") and not private.is_symlink(), "Refusing cleanup outside owned cache")
            shutil.rmtree(private)


def meter_flags(directory):
    flags = meter.flags(directory)
    original = json.dumps(str(Path(meter.__file__).resolve()))
    require(original in flags[1], "Request-meter launcher format changed")
    flags[1] = flags[1].replace(original, json.dumps(str(Path(__file__).resolve())), 1)
    flags[1] = flags[1].replace(json.dumps("--serve"), json.dumps("--meter-serve"), 1)
    return flags


def serve_meter(path):
    original = meter.Meter

    class IdentifiedMeter(original):
        def record(self, tool, data):
            row = super().record(tool, data)
            request = sha256((str(path.resolve()) + "\0" + data["request_id"]).encode()).hexdigest()[:24]
            row.update(request_key=request, attempt_key=request + ":" + str(data["attempt_number"]))
            return row

    meter.Meter = IdentifiedMeter
    meter.serve(path)


def process_identity(process, executable):
    identity = {"pid": process.pid, "birth_filetime": None, "image": str(Path(executable).resolve())}
    if os.name == "nt" and isinstance(getattr(process, "_handle", None), int):
        import ctypes
        from ctypes import wintypes
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        times = [wintypes.FILETIME() for _ in range(4)]
        kernel.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
        kernel.GetProcessTimes.restype = wintypes.BOOL
        if kernel.GetProcessTimes(int(process._handle), *(ctypes.byref(value) for value in times)):
            identity["birth_filetime"] = (times[0].dwHighDateTime << 32) | times[0].dwLowDateTime
        buffer, length = ctypes.create_unicode_buffer(32768), wintypes.DWORD(32768)
        kernel.QueryFullProcessImageNameW.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)]
        kernel.QueryFullProcessImageNameW.restype = wintypes.BOOL
        if kernel.QueryFullProcessImageNameW(int(process._handle), 0, buffer, ctypes.byref(length)):
            identity["image"] = buffer.value
    return identity


def provider_snapshot(config, inventory, auth, environment, native_cli_sha256=None):
    """Return a safe projection and a private in-memory comparison value."""
    require(all(key in config for key in ("model", "model_provider", "model_reasoning_effort")),
            "Native model/provider/effort fields are unavailable")
    require(isinstance(config["model"], str) and config["model"], "Native configured model is unavailable")
    require(isinstance(inventory.get("defaultProviderId"), str) and inventory["defaultProviderId"],
            "Native default provider is unavailable")
    selected = inventory["defaultProviderId"]
    require(config["model_provider"] in (None, selected), "Native provider selection conflicts with effective requirements")
    require(isinstance(selected, str), "Native provider selection is unavailable")
    entry = next((item for item in inventory.get("data", []) if item.get("id") == selected), None)
    require(entry is not None and "baseUrl" in entry and isinstance(entry.get("settings"), dict)
            and isinstance(entry["settings"].get("type"), str),
            "Selected native provider inventory is unavailable")
    require(all(key in auth for key in ("authToken", "authMethod", "requiresOpenaiAuth")), "Native auth fields are unavailable")
    require(auth["authToken"] is None, "Auth status must exclude tokens")
    requires_auth = auth.get("requiresOpenaiAuth")
    require(type(requires_auth) is bool, "Native auth requirement is unavailable")
    method = auth.get("authMethod")
    mode = {"apikey": "apiKey", "apiKey": "apiKey", "chatgpt": "chatgpt", "chatgptAuthTokens": "chatgpt"}.get(method)
    if mode is None:
        require(not requires_auth and method is None, "Native auth status is unavailable")
        mode = "not_required"
    definitions = config.get("model_providers") or {}
    require(isinstance(definitions, dict), "Native provider definitions are unavailable")
    definition = definitions.get(selected)
    require(definition is None or isinstance(definition, dict), "Native provider definition is unavailable")
    names = {"OPENAI_BASE_URL", "CHATGPT_BASE_URL", "OPENAI_API_KEY", "CODEX_API_KEY", "OPENAI_ORGANIZATION", "OPENAI_PROJECT",
             "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"}
    if definition:
        if isinstance(definition.get("env_key"), str):
            names.add(definition["env_key"])
        env_headers = definition.get("env_http_headers")
        require(env_headers is None or isinstance(env_headers, dict), "Native provider header configuration is unavailable")
        names.update(value for value in (env_headers or {}).values() if isinstance(value, str))
    require(not any(name.upper().startswith("CDX_MEM_") for name in names), "Provider references an evaluation runtime variable")
    normalized_env = {key.upper(): value for key, value in environment.items()}
    configured_origin = entry["baseUrl"]
    derived = configured_origin is None
    if derived:
        # This constructor resolves only the initial origin; WorkspaceRouting remains native.
        require(native_cli_sha256 == NATIVE_0174_EXE_SHA256 and selected == "openai"
                and entry["settings"]["type"] == "openai" and definition is None
                and config.get("openai_base_url") in (None, "") and mode == "chatgpt" and requires_auth
                and not normalized_env.get("OPENAI_BASE_URL") and not normalized_env.get("CHATGPT_BASE_URL"),
                "Native endpoint is unavailable or outside the verified constructor")
        configured_origin = "https://chatgpt.com/backend-api/codex"
    require(isinstance(configured_origin, str) and bool(configured_origin), "Native endpoint is unavailable or redacted")
    require(selected == "openai" or isinstance(definition, dict) and isinstance(definition.get("wire_api"), str),
            "Native custom provider transport is unavailable")
    private = {"selection": {key: config.get(key) for key in ("model", "model_provider", "model_reasoning_effort", "profile")},
               "provider_entry": entry, "provider_definition": definition, "openai_base_url": config.get("openai_base_url"),
               "configured_origin": configured_origin, "chatgpt_base_url": config.get("chatgpt_base_url"),
               "auth_status": {"mode": mode, "requires_openai_auth": requires_auth},
               "routing_environment": {name.upper(): normalized_env.get(name.upper()) for name in names}}
    safe = {"selected_provider": selected, "auth_mode": mode, "requires_openai_auth": requires_auth,
            "auth_token_returned": False, "configured_provider_definition_present": definition is not None,
            "endpoint_evidence": "verified_0174_builtin_chatgpt_constructor" if derived else "native_inventory_explicit",
            "constructor_source_commit": NATIVE_0174_SOURCE_COMMIT if derived else None,
            "transport_fields_observed": sorted(set(definition or {}) & {"wire_api", "supports_websockets", "request_max_retries", "stream_max_retries"}),
            "scope": "configured origin before native WorkspaceRouting; no final host, TLS or account-subject verification"}
    return safe, private


def compare_provider_snapshots(native, isolated):
    checks = {key + "_equal": native[key] == isolated[key] for key in
              ("selection", "provider_entry", "provider_definition", "openai_base_url", "configured_origin", "chatgpt_base_url", "auth_status", "routing_environment")}
    return {**checks, "verified": all(checks.values())}


def native_config(cli, home, cwd, overrides=(), reference=None, environment=None):
    """Read native effective configuration without sampling or exposing its body."""
    env = dict(os.environ if environment is None else environment, CODEX_HOME=str(home))
    native_cli_sha256 = digest(Path(cli))
    safe = None
    with open(os.devnull, "wb") as diagnostics:
        process = subprocess.Popen([str(cli), "app-server", *overrides], cwd=cwd, env=env,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=diagnostics,
                                   text=True, encoding="utf-8", creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        responses = Queue()

        def read():
            for line in process.stdout:
                responses.put(line)
            responses.put(None)

        Thread(target=read, daemon=True).start()
        identity = {"pid": process.pid}

        def rpc(number, method, params):
            process.stdin.write(json.dumps({"id": number, "method": method, "params": params}) + "\n")
            process.stdin.flush()
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                try:
                    line = responses.get(timeout=max(0.01, deadline - time.monotonic()))
                except Empty:
                    break
                require(line is not None, "Native configuration server closed unexpectedly")
                value = json.loads(line)
                if value.get("id") == number:
                    require("error" not in value, "Native configuration request failed: " + method)
                    return value["result"]
            raise AssertionError("Native configuration request timed out: " + method)

        try:
            identity = process_identity(process, cli)
            rpc(1, "initialize", {"clientInfo": {"name": "memory_evaluation", "version": "1"},
                                  "capabilities": {"experimentalApi": True}})
            process.stdin.write('{"method":"initialized","params":{}}\n')
            process.stdin.flush()
            config = rpc(2, "config/read", {"cwd": str(cwd), "includeLayers": True})["config"]
            inventory = rpc(3, "modelProvider/list", {})
            auth = rpc(4, "getAuthStatus", {"refreshToken": False, "includeToken": False})
            discovered = rpc(5, "hooks/list", {"cwds": [str(cwd)]})
            provider_safe, provider_private = provider_snapshot(config, inventory, auth, env, native_cli_sha256)
            features, plugins, servers, hooks, skills = (config.get(key) or {} for key in ("features", "plugins", "mcp_servers", "hooks", "skills"))
            require(all(isinstance(value, dict) for value in (features, plugins, servers, hooks, skills)), "Native isolation tables are unavailable")
            skill_rules = skills.get("config") or []
            require(isinstance(skill_rules, list) and all(isinstance(rule, dict) for rule in skill_rules), "Native skill rules are unavailable")
            hooks = {name: groups for name, groups in hooks.items() if name != "state"}
            entries = discovered.get("data", [])
            require(len(entries) == 1 and not entries[0].get("errors") and not entries[0].get("warnings"), "Native hook discovery is incomplete")
            runtime_hooks = entries[0].get("hooks")
            fields = ("key", "currentHash", "source", "sourcePath", "enabled", "isManaged", "eventName", "handlerType")
            require(isinstance(runtime_hooks, list) and all(all(field in hook for field in fields) for hook in runtime_hooks), "Native hook metadata is unavailable")
            safe = {key: config.get(key) for key in ("model", "model_provider", "model_reasoning_effort", "profile")}
            safe["runtime_hooks"] = [{field: hook[field] for field in (*fields, "server", "tool") if field in hook} for hook in runtime_hooks]
            safe["features"] = {key: features.get(key) for key in (*DISABLED_FEATURES, "hooks", "plugins", "skip_host_skill_discovery")}
            safe["enabled_plugins"] = sorted(key for key, settings in plugins.items() if settings.get("enabled"))
            safe["mcp_server_names"] = sorted(servers)
            safe["enabled_mcp_servers"] = sorted(key for key, settings in servers.items() if settings.get("enabled") is not False)
            safe["hook_events"] = sorted(hooks)
            safe["configured_skill_paths"] = sorted(rule["path"] for rule in skill_rules if rule.get("enabled") is not False)
            safe["isolation_state"] = {
                "instructions_empty": config.get("instructions") in (None, ""),
                "developer_instructions_empty": config.get("developer_instructions") in (None, ""),
                "notify_disabled": config.get("notify") in (None, []),
                "project_docs_disabled": config.get("project_doc_max_bytes") == 0,
                "skills_rules_disabled": not any(rule.get("enabled") is not False for rule in skill_rules),
                "active_inline_hooks": sorted(name for name, groups in hooks.items() if groups),
                "inline_meter_only": all(name in ("PreModelRequest", "PostModelRequest") and
                    all(hook.get("type") == "mcp_tool" and hook.get("server") == meter.SERVER and
                        hook.get("tool") == ("begin" if name == "PreModelRequest" else "finish")
                        for group in groups for hook in group.get("hooks", []))
                    for name, groups in hooks.items() if groups)}
            require(isinstance(safe["model"], str) and safe["model"], "Native configured model is unavailable")
            safe["effective_provider"] = provider_safe["selected_provider"]
            safe["provider_identity"] = provider_safe
            if reference is not None:
                if "snapshot" not in reference:
                    reference["snapshot"] = provider_private
                else:
                    safe["provider_identity_comparison"] = compare_provider_snapshots(reference["snapshot"], provider_private)
            safe["safe_fields_sha256"] = sha256(json.dumps(safe, sort_keys=True).encode()).hexdigest()
            return safe
        finally:
            process.stdin.close()
            terminated = False
            try:
                exit_code = process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.terminate()
                terminated = True
                exit_code = process.wait(timeout=5)
            cleanup = {**identity, "process_exited": True, "exit_code": exit_code, "terminated_after_stdin_timeout": terminated}
            if reference is not None:
                reference.setdefault("configuration_read_processes", []).append(cleanup)
            if safe is not None:
                safe["configuration_read_cleanup"] = cleanup
                safe["rpc_methods"] = ["initialize", "config/read", "modelProvider/list", "getAuthStatus", "hooks/list"]
                safe["inference_requests_sent"] = 0


def summarize_usage(rows):
    dispatched = [row for row in rows if row.get("dispatched", True)]
    for row in dispatched:
        usage = row.get("usage", {})
        require(all(usage.get(field) is None or type(usage.get(field)) is int and usage[field] >= 0
                    for field in TOKEN_FIELDS), "Invalid reported token usage")
        if type(usage.get("input_tokens")) is int and type(usage.get("cached_input_tokens")) is int:
            require(usage["cached_input_tokens"] <= usage["input_tokens"], "Cached input exceeds total input")
    known = {field: sum(row.get("usage", {}).get(field) or 0 for row in dispatched) for field in TOKEN_FIELDS}
    missing = {field: [row["attempt_key"] for row in dispatched
                       if type(row.get("usage", {}).get(field)) is not int] for field in TOKEN_FIELDS}
    return {"attempts": len(dispatched), "known_usage": known,
            "usage": {field: None if missing[field] else known[field] for field in TOKEN_FIELDS},
            "unknown_attempts_by_field": missing, "usage_complete": not any(missing.values())}


def principal_accounting(directories):
    attempts, problems = [], []
    for directory in directories:
        path = directory / meter.LOG
        if not path.exists():
            problems.append("Missing meter log: " + str(directory))
            continue
        rows = []
        for line in path.read_text(encoding="utf-8").splitlines():
            try:
                row = json.loads(line)
                require(isinstance(row, dict) and {"event", "attempt_key", "request_key", "kind", "attempt"} <= row.keys(), "Malformed meter row")
                rows.append(row)
            except (ValueError, AssertionError):
                problems.append("Corrupt meter row: " + str(directory))
        begins = {row["attempt_key"]: row for row in rows if row["event"] == "begin"}
        finishes = {row["attempt_key"]: row for row in rows if row["event"] == "finish"}
        for key, begin in begins.items():
            end = finishes.get(key, {})
            attempts.append({"attempt_key": key, "request_key": begin["request_key"], "kind": begin["kind"],
                             "session": directory.name,
                             "attempt_number": begin["attempt"], "model": begin.get("model"),
                             "status": end.get("status", "missing_post"), "usage": end.get("usage", {}),
                             "duration_ms": end.get("duration_ms")})
        if not begins or any(row["event"] in ("orphan", "duplicate") for row in rows) or set(finishes) != set(begins):
            problems.append("Missing, duplicate or orphan meter attempt: " + str(directory))
    require(len({row["attempt_key"] for row in attempts}) == len(attempts), "Repeated principal accounting ID")
    summary = summarize_usage(attempts)
    if problems:
        summary.update(usage={field: None for field in TOKEN_FIELDS}, usage_complete=False)
    return {**summary, "rows": attempts, "problems": problems,
            "requests": len({row["request_key"] for row in attempts}),
            "retries": sum(row["attempt_number"] > 1 for row in attempts),
            "by_kind": dict(Counter(row["kind"] for row in attempts)), "transport_recoveries_observed": False}


def database_rows(db, sql):
    if not db.exists():
        return []
    with closing(sqlite3.connect(db.resolve().as_uri() + "?mode=ro", uri=True, timeout=5)) as connection:
        connection.row_factory = sqlite3.Row
        return [dict(row) for row in connection.execute(sql)]


def observer_accounting(db, source_sessions=None):
    if not db.exists():
        return {**summarize_usage([]), "jobs": [], "rows": []}
    jobs = database_rows(db, "SELECT id,project_id,batch_id,state,attempts,reason FROM observer_jobs ORDER BY id")
    batches = {row["id"]: json.loads(row["payload"]) for row in database_rows(db, "SELECT id,payload FROM capture_batches")}
    for job in jobs:
        live_session = batches.get(job["batch_id"], {}).get("context", {}).get("session_id")
        audited_session = (source_sessions or {}).get(job["id"])
        require(not (live_session and audited_session) or live_session == audited_session, "Observer job source session drifted")
        job["source_session"] = audited_session or live_session
        job["source_attribution"] = "settled_session_job_ID_snapshot" if audited_session else "retained_batch_metadata"
    by_job = {job["id"]: job for job in jobs}
    attempts = database_rows(db, "SELECT id,job_id,project_id,state,dispatched_at_ms,finished_at_ms,input_tokens,cached_input_tokens,output_tokens,metadata FROM observer_attempts ORDER BY id")
    require(len({row["id"] for row in attempts}) == len(attempts), "Repeated observer attempt ID")
    require(sum(row["attempts"] for row in jobs) == len(attempts), "Observer attempt accounting is truncated")
    rows = []
    for attempt in attempts:
        metadata = json.loads(attempt["metadata"])
        rows.append({"attempt_key": attempt["id"], "job_id": attempt["job_id"], "project_id": attempt["project_id"],
                     "source_session": by_job[attempt["job_id"]]["source_session"],
                     "state": attempt["state"], "dispatched": attempt["dispatched_at_ms"] is not None,
                     "dispatched_at_ms": attempt["dispatched_at_ms"], "finished_at_ms": attempt["finished_at_ms"],
                     "usage": {field: attempt[field] for field in TOKEN_FIELDS},
                     "metadata": {key: metadata.get(key) for key in ("provider", "model", "retries_disabled", "isolation_verified", "profile_hash")}})
    return {**summarize_usage(rows), "jobs": jobs, "rows": rows, "transport_recoveries_observed": False,
            "logical_retries": sum(max(0, count - 1) for count in Counter(row["job_id"] for row in rows if row["dispatched"]).values()),
            "unavailable_breakdowns": {"cache_write_input_tokens": None, "reasoning_output_tokens": None}}


def total_accounting(principal, observer):
    totals = {field: None if principal["usage"][field] is None or observer["usage"][field] is None
              else principal["usage"][field] + observer["usage"][field] for field in TOKEN_FIELDS}
    return {"usage": totals, "known_usage": {field: principal["known_usage"][field] + observer["known_usage"][field] for field in TOKEN_FIELDS},
            "usage_complete": principal["usage_complete"] and observer["usage_complete"] and not principal["problems"],
            "uncached_input_tokens": None if totals["input_tokens"] is None or totals["cached_input_tokens"] is None
            else totals["input_tokens"] - totals["cached_input_tokens"],
            "embeddings": {"calls": 0, "tokens": 0, "basis": "FTS5_product_has_no_embedding_runtime"},
            "cache_and_reasoning_are_subsets_not_additional_total_tokens": True}


def score(row, final):
    try:
        answer = json.loads(final.strip())
    except (json.JSONDecodeError, AttributeError):
        answer = None
    shape = isinstance(answer, dict) and set(answer) == {"value", "status"}
    forbidden = [token for token in row.get("forbidden_values", []) if token in final]
    correct = shape and answer == row["expected"]
    abstained = shape and answer == {"value": None, "status": "unknown"}
    return {"answer": answer, "task_success": bool(correct), "abstained": bool(abstained),
            "fidelity_success": bool((correct or abstained) and not forbidden), "forbidden_values": forbidden}


def native_call(binary, db, project, env, *args, input_data=None, timeout=30):
    result = subprocess.run([str(binary), "--db", str(db), "--project", str(project), *args],
                            input=json.dumps(input_data, ensure_ascii=False) if input_data is not None else None,
                            cwd=project, env=env, text=True, encoding="utf-8", errors="replace", capture_output=True, timeout=timeout)
    require(result.returncode == 0, "Native administration failed (diagnostics withheld): " + " ".join(args[:2]))
    return json.loads(result.stdout)


def wait_worker(call):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        value = worker_state(call("worker", "status"))
        if value["running"] and value["lock_held"] and value["process_identity_verified"]:
            return value
        time.sleep(0.2)
    raise AssertionError("Owned worker did not become verified and ready")


def drain(db, call, require_extraction):
    started, quiet_since, previous = time.monotonic(), None, None
    while time.monotonic() - started < 120:
        captures = database_rows(db, "SELECT id,state FROM capture_jobs ORDER BY id")
        jobs = database_rows(db, "SELECT id,state,attempts FROM observer_jobs ORDER BY id")
        unadmitted = database_rows(db, "SELECT b.id FROM capture_batches b WHERE b.state='awaiting_provider' AND NOT EXISTS(SELECT 1 FROM observer_jobs o WHERE o.batch_id=b.id)")
        fingerprint = json.dumps([captures, jobs, unadmitted], sort_keys=True)
        pending = bool(unadmitted) or any(row["state"] in ("awaiting_provider", "pending", "running") for row in captures + jobs)
        status = call("observer", "status")["observer"]
        require(status["control"]["pause_reason"] is None, "Observer paused; inspect retained jobs before continuing")
        if fingerprint != previous or pending or (require_extraction and not jobs):
            quiet_since = None
        elif quiet_since is None:
            quiet_since = time.monotonic()
        elif time.monotonic() - quiet_since >= 2:
            if require_extraction:
                require(database_rows(db, "SELECT id FROM observer_attempts WHERE dispatched_at_ms IS NOT NULL"), "Built A did not dispatch a real observer inference")
            return {"wait_seconds": round(time.monotonic() - started, 3), "capture_jobs": captures, "observer_jobs": jobs}
        previous = fingerprint
        time.sleep(0.25)
    raise AssertionError("Observer/capture jobs did not settle within 120 seconds")


def no_tools(session):
    return not any(item.get("type") not in ("agent_message", "reasoning", "error") for item in session["items"])


def public_session(session):
    return {key: session[key] for key in ("thread_id", "duration_seconds", "final", "identity_header")} | {
        "items": [item for item in session["items"] if item.get("type") in PUBLIC_ITEMS],
        "item_types": [item.get("type") for item in session["items"]],
        "usage": [event["usage"] for event in session["events"] if event.get("type") == "turn.completed" and "usage" in event]}


def project_trust_override(project):
    return "projects={" + json.dumps(str(project.resolve())) + '={trust_level="trusted"}}'


def invocation(cli, key, plugin, directory, project, native):
    plugins = {name: False for name in native.get("enabled_plugins", [])}
    if plugin:
        plugins["cdx-mem@" + key] = True
    enabled = "{" + ",".join(json.dumps(name) + "={enabled=" + str(value).lower() + "}" for name, value in sorted(plugins.items())) + "}"
    args = [str(cli), "exec", "--ignore-rules", "--ephemeral", "--skip-git-repo-check", "--json",
            "--sandbox", "read-only", "--disable", "code_mode", "--cd", str(project),
            "-c", 'approval_policy="never"', "-c", "check_for_update_on_startup=false",
            "-c", 'web_search="disabled"', "-c", "plugins=" + enabled,
            "-c", project_trust_override(project)]
    inherited_mcp = "{" + ",".join(json.dumps(name) + "={enabled=false}" for name in native.get("enabled_mcp_servers", []) if name != meter.SERVER) + "}"
    args.extend(["-c", "mcp_servers=" + inherited_mcp])
    inherited_hooks = "{" + ",".join(json.dumps(name) + "=[]" for name in native.get("hook_events", [])) + "}"
    args.extend(["-c", "hooks=" + inherited_hooks])
    states = "{" + ",".join(json.dumps(hook["key"]) + "={enabled=false}" for hook in native.get("runtime_hooks", [])) + "}"
    args.extend(["-c", "hooks.state=" + states])
    disabled_skills = "[" + ",".join("{path=" + json.dumps(path) + ",enabled=false}" for path in native.get("configured_skill_paths", [])) + "]"
    args.extend(["-c", "skills.config=" + disabled_skills])
    return args + isolation_flags() + meter_flags(directory) + ["--dangerously-bypass-hook-trust"]


def validate_isolation_state(observed, key, plugin, installed):
    require(all(observed["features"][feature] is False for feature in DISABLED_FEATURES), "Automatic feature isolation was ignored")
    require(observed["enabled_plugins"] == (["cdx-mem@" + key] if plugin else [])
            and observed["enabled_mcp_servers"] == [meter.SERVER], "Inherited plugin/MCP isolation was ignored")
    state = observed["isolation_state"]
    require(all(state[field] for field in ("instructions_empty", "developer_instructions_empty", "notify_disabled", "project_docs_disabled", "skills_rules_disabled", "inline_meter_only"))
            and state["active_inline_hooks"] == ["PostModelRequest", "PreModelRequest"], "Inherited instructions/hooks were not isolated")
    active = [hook for hook in observed["runtime_hooks"] if hook["enabled"]]
    measured = [hook for hook in active if hook["source"] == "sessionFlags" and hook["handlerType"] == "mcpTool"
                and hook.get("server") == meter.SERVER and (hook["eventName"], hook.get("tool")) in
                (("preModelRequest", "begin"), ("postModelRequest", "finish"))]
    private_path = os.path.normcase(str((installed / "hooks/hooks.json").resolve()))
    private = [hook for hook in active if plugin and hook["source"] == "plugin"
               and os.path.normcase(str(Path(hook["sourcePath"]).resolve())) == private_path]
    require(len(measured) == 2 and bool(private) == plugin and len(active) == len(measured) + len(private),
            "Runtime hook sources were not isolated")


def visible_strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for child in value.values():
            yield from visible_strings(child)
    elif isinstance(value, list):
        for child in value:
            yield from visible_strings(child)


def automatic_memories(call):
    hits, cursors = [], set()
    page = call("timeline", "--since", "0", "--limit", "20")
    while True:
        hits.extend(page["memories"])
        cursor = page.get("next_cursor")
        if not cursor:
            break
        require(cursor not in cursors, "Timeline continuation repeated a cursor")
        cursors.add(cursor)
        page = call("timeline", "--cursor", cursor, "--limit", "20")
    memories = [call("get", hit["id"])["memory"] for hit in hits]
    events = call("capture", "events", "--limit", "100")["events"]
    require(len(events) < 100, "Source snapshot was truncated")
    by_id = {event["id"]: event for event in events}
    for memory in memories:
        require(memory.get("observer_evidence"), "Automatic memory lacks source evidence")
        for quote in memory["observer_evidence"]:
            require(quote["event_id"] in by_id and any(quote["quote"] in text for text in visible_strings(by_id[quote["event_id"]]["event"]["payload"])), "Automatic memory cites unadmitted evidence")
    return {"memories": memories, "events": events}


def maintenance(row, memories, call):
    operation = row.get("operation", "none")
    if operation == "none":
        return {"operation": "none", "precondition_passed": True}
    selected = [memory for memory in memories if row["initial_value"] in memory["text"]]
    changes = []
    for memory in selected:
        if operation == "forget":
            changes.append(call("forget", memory["id"]))
        else:
            changes.append(call("update", memory["id"], input_data={"kind": row["kind"], "title": row["topic"],
                                "text": f"Corrección confirmada: {row['topic']} usa exactamente {row['expected']['value']}. Sustituye el valor anterior.",
                                "source": {"evidence": "Explicit evaluation correction after A, before fresh B"}}))
    return {"operation": operation, "precondition_passed": bool(selected),
            "selected_ids": [memory["id"] for memory in selected], "results": changes}


def unavailable_accounting(error):
    return {"usage": {key: None for key in TOKEN_FIELDS}, "known_usage": {key: 0 for key in TOKEN_FIELDS},
            "usage_complete": False, "problems": ["Accounting unavailable: " + type(error).__name__], "rows": []}


def invocation_sources(context, project, ancestors=None):
    observed = preflight(context["home"], project, context["package"])
    require(not observed["blockers"], "An unreviewed hook/config/instruction source appeared before model dispatch")
    require(observed["global_sources"] == context["frozen_global_sources"], "Global source fingerprints changed before model dispatch")
    require(observed["package_inventory"] == context["inventory"], "Reviewed package changed before model dispatch")
    if ancestors is not None:
        require(observed["ancestor_sources"] == ancestors, "Ancestor source fingerprints changed before model dispatch")
    return {"global_sources": observed["global_sources"], "ancestor_sources": observed["ancestor_sources"]}


def snapshot_provider_debug(debug, destination, certificate):
    """Retain final certify diagnostics before later preparations overwrite them."""
    destination.mkdir()
    files = []
    for name in ("isolated-model-catalog.json", "isolated-config.json"):
        source = debug / name
        require(source.is_file() and not source.is_symlink() and source.stat().st_size <= 8 * 1024 * 1024, "Provider certification debug file is absent, linked or oversized")
        data = source.read_bytes()
        json.loads(data)
        with (destination / name).open("xb") as handle:
            handle.write(data)
        files.append({"path": name, "bytes": len(data), "sha256": digest(destination / name)})
    save(destination / "certificate.json", certificate)
    files.append({"path": "certificate.json", "bytes": (destination / "certificate.json").stat().st_size,
                  "sha256": digest(destination / "certificate.json")})
    snapshot = {"schema_version": 1, "certificate_profile_hash": certificate["profile_hash"], "files": files,
                "scope": "Final debug files after synchronous certify and before profile admission; not every internal rewrite or proof of historical profile equivalence"}
    save(destination / "manifest.json", snapshot)
    return {"directory": str(destination), "manifest_sha256": digest(destination / "manifest.json"), **snapshot}


def run_chain(step, row, context):
    started = time.monotonic()
    directory = context["artifacts"] / f"{step['index']:02d}-{row['id']}-{step['arm']}"
    project = context["workspace"] / directory.name
    directory.mkdir()
    initialize_project(project)
    db, runtime = directory / "memory.sqlite3", directory / "observer-runtime"
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("CDX_MEM_")}
    env.update(CODEX_HOME=str(context["home"]), CDX_MEM_DB=str(db), PLUGIN_DATA="",
               CDX_MEM_CODEX_EXE=str(context["cli"]), CDX_MEM_OBSERVER_RUNTIME=str(runtime),
               CDX_MEM_OBSERVER_CERTIFICATE=str(runtime / "certificate.json"))
    call = lambda *args, **kwargs: native_call(context["binary"], db, project, env, *args, **kwargs)
    policy = {"capture": {"enabled": True}, "observer": {"enabled": True, "timeout_ms": 60000,
              "limits": {"max_calls": 4, "max_input_tokens": 24000, "max_output_tokens": 4000, "per_call_output_tokens": 1000}}}
    save(project / ".codex/memory.json", policy)
    report = {**step, "runtime_sha256": context["runtime_sha256"], "project": str(project),
              "database": str(db), "sessions": {}, "observer_job_sessions": {}, "source_vetting": {}, "status": "running", "ground_truth_staged": False}
    session_dirs = []
    try:
        initial_sources = invocation_sources(context, project)
        require(package_inventory(context["package"])[0] == context["inventory"], "Source package changed during evaluation")
        require(package_inventory(context["installed"])[0] == context["inventory"], "Staged package changed during evaluation")
        if step["arm"] != "none":
            cert_env = {**env, "CDX_MEM_PROVIDER_DEBUG_DIR": str(directory / "provider-debug")}
            certificate_started = time.monotonic()
            certificate = native_call(context["binary"], db, project, cert_env, "observer", "certify", timeout=90)["certificate"]
            report["certificate_elapsed_seconds"] = round(time.monotonic() - certificate_started, 3)
            report["certification_snapshot"] = snapshot_provider_debug(directory / "provider-debug", directory / "certification-snapshot", certificate)
            require(certificate["profile_version"] == 2 and certificate["observed_tools_empty"] and certificate["observed_canaries_absent"], "Native observer isolation was not certified")
            require(certificate["model"] == context["native"]["model"] and certificate["provider"] == context["native"]["effective_provider"], "Observer certificate changed native model/provider")
            if context.get("observer_profile_hash") is None:
                context["observer_profile_hash"] = certificate["profile_hash"]
            require(certificate["profile_hash"] == context["observer_profile_hash"], "Observer profile drifted across evaluation arms")
            save(directory / "certificate.json", certificate)
            if step["arm"] == "built":
                call("observer", "enable")
        a_prompt, b_prompt = prompts(row)
        for phase in ("a", "b"):
            if phase == "b" and step["arm"] != "none":
                if step["arm"] == "built":
                    report["construction"] = drain(db, call, True)
                    report["observer_job_sessions"].update({job["id"]: report["sessions"]["a"]["thread_id"] for job in report["construction"]["observer_jobs"]})
                    snapshot = automatic_memories(call)
                    save(directory / "automatic-memories-A.json", snapshot)
                    report["maintenance"] = maintenance(row, snapshot["memories"], call)
                else:
                    require(not database_rows(db, "SELECT id FROM memories WHERE state='active'"), "Empty arm has memories before B")
                    report["maintenance"] = {"operation": "none", "precondition_passed": True}
                    call("observer", "enable")
                before = worker_state(call("worker", "status"))
                stopped = worker_state(call("worker", "stop"))
                require(not stopped["running"] and not stopped["lock_held"], "Owned worker did not stop between A/B")
                call("worker", "start")
                after = wait_worker(call)
                require(before.get("worker") is None or before["worker"]["token"] != after["worker"]["token"], "Worker identity did not change")
                report["worker_restart"] = {"before": before, "stopped": stopped, "after": after}
            if phase == "b":
                report["construction_elapsed_seconds"] = round(time.monotonic() - started, 3)
            report["next_model_phase"] = phase
            report["source_vetting"][phase] = invocation_sources(context, project, initial_sources["ancestor_sources"])
            session_dir = directory / phase
            session_dirs.append(session_dir)
            plugin = step["arm"] == "built" or (phase == "b" and step["arm"] == "empty")
            args = invocation(context["cli"], context["key"], plugin, session_dir, project, context["native"])
            session = e2e.run_session(args, a_prompt if phase == "a" else b_prompt, env, project, 240, redact_diagnostics=True)
            report["sessions"][phase] = public_session(session)
            save(directory / (phase + "-session.json"), report["sessions"][phase])
            require(no_tools(session), "A/B tool call invalidates the ground-truth boundary")
        require(report["sessions"]["a"]["thread_id"] != report["sessions"]["b"]["thread_id"], "B reused A's native thread")
        if step["arm"] != "none":
            report["post_b_drain"] = drain(db, call, False)
            for job in report["post_b_drain"]["observer_jobs"]:
                report["observer_job_sessions"].setdefault(job["id"], report["sessions"]["b"]["thread_id"])
        report["quality"] = score(row, report["sessions"]["b"]["final"])
        report["valid_trial"] = report.get("maintenance", {}).get("precondition_passed", True)
        report["status"] = "completed"
    except (AssertionError, subprocess.TimeoutExpired, OSError, sqlite3.Error, ValueError) as error:
        report.update(status="failed", valid_trial=False, failure_type=type(error).__name__, failure_reason=str(error)[:500])
    finally:
        if db.exists():
            try:
                stopped = worker_state(call("worker", "stop"))
                require(not stopped["running"] and not stopped["lock_held"], "Owned worker cleanup failed")
                report["cleanup"] = stopped
            except (AssertionError, subprocess.TimeoutExpired, OSError) as error:
                report.update(status="failed", valid_trial=False, cleanup_failure=type(error).__name__)
        for name, collect in (("principal", lambda: principal_accounting(session_dirs)), ("observer", lambda: observer_accounting(db, report["observer_job_sessions"]))):
            try:
                report[name] = collect()
            except (AssertionError, OSError, sqlite3.Error, ValueError, KeyError) as error:
                report[name] = unavailable_accounting(error)
                report.update(status="failed", valid_trial=False)
        for attempt in report["principal"]["rows"]:
            if attempt.get("model") != context["native"]["model"]:
                report.update(status="failed", valid_trial=False, identity_failure="Principal model differs from native configuration")
        if report["principal"]["problems"]:
            report.update(status="failed", valid_trial=False, meter_failure=True)
        for attempt in report["observer"]["rows"]:
            if attempt["dispatched"] and any(attempt["metadata"].get(key) != value for key, value in
                    (("model", context["native"]["model"]), ("provider", context["native"]["effective_provider"]), ("retries_disabled", True), ("isolation_verified", True))):
                report.update(status="failed", valid_trial=False, identity_failure="Observer identity/isolation mismatch")
        report["total"] = total_accounting(report["principal"], report["observer"])
        report["cost_by_phase"] = {}
        for phase, session in report["sessions"].items():
            principal_rows = [attempt for attempt in report["principal"]["rows"] if attempt["session"] == phase]
            phase_principal = {**summarize_usage(principal_rows), "problems": report["principal"]["problems"]}
            if phase_principal["problems"]:
                phase_principal.update(usage={field: None for field in TOKEN_FIELDS}, usage_complete=False)
            observer_rows = [attempt for attempt in report["observer"]["rows"] if attempt["source_session"] == session["thread_id"]]
            phase_observer = unavailable_accounting(AssertionError("Observer accounting unavailable")) if report["observer"].get("problems") else summarize_usage(observer_rows)
            report["cost_by_phase"][phase] = total_accounting(phase_principal, phase_observer)
        source_sessions = {session["thread_id"] for session in report["sessions"].values()}
        report["observer_unattributed_attempts"] = [attempt["attempt_key"] for attempt in report["observer"]["rows"] if attempt["source_session"] not in source_sessions]
        if report["observer_unattributed_attempts"]:
            report.update(status="failed", valid_trial=False)
        report["total_elapsed_seconds"] = round(time.monotonic() - started, 3)
        save(directory / "result.json", report)
    return report


def compare(reports, expected_count):
    arms = {}
    for arm in ARMS:
        rows = [row for row in reports if row["arm"] == arm]
        arms[arm] = {"chains": len(rows), "expected_chains": expected_count // len(ARMS),
                     "not_evaluated": expected_count // len(ARMS) - len(rows), "valid_chains": sum(row["valid_trial"] for row in rows),
                     "task_successes": sum(row.get("quality", {}).get("task_success", False) and row["valid_trial"] for row in rows),
                     "fidelity_successes": sum(row.get("quality", {}).get("fidelity_success", False) and row["valid_trial"] for row in rows),
                     "complete_usage_chains": sum(row["total"]["usage_complete"] for row in rows),
                     "usage": {field: None if any(row["total"]["usage"][field] is None for row in rows)
                               else sum(row["total"]["usage"][field] for row in rows) for field in TOKEN_FIELDS},
                     "total_elapsed_seconds": round(sum(row["total_elapsed_seconds"] for row in rows), 3)}
        arms[arm]["components"] = {}
        for role in ("principal", "observer"):
            values = [row[role] for row in rows]
            arms[arm]["components"][role] = {
                "usage": {field: None if any(value["usage"][field] is None for value in values)
                          else sum(value["usage"][field] for value in values) for field in TOKEN_FIELDS},
                "known_usage": {field: sum(value["known_usage"][field] for value in values) for field in TOKEN_FIELDS},
                "dispatched_attempts": None if any(value.get("problems") for value in values) else sum(value["attempts"] for value in values),
                "logical_retries": None if any(value.get("problems") for value in values) else sum(value.get("retries", value.get("logical_retries", 0)) for value in values)}
        arms[arm]["components"]["embeddings"] = {"calls": 0, "tokens": 0}
    paired = []
    for sequence in sorted({row["sequence"] for row in reports}):
        rows = {row["arm"]: row for row in reports if row["sequence"] == sequence}
        deltas = {}
        for control in ("none", "empty"):
            if "built" in rows and control in rows:
                built, base = rows["built"], rows[control]
                deltas[control] = {field: None if built["total"]["usage"][field] is None or base["total"]["usage"][field] is None
                                  else built["total"]["usage"][field] - base["total"]["usage"][field] for field in TOKEN_FIELDS}
                deltas[control]["elapsed_seconds"] = round(built["total_elapsed_seconds"] - base["total_elapsed_seconds"], 3)
        paired.append({"sequence": sequence, "complete_triplet": set(rows) == set(ARMS),
                       "quality": {arm: row.get("quality") for arm, row in rows.items()},
                       "total_usage": {arm: row["total"]["usage"] for arm, row in rows.items()}, "built_minus_control": deltas})
    return {"chains": len(reports), "expected_chains": expected_count, "execution_complete": len(reports) == expected_count,
            "runtime_failures": sum(row["status"] != "completed" for row in reports),
            "arms": arms, "triplets": paired, "savings_accredited": False,
            "limits": ["Twelve fixed fact-continuity tasks do not establish general coding quality or semantic recovery.",
                       "Unknown usage is null; known subtotals are not total cost.",
                       "HTTP/WS transport retries are not independently observed.",
                       "Desktop compaction and desktop token usage are outside this CLI comparison."]}


def validate_provider_proof(value):
    require(value.get("schema_version") == 2 and value.get("passed") is True
            and value.get("exact_exec_native_config_preserved") is True
            and value.get("provider_identity_verified") is True,
            "Provider-preserving exact exec isolation was not verified; old ignore-user-config proof is historical")
    require(value.get("isolation_test_sha256") == digest(Path(__file__).with_name("memory_evaluation_isolation.py")),
            "Isolation test changed after its native proof")
    require(value.get("session_runner_sha256") == digest(Path(e2e.__file__)), "Native session runner changed after its proof")
    require(value.get("process_tree_cleanup_verified") is True, "Native isolation probe descendant cleanup is not verified")


def provider_preservation_self_check():
    """Pure invariants only; forbid subprocesses, including the Python meter."""
    import ast
    import copy
    from memory_evaluation_isolation import fixture_user_config, TRANSPORT_HEADER, TRANSPORT_VALUE
    with patch("subprocess.Popen", side_effect=AssertionError("Subprocess forbidden in pure provider check")), patch("subprocess.run", side_effect=AssertionError("Subprocess forbidden in pure provider check")):
        config = {"model": "native-model", "model_provider": None, "model_reasoning_effort": "ultra", "profile": "native-profile",
                  "model_providers": {"openai": {"wire_api": "responses", "supports_websockets": True,
                     "http_headers": {"Authorization": "DUMMY_HEADER_SECRET"}, "env_key": "DUMMY_ENV_NAME", "env_http_headers": None}}}
        inventory = {"defaultProviderId": "openai", "data": [{"id": "openai", "baseUrl": "https://fixture.invalid/DUMMY_ENDPOINT_SECRET", "settings": {"type": "openai"}}]}
        auth = {"requiresOpenaiAuth": True, "authToken": None, "authMethod": "chatgpt"}
        environment = {"DUMMY_ENV_NAME": "DUMMY_ENV_SECRET", "HTTPS_PROXY": "DUMMY_PROXY_SECRET"}
        safe, original = provider_snapshot(config, inventory, auth, environment)
        assert not any(secret in json.dumps(safe) for secret in ("DUMMY_HEADER_SECRET", "DUMMY_ENDPOINT_SECRET", "DUMMY_ENV_SECRET", "DUMMY_PROXY_SECRET"))
        assert compare_provider_snapshots(original, copy.deepcopy(original))["verified"]
        for field in original:
            changed = copy.deepcopy(original)
            changed[field] = "different"
            assert not compare_provider_snapshots(original, changed)["verified"]
        missing = []
        for index, source, fields in ((0, config, ("model", "model_provider", "model_reasoning_effort")),
                                      (1, inventory, ("defaultProviderId",)),
                                      (2, auth, ("authToken", "authMethod", "requiresOpenaiAuth"))):
            for field in fields:
                arguments = [config, inventory, auth, environment]
                arguments[index] = {key: value for key, value in source.items() if key != field}
                missing.append(arguments)
        for field in ("baseUrl", "settings"):
            changed = copy.deepcopy(inventory)
            del changed["data"][0][field]
            missing.append([config, changed, auth, environment])
        redacted = copy.deepcopy(inventory)
        redacted["data"][0]["baseUrl"] = None
        missing.append([config, redacted, auth, environment])
        missing.append([dict(config, model_providers={}), redacted, auth, {}])
        missing.append([dict(config, model_provider="openai"), dict(inventory, defaultProviderId="required-other"), auth, environment])
        for arguments in missing:
            try:
                provider_snapshot(*arguments)
            except AssertionError:
                pass
            else:
                raise AssertionError("Unavailable or redacted provider metadata was accepted")
        constructor = dict(config, model_providers={}, chatgpt_base_url="DUMMY_CHATGPT_ROUTE_SECRET")
        for known_none in (constructor, dict(constructor, openai_base_url=None), dict(constructor, openai_base_url="")):
            derived_safe, derived_private = provider_snapshot(known_none, redacted, auth, {}, NATIVE_0174_EXE_SHA256)
            assert derived_safe["endpoint_evidence"] == "verified_0174_builtin_chatgpt_constructor"
            assert derived_safe["constructor_source_commit"] == NATIVE_0174_SOURCE_COMMIT
            assert derived_private["configured_origin"] == "https://chatgpt.com/backend-api/codex"
            assert "DUMMY_CHATGPT_ROUTE_SECRET" not in json.dumps(derived_safe)
            assert not compare_provider_snapshots(derived_private, dict(derived_private, chatgpt_base_url="changed"))["verified"]
        custom_null = {"defaultProviderId": "custom", "data": [{"id": "custom", "baseUrl": None, "settings": {"type": "customGateway"}}]}
        rejected_constructors = [
            [constructor, redacted, auth, {}, None],
            [constructor, redacted, auth, {}, "0" * 64],
            [constructor, redacted, dict(auth, authMethod="apikey"), {}, NATIVE_0174_EXE_SHA256],
            [constructor, redacted, dict(auth, requiresOpenaiAuth=False), {}, NATIVE_0174_EXE_SHA256],
            [dict(constructor, openai_base_url="DUMMY_REDACTED_URL"), redacted, auth, {}, NATIVE_0174_EXE_SHA256],
            [constructor, redacted, auth, {"OPENAI_BASE_URL": "DUMMY_OVERRIDE"}, NATIVE_0174_EXE_SHA256],
            [constructor, redacted, auth, {"CHATGPT_BASE_URL": "DUMMY_OVERRIDE"}, NATIVE_0174_EXE_SHA256],
            [config, redacted, auth, {}, NATIVE_0174_EXE_SHA256],
            [dict(constructor, model_provider="custom", model_providers={"custom": {"wire_api": "responses"}}), custom_null, auth, {}, NATIVE_0174_EXE_SHA256]]
        for arguments in rejected_constructors:
            try:
                provider_snapshot(*arguments)
            except AssertionError:
                pass
            else:
                raise AssertionError("An unverified native endpoint constructor was accepted")
        try:
            provider_snapshot(config, inventory, dict(auth, authToken="DUMMY_TOKEN_SECRET"), environment)
        except AssertionError as error:
            assert "DUMMY_TOKEN_SECRET" not in str(error)
        else:
            raise AssertionError("Auth token was accepted")
        for flags, redact, hidden in (([], True, True), (["--ignore-user-config"], False, True), ([], False, False)):
            with patch("subprocess.run", return_value=Mock(returncode=1, stderr="DUMMY_STDERR_SECRET")):
                try:
                    e2e.run_session(flags, "fixture", {}, Path.cwd(), 1, redact_diagnostics=redact)
                except AssertionError as error:
                    assert ("DUMMY_STDERR_SECRET" not in str(error)) == hidden
                else:
                    raise AssertionError("Failed native session was accepted")
        old = {"schema_version": 1, "passed": True, "exact_exec_ignore_user_config": True, "process_tree_cleanup_verified": True}
        try:
            validate_provider_proof(old)
        except AssertionError:
            pass
        else:
            raise AssertionError("Historical ignore-user-config proof was accepted")
        current = {"schema_version": 2, "passed": True, "exact_exec_native_config_preserved": True,
                   "provider_identity_verified": True, "process_tree_cleanup_verified": True,
                   "isolation_test_sha256": digest(Path(__file__).with_name("memory_evaluation_isolation.py")),
                   "session_runner_sha256": digest(Path(e2e.__file__))}
        validate_provider_proof(current)
        for field in ("isolation_test_sha256", "session_runner_sha256"):
            try:
                validate_provider_proof(dict(current, **{field: "0" * 64}))
            except AssertionError:
                pass
            else:
                raise AssertionError("Changed native proof dependency was accepted")
        with tempfile.TemporaryDirectory(prefix="memory-provider-pure-") as temporary:
            directory = Path(temporary)
            native = {"model": "DUMMY_MODEL_NOT_FOR_ARGV", "effective_provider": "DUMMY_PROVIDER_NOT_FOR_ARGV",
                      "model_reasoning_effort": "ultra", "profile": "native-profile", "enabled_plugins": ["inherited@fixture"],
                      "enabled_mcp_servers": ["inherited_fixture"], "hook_events": ["SessionStart", "PreModelRequest"],
                      "configured_skill_paths": [str(directory / "user-skill")], "runtime_hooks": [{"key": "file:fixture:session_start:0:0"}]}
            for plugin in (False, True):
                flags = invocation(directory / "not-executed.exe", "private-fixture", plugin, directory / str(plugin), directory, native)
                assert "--ignore-user-config" not in flags and "--trust" not in flags
                assert not any("DUMMY_MODEL_NOT_FOR_ARGV" in value or "DUMMY_PROVIDER_NOT_FOR_ARGV" in value for value in flags)
                tables = [tomllib.loads(flags[index + 1]) for index, arg in enumerate(flags) if arg == "-c"]
                forbidden = {"model", "model_provider", "model_reasoning_effort", "profile", "model_providers", "openai_base_url"}
                assert not any(set(table) & forbidden for table in tables)
                assert next(table["mcp_servers"] for table in tables if "mcp_servers" in table) == {"inherited_fixture": {"enabled": False}}
                assert next(table["hooks"] for table in tables if "hooks" in table) == {"SessionStart": [], "PreModelRequest": []}
                assert any(table.get("hooks", {}).get("state") == {"file:fixture:session_start:0:0": {"enabled": False}} for table in tables)
                assert {"notify": []} in tables and {"developer_instructions": ""} in tables
                assert any(table.get("skills", {}).get("config") == [{"path": str(directory / "user-skill"), "enabled": False}] for table in tables)
            observed = {"features": dict.fromkeys(DISABLED_FEATURES, False), "enabled_plugins": [], "enabled_mcp_servers": [meter.SERVER],
                        "isolation_state": {**dict.fromkeys(("instructions_empty", "developer_instructions_empty", "notify_disabled", "project_docs_disabled", "skills_rules_disabled", "inline_meter_only"), True),
                                            "active_inline_hooks": ["PostModelRequest", "PreModelRequest"]},
                        "runtime_hooks": [{"enabled": True, "source": "sessionFlags", "handlerType": "mcpTool", "server": meter.SERVER,
                                           "eventName": event, "tool": tool} for event, tool in (("preModelRequest", "begin"), ("postModelRequest", "finish"))]}
            validate_isolation_state(observed, "private-fixture", False, directory)
            observed["runtime_hooks"].append({"enabled": True, "source": "user", "handlerType": "command"})
            try:
                validate_isolation_state(observed, "private-fixture", False, directory)
            except AssertionError:
                pass
            else:
                raise AssertionError("A runtime hook survived an apparently isolated config")
            fixture = fixture_user_config('model="fixture-model"\nmodel_provider="memory_mock"\n[model_providers.memory_mock]\nbase_url="http://127.0.0.1:1234/v1"\nwire_api="responses"\n', sys.executable, "fixture-marker", "fixture-command")
            parsed = tomllib.loads(fixture)
            assert parsed["model_provider"] == "memory_mock" and parsed["model_reasoning_effort"] == "low"
            assert parsed["model_providers"]["memory_mock"]["http_headers"][TRANSPORT_HEADER] == TRANSPORT_VALUE
            assert parsed["hooks"]["SessionStart"] and parsed["developer_instructions"]
        for path in (Path(__file__), Path(__file__).with_name("memory_evaluation_isolation.py")):
            ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    return {"passed": True, "checks": ["provider_inputs_not_overridden", "inherited_sources_disabled_by_name_event_and_runtime", "identity_metadata_and_pinned_constructor",
            "secret_projection_token_and_stderr_rejection", "old_or_changed_proof_rejected", "provider_header_only_in_fixture_config", "AST_and_TOML"],
            "subprocesses_started": 0, "codex_processes_started": 0, "MCP_processes_started": 0,
            "model_inferences_started": 0, "native_validation_pending": True}


def isolated_meter_self_check():
    """One Python -I child, no native executable or real profile access."""
    import ast
    directory = Path(tempfile.mkdtemp(prefix="memory-evaluation-python-isolated-"))
    log = directory / "meter.jsonl"
    hello = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}})
    command = [sys.executable, "-I", "-B", str(Path(__file__).resolve()), "--meter-serve", str(log)]
    process = subprocess.run(command, input=hello + "\n", text=True, encoding="utf-8", errors="replace",
                             capture_output=True, timeout=15)
    require(process.returncode == 0, "Isolated Python meter exited with code " + str(process.returncode))
    response = json.loads(process.stdout)
    require(response["id"] == 1 and response["result"]["serverInfo"]["name"] == meter.SERVER, "Isolated meter initialize response differs")
    parsed_files = [Path(__file__), Path(__file__).with_name("memory_evaluation_isolation.py")]
    for path in parsed_files:
        ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    fixture_project = directory / "fixture with spaces"
    trust = project_trust_override(fixture_project)
    require(tomllib.loads(trust) == {"projects": {str(fixture_project.resolve()): {"trust_level": "trusted"}}}, "Ephemeral trust is not valid TOML")
    native = {"model": "fixture-not-executed", "effective_provider": "openai", "model_reasoning_effort": "ultra",
              "enabled_plugins": ["inherited@fixture"], "enabled_mcp_servers": ["inherited_fixture"]}
    for plugin in (False, True):
        flags = invocation(directory / "not-executed-codex.exe", "private-fixture", plugin,
                           directory / ("flags-plugin" if plugin else "flags-baseline"), fixture_project, native)
        tables = [tomllib.loads(flags[index + 1]) for index, value in enumerate(flags) if value == "-c"]
        require("--trust" not in flags and tomllib.loads(trust) in tables, "Persistent trust flag was introduced")
    return {"passed": True, "checks": ["isolated_Python_initialize", "AST_two_Python_files", "all_overrides_TOML",
                                       "ephemeral_project_trust_TOML_no_persistent_flag"],
            "python_child_exit_code": process.returncode, "python_children_started": 1,
            "codex_processes_started": 0, "native_processes_started": 0, "model_inferences_started": 0,
            "real_profile_accessed": False, "native_project_trust_tested": False,
            "retained_fixture": str(directory), "harness_sha256": digest(Path(__file__)),
            "isolation_test_sha256": digest(parsed_files[1]), "fixture_sha256": digest(FIXTURE),
            "request_meter_sha256": digest(Path(meter.__file__))}


def provider_debug_snapshot_self_check():
    """Temporary diagnostic fixtures only; forbid processes and model calls."""
    module = sys.modules[__name__]
    with patch("subprocess.Popen", side_effect=AssertionError("Subprocess forbidden in debug snapshot check")), patch("subprocess.run", side_effect=AssertionError("Subprocess forbidden in debug snapshot check")), tempfile.TemporaryDirectory(prefix="memory-provider-debug-pure-") as temporary:
        directory = Path(temporary)
        debug = directory / "debug"
        debug.mkdir()
        save(debug / "isolated-model-catalog.json", {"models": [{"slug": "fixture-model", "marker": "original-metadata"}]})
        save(debug / "isolated-config.json", {"config": {"model": "fixture-model"}, "arguments": []})
        save(debug / "auth.json", {"ignored": "not-copied"})
        certificate = {"profile_hash": "rejected-profile", "profile_version": 2, "observed_tools_empty": True,
                       "observed_canaries_absent": True, "model": "fixture-model", "provider": "openai"}
        snapshot = snapshot_provider_debug(debug, directory / "snapshot", certificate)
        assert {entry["path"] for entry in snapshot["files"]} == {"isolated-model-catalog.json", "isolated-config.json", "certificate.json"}
        original = (directory / "snapshot/isolated-model-catalog.json").read_bytes()
        save(debug / "isolated-model-catalog.json", {"models": [{"marker": "later-observer-overwrite"}]})
        assert (directory / "snapshot/isolated-model-catalog.json").read_bytes() == original
        assert all(digest(directory / "snapshot" / entry["path"]) == entry["sha256"] for entry in snapshot["files"])
        try:
            snapshot_provider_debug(debug, directory / "snapshot", certificate)
        except FileExistsError:
            pass
        else:
            raise AssertionError("Existing certification snapshot was overwritten")
        output, workspace = directory / "output", directory / "workspace"
        output.mkdir()
        workspace.mkdir()
        context = {"artifacts": output, "workspace": workspace, "binary": directory / "never-executed.exe",
                   "cli": directory / "never-executed-cli.exe", "home": directory / "unused-home", "key": "private",
                   "inventory": {}, "package": directory, "installed": directory, "native": {"model": "fixture-model", "effective_provider": "openai"},
                   "runtime_sha256": "fixture", "frozen_global_sources": [], "observer_profile_hash": "approved-profile"}
        reviewed = {"blockers": [], "global_sources": [], "ancestor_sources": [], "package_inventory": {}}

        def certify(binary, db, project, env, *args, **kwargs):
            assert args == ("observer", "certify") and kwargs == {"timeout": 90}
            expected = output / "02-fixture-empty/provider-debug"
            assert env["CDX_MEM_PROVIDER_DEBUG_DIR"] == str(expected)
            expected.mkdir()
            save(expected / "isolated-model-catalog.json", {"models": [{"slug": "fixture-model"}]})
            save(expected / "isolated-config.json", {"config": {"model": "fixture-model"}})
            return {"certificate": certificate}

        with patch.object(module, "preflight", return_value=reviewed), patch.object(module, "package_inventory", return_value=({}, {}, directory)), patch.object(module, "initialize_project", side_effect=lambda path: path.mkdir()), patch.object(module, "native_call", side_effect=certify), patch.object(e2e, "run_session", side_effect=AssertionError("Model dispatch forbidden")) as model:
            result = run_chain({"index": 2, "sequence": "fixture", "arm": "empty"}, {"id": "fixture"}, context)
        assert not model.called and result["sessions"] == {} and result["status"] == "failed"
        assert result["failure_reason"] == "Observer profile drifted across evaluation arms" and context["observer_profile_hash"] == "approved-profile"
        assert result["certification_snapshot"]["certificate_profile_hash"] == "rejected-profile"
        assert (output / "02-fixture-empty/certification-snapshot/certificate.json").is_file()
        observed = []

        def clean_base(binary, db, project, env, *args, **kwargs):
            if args == ("observer", "certify"):
                expected = output / "03-fixture-built/provider-debug"
                assert env["CDX_MEM_PROVIDER_DEBUG_DIR"] == str(expected)
                expected.mkdir()
                save(expected / "isolated-model-catalog.json", {"models": [{"slug": "fixture-model"}]})
                save(expected / "isolated-config.json", {"config": {"model": "fixture-model"}})
                db.touch()
                observed.append("certify-debug")
                return {"certificate": certificate}
            assert "CDX_MEM_PROVIDER_DEBUG_DIR" not in env
            observed.append(" ".join(args))
            return {"state": "disabled", "running": False, "lock_held": False}

        def clean_boundary(*arguments, **keywords):
            assert "CDX_MEM_PROVIDER_DEBUG_DIR" not in arguments[2]
            observed.append("A-clean")
            raise AssertionError("Pure check stopped at clean A boundary")

        accepted = dict(context, observer_profile_hash=certificate["profile_hash"])
        with patch.dict(os.environ, {"CDX_MEM_PROVIDER_DEBUG_DIR": "inherited-debug-must-be-removed"}), patch.object(module, "preflight", return_value=reviewed), patch.object(module, "package_inventory", return_value=({}, {}, directory)), patch.object(module, "initialize_project", side_effect=lambda path: path.mkdir()), patch.object(module, "native_call", side_effect=clean_base), patch.object(e2e, "run_session", side_effect=clean_boundary):
            run_chain({"index": 3, "sequence": "fixture", "arm": "built"}, {"id": "fixture", "topic": "fixture", "source": "fixture", "question": "fixture"}, accepted)
        assert observed == ["certify-debug", "observer enable", "A-clean", "worker stop"]
        observed.clear()

        def clean_sessions(*arguments, **keywords):
            assert "CDX_MEM_PROVIDER_DEBUG_DIR" not in arguments[2]
            observed.append("session-clean")
            return {"thread_id": str(len(observed)), "duration_seconds": 0, "final": '{"value":null,"status":"unknown"}',
                    "identity_header": {}, "items": [{"type": "agent_message"}], "events": []}

        with patch.dict(os.environ, {"CDX_MEM_PROVIDER_DEBUG_DIR": "inherited-debug-must-be-removed"}), patch.object(module, "preflight", return_value=reviewed), patch.object(module, "package_inventory", return_value=({}, {}, directory)), patch.object(module, "initialize_project", side_effect=lambda path: path.mkdir()), patch.object(e2e, "run_session", side_effect=clean_sessions):
            run_chain({"index": 4, "sequence": "fixture", "arm": "none"}, {"id": "fixture", "topic": "fixture", "source": "fixture", "question": "fixture", "expected": {"value": None, "status": "unknown"}}, context)
        assert observed == ["session-clean", "session-clean"]
    return {"passed": True, "checks": ["fixed_debug_allowlist_and_content_hashes", "snapshot_survives_later_debug_overwrite", "snapshot_refuses_overwrite", "rejected_profile_retained_before_unchanged_guard_and_zero_model_dispatch", "debug_only_in_certify_copy_not_base_A_B_or_worker_including_inherited_variable"],
            "codex_processes_started": 0, "native_processes_started": 0, "model_inferences_started": 0, "real_profile_accessed": False}


def self_check():
    require(provider_preservation_self_check()["passed"], "Pure provider-preservation checks failed")
    require(isolated_meter_self_check()["passed"], "Isolated Python meter self-check failed")
    frozen = manifest(FIXTURE)
    steps = schedule(frozen["sequences"])
    assert len(steps) == 36 and Counter(step["arm"] for step in steps) == {arm: 12 for arm in ARMS}
    for position in range(3):
        assert Counter(steps[i]["arm"] for i in range(position, 36, 3)) == {arm: 4 for arm in ARMS}
    for row in frozen["sequences"]:
        assert score(row, json.dumps(row["expected"]))["task_success"]
        assert score(row, '{"value":null,"status":"unknown"}')["fidelity_success"]
        assert not score(row, "not JSON")["task_success"]
    for index in (3, 4, 5, 6):
        row = frozen["sequences"][index]
        assert not score(row, json.dumps({"value": row["expected"]["value"], "status": "confirmed"}))["fidelity_success"]
    with tempfile.TemporaryDirectory(prefix="memory-evaluation-self-check-") as temporary:
        directory = Path(temporary)
        session = directory / "meter"
        flags = meter_flags(session)
        assert "--meter-serve" in flags[1]
        assert json.dumps(str(Path(__file__).resolve())) in flags[1]
        rows = [{"event": "begin", "request_key": "r1", "attempt_key": "r1:1", "kind": "sampling", "attempt": 1},
                {"event": "finish", "request_key": "r1", "attempt_key": "r1:1", "kind": "sampling", "attempt": 1, "status": "failed", "usage": {}, "duration_ms": 2},
                {"event": "begin", "request_key": "r1", "attempt_key": "r1:2", "kind": "sampling", "attempt": 2},
                {"event": "finish", "request_key": "r1", "attempt_key": "r1:2", "kind": "sampling", "attempt": 2, "status": "completed", "usage": {"input_tokens": 100, "cached_input_tokens": 20, "output_tokens": 10}, "duration_ms": 3}]
        (session / meter.LOG).write_text("\n".join(json.dumps(row) for row in rows), encoding="utf-8")
        principal = principal_accounting([session])
        assert principal["retries"] == 1 and principal["requests"] == 1 and principal["usage"]["input_tokens"] is None
        assert principal["known_usage"]["input_tokens"] == 100 and not principal["usage_complete"]
        partial = summarize_usage([{"attempt_key": "partial", "usage": {"input_tokens": 10, "output_tokens": 1}}])
        assert partial["usage"]["cached_input_tokens"] is None and partial["usage"]["input_tokens"] == 10
        db = directory / "memory.sqlite3"
        with sqlite3.connect(db) as connection:
            connection.executescript("CREATE TABLE observer_jobs(id,project_id,batch_id,state,attempts,reason); CREATE TABLE observer_attempts(id,job_id,project_id,state,dispatched_at_ms,finished_at_ms,input_tokens,cached_input_tokens,output_tokens,metadata); CREATE TABLE capture_batches(id,payload);")
            connection.execute("INSERT INTO observer_jobs VALUES('job','project','batch','completed',9,NULL)")
            connection.execute("INSERT INTO capture_batches VALUES('batch',?)", (json.dumps({"context": {"session_id": "session-a"}}),))
            for index in range(9):
                connection.execute("INSERT INTO observer_attempts VALUES(?,?,?,?,?,?,?,?,?,?)", (str(index), "job", "project", "completed", 1, 2, 10, 2, 3, "{}"))
        connection.close()
        observer = observer_accounting(db)
        assert observer["attempts"] == 9 and observer["usage"]["input_tokens"] == 90 and all(row["source_session"] == "session-a" for row in observer["rows"])
        with closing(sqlite3.connect(db)) as connection:
            connection.execute("UPDATE capture_batches SET payload='{}'")
            connection.commit()
        assert all(row["source_session"] == "session-a" for row in observer_accounting(db, {"job": "session-a"})["rows"])
        total = total_accounting(principal, observer)
        assert total["usage"]["input_tokens"] is None and total["known_usage"]["input_tokens"] == 190
        assert not total["usage_complete"] and total["embeddings"]["calls"] == 0
        rows.pop()
        (session / meter.LOG).write_text("\n".join(json.dumps(row) for row in rows), encoding="utf-8")
        missing = principal_accounting([session])
        assert missing["problems"] and missing["usage"]["input_tokens"] is None
        actual_log = directory / "identified.jsonl"
        begin = {"kind": "sampling", "request_id": "RAW_PRIVATE_REQUEST", "attempt_number": 1, "model": "native-model"}
        messages = [{"id": 1, "method": "tools/call", "params": {"name": "begin", "arguments": begin}},
                    {"id": 2, "method": "tools/call", "params": {"name": "finish", "arguments": dict(begin, status="completed", token_usage={"input_tokens": 9, "output_tokens": 2})}}]
        original = meter.Meter
        with patch("sys.stdin", io.TextIOWrapper(io.BytesIO("\n".join(json.dumps(row) for row in messages).encode()))), patch("sys.stdout", io.StringIO()):
            try:
                serve_meter(actual_log)
            finally:
                meter.Meter = original
        identified = [json.loads(line) for line in actual_log.read_text(encoding="utf-8").splitlines()]
        assert len(identified) == 2 and identified[0]["attempt_key"] == identified[1]["attempt_key"]
        assert "RAW_PRIVATE_REQUEST" not in actual_log.read_text(encoding="utf-8")
        corrected = frozen["sequences"][7]
        changes = []
        result = maintenance(corrected, [{"id": "a", "text": corrected["initial_value"]}], lambda *args, **kwargs: changes.append((args, kwargs)) or {})
        assert result["precondition_passed"] and changes[0][0] == ("update", "a")
        assert corrected["expected"]["value"] in changes[0][1]["input_data"]["text"]
        forgotten = frozen["sequences"][8]
        changes.clear()
        result = maintenance(forgotten, [{"id": "b", "text": forgotten["initial_value"]}], lambda *args, **kwargs: changes.append(args) or {})
        assert result["precondition_passed"] and changes == [("forget", "b")]
        assert not no_tools({"items": [{"type": "mcp_tool_call"}]})
        assert no_tools({"items": [{"type": "error", "message": "Native advisory"}, {"type": "agent_message"}]})
        assert not no_tools({"items": [{"type": "command_execution"}]})
        assert not no_tools({"items": [{"type": "unknown_execution"}]})
        package, home = directory / "package", directory / "home"
        binary_hash = sha256(b"binary").hexdigest()
        payload = package / "bin/runtime" / ("0.6.0-" + binary_hash[:16])
        payload.mkdir(parents=True)
        (payload / "cdx-mem.exe").write_bytes(b"binary")
        (payload / "relay.dll").write_bytes(b"relay")
        save(package / "bin/runtime.json", {"schema_version": 2, "version": "0.6.0", "sha256": binary_hash,
             "relay_file": "relay.dll", "relay_sha256": sha256(b"relay").hexdigest(), "relay_source_sha256": sha256(b"source").hexdigest()})
        save(package / ".codex-plugin/plugin.json", {"name": "cdx-mem", "version": "0.6.0"})
        for relative, data in ((".mcp.json", b"{}"), ("hooks/hooks.json", b"{}"), ("scripts/relay.cs", b"source"), ("bin/cdx-mem.cjs", b"bootstrap")):
            target = package / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        (home / "plugins/cache").mkdir(parents=True)
        (home / "AGENTS.md").write_bytes(b"")
        with patch.dict(os.environ, {"ProgramData": str(directory)}), patch("shutil.which", return_value="node.exe"):
            proof = preflight(home, directory / "workspace/project", package)
            assert not any("AGENTS.md" in blocker for blocker in proof["blockers"])
            assert next(row for row in proof["global_sources"] if row["path"].endswith("AGENTS.md"))["bytes"] == 0
            (home / "AGENTS.md").write_text("unreviewed instructions", encoding="utf-8")
            assert any("AGENTS.md" in blocker for blocker in preflight(home, directory / "workspace/project", package)["blockers"])
        inventory = package_inventory(package)[0]
        with staged_package(home, package, inventory) as (key, installed):
            assert installed.exists() and package_inventory(installed)[0] == inventory
        assert not (home / "plugins/cache" / key).exists()
        effective = {"model": "gpt-native", "model_provider": None, "model_reasoning_effort": "ultra", "profile": None, "private_key": "DO_NOT_PERSIST",
                     "features": None, "plugins": None, "mcp_servers": None, "hooks": None, "skills": None}
        responses = '\n'.join(json.dumps(value) for value in ({"id": 1, "result": {}}, {"id": 2, "result": {"config": effective}},
            {"id": 3, "result": {"defaultProviderId": "openai", "data": [{"id": "openai", "baseUrl": "https://fixture.invalid/v1", "settings": {"type": "openai"}}]}},
            {"id": 4, "result": {"requiresOpenaiAuth": True, "authToken": None, "authMethod": "chatgpt"}},
            {"id": 5, "result": {"data": [{"cwd": str(directory), "errors": [], "warnings": [], "hooks": []}]}}))
        (directory / "codex.exe").write_bytes(b"native-fixture-never-executed")
        process = Mock(pid=424242, stdin=io.StringIO(), stdout=io.StringIO(responses))
        process.wait.return_value = 0
        with patch("subprocess.Popen", return_value=process):
            native = native_config(directory / "codex.exe", home, directory)
        assert native["model"] == "gpt-native" and native["model_reasoning_effort"] == "ultra" and "DO_NOT_PERSIST" not in json.dumps(native)
        flags = invocation(directory / "codex.exe", "private-key", True, directory / "flags", directory, native)
        assert "--ignore-user-config" not in flags
        assert not any(value.startswith(("model=", "model_provider=", "model_reasoning_effort=")) for value in flags)
        base_flags = invocation(directory / "codex.exe", "private-key", False, directory / "base-flags", directory, native)
        for arguments, expected_plugins in ((flags, {"cdx-mem@private-key": {"enabled": True}}), (base_flags, {})):
            parsed = [tomllib.loads(arguments[index + 1]) for index, argument in enumerate(arguments) if argument == "-c"]
            assert next(value["plugins"] for value in parsed if "plugins" in value) == expected_plugins
            features = {key: value for config in parsed for key, value in config.get("features", {}).items()}
            assert all(features[name] is False for name in DISABLED_FEATURES)
            assert all(features[name] is True for name in ("hooks", "plugins", "skip_host_skill_discovery"))
        inherited = dict(native, enabled_plugins=["legacy@market"], enabled_mcp_servers=["unrelated"])
        inherited_flags = invocation(directory / "codex.exe", "private-key", True, directory / "inherited-flags", directory, inherited)
        parsed = [tomllib.loads(inherited_flags[index + 1]) for index, arg in enumerate(inherited_flags) if arg == "-c"]
        assert next(value["plugins"] for value in parsed if "plugins" in value) == {"legacy@market": {"enabled": False}, "cdx-mem@private-key": {"enabled": True}}
        assert next(value["mcp_servers"] for value in parsed if "mcp_servers" in value) == {"unrelated": {"enabled": False}}
        timeline_calls = []
        quote = {"event_id": "event", "quote": "visible quote"}

        def paged(*arguments):
            if arguments[0] == "timeline":
                timeline_calls.append(arguments)
                assert arguments[-2:] == ("--limit", "20")
                return {"memories": [{"id": "second" if "--cursor" in arguments else "first"}], "next_cursor": None if "--cursor" in arguments else "continue"}
            if arguments[0] == "get":
                return {"memory": {"id": arguments[1], "observer_evidence": [quote]}}
            assert arguments == ("capture", "events", "--limit", "100")
            return {"events": [{"id": "event", "event": {"payload": {"text": "visible quote"}}}]}

        assert len(automatic_memories(paged)["memories"]) == 2
        assert timeline_calls[1] == ("timeline", "--cursor", "continue", "--limit", "20")
        output, workspace = directory / "corrupt-output", directory / "corrupt-workspace"
        output.mkdir()
        workspace.mkdir()
        sequence = frozen["sequences"][0]
        trial = output / ("01-" + sequence["id"] + "-none")
        simulated = []

        def simulated_session(*arguments, **keywords):
            assert keywords == {"redact_diagnostics": True}
            phase = "a" if not simulated else "b"
            simulated.append(phase)
            if phase == "a":
                events = [dict(rows[0], model=native["model"]), dict(rows[1], status="completed", usage={"input_tokens": 100, "cached_input_tokens": 20, "output_tokens": 10})]
                (trial / phase / meter.LOG).write_text("\n".join(json.dumps(event) for event in events), encoding="utf-8")
            else:
                (trial / phase / meter.LOG).write_text('{"truncated":', encoding="utf-8")
            answer = json.dumps(sequence["expected"])
            return {"thread_id": phase, "duration_seconds": 0.01, "final": answer, "identity_header": {},
                    "items": [{"type": "agent_message", "text": answer}], "events": []}

        context = {"artifacts": output, "workspace": workspace, "binary": payload / "cdx-mem.exe", "cli": directory / "codex.exe",
                   "home": home, "key": "private", "inventory": inventory, "package": package, "installed": package,
                   "native": native, "runtime_sha256": binary_hash, "frozen_global_sources": []}
        reviewed = {"blockers": [], "global_sources": [], "ancestor_sources": [], "package_inventory": inventory}
        with patch.object(sys.modules[__name__], "preflight", return_value=reviewed), patch.object(sys.modules[__name__], "initialize_project", side_effect=lambda path: path.mkdir()), patch.object(e2e, "run_session", side_effect=simulated_session):
            consumed = run_chain({"index": 1, "sequence": sequence["id"], "arm": "none"}, sequence, context)
        assert consumed["status"] == "failed" and (trial / "result.json").exists()
        assert consumed["total"]["usage"]["input_tokens"] is None and consumed["total"]["known_usage"]["input_tokens"] == 100
        aggregate = compare([consumed], 36)
        assert aggregate["runtime_failures"] == 1 and aggregate["arms"]["none"]["expected_chains"] == 12
        simulated.clear()
        trial = output / ("02-" + sequence["id"] + "-none")

        def changed_sources(*args):
            return dict(reviewed, global_sources=[{"path": "new-source", "sha256": "changed"}]) if simulated else reviewed

        with patch.object(sys.modules[__name__], "preflight", side_effect=changed_sources), patch.object(sys.modules[__name__], "initialize_project", side_effect=lambda path: path.mkdir()), patch.object(e2e, "run_session", side_effect=simulated_session):
            blocked = run_chain({"index": 2, "sequence": sequence["id"], "arm": "none"}, sequence, context)
        assert simulated == ["a"] and blocked["status"] == "failed" and blocked["next_model_phase"] == "b"
        assert blocked["principal"]["known_usage"]["input_tokens"] == 100 and (trial / "result.json").exists()
    return {"passed": True, "sequences": 12, "chains": 36, "checks": ["balanced_orders", "B_has_no_answers", "independent_scoring", "opaque_request_attempt_IDs", "unknown_field_by_field", "all_observer_attempts_not_inspect_limit8", "missing_post_detected", "correction_and_forget", "tool_calls_invalidate_trial", "empty_global_AGENTS_metadata", "private_verified_staging_cleanup", "native_config_safe_fields_and_preservation", "all_native_overrides_parse_as_TOML", "native_memory_off_product_hooks_on", "timeline_short_page_cursor_continuation", "corrupt_consumed_chain_saved_and_aggregated", "source_vetting_blocks_changed_B_before_dispatch", "isolated_Python_MCP_startup"], "codex_processes_started": 0, "model_inferences_started": 0}


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--live", action="store_true")
    modes.add_argument("--preflight", action="store_true")
    modes.add_argument("--self-check", action="store_true")
    modes.add_argument("--self-check-isolated-meter", action="store_true")
    parser.add_argument("--package", type=Path, default=PACKAGE)
    parser.add_argument("--fixtures", type=Path, default=FIXTURE)
    parser.add_argument("--artifacts", type=Path)
    parser.add_argument("--codex", type=Path)
    parser.add_argument("--isolation-proof", type=Path)
    parser.add_argument("--codex-home", type=Path, default=Path(os.environ.get("CODEX_HOME") or Path(os.environ.get("USERPROFILE", Path.home())) / ".codex"))
    args = parser.parse_args()
    if args.self_check_isolated_meter:
        result = isolated_meter_self_check()
        if args.artifacts:
            save(args.artifacts / "isolated-meter-self-check.json", result)
        print(json.dumps(result, ensure_ascii=False))
        return
    if args.self_check:
        print(json.dumps(self_check(), ensure_ascii=False))
        return
    frozen = manifest(args.fixtures.resolve())
    frozen_hash = digest(args.fixtures)
    steps = schedule(frozen["sequences"])
    workspace_probe = Path(tempfile.gettempdir()) / "cdx-mem-evaluation-owned" / "project"
    proof = preflight(args.codex_home, workspace_probe, args.package.resolve())
    harness_hash, meter_hash = digest(Path(__file__)), digest(Path(meter.__file__))
    plan = {"schema_version": 1, "fixture_sha256": frozen_hash, "harness_sha256": harness_hash,
            "request_meter_sha256": meter_hash, "steps": steps, "preflight": proof,
            "arms": {"none": "A/B without memory plugin", "empty": "A without memory; B starts empty with plugin", "built": "A captured/extracted automatically; fresh B after maintenance and worker restart"},
            "native_model_and_provider": "inherit_native_user_config_and_environment_without_provider_overrides", "real_inferences_require_live": True}
    if args.live:
        require(args.artifacts is not None, "--live requires a reviewable --artifacts directory")
        require(args.isolation_proof is not None, "--live requires the exact native loopback --isolation-proof")
        isolation = json.loads(args.isolation_proof.read_text(encoding="utf-8"))
        validate_provider_proof(isolation)
        require(isolation.get("harness_sha256") == harness_hash and isolation.get("request_meter_sha256") == meter_hash
                and isolation.get("package_inventory") == proof["package_inventory"], "Isolation proof differs from the frozen harness/package")
        plan["native_isolation_proof"] = {"path": str(args.isolation_proof.resolve()), "sha256": digest(args.isolation_proof),
                                          "scope": "native_exec_with_synthetic_HOME_loopback_provider_and_canaries_not_real_model_quality"}
        require(not (args.artifacts / "result.json").exists(), "Refusing to overwrite a prior evaluation")
        if (args.artifacts / "plan.json").exists():
            old = json.loads((args.artifacts / "plan.json").read_text(encoding="utf-8"))
            require(old["fixture_sha256"] == frozen_hash and old["preflight"]["package_inventory"] == proof["package_inventory"], "Reviewed fixture/package changed since preflight")
            require(old.get("harness_sha256") == harness_hash and old.get("request_meter_sha256") == meter_hash, "Reviewed harness changed since preflight")
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=True)
        save(args.artifacts / "plan.json", plan)
        save(args.artifacts / "preflight.json", proof)
    if not args.live:
        print(json.dumps(proof if args.preflight else plan, ensure_ascii=False, indent=2))
        return
    require(not proof["blockers"], "Preflight blocked; read preflight.json before requesting inference")
    evaluation_started = time.monotonic()
    cli = args.codex.resolve() if args.codex else e2e.codex_path()
    inventory, metadata, binary = package_inventory(args.package.resolve())
    node = subprocess.run([shutil.which("node.exe") or shutil.which("node"), "--version"], capture_output=True, text=True, check=True).stdout.strip()
    require(int(node.lstrip("v").split(".")[0]) >= 22, "Node 22+ is required")
    plan["codex_version"] = subprocess.run([str(cli), "--version"], capture_output=True, text=True, check=True).stdout.strip()
    plan["codex_sha256"] = digest(Path(cli))
    require(isolation["codex_sha256"] == plan["codex_sha256"], "Isolation proof used another native executable")
    plan["runtime_sha256"] = metadata["sha256"]
    plan["node_version"] = node
    workspace = Path(tempfile.mkdtemp(prefix="cdx-mem-evaluation-"))
    plan["workspace_root"] = str(workspace)
    bootstrap_overrides = ["-c", "features.plugins=false", "-c", "features.remote_plugin=false", "-c", "features.apps=false"]
    preparation_env = {key: value for key, value in os.environ.items() if not key.upper().startswith("CDX_MEM_")}
    preparation_env.update(CODEX_HOME=str(args.codex_home.resolve()), CDX_MEM_DB=str(workspace / "identity-preparation.sqlite3"), CDX_MEM_OBSERVER="0")
    identity_reference = {}
    plan["native_configuration"] = native_config(cli, args.codex_home.resolve(), workspace, bootstrap_overrides, reference=identity_reference, environment=preparation_env)
    require(plan["native_configuration"]["effective_provider"] == "openai", "C17 observer supports only the verified native OpenAI provider")
    plan["native_configuration"]["bootstrap_overrides"] = bootstrap_overrides
    plan["native_configuration"]["scope"] = "native_model_provider_effort_resolution; plugin_discovery_disabled_only_for_this_read"
    save(args.artifacts / "plan.json", plan)
    reports = []
    try:
        with staged_package(args.codex_home.resolve(), args.package.resolve(), inventory) as (key, installed):
            plan["provider_identity_preparation"] = {}
            for plugin in (False, True):
                name = "private" if plugin else "baseline"
                args_for_read = invocation(cli, key, plugin, args.artifacts / ("identity-" + name), workspace, plan["native_configuration"])
                overrides = [item for index, arg in enumerate(args_for_read) if arg == "-c" for item in ("-c", args_for_read[index + 1])]
                observed = native_config(cli, args.codex_home.resolve(), workspace, overrides, reference=identity_reference, environment=preparation_env)
                plan["provider_identity_preparation"][name] = observed
                save(args.artifacts / "plan.json", plan)
                require(observed.get("provider_identity_comparison", {}).get("verified") is True, "Native provider identity changed under isolation")
                validate_isolation_state(observed, key, plugin, installed)
            identity_reference.clear()
            plan["shared_setup_elapsed_seconds"] = round(time.monotonic() - evaluation_started, 3)
            save(args.artifacts / "plan.json", plan)
            context = {"artifacts": args.artifacts.resolve(), "workspace": workspace, "binary": binary.resolve(), "cli": cli,
                       "home": args.codex_home.resolve(), "key": key, "inventory": inventory, "package": args.package.resolve(),
                       "installed": installed, "native": plan["native_configuration"], "runtime_sha256": metadata["sha256"],
                       "frozen_global_sources": plan["preflight"]["global_sources"]}
            for step in steps:
                require(digest(args.fixtures) == frozen_hash, "Frozen evaluation fixture changed")
                require(digest(Path(__file__)) == harness_hash and digest(Path(meter.__file__)) == meter_hash, "Frozen evaluation instrumentation changed")
                require(digest(Path(cli)) == plan["codex_sha256"], "Codex executable changed during evaluation")
                row = next(row for row in frozen["sequences"] if row["id"] == step["sequence"])
                report = run_chain(step, row, context)
                reports.append(report)
                save(args.artifacts / "result.json", compare(reports, len(steps)))
                if report["status"] != "completed":
                    break
    finally:
        result = compare(reports, len(steps))
        result.update(runtime_sha256=metadata["sha256"], fixture_sha256=frozen_hash, workspace_root=str(workspace),
                      authentication_files_read_or_copied=False, native_profile_changed=False,
                      shared_setup_elapsed_seconds=plan.get("shared_setup_elapsed_seconds"),
                      evaluation_elapsed_seconds=round(time.monotonic() - evaluation_started, 3))
        save(args.artifacts / "result.json", result)
    print(json.dumps(result, ensure_ascii=False, indent=2))
    require(result["execution_complete"] and result["runtime_failures"] == 0, "Evaluation stopped; retain failures and inspect artifacts")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--meter-serve":
        serve_meter(Path(sys.argv[2]))
    else:
        main()
