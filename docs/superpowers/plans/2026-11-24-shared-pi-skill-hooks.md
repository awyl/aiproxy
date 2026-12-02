# Shared Pi skill hooks implementation plan

> **For agentic workers:** Use superpowers:executing-plans for inline implementation; use superpowers:subagent-driven-development only if the operator explicitly asks for delegation. Track steps with these checkboxes.

**Goal:** Enable one call to load approved, downloaded Pi hooks exactly once per skill per Pi session.

**Architecture:** Reuse the revisioned Skills draft/review pipeline and the existing MCP tool. Extend the existing GitHub import with selectable Pi code, explicit executable approval, and one activation map shared by manual and startup loads.

**Tech stack:** Rust/Axum, existing Skills store, HTML/JS dashboard, TypeScript Pi extension, existing MCP SDK.

**Spec:** [Shared Pi skill hooks](../specs/2026-11-24-shared-pi-skill-hooks-design.md).

## Global constraints

- No changes to ordinary skill loads or agent draft-token credentials. No new management routes outside the shared dashboard guard.
- A skill folder may contain only files within the existing limits: 128 files, 512 KiB each, 2 MiB decoded total. No build, package install, or arbitrary repository scan.
- Do not publish executable bytes without approval tied to the exact immutable snapshot. Report failure instead of retrying a possibly partial activation.
- No git push. No commit without job-specific operator approval. No version bump unless requested.

## 1. Import and approve GitHub skills with Pi hooks

**Files:** `skills-import/helper.mjs`, `src/skills_github.rs`, `src/skills_api.rs`, `src/skills.rs`, `src/skills_page.html`, `tests/skills_api.rs`, `tests/skills_store.rs`, `agent/pi/extensions/aiproxy/tests/skills_page.test.ts`.

**Interfaces:** Existing authenticated `/api/skills/discover` adds `pi_entries?: string[]` to each skill choice, from the applicable package's Pi declaration. `/api/skills/import` accepts `pi_entry?: string`, validated against rediscovery at the exact chosen commit. One eligible entry is selected by default in the dashboard; multiple entries require a choice. Preserve the plain import path when no eligible Pi entry exists. `Snapshot` exposes optional validated hook metadata, using serde defaults for old state. The existing `publish` action accepts optional `hook_sha256`; required when publishing a hook bundle. The declared Markdown path is canonical: skill load and text edits use it, and the stored file layout remains unchanged.

- [ ] Add failing Rust tests for authenticated GitHub import, pinned entry discovery, update preserving the chosen entry or failing visibly if it disappeared, missing/malformed package metadata, missing entry or Markdown file, traversal/duplicate paths, unsupported dependencies, oversized inputs, an existing open draft, missing or stale executable approval, restart without promoting an inert legacy manifest, and rollback to a previously approved bundle. Verify that agent draft writes cannot attach code or approve it.
- [ ] Add failing dashboard tests for Pi entry selection and staging, the pending/approved labels, entry and digest in the review panel, and **Approve code & publish** sending the exact identifiers. Keep any uploaded file text out of HTML evaluation.
- [ ] Run `cargo test --test skills_api --test skills_store` and the focused `skills_page.test.ts` on the red tests.
- [ ] Implement on the existing store and review panel. Find the nearest applicable package manifest on the pinned checkout. Package only the chosen entry, static relative dependency closure, necessary package metadata, and the selected skill folder with preserved repo-relative paths. Review static resolution separately from execution; the importer must not run any package code. Validate stored hook metadata on state open without inferring it on legacy snapshots. Preserve validated hook metadata but not approval when staging text edits. Enforce revision/digest matching on publish, and stage within the store lock. Apply file limits during collection and revalidate decoded bytes server-side. Do not expose files to anonymous dashboard reads.
- [ ] Rerun those Rust and dashboard tests and verify plain skill import/edit/publish is unchanged.

## 2. Return the approved bundle with the existing MCP call

**Files:** `src/skills_mcp.rs`, `src/skills.rs`, `tests/skills_mcp.rs`.

