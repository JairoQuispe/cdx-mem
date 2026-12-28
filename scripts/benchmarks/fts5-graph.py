"""Compare the current SQLite memory schema with an additive, synthetic graph.

Run: py -3 scripts/benchmarks/fts5-graph.py
No live memory, Codex process, model inference, or third-party Python package.
"""

import argparse
from collections import deque
from datetime import datetime, timezone
from hashlib import sha256
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import sqlite3
from statistics import median
import sys
import tempfile
from time import perf_counter_ns


ROOT = Path(__file__).resolve().parents[2]
SCHEMA_SOURCE = ROOT / "src/memory/store.rs"
PROJECT = "benchmark-project"
ENTITY_COUNTS = {"modulo": 128, "archivo": 512, "concepto": 64}
KINDS = ("decision", "constraint", "solution", "finding", "pending")
GRAPH_SCHEMA = """
CREATE TABLE entities (
    project_id TEXT NOT NULL, entity_key TEXT NOT NULL,
    PRIMARY KEY(project_id,entity_key)
) WITHOUT ROWID;
CREATE TABLE memory_entities (
    project_id TEXT NOT NULL,
    memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    entity_key TEXT NOT NULL,
    PRIMARY KEY(project_id,entity_key,memory_id),
    FOREIGN KEY(project_id,entity_key) REFERENCES entities(project_id,entity_key)
) WITHOUT ROWID;
CREATE INDEX memory_entities_by_memory ON memory_entities(project_id,memory_id);
CREATE TABLE entity_edges (
    project_id TEXT NOT NULL, source_key TEXT NOT NULL, target_key TEXT NOT NULL,
    PRIMARY KEY(project_id,source_key,target_key),
    FOREIGN KEY(project_id,source_key) REFERENCES entities(project_id,entity_key),
    FOREIGN KEY(project_id,target_key) REFERENCES entities(project_id,entity_key)
) WITHOUT ROWID;
"""
LEXICAL_SQL = """
SELECT m.id,m.kind,m.title,snippet(memory_fts,3,'','',' … ',24),
       m.created_at,m.revision,s.session_id
FROM memory_fts JOIN memories m ON m.id=memory_fts.memory_id
LEFT JOIN memory_sources s ON s.memory_id=m.id
WHERE memory_fts MATCH ? AND m.project_id=? AND m.state='active'
ORDER BY bm25(memory_fts,0.0,0.0,4.0,1.0),m.created_at DESC,m.id LIMIT 5
"""
ENTITY_FTS_SQL = """
SELECT m.id FROM memory_fts JOIN memories m ON m.id=memory_fts.memory_id
WHERE memory_fts MATCH ? AND m.project_id=? AND m.state='active'
ORDER BY m.created_at DESC,m.id LIMIT 5
"""
ENTITY_GRAPH_SQL = """
SELECT m.id FROM memory_entities me JOIN memories m ON m.id=me.memory_id
WHERE me.entity_key=? AND me.project_id=? AND m.project_id=? AND m.state='active'
ORDER BY m.created_at DESC,m.id LIMIT 5
"""
RELATION_SQL = """
WITH RECURSIVE reachable(entity_key,depth) AS (
    SELECT ?,0
    UNION
    SELECT e.target_key,r.depth+1 FROM entity_edges e JOIN reachable r
      ON e.source_key=r.entity_key AND e.project_id=? WHERE r.depth<?
)
SELECT DISTINCT m.id,m.title,m.text FROM reachable r
JOIN memory_entities me ON me.entity_key=r.entity_key AND me.project_id=?
JOIN memories m ON m.id=me.memory_id AND m.project_id=? AND m.state='active'
WHERE r.entity_key!=?
ORDER BY m.created_at DESC,m.id LIMIT 20
"""
INSERT_MEMORY = "INSERT INTO memories VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)"
INSERT_MEMBERSHIP = "INSERT INTO memory_entities VALUES (?,?,?)"


def schema():
    match = re.search(r'pub\(super\) const SCHEMA: &str = "(.*?)";',
                      SCHEMA_SOURCE.read_text(encoding="utf-8"), re.S)
    if not match or '\\' in match[1]:
        raise RuntimeError("Review the benchmark: the Rust schema format changed")
    return match[1]


def module_key(index):
    return f"modulo{index:04d}"


def graph_links():
    return sorted({(PROJECT, module_key(i), module_key(j))
                   for i in range(128) for j in ((i + 1) % 128, (i * 7 + 13) % 128)
                   if i != j}
                  | {(PROJECT, "concepto0000", module_key(i)) for i in range(128)})


