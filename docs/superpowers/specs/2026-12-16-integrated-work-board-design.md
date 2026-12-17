# Work Board inside aiproxy

## Goal and approach

Run Work Board as an opt-in module in the existing aiproxy process: one binary, service, listener, and dashboard. Keep the current card workflow and Pi `/work`; this is a deployment change, not an idle worker or a new queue design.

- **Chosen: one process.** Share dashboard auth and project presence in memory. No board listener, upstream registration, service-to-service password, or HTTP loopback.
- **Alternative: one dashboard, two services.** Proxy the standalone board. Restarts stay independent but the operator still manages a second service and credentials.

## Design

- **Opt-in:** `work_board.enabled: true` in aiproxy YAML. When off, do not open board state or register built-in routes. When on, reject an existing MCP backend named `work-board` with a clear migration message; never silently shadow it. Remove the standalone entrypoint and deployment wiring once the integrated path replaces them.
- **Browser:** Add a Work Board dashboard link at `/work-board`. Reuse the current board UI and existing dashboard login, same-origin write protection, and login return path. Put card CRUD and project discovery under `/api/work-board`; remove the page's dedicated password prompt. Do not expose legacy worker HTTP routes.
- **Agents:** Serve `list_ready_work`, `claim_work`, and `report_work` at the existing `/mcp/work-board` URL with unchanged arguments and replies. Keep the tools off the aggregate `/mcp` endpoint for this cut. Require a nonempty global aiproxy token by default; do not accept model subscription keys or anonymous requests. Support an optional board-only bearer key for deployments that share the proxy key: when configured, it replaces the global key for board MCP, and Pi can take it as an optional credential. Existing Pi config stays valid in the default setup. Board worker and project names remain routing labels, not security boundaries.
- **Projects and storage:** Read live projects from aiproxy's presence state and union them with projects already on the board. Keep atomic JSON snapshots and the exclusive writer lock. Default to aiproxy's runtime state directory; allow an existing board file path so IDs, assignments, and threads survive. Stop the old board before reusing its file. Keep the same gateway URL and Pi storage to preserve saved card chats. If enabled board state cannot be opened safely, fail startup visibly rather than starting an empty board.

## Acceptance

Carry forward the spike onto current `main` without losing existing `/connected` and presence behavior. Verify disabled mode, dashboard and MCP auth, route-name collision handling, discovery from a presence heartbeat, and list → claim → report against one running aiproxy. Restart with existing board data and check IDs and assignment survive. Verify Pi can open and resume a card against the unchanged endpoint. No automated pickup, database migration, or change to card status semantics.
