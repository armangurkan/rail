"""Exercise the actual GEPA optimizer, Rust filing head and independent blind scorer."""

import json
import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace

from scripts.gepa_qualification import blind_report
from scripts.gepa_qualification.study import compact, digest, strict_json
from scripts.gepa_qualification.tests.test_cli import ROOT, cli, inputs, local_provider
from scripts.gepa_qualification.tests.test_qualification import sample


def rust_evaluator():
    command = [
        "cargo",
        "build",
        "--locked",
        "-p",
        "rail-core",
        "--example",
        "teach_eval",
        "--message-format=json",
    ]
    build = subprocess.run(command, cwd=ROOT, capture_output=True, check=True)
    executables = [
        item["executable"]
        for line in build.stdout.splitlines()
        if (item := json.loads(line)).get("target", {}).get("name") == "teach_eval"
        and item.get("executable")
    ]
    (path,) = executables
    return Path(path)


def teaching_partition(directory, partition):
    rows, pairs = [], []
    for family, choice in (("depot", "include"), ("harbor", "exclude")):
        owner = f"reader@{family}.invalid"
        family_id = f"{partition}-{family}"
        for sequence in (1, 2):
            row = sample(family_id, sequence)
            row["state"]["account_owner"] = owner
            body = f"The shipping crate is teal. Our {family} team confirmed the color during the final container inspection."
            row["state"]["messages"][0].update(
                to=[owner],
                subject=f"Shipping crate inspection {sequence:05d}",
                body_text=body,
                snippet=body,
            )
            if sequence == 2:
                row["teach"] = [
                    {
                        "case": f"{family_id}-personal",
                        "split": "teal",
                        "earlier": [{"arrival": rows[-1]["id"], "choice": choice}],
                        "expected": choice,
                    }
                ]
                pairs.append(
                    {
                        "relation": "recurrence",
                        "left": rows[-1]["id"],
                        "right": row["id"],
                        "questions": [{"left": "teal", "right": "teal"}],
                    }
                )
            rows.append(row)
    path = directory / f"{partition}.jsonl"
    path.write_bytes(b"".join(compact(row) + b"\n" for row in rows))
    return path, pairs


def preregister_partitions(directory, evaluator):
    args = inputs(directory)
    development, _ = teaching_partition(directory, "development")
    selection, _ = teaching_partition(directory, "selection")
    sealed, pairs = teaching_partition(directory, "independent")
    controls = directory / "controls.json"
    controls.write_bytes(compact({"schema_version": 1, "pairs": pairs}))
    protocol_path = directory / "protocol.json"
    protocol = strict_json(protocol_path.read_bytes())
    protocol.update(
        teaching_evaluator_sha256=digest(evaluator.read_bytes()),
        development_sha256=digest(development.read_bytes()),
        selection_sha256=digest(selection.read_bytes()),
        teaching_holdout={
            "corpus_sha256": digest(sealed.read_bytes()),
            "controls_sha256": digest(controls.read_bytes()),
        },
    )
    protocol_path.write_bytes(compact(protocol))
    args.extend(["--teach-evaluator", str(evaluator)])
    scoring = SimpleNamespace(
        protocol=protocol_path,
        selection=selection,
        development=development,
        corpus=sealed,
        controls=controls,
        teach_evaluator=evaluator,
        recording=None,
        recording_sha256=None,
    )
    return args, scoring


def qualify(directory, evaluator):
    args, scoring = preregister_partitions(directory, evaluator)
    output = directory / "study"
    with local_provider() as (url, calls):
        config = directory / "loopback.json"
        config.write_bytes(compact({"url": url}))
        run = cli(args, output, "--loopback-config", str(config))
        if run.returncode:
            raise AssertionError(run.stdout + run.stderr)
        scoring.run_dir = output
        scoring.freeze_sha256 = digest((output / "freeze.json").read_bytes())
        scoring.loopback_config = config
        report = blind_report.run(scoring)
        if any(
            b'"earlier"' in compact(call["payload"])
            or b'"teach"' in compact(call["payload"])
            for call in calls
        ):
            raise AssertionError("the provider received personal episode records")
    replay = directory / "replay"
    run = cli(args, replay, "--replay", str(output / "responses.jsonl"))
    if (
        run.returncode
        or (replay / "freeze.json").read_bytes()
        != (output / "freeze.json").read_bytes()
    ):
        raise AssertionError(
            "recorded replay differs from the original freeze: " + run.stderr
        )
    return strict_json(report.read_bytes())


class PairedCliTests(unittest.TestCase):
    def test_real_gepa_and_compiled_head_grade_shared_and_personal_outcomes(self):
        with TemporaryDirectory() as temp:
            report = qualify(Path(temp), rust_evaluator())
        self.assertTrue(report["recorded_quality_gate"])
        self.assertEqual(report["new_bridge_dispatches"], 12)
        self.assertEqual(report["paired_personal_error_rate_delta_95pct"], [0, 0])
        result = report["arms"]["gepa"]["personal_filing"]
        self.assertEqual((result["cases"], result["local_decisions"]), (2, 2))
        self.assertEqual((result["before_correct"], result["after_correct"]), (1, 2))
