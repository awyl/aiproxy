# Manifest-first GitHub Skill Import Implementation Plan

> **For agentic workers:** Use superpowers:executing-plans for inline work. Steps use checkbox syntax for tracking. No commit until requested.

**Goal:** Import REA and rust-anything with one ready-to-review recipe and their upstream instructions; move the manual editor into the chosen card.

**Architecture:** The GitHub helper derives the recipe from the pinned checkout and fixed npm registry. The dashboard chooses the manifest by default. Rust validates and stages Markdown and recipe in one revision through the existing approval gate.

**Tech Stack:** Existing Node importer, Rust dashboard/store, vanilla dashboard HTML and jsdom tests. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-04-manifest-first-skill-import-design.md`

## Constraints

- One supported, exact npm version over stdio; no arbitrary commands, alternate registries, caller-supplied recipes, environment declarations or runtime arguments.
- Only literal supported package arguments. Fetch release metadata from the fixed registry without following redirects; bound manifest and metadata reads. Use the existing recipe validation and digest.
- Every discovery, import and update must preserve the relationship between the pinned commit, selected instructions and exact recipe. No automatic enable, publish, install or silent upgrade.
- Missing manifest keeps existing behavior; an unusable manifest gives a warning and offers instructions-only import. Do not turn a manifest import request into an instructions-only import silently.

## Task 1: Import the manifest

**Files:** `skills-import/helper.mjs`, `skills-import/helper.test.mjs`, `src/skills_github.rs`, `src/skills_api.rs`, `src/skills.rs`, existing API and store integration tests.

- [ ] Write failing fixture tests for the REA manifest (fixed positional `mcp`; multiple bin names sharing the same executable), rust-anything (single executable), no manifest, unsupported transport/registry, multiple compatible packages, conflicting bin paths, missing release metadata and symlinked manifests.
- [ ] Verify red: `cd skills-import && npm test`.
- [ ] Add manifest discovery and copy using the same pinned tree. Return an optional manifest preview plus warning. In the package's bin map, select the package basename if aliases point to the same executable; reject ambiguity between different executable targets. Auto-attach `skills/<manifest slug>/SKILL.md` when present, otherwise use a matching upstream plugin's explicit skill root if it contains one candidate (REA publishes one via its Cursor manifest), otherwise attach only a unique candidate. Generate a minimal valid skill when a supported server has no unambiguous instructions.
- [ ] Write a failing Rust import/storage test: manifest import stages files and validated recipe together; publish without the matching recipe digest fails; manifests with changed recipes never update a published revision in place. Cover server-only update via its saved mode, recipe-only updates with identical Markdown, upgrade of a 0.7.0 import when the manifest matches the saved skill path, and preservation of the current recipe on unsupported or unavailable metadata. Explicit instructions-only imports keep that mode. Store tests reject dashboard and MCP text edits and manual install recipe edits of GitHub imports (draft or published), without blocking updates from GitHub or local skill edits.
- [ ] Verify red: `cargo test --locked --test skills_api --test skills_store`.
- [ ] Thread optional manifest import mode and validated recipe into the existing import and update path. Re-read at import instead of taking executable fields from the browser. Keep manual recipes and API callers compatible.
- [ ] Rerun importer and Rust tests; both pass.

## Task 2: Show the right import and editor

**Files:** `src/skills_page.html`, `agent/pi/extensions/aiproxy/tests/skills_page.test.ts`, `agent/pi/extensions/aiproxy/README.md`.

- [ ] Write failing dashboard tests: supported manifest hides the picker and stages the previewed server; missing/unsupported manifests show the picker; the package icon is distinct and opens one editor in the clicked skill card, with save targeting that skill after switching cards. GitHub cards show neither edit action, but retain Check for update where eligible.
- [ ] Verify red with `npm test -- tests/skills_page.test.ts` from the extension directory.
- [ ] Use the existing discovery/import UI and form infrastructure; add manifest preview, package icon and editor placement. Document the default import and manual fallback.
- [ ] Rerun dashboard tests and Pi typecheck; both pass.

## Task 3: Verify behavior

- [ ] Import REA and rust-anything from real GitHub in a disposable gateway. Confirm each staged draft shows its upstream instructions, exact npm recipe and matching digest without a skill selection. Confirm no install happens on import.
- [ ] Run full Rust, Pi and importer suites plus strict Clippy, formatter and diff checks. No merge, tag or deploy in this task.
