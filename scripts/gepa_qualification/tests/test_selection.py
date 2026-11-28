"""Regressions for template compatibility, threshold controls and review counts."""

import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from scripts.gepa_qualification.optimize import (
    BASE_THRESHOLDS,
    candidate,
    metrics,
    select,
)
from scripts.gepa_qualification.study import (
    CURRENT,
    HANDWRITTEN,
    MAX_REQUEST,
    MODEL,
    StudyError,
    compact,
    control,
    requests,
    strict_json,
    validate_row,
    wire_id,
)
from scripts.gepa_qualification.tests.test_qualification import Endpoint, allowance
from scripts.gepa_qualification.transport import Account


class SelectionTests(unittest.TestCase):
    def test_template_documents_obey_rust_capacity_and_provenance(self):
        self.assertEqual(candidate(CURRENT)["version"], 1)
        version_map = {"handwritten": 10, "gepa": 11}
        self.assertEqual(candidate(HANDWRITTEN, version_map)["version"], 10)
        optimized = candidate("é" * 256, version_map)
        self.assertEqual(set(optimized), {"version", "task", "context_rule"})
        self.assertEqual(optimized["version"], 11)
        with self.assertRaisesRegex(StudyError, "512-byte"):
            candidate("é" * 256 + "x")

    def test_multiple_confident_errors_count_as_one_arrival_requiring_review(self):
        wrong = [
            {"expected": "include", "important": True, "p": 0.01},
            {"expected": "exclude", "important": False, "p": 0.99},
        ]
        uncertain = [{"expected": "uncertain", "important": False, "p": 0.5}]
        data = [
            {"judgments": wrong},
            {"judgments": uncertain},
            {"judgments": wrong + uncertain},
        ]
        result = metrics(data, *BASE_THRESHOLDS)
        self.assertEqual(result["review_arrivals"], 3)
        self.assertEqual(result["wrong_automatic_arrivals"], 2)
        self.assertEqual(result["abstention_arrivals"], 2)
        self.assertEqual(result["wrong_automatic"], 4)

    def threshold_fixture(self):
        row = control()
        predictions = [0.20, 0.60, 0.80, 0.05]
        expected = ["uncertain", "include", "include", "exclude"]
        row["judgments"] = [
            {
                "id": str(i),
                "criterion": f"Criterion {i}?",
                "expected": label,
                "important": label == "include",
            }
            for i, label in enumerate(expected)
        ]
        endpoint = Endpoint()
        usage = {"input_tokens": 30, "output_tokens": 10}
        endpoint.response = {
            "result": {
                "model": MODEL,
                "answers": {
                    wire_id(str(i)): {"type": "noul", "noul": p}
                    for i, p in enumerate(predictions)
                },
                "usage": usage,
            },
            "usage": {**usage, "cost_microusd": 0},
        }
        return row, endpoint

    def test_threshold_only_gain_keeps_baseline_wording_and_scores_all_arms_equally(
        self,
    ):
        row, endpoint = self.threshold_fixture()
        arms = {
            "current": candidate(CURRENT),
            "handwritten": candidate(HANDWRITTEN),
            "gepa": candidate(CURRENT),
        }
        config = {
            "thresholds": [[0.3, 0.7], [0.15, 0.55]],
            "max_extra_important_misses": 0,
            "selection_sha256": "abc",
        }
        with TemporaryDirectory() as tmp:
            path = Path(tmp)
            setup = allowance()
            setup["limits"]["attempts"] = 3
            with Account(path, setup, endpoint) as account:
                frozen = select(account, [row], arms, config, path)
            report = strict_json((path / "selection.json").read_bytes())
        self.assertEqual(len(report["comparisons"]), 6)
        self.assertEqual(report["fixed_release_baseline"]["wrong_automatic"], 1)
        self.assertEqual(frozen["source_arm"], "current")
        self.assertEqual(frozen["thresholds"], [0.15, 0.55])
        self.assertTrue(frozen["improvement_from_thresholds_only"])
        for record in report["comparisons"]:
            if record["arm"] == "handwritten":
                self.assertFalse(record["packing_safe_for_all_legal_batches"])
            if record["arm"] == "gepa":
                self.assertFalse(record["distinct_wording"])

    def test_first_selection_error_leaves_all_arms_technically_unobserved(self):
        arms = {
            "current": candidate(CURRENT),
            "handwritten": candidate(HANDWRITTEN),
            "gepa": candidate(CURRENT),
        }
        with TemporaryDirectory() as tmp:
            path = Path(tmp)
            with (
                Account(path, allowance(), Endpoint()) as account,
                self.assertRaises(StudyError),
            ):
                select(account, [control()], arms, {}, path)
            incomplete = strict_json((path / "selection-incomplete.json").read_bytes())
            self.assertEqual(
                incomplete["unobserved_arrivals_per_arm"], dict.fromkeys(arms, 1)
            )
            self.assertFalse((path / "selection.json").exists())

    def test_handwritten_wording_adds_a_batch_at_a_legal_rail_boundary(self):
        row = control()
        row["judgments"] = [
            dict(
                row["judgments"][0], id=f"edge-{i}", criterion=f"Q{i:02} " + "x" * 1996
            )
            for i in range(20)
        ]
        messages = row["state"]["messages"]
        (initial,) = messages
        messages[:] = [dict(initial, position=i, body_text="") for i in range(10)]
        (base,) = requests(row, CURRENT)
        remaining = MAX_REQUEST - len(compact(base))
        for message in messages:
            size = min(remaining, 2048)
            message["body_text"] = "w" * size
            remaining -= size
        self.assertEqual(remaining, 0)
        validate_row(row)
        (base,) = requests(row, CURRENT)
        self.assertEqual(len(compact(base)), MAX_REQUEST)
        self.assertEqual(len(list(requests(row, HANDWRITTEN))), 2)
