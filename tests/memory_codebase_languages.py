"""Real CLI/MCP source indexing for Odoo and desktop apps, without project execution."""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, McpClient, decode_result, initialize_project, require

ODOO = {
    "custom_addons/shop/models/utils.py": "def prepare_order():\n    return 'BODY_ONLY_PYTHON'\n",
    "custom_addons/shop/models/order.py": (
        "from .utils import prepare_order as prepare\nfrom odoo import models, fields\n"
        "class ShopOrder(models.Model):\n    _name = 'shop.order'\n    _inherit = 'mail.thread'\n"
        "    partner_id = fields.Many2one('res.partner')\n"
        "    def confirm_order(self, token='DEFAULT_ONLY_PYTHON'):\n        prepare()\n"),
    "custom_addons/shop/views/base.xml": "<odoo><record id='base_form' model='ir.ui.view'/></odoo>\n",
    "custom_addons/shop/views/order.xml": (
        "<odoo>\n<record id='order_form' model='ir.ui.view'>\n"
        "<field name='model'>shop.order</field><field name='inherit_id' ref='shop.base_form'/>\n"
        "<field name='arch' type='xml'><form><button name='confirm_order' type='object'/></form></field>\n"
        "</record>\n<template id='receipt'><t t-call='web.layout'/></template>\n</odoo>\n"),
    "custom_addons/root.py": "def addon_entry():\n    pass\n",
    "custom_addons/shop/static/excluded.js": "function excluded_static() {}\n",
    "custom_addons/shop/.env.py": "def excluded_sensitive() {}\n",
    "odoo-src/core.py": "def excluded_odoo_core():\n    pass\n",
    "README.md": "Unindexed documentation.\n",
}
DESKTOP = {
    "package.json": '{"scripts":{"desktopStart":"PACKAGE_VALUE_ONLY"},"engines":{"node":"NODE_VALUE_ONLY"}}\n',
    "src/settings.json": '{\n  "desktopSettings": {\n    "themeMode": "JSON_VALUE_ONLY",\n    "windows": [{"jsonWindowLabel":"WINDOW_VALUE_ONLY", "width":1280}]\n  }\n}\n',
    "secrets.json": '{"excludedJsonCredential":"CREDENTIAL_VALUE_ONLY"}\n',
    "scripts/start.ps1": "param([string]$ConfigPath = 'PS_DEFAULT_ONLY')\nfunction Start-Desktop { $payload = 'PS_BODY_ONLY'; return $ConfigPath }\n",
    "modules/Desktop.psm1": "function Get-DesktopState { return 'PSM_VALUE_ONLY' }\nExport-ModuleMember -Function Get-DesktopState\n",
    "modules/Desktop.psd1": "@{ RootModule = 'Desktop.psm1'; FunctionsToExport = @('Get-DesktopState'); PrivateData = @{ ManifestLabel = 'PSD_VALUE_ONLY' } }\n",
    "docs/runtime.md": "# Runtime Guide\nMD_PROSE_ONLY\n\n## Install Tools\nMD_BODY_ONLY\n\n```ps1\n### MD_FAKE_HEADING\n'MD_CODE_ONLY'\n```\n",
    "src/DesktopWindow.java": 'package example.desktop;\npublic class DesktopWindow { private String title = "JAVA_VALUE_ONLY"; public void openJavaWindow() {} }\n',
    "src/DesktopWindow.cs": 'namespace Desktop;\npublic class DesktopWindow { public string Title { get; set; } = "CS_VALUE_ONLY"; public void OpenCSharpWindow() {} }\n',
    "app/Desktop.csproj": "<Project Sdk='Microsoft.NET.Sdk'><PropertyGroup><TargetFramework>net10.0</TargetFramework><Label>CSPROJ_VALUE_ONLY</Label></PropertyGroup><ItemGroup><PackageReference Include='System.Text.Json' Version='10.0.0'/></ItemGroup></Project>\n",
    "Directory.Build.props": "<Project><PropertyGroup><BuildProfile>PROPS_VALUE_ONLY</BuildProfile></PropertyGroup></Project>\n",
    "Directory.Build.targets": "<Project><Target Name='PrepareDesktopAssets'><Message Text='TARGETS_VALUE_ONLY'/></Target></Project>\n",
    "Desktop.slnx": "<Solution><Project Path='app/Desktop.csproj'/></Solution>\n",
    "electron/main.cts": "export function startDesktop() { return true; }\n",
    "src/data.ts": "export function loadData() { return 'BODY_ONLY_TYPESCRIPT'; }\n",
    "src/config.ts": "export default function readConfig() { return {}; }\n",
    "src/main.ts": (
        "import { loadData as fetchData } from './data.js';\nimport read from './config';\n"
        "export interface WindowOptions { title: string; }\nexport type Theme = string;\n"
        "export enum WindowState { Open, Closed }\nexport function openWindow() { fetchData(); read(); }\n"
        "export class WindowManager { close() { return true; } }\n"),
    "src/preload.mjs": "export function bridgeReady() { return true; }\n",
    "src/renderer.js": "import { bridgeReady } from './preload.mjs';\nexport const bootRenderer = () => bridgeReady();\n",
    "src/panel.tsx": "export const Panel = () => <main>Hello</main>;\n",
    "src/widget.jsx": "export function Widget() { return <div/>; }\n",
    "src/index.html": (
        "<html><head><link rel='stylesheet' href='./app.css'></head><body>\n"
        "<main id='window_root' class='window_panel'>CONTENT_ONLY_HTML</main>\n"
        "<script>function inlineLaunch() { return 'BODY_ONLY_INLINE'; }</script>\n"
        "<script type='application/json'>{\"arbitrary\":\"DATA_ONLY_JSON\"}</script></body></html>\n"),
    "src/app.css": ".window_panel { color: red; --window_accent: blue; }\n#window_root { opacity: 1; }\n@keyframes windowAppear { from { opacity: 0; } to { opacity: 1; } }\n",
    "src/packed.min.js": "function excluded_minified() {}\n",
    "dist/excluded.ts": "export function excluded_desktop_core() {}\n",
    "other/excluded.py": "def excluded_other_language():\n    pass\n",
    "other/excluded.jsonc": '{"excludedJsonComment":true}\n',
}


