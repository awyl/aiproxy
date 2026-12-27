# pi-extension-aiproxy

Pi provider that fronts an [aiproxy](../..) gateway. One provider entry; models
are discovered at startup and refreshed every 60 seconds, across the three wire
surfaces the proxy speaks.

Model ids stay prefixed (`opencode-go/grok-4.6`); the proxy routes by prefix
and strips it. Provider IDs follow a scheme:

- 1 upstream of kind → ID = kind name (e.g. `opencode-go`)
- 2+ upstreams of kind → ID = kind=name (e.g. `opencode-go=alice`)

`api` is derived per model from the proxy's `surface` field:

| proxy surface | pi api |
|---|---|
| `chat` | `openai-completions` |
| `messages` | `anthropic-messages` |
| `responses` | `openai-responses` |

## Setup

```bash
npm install          # pull pi-ai + pi-coding-agent for types (edit-time only)
```

No extension env vars, no dependency on the proxy's yaml. The extension reads
its connection settings from its **own per-machine config file**
(`aiproxy.json` — user-level `~/.pi/agent/aiproxy.json`, or project
`.pi/aiproxy.json`):

```json
{
  "baseUrl": "http://127.0.0.1:8080/v1",
  "apiKey": "$AIPROXY_TOKEN",
  "mcpServers": "searxng,ctx7,grep"
}
```

