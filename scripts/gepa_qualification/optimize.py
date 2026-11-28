"""Run GEPA solely on development, then compare frozen arms on selection once."""

from importlib.metadata import PackageNotFoundError, version

from . import teaching
from .study import (
    CURRENT,
    HANDWRITTEN,
    MODEL,
    TASK,
    StudyError,
    compact,
    control,
    decision,
    digest,
    nonempty,
    requests,
    valid_answers,
    wire_id,
)
from .transport import write_artifact

GEPA_VERSION = "0.1.4"
BASE_THRESHOLDS = (0.3, 0.7)
DEFAULT_VERSIONS = {"handwritten": 2, "gepa": 3}


def candidate(context_rule, versions=None):
    text = nonempty(context_rule, "candidate context rule")
    if len(text.encode("utf-8")) > 512:
        raise StudyError("candidate context rule exceeds Rail's 512-byte field limit")
    versions = DEFAULT_VERSIONS if versions is None else versions
    version = (
        1
        if text == CURRENT
        else versions["handwritten" if text == HANDWRITTEN else "gepa"]
    )
    return {"version": version, "task": TASK, "context_rule": text}


def classify(account, row, wording):
    answers = {}
    for request in requests(row, wording):
        raw = account.call("jev", request)
        answers.update(valid_answers(raw, request["questions"]))
    return [
        {
            "id": j["id"],
            "p": answers[wire_id(j["id"])],
            "expected": j["expected"],
            "important": j["important"],
        }
        for j in row["judgments"]
    ]


def synthetic_control(account):
    observed = classify(account, control(), CURRENT)
    if any(
        decision(item["p"], *BASE_THRESHOLDS) != item["expected"] for item in observed
    ):
        raise StudyError(
            "synthetic control gave a wrong or uncertain answer; study stopped"
        )


class DevelopmentAdapter:
    """Only this object is passed to GEPA. It has no selection or blind partition."""

    def __init__(self, account, reflection_model, batch_factory):
        self.account = account
        self.reflection_model = reflection_model
        self.batch_factory = batch_factory
        self.proposals = []

    def evaluate(self, batch, candidate, capture_traces=False):
        outputs, scores, traces = [], [], []
        for row in batch:
            judgments = classify(self.account, row, candidate["context_rule"])
            classified = [
                {**item, "predicted": decision(item["p"], *BASE_THRESHOLDS)}
                for item in judgments
            ]
            outputs.append(classified)
            shared_score = sum(
                item["predicted"] == item["expected"] for item in classified
            ) / len(classified)
            episodes = list(
                teaching.outcomes(row.get("_teaching", []), judgments, *BASE_THRESHOLDS)
            )
            if episodes:
                taught_score = sum(e["after"] == e["expected"] for e in episodes) / len(
                    episodes
                )
                scores.append((shared_score + taught_score) / 2)
            else:
                scores.append(shared_score)
            if capture_traces:
                criteria = {item["id"]: item["criterion"] for item in row["judgments"]}
                traces.append(
                    {
                        "state": row["state"],
                        "judgments": [
                            {
                                "criterion": criteria[item["id"]],
                                "expected": item["expected"],
                                "predicted": item["predicted"],
                                "probability": item["p"],
                                "important": item["important"],
                            }
                            for item in classified
                        ],
                    }
                )
        return self.batch_factory(
            outputs=outputs,
            scores=scores,
            trajectories=traces if capture_traces else None,
        )

    def make_reflective_dataset(self, candidate, eval_batch, components_to_update):
        if components_to_update != ["context_rule"] or eval_batch.trajectories is None:
            raise StudyError(
                "unexpected GEPA reflection components or missing trajectories"
            )
        return {"context_rule": eval_batch.trajectories}

    def propose_new_texts(self, current, reflective_dataset, components_to_update, **_):
        if components_to_update != ["context_rule"] or set(current) != {"context_rule"}:
            raise StudyError("GEPA may only change the shared context rule")
        raw = self.account.call(
            "reflect",
            {
                "model": self.reflection_model,
                "instruction": "Revise only the shared context rule using these fictional development outcomes. Preserve each user criterion and Rail's treatment of missing evidence. Return a single reusable context_rule; omit example-specific names, IDs and decisions.",
                "task": TASK,
                "current": current,
                "feedback": reflective_dataset["context_rule"],
            },
        )
        if (
            not isinstance(raw, dict)
            or set(raw) != {"model", "context_rule"}
            or raw["model"] != self.reflection_model
        ):
            raise StudyError("unexpected reflection schema or model")
        proposed = {"context_rule": candidate(raw["context_rule"])["context_rule"]}
        self.proposals.append(proposed)
        return proposed


