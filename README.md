> **⚠️ Warning: Built with AI. Use at your own risk.**

# aiproxy

Unified LLM proxy — set up once, every agent connects through it. No per-agent API key management.

Single endpoint serves OpenAI `/v1/*`, Anthropic `/v1/messages`, and OpenAI Responses `/v1/responses` wire formats. Models are auto-discovered or statically listed. MCP servers hosted at `/mcp/<name>`. Local CPU embeddings via fastembed (ONNX).

## Quick start

```bash
# 1. Clone and build
git clone https://github.com/awyl/aiproxy.git && cd aiproxy
cargo build --release

# 2. Configure
cp aiproxy.yaml.example aiproxy.yaml
# Edit aiproxy.yaml — add your upstreams and keys

# 3. Set API keys
export AIPROXY_TOKEN=your-proxy-secret
export OPENCODE_GO_API_KEY=your-go-key

# 4. Run
./target/release/aiproxy --config aiproxy.yaml
```

## Supported upstream kinds

| Kind | Wire format | Default base URL | Discovery | Notes |
|------|-------------|-----------------|-----------|-------|
| `opencode-go` | OpenAI + Anthropic + Responses | `opencode.ai/zen/go/v1` | Public, keyless | Routes per-model across 3 surfaces |
| `openai` | OpenAI chat completions | `api.openai.com/v1` | Keyed | Generic OpenAI-compatible gateway |
| `anthropic` | Anthropic messages | `api.anthropic.com/v1` | Keyed | Generic Anthropic-compatible gateway |
| `minimax` | OpenAI chat completions | `api.minimax.io/v1` | Keyed | Token Plan or pay-as-you-go |
| `zai` | OpenAI chat completions | `api.z.ai/api/coding/paas/v4` | Keyed | GLM Coding Plan |
| `openrouter` | OpenAI chat completions | `openrouter.ai/api/v1` | Public, keyless | 396+ models aggregated |
| `nvidia` | OpenAI chat completions | `integrate.api.nvidia.com/v1` | Public, keyless | NIM cloud; self-hosted via `base_url` |
| `openai-codex` | OpenAI Responses | `chatgpt.com/backend-api` | Implicit (needs the login) | **ChatGPT Plus/Pro subscription** — OAuth login at `/setup`, no API key |

Agent-facing model ids are always `<provider-id>/<model-id>`, e.g. `opencode-go/grok-4.6`.

Provider IDs follow a scheme:
- **1 upstream of kind** → ID = kind name (e.g. `opencode-go`)
- **2+ upstreams of kind** → ID = kind=name (e.g. `opencode-go=alice`)

`name` is optional when only 1 upstream of a kind; required for multiples (must be unique within the kind).

## Docker

```bash
# Build (reads the version from Cargo.toml, tags :<version> + :latest)
DOCKER_USER=yourhubuser ./docker-push.sh

# Run
docker run -d --init \
  -v ./aiproxy.yaml:/etc/aiproxy/aiproxy.yaml:ro \
  -v aiproxy-runtime:/runtime \
  -v aiproxy-models:/models \
  -e AIPROXY_TOKEN=secret \
  -e OPENCODE_GO_API_KEY=... \
  -p 8080:8080 \
  yourhubuser/aiproxy:latest
```

`--init` gives the container a PID 1 that reaps orphaned processes (npx/uv helpers) instead of leaving zombies.

`/runtime` is where OAuth logins live (`openai-codex-oauth-{name}.json`). Mount it, or
mount the config *directory* instead of the single file: mounting only
`aiproxy.yaml` leaves `/etc/aiproxy` an anonymous volume that is recreated empty with the
container, so a login stored next to the config file would not survive a container
recreate. Override the location with `AIPROXY_CODEX_STATE_DIR` (Codex only) or
`AIPROXY_RUNTIME_DIR` (shared).

The image includes Node.js (`npx`), Python/uv (`uvx`) for MCP servers, and ONNX Runtime (via fastembed) for local embeddings. Embedding models auto-download to `/models` on first use.

## Configuration

Config lives in a single YAML file. Keys are **never** stored in the config — they reference env vars by name.

```yaml
bind: 127.0.0.1:8080                # or 0.0.0.0:8080 for all interfaces
token_env: AIPROXY_TOKEN             # bearer auth; omit both token_env/token = no auth
model_refresh_secs: 0                # 0 = fetch once at startup; >0 = periodic refresh

upstreams:
  - kind: opencode-go              # name optional — provider ID = "opencode-go"
    api_key_env: OPENCODE_GO_API_KEY
    discover: true                   # public catalog, safe to enable
    free_models_only: false          # optional; leave the full Go catalog available

  - kind: minimax                   # provider ID = "minimax"
    api_key_env: MINIMAX_API_KEY
    models: [MiniMax-M3]             # static list, no probing

mcp:
  servers:
    - name: searxng
      command: npx
      args: ["-y", "mcp-searxng"]
      env:
        SEARXNG_URL: "http://localhost:8888"
    - name: github
      url: https://api.githubcopilot.com/mcp/
      api_key_env: GITHUB_TOKEN
      token_env: MCP_GITHUB_TOKEN    # per-server auth (optional, falls back to global)

embeddings:
  idle_ttl_secs: 3600
  models:
    - id: nomic-embed-text-v1.5
      model: NomicEmbedTextV15
```

