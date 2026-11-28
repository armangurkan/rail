"""Development-only GEPA qualification entry point. The default is offline replay."""

import argparse
import json
import math
import re
import sys
from pathlib import Path

from . import teaching
from .optimize import (
    BASE_THRESHOLDS,
    DEFAULT_VERSIONS,
    GEPA_VERSION,
    candidate,
    develop,
    load_gepa,
    select,
    synthetic_control,
    template_manifest,
)
from .study import (
    CURRENT,
    HANDWRITTEN,
    MODEL,
    StudyError,
    corpus,
    digest,
    disjoint,
    nonempty,
    strict_json,
)
from .transport import Account, Loopback, Replay, write_artifact


def validate(protocol):
    required = {
        "schema_version",
        "run_id",
        "model",
        "reflection_model",
        "development_sha256",
        "selection_sha256",
        "limits",
        "per_call",
        "optimizer",
        "thresholds",
        "max_extra_important_misses",
    }
    if (
        not isinstance(protocol, dict)
        or set(protocol)
        - {"template_versions", "teaching_evaluator_sha256", "teaching_holdout"}
        != required
    ):
        raise StudyError("invalid protocol fields")
    validate_versions(protocol.get("template_versions", DEFAULT_VERSIONS))
    if (
        type(protocol["schema_version"]) is not int
        or protocol["schema_version"] != 1
        or protocol["model"] != MODEL
    ):
        raise StudyError("wrong protocol version or Jev model")
    nonempty(protocol["run_id"], "run ID")
    nonempty(protocol["reflection_model"], "reflection model")
    validate_partition_pins(protocol)
    validate_optimizer(protocol["optimizer"])
    validate_thresholds(protocol["thresholds"])
    if (
        type(protocol["max_extra_important_misses"]) is not int
        or protocol["max_extra_important_misses"] < 0
    ):
        raise StudyError("invalid important-miss tolerance")


def validate_versions(versions):
    if (
        not isinstance(versions, dict)
        or set(versions) != set(DEFAULT_VERSIONS)
        or any(type(v) is not int or not 2 <= v <= 2**32 - 1 for v in versions.values())
        or versions["handwritten"] == versions["gepa"]
    ):
        raise StudyError(
            "candidate template versions must be distinct Rust u32 values greater than one"
        )


def validate_partition_pins(protocol):
    for key in ("development_sha256", "selection_sha256"):
        if not isinstance(protocol[key], str) or not re.fullmatch(
            r"[0-9a-f]{64}", protocol[key]
        ):
            raise StudyError("a preregistered SHA-256 is required for each partition")
    if protocol["development_sha256"] == protocol["selection_sha256"]:
        raise StudyError("partition digests must be distinct")
    if "teaching_evaluator_sha256" in protocol and not re.fullmatch(
        r"[0-9a-f]{64}", str(protocol["teaching_evaluator_sha256"])
    ):
        raise StudyError("invalid teaching evaluator SHA-256")
    if "teaching_holdout" in protocol:
        holdout = protocol["teaching_holdout"]
        if (
            "teaching_evaluator_sha256" not in protocol
            or not isinstance(holdout, dict)
            or set(holdout) != {"corpus_sha256", "controls_sha256"}
            or not all(
                isinstance(v, str) and re.fullmatch(r"[0-9a-f]{64}", v)
                for v in holdout.values()
            )
            or len(
                {
                    *holdout.values(),
                    protocol["development_sha256"],
                    protocol["selection_sha256"],
                }
            )
            != 4
        ):
            raise StudyError(
                "a teaching holdout needs distinct preregistered corpus and controls digests"
            )


def validate_optimizer(setting):
    if not isinstance(setting, dict) or set(setting) != {
        "seed",
        "max_metric_calls",
        "max_proposals",
        "minibatch",
    }:
        raise StudyError("invalid GEPA optimization settings")
    if any(
        type(v) is not int or v < (0 if k == "seed" else 1) for k, v in setting.items()
    ):
        raise StudyError("invalid GEPA optimization limits or seed")
    if setting["max_metric_calls"] > 64 or setting["max_proposals"] > 4:
        raise StudyError("optimizer limits exceed the preregistered research allowance")


def validate_thresholds(grid):
    if (
        not isinstance(grid, list)
        or not grid
        or any(
            not isinstance(pair, list)
            or len(pair) != 2
            or any(type(x) not in (float, int) or not math.isfinite(x) for x in pair)
            or not 0 <= pair[0] < pair[1] <= 1
            for pair in grid
        )
    ):
        raise StudyError("invalid predeclared selection threshold grid")
    if list(BASE_THRESHOLDS) not in grid or len({tuple(pair) for pair in grid}) != len(
        grid
    ):
        raise StudyError("grid must contain baseline thresholds and have no duplicates")


def study_partitions(args, protocol):
    development = corpus(args.development, protocol["development_sha256"])
    selection = corpus(args.selection, protocol["selection_sha256"])
    disjoint(development, selection)
    evaluator = getattr(args, "teach_evaluator", None)
    teaching.verify_evaluator(protocol, evaluator)
    development_cases = teaching.prepare(development, evaluator)
    selection_cases = teaching.prepare(selection, evaluator)
    if "teaching_evaluator_sha256" in protocol and not (
        development_cases and selection_cases
    ):
        raise StudyError("a teaching protocol needs cases in both partitions")
    if protocol["optimizer"]["max_metric_calls"] <= len(development):
        raise StudyError("GEPA allowance cannot cover the seed and a mutation")
    return development, selection


