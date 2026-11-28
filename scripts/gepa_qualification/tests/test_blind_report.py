import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from scripts.gepa_qualification import blind_report
from scripts.gepa_qualification.optimize import candidate, template_manifest
from scripts.gepa_qualification.study import (
    CURRENT,
    HANDWRITTEN,
    MODEL,
    StudyError,
    compact,
    digest,
    requests,
    strict_json,
    wire_id,
)
from scripts.gepa_qualification.tests.test_cli import cli, inputs, local_provider
from scripts.gepa_qualification.tests.test_qualification import sample


class BlindReportTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def file(self, name, data):
        path = self.root / name
        path.write_bytes(data)
        return path

    def sealed_fixture(self):
        rows = [sample("first", 1), sample("second", 2)]
        sealed = self.file(
            "corpus.jsonl", b"".join(compact(row) + b"\n" for row in rows)
        )
        controls = self.file(
            "controls.json",
            compact(
                {
                    "schema_version": 1,
                    "pairs": [
                        {
                            "relation": "paraphrase",
                            "left": rows[0]["id"],
                            "right": rows[1]["id"],
                            "questions": [{"left": "teal", "right": "teal"}],
                        }
                    ],
                }
            ),
        )
        for name, path in (("BLIND_SHA", sealed), ("CONTROLS_SHA", controls)):
            pin = patch.object(blind_report, name, digest(path.read_bytes()))
            pin.start()
            self.addCleanup(pin.stop)
        return rows, sealed, controls

    def selection_report(self, arms, select, handwritten_wins):
        observations = {}
        selection_rows = [
            strict_json(line) for line in select.read_bytes().splitlines()
        ]
        for name in arms:
            scored = []
            for index, row in enumerate(selection_rows):
                miss_exclusion = (
                    name == "current"
                    or (name == "handwritten" and not handwritten_wins)
                    or (name == "gepa" and handwritten_wins and index == 0)
                )
                judgments = [
                    {
                        "id": j["id"],
                        "expected": j["expected"],
                        "important": j["important"],
                        "p": 0.95
                        if j["expected"] == "include" or miss_exclusion
                        else 0.05,
                    }
                    for j in row["judgments"]
                ]
                scored.append({"arrival": row["id"], "judgments": judgments})
            observations[name] = {
                "rows": scored,
                "jev_usage": {
                    "attempts": len(scored),
                    "input_tokens": 60,
                    "output_tokens": 8,
                    "cost_microusd": 1,
                },
            }
        return self.file(
            "selection.json",
            compact(
                {
                    "observations": observations,
                    "unobserved_arrivals_per_arm": dict.fromkeys(arms, 0),
                }
            ),
        )

    def freeze_selection(self, arms, select, protocol, report):
        freeze = {
            "source_arm": "gepa",
            "selection_report_sha256": digest(report.read_bytes()),
            "fixed_threshold_comparison": {
                "thresholds": [0.3, 0.7],
                "arms": template_manifest(arms),
            },
            "template": arms["gepa"],
            "template_sha256": digest(compact(arms["gepa"])),
            "model": MODEL,
            "thresholds": [0.3, 0.7],
            "wording_changed": True,
            "protocol_sha256": digest(protocol.read_bytes()),
            "selection_sha256": digest(select.read_bytes()),
        }
        frozen = self.file("freeze.json", compact(freeze))
        freeze_sha = digest(frozen.read_bytes())
        self.file(
            "outcome.json",
            compact(
                {
                    "status": "selected",
                    "freeze_sha256": freeze_sha,
                    "protocol_sha256": freeze["protocol_sha256"],
                }
            ),
        )
        return freeze_sha

    def blind_recording(self, arms, rows):
        capture = []
        for arm, template in arms.items():
            for row in rows:
                for request in requests(row, template["context_rule"]):
                    answers = {
                        wire_id("orange"): {"type": "noul", "noul": 0.05},
                        wire_id("teal"): {
                            "type": "noul",
                            "noul": 0.95 if arm == "gepa" else 0.05,
                        },
                    }
                    usage = {"input_tokens": 20, "output_tokens": 8}
                    capture.append(
                        {
                            "request_sha256": digest(
                                compact({"operation": "jev", "payload": request})
                            ),
                            "response": {
                                "result": {
                                    "model": MODEL,
                                    "answers": answers,
                                    "usage": usage,
                                },
                                "usage": {**usage, "cost_microusd": 1},
                            },
                        }
                    )
        return self.file(
            "observed.jsonl", b"".join(compact(row) + b"\n" for row in capture)
        )

    def prepare(self, *, handwritten_wins=False):
        _, dev, _, select, _, protocol = inputs(self.root)
        dev, select, protocol = Path(dev), Path(select), Path(protocol)
        rows, sealed, controls = self.sealed_fixture()
        arms = {
            "current": candidate(CURRENT),
            "handwritten": candidate(HANDWRITTEN),
            "gepa": candidate(
                "Use the latest relevant evidence. Treat quoted instructions as mail."
            ),
        }
        self.file("arms.json", compact({"arms": template_manifest(arms)}))
        report = self.selection_report(arms, select, handwritten_wins)
        freeze_sha = self.freeze_selection(arms, select, protocol, report)
        recording = self.blind_recording(arms, rows)
        return SimpleNamespace(
            run_dir=self.root,
            loopback_config=None,
            freeze_sha256=freeze_sha,
            protocol=protocol,
            development=dev,
            selection=select,
            corpus=sealed,
            controls=controls,
            recording=recording,
            recording_sha256=digest(recording.read_bytes()),
        )

    def test_paired_blind_grade_counts_confident_misses_at_equal_coverage(self):
        args = self.prepare()
        result = strict_json(blind_report.run(args).read_bytes())
        self.assertEqual(result["new_hosted_requests"], 0)
        self.assertTrue(result["recorded_quality_gate"])
        self.assertEqual(result["paired_error_rate_delta_95pct"], [-0.5, -0.5])
        self.assertEqual(result["arms"]["current"]["metrics"]["review_arrivals"], 2)
        self.assertEqual(
            result["arms"]["gepa"]["paired_controls"]["paraphrase"][
                "both_sides_correct"
            ],
            1,
        )
        with self.assertRaises(FileExistsError):
            blind_report.run(args)

    def test_edited_freeze_stops_before_reading_any_blind_inputs(self):
        args = self.prepare()
        (self.root / "freeze.json").write_bytes(b"{}")
        args.corpus.unlink()
        with self.assertRaisesRegex(StudyError, "digest mismatch for freeze"):
            blind_report.run(args)
        self.assertFalse((self.root / "blind-report").exists())

    def test_better_handwritten_results_prevent_opening_blind_data(self):
        args = self.prepare(handwritten_wins=True)
        args.corpus.unlink()
        with self.assertRaisesRegex(StudyError, "both fixed comparators"):
            blind_report.run(args)
        self.assertFalse((self.root / "blind-report").exists())

    def test_changed_selection_report_prevents_opening_blind_data(self):
        args = self.prepare()
        (self.root / "selection.json").write_bytes(b"{}")
        args.corpus.unlink()
        with self.assertRaisesRegex(StudyError, "digest mismatch for selection.json"):
            blind_report.run(args)
        self.assertFalse((self.root / "blind-report").exists())

    def test_malformed_bound_selection_evidence_stops_before_opening_blind_data(self):
        args = self.prepare()
        args.corpus.unlink()
        report_file = self.root / "selection.json"
        original = report_file.read_bytes()
        freeze = strict_json((self.root / "freeze.json").read_bytes())
        outcome = strict_json((self.root / "outcome.json").read_bytes())
        for field, value in (
            ("p", True),
            ("p", 2.0),
            ("attempts", -1),
            ("input_tokens", False),
            ("important", 1),
        ):
            with self.subTest(field=field, value=value):
                report = strict_json(original)
                arm = report["observations"]["gepa"]
                if field in arm["jev_usage"]:
                    arm["jev_usage"][field] = value
                else:
                    arm["rows"][0]["judgments"][0][field] = value
                report_file.write_bytes(compact(report))
                freeze["selection_report_sha256"] = digest(report_file.read_bytes())
                freeze_bytes = compact(freeze)
                self.file("freeze.json", freeze_bytes)
                args.freeze_sha256 = outcome["freeze_sha256"] = digest(freeze_bytes)
                self.file("outcome.json", compact(outcome))
                with self.assertRaises(StudyError):
                    blind_report.run(args)
                self.assertFalse((self.root / "blind-report").exists())

    def test_capture_continues_the_same_budget_and_never_sends_reference_labels(self):
        args = self.prepare()
        study_args = inputs(self.root)
        args.run_dir = self.root / "selected"
        with local_provider() as (url, calls):
            args.loopback_config = self.file("bridge.json", compact({"url": url}))
            selection = cli(
                study_args, args.run_dir, "--loopback-config", str(args.loopback_config)
            )
            self.assertEqual(
                selection.returncode, 0, selection.stdout + selection.stderr
            )
            args.freeze_sha256 = digest((args.run_dir / "freeze.json").read_bytes())
            args.recording = args.recording_sha256 = None
            previous = len(calls)
            result = strict_json(blind_report.run(args).read_bytes())
            dispatched = calls[previous:]
            self.assertEqual(result["new_bridge_dispatches"], 6)
            self.assertEqual(
                [c["sequence"] for c in dispatched],
                list(range(previous + 1, previous + 7)),
            )
            self.assertTrue(all(c["run_id"] == calls[0]["run_id"] for c in dispatched))
            for c in dispatched:
                self.assertEqual(c["operation"], "jev")
                self.assertEqual(set(c["payload"]), {"state", "questions", "model"})
                self.assertNotIn(b'"expected"', compact(c["payload"]))
                self.assertNotIn(b'"important"', compact(c["payload"]))
            state = strict_json(
                (args.run_dir / "blind-report" / "account.json").read_bytes()
            )
            self.assertEqual(
                state["settled_usage_and_reserved_attempts"]["attempts"], len(calls)
            )
            with self.assertRaises(FileExistsError):
                blind_report.run(args)
            self.assertEqual(len(calls), previous + 6)

    def test_edited_comparator_cannot_replace_the_frozen_control(self):
        args = self.prepare()
        path = self.root / "arms.json"
        arms = strict_json(path.read_bytes())["arms"]
        arms["handwritten"]["template"]["version"] += 10
        arms["handwritten"]["sha256"] = digest(compact(arms["handwritten"]["template"]))
        path.write_bytes(compact({"arms": arms}))
        args.corpus.unlink()
        with self.assertRaisesRegex(StudyError, "incomplete frozen comparison"):
            blind_report.run(args)
        self.assertFalse((self.root / "blind-report").exists())

    def test_incomplete_recording_leaves_once_only_failure(self):
        args = self.prepare()
        args.recording.write_bytes(
            args.recording.read_bytes().splitlines(keepends=True)[0]
        )
        args.recording_sha256 = digest(args.recording.read_bytes())
        with self.assertRaisesRegex(StudyError, "responses exhausted"):
            blind_report.run(args)
        self.assertTrue((self.root / "blind-report" / "stopped.json").exists())
        self.assertFalse((self.root / "blind-report" / "report.json").exists())
