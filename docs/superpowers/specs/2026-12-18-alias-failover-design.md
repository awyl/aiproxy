# Model alias failover

**Draft for approval · 2026-12-18**

Add ordered fallback targets to model aliases. A client still requests one alias. When an upstream returns HTTP 429, aiproxy remembers the target's reset time, tries the next target, and returns traffic to higher-priority targets after they recover. No implementation is authorized until this design is approved.

## Intent

A stable alias such as `default/planner` should survive one upstream model reaching its usage limit. The user wants:

- more than one target per alias, in priority order;
- failover to the next target on HTTP 429;
- record of when the exhausted target can return;
- automatic return to a higher-priority target once it is eligible again;
- when every target is cooling down, return the original saved 429 for the target with the earliest reset time.

I think this keeps agents on one model name while the upstream account, model, or provider changes underneath them.

## Approaches

- **Ordered targets in each alias (chosen):** extend the existing alias record from one target to an ordered list. Routing, cooldown state, validation, dashboard, and API share one place. Common upstream configuration stays untouched.
- **Separate fallback rules:** keep aliases single-target and add another routing layer. More flexible for sharing fallback groups, but duplicates alias configuration and makes `default/` resolution have two sources of truth. Rejected.
- **Client-side fallback:** each agent retries other models. No central cooldown, every client must know alternatives, and usage data is lost. Rejected.

## Scope and non-goals

In scope:
- ordered alias targets in persisted state, API, dashboard, and `/v1/models` alias entries;
- 429 failover for OpenAI, Anthropic, OpenRouter, MiniMax, Z.AI, OpenCode Go, OpenAI Codex, and NVIDIA upstreams;
- cooldown/reset discovery from response headers, response bodies, and existing provider usage data;
- returning saved upstream 429 responses when all targets are cooling;
- preserving existing authentication, free-only policy, subscription gates, wire-surface checks, byte-faithful model patching, usage headers, and streaming behavior.

Not in this change:
- failover for non-429 errors such as 5xx, timeouts, 401, 403, or 402;
- translating requests between chat-completions, messages, and responses wire formats;
- retrying after a response or stream has started (mid-stream 429 cannot be replayed safely);
- background health probes or machine-learning selection;
- persisting cooldown state across gateway restarts;
- fallback for direct upstream/model IDs; direct IDs keep current behavior;
- adding new provider usage integrations.

## Alias data and validation

- Persist each alias as an ordered target list in `aiproxy-aliases.json`. Load legacy string values as one-element lists so existing aliases migrate without loss. New saves write arrays.
- The API and dashboard accept ordered arrays. `GET /api/aliases` returns `targets` and keeps `target` as the first target for compatibility. `/v1/models` continues to expose an alias `target`; use the first available target and preserve alias metadata behavior.
- Require at least one target. Reject empty names, missing/unknown targets (for new mappings), duplicate targets in one alias, and alias chains as today.
- Require every target in one alias to have the same wire surface. A client sends one request shape; a chat-completions request cannot be replayed against a messages or responses target. Existing aliases with a single target remain valid.
- Retain existing behavior for persisted unavailable targets: they remain editable but are not offered or routed. A request tries eligible targets in order; if a target is unavailable or fails existing subscription/free-only checks, it is skipped without bypassing those checks. If no target is eligible, return the existing error for the first candidate.
- The alias dashboard edits a priority-ordered target list: add, remove, and reorder targets. Existing alias management auth and atomic save behavior stay unchanged.

## Routing and cooldown state

1. Resolve an alias request to its ordered target list. Evaluate only the requested route's matching surface.
2. Try eligible targets in list order. A target is eligible when its cooldown is absent or expired.
3. On HTTP 429 before a client response starts:
   - save that target's client-visible original status and body;
   - determine its reset time and mark it cooling until then;
   - try the next eligible target.
4. On a non-429 error, return it immediately in the existing error shape; do not try another target.
5. On the first successful upstream response, relay it normally. Do not retry a stream after forwarding starts.
6. Once a cooldown expires, the target becomes eligible automatically. The next alias request starts again from the top of the list. If it succeeds, traffic stays on that higher-priority target; if it returns 429 again, it is cooled down again.
7. If all targets are cooling, do not contact upstreams. Return the saved original 429 response for the target with the earliest reset time. Ties follow alias priority order. If a target's saved response is unavailable, synthesize a compatible 429 with the existing error shape.

Cooldown state is keyed by resolved target (`provider-name/model`), not by alias. Two aliases pointing at the same target share its cooldown. Provider names include configured account suffixes, so separate provider configurations do not share state accidentally. Cooldowns and saved errors are in memory only. A gateway restart clears them and probes the top target on the next request.

