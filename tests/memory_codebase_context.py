"""Phase 3 task context through real CLI and host-scoped MCP, without models."""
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
from memory_protocol import (DEFAULT_BINARY, McpClient, decode_result,
                             initialize_project, memory_record, require)


SPANISH = "¿Dónde se priorizan los pendientes al abrir un chat?"
BRANCH_QUERY = "organizar franjas nocturnas"
SOURCES = {
    "src/queue.rs": 'pub fn latest_pending() -> usize { let _body = "BODY_ONLY_MARKER"; 7 }\n',
    "src/entry.rs": "pub fn open_chat() { crate::queue::latest_pending(); }\n",
    "src/token_names.rs": "pub fn CamelCaseDispatcher() {}\npub fn snake_case_dispatcher() {}\n",
    "src/packet_router.rs": "pub fn dispatch_packet() {}\n",
    "src/a_rank.rs": "pub fn resolve_window_boundary() {}\n",
    "src/z_rank.rs": "pub fn resolve_window_boundary() {}\n",
    "src/reassigned.rs": "pub fn choose_new_mode() {}\n",
    "src/shared.rs": "pub fn common_convention() {}\n",
    "docs/design_notes.md": "Document fixture. Its contents are not code search terms.\n",
}
for number in range(20):
    SOURCES[f"src/page_{number:02}.rs"] = f"pub fn bounded_route_hint_{number:02}() {{}}\n"
SOURCES["src/lib.rs"] = "".join(
    f"pub mod {Path(path).stem};\n" for path in SOURCES if path.startswith("src/"))


