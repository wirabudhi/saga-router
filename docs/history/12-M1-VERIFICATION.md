# 12 — M1 Verification: Core Proxy

> Milestone: **M1 — Core Proxy** ([08-ROADMAP.md](./08-ROADMAP.md))
> Verified: 2026-11-07 · rustc 1.99.1 (58cf8f9c3 2026-10-13) · cargo 1.99.1 (5f94df478 2026-08-27)
> Environment: Apple M4 Pro, macOS 27.0.1 (26A434), arm64, repo on external volume

This document records only measured facts, each paired with the command that
produced it. Anything not exercised is marked `NOT VERIFIED` rather than
estimated.

---

## 1. Config change evidence

Requested: route **every** model role through `ag`, and remove `cbai` entirely
for the time being.

File: `~/.omp/agent/config.yml` (backed up first to
`config.yml.bak-pre-ag-20261107075904`).

### 1.1 Zero `cbai` occurrences

```bash
$ grep -n "cbai" ~/.omp/agent/config.yml
$ echo $?
1
```

`grep` exits `1` (no match) and prints nothing: **0 occurrences** of `cbai`
remain. Before the change there were **24**.

```bash
$ grep -c "ag/gemini-3.8" ~/.omp/agent/config.yml
32
```

### 1.2 `modelRoles` (all 13 roles)

| Role | Value |
|---|---|
| `default` | `9router/ag/gemini-3.8-flash-high:high` |
| `kimi_good` | `9router/ag/gemini-3.8-flash-high:high` |
| `frontend` | `9router/ag/gemini-3.8-flash-high:high` |
| `backend` | `9router/ag/gemini-3.8-flash-high:high` |
| `slow` | `9router/ag/gemini-3.8-flash-high:high` |
| `smol` | `9router/ag/gemini-3.8-flash-high:low` |
| `task` | `9router/ag/gemini-3.8-flash-high:low` |
| `title` | `9router/ag/gemini-3.8-flash-high:low` |
| `vision` | `9router/ag/gemini-3.8-flash-high:high` |
| `designer` | `9router/ag/gemini-3.8-flash-high:low` |
| `advisor` | `9router/ag/gemini-3.8-flash-high:high` |
| `memory` | `9router/ag/gemini-3.8-flash-high:high` |
| `plan` | `9router/ag/gemini-3.8-flash-high:high` |

### 1.3 Subagent overrides

```yaml
task:
  agentModelOverrides:
    sonic: "@smol"
    task: "@backend"
```

### 1.4 Presets, thresholds, fallbacks

- `modelPresets.vibe-kimi`: `default` → `9router/ag/gemini-3.8-flash-low:low`,
  `kimi_good` → `9router/ag/gemini-3.8-flash-high:high`.
- `modelPresets.lama`: both roles → `9router/ag/gemini-3.8-flash-high:high`.
- `compaction.modelThresholds`: the two `cbai` keys are gone; a single entry
  remains — `9router/ag/gemini-3.8-flash-high: 400000`.
- `retry.fallbackChains`: every `cbai` target replaced with
  `9router/ag/gemini-3.8-flash-medium` / `-high` / `-low`. Chains now keyed on
  `9router/ag/gemini-3.8-flash-high` and `-medium`, plus the `default`, `slow`,
  `plan`, `vision` aliases.

YAML validity was confirmed by parsing the file (not by eyeballing):

```bash
$ python3 -c "import yaml; d=yaml.safe_load(open('$HOME/.omp/agent/config.yml')); print('YAML OK')"
YAML OK
```

The parsed tree was then printed back role-by-role and matched the table in
§1.2 exactly.

---

## 2. Toolchain and build

```bash
$ . "$HOME/.cargo/env"
$ cargo check --workspace --all-targets
    Finished `dev` profile [unoptimized + debuginfo] target(s)
```

Clean: 0 errors, 0 warnings.

```bash
$ cargo build --release
    Finished `release` profile [optimized] target(s)
$ ls -lh target/release/nr-server
-rwxr-xr-x  7.0M  target/release/nr-server
```

---

## 3. Test results

```bash
$ cargo test --workspace
```

| Target | Tests | Result |
|---|---|---|
| `nr-auth` (lib) | 11 | ok |
| `nr-config` (lib) | 2 | ok |
| `nr-core` (lib) | 105 | ok |
| `nr-db` (lib) | 3 | ok |
| `nr-server` (lib) | 17 | ok |
| `nr-server` (bin) | 0 | ok |
| `tests/api_golden.rs` | 11 | ok |
| `tests/cache_proof.rs` | 2 | ok |
| `tests/proxy_streaming.rs` | 14 | ok |
| `tests/static_ui.rs` | 7 | ok |
| `tests/v1_models.rs` | 12 | ok |
| doc-tests (`nr-core`) | 1 | ok |
| **Total** | **185** | **185 passed, 0 failed** |

Every line reads `test result: ok. N passed; 0 failed; 0 ignored; 0 measured;
0 filtered out`. Totals were summed from the raw output:

```bash
$ cargo test --workspace 2>&1 | grep -E "^test result" \
    | awk -F'[ ;]' '{p+=$4; f+=$7} END {print "passed="p, "failed="f}'
passed=185 failed=0
```

---

## 4. Verified endpoints

Method: the **release binary** (`target/release/nr-server`), a real SQLite
database built from `fixtures/seed.sql`, and a real HTTP mock upstream on
`127.0.0.1:20999` wired in through the fixture connection's
`providerSpecificData.baseUrl`. No in-process test harness is involved in the
table below.

