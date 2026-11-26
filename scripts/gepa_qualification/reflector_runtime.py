"""Pinned macOS llama.cpp process. All communication uses one private Unix socket."""

import contextlib
import hashlib
import http.client
import platform
import re
import resource
import socket
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from .study import StudyError, compact, strict_json

WEIGHT_SHA = "633fc5be925f9a484b61d6f9b9a78021eeb462100bd557309f01ba84cac26adf"
MODEL_ID = "phi3-mini@sha256:" + WEIGHT_SHA
MANIFEST_SHA = "4f222292793889a9a40a020799cfd28d53f3e01af25d48e06c5e708610fc47e9"
SERVER_SHA = "d033a0ed82552d938052c9ac796a0278a11425e5209728a1adca966a2517d82e"
BUILD = "llama.cpp 1.0.0 build 12359 b1b770d90"
CONTEXT = 4096
OUTPUT = 128
WALL_SECONDS = 120
SAFE_NETWORK = '(version 1)(allow default)(deny network-outbound (remote ip "*:*"))(deny network-bind (local ip "*:*"))(deny network-inbound (local ip "*:*"))'
LLAMA_LIBS = {
    "libllama-server-impl.dylib": "c312e849fb9906caf58cc7d5eb69a532f529cfef8d6d5a2e49b3d2a7e5ebabba",
    "libllama-common.1.dylib": "f348cce3cf0b28daa88d11a55ac9d939bc98fc6ec4b847686c3f7ab84612c130",
    "libllama.1.dylib": "aef3e6fe2a806c121470e0dfcf98107e8c8f17dea601008bb204619dc7a4e8a1",
    "libmtmd.1.dylib": "65115c5e6c1bf6be55a65248d09e6a139e7da95a25970e11fe427d112a1d943e",
}
GGML_LIBS = {
    "lib/libggml.1.dylib": "dda5feb6e27fddbd868cb0e6b569b937471fee6cdfda4f3a1fde2befb96540f2",
    "lib/libggml-base.1.dylib": "33e6ee23bd424ce57bb73c7fba715802d8b234c5007cd36dd2d779b2cd014135",
    "libexec/libggml-cpu-apple_m1.so": "bfb0a9241fcd0f6ade829bc21b3b9507b82f3e26f7cabcd518dea02b35854763",
    "libexec/libggml-cpu-apple_m2_m3.so": "29507a9f76359e8c5c6068d2acd03a8300fe197504880b74b2a1bc2cd13deb7c",
    "libexec/libggml-cpu-apple_m4.so": "3cab585d2a4e2fa6c8bbecb54aeada0c1d590a0396076b8100069b9759642061",
    "libexec/libggml-blas.so": "520f3e8e6882082ff2b7460e7c0cecf0fcfe6ff560ea6d4c5247fad3a19ac86b",
    "libexec/libggml-metal.so": "2df47addc7462c57b521bbca0dc4d5456ee565072cfa99b92907a858abd0dcdb",
}


def hash_file(path):
    sha = hashlib.sha256()
    with path.open("rb") as source:
        while block := source.read(1024 * 1024):
            sha.update(block)
    return sha.hexdigest()


def verify(manifest, weights, runtime):
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise StudyError("this pinned local runtime requires macOS arm64")
    if hash_file(manifest) != MANIFEST_SHA:
        raise StudyError("local model manifest SHA-256 mismatch")
    doc = strict_json(manifest.read_bytes())
    layers = [
        layer
        for layer in doc["layers"]
        if layer["mediaType"] == "application/vnd.ollama.image.model"
    ]
    if (
        len(layers) != 1
        or layers[0]["digest"] != "sha256:" + WEIGHT_SHA
        or weights.stat().st_size != layers[0]["size"]
    ):
        raise StudyError("wrong local GGUF manifest layer or size")
    lib = runtime.resolve(strict=True).parent.parent / "lib"
    paths = {
        runtime: SERVER_SHA,
        weights: WEIGHT_SHA,
        **{lib / name: h for name, h in LLAMA_LIBS.items()},
        **{Path("/opt/homebrew/opt/ggml") / name: h for name, h in GGML_LIBS.items()},
    }
    for path, expected in paths.items():
        if hash_file(path) != expected:
            raise StudyError(f"pinned runtime artifact mismatch: {path.name}")
    return {
        "build": BUILD,
        "model_id": MODEL_ID,
        "manifest_sha256": MANIFEST_SHA,
        "weights_sha256": WEIGHT_SHA,
        "weights_bytes": layers[0]["size"],
        "server_sha256": SERVER_SHA,
        "llama_libraries": LLAMA_LIBS,
        "ggml_libraries": GGML_LIBS,
    }


class UnixConnection(http.client.HTTPConnection):
    def __init__(self, path, timeout):
        super().__init__("localhost", timeout=timeout)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(str(self.path))


def request(sock, deadline, method, endpoint, payload=None):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("local reflector exceeded wall-time bound")
    with contextlib.closing(UnixConnection(sock, remaining)) as conn:
        conn.request(
            method,
            endpoint,
            body=None if payload is None else compact(payload),
            headers={"Content-Type": "application/json"},
        )
        res = conn.getresponse()
        data = res.read(1024 * 1024 + 1)
        if len(data) > 1024 * 1024:
            raise StudyError("oversized local runtime reply")
        return res.status, strict_json(data)


