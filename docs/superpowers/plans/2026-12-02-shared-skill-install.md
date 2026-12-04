# Shared Pi Skill Installation Implementation Plan

> **For agentic workers:** Use superpowers:executing-plans for inline work, or superpowers:subagent-driven-development only if the operator explicitly chooses delegation. Follow the checkboxes in order.

**Goal:** A single global `installSkills` entry installs or verifies an approved dependency on the Pi machine, connects optional local MCP tools, and loads the same instructions and hooks as `loadSkills`.

**Architecture:** Add an optional exact-revision recipe to the existing Skills review and host-only load path. Pi manages persistent user-local installs and session-local MCP processes. Both startup lists use the existing skill loader; only the install list enables dependency setup.

**Tech Stack:** Existing Rust Skills store and dashboard, Pi TypeScript extension, existing MCP SDK, Node and npm.

**Spec:** [Local dependencies for shared Pi skills](../specs/2026-12-02-shared-skill-install-design.md).

## Global Constraints

- Branch from current local `main`; isolate feature work, preserve unrelated files. No commit without job-specific approval, no push, no version bump.
- Pi only. No agent-callable installer, additional registry, shell-string recipe, global install, npm lifecycle scripts, `sudo`, automatic uninstall, or execution on the gateway.
- Only the explicitly configured global aiproxy origin may supply install recipes; no project override, cross-origin redirect, or forwarded proxy credentials to npm or local MCP.
- One enabled approved snapshot supplies the recipe, Markdown, and hooks. Draft credentials remain text-only. A changed definition requires fresh local approval; text-only revision changes do not. Do not fall back to running an old recipe when the new definition is declined.
- Use a disposable package and harmless local MCP fixture, not a real dependency or the user's Pi config. Isolate HOME in all extension test runs.

## Review Focus

1. A text edit, rollback, or GitHub update must not silently replace or discard a recipe. Task 1 tests each path.
2. A stale publish or opt-in fetch during another publish cannot expose mixed metadata and code. Tasks 1–2 cover draft compare-and-swap and coherent loads.
3. A stale receipt, interrupted install, or two Pi processes must not publish broken files or allow an unapproved executable. Task 3 verifies repair, locking, and failure recovery.
4. A changed recipe without local UI or approval must not spawn a process, run hooks, or inject the skill as ready. Tasks 3–4 exercise these cases.
5. An MCP handshake or registration failure must not leak a child or leave a partial tool set. Task 4 tests bounded startup, collision handling, and cleanup.

---

### Task 1: Stage and review recipes in the existing dashboard

**Files:** New `src/skill_install.rs`; update `src/lib.rs` as needed, `src/skills.rs`, and `src/skills_page.html`. Tests: `tests/skills_store.rs`, `tests/skills_api.rs`, and the extension's `tests/skills_page.test.ts`. Reuse `POST /api/skills/{name}/actions`.

**Interfaces:** `InstallRecipe { package, version, integrity, mcp? }`, where `mcp` is `{ bin, args }`. All fields are strings except `args: string[]`. Snapshot has optional `install: { recipe, sha256 }`. Add authenticated action `set_install_draft` with `{ recipe: InstallRecipe | null, base_revision, expected_draft_revision }`. `publish` accepts optional `install_sha256` in addition to `hook_sha256`. Encode the normalized typed recipe as compact fixed-order JSON and hash the UTF-8 bytes with SHA-256; use a cross-language fixture.

- [ ] Add tests: `install_recipe_requires_exact_draft_and_digest` (bad/stale approvals fail; a draft with hooks and install requires both digests); `install_recipe_is_not_agent_writable`; `install_recipe_survives_text_edit_update_and_rollback`; `invalid_recipe_is_rejected` (non-exact version, malformed SHA-512 SRI, path or command as executable, unexpected properties, oversized args). Dashboard tests verify visible review of executable and argv, removal, and exact publish payload.
- [ ] Run `cargo test --locked --test skills_api --test skills_store` and `npm test -- tests/skills_page.test.ts` from the extension directory. Expected: new recipe assertions fail; existing tests pass.
- [ ] Implement recipe validation/storage, dashboard editing and review, and digest comparison in the existing publish guard. Reuse draft staging without widening the agent text-write schema. A fresh imported skill starts without a recipe; an update to an existing skill preserves its recipe for review. Deserialize old snapshots with no recipe.
- [ ] Repeat both commands. Expected: all pass. Leave changes uncommitted.

### Task 2: Deliver recipe and hooks from one snapshot

**Files:** `src/skills.rs`, `src/skills_mcp.rs`, `tests/skills_mcp.rs`.