def memory_row(index):
    entities = (module_key(index % 128), f"archivo{(index * 17) % 512:04d}",
                f"concepto{(index * 11) % 64:04d}")
    title = f"Decisión {index}: configuración de {entities[0]}"
    text = (f"El proyecto conserva memoria sobre {entities[0]} en {entities[1]}. "
            f"La decisión documenta {entities[2]} y la validación de cambios. "
            "Registrar el motivo, la procedencia y los resultados permite recuperar "
            "contexto entre sesiones y revisar las dependencias durante el mantenimiento. "
            "Aplicar límites de captura y conservar el aislamiento del proyecto. "
            f"La incidencia registro{index % 4096:04d} tiene seguimiento explícito.")
    identifier = f"mem_{index:032x}"
    row = (identifier, PROJECT, KINDS[index % 5], title, text,
           json.dumps([f"src/{entities[1]}.rs"]), index, index, 1, None,
           identifier, "active", bytes(32), 0)
    return row, entities


def connect(path, with_graph):
    con = sqlite3.connect(path, timeout=10)
    con.execute("PRAGMA foreign_keys=ON")
    con.execute("PRAGMA secure_delete=ON")
    assert con.execute("PRAGMA journal_mode=WAL").fetchone()[0] == "wal"
    con.execute("PRAGMA synchronous=FULL")
    con.executescript(schema())
    if with_graph:
        con.executescript(GRAPH_SCHEMA)
    con.execute("INSERT INTO projects VALUES (?,?,?,?)",
                (PROJECT, "synthetic-benchmark", "canonical_worktree", 0))
    if with_graph:
        con.executemany("INSERT INTO entities VALUES (?,?)",
                        [(PROJECT, f"{kind}{i:04d}")
                         for kind, count in ENTITY_COUNTS.items() for i in range(count)])
        con.executemany("INSERT INTO entity_edges VALUES (?,?,?)", graph_links())
    con.commit()
    return con


def insert(con, row, entities, with_graph):
    con.execute(INSERT_MEMORY, row)
    con.execute("INSERT INTO memory_sources VALUES (?,?,?,?,?)",
                (row[0], "synthetic-session", None, None, "synthetic evidence"))
    if with_graph:
        con.executemany(INSERT_MEMBERSHIP,
                        [(PROJECT, row[0], entity) for entity in entities])


def lexical(con, term):
    return con.execute(LEXICAL_SQL, (f'"{term}"', PROJECT)).fetchall()


def exact_entity(con, term, with_graph):
    args = (term, PROJECT, PROJECT) if with_graph else (f'"{term}"', PROJECT)
    return con.execute(ENTITY_GRAPH_SQL if with_graph else ENTITY_FTS_SQL, args).fetchall()


def relations(con, term, depth, project=PROJECT):
    return con.execute(RELATION_SQL, (term, project, depth, project, project, term)).fetchall()


def hybrid(con, term):
    direct = lexical(con, term)
    # shortcut: benchmark queries already identify an entity, add entity resolution before evaluating free-form prompts.
    related = relations(con, term, 2)
    return direct, related


def summarize(values):
    ordered = sorted(values)
    return {"samples": len(values), "p50_ms": median(values),
            "p95_ms": ordered[math.ceil(len(values) * .95) - 1],
            "values_ms": values}


def paired_measure(functions, terms, repeats, same_results):
    for term in terms:
        outputs = [function(term) for function in functions]
        if same_results:
            assert outputs[0] == outputs[1], (term, "non-equivalent result sets")
    samples = [[], []]
    inputs = terms * repeats
    random.Random(42).shuffle(inputs)
    for i, term in enumerate(inputs):
        for which in ((0, 1) if i % 2 == 0 else (1, 0)):
            started = perf_counter_ns()
            functions[which](term)
            samples[which].append((perf_counter_ns() - started) / 1e6)
    return {"fts5": summarize(samples[0]), "graph": summarize(samples[1]),
            "equivalent_results": same_results}


