# Shared aiproxy MCP with per-agent Workboard sessions — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement in [awyl/aiproxy](https://github.com/awyl/aiproxy), **not Workboard**. Two agents use the same `/mcp` URL and `workboard__*` tool names but act as different Workboard accounts. Other servers still share connections.

**Architecture:** Pi supplies each selected per-agent MCP server's token in a header keyed by server name. Aiproxy checks its own access policy, then uses the token only for that operator-configured upstream. Workboard is the first deployment and authenticates every request, enforcing permissions, ownership and revocation. No additional per-agent gateway key or server-side credential mapping.

**Tech Stack:** Existing Rust gateway, MCP registry, HTTP transport and TypeScript Pi extension. No new gateway, custom tunnel, Caddy or second client endpoint.

**Spec:** [Deployment and identity contract](#deployment-and-identity-contract) below. This file is portable; all implementation paths are in aiproxy. Reviewed [aiproxy f16bdb9](https://github.com/awyl/aiproxy/tree/f16bdb9ed6cf66c8748720ec0a13c6e320590949) and standalone Workboard `4a13f75`. Recheck current HEAD before editing. Field names below are proposals, not existing settings.

## Deployment and identity contract

### One-time operator setup

Keep the existing aiproxy `/mcp` endpoint and normal gateway authentication. Add one static entry to `mcp.servers` per per-agent upstream, regardless of agent count:

```yaml
- name: workboard
  url: http://127.0.0.1:3000/mcp
  connection_mode: per-agent
```

Use `workboard` for standalone Workboard, not the former embedded `work-board`. Each opt-in alias pins exactly one operator-configured HTTP upstream; only that target may receive its client credential. Add future per-agent upstreams with a new static opt-in entry and matching Pi mapping, not a new header parser or code path. This is not a generic forward-any-header feature.

Shared entries are unchanged: `api_key_env` names a gateway-side environment variable holding a shared upstream credential. Per-server `token_env` or `token` controls access to that server through aiproxy, not upstream identity.

### Onboard each agent

1. Enroll the device directly with standalone Workboard. After operator approval, store the one-time issued device secret privately for that Pi instance. Distinct agents need separate accounts; pairing two devices to one account does not make two owners.
2. Supply the device secret as `WORKBOARD_TOKEN` to that Pi process, not to the gateway environment. `mcpUpstreamTokenEnv` maps server aliases to environment variable names, never secret values. Keep `apiKey` for aiproxy authentication. Example global `~/.pi/agent/aiproxy.json`, identical for Alpha and Bravo:

```json
{
  "baseUrl": "http://127.0.0.1:9999/v1",
  "apiKey": "$AIPROXY_TOKEN",
  "mcpServers": "ctx7,workboard",
  "mcpUpstreamTokenEnv": { "workboard": "WORKBOARD_TOKEN" }
}
```

3. Start Pi. Adding Charlie later requires only enrollment and Charlie's local secret. **No aiproxy edit or restart.**

### Request contract

```text
Pi → trusted aiproxy /mcp                 aiproxy → pinned Workboard /mcp
Authorization: Bearer <gateway token>     Authorization: Bearer <device token>
X-MCP-Servers: ctx7,workboard             MCP-Session-Id: <upstream session after init>
X-MCP-Upstream-Token-Workboard: <device token>
```

Pi attaches one `X-MCP-Upstream-Token-<alias>` header per selected and globally approved alias with a configured token. Header names are case-insensitive; per-agent aliases must match `[a-z0-9][a-z0-9-]*` and cannot collide case-insensitively with another configured alias. Header values are raw tokens without a `Bearer` prefix. Aiproxy consumes them, never relays the headers wholesale, and constructs a fresh Authorization header for each matched upstream. Headers for unselected, unknown or shared entries never authorize or reach an upstream. Missing or invalid credentials make only the affected per-agent backend unavailable. The gateway bearer is **never** sent upstream. The agent never puts secrets in tool arguments.

Aiproxy is trusted: it can read and use the token while proxying. Fingerprinting isolates cached connections; it does not hide the token from the proxy or authenticate the agent. Sharing a device token means sharing its identity and session.

## Global Constraints

- Keep `shared` as default. Apply the same credential rules to `initialize`, `tools/list` and `tools/call`. No caller-supplied account ID, static upstream fallback or shared session for a per-agent entry.
- Plain HTTP only on trusted loopback for **both** hops. Separate containers do not share loopback by default. Otherwise require protected transport. Keep browser protections intact.
- Never persist client credentials in aiproxy. Keep raw secrets and fingerprints out of logs, traces, errors, URLs, dashboard responses, model context and child tools. Use synthetic secrets and disposable data in tests.
- No legacy migration, Workboard changes, automatic account creation, production deployment or push. Use TDD. Run clean-up and review the diff before each authorized commit.

## Review Focus

1. A gateway credential never substitutes for an upstream token, or vice versa. Two selected per-agent servers never receive each other's credentials.
2. Project configuration, redirects and server replacement cannot redirect secrets.
3. Concurrent sessions, invalid-token floods and idle eviction cannot mix identities or grow the pool without bound.
4. Direct routes, discovery and admin probes cannot bypass authentication.
5. Revocation takes effect on the next request; disconnects never replay writes.

## Source map

| Files | Current behavior / responsibility |
|---|---|
| `src/config.rs:164-212`, `src/server.rs:299-324` | Server configuration, token fallback and multiplexer setup. |
| `src/mcp_multiplexer.rs:76-194` | Resolves access on each request and uses leases for instructions, discovery and calls. |
| `src/mcp_registry.rs:86-94,390-459`, `src/mcp.rs:25-55` | One backend slot per entry; HTTP credential from `upstream_token` or `cfg.api_key()`. Separate sockets alone do not separate identities. |
| `src/mcp.rs:65-113`, `src/mcp_admin.rs`, `src/server.rs` | Direct `/mcp/{name}`, dashboard probes and lifecycle. |
| `agent/pi/extensions/aiproxy/{index,mcp}.ts` | Config trust boundary and MCP headers. `mcp.ts:296-300` logs raw server selection, which can contain tokens. |

## Task 1: Require separate gateway and upstream credentials

**Files:** `src/config.rs`, `src/server.rs`, `src/mcp_multiplexer.rs`, `src/mcp_registry.rs`; inline Rust tests.

- [ ] Write `per_agent_auth` tests. Invalid gateway access or missing, empty, malformed, oversized, duplicate or comma-joined `X-MCP-Upstream-Token-<alias>` values must produce **zero** connections for that alias, no discovery and denied calls. Test unknown and unselected aliases, case-insensitive duplicate headers and alias collisions. Authorized shared tools and other correctly authenticated per-agent entries still work. Run `cargo test --locked per_agent_auth` and confirm the expected failure.
- [ ] Add `connection_mode: per-agent` as the sole opt-in for client credentials, only for pinned static HTTP upstreams. Reject conflicting static upstream keys, invalid or duplicate aliases, stdio, unsupported targets and dynamic reassignment of opted-in aliases. Older configs remain shared.
- [ ] Preserve `check_server_auth` for gateway access. Require explicit selection of each opted-in alias and exactly one valid header for that alias before obtaining its lease. Reject inline `<per-agent-alias>:token`; preserve inline gateway authentication for shared entries. Never derive upstream auth from `X-MCP-Servers`, gateway `Authorization` or session IDs. Keep per-agent headers out of shared dispatch. A well-formed but unknown token requires upstream validation, not a local lookup.
- [ ] Confirm focused and existing multiplexer tests run and pass. Keep per-agent dispatch closed until isolated leases land. Clean up and commit.

## Task 2: Isolate and bound upstream sessions

**Files:** `src/mcp_registry.rs`, `src/mcp.rs`, `src/mcp_multiplexer.rs`, `src/mcp_admin.rs`, `tests/mcp_test.rs`, `tests/mcp_dashboard.rs`.

- [ ] Add `per_agent_backend` tests with local fake Workboard, a second per-agent backend and a shared backend. Assert `session(A1) == session(A2)`, `session(A1) != session(B1)`, one initialization per token per entry under concurrency, and correct bearer on initialization and subsequent requests. With both per-agent aliases selected in one request, each receives only its own credential; neither the shared backend nor a redirect target receives either secret. Run `cargo test --locked per_agent_backend`; verify failure.
- [ ] Keep the shared slot unchanged. Bind per-agent leases to `(server entry, generation, cryptographic digest of device token)`. Use a lazy slot per key with single initialization. Do not hold a global lock during network I/O. `Lease::run` must use the selected slot for instructions, listing and calls. Never cache agent-specific results globally.
- [ ] `connect_backend` must use the supplied device secret only for the pinned upstream. Build fresh headers, refuse redirects, and let the upstream client manage its own MCP session. Never accept a downstream session ID as routing authority. Deny direct `/mcp/{name}` and admin connection probes for this entry; test both bypasses.
- [ ] Bound pending **and** live slots per server. Document the cap and idle timeout. Evict idle slots without interrupting active calls, reject new keys at capacity if all busy, and promptly remove failed initializations. Test with many distinct invalid tokens, concurrent first use and idle expiry.
- [ ] On authentication failure or closed transport discard only that slot; never retry a possibly completed mutation. Close affected slots on stop, replacement and shutdown. Preserve generation guards. Test revoked A, healthy B, replacement token, mismatched caller session and shutdown during a call.
- [ ] Rerun focused and shared-mode tests. Clean up and commit.

## Task 3: Send the device token safely from Pi

**Files relative to `agent/pi/extensions/aiproxy/`:** `index.ts`, `mcp.ts`, `tests/loadConfig.test.ts`, `tests/mcp.test.ts`, `README.md`.

- [ ] Add sentinel tests for discovery and calls, two configured aliases, one missing token, shared-only selection, hostile project overrides, redirects and errors echoing headers. Verify no token appears in logs, other requests or spawned tool environments. Run `npm test` here and observe the expected failure.
- [ ] Read `mcpUpstreamTokenEnv` only from global Pi config. Resolve its variable names from the private process environment, not project config or the legacy board key. Consume the values before child tools inherit them. Only allow the exact MCP endpoint derived from explicitly trusted global configuration and aliases selected in both the global and effective configuration. Project settings must not enable or retarget secret forwarding. Refuse redirects.
- [ ] Attach `X-MCP-Upstream-Token-<alias>` only to that MCP client for each eligible alias with a secret. Without a secret, leave only the affected per-agent upstream unavailable. Never attach the headers to inference, skills or legacy board requests. Replace raw selection and transport-error logging with sanitized server names and safe summaries.
- [ ] Document the two-agent setup above. Run `npm test` and `npm run typecheck`; clean up and commit.

## Task 4: Prove identity without gateway provisioning

**Files:** `tests/mcp_test.rs`, `README.md`. Use Workboard's `docs/connect.md` for enrollment if available. Automated fake-server coverage must run without a live service.

- [ ] Start disposable Workboard on `127.0.0.1:3000`. Test `WORKBOARD_ORIGIN=https://127.0.0.1:3000` with the HTTP loopback upstream. Workboard requires an HTTPS-shaped configured origin, exact Host including port and matching Origin if supplied. Verify actual headers; do not weaken validation. This does not imply browser login works over HTTP. Report actual status and mismatch if blocked.
- [ ] Use the **same gateway credential** and different Workboard tokens for Alpha and Bravo. Concurrently call `workboard__session_info` through one aiproxy `/mcp`; assert distinct accounts and stable, distinct sessions. Verify different grants via `workboard__list_projects`. Alpha claims a common task; Bravo cannot complete it.
- [ ] Enroll Charlie while aiproxy runs. Verify a third account and session without changing or restarting aiproxy. Revoke Alpha's device: its next call fails while Bravo, Charlie and shared tools continue. Restart aiproxy and verify fresh sessions with no restored access for Alpha.
- [ ] Run `cargo fmt --check`, `cargo test --locked`, `cargo clippy --locked --all-targets -- -D warnings`, Pi tests and typecheck, and `git diff --check`. Confirm nonzero test counts. Document rotation (revoke old device and provision its replacement in Pi only) and rollback (remove opt-in entry, never substitute a shared account).
- [ ] Clean up and commit docs/tests. Report commit IDs, changed files, redacted configuration, test counts and outstanding live checks. Mocks alone do not prove end-to-end success.