### Discovery

- `models: [...]` — static list, never probed (recommended for keyed upstreams)
- `discover: true` — probe `GET <base_url>/models` at startup/refresh (for
  `openai-codex`: `GET <base_url>/codex/models`, authenticated with the subscription)
- Neither — empty catalog; requests still route unless **Free only** is enabled for the upstream
- `surface: chat | messages | responses` — for a static list, which wire format those
  models are served on (this is what `/v1/models` reports and what clients route by).
  Without it a static entry is catalog-only: listed, but not streamable. On
  `opencode-go` the surface comes from `surface_map_url` / the builtin table instead,
  and `endpoint_by_model:` overrides a single model.

OpenCode Go, OpenRouter, and NVIDIA have **public/keyless** catalogs — `discover: true` is safe. MiniMax, Z.AI, and others require a valid API key. `openai-codex` discovery needs the ChatGPT login (run `/setup` first); before that it serves whatever `models:` lists.

Discovery runs once at startup and then every `model_refresh_secs` (default `0` = startup only), so an upstream that was unreachable at boot keeps an empty catalog. Open **`/models`** to see every upstream and the models it offers — click one to expand it — and press **Reload models** to re-run discovery. `GET /api/models` returns the same data as JSON without probing anything; `POST /api/reload` probes first and returns the same shape plus `reloaded_at_ms`. One entry per upstream: `{id, count, models: [{id, surface, free, listed}], error, free_models_only}`. A login to `openai-codex` triggers discovery automatically.

### Free-only models per upstream

Set `free_models_only: true` or `false` on an entry under `upstreams:`. The default
is **on** for OpenRouter and NVIDIA, **off** for OpenCode Go. Named accounts
have independent settings. When on, `/v1/models` lists only verified free models
for that upstream, and chat, Responses, and Messages requests to filtered
models return HTTP 403 before forwarding, including aliases. Switching it off
restores ordinary routing. In-flight requests are not cancelled.

