"""Export synthetic schema-5 memories using the preserved 0.9.0 executable."""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[2]
EXPECTED_BINARY = "5dc9a0b3b03ef3742151b14fe098eee79081f69c22493aa6d6b3d57054e24ac2"


def create(binary, output, evidence):
    if sha256(binary.read_bytes()).hexdigest() != EXPECTED_BINARY:
        raise ValueError("The preserved 0.9.0 executable is required")
    if output.exists() or evidence.exists():
        raise FileExistsError("Fixture and evidence destinations must be new")
    output.parent.mkdir(parents=True, exist_ok=True)
    evidence.parent.mkdir(parents=True, exist_ok=True)
    transcript = []
    with tempfile.TemporaryDirectory(prefix="memory-v5-fixture-") as temporary:
        base = Path(temporary)
        project, db, home = base / "project", base / "memory.sqlite3", base / "codex-home"
        project.mkdir()
        home.mkdir()
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("CODEX_", "CDX_MEM_", "GIT_"))}
        env.update(CODEX_HOME=str(home), CDX_MEM_CAPTURE="0",
                   GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        subprocess.run(["git", "-c", "init.templateDir=", "init", "-q", str(project)],
                       env=env, check=True, capture_output=True)
        subprocess.run(["git", "-C", str(project), "symbolic-ref", "HEAD",
                        "refs/heads/fixture/legacy"], env=env, check=True, capture_output=True)

        def save(payload):
            command = [str(binary), "--db", str(db), "--project", str(project), "save"]
            done = subprocess.run(command, input=json.dumps(payload), env=env,
                                  text=True, capture_output=True, timeout=30)
            if done.returncode:
                raise RuntimeError(done.stderr)
            response = json.loads(done.stdout)
            transcript.append({"command": command, "input": payload, "exit_code": done.returncode,
                               "memory_id": response["memory"]["id"]})
            return response["memory"]

        shared = save({"scope": "project", "kind": "decision",
                       "title": "Fixture SQLite storage", "text": "SQLite stores local project knowledge.",
                       "files": ["src/storage.rs"], "concepts": ["fixture-storage"],
                       "source": {"session_id": "fixture-shared", "evidence": "Synthetic approved storage decision"}})
        branch = save({"scope": "branch", "kind": "constraint",
                       "title": "Fixture branch migration", "text": "The branch migration depends on SQLite storage.",
                       "files": ["src/migrate.rs"], "concepts": ["fixture-migration"],
                       "relations": [{"memory_id": shared["id"], "kind": "depends_on"}],
                       "source": {"session_id": "fixture-branch", "evidence": "Synthetic branch constraint"}})
        assert shared["branch"] is None and branch["branch"] == "fixture/legacy"
        with closing(sqlite3.connect(db)) as source, closing(sqlite3.connect(output)) as destination:
            assert source.execute("PRAGMA user_version").fetchone()[0] == 5
            assert source.execute("SELECT COUNT(*) FROM memories").fetchone()[0] == 2
            assert source.execute("SELECT COUNT(*) FROM graph_relations").fetchone()[0] == 1
            assert source.execute("SELECT COUNT(*) FROM lifecycle_clients").fetchone()[0] == 0
            source.backup(destination)
        result = {"fixture": str(output), "fixture_sha256": sha256(output.read_bytes()).hexdigest(),
                  "binary": str(binary), "binary_sha256": EXPECTED_BINARY, "schema": 5,
                  "source_commit": "fe1148bbde580325e35d1c29aafd06bc56f037a4246aa0857b9418cdeaf964bf",
                  "memories": 2, "relations": 1, "shared_id": shared["id"], "branch_id": branch["id"],
                  "synthetic_only": True, "global_profile_accessed": False,
                  "native_migration_attempted": False, "commands": transcript}
        evidence.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
        print(json.dumps({key: result[key] for key in
                          ("fixture", "fixture_sha256", "schema", "memories", "relations")}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--evidence", required=True, type=Path)
    args = parser.parse_args()
    create(args.binary.resolve(strict=True), args.output.resolve(), args.evidence.resolve())
