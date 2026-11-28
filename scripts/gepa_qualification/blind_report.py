"""Evaluate a frozen question by offline replay or a single bounded bridge capture."""

import argparse
import json
import random
import sys
from collections import Counter, defaultdict
from pathlib import Path

from . import teaching
from .__main__ import validate
from .optimize import BASE_THRESHOLDS, DEFAULT_VERSIONS, candidate, metrics
from .study import (
    CURRENT,
    HANDWRITTEN,
    MODEL,
    StudyError,
    compact,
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
from .transport import RESOURCES, Account, Loopback, Replay, units, write_artifact

# The independent author sealed these before optimization or hosted scoring.
BLIND_SHA = "3652bea2c4ee53a5b5d7b8b595b37a60bde5cd3492d551da5c62264c771e53bb"
CONTROLS_SHA = "378d7752ac8a8da5d9c678d79e000b49cf1ffabdff048896987c3dd2582f8d96"


def verified_bytes(path, expected):
    data = path.read_bytes()
    if digest(data) != expected:
        raise StudyError(f"digest mismatch for {path.name}")
    return data


def beats_reference(candidate_metrics, reference):
    return (
        candidate_metrics["automatic"] == reference["automatic"]
        and candidate_metrics["wrong_automatic"] < reference["wrong_automatic"]
        and candidate_metrics["missed_important"] <= reference["missed_important"]
    )


def improves_paired(shared, reference, taught, reference_taught):
    """Require fewer errors on one objective while protecting both."""
    return (
        shared["automatic"] == reference["automatic"]
        and shared["missed_important"] <= reference["missed_important"]
        and shared["wrong_automatic"] <= reference["wrong_automatic"]
        and taught["cases"] == reference_taught["cases"] > 0
        and taught["automatic"] == reference_taught["automatic"]
        and taught["wrong_automatic"] <= reference_taught["wrong_automatic"]
        and taught["wrong_includes"] <= reference_taught["wrong_includes"]
        and taught["missed_important"] <= reference_taught["missed_important"]
        and (
            shared["wrong_automatic"] < reference["wrong_automatic"]
            or taught["wrong_automatic"] < reference_taught["wrong_automatic"]
        )
    )


def reference_labels(rows, arrival_key):
    return [
        (
            row[arrival_key],
            [(j["id"], j["expected"], j["important"]) for j in row["judgments"]],
        )
        for row in rows
    ]


def verified_observations(report, templates, selection):
    observations = report["observations"]
    missing = units(report["unobserved_arrivals_per_arm"], templates)
    if set(observations) != set(templates) or any(missing.values()):
        raise StudyError("incomplete selection observations")

    expected = compact(reference_labels(selection, "id"))
    for arm in observations.values():
        rows = arm["rows"]
        if compact(reference_labels(rows, "arrival")) != expected:
            raise StudyError("unpaired selection observations")
        usage = units(arm["jev_usage"], ("attempts", *RESOURCES))
        if usage["attempts"] < len(selection):
            raise StudyError("selection has fewer requests than scored arrivals")
        for row in rows:
            for item in row["judgments"]:
                probability = item.get("p")
                if type(probability) not in (float, int) or not 0 <= probability <= 1:
                    raise StudyError("invalid selection probability")
    return observations


def verify_selection_report(directory, freeze, templates, selection):
    report_hash = freeze.get("selection_report_sha256")
    if not report_hash:
        raise StudyError(
            "freeze lacks a verified selection report; replay the saved responses"
        )
    report = strict_json(verified_bytes(directory / "selection.json", report_hash))
    observations = verified_observations(report, templates, selection)
    measured = {
        name: metrics(arm["rows"], *BASE_THRESHOLDS)
        for name, arm in observations.items()
    }
    if "personal_filing" in freeze:
        cases = [r.get("_teaching", []) for r in selection]
        for arm in observations.values():
            if [r.get("teaching", []) for r in arm["rows"]] != cases:
                raise StudyError(
                    "selection teaching observations differ from the frozen evaluator"
                )
        taught = {
            name: teaching.measurements(arm["rows"], *BASE_THRESHOLDS)
            for name, arm in observations.items()
        }
        if freeze["personal_filing"]["selection"] != taught["gepa"] or not all(
            improves_paired(
                measured["gepa"], measured[name], taught["gepa"], taught[name]
            )
            for name in ("current", "handwritten")
        ):
            raise StudyError(
                "paired selection did not beat both comparators at equal coverage"
            )
    elif not all(
        beats_reference(measured["gepa"], measured[name])
        for name in ("current", "handwritten")
    ):
        raise StudyError(
            "selection did not beat both fixed comparators at equal coverage"
        )
    baseline = observations["current"]["jev_usage"]
    proposed = observations["gepa"]["jev_usage"]
    if any(proposed[k] > baseline[k] for k in ("attempts", "input_tokens")) or len(
        compact(templates["gepa"]["context_rule"])
    ) > len(compact(CURRENT)):
        raise StudyError("selected wording exceeds Rail's request or input budget")


def frozen_arms(directory, freeze_sha, protocol, protocol_sha, selection):
    freeze = strict_json(verified_bytes(directory / "freeze.json", freeze_sha))
    outcome = strict_json((directory / "outcome.json").read_bytes())
    if (
        outcome.get("status") != "selected"
        or outcome.get("freeze_sha256") != freeze_sha
        or outcome.get("protocol_sha256") != protocol_sha
        or freeze.get("protocol_sha256") != protocol_sha
        or freeze.get("selection_sha256") != protocol["selection_sha256"]
        or freeze.get("model") != MODEL
        or freeze.get("source_arm") != "gepa"
        or freeze.get("thresholds") != list(BASE_THRESHOLDS)
        or freeze.get("wording_changed") is not True
    ):
        raise StudyError(
            "a selected, frozen GEPA wording at the release thresholds is required"
        )
    arms = strict_json((directory / "arms.json").read_bytes())["arms"]
    if set(arms) != {"current", "handwritten", "gepa"} or freeze.get(
        "fixed_threshold_comparison"
    ) != {"thresholds": list(BASE_THRESHOLDS), "arms": arms}:
        raise StudyError("incomplete frozen comparison")
    templates = {name: record["template"] for name, record in arms.items()}
    if freeze.get("personal_filing", {}).get(
        "teaching_evaluator_sha256"
    ) != protocol.get("teaching_evaluator_sha256"):
        raise StudyError("freeze and protocol disagree on the teaching evaluator")
    versions = protocol.get("template_versions", DEFAULT_VERSIONS)
    if (
        templates["current"] != candidate(CURRENT)
        or templates["handwritten"] != candidate(HANDWRITTEN, versions)
        or templates["gepa"] != freeze.get("template")
        or templates["gepa"] != candidate(templates["gepa"]["context_rule"], versions)
        or templates["gepa"]["context_rule"] in (CURRENT, HANDWRITTEN)
        or any(
            digest(compact(t)) != arms[name]["sha256"] for name, t in templates.items()
        )
        or arms["gepa"]["sha256"] != freeze.get("template_sha256")
    ):
        raise StudyError("frozen template identity or wording differs")
    verify_selection_report(directory, freeze, templates, selection)
    return templates, outcome


def capture(directory, original, protocol, outcome, bridge, rows, arms):
    account = Account(directory, protocol, bridge)
    account.continue_settled(original, outcome)
    previous_attempts = account.totals["attempts"]
    bridge.preflight(protocol["reflection_model"])
    with account:
        for name in ("current", "handwritten", "gepa"):
            for row in rows:
                for request in requests(row, arms[name]["context_rule"]):
                    raw = account.call("jev", request)
                    valid_answers(raw, request["questions"])
    bridge.finish()
    recording = directory / "responses.jsonl"
    write_artifact(directory / "account.json", account.summary())
    return (
        recording,
        digest(recording.read_bytes()),
        account.totals["attempts"] - previous_attempts,
    )


def replay_arm(replay, rows, template):
    observed = []
    usage = Counter(attempts=0, input_tokens=0, output_tokens=0, cost_microusd=0)
    for row in rows:
        answers = {}
        for request in requests(row, template["context_rule"]):
            request_sha = digest(compact({"operation": "jev", "payload": request}))
            reply = replay.execute({"request_sha256": request_sha})
            if not isinstance(reply, dict) or set(reply) != {"result", "usage"}:
                raise StudyError("recording lacks the Jev result or its usage")
            amounts = units(reply["usage"], RESOURCES)
            raw = reply["result"]
            scores = valid_answers(raw, request["questions"])
            tokens = raw.get("usage", {})
            if any(
                type(tokens.get(k)) is not int or tokens[k] != amounts[k]
                for k in ("input_tokens", "output_tokens")
            ):
                raise StudyError("reported Jev tokens disagree with the recording")
            answers.update(scores)
            usage.update(amounts)
            usage["attempts"] += 1
        judgments = [
            {
                "id": j["id"],
                "expected": j["expected"],
                "important": j["important"],
                "p": answers[wire_id(j["id"])],
            }
            for j in row["judgments"]
        ]
        observed.append(
            {"arrival": row["id"], "family": row["family"], "judgments": judgments}
        )
        if "_teaching" in row:
            observed[-1]["teaching"] = row["_teaching"]
    return observed, dict(usage)


def paired_interval(baseline, alternative, draws=10_000, *, after_teaching=False):
    """Percentile interval for the difference in wrong filings per judgment, clustered by family."""
    grouped = defaultdict(lambda: [0, 0])
    for left, right in zip(baseline, alternative, strict=True):
        if left["arrival"] != right["arrival"] or left["family"] != right["family"]:
            raise StudyError("unpaired blind observations")
        measure = teaching.measurements if after_teaching else metrics
        scores = [measure([row], *BASE_THRESHOLDS) for row in (left, right)]
        count = scores[0]["cases" if after_teaching else "judgments"]
        if not count:
            continue
        group = grouped[left["family"]]
        group[0] += scores[1]["wrong_automatic"] - scores[0]["wrong_automatic"]
        group[1] += count
    if len(grouped) < 2:
        raise StudyError(
            "at least two independent families are needed for the paired interval"
        )
    strata = [grouped[f] for f in sorted(grouped)]
    rng = random.Random(7)
    samples = []
    for _ in range(draws):
        sampled = rng.choices(strata, k=len(strata))
        samples.append(sum(delta for delta, _ in sampled) / sum(n for _, n in sampled))
    samples.sort()
    return [samples[int(q * (draws - 1))] for q in (0.025, 0.975)]


def pair_checks(observations, controls):
    labels = {
        (row["arrival"], wire_id(j["id"])): (
            decision(j["p"], *BASE_THRESHOLDS),
            j["expected"],
        )
        for row in observations
        for j in row["judgments"]
    }
    result = defaultdict(lambda: {"pairs": 0, "both_sides_correct": 0})
    for pair in controls["pairs"]:
        if not pair["questions"]:
            raise StudyError("empty pair control")
        matches = []
        for question in pair["questions"]:
            for side in ("left", "right"):
                actual, expected = labels[(pair[side], wire_id(question[side]))]
                matches.append(actual == expected)
        group = result[pair["relation"]]
        group["pairs"] += 1
        group["both_sides_correct"] += int(all(matches))
    return dict(result)


def verify_public_study(args, evaluator):
    protocol_bytes = args.protocol.read_bytes()
    protocol = strict_json(protocol_bytes)
    validate(protocol)
    selection = corpus(args.selection, protocol["selection_sha256"])
    teaching.verify_evaluator(protocol, evaluator)
    teaching.prepare(selection, evaluator)
    holdout = protocol.get("teaching_holdout")
    if evaluator is not None and holdout is None:
        raise StudyError(
            "independent paired scoring needs a preregistered teaching holdout"
        )
    arms, outcome = frozen_arms(
        args.run_dir, args.freeze_sha256, protocol, digest(protocol_bytes), selection
    )
    return protocol, selection, arms, outcome


def blind_bridge(args):
    if args.loopback_config is not None:
        if args.recording is not None or args.recording_sha256 is not None:
            raise StudyError("capture and replay are separate modes")
        return Loopback.configured(args.loopback_config)
    if args.recording is None or args.recording_sha256 is None:
        raise StudyError(
            "offline blind replay needs the recording and its frozen SHA-256"
        )
    return None


def sealed_inputs(args, holdout, public_rows, evaluator):
    corpus_sha = holdout["corpus_sha256"] if holdout else BLIND_SHA
    controls_sha = holdout["controls_sha256"] if holdout else CONTROLS_SHA
    sealed = verified_bytes(args.corpus, corpus_sha)
    rows = [validate_row(strict_json(line)) for line in sealed.splitlines()]
    controls = strict_json(verified_bytes(args.controls, controls_sha))
    if not rows or len({r["id"] for r in rows}) != len(rows):
        raise StudyError("empty blind partition or duplicate arrivals")
    disjoint(public_rows, rows)
    if evaluator is not None and not teaching.prepare(rows, evaluator):
        raise StudyError("the sealed teaching holdout contains no teaching cases")
    return (
        rows,
        controls,
        {"corpus_sha256": corpus_sha, "controls_sha256": controls_sha},
    )


def score_recording(replay, rows, controls, arms, paired):
    findings, observed = {}, {}
    for name in ("current", "handwritten", "gepa"):
        sample, usage = replay_arm(replay, rows, arms[name])
        observed[name] = sample
        families = defaultdict(list)
        for row in sample:
            families[row["family"]].append(row)
        findings[name] = {
            "metrics": metrics(sample, *BASE_THRESHOLDS),
            "recorded_usage": usage,
            "family_metrics": {
                f: metrics(group, *BASE_THRESHOLDS) for f, group in families.items()
            },
            "paired_controls": pair_checks(sample, controls),
        }
        if paired:
            findings[name]["personal_filing"] = teaching.measurements(
                sample, *BASE_THRESHOLDS
            )
    replay.finish()
    return findings, observed


def comparison_report(findings, observed, evaluator_sha):
    interval = paired_interval(observed["current"], observed["gepa"])
    result = findings["gepa"]["metrics"]
    baseline_usage = findings["current"]["recorded_usage"]
    candidate_usage = findings["gepa"]["recorded_usage"]
    report = {
        "arms": findings,
        "paired_error_rate_delta_95pct": interval,
        "recorded_quality_gate": all(
            beats_reference(result, findings[name]["metrics"])
            for name in ("current", "handwritten")
        )
        and interval[1] < 0,
        "recorded_request_and_input_token_gate": all(
            candidate_usage[k] <= baseline_usage[k]
            for k in ("attempts", "input_tokens")
        ),
        "production_scheduler_and_representative_review_rate": "unmeasured",
    }
    if evaluator_sha is not None:
        taught = findings["gepa"]["personal_filing"]
        taught_interval = paired_interval(
            observed["current"], observed["gepa"], after_teaching=True
        )
        report["paired_personal_error_rate_delta_95pct"] = taught_interval
        report["teaching_evaluator_sha256"] = evaluator_sha
        report["recorded_quality_gate"] = all(
            improves_paired(
                result,
                findings[name]["metrics"],
                taught,
                findings[name]["personal_filing"],
            )
            for name in ("current", "handwritten")
        ) and (interval[1] < 0 or taught_interval[1] < 0)
    return report


def run(args):
    evaluator = getattr(args, "teach_evaluator", None)
    protocol, selection, arms, outcome = verify_public_study(args, evaluator)
    bridge = blind_bridge(args)
    development = corpus(args.development, protocol["development_sha256"])
    directory = args.run_dir / "blind-report"
    # Create the single-use record before opening any sealed labels, including on failure.
    directory.mkdir(mode=0o700)
    try:
        rows, controls, pins = sealed_inputs(
            args, protocol.get("teaching_holdout"), development + selection, evaluator
        )
        if bridge is None:
            recording, recording_sha, dispatches = (
                args.recording,
                args.recording_sha256,
                0,
            )
        else:
            recording, recording_sha, dispatches = capture(
                directory, args.run_dir, protocol, outcome, bridge, rows, arms
            )
        findings, observed = score_recording(
            Replay(recording, recording_sha),
            rows,
            controls,
            arms,
            evaluator is not None,
        )
        report = {
            "mode": "offline_replay" if bridge is None else "bounded_bridge_capture",
            "new_hosted_requests": 0 if bridge is None else None,
            "new_bridge_dispatches": dispatches,
            "freeze_sha256": args.freeze_sha256,
            "recording_sha256": recording_sha,
            **pins,
            **comparison_report(
                findings, observed, protocol.get("teaching_evaluator_sha256")
            ),
        }
        write_artifact(directory / "report.json", report)
    except (ValueError, KeyError, OSError, TypeError) as error:
        write_artifact(
            directory / "stopped.json",
            {"error_type": type(error).__name__, "freeze_sha256": args.freeze_sha256},
        )
        raise
    return directory / "report.json"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in (
        "run-dir",
        "protocol",
        "development",
        "selection",
        "corpus",
        "controls",
    ):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--freeze-sha256", required=True)
    parser.add_argument("--teach-evaluator", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--recording", type=Path)
    mode.add_argument("--loopback-config", type=Path)
    parser.add_argument("--recording-sha256")
    try:
        path = run(parser.parse_args())
    except (ValueError, KeyError, OSError, TypeError) as error:
        print(f"Blind scoring stopped: {error}", file=sys.stderr)
        return 1
    print(json.dumps({"report": str(path)}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
