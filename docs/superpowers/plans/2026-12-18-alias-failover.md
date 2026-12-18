# Model Alias Failover Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give each model alias ordered fallback targets that cool down on HTTP 429, recover after their reset time, and always prefer the highest-priority eligible target.

**Architecture:** Persist ordered targets in the existing alias store, preserve legacy single-target files and API calls, capture reset metadata in provider errors, keep cooldowns in a small in-memory module keyed by resolved target, and apply 429 failover in the shared API routing paths before streaming starts. Direct model IDs keep current behavior.

**Tech Stack:** Existing Rust gateway (axum, reqwest, serde, chrono, tokio), existing alias HTML page, existing provider usage tracker. No new dependencies.

**Spec:** [Model alias failover](../specs/2026-12-18-alias-failover-design.md)

## Global Constraints

- Do not commit, bump the version, push, or deploy. The owner approves commits separately.
- No new dependencies; use existing crates and helpers.
- Preserve legacy single-string aliases on load and API save; new saves persist ordered arrays.
- Every target in an alias must share one wire surface; never translate protocols.
- Fail over only on HTTP 429, only before a response or stream starts. Non-429 errors and mid-stream errors never retry.
- Preserve each target's original 429 status and body. If all targets are cooling, return the saved 429 for the earliest reset; ties follow alias order.
- Reset precedence: 429 headers, 429 provider body, existing usage snapshot, then 60 seconds from receipt.
- Dependency-free cooldown state is in memory and keyed by resolved `provider/model`; restarts clear it.
- Per-candidate auth, subscription, free-only, surface, model-ID patching, and usage behavior remain enforced.
- TDD: write the named failing tests first, confirm failure, implement the smallest change, rerun. Finish with `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked`.

## Review Focus

1. A legacy `{"default/fast":"openai/gpt-4o"}` file and PUT payload still load, route, and return both `target` and `targets`.
2. Mixed-surface and duplicate targets are rejected without changing the active mapping; an alias with an unavailable target skips it and tries the next target.
3. A non-429 error returns immediately and never cools a target; a 429 after stream start never replays.
4. Codex `resets_at` beats `resets_in_seconds`; multiple exhausted usage windows use the latest reset; past/invalid resets use the 60-second fallback.
5. All-cooling responses return the saved original 429 body/status for the earliest reset, with alias-order tie-breaking, without calling any provider.

---

### Task 1: Ordered alias storage, validation, resolution, and compatible API

**Files:**
- Modify: `src/aliases.rs`
- Modify: `src/discovery.rs`
- Modify: `src/api/mod.rs` tests and `tests/aliases_e2e.rs`, `tests/free_model_catalog.rs` existing map fixtures
- Test: unit and HTTP tests inside `src/aliases.rs` and `src/discovery.rs`

**Interfaces:**
- Produces: `type AliasTargets = Vec<String>`; `AliasStore::targets(&self, alias: &str) -> Option<AliasTargets>`; `AliasStore::snapshot(&self) -> BTreeMap<String, AliasTargets>`; `AliasStore::replace` and `replace_checked` take `BTreeMap<String, AliasTargets>`.
- Produces: `ModelRegistry::replace_aliases(&self, map: BTreeMap<String, AliasTargets>) -> io::Result<()>`; `ModelRegistry::resolve_candidates(&self, requested: &str) -> Option<Vec<(String, String)>>`; `resolve` returns the first candidate.
- Produces: `GET /api/aliases` entries contain `id`, `targets` (ordered target strings), `target` (first target), `surface`, `available`; `PUT /api/aliases` accepts each value as a string or string array.

- [ ] **Step 1: Write failing storage and resolution tests**

Add tests asserting:

```rust
// src/aliases.rs
#[test] fn aliases_load_accepts_legacy_string_and_persists_ordered_lists() {
    // load {"default/fast":"openai/a"} -> snapshot value vec!["openai/a"]
    // replace with vec!["openai/a","openai/b"], reload -> exact ordered vec
}
#[test] fn aliases_reject_empty_and_duplicate_targets() {
    // {"default/fast":[]} and {"default/fast":["openai/a","openai/a"]} both error
}
// src/discovery.rs
#[test] fn alias_candidates_keep_order_and_skip_unavailable_targets() {
    // alias ["openai/gpt-4o","missing/model","openai/gpt-4o-2"] -> available pair in order
    // mixed chat + messages surfaces -> replace_aliases errors and old map stays
}
#[test] fn alias_resolution_uses_first_available_candidate() {
    // resolve alias returns the first valid (provider, model)
}
```

Add an HTTP test in `src/aliases.rs` proving PUT accepts `{"default/fast":"openai/gpt-4o"}` and `{"default/fast":["openai/gpt-4o","openai/gpt-4o-mini"]}`, and GET returns `targets` in order with `target` equal to the first target.

- [ ] **Step 2: Run the focused tests and verify failure**

Run: `cargo test --locked aliases_ -- --nocapture` and `cargo test --locked alias_candidates_keep_order -- --nocapture`.
Expected: compile/test failure because mappings still accept only `String` and no candidate API exists.

- [ ] **Step 3: Implement ordered storage and compatibility**

In `src/aliases.rs`, load each JSON value via an untagged `One(String)` / `Many(Vec<String>)` input; normalize to a non-empty ordered `Vec<String>`. Validate target format, duplicates, and existing alias argument rules. Save arrays only. Update `aliases_response` to emit `targets` plus the first `target`; keep `surface`/`available` lookup through `alias_models`.

In `src/discovery.rs`, validate every new/retargeted candidate is available with a known surface and that available targets in one alias have equal `ModelSurface`. Keep existing unavailable mappings retained when unchanged. Implement `resolve_candidates` in target order, skipping unavailable candidates; `resolve` delegates to the first candidate. Make `alias_models_from` identify each alias using its first available target so `/v1/models` keeps one `target` and the correct surface.

Update existing tests/fixtures that construct `BTreeMap<String, String>` to single-item vectors; keep legacy string JSON fixtures as compatibility coverage.

- [ ] **Step 4: Run focused and regression tests**

Run: `cargo test --locked aliases_ -- --nocapture` and `cargo test --locked alias_candidates -- --nocapture`.
Expected: all pass, including legacy save/load and ordered candidate resolution.

### Task 2: Multi-target alias dashboard

**Files:**
- Modify: `src/aliases_page.html`
- Test: `src/aliases.rs` page test

**Interfaces:**
- Consumes Task 1 API `targets` array and PUT array values.
- Produces dashboard controls for ordered targets per alias: add target, move up, move down, remove.

- [ ] **Step 1: Write a failing page test**

Add `aliases_page_exposes_ordered_target_controls` asserting the HTML contains `Add target`, `Move up`, `Move down`, and a target-list container; assert the save script sends each alias value as an array of ordered target IDs.

- [ ] **Step 2: Run the focused test and verify failure**

Run: `cargo test --locked aliases_page_exposes_ordered_target_controls -- --nocapture`.
Expected: failure because the page has one select per alias.

- [ ] **Step 3: Implement the editor**

Change each alias row to hold an ordered list of target selects. Add target appends an empty select; Move up/down swaps adjacent entries; Remove deletes one entry (never allow empty target list on save). Render legacy responses without `targets` as `[alias.target]`. Save sends `{aliases: {id: [targetId, ...]}}`. Keep existing unavailable-target display, duplicate-name validation, auth behavior, and save status copy. Mention 429 failover briefly in the page help text.

- [ ] **Step 4: Run the focused test**

Run: `cargo test --locked aliases_page_exposes_ordered_target_controls -- --nocapture`.
Expected: pass.

### Task 3: Provider 429 reset metadata and parsing

**Files:**
- Create: `src/rate_limit.rs`
- Modify: `src/lib.rs`, `src/provider.rs`
- Modify: `src/providers/openai.rs`, `src/providers/anthropic.rs`, `src/providers/go.rs`, `src/providers/openai_codex.rs`
- Modify: error pattern matches in `src/api/openai.rs`, `src/api/mod.rs`, provider tests

