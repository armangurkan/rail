"""Bounded loopback/replay adapters. No ambient credentials, retries or redirects."""

import contextlib
import http.client
import ipaddress
import os
from pathlib import Path
from urllib.parse import urlsplit

from .study import MODEL, StudyError, compact, digest, strict_json

RESOURCES = ("input_tokens", "output_tokens", "cost_microusd")
OPERATIONS = ("jev", "reflect")
MAX_REPLY_BYTES = 128 * 1024
STUDY_LIMITS = {
    "attempts": 256,
    "input_tokens": 1_500_000,
    "output_tokens": 110_000,
    "cost_microusd": 50_000_000,
}
CALL_LIMITS = {
    "jev": {"input_tokens": 12_288, "output_tokens": 1024, "cost_microusd": 20_000},
    "reflect": {
        "input_tokens": 8192,
        "output_tokens": 1024,
        "cost_microusd": 1_000_000,
    },
}


def units(values, fields):
    if not isinstance(values, dict) or set(values) != set(fields):
        raise StudyError("missing or unexpected accounting fields")
    if any(type(value) is not int or value < 0 for value in values.values()):
        raise StudyError("accounting must use nonnegative integers")
    return dict(values)


def write_artifact(path, obj):
    with path.open("xb") as target:
        target.write(compact(obj) + b"\n")
        target.flush()
        os.fsync(target.fileno())


def record(target, obj):
    target.write(compact(obj) + b"\n")
    target.flush()
    os.fsync(target.fileno())


class Replay:
    mode = "recorded_replay"

    def __init__(self, path, expected_sha256=None):
        data = Path(path).read_bytes()
        self.sha256 = digest(data)
        if expected_sha256 is not None and self.sha256 != expected_sha256:
            raise StudyError("response recording differs from its frozen SHA-256")
        self.rows = iter(data.splitlines())

    def execute(self, envelope):
        row = next(self.rows, None)
        if row is None:
            raise StudyError("recorded responses exhausted")
        entry = strict_json(row)
        if (
            not isinstance(entry, dict)
            or entry.get("request_sha256") != envelope["request_sha256"]
        ):
            raise StudyError(
                "replay request does not match the recorded operation and payload"
            )
        return entry["response"]

    def finish(self):
        if next(self.rows, None) is not None:
            raise StudyError("unused responses at the end of replay")


class Loopback:
    mode = "loopback_bridge"

    @classmethod
    def configured(cls, path):
        config = strict_json(path.read_bytes())
        if not isinstance(config, dict) or set(config) != {"url"}:
            raise StudyError("loopback configuration must contain exactly url")
        return cls(config["url"])

    def __init__(self, url):
        parts = urlsplit(url)
        try:
            local = ipaddress.ip_address(parts.hostname or "").is_loopback
        except ValueError:
            local = False
        if (
            parts.scheme != "http"
            or not local
            or not parts.port
            or parts.username is not None
            or parts.password is not None
            or parts.query
            or parts.fragment
        ):
            raise StudyError(
                "the bridge must be an explicit numeric loopback HTTP address and port"
            )
        self.host, self.port, self.path = parts.hostname, parts.port, parts.path or "/"

    def request(self, method, body=None):
        with contextlib.closing(
            http.client.HTTPConnection(self.host, self.port, timeout=30)
        ) as conn:
            conn.request(
                method,
                self.path,
                body=body,
                headers={"Content-Type": "application/json"},
            )
            res = conn.getresponse()
            if res.status != 200:
                raise StudyError(f"bridge returned HTTP {res.status}")
            data = res.read(MAX_REPLY_BYTES + 1)
            if len(data) > MAX_REPLY_BYTES:
                raise StudyError("bridge response exceeds the size limit")
            return strict_json(data.decode("utf-8"))

    def preflight(self, reflection_model):
        capabilities = self.request("GET")
        expected = {
            "protocol": "rail-gepa-bounded-v1",
            "one_attempt_per_post": True,
            "durable_run_limits_and_attempt_ids": True,
            "guaranteed_before_dispatch": list(RESOURCES),
            "models": {"jev": MODEL, "reflect": reflection_model},
        }
        if compact(capabilities) != compact(expected):
            raise StudyError("local bridge cannot guarantee the study's hard limits")

    def execute(self, envelope):
        return self.request("POST", compact(envelope))

    def finish(self):
        return None