def study_transport(args, protocol_sha):
    if args.loopback_config is not None:
        return Loopback.configured(args.loopback_config)
    if args.replay is not None:
        expected = args.replay_sha256
        if expected is None:
            original = strict_json(args.replay.with_name("outcome.json").read_bytes())
            if original.get("protocol_sha256") != protocol_sha:
                raise StudyError("recorded run used a different study protocol")
            expected = original.get("responses_sha256")
        if not isinstance(expected, str) or not re.fullmatch(r"[0-9a-f]{64}", expected):
            raise StudyError("replay requires the original response recording SHA-256")
        return Replay(args.replay, expected)
    raise StudyError("offline mode needs --replay RESPONSES.jsonl")


def study_manifest(protocol, protocol_sha, transport):
    return {
        "schema_version": 1,
        "protocol": protocol,
        "protocol_sha256": protocol_sha,
        "gepa_version": GEPA_VERSION,
        "mode": transport.mode,
        "replayed_responses_sha256": getattr(transport, "sha256", None),
        "source_sha256": {
            f.name: digest(f.read_bytes())
            for f in (
                Path(__file__).with_name(name)
                for name in (
                    "__main__.py",
                    "study.py",
                    "transport.py",
                    "optimize.py",
                    "teaching.py",
                )
            )
        },
    }


def develop_arms(account, development, protocol, engine):
    chosen, optimization = develop(account, development, protocol, engine)
    arms = {
        "current": candidate(CURRENT),
        "handwritten": candidate(HANDWRITTEN, protocol.get("template_versions")),
        "gepa": chosen,
    }
    write_artifact(
        account.workdir / "arms.json",
        {"arms": template_manifest(arms), "optimization": optimization},
    )
    return arms


def run_phases(account, protocol, protocol_sha, development, selection, engine):
    directory = account.workdir
    phase = "bridge_preflight"
    try:
        if isinstance(account.transport, Loopback):
            account.transport.preflight(protocol["reflection_model"])
        phase = "control"
        synthetic_control(account)
        phase = "development"
        arms = develop_arms(account, development, protocol, engine)
        phase = "selection"
        freeze = select(account, selection, arms, protocol, directory)
        account.transport.finish()
        freeze["protocol_sha256"] = protocol_sha
        freeze["selection_report_sha256"] = digest(
            (directory / "selection.json").read_bytes()
        )
        write_artifact(directory / "freeze.json", freeze)
        return freeze
    except Exception as error:
        write_artifact(
            directory / "outcome.json",
            {
                "status": "stopped",
                "phase": phase,
                "error_type": type(error).__name__,
                "account": account.summary(),
                "protocol_sha256": protocol_sha,
                "responses_sha256": digest(
                    (directory / "responses.jsonl").read_bytes()
                ),
            },
        )
        raise


def run(args):
    protocol_bytes = args.protocol.read_bytes()
    protocol = strict_json(protocol_bytes)
    validate(protocol)
    protocol_sha = digest(protocol_bytes)
    development, selection = study_partitions(args, protocol)
    transport = study_transport(args, protocol_sha)
    engine = load_gepa()
    directory = args.out
    # Never overwrite another run, retry an interrupted run, or touch Rail profiles.
    account = Account(directory, protocol, transport)
    directory.mkdir(mode=0o700)
    write_artifact(
        directory / "manifest.json", study_manifest(protocol, protocol_sha, transport)
    )
    with account:
        freeze = run_phases(
            account, protocol, protocol_sha, development, selection, engine
        )
        result = {
            "status": "selected",
            "source_arm": freeze["source_arm"],
            "account": account.summary(),
            "freeze_sha256": digest((directory / "freeze.json").read_bytes()),
            "protocol_sha256": protocol_sha,
            "responses_sha256": digest((directory / "responses.jsonl").read_bytes()),
        }
        write_artifact(directory / "outcome.json", result)
        return result


def parser():
    command = argparse.ArgumentParser(description=__doc__)
    command.add_argument("--development", type=Path, required=True)
    command.add_argument("--selection", type=Path, required=True)
    command.add_argument("--protocol", type=Path, required=True)
    command.add_argument(
        "--teach-evaluator",
        type=Path,
        help="local teach_eval binary pinned by the teaching protocol",
    )
    command.add_argument(
        "--out", type=Path, required=True, help="new, single-use output directory"
    )
    mode = command.add_mutually_exclusive_group()
    mode.add_argument(
        "--replay", type=Path, help="offline replay of recorded responses"
    )
    mode.add_argument(
        "--loopback-config", type=Path, help="explicit trusted, bounded local adapter"
    )
    command.add_argument(
        "--replay-sha256", help="trusted digest for a standalone response recording"
    )
    return command


def main():
    args = parser().parse_args()
    if args.replay_sha256 is not None and args.replay is None:
        parser().error("--replay-sha256 requires --replay")
    try:
        result = run(args)
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"qualification stopped: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