Enable `discover: true` to verify free models. OpenRouter and OpenCode Go
use zero advertised prices, not Go's included subscription allowance. NVIDIA
uses exact matches from the public [Build catalog](https://build.nvidia.com/models?filters=nimType%3Anim_type_preview)
**Free Endpoint** results. Static and otherwise unverified entries are blocked
while free-only is on. This is **not** a billing guarantee: offers can change
between discoveries. Set `model_refresh_secs: 300` or use **Reload models**.

On `/models`, expand the upstream and change **Free only**. The change takes effect after saving and survives restart in
`aiproxy-model-visibility.json`
(`AIPROXY_RUNTIME_DIR` → existing `/runtime` → config directory). Mount that
directory durably. Saved overrides take precedence over YAML; YAML is not
rewritten. A legacy saved global value applies only to configured OpenRouter
and NVIDIA upstreams, unless individually overridden. Legacy top-level YAML
is a fallback for those two kinds only.

The management API exposes `free_models_only` per upstream (null if unsupported).
`PUT /api/models` accepts `{"provider":"openrouter=work","free_models_only":true}`,
using the current upstream ID. The old global write body is no longer accepted.

### Dashboard sign-in

Open any dashboard page and use the existing global proxy token (`token` or
`token_env`) as the password. One sign-in covers all pages; choose **Sign out**
in the header to end the session. Sessions expire after 12 hours or a proxy
restart. Use HTTPS for non-local access; if terminating TLS at a reverse proxy,
preserve the public `Host` header. No dashboard-specific configuration is needed.
Without a global token distinct from subscription tokens, the dashboard stays
locked; inference and MCP keep their existing authentication rules.

Dashboard API clients can use `Authorization: Bearer <global-token>` instead of
a browser session.

### Model aliases

Open **/aliases** to create stable names such as `default/fast`, `default/free`,
and `default/planner`. Choose one or more real models from the catalog in failover
order, then **Save aliases**. In pi they appear as `aiproxy/default/fast`, etc. No
example mappings are installed automatically; targets must actually exist in your
discovered catalog.

- `GET /api/aliases` returns
  `{aliases: [{id, target, targets, surface, available}], state_path}`; `target` is
  the first saved target.
- `PUT /api/aliases` accepts a full replacement map with ordered target arrays:
  `{"aliases":{"default/fast":["opencode-go/<real-model>","openai/<backup-model>"]}}`.
  Legacy single-string values such as
  `{"aliases":{"default/fast":"opencode-go/<real-model>"}}` are still accepted and
  saved as one-target arrays. Send `Content-Type: application/json` and
  `Authorization: Bearer <global-token>` for API calls outside the dashboard. An
  empty map deletes all aliases.
- Names use `default/<name>`, with ASCII letters, digits, dot, underscore, or
  hyphen; no empty, `.`, or `..` names. Targets must be actual cataloged inference
  models with a known surface. Every target in one alias must share the same wire
  surface; mixed surfaces, duplicate targets, alias chains and embedding targets
  are rejected.
- Saves take effect on new proxy requests immediately. Mappings persist in
  **aiproxy-aliases.json**: `AIPROXY_RUNTIME_DIR` → existing `/runtime` → the config
  file's directory. Mount that directory durably in containers. The editor/API
  reports the exact path. The Codex-specific state override does not affect aliases.
- Missing state means no aliases; unreadable/corrupt state fails startup rather
  than silently discarding mappings. If a target disappears, its mapping remains
  visible as unavailable but is omitted from `/v1/models` and cannot route.

Aliases only change model resolution. Existing provider auth, subscription gates,
wire checks, request handling and response handling remain in place.
`/v1/models` advertises each available alias's first available `target` and
inherited `surface`. Clients must still use that surface; aliases do not translate
protocols.

Targets are tried in order. An HTTP 429 before a response or stream starts cools
the resolved `provider/model` target until its reset time: 429 headers, then the
429 provider body, then the existing usage snapshot, and otherwise 60 seconds from
receipt. Cooldowns live in memory keyed by resolved target, so restarts clear them.
Non-429 errors and mid-stream failures never retry. The next non-cooling target is
tried; if all targets are cooling, the gateway returns the original 429 status and
body saved for the earliest reset (alias order breaks ties) without calling any
upstream.

Successful model responses include `X-Aiproxy-Target: provider/model`, identifying
the target that actually served the request after failover. Harnesses can use it
to match the active model's metadata and provider usage.

**Pi refreshes the catalog automatically every 60 seconds.** Changed aliases and
model capabilities apply while idle; changes found during an agent run wait until
it settles. The selected alias is preserved, including its updated wire driver.
A failed or malformed refresh keeps the last working catalog; requests time out
after 10 seconds and never overlap. Deleting the selected model warns instead of
silently selecting a fallback. `/reload` while idle forces immediate discovery.

Proxy catalog refresh (`model_refresh_secs` or **Reload models** on /models) is
separate: pi polls what the proxy currently advertises, without triggering vendor
discovery or re-fetching pi.dev metadata every minute.

### ChatGPT / Codex subscription (`openai-codex`)

Runs Codex models on a ChatGPT Plus/Pro subscription instead of an API key:

```yaml
upstreams:
  - kind: openai-codex          # provider ID = "openai-codex"
    models: [gpt-5.6-sol, gpt-5.6-terra, gpt-5.6-luna, gpt-5.5]
```

- **No key, no `api_key_env`/`token_env`** — setting either is a config error. Auth is
the ChatGPT OAuth login (see *Where the login is stored* below).
- **Log in at `http://<proxy>/setup`** — browser login by default (PKCE, like pi's own
Codex login): the page opens `auth.openai.com`, and when you authorize, the browser is
sent to `http://localhost:1455/auth/callback?code=…&state=…`. **Nothing listens on that
port**, so the browser shows a connection error — that is expected. Copy the whole URL
out of the address bar and paste it into the page (`POST /api/codex/complete`), which
works for a remote or containerized proxy and never fights the Codex CLI for 1455. A
**Use device code** button runs the headless flow instead (enter the code at
`auth.openai.com/codex/device`, proxy polls for you). Tokens are refreshed in the
background (and on a `401`, once, mid-request).
- **Responses surface only**: agents call `POST /v1/responses` with
`openai-codex/<model>`; `/v1/chat/completions` and `/v1/messages` are rejected for these
models. The proxy applies the Codex request shape (forces `store: false`, `stream: true`,
default `instructions`, `include: ["reasoning.encrypted_content"]`, `text.verbosity: "low"`,
drops `max_output_tokens`) and sends `originator: pi` plus your account id.
System-role `input` messages (for example from Goose) move into top-level
`instructions`, after any existing nonblank instructions. Developer messages and
all other input items stay unchanged.
- **Model discovery** — probes the Codex catalog
(`GET {base}/codex/models?client_version=X.Y.Z`, same OAuth headers as requests) on every
model-refresh tick. Offered entries are the ones the picker itself shows:
`visibility: list` (in ChatGPT mode every model is visible, so `supported_in_api` is
*not* applied — applying it is what silently dropped the subscription-only models).
Hidden entries such as `codex-auto-review` are skipped. A
`models:` list is optional; when present it is the fallback if the probe cannot answer
and no previous catalog exists. Without either, the catalog stays empty until login.
- **Codex client version** — shown read-only on `/models`. Dashboard overrides
  are no longer read. Existing YAML values stay valid as fallbacks.
- Not logged in yet? Requests fail `502` with a hint to open `/setup`.

**Where the login is stored.** `{state-dir}/openai-codex-oauth-{name}.json`, mode `0600`,
where `{name}` is the upstream's `name:` (or `openai-codex` when it has none) — the same
convention as the old opencode-go cookie files, so the file itself says who logged in.
The state dir is resolved in this order: `AIPROXY_CODEX_STATE_DIR` →
`AIPROXY_RUNTIME_DIR` → `/runtime` when it exists → the config file's directory.
`/api/codex/status` reports the exact path
(`state_path`) and whether a file is really there (`state_file`), `/setup` shows the same
line, and startup logs `codex credentials path=… logged_in=…` — check that first when a
login seems to vanish after a restart. A successful login also re-runs discovery on its
own, so the models appear without a restart.

**`client_version` matters.** The catalog `GET` sends a `client_version`, and the
backend hides models newer than that version — with no error, just an empty list.
aiproxy checks the latest stable Codex CLI release on GitHub before discovery for
all accounts with discovery enabled. It sends the Codex version, **not** its own. Verified live: no parameter → `400`;
`0.4.0` → `200 {"models":[]}`; `0.161.0` → `200`, 10 models.

Set a fallback per upstream in the config, or globally in the environment:

```yaml
- kind: openai-codex
  name: nyccom
  client_version: "0.161.0"   # optional fallback if GitHub and the environment give no version
```

Resolution order: latest stable GitHub release → last known GitHub release →
`AIPROXY_CODEX_CLIENT_VERSION` → `client_version:` → built-in default.
The last known release is saved in `aiproxy-codex-release.json` in the runtime directory.
`client_version:` is only valid on the `openai-codex` kind.

**More than one subscription.** Give each upstream a `name:` — ids become
`openai-codex=<name>`, each with its own login, state file and model prefix:

```yaml
upstreams:
  - { kind: openai-codex, name: alice, models: [gpt-5.6-sol] }
  - { kind: openai-codex, name: bob,   models: [gpt-5.6-sol] }
```

`/setup` then lists both and links to one page per subscription (`/setup?provider=openai-codex%3Dalice`);
the JSON APIs take the same `?provider=` parameter, and `GET /api/codex/providers` lists
every subscription with its `logged_in` flag and state path. Agent-facing ids are
`openai-codex=alice/gpt-5.6-sol` and `openai-codex=bob/gpt-5.6-sol`.

The pi usage widget matches the full `openai-codex=<name>` id, so each named subscription displays its own quota.

### Multi-subscription

Each upstream can have its own bearer token via `token_env`. The token both authenticates and locks the request to that upstream's models.

```yaml
upstreams:
  - name: go-alice
    kind: opencode-go
    api_key_env: GO_ALICE_KEY
    token_env: GO_ALICE_TOKEN
  - name: go-bob
    kind: opencode-go
    api_key_env: GO_BOB_KEY
    token_env: GO_BOB_TOKEN
```

Model ids become `opencode-go=go-alice/grok-4.6` and `opencode-go=go-bob/grok-4.6` (the
`kind=name` form — see *Provider IDs* above). Alice can't use Bob's models.

## MCP hosting

aiproxy hosts MCP servers for its pi extension or any MCP client. Two backend transport types:

- **stdio**: proxy spawns a child process (`command` + `args` + `env`) and exposes it at `/mcp/<name>`
- **streamable-http**: proxy connects to a remote MCP server (`url`) and relays

Each MCP server can optionally require its own auth token via `token` (literal) or `token_env` (env var name). Precedence: per-server `token_env` > per-server `token` > global token. When no token is set on a server, clients authenticate with the global proxy token.

```yaml
mcp:
  servers:
    - name: filesystem
      command: npx
      args: ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]
    - name: github
      url: https://api.githubcopilot.com/mcp/
      api_key_env: GITHUB_TOKEN
      token_env: MCP_GITHUB_TOKEN   # this server requires its own token
    - name: searxng
      command: npx
      args: ["-y", "mcp-searxng"]
      # no token → uses global proxy token
```

Clients connect at `http://<host>:8080/mcp/<name>` with the appropriate bearer token. The backend connects during initialize; its instructions are included in the initialize result.

### MCP dashboard

Open **MCP** in the dashboard to inspect YAML-defined servers and add remote
HTTP(S) MCP servers. YAML entries are read-only. Save adds a stopped server;
Start connects and probes its tools, Stop disconnects it and blocks new calls,
and Delete removes dashboard-owned entries. Stop never shuts down a remote
server. Refresh status to see the latest connection or error. Clients with a
cached tool list may need to refresh it after changes. Expand **View details**
on a live server to inspect its instructions, advertised capabilities, and tools
with input schemas. Viewing details never starts a server or invokes a tool.

Dashboard entries and enabled state persist in `aiproxy-mcp-servers.json` in
the runtime directory. Mount that directory to survive container replacement.
YAML is unchanged. The global dashboard token is an admin credential; do not
give it to untrusted MCP clients. Set `mcp.allow_dashboard_stdio: true` in YAML
only if dashboard administrators should be able to execute commands with
aiproxy’s permissions on the gateway host.

### MCP multiplexer

A single `/mcp` endpoint aggregates multiple MCP servers. Use the `X-MCP-Servers` header to select which servers to include and authenticate per-server:

```
X-MCP-Servers: searxng:searxng_token,ctx7,grep:grep_token
```

Format: `name:token` or just `name`:
- `name:token` — use provided token for auth
- `name` — fallback to `Authorization: Bearer <token>` header

If the token matches the server's effective token (`token_env` > `token` > global), that server's tools are included. Tools are namespaced as `<server>__<tool>` (e.g. `searxng__search`).

```
POST /mcp
Headers:
  Authorization: Bearer <global-token>
  X-MCP-Servers: searxng:tok_a,ctx7
Body: {"jsonrpc":"2.0","method":"tools/list","id":1}
```

No `X-MCP-Servers` header → include all servers (auth via `Authorization` header).

Individual `/mcp/<name>` endpoints remain available for single-server access. `/mcp` groups instructions from selected, authorized backends under `## <server name>`; the pi extension appends them to its system prompt.

### Per-agent MCP upstreams

Shared MCP servers are unchanged: each entry pools one upstream connection, and
`api_key_env` names a gateway-side environment variable holding that shared
upstream credential. Per-server `token`/`token_env` still controls access to the
server through aiproxy, not upstream identity.

For an upstream where each agent must act as its own account (for example
standalone Workboard), add one static opt-in entry per upstream, regardless of
agent count:

```yaml
mcp:
  servers:
    - name: workboard
      url: http://127.0.0.1:3000/mcp
      connection_mode: per-agent
```

`per-agent` aliases must match `[a-z0-9][a-z0-9-]*` and cannot collide
case-insensitively with another configured server. The entry pins one HTTP(S)
URL with no `command`, `args`, `env`, `api_key_env`, credentials or fragment.
Plain HTTP is accepted only on trusted loopback (`localhost`, `127.0.0.0/8`,
`::1`); use HTTPS elsewhere. Redirects are not followed for per-agent
credentials. Each alias caches connections per client token (up to 32 live
sessions; idle sessions are pruned lazily after 300s), and a missing or invalid
token makes only that backend unavailable. Existing shared entries keep their
pooled connection and `api_key_env` behavior.

**Two trust hops.** Pi authenticates to the gateway's `/mcp` with the normal
gateway token and adds `X-MCP-Upstream-Token-<alias>: <raw device token>` for
each selected, configured per-agent alias. The gateway checks its own access
policy, consumes that header, and sends a fresh `Authorization: Bearer <device
token>` only to the alias's pinned upstream. The gateway bearer is never sent
upstream, and per-agent headers are never forwarded to shared, unselected or
unknown servers. Aiproxy is trusted while proxying and reads the device token;
fingerprinting isolates cached sessions but does not hide the token from the
proxy or authenticate the agent. Sharing a device token shares that identity
and session.

On each Pi host, keep the same global `~/.pi/agent/aiproxy.json` and supply the
device secret only in that Pi process's environment, not in the gateway
environment:

```json
{
  "baseUrl": "http://127.0.0.1:9999/v1",
  "apiKey": "$AIPROXY_TOKEN",
  "mcpServers": "ctx7,workboard",
  "mcpUpstreamTokenEnv": { "workboard": "WORKBOARD_TOKEN" }
}
```

`mcpUpstreamTokenEnv` is global-only and maps aliases to environment variable
names, never values. Pi reads the named variables once at startup, removes them
from its own environment, and sends them only over the trusted MCP endpoint
(HTTPS, or loopback HTTP from the global `baseUrl`). Project config can narrow
`mcpServers` but cannot enable or retarget token forwarding. Missing or empty
`WORKBOARD_TOKEN` leaves only `workboard` unavailable; shared tools keep working.

**Enrollment and rotation.** Enroll each device directly with Workboard and
store its issued device secret as `WORKBOARD_TOKEN` for that Pi instance.
Distinct agents need separate accounts; pairing two devices to one account does
not create two owners. To rotate, revoke the old device in Workboard and put the
replacement device secret in that Pi instance's environment (restart Pi to
re-read it). No aiproxy edit or restart is needed: the old token's next request
fails upstream, and the replacement gets a fresh session. To roll back, remove
the opt-in `connection_mode: per-agent` entry from `aiproxy.yaml` and its Pi
mapping; never replace it with a shared `api_key_env` credential or shared
account. A gateway restart drops all cached per-agent sessions; revoked tokens
stay denied and valid tokens initialize fresh sessions.