def wait_ready(process, sock, deadline):
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise StudyError("pinned local runtime exited before readiness")
        try:
            status, value = request(sock, deadline, "GET", "/health")
            if status == 200 and value.get("status") == "ok":
                return
            if status != 503:
                raise StudyError(f"unexpected local runtime health HTTP {status}")
        except (FileNotFoundError, ConnectionRefusedError):
            pass
        time.sleep(0.08)
    raise TimeoutError("local reflector could not start within the allotted time")


def require_tokens(tokens):
    if (
        not isinstance(tokens, list)
        or not tokens
        or any(type(t) is not int or t < 0 for t in tokens)
    ):
        raise StudyError("native tokenizer returned invalid IDs")
    if len(tokens) + OUTPUT > CONTEXT:
        raise StudyError("complete reflective prompt exceeds local 4096-token context")
    return tokens


def metal_offload(runtime_log):
    layers = re.search(rb"offloaded (\d+)/(\d+) layers to GPU", runtime_log)
    if not layers or b"MTL0" not in runtime_log:
        return 0
    used, available = map(int, layers.groups())
    return used if 0 < used <= available else 0


def run_local(runtime, weights, prompt, deadline, evidence, device="cpu"):
    schema = {
        "type": "object",
        "properties": {
            "context_rule": {"type": "string", "minLength": 1, "maxLength": 200}
        },
        "required": ["context_rule"],
        "additionalProperties": False,
    }
    with tempfile.TemporaryDirectory(prefix="rail-phi3-", dir="/tmp") as temp:
        folder = Path(temp)
        sock = folder / "model.sock"
        command = [
            "/usr/bin/sandbox-exec",
            "-p",
            SAFE_NETWORK,
            str(runtime.resolve()),
            "--offline",
            "--model",
            str(weights.resolve()),
            "--alias",
            MODEL_ID,
            "--host",
            str(sock),
            "--no-ui",
            "--no-ui-mcp-proxy",
            "--no-slots",
            "--no-mmproj-auto",
            "--no-warmup",
            "--no-cache-prompt",
            "--no-context-shift",
            "--parallel",
            "1",
            "--device",
            "MTL0" if device == "metal" else "none",
            "--gpu-layers",
            "all" if device == "metal" else "0",
            "--threads",
            "2",
            "--threads-batch",
            "2",
            "--ctx-size",
            str(CONTEXT),
            "--predict",
            str(OUTPUT),
            "--seed",
            "7",
        ]
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        if device == "metal":
            command.extend(["--verbosity", "4", "--log-colors", "off"])
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("reflector deadline reached before inference")
        with (folder / "runtime.log").open("w+b") as log:
            process = subprocess.Popen(
                command,
                cwd=folder,
                env={"PATH": "/usr/bin:/bin", "TMPDIR": temp},
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
            timer = threading.Timer(remaining, process.kill)
            timer.start()
            try:
                wait_ready(process, sock, deadline)
                status, models = request(sock, deadline, "GET", "/v1/models")
                if status != 200 or [
                    row.get("id") for row in models.get("data", [])
                ] != [MODEL_ID]:
                    raise StudyError(
                        "private local runtime did not advertise the sole pinned model"
                    )
                evidence["verified_model_alias"] = MODEL_ID
                status, tokenization = request(
                    sock,
                    deadline,
                    "POST",
                    "/tokenize",
                    {"content": prompt, "add_special": True, "parse_special": True},
                )
                if status != 200:
                    raise StudyError(f"local tokenizer returned HTTP {status}")
                tokens = require_tokens(tokenization.get("tokens"))
                evidence["preflight_input_tokens"] = len(tokens)
                # Passing native IDs sends exactly the sequence admitted above.
                evidence["completion_attempts"] = 1
                status, raw = request(
                    sock,
                    deadline,
                    "POST",
                    "/completion",
                    {
                        "model": MODEL_ID,
                        "prompt": tokens,
                        "n_predict": OUTPUT,
                        "temperature": 0,
                        "seed": 7,
                        "cache_prompt": False,
                        "stream": False,
                        "json_schema": schema,
                    },
                )
                if status != 200:
                    raise StudyError(f"local inference returned HTTP {status}")
                evidence["generation"] = {
                    k: raw.get(k)
                    for k in (
                        "tokens_evaluated",
                        "tokens_predicted",
                        "truncated",
                        "stop_type",
                        "stop",
                        "model",
                    )
                }
                return raw
            finally:
                timer.cancel()
                if process.poll() is None:
                    process.terminate()
                try:
                    process.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
                timer.join()
                after = resource.getrusage(resource.RUSAGE_CHILDREN)
                evidence["cpu_seconds"] = round(
                    after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime,
                    3,
                )
                evidence["children_peak_rss_bytes_macos"] = after.ru_maxrss
                evidence["server_exit_code"] = process.returncode
                log.flush()
                log.seek(0)
                runtime_log = log.read()
                evidence["runtime_log_sha256"] = hashlib.sha256(runtime_log).hexdigest()
                evidence["offloaded_metal_layers"] = metal_offload(runtime_log)
                if device == "metal":
                    evidence["metal_runtime_lines"] = [
                        line[:240].decode("utf-8", errors="replace")
                        for line in runtime_log.splitlines()
                        if b"using device" in line or b"layers to GPU" in line
                    ][:6]
                diagnostics = [
                    line[-300:]
                    for line in runtime_log.decode(
                        "utf-8", errors="replace"
                    ).splitlines()
                    if any(
                        word in line.casefold()
                        for word in ("error", "failed", "cannot", "unknown")
                    )
                ]
                evidence["runtime_diagnostics"] = diagnostics[-3:]