def self_check(output):
    con = connect(output / "self-check.sqlite3", True)
    for index in range(256):
        row, entities = memory_row(index)
        insert(con, row, entities, True)
    con.commit()
    assert con.execute("SELECT count(*) FROM memories").fetchone()[0] == 256
    for i in (0, 17, 127):
        key = module_key(i)
        assert exact_entity(con, key, False) == exact_entity(con, key, True)
        reached = {key}
        pending = deque([(key, 0)])
        links = graph_links()
        while pending:
            current, depth = pending.popleft()
            if depth < 2:
                for _, source, target in links:
                    if source == current and target not in reached:
                        reached.add(target)
                        pending.append((target, depth + 1))
        expected = [memory_row(j)[0][0] for j in reversed(range(256))
                    if module_key(j % 128) in reached - {key}][:20]
        assert [row[0] for row in relations(con, key, 2)] == expected
    # Unknown entities, cycles, other projects and forgotten memories stay bounded.
    assert not relations(con, "absent", 2)
    assert not relations(con, module_key(0), 2, "other-project")
    assert len(relations(con, module_key(0), 3)) <= 20
    assert len(relations(con, "concepto0000", 1)) == 20
    victim = relations(con, module_key(0), 2)[0][0]
    con.execute("UPDATE memories SET state='forgotten',text='',title='' WHERE id=?", (victim,))
    con.commit()
    assert victim not in [r[0] for r in relations(con, module_key(0), 2)]
    assert victim not in [r[0] for r in lexical(con, "memoria")]
    con.execute("DELETE FROM memories WHERE id=?", (victim,))
    con.commit()
    assert con.execute("SELECT count(*) FROM memory_entities WHERE memory_id=?", (victim,)).fetchone()[0] == 0
    assert not con.execute("PRAGMA foreign_key_check").fetchall()
    assert con.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
    con.close()
    return {"passed": True, "checks": ["equivalent entity results", "Python BFS oracle",
            "bounded cycles", "unknown entities", "project-filtered reads",
            "forgotten memories excluded", "delete cascades", "SQLite integrity"]}


