# Development qualification for Rail's Jev question

Run the harness from the Rail checkout using Python 3.10–3.14. The package uses the GEPA 0.1.4 optimizer with a Rail adapter. The only mutable component is the shared `context_rule`. Every request retains Rail's task text, the user's trimmed criterion, strict Noul thresholds and pinned `jev-1.14.0`. [GEPA optimizer](https://github.com/gepa-ai/gepa/blob/v0.1.4/src/gepa/api.py) · [TypeSafe System One](https://docs.typesafe.ai/api/system-one)

Create and activate a fresh virtual environment, then install the base wheel pinned by SHA-256 in `requirements.txt`. This example uses Python 3.14.

```sh
gepa_env=$(mktemp -d)
python3.14 -m venv "$gepa_env"
. "$gepa_env/bin/activate"
python -m pip install --require-hashes --only-binary=:all: -r scripts/gepa_qualification/requirements.txt
```

The following command exercises the full CLI against a zero-cost synthetic loopback provider and replays the recorded responses after that provider shuts down. The tests verify proposal, scoring and freeze mechanics. Their deliberately constructed probabilities do not establish Jev accuracy.

```sh
python -B -m unittest discover -s scripts/gepa_qualification/tests -v
```

## Run a preregistered study

```sh
python -B -m scripts.gepa_qualification \
  --development docs/jev-split-inboxes/fixtures/gepa/development.jsonl \
  --selection docs/jev-split-inboxes/fixtures/gepa/validation.jsonl \
  --protocol protocol.json --replay recorded/responses.jsonl --out replay-run
```

Supply the exact approved protocol and a fresh output directory. Use `--loopback-config bridge.json` in place of `--replay` for an authorized evaluator and reflector. The harness has no hosted-client or credential lookup. It only accepts a numeric loopback HTTP address. Offline replay checks every operation and payload against a recorded digest, in order, and requires the recording to end at the same point.

Each corpus line has `id`, `family`, `sender`, a canonical Rail `state` and a `judgments` array. Each judgment has `id`, `criterion`, `expected` and boolean `important`. Expected labels are `include`, `exclude` or `uncertain`. Keep senders, thread IDs, template families and states disjoint between partitions. GEPA receives only development rows. Both its training minibatches and its internal candidate ranking use that partition. Selection starts once GEPA returns and the harness writes all three candidate texts. An independent evaluator owns the blind partition.

An optional `teach` array describes how an earlier correction should affect a later conversation. Each entry names a unique `case`, a `split` judgment ID, an `expected` personal choice and one or more `earlier` entries with an `arrival` ID and an Include or Exclude `choice` in lowercase. The earlier message must belong to the same account, split and criterion in the same partition. Build the Rust evaluator with `cargo build --locked --workspace --example teach_eval`. Supply its path with `--teach-evaluator` and pin its SHA-256 in the protocol. A paired run scores the shared response and the decision after teaching. The remote question contains only the ordinary Jev inputs.

| Protocol field | Contract |
| --- | --- |
| `schema_version`, `run_id` | Integer 1 and a unique study run identifier. |
| `model`, `reflection_model` | `jev-1.14.0` and the explicitly authorized, pinned reflector identity. |
| `development_sha256`, `selection_sha256` | SHA-256 of each complete, unmodified JSON Lines file, including its line endings. |
| `limits` | Integer ceilings for `attempts`, `input_tokens`, `output_tokens`, and `cost_microusd`, shared across the control, optimization and selection. One dollar is 1,000,000 microdollars. |
| `per_call` | Objects `jev` and `reflect`, each containing hard pre-dispatch maxima for `input_tokens`, `output_tokens` and `cost_microusd`. |
| `optimizer` | Integer `seed`, `max_metric_calls`, `max_proposals` and `minibatch`. Metric calls count GEPA example evaluations. The separate accounting ledger covers actual transport attempts and reflection. |
| `thresholds` | Ordered list of strict lower/upper threshold pairs for selection, including the current release's `[0.3, 0.7]`. |
| `template_versions` | Optional distinct positive Rust `u32` versions above one for `handwritten` and `gepa`. Defaults are 2 and 3. Reserve fresh versions when qualifying different wording for a future release. Identical wording keeps its original version. |
| `max_extra_important_misses` | Preregistered maximum excess missed important positive judgments relative to baseline. Both incorrect exclusions and abstentions count as misses. |

The integration test contains a complete protocol and local adapter. Its zero-dollar limits and artificial token counts apply only to that fixture. [Example and acceptance checks](tests/test_cli.py)

## Bridge contract

`bridge.json` contains a single `url` field, for example `{"url":"http://127.0.0.1:8080/bounded"}`. The local bridge owns upstream provider authorization, spend across concurrent and prior runs, pricing and hard token guarantees. A provider estimate or token count received after an unbounded call cannot guarantee a limit. A bridge may advertise limits only when it can enforce every bound before incurring cost and account for the complete operation. Pointing the harness at a generic proxy or directly at a provider cannot satisfy this protocol.

The harness first reads the bridge capabilities with a local HTTP GET. A compatible, authorized bridge answers with the following JSON, using the reflector identity in the study protocol.

```json
{
  "protocol": "rail-gepa-bounded-v1",
  "one_attempt_per_post": true,
  "durable_run_limits_and_attempt_ids": true,
  "guaranteed_before_dispatch": ["input_tokens", "output_tokens", "cost_microusd"],
  "models": {"jev": "jev-1.14.0", "reflect": "fictional-reflector-v1"}
}
```

Every subsequent POST has `run_id`, monotonic `sequence`, `operation`, `request_sha256`, `run_limits`, `max_usage` and `payload`. The digest covers compact, UTF-8, recursively key-sorted JSON for `{"operation": ..., "payload": ...}`. The bridge must durably reject duplicate `(run_id, sequence)` pairs and changed run limits, enforce cumulative and per-call limits before upstream dispatch, perform at most one upstream attempt and use the pinned model. The first POST is one fixed synthetic color control. A transport error, invalid envelope, model mismatch, missing usage, incorrect answer or uncertain control stops the run.

- A `jev` payload is Rail's ordinary `{model, state, questions}` object, in sorted 60 KiB batches. The result is a System One response with exactly the requested Noul answers and its provider token usage.
- A `reflect` payload carries the pinned model, a reflection instruction, fixed task, current component and scored development trajectories. The result has exactly the pinned `model` and a new `context_rule`.
- Both operations return `{"result": ..., "usage": {"input_tokens": 42, "output_tokens": 10, "cost_microusd": 0}}`. The numerical values here illustrate the schema. The bridge must report authoritative totals with conservative integer microdollar accounting. Jev's own token counts must match the bridge.

Each attempted call is reserved and synced to disk before dispatch. A failed call with unknown consumption keeps its full reservation outstanding. Stop and reconcile the ledger before considering any further hosted study. Keep the maximum across all current and prior research runs within the approved research allowance.

## Pinned local reflector on macOS

`python -B -m scripts.gepa_qualification.local_reflector --manifest MANIFEST --weights GGUF --runtime /opt/homebrew/bin/llama-server --evidence NEW.json` accepts one GEPA `reflect` payload on standard input. On a successful completion, standard output contains `{"result":{"model":"…","context_rule":"…"},"usage":{"input_tokens":…,"output_tokens":…,"cost_microusd":0}}`. Reserve a single local proposal in the run ledger and use an exclusive evidence path. A failure ends that attempt. The parent reads the sealed evidence before considering any further study action.

The model identifier is `phi3-mini@sha256:633fc5be925f9a484b61d6f9b9a78021eeb462100bd557309f01ba84cac26adf`. The runner verifies the model manifest, GGUF, native executable and inference libraries. It admits one or two traces from the pinned development corpus and checks their criteria and labels. A two-thread llama.cpp process runs with IP networking denied and a private Unix socket. Its native tokenizer measures the complete prompt before one completion. The combined limit is 4,096 tokens with 128 reserved for generation. The receipt contains actual prompt and generated token counts, the stop reason, truncation status, elapsed time, CPU time and peak child memory. The process has a 120-second wall limit.

Pass `--device metal` to offload reflection to the Apple GPU. A successful Metal receipt records the loaded layer count from the pinned native runtime. This generates a candidate question. It still needs evaluation against the saved criterion and the existing question.

For a separate supervised experiment on public labels, run `python -B -m scripts.gepa_qualification.train_transfer --train TRAIN.jsonl --train-sha256 SHA256 --out NEW_DIR` in an environment with MLX and NumPy. It fits a 16-dimensional encoder on the local Metal GPU and writes the exported weights and a training receipt. Keep evaluation families outside the training and selection partitions. A gain on public labels also needs a separate test of account-specific corrections before the weights belong in Rail.

Evaluate each proposed context rule on whether it preserves the saved criterion, treats mail as evidence and handles missing facts correctly. A local trial produced valid JSON but reversed the missing-evidence instruction. The reflector's counters measure its own inference. For the strict Jev study, the bridge must enforce separate ceilings of 12,288 input tokens and 1,024 output tokens before dispatch.

## Results

The new directory contains the input and source digests in `manifest.json`, attempt reservations and settlements in `ledger.jsonl`, and the ordered response cache in `responses.jsonl`. GEPA's development ranking, proposal digests and three templates are in `arms.json`. A seed retained by GEPA is identified explicitly.

Replay verifies the recording's complete byte digest and original protocol against the adjacent `outcome.json`. For a standalone recording, pass its independently frozen digest with `--replay-sha256`. The replay report distinguishes recorded usage from newly incurred hosted charges.

`selection.json` records per-arrival probabilities and quality and usage counts for each arm, including the current wording, at every preregistered threshold pair. It retains the fixed production operating point. An arrival that either contains a wrong automatic decision or requires an unresolved decision counts once toward review. The report also breaks out those two groups. A failed selection run writes technically unobserved counts to `selection-incomplete.json`.

The selector requires exactly matched automatic judgment coverage, the important-miss tolerance, and attempts and billed input tokens at or below baseline. Wording with more escaped JSON bytes can force another request at Rail's 60 KiB boundary and fails the packing gate. Among eligible arms the selector chooses strictly fewer wrong automatic judgments. Ties retain the earlier arm or threshold, starting with the current release. A threshold-only gain on the current wording has its own flag.

`freeze.json` binds the selected Rust template document (version, task and context rule), hash and thresholds to the protocol hash. It also freezes all three arms at the released operating point for independent blind comparison. The study counts model-eligible fictional judgments. Production measurements per 100 eligible arrivals include conversations resolved by local filters, manual choices and cached answers. Measure the human review rate on representative traffic. [Split inbox behavior](../../docs/reading.md#split-inboxes)

## Evaluate the frozen question

The independent evaluator verifies the SHA-256 of the public selection report and recomputes all three arms against the public labels before opening the sealed data. At the release thresholds, GEPA must make fewer wrong automatic decisions than each fixed comparator at equal coverage, with no additional important misses. It must also meet the current wording's request and token limits. For an older freeze that lacks a selection-report digest, replay the saved public responses to produce a verified freeze. Obtain the freeze and recording digests from the corresponding study records. From the checkout, score an existing blind recording with the following command.

```sh
python -B -m scripts.gepa_qualification.blind_report \
  --run-dir "$study_run" --protocol "$protocol" --freeze-sha256 "$freeze_sha" \
  --development docs/jev-split-inboxes/fixtures/gepa/development.jsonl \
  --selection docs/jev-split-inboxes/fixtures/gepa/validation.jsonl \
  --corpus "$sealed_dir/corpus.jsonl" --controls "$sealed_dir/controls.json" \
  --recording "$blind_recording" --recording-sha256 "$recording_sha"
```

For an authorized fresh capture, use `--loopback-config bridge.json` in place of the two recording arguments. The evaluator verifies the original bridge ledger and each settlement, continues the same run ID and sequence, and charges the remaining study budget. The bridge receives only Rail's ordinary Jev request. Labels, pair controls and family names stay with the evaluator. Each arm sees the same arrivals in corpus order, starting with the current wording, followed by the handwritten wording and then GEPA.

A run creates `blind-report/` once. A complete report includes per-family results, paired controls, a family-resampled 95% interval, request counts and billed tokens. An interrupted capture retains its ledger. Reconcile outstanding reservations before another capture. To assess the release, compare attempts and billed input tokens on identical arrivals through the production scheduler, including retries and inputs near the 60 KiB request limit. Evaluate review burden separately on representative incoming mail.
