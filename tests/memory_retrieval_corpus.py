"""Score frozen retrieval labels and actual hook context; no model inference."""
import argparse
from hashlib import sha256
import json
import math
from pathlib import Path
import re
import sys
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from memory_e2e import safe_mock_environment
from memory_protocol import DEFAULT_BINARY, ROOT, initialize_project, require
from memory_worker import json_command, worker_state

CORPUS = ROOT / "tests/fixtures/retrieval-corpus.json"
MEMORY_ID = re.compile(r"\bmem_[0-9a-fA-F]{32}\b")
BLOCK = re.compile(r"<cdx-mem-context>\s*(.*?)\s*</cdx-mem-context>", re.S)
INDEPENDENT = ROOT / "tests/fixtures/memory_retrieval_paraphrases.json"
INDEPENDENT_SHA256 = "b20ed80fea7e00e9850f1b4ee3e8707414d5c0eabe3dcaf881b10fd651c73328"
DEVELOPMENT_PARAPHRASES = [
    ("alpha", "¿Qué modo de journal elegimos para la cola local?", ["m01"]),
    ("alpha", "¿Hay que soportar el sistema operativo de Microsoft sin WSL?", ["m02"]),
    ("alpha", "¿Se mezcla la información entre dos worktrees?", ["m05"]),
    ("alpha", "¿Qué hacemos si ya no queda cuota para inferir?", ["m10"]),
    ("alpha", "¿Lo borrado se puede recuperar mediante el buscador?", ["m12"]),
    ("alpha", "¿Cuándo se apaga el servicio al quedarse sin actividad?", ["m13"]),
    ("alpha", "¿Los números estimados equivalen a la factura del proveedor?", ["m20"]),
    ("beta", "¿Qué servidor de base de datos eligió Beta?", ["m16"]),
]


def additional_context(output):
    text = output.get("hookSpecificOutput", {}).get("additionalContext", "")
    require(isinstance(text, str), "Hook additionalContext is not text")
    if text:
        require("<cdx-mem-context" in text and "</cdx-mem-context>" in text, "Memory envelope missing")
    return text


def scores(rows):
    positive = [row for row in rows if row["relevant"]]
    hits = lambda row: len(set(row["retrieved_at_5"]) & set(row["relevant"]))
    correct = sum(len(set(row["injected"]) & set(row["relevant"])) for row in rows)
    total = sum(len(row["injected"]) for row in rows)
    return {
        "query_count": len(rows), "positive_query_count": len(positive),
        "macro_recall_at_5_positive": sum(hits(row) / len(row["relevant"]) for row in positive) / len(positive) if positive else None,
        "macro_recall_at_5_all_empty_is_correct_abstention": sum(hits(row) / len(row["relevant"]) if row["relevant"] else int(not row["retrieved_at_5"]) for row in rows) / len(rows) if rows else None,
        "micro_recall_at_5": sum(hits(row) for row in rows) / sum(len(row["relevant"]) for row in rows) if positive else None,
        "injected_precision_micro": correct / total if total else None,
        "injected_correct": correct, "injected_total": total,
        "empty_queries": sum(not row["relevant"] for row in rows),
        "empty_queries_with_injection": sum(not row["relevant"] and bool(row["injected"]) for row in rows),
        "forbidden_retrievals": sum(len(set(row["retrieved_at_5"]) & set(row["forbidden"])) for row in rows),
        "forbidden_injections": sum(len(set(row["injected"]) & set(row["forbidden"])) for row in rows),
    }


