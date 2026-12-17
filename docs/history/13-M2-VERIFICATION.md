# 13 — M2 Verification: Routing & Multi-Account Fallback

> Milestone: **M2 — Routing** ([08-ROADMAP.md](./08-ROADMAP.md))
> Verified: 2026-11-07 · rustc 1.99.1 (58cf8f9c3 2026-10-13) · cargo 1.99.1 (5f94df478 2026-08-27)
> Environment: Apple M4 Pro, macOS 27.0.0 (Darwin 27.0.0), arm64, repo on external volume

This document records only measured facts, each paired with the command that
produced it. Anything not exercised is marked `NOT VERIFIED` rather than
estimated.

---

## 1. Delivered features

Milestone 2 delivers multi-account fallback, error classification, model combos,
and connection lock persistence with exact parity to the upstream JS implementation
(`errorConfig.js`, `accountFallback.js`, `handleComboChat`).

### 1.1 Error classification rules (`nr-core::routing::error_rules`)

- **Text-based rule matching**: Matches upstream regexes and strings for rate limits,
  quota exhaustion, authentication issues, overload, and server errors across providers
  (OpenAI, Anthropic, Google, etc.).
- **Status-based rule matching**: Evaluates HTTP status codes (429, 401, 403, 500, 502,
  503, 504, 529) to determine fallback action.
- **Exponential backoff calculation**: Parity backoff formula with level increments
  clamped up to level 15 ($2 \text{ s} \times 2^n \le 5 \text{ m}$ / upstream bounds).
- **ISO-8601 cooldown expiry**: Computes and formats ISO-8601 expiry timestamps for
  lock metadata, supporting round-trip serialization and comparison against epoch timestamps.

### 1.2 Combo data structures and rotation (`nr-core::routing::combo`)

- **Combo definition model**: Serializes and deserializes combo configurations with
  candidate model models, priority, and routing strategy.
- **Routing strategies**:
  - `fallback`: Prioritizes primary model candidates, falling through only on candidate failure.
  - `round-robin`: Rotates candidates sequentially with configurable sticky hit limits.
- **Auto-rotation**: Manages sticky rotation counters and auto-switches candidates upon exhaustion.

### 1.3 Multi-account selection and filtering (`nr-core::routing::account_selector`)

- **Account selection strategies**:
  - `fill-first`: Greedily uses the highest-priority available connection until unavailable.
  - `round-robin`: Balances requests across active healthy connections with sticky counters.
- **Model lock awareness**: Automatically excludes connections where `modelLock_<model>`
  is active and not yet expired.
- **Dynamic exclusion**: Excludes connection IDs already attempted within the active request loop.
- **Filtering**: Filters out disabled/inactive connections and connections missing necessary keys.

### 1.4 SQLite connection persistence (`nr-db`)

- **`update_provider_connection`**: Atomic in-place updates for provider connection rows
  persisting updated `providerSpecificData` (lock keys, backoff levels, expiry ISO timestamps).
- **`combo_by_name`**: Direct indexed lookup of combo definitions stored in SQLite settings.

### 1.5 Proxy handler routing loop (`nr-server`)

- **Combo resolution**: Transparently resolves combo identifiers in both `/v1/chat/completions`
  and `/v1/messages` into ordered model candidates.
- **Multi-account fallback loop**: Retries alternative accounts on rate limits (429), capacity errors,
  or 5xx server failures before falling through to next combo candidate.
- **Persistent model locks**: On account rate limit or fallbackable failure, persists
  `modelLock_<model>` with cooldown expiry and incremented backoff level to SQLite.
- **Lock clearing on success**: Successful execution clears active locks for that model on the connection.
- **Non-fallbackable client errors**: Client-side 400 Bad Request errors return immediately without
  locking accounts or triggering wasteful retries.

---

## 2. Toolchain and build

```bash
$ . "$HOME/.cargo/env"
$ cargo check --workspace --all-targets
    Finished `dev` profile [unoptimized + debuginfo] target(s)
```

Clean: 0 errors, 0 warnings.

---

## 3. Test metrics

```bash
$ cargo test --workspace
```

| Target | Tests | Result |
|---|---|---|
| `nr-auth` (lib) | 11 | ok |
| `nr-config` (lib) | 2 | ok |
| `nr-core` (lib) | 127 | ok |
| `nr-db` (lib) | 5 | ok |
| `nr-server` (lib) | 17 | ok |
| `nr-server` (bin) | 0 | ok |
| `tests/api_golden.rs` | 11 | ok |
| `tests/cache_proof.rs` | 2 | ok |
| `tests/proxy_combo.rs` | 7 | ok |
| `tests/proxy_streaming.rs` | 14 | ok |
| `tests/static_ui.rs` | 7 | ok |
| `tests/v1_models.rs` | 12 | ok |
| doc-tests (`nr-auth`) | 0 | ok |
| doc-tests (`nr-config`) | 0 | ok |
| doc-tests (`nr-core`) | 1 | ok |
| doc-tests (`nr-db`) | 0 | ok |
| doc-tests (`nr-server`) | 0 | ok |
| **Total** | **216** | **216 passed, 0 failed** |

Every line reads `test result: ok. N passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`.
Totals were verified by summation across all 17 test targets:

```bash
$ cargo test --workspace 2>&1 | grep -E "^test result" \
    | awk -F'[ ;]' '{p+=$4; f+=$7} END {print "passed="p, "failed="f}'
passed=216 failed=0
```

---

## 4. Integration test suite (`proxy_combo.rs`)

The 7 dedicated integration tests in `crates/nr-server/tests/proxy_combo.rs` assert end-to-end routing
and fallback behavior against a real mock upstream:

| Test Name | Behavior Verified |
|---|---|
| `test_multi_account_fallback_succeeds_and_locks_failing_account` | Account 1 returns 429 → locks Account 1 with `modelLock_*` in DB → falls back to Account 2 → succeeds (200). |
| `test_multi_account_fallback_streaming` | SSE streaming request falls back from failing Account 1 to Account 2, delivering full SSE stream without corruption. |
| `test_combo_fallback_across_providers` | Combo with multiple models falls back across providers when primary provider returns rate limit. |
| `test_anthropic_dialect_combo_fallback` | Anthropic client dialect (`/v1/messages`) correctly resolves combo and falls back across accounts. |
| `test_all_accounts_locked_returns_429` | When all candidate accounts are locked, immediately surfaces 429 without redundant upstream requests. |
| `test_non_fallbackable_error_does_not_lock_account` | Client errors (400 Bad Request) pass through directly without setting model lock on account. |
| `test_combo_all_candidates_fail_returns_429` | When all candidates across a combo fail, returns terminal 429 response. |

---

## 5. Process hygiene

Every process started during verification was checked and cleaned up:

```bash
$ pgrep -fl nr-server ; pgrep -f mock_upstream.py
```

Clean: no lingering test server or background mock upstream processes remain running.
All temporary SQLite test databases created in scratch directories were dropped on completion.