def verify(binary, base):
    env = safe_mock_environment(base, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    db, project, foreign = base / "memory.sqlite3", base / "project", base / "foreign"
    commands, checks, examples = [], [], {}
    save_counter = 0

    def git(directory, *arguments):
        result = subprocess.run(
            ["git", "-C", str(directory), "-c", "user.name=Fixture",
             "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false",
             "-c", "core.hooksPath=" + str(base / "no-hooks"), *arguments],
            env=env, capture_output=True, text=True, encoding="utf-8", timeout=30)
        require(result.returncode == 0, result.stderr)
        return result.stdout.strip()

    def cli(directory, *arguments, data=None, success=True):
        result = subprocess.run(
            [str(binary), "--db", str(db), "--project", str(directory), *arguments],
            input=json.dumps(data) if data is not None else None, env=env,
            capture_output=True, text=True, encoding="utf-8", timeout=60)
        commands.append({"arguments": list(arguments), "exit_code": result.returncode})
        if success:
            require(result.returncode == 0, result.stderr)
            return json.loads(result.stdout)
        require(result.returncode != 0, "Invalid CLI code query succeeded")
        return result

    def paths(result):
        return [row["path"] for row in result["results"]]

    def refs(result):
        return {reference["id"] for row in result["results"]
                for reference in row["memory_refs"]}

    def checked(result):
        require(result["analyzed_files"] == 0, "Context query parsed source files")
        require(len(json.dumps(result).encode("utf-8")) <= 64 * 1024, "Context output exceeded 64 KiB")
        require(len(paths(result)) == len(set(paths(result))), "Context repeated a route")
        require("BODY_ONLY_MARKER" not in json.dumps(result), "Context disclosed a function body")
        for row in result["results"]:
            require(isinstance(row.get("reason"), str) and row["reason"], "A route has no explanation")
            require(isinstance(row.get("memory_refs"), list), "Memory references are not explicit")
            require(not Path(row["path"]).is_absolute() and ".." not in row["path"].split("/"),
                    "Context returned an external route")
            if row["path"].endswith(".rs") and row.get("name") is not None:
                require(1 <= row["start_line"] <= row["end_line"], "Symbol lines are invalid")
            for reference in row["memory_refs"]:
                require(isinstance(reference.get("id"), str) and reference.get("revision", 0) >= 1,
                        "Memory explanation lacks its current identity and revision")
        return result

    for directory in (project, foreign):
        initialize_project(directory)
        git(directory, "symbolic-ref", "HEAD", "refs/heads/main")
    for relative, source in SOURCES.items():
        target = project / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(source, encoding="utf-8")
    (foreign / "src").mkdir()
    (foreign / "src/lib.rs").write_text("pub mod foreign;\n", encoding="utf-8")
    (foreign / "src/foreign.rs").write_text("pub fn foreign_only() {}\n", encoding="utf-8")
    for directory in (project, foreign):
        config = directory / ".codex/memory.json"
        config.parent.mkdir()
        config.write_text(json.dumps({"observer": {"enabled": False}}), encoding="utf-8")
        git(directory, "add", "--all")
        git(directory, "commit", "-m", "phase3 fixture")
        require(cli(directory, "code", "index")["state"] == "ready", "Code index was not published")
    git(project, "branch", "feature/context")

    def count_memories():
        with closing(sqlite3.connect(db)) as connection:
            return connection.execute("SELECT COUNT(*) FROM memories").fetchone()[0]

    with McpClient(binary, db, project, require_host_scope=True, env=env) as client:
        def metadata(directory=project):
            return {"threadId": "phase3-checkpoint-session",
                    "codex/sandbox-state": {"sandboxCwd": directory.resolve().as_uri()}}

        def call(name, arguments=None, directory=project):
            return decode_result(client.call_result(name, arguments, metadata=metadata(directory)))

        def query(text, limit=None, directory=project):
            arguments = {"action": "context", "query": text}
            cli_arguments = ["code", "context", text]
            if limit is not None:
                arguments["limit"] = limit
                cli_arguments += ["--limit", str(limit)]
            native = checked(cli(directory, *cli_arguments))
            mcp = checked(call("memory_code", arguments, directory))
            require(native["state"] == mcp["state"] and paths(native) == paths(mcp),
                    "CLI and MCP returned different ordered routes")
            require(native["results"] == mcp["results"], "CLI and MCP explanations differ")
            return mcp

        def save(title, text, files, *, kind="decision", scope=None, directory=project):
            nonlocal save_counter
            save_counter += 1
            request = {"kind": kind, "title": title, "text": text, "files": files,
                       "source": {"event_id": f"phase3-save-{save_counter}",
                                  "evidence": "$memory-checkpoint: explicit fixture decision."}}
            if scope is not None:
                request["scope"] = scope
            return memory_record(call("memory_save", request, directory))

        tools = client.request("tools/list")["tools"]
        public = [tool for tool in tools if "_meta" not in tool]
        internal = [tool for tool in tools if "_meta" in tool]
        require(len(public) == 10 and len(internal) == 2, "MCP catalog must expose 10 public tools and 2 internal receivers")
        require({tool["name"] for tool in internal} == {"capture_event", "hook_event"}, "Internal receiver set changed")
        require(all(tool["_meta"]["ui"]["visibility"] == ["app"] for tool in internal), "Internal receivers became public")
        code_tool = next(tool for tool in public if tool["name"] == "memory_code")
        require(code_tool.get("annotations", {}).get("readOnlyHint") is True, "memory_code is not declared read-only")
        require(call("memory_code", {"action": "status"}) == cli(project, "code", "status"),
                "CLI and MCP status differ")
        checks += ["catalog_ten_public_two_internal", "read_only_tool", "status_parity"]

        before = count_memories()
        exact = query("latest_pending")
        require(paths(exact)[0] == "src/queue.rs" and exact["results"][0]["reason"] == "exact_match", "Exact symbol lost priority")
        direct = next((row for row in exact["results"] if row["path"] == "src/entry.rs"), None)
        require(direct is not None and direct["reason"] == "direct_reference" and direct.get("via"),
                "Direct reference expansion or its explanation is missing")
        require(paths(query("src/queue.rs"))[0] == "src/queue.rs", "Exact route was not selected first")
        require(paths(query("docs/design_notes.md")) == ["docs/design_notes.md"], "A file without symbols lost its route")
        require(paths(query("camel case dispatcher"))[0] == "src/token_names.rs", "CamelCase identifier was not split")
        require(paths(query("snake case dispatcher"))[0] == "src/token_names.rs", "snake_case identifier was not split")
        require(paths(query("packet router"))[0] == "src/packet_router.rs", "Task terms did not match a route")
        repeated = query("case dispatcher")
        require(paths(repeated).count("src/token_names.rs") == 1, "Two matching symbols repeated a route")
        require(query("receta culinaria tortitas azafrán")["results"] == [], "Unrelated task received code filler")
        require(query("BODY_ONLY_MARKER")["results"] == [], "Source body was used as code metadata")
        default_limit = query("bounded route hint")
        maximum = query("bounded route hint", 15)
        require(len(paths(default_limit)) == 10 and len(paths(maximum)) == 15,
                "Context does not use default 10 and maximum 15 routes")
        require(default_limit["truncated"] and maximum["truncated"], "Omitted strong routes lack truncated")
        require(all(path.startswith("src/page_") for path in paths(maximum)), "Weak routes filled the result limit")
        require(count_memories() == before, "Reading context saved inferred facts")
        examples.update(exact=exact, limit_default=default_limit, limit_maximum=maximum)
        checks += ["exact_priority", "exact_path", "file_without_symbols", "identifier_words", "task_path_terms",
                   "unique_routes", "direct_expansion", "negative_abstention", "no_body_search", "default_and_maximum",
                   "bounded_output", "no_inferred_memories", "cli_mcp_context_parity"]

        baseline = query(SPANISH)
        require(baseline["results"] == [], "Spanish query without supporting evidence did not abstain")
        checkpoint = save("Prioridad de pendientes al abrir un chat",
                          "Decidimos que al abrir un chat se priorizan los pendientes de inicio.", ["src/queue.rs"])
        linked = query(SPANISH)
        require(paths(linked)[0] == "src/queue.rs" and checkpoint["id"] in refs(linked),
                "The checkpoint did not link Spanish task vocabulary to its file")
        current_ref = next(reference for row in linked["results"] for reference in row["memory_refs"]
                           if reference["id"] == checkpoint["id"])
        require(current_ref["revision"] == checkpoint["revision"], "Checkpoint revision is not explained")
        corrected = memory_record(call("memory_update", {
            "id": checkpoint["id"], "kind": "solution", "title": checkpoint["title"],
            "text": checkpoint["text"], "files": ["src/reassigned.rs"],
            "source": {"event_id": "phase3-correction", "evidence": "The explicit checkpoint now names another file."}}))
        after_update = query(SPANISH)
        require(paths(after_update) == ["src/reassigned.rs"] and corrected["id"] in refs(after_update),
                "Correction did not move the current file association")
        require(checkpoint["id"] not in json.dumps(after_update), "Superseded memory still explains context")
        call("memory_forget", {"id": corrected["id"]})
        after_forget = query(SPANISH)
        require(after_forget["results"] == [] and corrected["id"] not in json.dumps(after_forget),
                "Forgotten checkpoint still influences context")
        save(checkpoint["title"], checkpoint["text"], ["src/queue.rs"], kind="finding")
        require(query(SPANISH)["results"] == [], "A finding was promoted into a decision or solution")
        save("Señales resguardadas futuras", "Las señales resguardadas futuras requieren una decisión explícita.",
             ["future/not_indexed.rs"])
        require(query("señales resguardadas futuras")["results"] == [], "A memory invented an unindexed route")
        examples.update(spanish_without_checkpoint=baseline, spanish_with_checkpoint=linked,
                        corrected=after_update, forgotten=after_forget)
        checks += ["spanish_without_checkpoint", "memory_vocabulary_bridge", "current_memory_revision",
                   "correction_removes_old_signal", "forget_removes_signal", "eligible_memory_kinds", "indexed_memory_files_only"]

        tie_before = query("window boundary")
        require({"src/a_rank.rs", "src/z_rank.rs"} <= set(paths(tie_before)), "Tie fixture candidates are missing")
        one = save("Window boundary decision", "The window boundary uses the explicitly selected dispatcher.", ["src/z_rank.rs"])
        two = save("Window boundary solution", "The window boundary is handled by the explicitly selected dispatcher.",
                   ["src/z_rank.rs"], kind="solution")
        tie_after = query("window boundary")
        require(paths(tie_after).index("src/z_rank.rs") < paths(tie_after).index("src/a_rank.rs"),
                "Two current memory associations did not break the lexical tie")
        ranked = next(row for row in tie_after["results"] if row["path"] == "src/z_rank.rs")
        require({one["id"], two["id"]} <= {reference["id"] for reference in ranked["memory_refs"]},
                "The tie-break does not explain both supporting memories")
        distracting = save("latest_pending", "The latest_pending decision names this additional file.", ["src/z_rank.rs"])
        require(paths(query("latest_pending"))[0] == "src/queue.rs", "Memory association displaced an exact symbol")
        call("memory_forget", {"id": distracting["id"]})
        examples["tie_break"] = tie_after
        checks += ["multiple_memories_tie_break", "memory_never_beats_exact"]

        branch_text = "Decidimos organizar franjas nocturnas en el archivo acordado."
        main_memory = save("Organizar franjas nocturnas", branch_text, ["src/a_rank.rs"])
        shared_memory = save("Organizar franjas nocturnas compartidas", branch_text, ["src/shared.rs"], scope="project")
        main_result = query(BRANCH_QUERY)
        require({main_memory["id"], shared_memory["id"]} <= refs(main_result), "Current and shared memory signals are missing")
        git(project, "switch", "feature/context")
        stale = checked(call("memory_code", {"action": "context", "query": BRANCH_QUERY}))
        require(stale["state"] == "stale" and stale["results"] == [], "Live MCP served code from the previous branch")
        cli(project, "code", "index")
        feature_result = query(BRANCH_QUERY)
        require(shared_memory["id"] in refs(feature_result) and main_memory["id"] not in json.dumps(feature_result),
                "A branch switch retained the previous branch's explanation")
        feature_memory = save("Organizar franjas nocturnas", branch_text, ["src/z_rank.rs"])
        require(feature_memory["id"] in refs(query(BRANCH_QUERY)), "The live MCP missed the new branch memory")
        git(project, "switch", "main")
        cli(project, "code", "index")
        returned_main = query(BRANCH_QUERY)
        require(main_memory["id"] in refs(returned_main) and feature_memory["id"] not in json.dumps(returned_main),
                "Returning to main mixed the feature branch's memory explanation")
        examples.update(branch_main=main_result, branch_feature=feature_result)
        checks += ["current_and_shared_memory", "live_branch_stale", "branch_switch_removes_signal", "branch_return_isolation"]

        require(query("foreign_only")["results"] == [], "Code from another host project leaked")
        foreign_code = query("foreign_only", directory=foreign)
        require(paths(foreign_code)[0] == "src/foreign.rs", "Trusted host project was ignored")
        foreign_memory = save(checkpoint["title"], checkpoint["text"], ["src/foreign.rs"], directory=foreign)
        require(query(SPANISH)["results"] == [], "Another project's memory leaked into code context")
        require(foreign_memory["id"] in refs(query(SPANISH, directory=foreign)), "Host-scoped memory bridge is missing")
        require(client.call_result("memory_code", {"action": "status"}, metadata={}).get("isError"),
                "Package mode fell back to cached scope without host metadata")
        require(client.call_result("memory_code", {"action": "status"}, metadata={
            "codex/sandbox-state": {"sandboxCwd": "file://remote.invalid/project"}}).get("isError"),
                "A non-local host URI selected a project")
        checks += ["host_project_code_isolation", "host_project_memory_isolation", "host_metadata_required"]

        invalid = [
            {}, {"action": "unknown"}, {"action": "status", "limit": 1},
            {"action": "status", "query": "latest_pending"}, {"action": "context"},
            {"action": "context", "query": ""}, {"action": "context", "query": "latest_pending", "limit": 0},
            {"action": "context", "query": "latest_pending", "limit": 16},
            {"action": "context", "query": "latest_pending", "depth": 1},
            {"action": "context", "query": "latest_pending", "file": "src/queue.rs"},
            {"action": "context", "query": "latest_pending", "project": str(foreign)},
            {"action": "context", "query": "latest_pending", "_meta": metadata(foreign)},
            {"action": "impact", "file": "src/queue.rs"},
            {"action": "impact", "file": "src/queue.rs", "symbol": "latest_pending", "query": "pending"},
        ]
        for bad_file in ("../outside.rs", str((base / "outside.rs").resolve()), "//remote.invalid/secret.rs"):
            invalid.append({"action": "impact", "file": bad_file, "symbol": "latest_pending"})
        for argument, values in (("depth", (0, 3)), ("limit", (0, 21))):
            invalid += [{"action": "impact", "file": "src/queue.rs", "symbol": "latest_pending", argument: value}
                        for value in values]
        for arguments in invalid:
            require(client.call_result("memory_code", arguments, metadata=metadata()).get("isError"),
                    "Invalid memory_code arguments succeeded: " + json.dumps(arguments))
        for limit in (0, 16):
            cli(project, "code", "context", "latest_pending", "--limit", str(limit), success=False)
        cli(project, "code", "impact", "../outside.rs", "--symbol", "latest_pending", success=False)
        impact_cli = cli(project, "code", "impact", "src/queue.rs", "--symbol", "latest_pending")
        impact_mcp = call("memory_code", {"action": "impact", "file": "src/queue.rs", "symbol": "latest_pending"})
        require(impact_cli == impact_mcp, "CLI and MCP impact differ")
        checks += ["invalid_action_combinations", "invalid_limits_and_depth", "external_paths_rejected", "impact_parity"]

    return {"passed": True, "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
            "examples": examples, "commands": commands, "checks": checks,
            "invalid_mcp_requests": len(invalid), "model_calls": 0}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=False)
        result = verify(binary, args.artifacts.resolve())
        (args.artifacts / "result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    else:
        with tempfile.TemporaryDirectory(prefix="memory-codebase-context-") as temporary:
            result = verify(binary, Path(temporary))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