**Interfaces:**
- Produces: `pub fn reset_at_from_http(kind: UpstreamKind, headers: &reqwest::header::HeaderMap, body: &serde_json::Value, now: u64) -> Option<u64>` returning Unix epoch seconds and `pub fn now_unix() -> u64`.
- Changes `ProviderError::Http` to `Http { status: u16, body: Value, reset_at: Option<u64> }` and adds `ProviderError::reset_at(&self) -> Option<u64>`.
- Existing status/body relay behavior is unchanged; only 429 construction records `reset_at`.

- [ ] **Step 1: Write failing reset parser tests**

Add tests in `src/rate_limit.rs` asserting:

```rust
// Retry-After integer seconds: Openai, Retry-After: 7 at now=100 -> Some(107)
// OpenRouter X-RateLimit-Reset ms epoch -> epoch seconds
// Anthropic RFC3339 anthropic-ratelimit-requests-reset -> epoch seconds
// OpenAI x-ratelimit-reset-requests duration such as "6m0s" -> now + 360
// Codex body: error.type=usage_limit_reached, resets_at=1_800_000_000,
//   resets_in_seconds=7922 -> Some(1_800_000_000); without resets_at -> now + 7922
// non-429 or malformed values -> None
```

Add a provider test using a local mock 429 with `Retry-After: 7` asserting `ProviderError::Http { status: 429, reset_at: Some(_), .. }` keeps the upstream JSON body unchanged.

- [ ] **Step 2: Run the focused tests and verify failure**

Run: `cargo test --locked rate_limit -- --nocapture`.
Expected: compile failure because the module and error field do not exist.

- [ ] **Step 3: Implement parsing and capture headers before body consumption**

Implement `src/rate_limit.rs`: parse `Retry-After` (integer seconds or HTTP date) first; then provider-specific headers (`x-ratelimit-reset` ms epoch for OpenRouter; Anthropic RFC3339 reset headers taking the latest future value; OpenAI-compatible reset durations for request/token windows taking the latest future value); then Codex error body `resets_at` epoch seconds, falling back to `now + resets_in_seconds`. Only return a future absolute timestamp.

Add `reset_at: None` to all non-429 constructors and update all matches with `..`. In OpenAI-compatible `chat_completions`, Anthropic `messages`, OpenCode Go relays, and Codex `relay`, read headers before consuming the body; on status 429 set `reset_at` with `reset_at_from_http(kind, headers, &body, now_unix())`. Keep existing usage-header extraction on success.

- [ ] **Step 4: Run focused and existing provider tests**

Run: `cargo test --locked rate_limit -- --nocapture` and `cargo test --locked providers:: -- --nocapture`.
Expected: all pass; existing error body/status assertions remain green.

### Task 4: Cooldown store, all-cooling selection, and usage reset fallback

**Files:**
- Create: `src/alias_failover.rs`
- Modify: `src/lib.rs`, `src/usage.rs`
- Test: module tests in both files

**Interfaces:**
- Produces `pub const FALLBACK_COOLDOWN_SECS: u64 = 60;`
- Produces `pub fn target_key(provider: &str, model: &str) -> String` (`"{provider}/{model}"`).
- Produces `pub struct SavedError { pub status: u16, pub body: Value }`, `pub struct Cooldown { pub reset_at: u64, pub error: SavedError }`, and `#[derive(Clone, Default)] pub struct CooldownStore` with `new()`, `get(&self, target: &str, now: u64) -> Option<Cooldown>`, `record(&self, target: &str, reset_at: u64, status: u16, body: Value)`, and `cooling_error(&self, targets: &[String], now: u64) -> Option<SavedError>`.
- Produces `pub fn effective_reset_at(candidate: Option<u64>, now: u64) -> u64` returning `candidate` only when it is greater than `now`, else `now + FALLBACK_COOLDOWN_SECS`.
- Produces `pub async fn UsageTracker::exhausted_reset_at(&self, provider: &str, now: u64) -> Option<u64>` returning the latest future absolute reset (`snapshot_updated_at + reset_secs`) among windows with `used_percent >= 100.0`.