- `baseUrl` → where the proxy listens (default `http://127.0.0.1:8080/v1`;
  put the proxy's real host here when it runs on another machine)
- `apiKey` → bearer token; `$ENV` interpolation or a literal. Secret keeps
  living in env.
- `mcpServers` (optional) → comma-separated MCP multiplexer selection
  (`X-MCP-Servers` header value; per-server tokens in `name:token` form pass
  through). Either startup skill list adds the `skills` backend automatically.
- `loadSkills` (optional, global only) → comma-separated skill names to load
  during session startup, e.g. `"using-superpowers,ponytail,i-have-adhd"`.
  Includes the `skills` backend automatically. Use the full name, such as
  `superpowers:brainstorming`, when several groups have a skill with that name.
- `installSkills` (optional, global only) → comma-separated skill names to
  install and load during startup. Runs first and wins over `loadSkills`
  for duplicate names.

### Precedence

The global `~/.pi/agent/aiproxy.json` is the **default**; a project-level
`.pi/aiproxy.json` **overrides individual fields** (per-field merge, like
pi's mcp.json) — e.g. set just `apiKey` per project and inherit `baseUrl`.

`aiproxy.yaml` remains the **proxy server's own config** — the extension never
touches it. With no `aiproxy.json` the extension falls back to localhost + no
key.

## Model aliases

Create mappings on the proxy's **/aliases** page. Pi discovers changes within
**60 seconds** and applies them while idle (or as soon as the current run settles).
Select an alias such as `aiproxy/default/planner` from the model picker.

The extension keeps `default/planner` as the selected and sent model ID, but uses
the proxy's optional `target` field to look up the real model's reasoning support,
limits, cost, compatibility settings and provider headers. The proxy's `surface`
still chooses the wire driver. Target metadata absent from pi's catalog uses the
existing fallback defaults; aliases cannot invent capabilities.

Saving a mapping updates proxy routing immediately; pi's metadata follows on the
next poll. Updates replace both picker entries and the selected model's wire driver
and capabilities without changing the selected alias. No update is applied mid-run.
Use `/reload` while idle for immediate discovery instead of waiting for the poll.

Failed or malformed responses retain the last working catalog and warn once per
outage. Requests have a 10-second timeout and never overlap. Removing the selected
model warns without choosing a fallback; select another model yourself. Polling and
in-flight fetches stop on extension shutdown/reload. Only the proxy catalog is
polled: this does not refresh unrelated providers or re-fetch pi.dev every minute.

## MCP tools

With `mcpServers` set, the extension connects to the proxy's `/mcp`
multiplexer and registers its tools as **native pi tools** (`searxng__search`,
`ctx7__docs`, ...) — no `mcp.json` needed. It does not touch the
pi-mcp-extension; if you also configure the multiplexer there you'll see the
tools twice (both work; pick one home).

The MCP SDK and Jiti are runtime dependencies, installed automatically by
`pi install` for this package. For a loose-copy install, copy the package files
and run `npm ci --omit=dev` next to the extension.

### Per-agent MCP upstream tokens

Shared MCP servers stay on the normal shared connection. For a per-agent upstream
such as standalone Workboard, configure the gateway with one static entry:

```yaml
- name: workboard
  url: http://127.0.0.1:3000/mcp
  connection_mode: per-agent
```

On each Pi machine, keep the same global `~/.pi/agent/aiproxy.json` and supply
that agent's device secret only in its own process environment:

```json
{
  "baseUrl": "http://127.0.0.1:9999/v1",
  "apiKey": "$AIPROXY_TOKEN",
  "mcpServers": "ctx7,workboard",
  "mcpUpstreamTokenEnv": { "workboard": "WORKBOARD_TOKEN" }
}
```

- `mcpUpstreamTokenEnv` (optional, **global only**) maps canonical lowercase
  server aliases (`[a-z0-9][a-z0-9-]*`) to environment variable names, never
  secret values. Pi reads those variables once at startup, deletes them from the
  process environment before provider or child tools inherit it, and sends
  `X-MCP-Upstream-Token-<alias>: <raw token>` only on the MCP connection to the
  exact `/mcp` endpoint derived from the explicit global `baseUrl`.
- Forwarding requires HTTPS or loopback HTTP, the alias selected in both the
  global and effective `mcpServers`, and no project override of the endpoint or
  token map. Project settings may narrow selection but cannot enable or
  retarget forwarding; redirects are refused. Shared, `skills` and legacy
  `work-board` requests never receive these headers.
- Keep `apiKey` for aiproxy gateway authentication. A project `apiKey` that
  references a mapped private environment variable is ignored, never used as
  gateway auth. A missing or empty secret leaves only that per-agent upstream
  unavailable; shared tools keep working.
- Rotate an agent by revoking its device in Workboard and updating that Pi
  instance's `WORKBOARD_TOKEN`; no gateway edit or restart is needed. Distinct
  agents need separate accounts and separate device secrets.

**Shared Pi hooks:** Use `skills__load_skill({name})` for on-demand activation
or `loadSkills` for session startup. Only code approved in **aiproxy → Skills**
from the explicit global `baseUrl` (HTTPS or HTTP) runs. This grants that proxy
code execution with Pi's permissions. Prefer HTTPS: plain HTTP exposes the token
and lets anyone who can tamper with the connection replace hooks or install
recipes. Use HTTP only on a trusted connection. Project URL overrides do not
grant trust; startup loading is skipped if the override points to a different
origin. A given revision initializes once per session, even if startup and a
tool call both load it. Start a new Pi session to use an updated hook.

Thinking levels come from the same catalog metadata (`thinkingLevelMap`), so
whatever pi knows about a model applies through the proxy. There is no local
override file: `models.json` is not read.

## Local skill dependencies

Set `"installSkills": "my-skill"` in `~/.pi/agent/aiproxy.json` and set its
global `baseUrl`. A project cannot add install entries or redirect them.
**Skills → Import skill** previews the Pi recipe automatically when the GitHub repository declares a supported npm/stdio server in `server.json`. Review and publish the draft, then enable it. For GitHub imports, use **Check for update** rather than editing the skill or recipe locally.

For a locally created skill, use its package icon (**Edit Pi install recipe**) to stage and publish a definition like:

```json
{
  "package": "example",
  "version": "1.2.3",
  "integrity": "sha512-<exact registry tarball digest>",
  "mcp": { "bin": "example", "args": ["--stdio"] }
}
```

Omit `mcp` if the package does not expose MCP tools. This path requires
npm 12+ and the `flock` utility on the Pi host. Pi installs from the public npm
registry under `~/.pi/agent/aiproxy-skill-installs/`, without lifecycle scripts
or global npm changes. Install OS packages or analysis engines separately.
The optional MCP process runs with your permissions and can access your
files; this is not a sandbox. Pi does not pass its proxy token into the process.
Tools keep their upstream names. Only a colliding name gets a short prefix
(for example, `r_` for REA), with a number added if needed.
Servers with more than 64 tools use Pi's built-in `tool_search` instead of
declaring their entire catalog to the model. Pi stops the process on session
shutdown. The process starts in a writable per-skill `run/` directory, separate
from the verified package files. A changed recipe requires confirmation in interactive Pi; without
confirmation (including headless startup), Pi skips that skill. Unchanged recipes
reuse the verified install. Removing the config entry does not uninstall files.
Both lists use the same instruction behavior: Pi adds plain skill instructions
at startup; hook-bearing skills control their own prompt contributions.

## Install

Install as a pi package from git (recommended):

```bash
pi install git:github.com/awyl/aiproxy@v0.4.0
```

Clones to `~/.pi/agent/git/github.com/awyl/aiproxy` and loads the extension.
Move to a newer release with `pi install git:github.com/awyl/aiproxy@vX.Y.Z`;
`pi update --extensions` reconciles the clone to the pinned ref.

Or try it without installing:

```bash
pi -e git:github.com/awyl/aiproxy
```

Or for a local checkout, add `./agent/pi/extensions/aiproxy` to your settings'
`packages` list (or `pi install ./agent/pi/extensions/aiproxy -l`).
Then `/models` → select `aiproxy/opencode-go/grok-4.6`.

## Notes

- Model capabilities come from the gateway's `/v1/models` response. The gateway
  refreshes the pi.dev catalog in the background; the extension does not contact
  pi.dev for aiproxy models. Upgrade the gateway before this extension.
- `Input` defaults to `["text"]` — flip to include `"image"` per model if tested.
- If the gateway is unreachable at startup, the extension warns and registers
  zero models — pi still starts.

## Multi-subscription gateways

With 2+ upstreams of a kind the catalog contains models from every one of them
(`opencode-go=alice/*`, `opencode-go=bob/*`, `openai-codex=alice/*`, …). This
extension registers all of them — nothing to configure, the ids carry the
subscription.

Who may use which is the proxy's business: with per-upstream `token_env`, a
request's bearer token both authenticates and locks it to that upstream's models
(prefixes the token does not own are rejected), so each user sets their own
`AIPROXY_TOKEN`. `openai-codex` subscriptions take no token — they are logged in
at the proxy's `/setup` page and are shared by everyone holding the proxy token.

## Typecheck

```bash
npm run typecheck
```