def load_gepa():
    try:
        installed = version("gepa")
        if installed != GEPA_VERSION:
            raise StudyError(f"required gepa=={GEPA_VERSION}; found {installed}")
        from gepa.api import optimize
        from gepa.core.adapter import EvaluationBatch
    except (ImportError, PackageNotFoundError) as error:
        raise StudyError(
            f"the study requires an existing environment with gepa=={GEPA_VERSION}"
        ) from error
    return optimize, EvaluationBatch


def develop(account, development, protocol, engine):
    optimize, batch_factory = engine
    adapter = DevelopmentAdapter(account, protocol["reflection_model"], batch_factory)
    settings = protocol["optimizer"]
    result = optimize(
        seed_candidate={"context_rule": CURRENT},
        trainset=development,
        valset=development,
        adapter=adapter,
        seed=settings["seed"],
        max_metric_calls=settings["max_metric_calls"],
        reflection_minibatch_size=settings["minibatch"],
        skip_perfect_score=False,
        use_merge=False,
        stop_callbacks=lambda _: len(adapter.proposals) >= settings["max_proposals"],
        display_progress_bar=False,
        track_best_outputs=False,
        raise_on_exception=True,
    )
    if not adapter.proposals:
        raise StudyError(
            "GEPA exhausted its development allowance before a reflection proposal"
        )
    best = result.best_candidate
    if not isinstance(best, dict) or set(best) != {"context_rule"}:
        raise StudyError("invalid GEPA optimization result")
    versions = protocol.get("template_versions", DEFAULT_VERSIONS)
    report = {
        "implementation": f"gepa=={GEPA_VERSION}",
        "proposed": len(adapter.proposals),
        "proposal_sha256": [
            digest(compact(candidate(p["context_rule"], versions)))
            for p in adapter.proposals
        ],
        "accepted_candidates": len(result.candidates),
        "best_index": result.best_idx,
        "best_is_seed": best["context_rule"] == CURRENT,
        "development_scores": list(result.val_aggregate_scores),
    }
    if "teaching_evaluator_sha256" in protocol:
        report["objective"] = (
            "mean of ordinary and post-lesson accuracy on paired arrivals; ordinary accuracy on other arrivals"
        )
        report["development_teaching_cases"] = sum(
            len(row.get("_teaching", [])) for row in development
        )
    return candidate(best["context_rule"], versions), report


def metrics(rows, lower, upper):
    counts = dict.fromkeys(
        (
            "judgments",
            "automatic",
            "wrong_automatic",
            "wrong_includes",
            "important_includes",
            "missed_important",
            "abstention_arrivals",
            "wrong_automatic_arrivals",
            "review_arrivals",
            "correct",
        ),
        0,
    )
    for row in rows:
        abstained = wrong = False
        for item in row["judgments"]:
            label = decision(item["p"], lower, upper)
            expected = item["expected"]
            counts["judgments"] += 1
            counts["correct"] += int(label == expected)
            counts["automatic"] += int(label != "uncertain")
            counts["wrong_automatic"] += int(label != "uncertain" and label != expected)
            counts["wrong_includes"] += int(label == "include" and label != expected)
            if item["important"] and expected == "include":
                counts["important_includes"] += 1
                counts["missed_important"] += int(label != "include")
            abstained |= label == "uncertain"
            wrong |= label != "uncertain" and label != expected
        counts["abstention_arrivals"] += int(abstained)
        counts["wrong_automatic_arrivals"] += int(wrong)
        counts["review_arrivals"] += int(abstained or wrong)
    counts["arrivals"] = len(rows)
    return counts


def template_manifest(arms):
    return {
        name: {"template": template, "sha256": digest(compact(template))}
        for name, template in arms.items()
    }


def observe_selection(account, selection, arms, directory):
    observations = {name: {"rows": []} for name in arms}
    for name, template in arms.items():
        start = dict(account.by_role["jev"])
        rows = observations[name]["rows"]
        try:
            for row in selection:
                judgments = classify(account, row, template["context_rule"])
                observed = {"arrival": row["id"], "judgments": judgments}
                if "_teaching" in row:
                    observed["teaching"] = row["_teaching"]
                rows.append(observed)
        except Exception:
            write_artifact(
                directory / "selection-incomplete.json",
                {
                    "unobserved_arrivals_per_arm": {
                        arm: len(selection) - len(obs["rows"])
                        for arm, obs in observations.items()
                    },
                    "eligible_arrivals_per_arm": len(selection),
                },
            )
            raise
        observations[name]["jev_usage"] = {
            key: value - start[key] for key, value in account.by_role["jev"].items()
        }
    return observations


