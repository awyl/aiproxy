# Integrated Work Board Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Use Luna subagents for implementation and review. Steps use checkboxes for tracking.

**Goal:** Run the existing Work Board inside one aiproxy binary, service, and listener.

**Architecture:** Share a single card store between protected dashboard routes and the built-in `/mcp/work-board` endpoint. Read projects from the same in-memory presence as `/connected`; keep the spike's card format and Pi workflow.

**Tech Stack:** Existing Rust, Axum, rmcp, JSON snapshot storage, Pi TypeScript extension and Vitest; no new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-16-integrated-work-board-design.md`

## Global Constraints

- Base implementation on current `main`; use `d0ca4b8` as the source for board behavior only. Preserve `main`'s presence disconnect, `/connected`, and Pi changes. Keep the spike branch intact.
- Use the normal checkout, on a new branch from `main` after plan approval. No worktree or commits without explicit approval. Update plan checkboxes and report verified checkpoints instead of committing per task.
- Keep `work_board.enabled` off by default. No standalone board binary/listener, HTTP loopback, legacy worker HTTP routes, aggregate `/mcp` board tools, autonomous pickup, DB migration, or status changes.
- Keep `/mcp/work-board`, `list_ready_work`, `claim_work`, and `report_work`, including the JSON text payload and `null` for an unavailable claim.
- Preserve card data, IDs, assignments, and Pi session links. Retain the exclusive writer lock for the store lifetime and atomic snapshot replacement.

## Review Focus

- Missing or blank dedicated-key environment variable → startup error, never silent fallback to the shared key. Task 2.
- Existing dashboard-managed `work-board` backend, or a late attempt to add one → clear collision error without hiding an existing backend. Task 2.
- A second process or invalid snapshot → startup fails, original file untouched. Task 1.
- Dashboard cookie without a same-origin write, or worker-only credential on the admin API → cannot mutate cards. Task 2.
- A worker disconnects → its project remains selectable if a card exists; resumed card stays assigned and restores its saved Pi chat. Tasks 2–3.

### Task 1: In-process store and tool adapter

**Files:** Add `src/work_board/mod.rs`, `src/work_board/mcp.rs`; modify `src/lib.rs`. Reference `d0ca4b8:src/bin/aiproxy-work-board.rs` without copying its executable into the new branch.

**Produces:** `pub(crate) struct Board`; `Board::open(file: PathBuf) -> std::io::Result<Board>`; `Board::projects(&self, connected: impl IntoIterator<Item = String>) -> BTreeSet<String>`; `work_board::mcp_router(board: Arc<Board>, token: String, hosts: Vec<String>) -> Router`. Existing card operations live on `Board` and are shared with its future browser adapter.

- [x] Add store tests in `work_board::tests`. Pin migration, lock ownership, invalid state, and worker assignment:

  ```rust
  assert_eq!(reopened.cards()[0].id, 7);
  assert_eq!(reopened.cards()[0].owner.as_deref(), Some("pi-a"));
  assert!(board.claim_for("inventory", "pi-b", Some(7)).unwrap().is_none());
  assert_eq!(Board::open(path.clone()).err().unwrap().kind(), ErrorKind::WouldBlock);
  assert!(Board::open(invalid.clone()).is_err());
  assert_eq!(std::fs::read(invalid).unwrap(), invalid_bytes);
  ```

  Seed exact spike JSON, including a timestamped entry and a legacy tuple entry. Also test a successful atomic update and reopen after dropping the first store.
- [x] Run `cargo test --lib work_board`; expect red for the missing store/contract.
- [x] Extract the card types, validations, operations, and snapshot write from the spike. Move the startup lock into `Board`; remove credentials and HTTP discovery from the store. Use `cards(&self) -> Vec<Card>` for listing and a sorted union for projects. Read existing data before allowing updates; only a missing snapshot means an empty board.
- [x] Adapt the spike tool handler. `mcp_router` takes a prevalidated nonempty key, uses existing gateway auth with no subscription list, applies the same host policy as the built-in skills endpoint, and owns one stable service instance.
- [x] Run `cargo test --lib work_board`; expect all focused tests to pass.

### Task 2: Wire dashboard, presence, and MCP into aiproxy

**Files:** Add `src/work_board/web.rs`, `src/work_board_page.html`, `tests/work_board.rs`; modify `src/{server,config,presence,mcp_registry,dashboard_auth,pages}.rs`; port browser tests from `d0ca4b8:agent/pi/extensions/aiproxy/tests/work_board.test.ts`.

**Consumes:** Task 1's store and MCP router. **Produces:** `WorkBoardConfig { enabled: bool, state_path: Option<PathBuf>, token_env: Option<String> }` under `Config.work_board`; `Presence::project_names(&self) -> BTreeSet<String>`; `work_board::web::api(board: Arc<Board>, presence: Presence) -> Router`. Exact public routes: `/work-board`, `/api/work-board/projects`, `/api/work-board/cards`, `/api/work-board/cards/{id}/{ready,recover,reply}`, and `/mcp/work-board`.

- [x] Add `tests/work_board.rs` using `server::build` and the request pattern in `tests/dashboard_login.rs`. Run the MCP round trip against the returned bound listener, using initialization and actual `tools/list` / `tools/call` rather than calling handlers directly. Pin these expectations:

  ```rust
  assert_eq!(disabled_page.status(), 404);
  assert!(!disabled_board_lock.exists());
  assert_eq!(login_redirect.headers()["location"], "/dashboard/login?next=%2Fwork-board");
  assert_eq!(cross_origin_write.status(), 403);
  assert_eq!(worker_key_on_admin_api.status(), 401);
  assert_eq!(anonymous_mcp.status(), 401);
  assert_eq!(subscription_key_mcp.status(), 401);
  assert_eq!(global_key_with_override.status(), 401);
  assert_eq!(dedicated_key_mcp.status(), 200);
  assert_eq!(claimed["status"], "active");
  assert_eq!(reported["status"], "blocked");
  assert_eq!(resumed["owner"], "pi-a");
  ```

  Also assert no token/blank key and missing override env fail startup; an override that matches the global or any subscription key fails startup; YAML and persisted collisions fail startup; dashboard add of the reserved name fails only when enabled; aggregate MCP omits board tools; a real heartbeat adds the project; `DELETE /v1/presence/{id}` removes it from `/api/connected` but not from board projects after card creation. Restart with the same file and recheck thread, ID, and owner. Use child-process env for credential fixtures if needed, not process-global env mutation in parallel tests.
- [x] Port the existing board DOM test to `src/work_board_page.html`. Keep filtering, approval, reply/resume/reopen, escaping, and focus assertions. Assert requests use `/api/work-board`, no `Authorization` header is sent, and the work page has no password input.
- [x] Run `cargo test --test work_board` and `npm --prefix agent/pi/extensions/aiproxy test -- tests/work_board.test.ts`; expect red for missing routes and the old page contract.
- [x] Wire config in `build_with_options`. Resolve a relative `state_path` against the config directory; default to `runtime_state_path(&config_path, "board.json")`. Require a nonblank global token that is not a subscription key or the browser can't sign in. Resolve explicit `token_env` or fail; reject a board override matching the global or any subscription credential. If the board is off, ignore board-specific state and key settings.
- [x] Use `McpRegistry::reserve_work_board(&mut self) -> io::Result<()>` before wrapping the registry in `Arc`. Reject both configured and saved names before opening board state, and block future managed adds while enabled. Keep registry and aggregate behavior unchanged otherwise.
- [x] Port web handlers and page. Wrap page/API with existing dashboard protection; add `/work-board` to the validated login return paths and a conditional link on `/connected` (no disabled link). Render the board in the existing page frame. Reuse presence expiry logic via `project_names`; keep `GET /v1/presence` off `main`'s API and retain its DELETE route. Mount Task 1's MCP router alongside the existing services.
- [x] Run `cargo test --lib --test work_board --test dashboard_login --test mcp_dashboard` and the focused board DOM test; expect green.

### Task 3: Keep Pi behavior and document rollout

**Files:** Port `agent/pi/extensions/aiproxy/work-board.ts`; modify `agent/pi/extensions/aiproxy/{index,mcp}.ts`, `agent/pi/extensions/aiproxy/README.md`, `README.md`, and `aiproxy.yaml.example`; add `agent/pi/extensions/aiproxy/tests/work_board_client.test.ts`. Leave `main`'s one-binary Dockerfile in place; do not port the obsolete standalone service, demo workers, or deployment instructions.

**Consumes:** Task 2's stable MCP endpoint. **Produces:** `loadConfig` field `workBoardToken?: string | null`, read from global Pi setting `workBoardApiKey` (literal or `$ENV`). Use `undefined` when absent and `null` when configured but unusable; `registerWorkBoard(pi, { base, token, workBoardToken }, connect?)`. Keep the dedicated key out of provider requests, presence, logs, and subprocess env exports.

- [x] Add fake-connector Pi tests. Mock the existing project's session hooks and use temp Pi storage to assert the same endpoint, same worker ID on reentry, no claim before selection, saved card chat reuse, successful report, and back to the original chat:

  ```ts
  expect(connect).toHaveBeenCalledWith("http://gateway/mcp/work-board", { Authorization: "Bearer board-key" }, true);
  expect(toolNames).toEqual(["list_ready_work", "claim_work", "report_work"]);
  expect(resumedChatPath).toBe(firstCardChatPath);
  ```

  Add default global-token coverage and assert a configured but unresolved `$ENV` does not leak the global token to this endpoint or prevent non-board Pi functionality. Assert project config cannot override the dedicated key or redirect it to a different origin; preserve existing global-token behavior for normal setups.
- [x] Run `npm --prefix agent/pi/extensions/aiproxy test -- tests/work_board_client.test.ts`; expect red for missing registration/credential handling.
- [x] Port the spike `/work` command onto current Pi code, using `main`'s `resolveProject` and existing MCP client factory. Read the dedicated credential from global config only and use it only for the configured global gateway origin. An explicitly configured but unresolved or wrong-origin dedicated key must fail the `/work` command rather than sending a fallback key. Preserve existing URL/project/worker and chat-link keys.
- [x] Document dashboard URL, opt-in config, separate key option, native host rollout, stopping the standalone board before reusing `board.json`, removing old `work-board` registration, and retaining gateway URL/Pi session storage. No credential literals in examples.
- [x] Run `npm --prefix agent/pi/extensions/aiproxy run typecheck` and `npm --prefix agent/pi/extensions/aiproxy test`; expect green. Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`; report any environment-blocked checks separately.
- [x] Run the live single-instance acceptance: start aiproxy on a private test address; sign in and open Work Board; connect a saved Pi session, approve one card, use `/work`, post blocked, reply and resume, report done, and `/work back`. Restart aiproxy from the same state and recheck the card and thread. Record evidence or the exact unavailable prerequisite. Review the full diff; do not deploy or commit without approval.
