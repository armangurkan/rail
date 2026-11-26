"""Real GEPA process, local synthetic exchange and network-free recorded replay."""

import contextlib
import json
import os
import subprocess
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory

from scripts.gepa_qualification.study import MODEL, compact, digest, strict_json
from scripts.gepa_qualification.tests.test_qualification import sample
from scripts.gepa_qualification.transport import RESOURCES

ROOT = Path(__file__).resolve().parents[3]
REFLECTOR = "fictional-reflector-v1"
PROPOSAL = "Read the final stated crate color and evaluate only the saved criterion."


@contextlib.contextmanager
def local_provider(*, wrong_control=False, unbounded=False):
    calls = []

    def admit(envelope, usage):
        # HTTPServer is single-threaded. Persist each admitted model call before responding.
        with journal.open("a+b") as target:
            target.seek(0)
            prior = [strict_json(row) for row in target if row.strip()]
            prior = [row for row in prior if row["run_id"] == envelope["run_id"]]
            limits = envelope["run_limits"]
            if any(
                row["sequence"] == envelope["sequence"] or row["limits"] != limits
                for row in prior
            ):
                return False
            if len(prior) + 1 > limits["attempts"] or any(
                sum(row["usage"][k] for row in prior) + usage[k] > limits[k]
                for k in RESOURCES
            ):
                return False
            target.write(
                compact(
                    {
                        "run_id": envelope["run_id"],
                        "sequence": envelope["sequence"],
                        "limits": limits,
                        "usage": usage,
                    }
                )
                + b"\n"
            )
            target.flush()
            os.fsync(target.fileno())
            return True

    class Handler(BaseHTTPRequestHandler):
        def reply(self, data):
            payload = compact(data)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def do_GET(self):
            self.reply(
                {
                    "protocol": "rail-gepa-bounded-v1",
                    "one_attempt_per_post": not unbounded,
                    "durable_run_limits_and_attempt_ids": True,
                    "guaranteed_before_dispatch": list(RESOURCES),
                    "models": {"jev": MODEL, "reflect": REFLECTOR},
                }
            )

        def do_POST(self):
            envelope = strict_json(self.rfile.read(int(self.headers["Content-Length"])))
            p = envelope["payload"]
            usage = {"input_tokens": 42, "output_tokens": 10, "cost_microusd": 0}
            if any(usage[k] > envelope["max_usage"][k] for k in RESOURCES):
                self.send_error(400)
                return
            if not admit(envelope, usage):
                self.send_error(409)
                return
            calls.append(envelope)
            if envelope["operation"] == "reflect":
                self.reply(
                    {
                        "result": {"model": REFLECTOR, "context_rule": PROPOSAL},
                        "usage": usage,
                    }
                )
                return
            answers = {}
            is_control = p["state"]["messages"][0]["subject"] == "Crate color"
            for key, q in p["questions"].items():
                instruction = q["instructions"]
                if is_control and wrong_control:
                    score = 0.5
                elif instruction["context_rule"] == PROPOSAL or is_control:
                    score = 0.95 if "teal" in instruction["criterion"] else 0.05
                else:
                    score = 0.95
                answers[key] = {"type": "noul", "noul": score}
            self.reply(
                {
                    "result": {
                        "model": MODEL,
                        "answers": answers,
                        "usage": {
                            "input_tokens": usage["input_tokens"],
                            "output_tokens": usage["output_tokens"],
                        },
                    },
                    "usage": usage,
                }
            )

        def log_message(self, *unused):
            return

    with TemporaryDirectory() as temp, HTTPServer(("127.0.0.1", 0), Handler) as server:
        journal = Path(temp) / "admission.jsonl"
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/bounded", calls
        finally:
            server.shutdown()
            worker.join()


def inputs(root):
    paths = [root / "development.jsonl", root / "selection.jsonl"]
    for path in paths:
        rows = [sample(path.stem, i) for i in range(3)]
        path.write_bytes(b"".join(compact(row) + b"\n" for row in rows))
    cap = {"input_tokens": 100, "output_tokens": 20, "cost_microusd": 0}
    protocol = {
        "schema_version": 1,
        "model": MODEL,
        "reflection_model": REFLECTOR,
        "run_id": "offline-integration-v1",
        "development_sha256": digest(paths[0].read_bytes()),
        "selection_sha256": digest(paths[1].read_bytes()),
        "limits": {
            "attempts": 70,
            "input_tokens": 7000,
            "output_tokens": 1400,
            "cost_microusd": 0,
        },
        "per_call": {"jev": dict(cap), "reflect": dict(cap)},
        "optimizer": {
            "max_metric_calls": 32,
            "max_proposals": 1,
            "minibatch": 2,
            "seed": 17,
        },
        "thresholds": [[0.3, 0.7]],
        "max_extra_important_misses": 0,
    }
    protocol_path = root / "protocol.json"
    protocol_path.write_bytes(compact(protocol))
    return [
        "--development",
        str(paths[0]),
        "--selection",
        str(paths[1]),
        "--protocol",
        str(protocol_path),
    ]