**Interfaces:** Add optional `include_install: boolean`, default false, to the existing `load_skill` wire request. Return optional `install` only when requested, as the exact `{ recipe, sha256 }` from Task 1, beside the existing `revision` and optional `pi_hook`. Replace or extend the internal load helper so both payloads come from the same locked snapshot. No new MCP tool or dashboard endpoint.

- [ ] Add `install_payload_requires_opt_in_and_enabled_publication` and `publish_during_load_does_not_mix_revisions`. Check plain loads are byte-shape compatible and pending, disabled, and removed recipes cannot be returned.
- [ ] Run `cargo test --locked --test skills_mcp`. Expected: new opt-in assertions fail on the old schema.
- [ ] Implement opt-in on both existing MCP surfaces, reusing the same store load path. Do not rank a draft or superseded snapshot ahead of the current enabled publication.
- [ ] Rerun the suite. Expected: all pass. Leave changes uncommitted.

### Task 3: Implement verified user-local installs and approval

**Files:** Add `agent/pi/extensions/aiproxy/skill-install.ts` and `tests/skill-install.test.ts` under the extension. Share a harmless fixture with Task 4.

**Interfaces:** Export `ensureSkillInstall(origin, skillName, approvedInstall, confirmChange, signal): Promise<VerifiedInstall>`. `confirmChange(previous, next): Promise<boolean>` denies when UI is unavailable. `VerifiedInstall` returns the verified package directory and an absolute, package-contained bin plus argv if MCP was declared. The local acceptance key is trusted origin + canonical name and the approved recipe digest, not the changing skill revision.

- [ ] Test direct pinned tarball integrity, no lifecycle scripts, executable containment, initial install, no-download reuse, concurrent starts, interrupted install followed by same-definition repair, changed recipe approval/decline, and no UI. Assert a bad install never overwrites a verified copy. Test npm and child launch environments without aiproxy credentials.
- [ ] Run `npm test -- tests/skill-install.test.ts` from the extension directory. Expected: missing installer or new assertions fail.
- [ ] Implement: private storage, per-skill cross-process lock, atomic staging, version and executable verification, retained npm lockfile for repair, and separate accepted-definition and verified-install records. Scope npm registry and environment explicitly; do not trust project npm config or pass shell strings. Reject unsupported prerequisites with a bounded, actionable failure. Use cancellation/timeouts and guarantee lock recovery after an interrupted process.
- [ ] Rerun the focused suite and typecheck. Expected: both pass. Leave changes uncommitted.

### Task 4: Connect local tools and reuse the Pi startup loader

**Files:** `agent/pi/extensions/aiproxy/index.ts`, `mcp.ts`, optional focused `skill-local-mcp.ts`, `tests/loadConfig.test.ts`, `tests/mcp.test.ts`, `tsconfig.json` only if required, extension README and root README.

**Interfaces:** `loadConfig()` adds `installSkills: string[]` from global config only. Process install entries in list order, then load-only entries not already visited. Extend the existing `loadSkill` path with startup-only preparation before hook activation; manual calls retain the existing public schema and never request or return the install recipe. The local MCP connection uses the existing SDK stdio transport and distinct tool names; preflight name collisions and discovery before any registration.

- [ ] Test one load with both opt-ins, absent recipe, ignored project config, wrong origin, overlapping lists, unchanged Markdown-only behavior, local confirmation decline, MCP init/list failure and cleanup, first-turn tool availability, and one hook activation. Test a benign real stdio child first and no live tools remaining after shutdown.
- [ ] Run extension `npm test -- tests/loadConfig.test.ts tests/mcp.test.ts`. Expected: new startup ordering and tool wiring assertions fail.
- [ ] Implement the global config and private startup flow. Fetch once, verify and install, connect and validate tools, then pass the same decoded snapshot into the existing instruction/hook handling. A noninteractive changed-definition request warns and skips; other skills continue. Document first-install opt-in, dependency boundaries, persistence and removal behavior.
- [ ] Rerun focused tests and typecheck. Expected: all pass.
- [ ] Run an isolated real Pi + aiproxy startup proof twice with a disposable package: first process installs once, sees the local MCP tool and startup instructions/hook before the first prompt; second process makes no package fetch and reconnects. Capture raw fixture counters and the first observable Pi event. Verify no global config mutation.
- [ ] From repository root run `cargo clippy --fix --allow-dirty`, `cargo fmt`, `cargo test --locked`; run full extension typecheck/tests with disposable HOME and `git diff --check`. Expected: all checks pass. No commit, merge, release, or push without separate authorization.