Workboard itself validates device tokens, accounts, grants and ownership, and
requires its configured origin to be HTTPS-shaped with an exact `Host` (and
matching `Origin` when supplied). Those upstream checks are outside aiproxy; the
automated fake-server tests cover gateway isolation, not Workboard permissions
or Host/Origin compatibility.

## Local embeddings

CPU-only embedding via fastembed (ONNX). Models auto-download from HuggingFace on first request and unload after idle timeout — only the requested model is resident, keeping memory low.

```yaml
embeddings:
  idle_ttl_secs: 3600
  models:
    - id: nomic-embed-text-v1.5    # proxied id: embeddings-local/nomic-embed-text-v1.5
      model: NomicEmbedTextV15
    - id: all-MiniLM-L6-v2        # proxied id: embeddings-local/all-MiniLM-L6-v2
      model: AllMiniLML6V2
    - id: bge-small-en-v1.5       # proxied id: embeddings-local/bge-small-en-v1.5
      model: BGESmallENV15
```

Models download automatically on first use — no manual GGUF management needed.

Exposed as `embeddings-local/<model-id>` in the catalog (surface: `embedding`). Standard `POST /v1/embeddings` endpoint.

## Usage tracking

`GET /v1/usage` returns per-provider snapshots from upstream rate-limit headers and billing APIs:

```json
[
  {
    "provider": "openai-codex",
    "windows": [
      { "label": "5h", "used_percent": 37.5, "reset_secs": 5400, "window_minutes": 300 },
      { "label": "7d", "used_percent": 22.0, "reset_secs": 7200, "window_minutes": 10080 }
    ],
    "updated_at": 1725547200000
  }
]
```

In-memory only (lost on restart). Refreshed immediately at startup and every 60s. Auth-gated like other `/v1/*` endpoints.

Sources differ by upstream: OpenAI-style gateways report rate-limit headers; minimax/zai/openrouter have billing endpoints; **opencode-go** calls the official Zen usage route (`GET <base_url>/usage` → `opencode.ai/zen/go/v1/usage`) with its inference API key. **openai-codex** uses its existing OAuth token and account ID to query ChatGPT's usage endpoint (`GET /backend-api/wham/usage`, falling back to `/backend-api/codex/usage`). It reports personal-plan 5h/7d windows and Business `spend_control.individual_limit` monthly caps. These ChatGPT web-backend endpoints are undocumented and may change.

The pi extension fetches usage on first agent turn and every 60s, then filters to the current upstream. Example widget:
```
[aiproxy] 5h 38% (reset 1h30m) │ 7d 22% (reset 2h)
```

## Connecting pi