When several quota windows are exhausted, the target remains unavailable until the latest of those windows resets. A short per-minute 429 uses its reported retry/reset time and may return sooner.

## Reset discovery

Use the first usable source:

1. **Response header on the 429** — provider reset headers and `Retry-After` when present. Existing header parsing remains available for usage display.
2. **429 response body** — provider-specific structured reset fields. OpenAI Codex, for example, returns `error.type: usage_limit_reached` with `resets_at` epoch seconds and `resets_in_seconds`; prefer the absolute `resets_at`, falling back to seconds from receipt. Z.AI quota messages can name the reset time.
3. **Provider usage data already fetched by aiproxy** — use exhausted quota windows and their reset fields. If the snapshot is absent or stale, a best-effort refresh of that provider's usage source may run with a short timeout. If multiple windows are exhausted, use the latest reset among them. Provider fetchers exist for MiniMax, Z.AI, OpenCode Go, and OpenAI Codex; OpenRouter's current usage fetch only reports credit balance, not rate windows.
4. **Fallback** — 60 seconds from the 429 receipt.

Known provider-specific sources:

| Provider | 429 shape / identification | Reset source |
| --- | --- | --- |
| OpenAI | `rate_limit_error`; quota/spend codes such as `insufficient_quota`, `credit_balance_exhausted`, `*_spend_limit_exceeded` | `Retry-After` and `x-ratelimit-reset-*` headers when present. No usage fetcher; billing/spend limits may expose no reset time. |
| Anthropic | `error.type: rate_limit_error` | `Retry-After` or RFC 3339 `anthropic-ratelimit-*-reset`. Spend-cap 429 has no `Retry-After` and does not auto-reset. |
| OpenRouter | `error.code: 429`, `metadata.error_type: rate_limit_exceeded` | `X-RateLimit-Reset` (milliseconds since Unix epoch), then `Retry-After`. |
| MiniMax | `error.type: rate_limit_error`, `error.code: rate_limit_exceeded` | `Retry-After`; usage endpoint exposes interval and weekly end/reset times. |
| Z.AI | Quota codes `1308`, `1310`, `1316`–`1321`; other 429 codes include expired plan, missing model access, fair-use limits, or no balance | Reset in quota message; usage quota API returns `next_reset_time`. |
| OpenCode Go | 429 body is not publicly documented | `/usage` reports `status` and `resetsAt` for rolling, weekly, and monthly windows. |
| OpenAI Codex | `error.type: usage_limit_reached` | `resets_at` epoch seconds, then `resets_in_seconds`; usage endpoint also has quota windows. |
| NVIDIA | OpenAI-compatible `error.code: rate_limit_exceeded` | No reset field documented; use fallback. |

Failover is attempted on every HTTP 429, including provider-specific non-quota 429s. Their reset may be unknown, so the 60-second fallback applies unless provider usage provides a later reset.

## Implementation boundaries

- Keep alias storage and management in `src/aliases.rs`; add persisted-list migration and list validation there.
- Add a small cooldown/reset module or helpers with tests rather than spreading provider parsing through request handlers. It owns target keys, expiry, saved 429s, and reset selection.
- Extend provider error plumbing to carry retry/reset metadata captured before response bodies are consumed. Keep existing status/body relay behavior and error shapes for clients.
- Update request dispatch across `/v1/chat/completions`, `/v1/responses`, and `/v1/messages` to loop over eligible targets before streaming starts. Preserve raw request model patching per target.
- Keep provider usage fetchers in `src/usage.rs`; expose a narrowly scoped lookup/refresh path instead of duplicating HTTP calls.
- No new dependencies, version bump, commit, or deployment without separate approval.

## Verification and acceptance

Tests must first fail for the missing behavior, then cover:

- loading legacy single-target aliases and saving ordered lists across restart;
- dashboard/API list edits, reordering, and invalid mixed-surface or duplicate targets;
- first target success; first target 429 then second success; second failure returned without failover for non-429; all-target cooling returns the earliest-reset target's saved 429;
- reset from headers, provider bodies (including Codex `resets_at`/`resets_in_seconds`), and service usage data with multiple exhausted windows using the latest reset;
- 60-second fallback and automatic retry from the top after expiry, switching back on success;
- failover only before a stream starts, byte-faithful model replacement on each attempt, and preservation of auth/free-only/subscription checks;
- shared cooldown between aliases targeting the same provider/model, isolation across provider accounts, and restart clearing cooldown state;
- provider fixture tests for every listed 429 shape, including non-quota 429 handling;
- focused Rust tests, formatting, Clippy, and full Rust/Pi regression checks.