def selection_measurement(name, observation, pair, packing_safe, distinct):
    result = {
        "arm": name,
        "thresholds": list(pair),
        "metrics": metrics(observation["rows"], *pair),
        "jev_usage": observation["jev_usage"],
        "fixed_release_thresholds": tuple(pair) == BASE_THRESHOLDS,
        "packing_safe_for_all_legal_batches": packing_safe,
        "distinct_wording": distinct,
    }
    taught = teaching.measurements(observation["rows"], *pair)
    if taught["cases"]:
        result["personal_filing"] = taught
    return result


def within_selection_limits(result, baseline, extra_misses):
    quality, reference = result["metrics"], baseline["metrics"]
    usage, budget = result["jev_usage"], baseline["jev_usage"]
    comparable = (
        quality["automatic"] == reference["automatic"]
        and quality["missed_important"] <= reference["missed_important"] + extra_misses
        and usage["attempts"] <= budget["attempts"]
        and usage["input_tokens"] <= budget["input_tokens"]
        and result["packing_safe_for_all_legal_batches"]
    )
    if "personal_filing" in result:
        taught, base_taught = result["personal_filing"], baseline["personal_filing"]
        comparable &= (
            quality["wrong_automatic"] <= reference["wrong_automatic"]
            and taught["automatic"] == base_taught["automatic"]
            and taught["wrong_automatic"] <= base_taught["wrong_automatic"]
            and taught["missed_important"] <= base_taught["missed_important"]
            and taught["wrong_includes"] <= base_taught["wrong_includes"]
        )
    return comparable


def selection_errors(point):
    return (
        point["metrics"]["wrong_automatic"],
        point.get("personal_filing", {}).get("wrong_automatic", 0),
    )


def compare_selection(arms, observations, protocol, baseline):
    best = baseline
    results = []
    previously_seen = set()
    for name, observation in observations.items():
        context = arms[name]["context_rule"]
        distinct = context not in previously_seen
        previously_seen.add(context)
        # Only the context field varies. A larger escaped value can split a legal full batch.
        packing_safe = len(compact(context)) <= len(compact(CURRENT))
        for pair in protocol["thresholds"]:
            result = selection_measurement(
                name, observation, pair, packing_safe, distinct
            )
            comparable = within_selection_limits(
                result, baseline, protocol["max_extra_important_misses"]
            )
            result["meets_comparison_constraints"] = comparable
            results.append(result)
            if (
                distinct
                and comparable
                and selection_errors(result) < selection_errors(best)
            ):
                best = result
    return results, best


def select(account, selection, arms, protocol, directory):
    observations = observe_selection(account, selection, arms, directory)
    baseline = selection_measurement(
        "current",
        observations["current"],
        BASE_THRESHOLDS,
        packing_safe=True,
        distinct=True,
    )
    results, best = compare_selection(arms, observations, protocol, baseline)
    write_artifact(
        directory / "selection.json",
        {
            "fixed_release_baseline": baseline["metrics"],
            "comparisons": results,
            "observations": observations,
            "unobserved_arrivals_per_arm": dict.fromkeys(arms, 0),
            "workload": "model_eligible_fictional_judgments",
        },
    )
    winner, chosen = best["arm"], best["thresholds"]
    frozen = {
        "schema_version": 1,
        "model": MODEL,
        "source_arm": winner,
        "template": arms[winner],
        "template_sha256": digest(compact(arms[winner])),
        "fixed_threshold_comparison": {
            "thresholds": list(BASE_THRESHOLDS),
            "arms": template_manifest(arms),
        },
        "thresholds": chosen,
        "wording_changed": arms[winner]["context_rule"] != CURRENT,
        "thresholds_changed": tuple(chosen) != BASE_THRESHOLDS,
        "improvement_from_thresholds_only": winner == "current"
        and tuple(chosen) != BASE_THRESHOLDS,
        "selection_sha256": protocol["selection_sha256"],
        "requires_independent_blind_evaluation": True,
    }
    if "personal_filing" in baseline:
        frozen["personal_filing"] = {
            "teaching_evaluator_sha256": protocol["teaching_evaluator_sha256"],
            "selection": best["personal_filing"],
        }
    return frozen