def benchmark_size(output, count, repeats, write_samples):
    rows = [memory_row(i) for i in range(count)]
    connections = {}
    result = {"memories": count, "entity_nodes": sum(ENTITY_COUNTS.values()),
              "membership_edges": count * 3, "dependency_edges": len(graph_links()),
              "variants": {}, "queries": {}}
    build_order = (False, True) if count != 10000 else (True, False)
    for with_graph in build_order:
        variant = "graph" if with_graph else "fts5"
        path = output / f"{variant}-{count}.sqlite3"
        con = connect(path, with_graph)
        started = perf_counter_ns()
        for row, entities in rows:
            insert(con, row, entities, with_graph)
        con.commit()
        elapsed = (perf_counter_ns() - started) / 1e9
        con.execute("ANALYZE")
        con.commit()
        assert con.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()[0] == 0
        connections[variant] = con
        result["variants"][variant] = {"bulk_load_seconds": elapsed,
            "bulk_rows_per_second": count / elapsed, "database_bytes": path.stat().st_size,
            "page_size": con.execute("PRAGMA page_size").fetchone()[0],
            "cache_size": con.execute("PRAGMA cache_size").fetchone()[0]}
    base, graph = connections["fts5"], connections["graph"]
    terms = [module_key(i * 7) for i in range(16)]
    scenarios = {
        "lexical_selective": ([lambda t: lexical(base, t), lambda t: lexical(graph, t)], terms, True),
        "lexical_common": ([lambda t: lexical(base, t), lambda t: lexical(graph, t)], ["memoria"] * 16, True),
        "lexical_absent": ([lambda t: lexical(base, t), lambda t: lexical(graph, t)], ["inexistente"] * 16, True),
        "exact_entity": ([lambda t: exact_entity(base, t, False), lambda t: exact_entity(graph, t, True)], terms, True),
        "fts_plus_2_hops": ([lambda t: lexical(base, t), lambda t: hybrid(graph, t)], terms, False),
    }
    for name, (functions, inputs, same_results) in scenarios.items():
        result["queries"][name] = paired_measure(functions, inputs, repeats, same_results)
        print(f"{count}: {name} checked and measured", flush=True)
    result["traversals"] = {}
    for depth in (1, 2, 3):
        measurements = []
        returned = []
        for term in terms * repeats:
            started = perf_counter_ns()
            matches = relations(graph, term, depth)
            measurements.append((perf_counter_ns() - started) / 1e6)
            returned.append(len(matches))
        result["traversals"][str(depth)] = {**summarize(measurements),
            "result_limit": 20, "min_returned": min(returned), "max_returned": max(returned)}
    hub_samples = []
    for _ in range(16 * repeats):
        started = perf_counter_ns()
        assert len(relations(graph, "concepto0000", 1)) == 20
        hub_samples.append((perf_counter_ns() - started) / 1e6)
    result["hub_traversal"] = {**summarize(hub_samples), "entity_out_degree": 128,
                               "matching_memories": count, "result_limit": 20}
    result["plans"] = {
        "fts5_lexical": base.execute("EXPLAIN QUERY PLAN " + LEXICAL_SQL, ('"modulo0000"', PROJECT)).fetchall(),
        "graph_exact_entity": graph.execute("EXPLAIN QUERY PLAN " + ENTITY_GRAPH_SQL,
                                             (module_key(0), PROJECT, PROJECT)).fetchall(),
        "graph_traversal": graph.execute("EXPLAIN QUERY PLAN " + RELATION_SQL,
                                          (module_key(0), PROJECT, 2, PROJECT, PROJECT, module_key(0))).fetchall()}
    writes = {variant: {operation: [] for operation in ("save", "update", "forget")}
              for variant in connections}
    for sample in range(write_samples):
        row, entities = memory_row(count + sample)
        for variant in (("fts5", "graph") if sample % 2 == 0 else ("graph", "fts5")):
            con = connections[variant]
            started = perf_counter_ns()
            insert(con, row, entities, variant == "graph")
            con.commit()
            writes[variant]["save"].append((perf_counter_ns() - started) / 1e6)
            changed = module_key((count + sample + 1) % 128)
            started = perf_counter_ns()
            con.execute("UPDATE memories SET text=?,title=?,revision=revision+1 WHERE id=?",
                        (row[4].replace(entities[0], changed), row[3].replace(entities[0], changed), row[0]))
            if variant == "graph":
                con.execute("DELETE FROM memory_entities WHERE project_id=? AND memory_id=? AND entity_key=?",
                            (PROJECT, row[0], entities[0]))
                con.execute(INSERT_MEMBERSHIP, (PROJECT, row[0], changed))
            con.commit()
            writes[variant]["update"].append((perf_counter_ns() - started) / 1e6)
            started = perf_counter_ns()
            con.execute("UPDATE memories SET state='forgotten',text='',title='',files='[]' WHERE id=?", (row[0],))
            con.execute("DELETE FROM memory_sources WHERE memory_id=?", (row[0],))
            if variant == "graph":
                con.execute("DELETE FROM memory_entities WHERE project_id=? AND memory_id=?", (PROJECT, row[0]))
            con.commit()
            writes[variant]["forget"].append((perf_counter_ns() - started) / 1e6)
    for variant, con in connections.items():
        result["variants"][variant]["writes"] = {op: summarize(values) for op, values in writes[variant].items()}
        assert con.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
        assert not con.execute("PRAGMA foreign_key_check").fetchall()
        con.close()
    print(json.dumps({"memories": count,
        "bulk_seconds": {v: round(result["variants"][v]["bulk_load_seconds"], 3) for v in connections},
        "query_p50_ms": {name: {v: round(stats[v]["p50_ms"], 4) for v in connections}
                         for name, stats in result["queries"].items()} }), flush=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sizes", nargs="+", type=int, default=[1000, 10000, 100000])
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--write-samples", type=int, default=40)
    parser.add_argument("--output", type=Path, default=ROOT / "target/memory-fts5-graph")
    args = parser.parse_args()
    if any(size < 256 for size in args.sizes) or args.repeats < 1 or args.write_samples < 1:
        parser.error("Sizes must be >=256 and sample counts positive")
    args.output.mkdir(parents=True, exist_ok=True)
    output = Path(tempfile.mkdtemp(prefix="run-", dir=args.output))
    print(f"Output: {output}", flush=True)
    checks = self_check(output)
    result = {"created_at_utc": datetime.now(timezone.utc).isoformat(),
        "python": sys.version, "sqlite": sqlite3.sqlite_version, "platform": platform.platform(),
        "processor": platform.processor(), "logical_cpus": os.cpu_count(),
        "script_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
        "schema_source_sha256": sha256(SCHEMA_SOURCE.read_bytes()).hexdigest(),
        "settings": {"journal_mode": "WAL", "synchronous": "FULL", "secure_delete": True,
            "warm_cache": True, "single_client": True, "query_samples": 16 * args.repeats,
            "write_samples": args.write_samples, "bulk_load_repetitions": 1,
            "known_graph_extraction_cost_included": False,
            "scope": "Python SQLite storage microbenchmark, not complete Rust/MCP/hook runtime"},
        "checks": checks, "sizes": []}
    for count in args.sizes:
        result["sizes"].append(benchmark_size(output, count, args.repeats, args.write_samples))
        (output / "results.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"Results: {output / 'results.json'}", flush=True)


if __name__ == "__main__":
    main()