def verify(binary, base):
    env = safe_mock_environment(base, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    db, checks = base / "memory.sqlite3", []

    def write(project, name, content):
        path = project / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def cli(project, *args, success=True):
        result = subprocess.run([str(binary), "--db", str(db), "--project", str(project), *args],
                                env=env, cwd=base, capture_output=True, text=True, encoding="utf-8", timeout=60)
        if not success:
            require(result.returncode != 0, "Invalid configuration succeeded")
            return result
        require(result.returncode == 0, result.stderr)
        return json.loads(result.stdout)

    projects = {}
    for name, files in [("odoo", ODOO), ("desktop", DESKTOP)]:
        project = base / name
        initialize_project(project)
        for path, source in files.items():
            write(project, path, source)
        policy = json.loads((ROOT / f"docs/reference/codebase.{name}.config.example.json").read_text(encoding="utf-8"))
        write(project, ".codex/memory.json", json.dumps(policy))
        for arguments in [("add", "--all"), ("commit", "--quiet", "-m", "source fixtures")]:
            subprocess.run(["git", "-C", str(project), "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                            "-c", "commit.gpgsign=false", "-c", "core.hooksPath=" + str(base / "no-hooks"), *arguments],
                           env=env, capture_output=True, text=True, encoding="utf-8", check=True)
        indexed = cli(project, "code", "index")
        require(indexed["state"] == "ready" and indexed["symbols"] > 0, f"{name}: no structural index")
        unchanged = cli(project, "code", "index")
        require(unchanged["read_files"] == unchanged["analyzed_files"] == 0, f"{name}: unchanged sources were parsed again: {unchanged}")
        projects[name] = project
        checks.append(f"{name}_index_and_reuse")
    odoo, desktop = projects["odoo"], projects["desktop"]
    with closing(sqlite3.connect(db)) as connection:
        paths = [row[0] for row in connection.execute("SELECT path FROM codebase_files")]
        require(all(not path.startswith("odoo-src/") for path in paths), "odoo-src entered the index")
        require("custom_addons/root.py" in paths, "Glob ** failed for a direct child")
        require("src/packed.min.js" not in paths, "Exclusion lost to inclusion")
        require("custom_addons/shop/.env.py" not in paths, "Sensitive source bypassed protections")
        require("secrets.json" not in paths and "other/excluded.jsonc" not in paths, "Sensitive or unsupported JSON entered the index")
        odoo_paths = [path for path in paths if path.startswith("custom_addons/")]
        require(len(odoo_paths) == 5 and all(path.endswith((".py", ".xml")) for path in odoo_paths), "Odoo filter admits other files")
        persisted = str(connection.execute("SELECT name,qualified_name,signature FROM codebase_symbols").fetchall())
        persisted += str(connection.execute("SELECT facts FROM codebase_file_cache").fetchall())
        for marker in ["BODY_ONLY_PYTHON", "DEFAULT_ONLY_PYTHON", "BODY_ONLY_TYPESCRIPT", "CONTENT_ONLY_HTML", "BODY_ONLY_INLINE", "DATA_ONLY_JSON", "JSON_VALUE_ONLY", "WINDOW_VALUE_ONLY", "PACKAGE_VALUE_ONLY", "NODE_VALUE_ONLY", "CREDENTIAL_VALUE_ONLY", "PS_DEFAULT_ONLY", "PS_BODY_ONLY", "PSM_VALUE_ONLY", "PSD_VALUE_ONLY", "MD_PROSE_ONLY", "MD_BODY_ONLY", "MD_CODE_ONLY", "MD_FAKE_HEADING", "JAVA_VALUE_ONLY", "CS_VALUE_ONLY", "CSPROJ_VALUE_ONLY", "PROPS_VALUE_ONLY", "TARGETS_VALUE_ONLY"]:
            require(marker not in persisted, f"Persisted source body/literal: {marker}")
    checks += ["precise_odoo_filter", "desktop_globs_exclusion_precedence", "sensitive_path_protection", "literal_privacy"]
    queries = [
        (odoo, "confirm_order", "custom_addons/shop/models/order.py"),
        (odoo, "shop.order", "custom_addons/shop/models/order.py"),
        (odoo, "shop.order_form", "custom_addons/shop/views/order.xml"),
        (odoo, "receipt", "custom_addons/shop/views/order.xml"),
        (desktop, "WindowOptions", "src/main.ts"), (desktop, "Theme", "src/main.ts"),
        (desktop, "WindowState", "src/main.ts"), (desktop, "WindowManager", "src/main.ts"),
        (desktop, "startDesktop", "electron/main.cts"),
        (desktop, "bootRenderer", "src/renderer.js"), (desktop, "Panel", "src/panel.tsx"),
        (desktop, "Widget", "src/widget.jsx"), (desktop, "window_root", "src/index.html"),
        (desktop, "inlineLaunch", "src/index.html"), (desktop, "window_panel", "src/app.css"),
        (desktop, "windowAppear", "src/app.css"),
        (desktop, "desktopStart", "package.json"), (desktop, "themeMode", "src/settings.json"),
        (desktop, "src/settings.json#/desktopSettings/windows/0/jsonWindowLabel", "src/settings.json"),
        (desktop, "Start-Desktop", "scripts/start.ps1"), (desktop, "Get-DesktopState", "modules/Desktop.psm1"),
        (desktop, "ManifestLabel", "modules/Desktop.psd1"), (desktop, "Runtime Guide", "docs/runtime.md"),
        (desktop, "openJavaWindow", "src/DesktopWindow.java"), (desktop, "OpenCSharpWindow", "src/DesktopWindow.cs"),
        (desktop, "TargetFramework", "app/Desktop.csproj"), (desktop, "BuildProfile", "Directory.Build.props"),
        (desktop, "PrepareDesktopAssets", "Directory.Build.targets"), (desktop, "Solution", "Desktop.slnx"),
    ]
    with McpClient(binary, db, odoo, require_host_scope=True, env=env) as client:
        def metadata(project):
            return {"threadId": "languages", "codex/sandbox-state": {"sandboxCwd": project.resolve().as_uri()}}

        def mcp(project, arguments):
            return decode_result(client.call_result("memory_code", arguments, metadata=metadata(project)))

        for project, query, path in queries:
            result = mcp(project, {"action": "context", "query": query})
            require(result == cli(project, "code", "context", query) and result["analyzed_files"] == 0, "CLI/MCP differ or query parsed files")
            require(path in [row["path"] for row in result["results"]], f"Missing {path} for {query}: {result}")
            require(any(row.get("start_line") and row.get("end_line") for row in result["results"]), "No symbol ranges")
        checks.append("all_languages_cli_mcp_context_ranges")
        for project, file, symbol, collection, source in [
            (odoo, "custom_addons/shop/models/utils.py", "prepare_order", "callers", "custom_addons/shop/models/order.py"),
            (odoo, "custom_addons/shop/models/order.py", "shop.order", "name_references", "custom_addons/shop/views/order.xml"),
            (odoo, "custom_addons/shop/views/base.xml", "base_form", "name_references", "custom_addons/shop/views/order.xml"),
            (desktop, "src/data.ts", "loadData", "callers", "src/main.ts"),
            (desktop, "src/config.ts", "readConfig", "callers", "src/main.ts"),
            (desktop, "src/preload.mjs", "bridgeReady", "callers", "src/renderer.js"),
            (desktop, "src/app.css", "window_panel", "name_references", "src/index.html"),
        ]:
            result = mcp(project, {"action": "impact", "file": file, "symbol": symbol})
            require(result == cli(project, "code", "impact", file, "--symbol", symbol), "CLI/MCP impact differs")
            key = "path" if collection == "callers" else "source_path"
            require(any(row[key] == source for row in result[collection]), f"Missing {collection} for {file}/{symbol}: {result}")
        checks.append("static_imports_odoo_xml_stylesheet_impact")
        for project in [odoo, desktop]:
            for query in ["excluded_odoo_core", "excluded_static", "excluded_minified", "excluded_sensitive", "excluded_other_language"]:
                result = mcp(project, {"action": "context", "query": query})
                require(not result["results"], f"Excluded or other-project source leaked: {project.name}/{query}: {result}")
            # Exclusion queries can also find the indexed policy JSON.
            for query in ["excludedJsonCredential", "excludedJsonComment"]:
                result = mcp(project, {"action": "context", "query": query})
                require(all(row["path"] not in {"secrets.json", "other/excluded.jsonc"} for row in result["results"]), "Excluded JSON source leaked")
        checks.append("host_project_filter_isolation")
        write(odoo, "custom_addons/shop/models/utils.py", "def prepare_order():\n    return 'CHANGED_BODY_ONLY'\n\ndef validate_order():\n    return True\n")
        changed = cli(odoo, "code", "index")
        require(changed["read_files"] == changed["analyzed_files"] == 1, f"Edit reparsed unrelated sources: {changed}")
        require(mcp(odoo, {"action": "context", "query": "validate_order"})["results"], "Live MCP missed Python edit")
        write(desktop, "src/app.css", DESKTOP["src/app.css"] + ".updated_panel { color: blue; }\n")
        require(cli(desktop, "code", "index")["analyzed_files"] == 1, "CSS edit reparsed unrelated files")
        require(mcp(desktop, {"action": "context", "query": "updated_panel"})["results"], "Incremental CSS symbol missing")
        checks.append("incremental_python_css")
        write(desktop, "src/settings.json", '{"desktopSettings":{"accentColor":"CHANGED_JSON_VALUE_ONLY"}}\n')
        require(cli(desktop, "code", "index")["analyzed_files"] == 1, "JSON edit reparsed unrelated sources")
        require(mcp(desktop, {"action": "context", "query": "accentColor"})["results"], "Incremental JSON key missing")
        require(not mcp(desktop, {"action": "context", "query": "themeMode"})["results"], "Deleted JSON key survived publication")
        checks.append("incremental_json_structure")
        write(odoo, ".codex/memory.json", json.dumps({"codebase": {"include_paths": ["custom_addons/**/*.xml"]}}))
        require(mcp(odoo, {"action": "status"})["state"] == "stale", "Changed filter left snapshot ready")
        require(not mcp(odoo, {"action": "context", "query": "confirm_order"})["results"], "Changed filter delivered old Python")
        cli(odoo, "code", "index")
        require(not mcp(odoo, {"action": "context", "query": "confirm_order"})["results"], "Excluded Python survived publication")
        checks.append("live_filter_invalidation_cleanup")
        for policy in [{"include_paths": ["../outside/**"]}, {"include_paths": ["[invalid"]}, {"exclude_paths": "src/**"}]:
            write(odoo, ".codex/memory.json", json.dumps({"codebase": policy}))
            require(client.call_result("memory_code", {"action": "status"}, metadata=metadata(odoo)).get("isError"), "Invalid MCP policy accepted")
            cli(odoo, "code", "status", success=False)
        checks.append("invalid_filter_rejection_cli_mcp")
    with closing(sqlite3.connect(db)) as connection:
        empty = json.dumps({"symbols": [], "modules": [], "imports": [], "references": [], "diagnostic": None})
        connection.execute("UPDATE codebase_file_cache SET version=2,facts=? WHERE path='src/settings.json'", (empty,))
        connection.execute("DELETE FROM codebase_symbols WHERE path='src/settings.json'")
        connection.commit()
    require(cli(desktop, "code", "index")["analyzed_files"] == 1, "Path-only JSON cache was not reparsed")
    require(cli(desktop, "code", "context", "accentColor")["results"], "Path-only cache upgrade lost JSON structure")
    checks.append("json_path_only_cache_upgrade")
    with closing(sqlite3.connect(db)) as connection:
        connection.execute("UPDATE codebase_file_cache SET version=1 WHERE path LIKE 'src/%'")
        connection.execute("UPDATE codebase_graph_state SET version=2")
        connection.commit()
    upgrade = cli(desktop, "code", "index")
    require(upgrade["analyzed_files"] == 12, f"Older src cache was reused: {upgrade}")
    require(cli(desktop, "code", "context", "WindowManager")["results"], "Upgrade lost symbols")
    checks.append("legacy_fact_cache_reparse")
    return {"passed": True, "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "checks": checks, "context_queries": len(queries), "model_calls": 0}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="cdx-mem-languages-") as temporary:
        base = Path(temporary).resolve()
        require(base.parent == Path(tempfile.gettempdir()).resolve(), "Unexpected fixture cleanup scope")
        report = verify(args.binary.resolve(strict=True), base)
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=True)
        (args.artifacts / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