class Account:
    """Reserve both roles before each dispatch and retain uncertain reservations on failure."""

    def __init__(self, workdir, protocol, transport):
        self.transport = transport
        self.run_id = protocol["run_id"]
        self.bounds = units(protocol["limits"], ("attempts", *RESOURCES))
        if any(self.bounds[k] > limit for k, limit in STUDY_LIMITS.items()):
            raise StudyError("run ceiling exceeds the approved research ceiling")
        ceilings = protocol["per_call"]
        if not isinstance(ceilings, dict) or set(ceilings) != set(OPERATIONS):
            raise StudyError(
                "per-call resource guarantees required for Jev and reflection"
            )
        self.per_call = {kind: units(ceilings[kind], RESOURCES) for kind in OPERATIONS}
        if any(
            self.per_call[kind][k] > cap
            for kind, limits in CALL_LIMITS.items()
            for k, cap in limits.items()
        ):
            raise StudyError("per-call ceiling exceeds its preregistered maximum")
        self.totals = dict.fromkeys(self.bounds, 0)
        self.by_role = {kind: dict.fromkeys(self.bounds, 0) for kind in OPERATIONS}
        self.pending = None
        self.failed = False
        self.workdir = workdir
        self._files = contextlib.ExitStack()

    def continue_settled(self, original, outcome):
        """Continue the same run only from a fully settled, matching bridge ledger."""
        previous = outcome["account"]
        if (
            previous["mode"] != Loopback.mode
            or previous["unreconciled_reservation"] is not None
        ):
            raise StudyError("blind capture needs a settled bridge run")
        capture = Replay(original / "responses.jsonl", outcome["responses_sha256"])
        with (original / "ledger.jsonl").open("rb") as ledger:
            for reservation in ledger:
                entry = strict_json(reservation)
                kind = entry["operation"]
                sequence = self.totals["attempts"] + 1
                attempt = {
                    "run_id": self.run_id,
                    "sequence": sequence,
                    "operation": kind,
                    "request_sha256": entry["request_sha256"],
                    "max_usage": self.per_call[kind],
                    "run_limits": self.bounds,
                }
                if entry != {**attempt, "event": "reserved"}:
                    raise StudyError("prior reservation differs from the approved run")
                reply = capture.execute(attempt)
                usage = units(reply["usage"], RESOURCES)
                settled = next(ledger, None)
                if settled is None or strict_json(settled) != {
                    **attempt,
                    "event": "settled",
                    "usage": usage,
                }:
                    raise StudyError(
                        "prior reservation is missing a matching settlement"
                    )
                for key, value in {"attempts": 1, **usage}.items():
                    self.totals[key] += value
                    self.by_role[kind][key] += value
                    if self.totals[key] > self.bounds[key] or (
                        key in RESOURCES and value > self.per_call[kind][key]
                    ):
                        raise StudyError("prior run exceeded a study ceiling")
        capture.finish()
        if (
            not self.totals["attempts"]
            or self.totals != previous["settled_usage_and_reserved_attempts"]
            or self.by_role != previous["by_operation"]
        ):
            raise StudyError("prior settlements disagree with the outcome totals")

    def __enter__(self):
        try:
            self.ledger = self._files.enter_context(
                (self.workdir / "ledger.jsonl").open("xb")
            )
            self.recording = self._files.enter_context(
                (self.workdir / "responses.jsonl").open("xb")
            )
        except BaseException:
            self._files.close()
            raise
        return self

    def __exit__(self, *exc):
        return self._files.__exit__(*exc)

    def reserve(self, kind, payload):
        if self.failed or self.pending is not None:
            raise StudyError("a prior failure requires reconciliation")
        cap = self.per_call[kind]
        reserve = {"attempts": 1, **cap}
        if any(
            self.totals[key] + val > self.bounds[key] for key, val in reserve.items()
        ):
            self.failed = True
            raise StudyError(f"{kind} reservation would exceed this run's cap")
        sha = digest(compact({"operation": kind, "payload": payload}))
        number = self.totals["attempts"] + 1
        attempt = {
            "run_id": self.run_id,
            "sequence": number,
            "operation": kind,
            "request_sha256": sha,
            "max_usage": cap,
            "run_limits": self.bounds,
        }
        record(self.ledger, {**attempt, "event": "reserved"})
        self.pending = attempt
        self.totals["attempts"] = number
        self.by_role[kind]["attempts"] += 1
        return attempt

    def call(self, kind, payload):
        attempt = self.reserve(kind, payload)
        try:
            reply = self.transport.execute({**attempt, "payload": payload})
            if not isinstance(reply, dict) or set(reply) != {"result", "usage"}:
                raise StudyError("bridge response lacks authoritative usage or result")
            usage = units(reply["usage"], RESOURCES)
            if any(usage[key] > attempt["max_usage"][key] for key in RESOURCES):
                raise StudyError("bridge violated a guaranteed resource ceiling")
            if kind == "jev":
                raw = reply["result"]
                counts = raw.get("usage") if isinstance(raw, dict) else None
                if not isinstance(counts, dict) or any(
                    type(counts.get(key)) is not int or counts[key] != usage[key]
                    for key in ("input_tokens", "output_tokens")
                ):
                    raise StudyError(
                        "Jev billing usage missing or inconsistent with bridge"
                    )
            record(
                self.recording,
                {"request_sha256": attempt["request_sha256"], "response": reply},
            )
            record(self.ledger, {**attempt, "event": "settled", "usage": usage})
        except Exception:
            self.failed = True
            record(self.ledger, {**attempt, "event": "outcome_unknown"})
            raise
        for key in RESOURCES:
            self.totals[key] += usage[key]
            self.by_role[kind][key] += usage[key]
        self.pending = None
        return reply["result"]

    def summary(self):
        return {
            "mode": self.transport.mode,
            "settled_usage_and_reserved_attempts": self.totals,
            "by_operation": self.by_role,
            "unreconciled_reservation": self.pending,
            "new_hosted_requests_from_harness": 0
            if isinstance(self.transport, Replay)
            else None,
        }
