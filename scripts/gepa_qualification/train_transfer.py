"""Fit a small content encoder on public split labels using the local Apple GPU."""

import argparse
import hashlib
import importlib.metadata
import json
import re
import time
from itertools import pairwise
from pathlib import Path

import mlx.core as mx
import numpy as np

from .study import compact, digest, strict_json, validate_row

BUCKETS = 1024
DIMENSIONS = 16
SEED = 23
STEPS = 160
WORDS = re.compile(r"[a-z]{2,}")


def vector(state):
    """Fixed-size text input, with an extra vote for subject terms."""
    if state["completeness"]["status"] != "complete":
        return None
    message = state["messages"][-1]
    if message["direction"] != "received" or not message["body_text"]:
        return None
    result = np.zeros(BUCKETS, dtype=np.float32)
    for text, weight in ((message["subject"], 2), (message["body_text"], 1)):
        words = WORDS.findall(text.lower())
        for term in words + [" ".join(pair) for pair in pairwise(words)]:
            raw = hashlib.blake2s(term.encode(), digest_size=4).digest()
            bucket = int.from_bytes(raw, "little") % BUCKETS
            result[bucket] += weight
    np.log1p(result, out=result)
    length = np.linalg.norm(result)
    return result / length if length else None


def matrices(rows):
    labels = sorted({j["id"] for row in rows for j in row["judgments"]})
    features, targets, masks = [], [], []
    for row in rows:
        values = vector(row["state"])
        if values is None:
            continue
        target = np.zeros(len(labels), dtype=np.float32)
        mask = np.zeros_like(target)
        for item in row["judgments"]:
            if item["expected"] == "uncertain":
                continue
            index = labels.index(item["id"])
            mask[index] = 1
            target[index] = item["expected"] == "include"
        if mask.any():
            features.append(values)
            targets.append(target)
            masks.append(mask)
    if not features:
        raise ValueError("the training partition has no eligible labeled messages")
    x, y, mask = map(np.stack, (features, targets, masks))
    positives = (mask * y).sum(axis=0)
    negatives = (mask * (1 - y)).sum(axis=0)
    if np.any(positives == 0) or np.any(negatives == 0):
        raise ValueError("each training criterion needs positive and negative labels")
    class_weight = np.minimum(negatives / positives, 12.0)
    return x, y, mask * np.where(y == 1, class_weight, 1), labels


def fit_encoder(x, y, mask, labels):
    features, targets, weights = map(mx.array, (x, y, mask))
    rng = np.random.default_rng(SEED)
    mx.random.seed(SEED)
    params = [
        0.05 * mx.random.normal((BUCKETS, DIMENSIONS)),
        0.05 * mx.random.normal((DIMENSIONS, len(labels))),
        mx.zeros((len(labels),)),
    ]
    first = [mx.zeros_like(p) for p in params]
    second = [mx.zeros_like(p) for p in params]

    def objective(p, batch, truth, weight):
        logits = mx.tanh(batch @ p[0]) @ p[1] + p[2]
        errors = mx.logaddexp(mx.zeros_like(logits), logits) - truth * logits
        return (errors * weight).sum() / weight.sum() + 0.001 * mx.mean(p[0] ** 2)

    grad = mx.value_and_grad(objective)
    before = objective(params, features, targets, weights).item()
    started = time.perf_counter()
    for step in range(1, STEPS + 1):
        idx = mx.array(
            rng.choice(len(x), min(96, len(x)), replace=False).astype(np.int32)
        )
        _, gradients = grad(params, features[idx], targets[idx], weights[idx])
        first = [0.9 * m + 0.1 * g for m, g in zip(first, gradients, strict=True)]
        second = [
            0.999 * v + 0.001 * g**2 for v, g in zip(second, gradients, strict=True)
        ]
        params = [
            p - 0.012 * (m / (1 - 0.9**step)) / (mx.sqrt(v / (1 - 0.999**step)) + 1e-8)
            for p, m, v in zip(params, first, second, strict=True)
        ]
        mx.eval(params, first, second)
    after = objective(params, features, targets, weights).item()
    mx.synchronize()
    if not np.isfinite(after) or not after < before:
        raise RuntimeError("GPU optimization failed to reduce its training objective")
    return params[0], before, after, time.perf_counter() - started


def train(rows, directory):
    mx.set_default_device(mx.gpu)
    if mx.default_device().type != mx.gpu:
        raise RuntimeError("Metal GPU unavailable")
    x, y, mask, labels = matrices(rows)
    encoder, before, after, elapsed = fit_encoder(x, y, mask, labels)
    # Only the shared embedding is needed to compare a new message to a lesson.
    path = directory / "transfer-encoder.safetensors"
    mx.save_safetensors(str(path), {"encoder": encoder.astype(mx.float16)})
    receipt = {
        "algorithm": "supervised content encoder, masked multilabel loss, Adam",
        "feature_contract": "lowercase ASCII words and bigrams, blake2s/32, 1024 bins, log1p/L2, subject weight 2",
        "seed": SEED,
        "gpu_gradient_updates": STEPS,
        "device": str(mx.default_device()),
        "gpu_name": mx.device_info()["device_name"],
        "mlx_version": importlib.metadata.version("mlx"),
        "training_messages": len(x),
        "training_families": len({r["family"] for r in rows}),
        "publisher_labeled_judgments": sum(len(row["judgments"]) for row in rows),
        "criterion_count": len(labels),
        "initial_loss": before,
        "final_loss": after,
        "training_seconds": elapsed,
        "peak_mlx_bytes": mx.get_peak_memory(),
        "weight_shape": [BUCKETS, DIMENSIONS],
        "weight_bytes": path.stat().st_size,
        "weight_sha256": digest(path.read_bytes()),
        "training_ids_sha256": digest(compact(sorted(r["id"] for r in rows))),
    }
    (directory / "training.json").write_bytes(compact(receipt))
    return receipt


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--train", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--train-sha256", required=True)
    args = parser.parse_args()
    data = args.train.read_bytes()
    if digest(data) != args.train_sha256:
        parser.error("training partition digest mismatch")
    rows = [validate_row(strict_json(line)) for line in data.splitlines()]
    if len({row["id"] for row in rows}) != len(rows):
        parser.error("duplicate training arrival")
    args.out.mkdir(mode=0o700)
    print(json.dumps(train(rows, args.out), sort_keys=True))
