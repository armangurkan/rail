"""Offline unit checks for request parity, data boundaries and accounting."""

import copy
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from scripts.gepa_qualification.optimize import (
    BASE_THRESHOLDS,
    classify,
    metrics,
    synthetic_control,
)
from scripts.gepa_qualification.study import (
    CURRENT,
    MODEL,
    StudyError,
    compact,
    control,
    corpus,
    decision,
    digest,
    disjoint,
    requests,
    strict_json,
    valid_answers,
    validate_row,
    wire_id,
)
from scripts.gepa_qualification.transport import (
    RESOURCES,
    Account,
    Loopback,
    Replay,
)


class Endpoint:
    mode = "unit_test"

    def __init__(self):
        self.calls = []
        self.response = None

    def execute(self, request):
        self.calls.append(request)
        return self.response


def allowance(**updates):
    caps = {"input_tokens": 280, "output_tokens": 20, "cost_microusd": 2}
    return {
        "run_id": "unit-test",
        "limits": {
            "attempts": 2,
            "input_tokens": 560,
            "output_tokens": 40,
            "cost_microusd": 4,
        },
        "per_call": {"jev": dict(caps), "reflect": dict(caps)},
        **updates,
    }


def sample(role, index):
    row = control()
    row.update(
        id=f"{role}-{index}", family=f"{role}-shipping", sender=f"ship@{role}.invalid"
    )
    row["state"]["messages"][0].update(
        {"from": row["sender"], "subject": f"{role} shipping {index}"}
    )
    return row


class StudyTests(unittest.TestCase):
    def test_baseline_matches_rail_request_fixture(self):
        fixture = (
            Path(__file__).resolve().parents[3]
            / "docs/jev-split-inboxes/fixtures/request.json"
        )
        rust = strict_json(fixture.read_bytes())
        row = {
            "state": rust["state"],
            "judgments": [
                {"id": key, "criterion": question["instructions"]["criterion"]}
                for key, question in rust["questions"].items()
            ],
        }
        self.assertEqual(list(requests(row, CURRENT)), [rust])

    def test_normalized_criterion_and_label_isolation(self):
        row = control()
        row["judgments"][0]["criterion"] = "  Is the shipping crate teal? "
        (result,) = requests(row, CURRENT)
        self.assertEqual(set(result), {"model", "state", "questions"})
        self.assertEqual(
            result["questions"][wire_id("teal")]["instructions"]["criterion"],
            "Is the shipping crate teal?",
        )
        changed = copy.deepcopy(row)
        for item in changed["judgments"]:
            item.update(expected="uncertain", important=True)
        self.assertEqual(result, next(requests(changed, CURRENT)))

    def test_packing_keeps_all_questions_once_and_respects_escaped_size(self):
        row = control()
        row["judgments"] = [
            dict(row["judgments"][0], id=f"q-{i}", criterion='"' * 2000)
            for i in range(20)
        ]
        batches = list(requests(validate_row(row), "x" * 1500))
        self.assertGreater(len(batches), 1)
        self.assertTrue(all(len(compact(batch)) <= 60 * 1024 for batch in batches))
        keys = [k for batch in batches for k in batch["questions"]]
        self.assertEqual(keys, sorted({wire_id(j["id"]) for j in row["judgments"]}))

    def test_disjoint_uses_actual_senders_and_states(self):
        dev, val = sample("development", 0), sample("selection", 0)
        disjoint([dev], [val])
        for key in ("id", "family", "sender", "state"):
            overlap = dict(val, **{key: dev[key]})
            with self.subTest(key=key), self.assertRaises(StudyError):
                disjoint([dev], [overlap])
        val["state"]["messages"][0]["from"] = dev["state"]["messages"][0]["from"]
        with self.assertRaisesRegex(StudyError, "senders"):
            disjoint([dev], [val])

    def test_hash_and_blind_path_barriers(self):
        with TemporaryDirectory() as tmp:
            data = compact(control()) + b"\n"
            path = Path(tmp) / "development.jsonl"
            path.write_bytes(data)
            with self.assertRaisesRegex(StudyError, "SHA-256"):
                corpus(path, "0" * 64)
            path = path.rename(Path(tmp) / "blind.jsonl")
            with self.assertRaisesRegex(StudyError, "blind"):
                corpus(path, digest(data))

    def test_strict_wire_decoding_and_thresholds(self):
        with self.assertRaisesRegex(StudyError, "duplicate"):
            strict_json('{"answers":{},"answers":{}}')
        for p in (True, -0.1, 1.1, "0.5", None, float("nan")):
            with self.subTest(p=p), self.assertRaises(ValueError):
                valid_answers(
                    {"model": MODEL, "answers": {"one": {"type": "noul", "noul": p}}},
                    ["one"],
                )
        self.assertEqual(
            [decision(p, *BASE_THRESHOLDS) for p in (0.29, 0.30, 0.7, 0.71)],
            ["exclude", "uncertain", "uncertain", "include"],
        )

    def test_important_misses_include_abstentions_and_wrong_decisions(self):
        judgments = [
            {"expected": "include", "important": True, "p": 0.5},
            {"expected": "include", "important": True, "p": 0.1},
            {"expected": "uncertain", "important": False, "p": 0.9},
        ]
        counts = metrics([{"judgments": judgments}], *BASE_THRESHOLDS)
        self.assertEqual(
            [
                counts[k]
                for k in (
                    "automatic",
                    "wrong_automatic",
                    "wrong_includes",
                    "important_includes",
                    "missed_important",
                    "review_arrivals",
                )
            ],
            [2, 2, 1, 2, 2, 1],
        )


