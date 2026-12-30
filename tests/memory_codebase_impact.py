"""Phase 2 impact acceptance with real Rust modules and separate CLI processes."""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import zipfile

from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, initialize_project, require


SOURCES = {
    "src/lib.rs": """pub mod first;
pub mod second;
#[path = "nested/custom.rs"]
pub mod custom;
pub mod bridge;
pub mod cycle;
pub mod twins;
pub mod ambiguity;
pub mod wide;
#[path = "generic_target.rs"]
pub mod T;
use first::target;
use first::target as aliased;
pub use first::target as entry;
pub fn root_alias() { aliased(); }
pub fn root_absolute() { crate::first::target(); }
pub fn root_self() { self::first::target(); }
pub fn unqualified() { target(); }
pub fn reexport_user() { entry(); }
pub mod inline {
    use super::first::target as nested_alias;
    pub fn inline_user() { nested_alias(); }
    pub mod deep {
        pub fn deep_user() { super::super::first::target(); }
    }
}
pub trait Uncertain { fn target(&self); }
pub fn unknown_method(value: &dyn Uncertain) { value.target(); }
macro_rules! opaque { ($value:expr) => { $value }; }
pub fn macro_user() { opaque!(first::target()); }
pub fn shadowed() { let target = || {}; target(); }
pub fn take_reference() { let _callback = first::target; }
pub fn external_shadow() { use std::process::exit as target; target(0); }
pub fn local_module_shadow() { mod first { pub fn target() {} } first::target(); }
pub trait GenericTarget { fn target(); }
pub fn generic_shadow<T: GenericTarget>() { T::target(); }
pub fn concrete_t() { T::target(); }
""",
    "src/first.rs": """pub fn target() {}
pub fn inside_first() { self::target(); }
#[test]
fn target_neighbors() { assert_eq!(1, 1); }
""",
    "src/second.rs": """pub fn target() {}
pub fn second_user() { self::target(); }
""",
    "src/bridge.rs": """use crate::first::target as destination;
pub fn bridge_user() { destination(); }
pub fn two_hops() { bridge_user(); }
""",
    "src/nested/custom.rs": "pub fn custom_user() { super::first::target(); }\n",
    "src/cycle.rs": """pub fn cycle_a() { cycle_b(); }
pub fn cycle_b() { cycle_a(); }
""",
    "src/twins.rs": "pub fn same_left() { crate::first::target(); } pub fn same_right() { crate::second::target(); }\n",
    "src/ambiguity.rs": """pub mod left { pub fn duplicate() {} }
pub mod right { pub fn duplicate() {} }
""",
    "src/wide.rs": "pub fn anchor() {}\n" + "".join(
        f"pub fn wide_{number:03d}() {{ anchor(); }}\n" for number in range(300)),
    "src/generic_target.rs": "pub fn target() {}\n",
}

DIRECT = {
    ("src/lib.rs", "root_alias"), ("src/lib.rs", "root_absolute"),
    ("src/lib.rs", "root_self"), ("src/lib.rs", "unqualified"),
    ("src/lib.rs", "reexport_user"), ("src/lib.rs", "inline_user"),
    ("src/lib.rs", "deep_user"), ("src/first.rs", "inside_first"),
    ("src/bridge.rs", "bridge_user"), ("src/nested/custom.rs", "custom_user"),
    ("src/twins.rs", "same_left"),
}