- [ ] **Step 1: Write failing cooldown and usage tests**

Add tests asserting:

```rust
// alias_failover.rs
#[test] fn cooldown_expires_and_records_latest_error() {
    // new store is empty; record at 100 until 160; get(...,159)=Some(original
    // body/status), get(...,160)=None; record again replaces old
}
#[test] fn all_cooled_returns_earliest_reset_and_breaks_ties_by_alias_order() {
    // targets [a,b,c], resets a=200,b=150,c=150 -> saved body b
}
#[test] fn fallback_is_sixty_seconds_only_for_missing_or_past_resets() {
    // effective_reset_at(None,100)=160; Some(99)=160; Some(200)=200
}
// usage.rs
#[test] fn exhausted_usage_uses_latest_reset_window() {
    // snapshot updated_at=1000, windows 100% at 30s and 100% at 120s -> 1120
    // 50% window, past reset, and zero reset do not win
}
#[test] fn opencode_rate_limited_status_is_treated_as_exhausted() {
    // status "rate-limited" with percent 100/resetsAt yields a 100% window
}
```

- [ ] **Step 2: Run the focused tests and verify failure**

Run: `cargo test --locked alias_failover -- --nocapture` and `cargo test --locked exhausted_usage -- --nocapture`.
Expected: compile failure because the module and usage method do not exist.

- [ ] **Step 3: Implement cooldown storage and usage lookup**

Implement `CooldownStore` with an `Arc<Mutex<HashMap<String, Cooldown>>>`, removing expired entries on read/record where convenient. `cooling_error` examines targets in input order, ignores non-cooling targets, chooses minimum `reset_at`, and returns its cloned saved error.

Add `exhausted_reset_at` to `UsageTracker`; add a private testable `exhausted_reset_at_in(data, updated_at_secs, now)` helper. Compute `updated_at_secs + reset_secs` for windows with used percent at least 100 and a reset, keep only timestamps greater than `now`, and return the latest. In the OpenCode usage parser read `status` and treat `"rate-limited"` as 100% when computing the window.

- [ ] **Step 4: Run the focused tests**

Run: `cargo test --locked alias_failover -- --nocapture` and `cargo test --locked exhausted_usage -- --nocapture`.
Expected: pass.

### Task 5: Integrate 429 failover into OpenAI and Anthropic routing

**Files:**
- Modify: `src/api/mod.rs`, `src/api/openai.rs`, `src/api/anthropic.rs`
- Modify: `src/server.rs`, `src/setup.rs`, `src/pages.rs` AppState constructors
- Modify: `src/provider.rs` test-helper module to add a scripted provider
- Modify: `src/api/mod.rs`/`src/api/openai.rs`/`src/api/anthropic.rs` tests

**Interfaces:**
- Adds `pub alias_cooldowns: crate::alias_failover::CooldownStore` to `AppState`, initialized empty in every constructor.
- Adds `api::saved_error_response(saved: SavedError) -> Response` returning the saved status/body JSON exactly like existing upstream HTTP errors.
- Adds a test-only `ScriptedProvider` with `push_error(ProviderError)`, `push_stream_error(ProviderError)`, `push_ok()`, and shared call counter.

- [ ] **Step 1: Write failing routing tests**

Add tests asserting:

```rust
#[test] async fn alias_429_falls_back_and_all_cooling_returns_earliest_saved_body();
// primary returns 429 body A reset +100, secondary returns SSE -> client gets SSE
// both return 429: earliest reset saved body is returned; next request calls no provider
#[test] async fn alias_non_429_and_direct_requests_do_not_fail_over();
// 500 from primary returned immediately; direct model 429 does not record cooldown
#[test] async fn alias_after_expiry_retries_top_target_and_switches_back();
// expired cooldown for primary, primary returns SSE -> used instead of secondary
#[test] async fn alias_mid_stream_429_never_retries_or_cools();
// stream emits one event then a 429 error; secondary calls=0 and cooldown stays empty
#[test] async fn alias_shared_target_uses_same_cooldown_across_aliases();
// two aliases pointing at the same provider/model share one cooldown entry
#[test] async fn alias_429_uses_usage_reset_when_response_has_none();
// 429 reset_at None + usage exhausted window 120s -> cooldown until now+120
#[test] async fn alias_failover_applies_to_chat_responses_and_messages();
// one alias on each surface falls through to its next same-surface target
#[test] async fn alias_failover_respects_subscription_and_policy_per_candidate();
// denied primary is skipped; allowed secondary serves; denied-only returns existing error
```

- [ ] **Step 2: Run the focused tests and verify failure**

Run: `cargo test --locked alias_429 -- --nocapture` and `cargo test --locked alias_failover_ -- --nocapture`.
Expected: fallback tests fail because routing calls only the first resolved target.

- [ ] **Step 3: Implement alias failover routing**

For requests whose model starts with `default/`, use `resolve_candidates`; direct IDs keep the existing single-target path and never read/write cooldowns.

For each alias candidate in order, apply existing subscription, free-only policy, provider availability, and wire-surface checks; collect eligible candidates while retaining the first existing check error for the no-eligible case. If all eligible targets are cooling, return the saved error. Otherwise call ready eligible providers in order, rebuilding the byte-faithful stripped body for each target. On `ProviderError::Http` with status 429: get reset from `error.reset_at()` or `state.usage.exhausted_reset_at(provider, now).await`, apply `effective_reset_at`, save status/body in `alias_cooldowns`, and continue. On any other error return the existing translated response immediately. On success relay the stream normally. If all eligible targets are cooling, return `saved_error_response` for `cooling_error` without calling any provider.

Use the same logic for OpenAI chat/responses and Anthropic messages, preserving each surface's existing error shapes for policy/surface/transport failures. Update every `AppState` literal to include `alias_cooldowns: Default::default()`.

- [ ] **Step 4: Run focused tests**

Run: `cargo test --locked alias_429 -- --nocapture` and `cargo test --locked api:: -- --nocapture`.
Expected: pass.

### Task 6: End-to-end HTTP evidence, docs, and full verification

**Files:**
- Modify: `tests/aliases_e2e.rs`
- Modify: `README.md` alias section
- Test: `tests/aliases_e2e.rs`

**Interfaces:**
- Consumes Task 1-5 API and routing behavior.

- [ ] **Step 1: Add a failing end-to-end failover test**

Add `alias_http_multi_target_failover_and_saved_429` using two local mock upstreams: save `{"default/fast":["one/m","two/m"]}` through `PUT /api/aliases`; primary returns 429 with an identifiable original JSON body and reset; secondary returns SSE; assert the request succeeds through secondary and `/v1/models` reports the first target. Make both upstreams return 429 in a second case and assert the returned 429 body is the earliest-reset target's saved body. Also verify legacy string payload still returns 200.

- [ ] **Step 2: Run the focused test and verify failure**

Run: `cargo test --locked --test aliases_e2e alias_http_multi_target_failover_and_saved_429 -- --nocapture`.
Expected: failure because multi-target save/failover is not yet wired end to end.

- [ ] **Step 3: Update alias docs and copy**

Update `README.md` Model aliases section with ordered target syntax, legacy string compatibility, 429 failover/reset behavior, 60-second fallback, all-cooling original-response behavior, in-memory cooldowns, and same-surface constraint. Ensure alias page help text matches.

- [ ] **Step 4: Run full verification**

Run:

```bash
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
# only if any Pi extension files changed (none planned):
npm --prefix agent/pi/extensions/aiproxy run typecheck && npm --prefix agent/pi/extensions/aiproxy test
```

Expected: fmt and Clippy clean; all Rust tests pass, including every new alias failover test; no unrelated files changed; no commits made.