class AccountingTests(unittest.TestCase):
    def test_protocol_cannot_raise_a_preregistered_ceiling(self):
        for field, excess in (
            ("attempts", 257),
            ("input_tokens", 1_500_001),
            ("output_tokens", 110_001),
            ("cost_microusd", 50_000_001),
        ):
            with self.subTest(field=field):
                setup = allowance()
                setup["limits"][field] = excess
                with self.assertRaisesRegex(StudyError, "research ceiling"):
                    Account(None, setup, Endpoint())
        for kind, excess in (("jev", 20_001), ("reflect", 1_000_001)):
            with self.subTest(kind=kind):
                setup = allowance()
                setup["per_call"][kind]["cost_microusd"] = excess
                with self.assertRaisesRegex(StudyError, "per-call ceiling"):
                    Account(None, setup, Endpoint())

    def test_reflection_and_jev_share_every_cap_before_dispatch(self):
        for field in ("attempts", *RESOURCES):
            with self.subTest(field=field), TemporaryDirectory() as tmp:
                endpoint = Endpoint()
                setup = allowance()
                per_call = setup["per_call"]["reflect"]
                setup["limits"][field] = 1 if field == "attempts" else per_call[field]
                endpoint.response = {
                    "result": {"model": "reflect", "context_rule": "A"},
                    "usage": per_call,
                }
                with Account(Path(tmp), setup, endpoint) as account:
                    account.call("reflect", {"model": "reflect"})
                    with self.assertRaisesRegex(StudyError, "reservation"):
                        account.call("jev", {"model": MODEL})
                    self.assertEqual(
                        account.summary()["by_operation"]["reflect"]["attempts"], 1
                    )
                    self.assertEqual(len(endpoint.calls), 1)

    def test_unknown_or_excess_usage_consumes_attempt_and_stops(self):
        for invalid in (
            {},
            {"input_tokens": 99, "output_tokens": 10, "cost_microusd": None},
            {"input_tokens": 281, "output_tokens": 10, "cost_microusd": 1},
        ):
            with self.subTest(invalid=invalid), TemporaryDirectory() as tmp:
                endpoint = Endpoint()
                endpoint.response = {"result": {}, "usage": invalid}
                with Account(Path(tmp), allowance(), endpoint) as account:
                    with self.assertRaises(StudyError):
                        account.call("reflect", {})
                    with self.assertRaisesRegex(StudyError, "reconciliation"):
                        account.call("jev", {})
                    self.assertEqual(account.totals["attempts"], 1)
                    self.assertIsNotNone(account.pending)
                    events = [
                        strict_json(x)["event"]
                        for x in (Path(tmp) / "ledger.jsonl").read_bytes().splitlines()
                    ]
                    self.assertEqual(events, ["reserved", "outcome_unknown"])

    def test_jev_usage_must_match_own_response(self):
        with TemporaryDirectory() as tmp:
            endpoint = Endpoint()
            endpoint.response = {
                "result": {"usage": {"input_tokens": 1, "output_tokens": 2}},
                "usage": {"input_tokens": 10, "output_tokens": 2, "cost_microusd": 1},
            }
            with Account(Path(tmp), allowance(), endpoint) as account:
                with self.assertRaisesRegex(StudyError, "billing usage"):
                    classify(account, control(), CURRENT)
                self.assertTrue(account.failed)

    def test_failed_synthetic_control_stops_after_one_real_request(self):
        with TemporaryDirectory() as tmp:
            endpoint = Endpoint()
            raw = {
                "model": MODEL,
                "answers": {
                    wire_id(color): {"type": "noul", "noul": 0.5}
                    for color in ("orange", "teal")
                },
                "usage": {"input_tokens": 40, "output_tokens": 10},
            }
            endpoint.response = {
                "result": raw,
                "usage": {**raw["usage"], "cost_microusd": 1},
            }
            with Account(Path(tmp), allowance(), endpoint) as account:
                with self.assertRaisesRegex(StudyError, "synthetic control"):
                    synthetic_control(account)
                self.assertEqual([x["operation"] for x in endpoint.calls], ["jev"])

    def test_bridge_rejects_nonlocal_aliases_and_redirect_destinations(self):
        for url in (
            "https://api.typesafe.ai/v1/systemone",
            "http://localhost:8888",
            "http://127.0.0.1@foreign.test:8888",
            "http://user@127.0.0.1:8000",
            "http://[::1]",
        ):
            with self.subTest(url=url), self.assertRaises(StudyError):
                Loopback(url)
        self.assertEqual(Loopback("http://[::1]:8811/call").path, "/call")

    def test_replay_fails_on_unmatched_or_unused_record(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "recording"
            path.write_bytes(compact({"request_sha256": "aaa", "response": {}}))
            with self.assertRaisesRegex(StudyError, "does not match"):
                Replay(path).execute({"request_sha256": "bbb"})
            with self.assertRaisesRegex(StudyError, "unused"):
                Replay(path).finish()