def verify(binary, base):
    env = safe_mock_environment(base, 1)
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    # Use the installed toolchain directly while keeping the Codex profile isolated.
    toolchain = subprocess.run(["rustup", "which", "cargo"], capture_output=True,
                               text=True, encoding="utf-8", timeout=20)
    require(toolchain.returncode == 0, "Installed Cargo toolchain is unavailable")
    cargo_directory = str(Path(toolchain.stdout.strip()).parent)
    env["PATH"] = cargo_directory + os.pathsep + env["PATH"]
    commands = []
    db = base / "memory.sqlite3"

    def git(project, *args):
        result = subprocess.run(
            ["git", "-C", str(project), "-c", "user.name=Fixture",
             "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false",
             "-c", "core.hooksPath=" + str(base / "no-hooks"), *args],
            env=env, capture_output=True, text=True, encoding="utf-8", timeout=30)
        require(result.returncode == 0, result.stderr)
        return result.stdout.strip()

    def write(project, path, content):
        target = project / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")

    def cli(project, *args, success=True):
        result = subprocess.run([str(binary), "--db", str(db), "--project", str(project), *args],
                                env=env, capture_output=True, text=True, encoding="utf-8", timeout=60)
        commands.append({"arguments": list(args), "exit_code": result.returncode})
        if not success:
            require(result.returncode != 0, "Invalid impact request succeeded")
            return result
        require(result.returncode == 0, result.stderr)
        return json.loads(result.stdout)

    def impact(project, file, symbol, depth=2, limit=20):
        result = cli(project, "code", "impact", file, "--symbol", symbol,
                     "--depth", str(depth), "--limit", str(limit))
        require(result["analyzed_files"] == 0, "Impact query reparsed source")
        require(len(json.dumps(result).encode("utf-8")) <= 64 * 1024, "Impact output exceeded budget")
        return result

    def keys(result):
        return {(row["path"], row["name"]) for row in result.get("callers", [])}

    project = base / "project"
    initialize_project(project)
    git(project, "symbolic-ref", "HEAD", "refs/heads/main")
    for path, source in SOURCES.items():
        write(project, path, source)
    write(project, "Cargo.toml", '[package]\nname = "impact-fixture"\nversion = "0.1.0"\nedition = "2021"\n')
    write(project, "Cargo.lock", 'version = 4\n\n[[package]]\nname = "impact-fixture"\nversion = "0.1.0"\n')
    sentinel = base / "wrapper-executed.txt"
    wrapper = project / ("wrapper.cmd" if os.name == "nt" else "wrapper.sh")
    if os.name == "nt":
        wrapper.write_text('@echo off\necho invoked>"' + str(sentinel) + '"\nexit /b 1\n', encoding="utf-8")
    else:
        wrapper.write_text('#!/bin/sh\nprintf invoked >"' + str(sentinel) + '"\nexit 1\n', encoding="utf-8")
        wrapper.chmod(0o700)
    write(project, ".cargo/config.toml", "[build]\nrustc-wrapper = " + json.dumps(str(wrapper)) + "\n")
    env.update(RUSTC_WRAPPER=str(wrapper), RUSTC_WORKSPACE_WRAPPER=str(wrapper))
    lock_hash = sha256((project / "Cargo.lock").read_bytes()).hexdigest()
    git(project, "add", "--all")
    git(project, "commit", "-m", "fixture")
    cli(project, "code", "index")
    require(not sentinel.exists(), "Indexing executed a repository or environment compiler wrapper")
    require(sha256((project / "Cargo.lock").read_bytes()).hexdigest() == lock_hash,
            "Indexing changed Cargo.lock")

    direct = impact(project, "src/first.rs", "target", depth=1)
    require(keys(direct) == DIRECT, "Direct callers disagree with the fixture oracle")
    require(all(row["distance"] == 1 for row in direct["callers"]), "Depth 1 included indirect callers")
    require(direct.get("imports"), "Imports were not retained separately")
    expanded = impact(project, "src/first.rs", "target")
    require(keys(expanded) == DIRECT | {("src/bridge.rs", "two_hops")}, "Two-hop caller was not resolved")
    require(next(row for row in expanded["callers"] if row["name"] == "two_hops")["distance"] == 2,
            "Indirect caller has the wrong distance")
    for row in expanded["callers"]:
        require(row["line"] > 0 and len(row["path_edges"]) == row["distance"],
                "Caller does not explain its source location and path")
    require(any(row["name"] == "target_neighbors" and row["reason"] == "proximity"
                for row in expanded["related_tests"]), "Nearby test was not suggested by proximity")
    require(("src/first.rs", "target_neighbors") not in keys(expanded), "Proximity was reported as a call")
    require(any(row["kind"] == "method" for row in expanded["uncertain"]), "Unknown method lost its uncertainty")
    require(not ({name for _, name in keys(expanded)} &
                 {"unknown_method", "macro_user", "shadowed", "same_right", "take_reference",
                  "external_shadow", "local_module_shadow", "generic_shadow"}),
            "Unknown receiver, macro, shadowed binding, homonym or function value became a definite caller")
    uncertain_sources = {
        row["source_name"].rsplit("::", 1)[-1] for row in expanded["uncertain"]
        if row["source_path"] == "src/lib.rs" and row["line"] > 0 and row["kind"] == "call"
        and row["resolution"] in ("unresolved", "ambiguous")
    }
    require({"external_shadow", "local_module_shadow"} <= uncertain_sources,
            "A shadowing external import or local module lost its uncertain callsite")
    generic = impact(project, "src/generic_target.rs", "target")
    require(keys(generic) == {("src/lib.rs", "concrete_t")},
            "Generic type parameter was resolved to a homonymous concrete module")
    require(any(row["source_path"] == "src/lib.rs" and row["source_name"].endswith("generic_shadow") and
                row["line"] > 0 and row["kind"] == "call" and row["resolution"] in ("unresolved", "ambiguous")
                for row in generic["uncertain"]), "Generic associated call lost its uncertainty evidence")
    reference_line = next(i + 1 for i, text in enumerate(SOURCES["src/lib.rs"].splitlines())
                          if "pub fn take_reference()" in text)
    require(any(row["source_path"] == "src/lib.rs" and row["source_name"].endswith("take_reference") and
                row["line"] == reference_line and row["resolution"] == "resolved" and row["kind"] == "path"
                for row in expanded["name_references"]),
            "Function value did not preserve its resolved name-reference origin")
    other = impact(project, "src/second.rs", "target")
    require(keys(other) == {("src/second.rs", "second_user"), ("src/twins.rs", "same_right")},
            "Homonymous targets leaked across modules or same-line callers")
    cycle = impact(project, "src/cycle.rs", "cycle_a")
    require(keys(cycle) == {("src/cycle.rs", "cycle_b")}, "Cycle was not deduplicated")
    require(not cycle["truncated"], "A two-node cycle exhausted traversal limits")
    limited = impact(project, "src/first.rs", "target", limit=1)
    require(limited["truncated"] and len(limited["callers"]) <= 1, "Result limit did not report truncation")
    wide = impact(project, "src/wide.rs", "anchor", depth=1, limit=20)
    require(wide["state"] == "ready" and wide["callers"], "Wide graph produced no usable callers")
    require(wide["examined_edges"] <= 256 and len(wide["callers"]) <= 20 and wide["truncated"],
            "Wide impact graph exceeded its work or result budget without truncation")
    ambiguous = impact(project, "src/ambiguity.rs", "duplicate")
    require(ambiguous.get("reason") == "ambiguous_target" and not ambiguous.get("callers"),
            "An ambiguous seed was selected arbitrarily")

    # A macro's arguments remain opaque; preserve its callsite without inventing a target edge.
    with closing(sqlite3.connect(db)) as connection:
        macro = connection.execute(
            "SELECT source_name,source_line FROM codebase_edges WHERE source_path='src/lib.rs' "
            "AND kind='macro' AND resolution='unresolved' AND target_name='opaque'").fetchall()
        require(any(name.endswith("macro_user") and line > 0 for name, line in macro),
                "Opaque macro callsite was discarded")
        named = connection.execute(
            "SELECT source_path,source_name,source_line FROM codebase_edges "
            "WHERE kind='path' AND resolution='resolved'").fetchall()
        require(any(path == "src/lib.rs" and name.endswith("take_reference") and line == reference_line
                    for path, name, line in named), "Function value reference was not persisted")

    # A phase 1 database stays readable and only explicit indexing upgrades its code cache.
    with closing(sqlite3.connect(db)) as connection, connection:
        connection.execute("PRAGMA foreign_keys=ON")
        connection.execute("DROP TABLE codebase_edges")
        connection.execute("DROP TABLE codebase_graph_state")
    legacy_context = cli(project, "code", "context", "target")
    require(legacy_context["state"] == "ready" and legacy_context["results"],
            "Phase 1 context lookup was broken by the missing analysis cache")
    needs_reindex = impact(project, "src/first.rs", "target")
    require("needs_reindex" in (needs_reindex.get("state"), needs_reindex.get("reason")) and
            not needs_reindex.get("callers"), "Missing analysis cache was served as a complete graph")
    with closing(sqlite3.connect(db)) as connection:
        require(connection.execute(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('codebase_edges','codebase_graph_state')"
        ).fetchone()[0] == 0, "Impact query recreated the analysis cache")
    cli(project, "code", "index")
    require(keys(impact(project, "src/first.rs", "target", depth=1)) == DIRECT,
            "Explicit indexing did not restore the missing graph cache")

    # A separate Cargo workspace exercises custom crate roots and crate-level isolation.
    workspace = base / "workspace"
    initialize_project(workspace)
    write(workspace, "Cargo.toml", '[workspace]\nmembers = ["a", "b", "c"]\nresolver = "2"\n')
    write(workspace, "Cargo.lock", 'version = 4\n\n[[package]]\nname = "b"\nversion = "0.1.0"\ndependencies = ["dep-pkg"]\n\n'
          '[[package]]\nname = "c"\nversion = "0.1.0"\ndependencies = ["dep-pkg"]\n\n'
          '[[package]]\nname = "dep-pkg"\nversion = "0.1.0"\n')
    write(workspace, "a/Cargo.toml", '[package]\nname = "dep-pkg"\nversion = "0.1.0"\nedition = "2021"\n'
          '[lib]\nname = "public_api"\npath = "code/root.rs"\ncrate-type = ["rlib"]\n')
    write(workspace, "b/Cargo.toml", '[package]\nname = "b"\nversion = "0.1.0"\nedition = "2021"\n'
          '[lib]\npath = "code/root.rs"\n[dependencies]\ndep-pkg = { path = "../a" }\n')
    write(workspace, "c/Cargo.toml", '[package]\nname = "c"\nversion = "0.1.0"\nedition = "2021"\n'
          '[lib]\npath = "code/root.rs"\n[dependencies]\nrenamed_api = { package = "dep-pkg", path = "../a" }\n')
    for name in ("a", "b"):
        write(workspace, name + "/code/root.rs", 'mod leaf;\npub fn use_' + name + '() { crate::leaf::target(); }\n')
        write(workspace, name + "/code/leaf.rs", "pub fn target() {}\n")
    with (workspace / "a/code/root.rs").open("a", encoding="utf-8") as source:
        source.write("pub fn target() {}\n")
    with (workspace / "b/code/root.rs").open("a", encoding="utf-8") as source:
        source.write("pub fn consume_public_api() { public_api::target(); }\n")
    write(workspace, "c/code/root.rs", "pub fn consume_renamed() { renamed_api::target(); }\n")
    git(workspace, "add", "--all")
    git(workspace, "commit", "-m", "workspace")
    workspace_lock_hash = sha256((workspace / "Cargo.lock").read_bytes()).hexdigest()
    cli(workspace, "code", "index")
    require(not sentinel.exists(), "Workspace indexing executed a compiler wrapper")
    require(sha256((workspace / "Cargo.lock").read_bytes()).hexdigest() == workspace_lock_hash,
            "Workspace indexing changed Cargo.lock")
    workspace_impact = impact(workspace, "a/code/leaf.rs", "target")
    require(keys(workspace_impact) == {("a/code/root.rs", "use_a")}, "Custom crate roots or crate isolation failed")
    public_api = impact(workspace, "a/code/root.rs", "target", depth=1)
    require(public_api["roots_source"] == "cargo_metadata", "Cargo library-name oracle used fallback roots")
    require(keys(public_api) == {("b/code/root.rs", "consume_public_api"), ("c/code/root.rs", "consume_renamed")},
            "Library target name, rlib crate type or renamed path dependency was not resolved")

    # One physical file can belong to two module contexts within the same crate.
    shared = base / "shared-contexts"
    initialize_project(shared)
    write(shared, "Cargo.toml", '[package]\nname = "shared-contexts"\nversion = "0.1.0"\nedition = "2021"\n')
    write(shared, "Cargo.lock", 'version = 4\n\n[[package]]\nname = "shared-contexts"\nversion = "0.1.0"\n')
    write(shared, "src/lib.rs", "pub mod left;\npub mod right;\n")
    for side in ("left", "right"):
        write(shared, "src/" + side + ".rs", 'pub fn target() {}\n#[path = "shared.rs"] mod worker;\n'
              'pub fn call_' + side + '() { worker::forward(); }\n')
    write(shared, "src/shared.rs", "pub fn forward() { super::target(); }\n")
    git(shared, "add", "--all")
    git(shared, "commit", "-m", "shared-module-contexts")
    cli(shared, "code", "index")
    shared_impacts = {}
    for side in ("left", "right"):
        result = impact(shared, "src/" + side + ".rs", "target", depth=2)
        require(keys(result) == {("src/shared.rs", "forward"), ("src/" + side + ".rs", "call_" + side)},
                "Shared file mixed parent-module contexts during two-hop traversal")
        forward = next(row for row in result["callers"] if row["path"] == "src/shared.rs")
        require(forward["qualified_name"].endswith(side + "::worker::forward"),
                "Shared file caller lost its explicit module context")
        require(forward["distance"] == 1 and
                next(row for row in result["callers"] if row["name"] == "call_" + side)["distance"] == 2,
                "Shared module caller path has incorrect hop distances")
        shared_impacts[side] = result

    foreign = base / "foreign"
    initialize_project(foreign)
    write(foreign, "src/lib.rs", "pub mod first;\n")
    write(foreign, "src/first.rs", "pub fn target() {}\n")
    cli(foreign, "code", "index")
    require(not impact(foreign, "src/first.rs", "target").get("callers"), "Impact crossed project boundaries")

    config = project / ".codex/memory.json"
    write(project, ".codex/memory.json", json.dumps({"capture": {"exclude_paths": ["src/first.rs"]}}))
    stale = impact(project, "src/first.rs", "target")
    require(stale["state"] == "stale" and not stale.get("callers") and not stale.get("uncertain"),
            "Changed policy served previous impact data")
    config.write_text("{invalid", encoding="utf-8")
    cli(project, "code", "impact", "src/first.rs", "--symbol", "target", success=False)
    config.write_text("{}", encoding="utf-8")
    for option, value in (("--depth", "0"), ("--depth", "3"), ("--limit", "0"), ("--limit", "21")):
        cli(project, "code", "impact", "src/first.rs", "--symbol", "target", option, value, success=False)
    cli(project, "code", "impact", "../outside.rs", "--symbol", "target", success=False)

    # A clean archive keeps reserved evaluation labels and local implementation edits out.
    clean = base / "clean-source"
    initialize_project(clean)
    archive = base / "source.zip"
    subprocess.run(["git", "-C", str(ROOT), "archive", "--format=zip", "--output=" + str(archive), "HEAD"],
                   check=True, env=env)
    with zipfile.ZipFile(archive) as source:
        source.extractall(clean)
    git(clean, "add", "--all")
    git(clean, "commit", "-m", "clean-source")
    cli(clean, "code", "index")
    closure = impact(clean, "src/memory/retrieval.rs", "latest_pending")
    context_lines = (clean / "src/memory/context.rs").read_text(encoding="utf-8").splitlines()
    call_line = next(i + 1 for i, text in enumerate(context_lines) if "retrieval::latest_pending(" in text)
    require(any(row["path"] == "src/memory/context.rs" and row["line"] == call_line
                for row in closure["callers"]), "Real latest_pending caller or location missing")
    # The broad closure can fill the bounded test list with another caller's file.
    nearby = impact(clean, "src/memory/context.rs", "handle_with_switches", depth=1)
    require(any(row["path"] == "src/memory/context.rs" and
                row["name"] == "startup_reserves_one_title_for_the_latest_visible_pending" and
                row["reason"] == "proximity" for row in nearby["related_tests"]),
            "Real nearby startup test missing")
    path_module = impact(clean, "src/memory/graph.rs", "purge")
    require(any(row["path"] == "src/memory/lifecycle.rs" for row in path_module["callers"]),
            "Real #[path] store::graph reference was not resolved")
    return {"passed": True, "binary_sha256": sha256(binary.read_bytes()).hexdigest(),
            "closure": closure, "nearby": nearby, "path_module": path_module, "direct": direct, "two_hops": expanded,
            "cycle": cycle, "wide": wide, "workspace": workspace_impact, "public_api": public_api,
            "shared_contexts": shared_impacts, "generic": generic, "commands": commands,
            "checks": ["persistent_impact", "direct_calls", "aliases", "crate_self_super", "inline_module",
                       "path_attribute", "imports_separate", "two_hops", "homonyms", "same_line_origins",
                       "cycles", "unknown_methods", "opaque_macros", "shadowed_bindings", "proximity_tests",
                       "result_limit", "ambiguous_seed", "custom_crates", "project_isolation", "stale_policy",
                       "invalid_arguments", "cargo_wrapper_not_executed", "cargo_lock_unchanged",
                       "phase1_cache_compatibility", "name_reference_separate", "work_budget", "shared_module_contexts",
                       "external_import_shadowing", "generic_type_shadowing", "local_module_shadowing",
                       "cargo_library_target_name", "renamed_path_dependency",
                       "real_repository_closure"], "model_calls": 0}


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
        with tempfile.TemporaryDirectory(prefix="memory-impact-") as temporary:
            result = verify(binary, Path(temporary))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