Install the pi aiproxy extension as a pi package:

```bash
pi install git:github.com/awyl/aiproxy@v0.4.0
```

For a local checkout, `pi install ./agent/pi/extensions/aiproxy -l` (project-scoped).
Don't also keep a hand-copied extension under `~/.pi/agent/extensions/` — it would load
twice.

Configure in `~/.pi/agent/aiproxy.json` (a project-level `.pi/aiproxy.json` overrides
individual fields):

```json
{
  "baseUrl": "http://127.0.0.1:8080/v1",
  "apiKey": "$AIPROXY_TOKEN",
  "mcpServers": "searxng,ctx7,grep"
}
```

`mcpServers` is optional (it registers the proxy's MCP multiplexer tools). This file is
the extension's own — the proxy's `aiproxy.yaml` is never read by pi, and neither is
`models.json`.

Models auto-register from the proxy's `/v1/models`. Wire format
(openai-completions / anthropic-messages / openai-responses) is set per-model from the
`surface` the proxy reports. Aiproxy fetches capabilities (context window, max tokens,
reasoning, thinking levels, cost) from pi.dev in the background and serves them as
optional `metadata` in the same response. Last good catalogs are saved in
`aiproxy-model-metadata.json` in the runtime directory. Upgrade the gateway
before the extension.

## Shared skills

The **Skills** page is built in. No `skills` block is needed in `aiproxy.yaml`.
To manage skills, use the existing global dashboard token (`token` or `token_env`):

```yaml
token_env: AIPROXY_TOKEN
```

Anyone who can reach the proxy can list, load, and download enabled, published
skills. Only the global token can manage skills in the dashboard; keep it out of
agent environments. If upgrading an older config, remove the entire `skills`
block and any old skills bearer token from your MCP clients. Without a global
token distinct from subscription tokens, skills management is unavailable.
The MCP backend name `skills` is reserved for the built-in registry.

Open `/skills` to paste a `SKILL.md`, or open **Import skill** and enter a public
GitHub repository URL such as `https://github.com/erkamyaman/rust-anything`.
Select **Find skills**, choose one or more skills (folder paths distinguish
repeated names), and add a **Note to agents** if needed. Import stages the
selection at the exact commit found by discovery. Review, publish, then enable.
Skills already in the registry are marked and cannot be selected again. A group
import, update or action takes one revision number, shared by its skills.
Repository groups collapse to one card with bulk enable, disable, and delete
controls.

An imported skill's full name is `group:name`, for example
`superpowers:brainstorming`, so two repositories can use the same skill name. One
repository has one group. **Group name** suggests the plugin name from
`.claude-plugin`, or else the repository name; **Rename group** changes it later.
Skills you write here have no group. Agents can also load a skill by its short
name while only one enabled skill has it; a skill without a group comes first.
After a rename, update full names saved elsewhere, such as in `loadSkills`.

An `aiproxy-skills.json` from before groups is converted when aiproxy starts, with
each repository as a group. The old file is kept beside it as
`aiproxy-skills.json.v1.bak`. To go back to an older aiproxy, stop aiproxy and put
that copy back; later skill changes are lost.

**Agents see** on a group card chooses which of its skills agents find in their
skill list: all of them, or only one, such as an entry skill that names the
others. Unlisted skills use no space in the agent's context and still load by
name. This is not access control: **Disable** a skill to block it.

Group update checks review changed
members together at one commit without adding new upstream skills.

Imports default to **Instructions only**. If you explicitly choose a declared
Pi extension, the draft includes that entry and its dependencies from the same
commit. Review the code before publishing; only that exact revision is approved.
Other agents' hooks, MCP servers, and local tools are not installed.

Skill discovery and ordinary folder import use the official `skills@1.9.0`
library. Pi imports additionally read the declared entry and statically resolve
its dependencies from the pinned Git checkout; no repository code or install
scripts run during import. The Docker image includes Node and git.
For a standalone deployment, install Node **22.20+** and git, copy `skills-import/`
beside the source checkout or to `<binary-prefix>/share/aiproxy/skills-import/`,
then run `npm ci --omit=dev --ignore-scripts` in that folder. For example, a binary
at `/usr/local/bin/aiproxy` uses `/usr/local/share/aiproxy/skills-import/`.
No packages are downloaded at request time. Without the helper, other proxy and
skills operations still work; repository operations report the missing dependency.
The helper uses temporary copies, disables telemetry and rejects symlinks.
The full repository may be cloned before skill-size limits are checked; allow
temporary disk space for the repositories you import. The picker shows skills whose
names meet the registry rules: lowercase letters/digits separated by hyphens, up to
64 characters. Other names are not offered.

**Check for update** stages file changes (including hook-only changes) from
the default branch or a previously saved tracked ref. It never replaces an
open draft or approves new code. **Disable** blocks new reads and downloads. **Remove**
permanently deletes the registry entry, including its files and history. Neither
deletes local copies or uninstalls any tools.

For the Pi aiproxy extension, add `skills` to `mcpServers` in
`~/.pi/agent/aiproxy.json`, for example `"donsetch,ctx7,brain,skills"`.
The existing `/mcp` multiplexer exposes `skills__list_skills`,
`skills__load_skill`, `skills__read_skill_file`, `skills__read_skill_draft`, and
`skills__save_skill_draft`.
The Pi extension activates approved hooks during that same tool call. Set
`"loadSkills": "using-superpowers,ponytail,i-have-adhd"` in the global
`~/.pi/agent/aiproxy.json` to load enabled skills before the first prompt; this
includes the `skills` backend automatically. Hook code can come only from the
explicit global `baseUrl` (HTTPS or HTTP) and runs with Pi's permissions.
Prefer HTTPS; plain HTTP cannot protect your token, hooks, or install recipes
from interception or tampering. A project cannot grant trust or set the startup list. Hooks
activate once per skill per session; begin a new session to use an updated
hook or stop one already loaded. There is no separate MCP connection for hooks.

For a skill that needs an npm package on the Pi machine, use **Edit Pi install
recipe** on `/skills`, then review and publish the draft. The recipe specifies
an exact npm package and version, its `sha512-…` tarball integrity, and
optionally a package `bin` and its argument array for a local stdio MCP server.
Add `"installSkills": "my-skill"` to the global Pi config. Do not also list the
skill in `loadSkills`: Pi installs or verifies the package, connects its local
tools if declared, and uses the same startup skill loader. See the
[Pi extension's install requirements](agent/pi/extensions/aiproxy/README.md#local-skill-dependencies).

Any Streamable HTTP MCP client can read skills from `/mcp/skills` without a
token. It does not install Pi hooks. Clients that support the MCP Skills extension
also show listed skills as their own:

| Agent | Setup | How skills appear |
|---|---|---|
| Claude Code 2.1.331+ | `claude mcp add --transport http --scope user skills http://127.0.0.1:8080/mcp/skills` | `/skills:router` |
| opencode | `"mcp": {"skills": {"type": "remote", "url": "http://127.0.0.1:8080/mcp/skills"}}` in `opencode.json` | in its skill list (not tested) |
| Pi, yuck | `skills` in their aiproxy MCP server list | `skills__list_skills` and `skills__load_skill` |

If the same client also uses `/mcp`, leave `skills` out of its `X-MCP-Servers`, or
it gets the skill tools twice.

Claude Code shows skills this way only in interactive sessions connected directly to
Anthropic: not with `claude -p`, the Agent SDK or a custom `ANTHROPIC_BASE_URL`.
Team and Enterprise organizations may have to turn it on. In all these cases the
agent can still use the `list_skills` and `load_skill` tools. Claude Code shows at most
100 skills per server; it opens an unlisted skill when another skill names it. When two
groups have a skill with the same name, it adds the group, as in
`superpowers:brainstorming`.

For creating **or editing** a skill, sign in to `/skills`, select **Generate draft
token**, and give that temporary token to the agent. It makes one ordinary MCP
tool call; no client credentials, reconnects or custom HTTP requests are needed:

```js
skills__save_skill_draft({
  draft_token: "<temporary draft token>",
  name: "clean-up",
  content: `---
name: clean-up
description: Example workflow
---
Instructions
`
})
```

On the direct `/mcp/skills` connection, the tool is named `save_skill_draft`.
To edit a published skill, pass its current `base_revision` from `load_skill`.
**Before editing an open draft, read its actual current content:**

```js
skills__read_skill_draft({ draft_token: "<temporary draft token>", name: "clean-up" })
```

Edit that returned `content`, then call `save_skill_draft` with the returned
`base_revision` and `draft_revision` (as `expected_draft_revision`). Do not
reconstruct draft content from conversation memory. Draft reads require the same
temporary token as writes and never fall back to published content. On a direct
connection, the tool name is `read_skill_draft`. Stale revisions are rejected rather than overwritten.
Edits remain drafts until reviewed and published in the dashboard.

The token grants draft writes only and expires after 15 minutes. Generating
another, selecting **Revoke draft token**, or restarting aiproxy invalidates it.
If it expires, the agent asks for a fresh token. Never use the dashboard password.
Draft tokens may appear in client tool-call histories, but aiproxy does not save
them with skills or echo them in tool responses. Bearer headers and per-server
selection tokens no longer authorize skill draft writes; remove old skills
credentials from client configuration. Authentication for external MCP servers
is unchanged.

For example, in Pi (no aiproxy extension required):

```sh
pi mcp add aiproxy-skills --url http://127.0.0.1:8080/mcp/skills
pi mcp list
```

Use HTTPS for a remote proxy and add its hostname to `mcp.allowed_hosts`. The MCP
tools list metadata only, load instructions and the note when requested, and read
individual companion files using the returned revision. If a script needs its full
folder on disk, run this on the **agent machine**, with the revision from `load_skill`:

```sh
aiproxy skills fetch example --revision 7 --output ./example-skill --base-url http://127.0.0.1:8080
```

The output directory must not exist. Fetch preserves the folder layout and Unix
executable bits but runs nothing. External tools, such as the `rust-anything` CLI
or its MCP server, are configured separately on the machine that has the checkout.
A **Note to agents** can explain how to check for or install a dependency, but it
is not permission to install it.

## CLI

```
aiproxy --config <path>        # run with config file
aiproxy --port <port>          # override bind port
aiproxy --help                 # show options
```

## Security notes

- No TLS in v1 — put a reverse proxy (nginx, caddy) in front for anything public
- API keys live in env vars only; the config references them by name
- Bearer token auth; omit `token_env`/`token` for unauthenticated mode
- MCP servers support per-server auth tokens (falls back to global)
- MCP `allowed_hosts` defaults to `[localhost, 127.0.0.1, ::1]`; add hostnames for container-to-host connections

## License

MIT