**Interfaces:** Add `include_pi_hook?: boolean` to the wire request, false by default; this is set by the Pi wrapper, not the agent. Optional response field `pi_hook` is `{entry, skill_path, sha256, files: [{path, data}]}`. Sort paths lexicographically by their ASCII bytes; hash the sorted records by concatenating the UTF-8 path, a single NUL, the standard-base64 data, and one LF for each record. Include package metadata and Markdown as ordinary files in this digest; verify the returned entry and skill path are present and match the validated snapshot metadata.

- [ ] Add red tests exercising both MCP transports: ordinary calls get no `pi_hook`; opted-in calls get the exact bytes/metadata of the same enabled published revision; pending, disabled, and removed revisions never supply executable bytes. Cover a publish racing a load with a coherent snapshot assertion.
- [ ] Run `cargo test --test skills_mcp` to confirm failure, implement the optional payload from a single locked snapshot read, and rerun the suite. Add one shared digest fixture against which the TypeScript implementation is tested in step 3.

## 3. Activate inside Pi and prove deduplication

**Files:** `agent/pi/extensions/aiproxy/index.ts`, `agent/pi/extensions/aiproxy/mcp.ts`, new `agent/pi/extensions/aiproxy/skill-hooks.ts`, `agent/pi/extensions/aiproxy/tests/mcp.test.ts`, new `agent/pi/extensions/aiproxy/tests/skill-hooks.test.ts`, `README.md`, and the extension README.

**Interfaces:** No trust flag. Only the explicitly configured global aiproxy origin can supply executable hooks; a project override cannot grant or redirect code trust. A comma-separated global `loadSkills` string implicitly includes the `skills` backend and supplies the session startup list. One `createSkillHookActivator(pi)` instance is held in the loaded extension factory, not in a process-global cache. Key slots by trusted origin and validated skill name, reserve a shared promise before execution, and keep rejected promises until the extension instance ends.

- [ ] Add red tests that force two loads to overlap at import, instrument import/factory/init counts, and assert each is exactly 1. Also cover retries after partially failed init, different revisions, fresh sessions, missing trust, cross-origin redirects, unsafe paths and digest mismatch, and no executable bytes in the model-facing result. Test ordered `loadSkills` starts before the first prompt, failed loads warn and do not stop later entries, a project override cannot take over startup loading, and a manual call after startup does not activate again.
- [ ] Run the focused extension tests to confirm failure. Implement one shared loader for `session_start` and the MCP tool. Capture startup handlers and invoke them once with the real session context; do not add them to the live startup dispatch or replay global startup. Bound each startup fetch to 5 seconds; report failed names and continue. Add plain skills to the session prompt once and let hook-bearing extensions own their own injection. Require a self-contained bundle apart from Node builtins and Pi's SDK. Use a private directory with restrictive permissions. Run the captured downloaded shutdown handlers, including asynchronous ones, before deleting bundle files. A failed handler must not skip the others or cleanup.
- [ ] Rerun extension tests and typecheck. Exercise real GitHub import → dashboard approval → actual aiproxy MCP → live Pi activation against the three reviewed fixtures on Pi 0.84.4 and 1.6.0. Confirm a second and concurrent call never registers again, and that the next eligible events pick up the handlers.
- [ ] Document the GitHub import flow, `loadSkills` startup config, the global trust boundary, the once-per-session revision rule, and that disabling a skill does not stop already-loaded code.
- [ ] Run `cargo clippy --fix --allow-dirty`, then `cargo fmt`, then `cargo test`; run the full extension tests and typecheck and review `git diff --check`. Do not commit or push.

## Review focus

- A second skill load racing the first cannot observe an empty activation slot once import starts.
- A factory that throws after a registration is not called again in that session.
- Project-local configuration and redirects cannot change the trusted execution origin.
- The exact revision reviewed is the one consumed, including after restart and rollback.
- Existing deployments with no hook metadata or no explicit global origin still load text without executing anything.
