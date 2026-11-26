"""Score fictional teaching episodes with Rail's compiled local learner."""

import subprocess

from .study import LABELS, StudyError, compact, decision, digest, nonempty, strict_json


def verify_evaluator(protocol, executable):
    pinned = protocol.get("teaching_evaluator_sha256")
    if (pinned is None) != (executable is None) or (
        executable is not None and digest(executable.read_bytes()) != pinned
    ):
        raise StudyError("teaching evaluator differs from the preregistered binary")


def prepare(rows, executable):
    """A lesson must come from an earlier, different arrival in the same partition."""
    previous = {}
    episodes = []
    cases = []
    names = set()
    for row in rows:
        targets = {j["id"]: j for j in row["judgments"]}
        declared = row.get("teach", [])
        if not isinstance(declared, list) or len(declared) > 128:
            raise StudyError("invalid teaching cases for arrival")
        for case in declared:
            if not isinstance(case, dict) or set(case) != {
                "case",
                "split",
                "earlier",
                "expected",
            }:
                raise StudyError("invalid teaching case fields")
            name = nonempty(case["case"], "teaching case name")
            split = case["split"]
            if name in names or split not in targets or case["expected"] not in LABELS:
                raise StudyError(
                    "duplicate case name, unknown split or invalid personal label"
                )
            names.add(name)
            earlier = case["earlier"]
            if not isinstance(earlier, list) or not 1 <= len(earlier) <= 128:
                raise StudyError("a teaching case needs 1 to 128 earlier choices")
            lessons = []
            used = set()
            for item in earlier:
                if not isinstance(item, dict) or set(item) != {"arrival", "choice"}:
                    raise StudyError("invalid earlier teaching choice fields")
                source_id = item["arrival"]
                if (
                    source_id not in previous
                    or source_id in used
                    or item["choice"] not in {"include", "exclude"}
                ):
                    raise StudyError(
                        "a lesson needs a distinct earlier arrival and an explicit choice"
                    )
                source = previous[source_id]
                if source["state"]["account_owner"] != row["state"][
                    "account_owner"
                ] or not any(
                    j["id"] == split and j["criterion"] == targets[split]["criterion"]
                    for j in source["judgments"]
                ):
                    raise StudyError(
                        "teaching case crosses an account or split criterion"
                    )
                used.add(source_id)
                lessons.append({"state": source["state"], "decision": item["choice"]})
            # The scorer never sees the target's gold label or the evaluation case ID.
            episodes.append(
                compact(
                    {
                        "state": row["state"],
                        "criterion": targets[split]["criterion"],
                        "lessons": lessons,
                    }
                )
            )
            cases.append(
                (row, {"case": name, "split": split, "expected": case["expected"]})
            )
        previous[row["id"]] = row
    if not cases:
        return 0
    if executable is None:
        raise StudyError(
            "teaching episodes require the compiled Rail --teach-evaluator"
        )
    completed = subprocess.run(
        [str(executable.resolve(strict=True))],
        input=b"\n".join(episodes) + b"\n",
        stdout=subprocess.PIPE,
        check=False,
        timeout=120,
    )
    if completed.returncode != 0:
        raise StudyError("Rail's offline teaching evaluator failed")
    answers = [strict_json(line) for line in completed.stdout.splitlines()]
    if len(answers) != len(cases) or any(
        a not in (None, "include", "exclude") for a in answers
    ):
        raise StudyError(
            "incomplete or invalid decisions from Rail's teaching evaluator"
        )
    for (row, case), answer in zip(cases, answers, strict=True):
        row.setdefault("_teaching", []).append({**case, "local": answer})
    return len(cases)


def outcomes(cases, judgments, lower, upper):
    by_split = {item["id"]: item for item in judgments}
    for case in cases:
        j = by_split[case["split"]]
        shared = decision(j["p"], lower, upper)
        yield {
            **case,
            "before": shared,
            "after": case["local"] or shared,
            "important": j["important"],
        }


def measurements(rows, lower, upper):
    result = dict.fromkeys(
        (
            "cases",
            "before_correct",
            "after_correct",
            "automatic",
            "wrong_automatic",
            "wrong_includes",
            "missed_important",
            "local_decisions",
            "fixed",
            "regressed",
        ),
        0,
    )
    for row in rows:
        for item in outcomes(row.get("teaching", []), row["judgments"], lower, upper):
            gold, before, after = item["expected"], item["before"], item["after"]
            result["cases"] += 1
            result["before_correct"] += before == gold
            result["after_correct"] += after == gold
            result["automatic"] += after != "uncertain"
            result["wrong_automatic"] += after != "uncertain" and after != gold
            result["wrong_includes"] += after == "include" and after != gold
            result["missed_important"] += (
                item["important"] and gold == "include" and after != gold
            )
            result["local_decisions"] += item["local"] is not None
            result["fixed"] += before != gold and after == gold
            result["regressed"] += before == gold and after != gold
    return result