def evaluate(binary, base):
    corpus_bytes = CORPUS.read_bytes()
    corpus = json.loads(corpus_bytes)
    require(len(corpus["queries"]) == 30 and len(corpus["memories"]) == 20, "Frozen corpus changed")
    env, db = safe_mock_environment(base, 1), base / "memory.sqlite3"
    projects = {name: base / name / "project" for name in ("alpha", "beta")}
    by_fixture = {row["fixture_id"]: row for row in corpus["memories"]}
    ids, command_log = {}, []

    def call(project, *args, **kwargs):
        value = json_command(binary, db, projects[project], *args, env=env, **kwargs)
        command_log.append({"project": project, "command": list(args)})
        return value

    for name, project in projects.items():
        project.parent.mkdir(parents=True, exist_ok=True)
        initialize_project(project)
        (project / ".codex").mkdir()
        (project / ".codex/memory.json").write_text(json.dumps({"capture": {"enabled": True}, "context": {"enabled": True}, "observer": {"enabled": False}}), encoding="utf-8")
        call(name, "worker", "stop")
    try:
        # m14 is the old thirty-second policy; m13 is its sixty-second version.
        # Build the states through update/forget, preserving frozen logical IDs.
        for row in corpus["memories"]:
            if row["fixture_id"] != "m13":
                ids[row["fixture_id"]] = call(row["project"], "save", input_data=row["save"])["memory"]["id"]
        ids["m13"] = call("alpha", "update", ids["m14"], input_data=by_fixture["m13"]["save"])["memory"]["id"]
        call("alpha", "forget", ids["m15"])
        inverse = {value: key for key, value in ids.items()}
        require(len(inverse) == 20, "Each logical fixture needs a distinct returned ID")
        (base / "fixture-ids.json").write_text(json.dumps(ids, indent=2), encoding="utf-8")

        def trial(query_id, project, query, relevant, forbidden):
            memories = call(project, "retrieve", query, "--limit", "5")["memories"]
            returned_ids = [row["memory"]["id"] for row in memories]
            require(len(returned_ids) <= 5 and len(set(returned_ids)) == len(returned_ids), "Retrieval distinct limit exceeded")
            require(all(value in inverse for value in returned_ids), "Retrieval escaped isolated corpus")
            session = "corpus-" + uuid.uuid4().hex
            common = {"session_id": session, "cwd": str(projects[project])}
            index = additional_context(call(project, "hook", input_data={**common, "hook_event_name": "SessionStart", "source": "startup"}))
            require(math.ceil(len(index) / 3) <= 300, "Whole startup envelope exceeded approximate budget")
            require(not any(row["save"]["text"] in index for row in corpus["memories"]), "Startup index included a full body")
            output = call(project, "hook", input_data={**common, "hook_event_name": "UserPromptSubmit", "turn_id": session + "-turn", "prompt": query})
            text = additional_context(output)
            payloads = [json.loads(match.group(1)) for match in BLOCK.finditer(text)]
            injected_ids = [row["id"] for payload in payloads for row in payload["memories"]]
            require(len(injected_ids) == len(set(injected_ids)), "Hook context repeated a delivered memory")
            require(len(injected_ids) <= 5 and all(value in inverse for value in injected_ids), "Hook context exceeded scope/distinct limit")
            require(math.ceil(len(text) / 3) <= 1200, "Whole prompt envelope exceeded approximate budget")
            call(project, "hook", input_data={**common, "hook_event_name": "SessionEnd", "reason": "other"})
            return {"query_id": query_id, "project": project, "query": query, "relevant": relevant, "forbidden": forbidden,
                    "retrieved_at_5": [inverse[value] for value in returned_ids], "retrieval": memories,
                    "injected": [inverse[value] for value in injected_ids], "additional_context": text,
                    "startup_context": index, "prompt_context_approximate_tokens": math.ceil(len(text) / 3)}

        rows = [trial(row["query_id"], row["project"], row["query"], row["relevant_fixture_ids"], row["forbidden_fixture_ids"]) for row in corpus["queries"]]
        development = [trial("development-%02d" % (n + 1), project, query, relevant,
                         [row["fixture_id"] for row in corpus["memories"] if row["project"] != project or row["state"] != "active"])
                   for n, (project, query, relevant) in enumerate(DEVELOPMENT_PARAPHRASES)]
        independent_bytes = INDEPENDENT.read_bytes()
        require(sha256(independent_bytes).hexdigest() == INDEPENDENT_SHA256, "Independent paraphrases changed after freezing")
        independent = [trial(row["query_id"], row["project"], row["query"], row["relevant_fixture_ids"],
                             [memory["fixture_id"] for memory in corpus["memories"] if memory["project"] != row["project"] or memory["state"] != "active"])
                       for row in json.loads(independent_bytes)["queries"]]
        metrics = scores(rows)
        report = {"suite": "memory_retrieval_frozen_corpus", "passed": False,
                  "binary_sha256": sha256(binary.read_bytes()).hexdigest(), "frozen_corpus_sha256": sha256(corpus_bytes).hexdigest(),
                  "metrics": metrics, "alpha_metrics": scores([row for row in rows if row["project"] == "alpha"]),
                  "beta_metrics": scores([row for row in rows if row["project"] == "beta"]),
                  "queries": rows,
                  "development_paraphrases": {"metrics": scores(development), "queries": development, "used_for_tuning": True,
                      "historical_initial_scores": {"macro_recall_at_5_positive": 0.0, "micro_recall_at_5": 0.0},
                      "historical_artifacts_preserved": "target/memory-phase5/provisional-aa71d0be/corpus-v2"},
                  "independent_paraphrases": {"metrics": scores(independent), "queries": independent, "used_for_tuning": False,
                      "frozen_sha256": INDEPENDENT_SHA256},
                  "model_inference": False, "precision_surface": "actual hook stdout additionalContext; native wire tested separately",
                  "limitations": ["Recall reports 26 positive queries (24 alpha, 2 beta), all-30 and micro conventions explicitly.",
                                  "The initial eight paraphrases became development data after their aggregate result informed a general ranking change; a separate frozen set is reported independently.",
                                  "Characters/3 is approximate, not provider usage or billing."]}
        report["passed"] = (metrics["macro_recall_at_5_positive"] >= corpus["metrics"]["recall_at_5_minimum"] and
                            metrics["injected_precision_micro"] is not None and metrics["injected_precision_micro"] >= corpus["metrics"]["injected_precision_minimum"] and
                            metrics["empty_queries_with_injection"] == 0 and metrics["forbidden_retrievals"] == 0 and metrics["forbidden_injections"] == 0)
        (base / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        require(report["passed"], "Frozen retrieval/context acceptance did not pass; see result.json")
        return report
    finally:
        clean = {}
        for name in projects:
            value = worker_state(call(name, "worker", "stop"))
            require(not value["running"] and not value["lock_held"], "Corpus worker did not stop")
            clean[name] = value
        (base / "cleanup.json").write_text(json.dumps(clean, indent=2), encoding="utf-8")
        (base / "commands.json").write_text(json.dumps(command_log, indent=2), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("--artifacts", required=True, type=Path)
    args = parser.parse_args()
    args.artifacts.mkdir(parents=True, exist_ok=False)
    report = evaluate(args.binary.resolve(strict=True), args.artifacts.resolve())
    print(json.dumps({"passed": report["passed"], "metrics": report["metrics"], "development": report["development_paraphrases"]["metrics"],
                      "independent": report["independent_paraphrases"]["metrics"]}, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