def cli(args, out, *mode):
    return subprocess.run(
        [
            sys.executable,
            "-B",
            "-m",
            "scripts.gepa_qualification",
            *args,
            "--out",
            str(out),
            *mode,
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )


class CliTests(unittest.TestCase):
    def test_gepa_and_exact_recorded_replay(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            args = inputs(root)
            out = root / "first"
            with local_provider() as (url, calls):
                config = root / "loopback.json"
                config.write_bytes(compact({"url": url}))
                proc = cli(args, out, "--loopback-config", str(config))
                count = len(calls)
                duplicate = cli(
                    args, root / "duplicate", "--loopback-config", str(config)
                )
                self.assertNotEqual(duplicate.returncode, 0)
                self.assertEqual(len(calls), count)
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            roles = [x["operation"] for x in calls]
            self.assertEqual(roles[0], "jev")
            self.assertEqual(roles.count("reflect"), 1)
            reflection = next(x for x in calls if x["operation"] == "reflect")
            self.assertIn("development shipping", json.dumps(reflection))
            self.assertNotIn("selection shipping", json.dumps(reflection))
            self.assertTrue(
                all(
                    set(x["payload"]) == {"model", "state", "questions"}
                    for x in calls
                    if x["operation"] == "jev"
                )
            )
            freeze = strict_json((out / "freeze.json").read_bytes())
            self.assertEqual(freeze["source_arm"], "gepa")
            self.assertEqual(freeze["template"]["context_rule"], PROPOSAL)
            self.assertTrue(freeze["requires_independent_blind_evaluation"])
            arms = strict_json((out / "arms.json").read_bytes())
            self.assertEqual(set(arms["arms"]), {"current", "handwritten", "gepa"})
            self.assertFalse(arms["optimization"]["best_is_seed"])
            replay = root / "replay"
            proc = cli(args, replay, "--replay", str(out / "responses.jsonl"))
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertEqual(
                (out / "freeze.json").read_bytes(),
                (replay / "freeze.json").read_bytes(),
            )
            self.assertEqual(
                (out / "selection.json").read_bytes(),
                (replay / "selection.json").read_bytes(),
            )
            outcome = strict_json((replay / "outcome.json").read_bytes())
            self.assertEqual(outcome["account"]["new_hosted_requests_from_harness"], 0)
            recording = root / "modified.jsonl"
            recording.write_bytes((out / "responses.jsonl").read_bytes() + b"\n")
            rejected = cli(
                args,
                root / "invalid-replay",
                "--replay",
                str(recording),
                "--replay-sha256",
                outcome["responses_sha256"],
            )
            self.assertNotEqual(rejected.returncode, 0)
            self.assertIn("frozen SHA-256", rejected.stderr)
            preserved = (out / "ledger.jsonl").read_bytes()
            self.assertNotEqual(
                cli(args, out, "--replay", str(out / "responses.jsonl")).returncode, 0
            )
            self.assertEqual((out / "ledger.jsonl").read_bytes(), preserved)

    def test_control_and_incompatible_capabilities_stop_the_cli(self):
        for unbounded in (False, True):
            with self.subTest(unbounded=unbounded), TemporaryDirectory() as temp:
                root = Path(temp)
                args = inputs(root)
                out = root / "run"
                with local_provider(wrong_control=True, unbounded=unbounded) as (
                    url,
                    calls,
                ):
                    config = root / "loopback.json"
                    config.write_bytes(compact({"url": url}))
                    proc = cli(args, out, "--loopback-config", str(config))
                self.assertNotEqual(proc.returncode, 0)
                outcome = strict_json((out / "outcome.json").read_bytes())
                self.assertEqual(
                    outcome["phase"], "bridge_preflight" if unbounded else "control"
                )
                self.assertEqual(len(calls), 0 if unbounded else 1)
                self.assertFalse((out / "freeze.json").exists())