```bash
$ rm -rf /tmp/nr-m1-ag && mkdir -p /tmp/nr-m1-ag/db
$ sqlite3 /tmp/nr-m1-ag/db/data.sqlite < fixtures/seed.sql
$ DATA_DIR=/tmp/nr-m1-ag PORT=20128 ./target/release/nr-server &
```

| # | Endpoint | Request | Result |
|---|---|---|---|
| 1 | `GET /api/health` | — | **200** `{"ok":true,"settingsDbReads":1,"version":"0.1.0"}` |
| 2 | `GET /v1/models` | no key | **401** `{"error":{"message":"Missing API key","type":"authentication_error","code":"invalid_api_key"}}` |
| 3 | `GET /v1/models` | `Bearer sk-nr-fixture-key` | **200**, `object:"list"`, **1389 models** |
| 4 | `POST /v1/chat/completions` | `stream:true` | **200** SSE, 4 chunks + `data: [DONE]` |
| 5 | `POST /v1/chat/completions` | `stream:false` | **200** `chat.completion` JSON |
| 6 | `POST /v1/messages` | `stream:true` | **200** Anthropic SSE: `message_start` → `content_block_*` → `message_delta` → `message_stop` |
| 7 | `POST /v1/messages` | `stream:false` | **200** `{"type":"message",…}` |
| 8 | `GET /dashboard/` | — | **200** `text/html`, 30 190 bytes |

### 4.1 Why `/v1/models` returns 401 without a key

`fixtures/seed.sql` sets `"requireApiKey": true` (line 60). The gate therefore
requires a key even on loopback — `decide_api_key` only exempts loopback when
`requireApiKey` is off. The 401 is the correct, upstream-faithful answer, and
the same route returns 200 with the fixture key. Both the `Authorization:
Bearer` and `x-api-key` headers were accepted.

### 4.2 Model payload sample

```json
{"id":"alicode-intl/qwen3.5-plus","object":"model","created":1793975794,
 "owned_by":"alicode-intl","name":"Qwen3.5 Plus","kind":"llm",
 "provider":"alicode-intl","context_length":1000000, …}
```

1389 entries, `object: "list"`, OpenAI list shape.

---

## 5. Streaming verification

Streaming was verified **live**, through the release binary, against a mock
upstream that emits one frame every 150 ms — so buffering would be visible as a
single late burst rather than incremental arrival.

### 5.1 OpenAI client, OpenAI upstream

```
data: {"id":"chatcmpl-mock","object":"chat.completion.chunk",…,"delta":{"role":"assistant","content":"Hello"},"finish_reason":null}
data: {"id":"chatcmpl-mock",…,"delta":{"content":" from"},"finish_reason":null}
data: {"id":"chatcmpl-mock",…,"delta":{"content":" mock"},"finish_reason":null}
data: {"id":"chatcmpl-mock",…,"delta":{},"finish_reason":"stop"}
data: [DONE]
```

5 `data:` lines: 4 chunks + the terminator, in upstream arrival order.

### 5.2 Anthropic client, OpenAI upstream (translation)

```
event: message_start
event: content_block_start
event: content_block_delta   {"type":"text_delta","text":"Hello"}
event: content_block_delta   {"type":"text_delta","text":" from"}
event: content_block_delta   {"type":"text_delta","text":" mock"}
event: content_block_stop
event: message_delta         {"stop_reason":"end_turn"}
event: message_stop
```

Full Anthropic event protocol produced from an OpenAI upstream, event names
preserved and ordered.

### 5.3 Non-streaming

`stream:false` on both routes returned a single folded JSON object with the
complete text `"Hello from mock"` — i.e. the stream was consumed and folded
correctly rather than leaked as SSE.

### 5.4 What the test suite adds on top

`tests/proxy_streaming.rs` (14 tests) covers what a manual curl cannot easily
assert: first chunk observed *before* the upstream's last chunk
(`streaming_is_incremental_not_buffered`), measured-not-buffered metrics, 10
concurrent streams all completing, `429` mapping in both dialects, missing key
rejected *before* the upstream is contacted, and unresolvable models reporting
`invalid_format` rather than an empty provider.

---

## 6. Process hygiene

Every process started for this verification was stopped and the ports re-checked:

```bash
$ lsof -nP -iTCP:20128 -sTCP:LISTEN   # nr-server
$ lsof -nP -iTCP:20999 -sTCP:LISTEN   # mock upstream
$ pgrep -fl nr-server ; pgrep -f mock_upstream.py
```

All empty — ports free, no lingering `nr-server` or mock processes.

### 6.1 A stale process found during verification

Port 20128 was already bound by a leftover `nr-server` (PID 87922, started
07:54:39, holding `/tmp/nr-m1-verify/db/data.sqlite`). It was an orphan from an
earlier verification run, not a service the user depends on, so it was killed
before the fresh run. This is recorded because the first smoke-test attempt
failed with `AddrInUse` for that reason — not because of a defect in the build.

---

## 7. Endpoint coverage summary

| Route | Covered by |
|---|---|
| `/api/health` | live smoke (§4), `api_golden.rs` |
| `/v1/models` | live smoke (§4), `v1_models.rs` (12 tests) |
| `/v1/chat/completions` | live smoke (§4–5), `proxy_streaming.rs` |
| `/v1/messages` | live smoke (§4–5), `proxy_streaming.rs` |
| `/dashboard/` | live smoke (§4), `static_ui.rs` (7 tests) |

**M1 core proxy verified.** Note that the upstream credential in
`fixtures/seed.sql` (`sk-fixture-secret`) is a placeholder; the live proxy tests
therefore point at a local mock upstream. A real-provider end-to-end call is
`NOT VERIFIED` and requires a live API key.
