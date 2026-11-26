"""Use separate arrivals for the ordinary and personalized GEPA objectives."""

import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

from scripts.gepa_qualification import teaching
from scripts.gepa_qualification.optimize import DevelopmentAdapter, candidate, select
from scripts.gepa_qualification.study import CURRENT, StudyError, requests, validate_row
from scripts.gepa_qualification.tests.test_qualification import sample


def pair():
    first, second = sample("teaching", 1), sample("teaching", 2)
    second["teach"] = [
        {
            "case": "prefers-exclusion",
            "split": "teal",
            "earlier": [{"arrival": first["id"], "choice": "exclude"}],
            "expected": "exclude",
        }
    ]
    return first, second


class TeachingTests(unittest.TestCase):
    def test_prior_same_scope_conversation_required_and_labels_stay_off_wire(self):
        first, second = pair()
        wire = list(requests(second, CURRENT))
        validate_row(second)
        self.assertEqual(
            wire,
            list(requests({k: v for k, v in second.items() if k != "teach"}, CURRENT)),
        )
        with self.assertRaisesRegex(StudyError, "distinct earlier arrival"):
            teaching.prepare([second, first], None)
        first["state"]["account_owner"] = "other@control.invalid"
        with self.assertRaisesRegex(StudyError, "crosses an account"):
            teaching.prepare([first, second], None)
        first["state"]["account_owner"] = second["state"]["account_owner"]
        first["judgments"][0]["criterion"] = "A revised split definition"
        with self.assertRaisesRegex(StudyError, "split criterion"):
            teaching.prepare([first, second], None)

    def test_paired_training_scores_and_fallback_use_one_shared_evaluation(self):
        _, row = pair()
        row["judgments"] = row["judgments"][:1]
        row["_teaching"] = [
            {"case": "opposed", "split": "teal", "expected": "exclude", "local": None}
        ]
        observed = [{"id": "teal", "p": 0.9, "expected": "include", "important": False}]
        engine = DevelopmentAdapter(None, "fixture", dict)
        with patch(
            "scripts.gepa_qualification.optimize.classify", return_value=observed
        ) as run:
            cold = engine.evaluate(
                [row], {"context_rule": CURRENT}, capture_traces=True
            )
            row["_teaching"][0]["local"] = "exclude"
            warm = engine.evaluate(
                [row], {"context_rule": CURRENT}, capture_traces=True
            )
        self.assertEqual(run.call_count, 2)
        self.assertEqual((cold["scores"], warm["scores"]), ([0.5], [1.0]))
        self.assertEqual(cold["trajectories"], warm["trajectories"])

    def test_selection_freezes_personal_result_and_preserves_cold_metrics(self):
        _, row = pair()
        row["_teaching"] = [
            {
                "case": "opposed",
                "split": "teal",
                "expected": "exclude",
                "local": "exclude",
            }
        ]
        observations = [
            {"id": "teal", "p": 0.9, "expected": "include", "important": False}
        ]
        config = {
            "thresholds": [[0.3, 0.7]],
            "max_extra_important_misses": 0,
            "selection_sha256": "dataset",
            "teaching_evaluator_sha256": "binary",
        }
        account = SimpleNamespace(by_role={"jev": {"attempts": 0, "input_tokens": 0}})
        with (
            TemporaryDirectory() as tmp,
            patch(
                "scripts.gepa_qualification.optimize.classify",
                return_value=observations,
            ) as run,
        ):
            freeze = select(
                account, [row], {"current": candidate(CURRENT)}, config, Path(tmp)
            )
        self.assertEqual(run.call_count, 1)
        result = freeze["personal_filing"]["selection"]
        self.assertEqual(
            (
                result["cases"],
                result["before_correct"],
                result["after_correct"],
                result["fixed"],
                result["regressed"],
            ),
            (1, 0, 1, 1, 0),
        )
        self.assertEqual(
            freeze["personal_filing"]["teaching_evaluator_sha256"], "binary"
        )
