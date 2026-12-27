# Skills for Every Agent Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Any agent in any harness can find and load aiproxy's skills, with small lists and no name clashes.

**Architecture:** The registry stays one JSON file behind `SkillsStore`. A listed flag filters what agents see, `group:name` becomes the registry key, and a new module serves the same store through the MCP Skills extension on `/mcp/skills`. Tasks 1, 2 to 5, and 6 to 7 are three separate deliveries.

**Tech Stack:** Rust (axum, rmcp 3.1.4), plain HTML/JS dashboard, Node import helper, TypeScript Pi extension; yuck (Rust) in `/work`.

**Spec:** `docs/superpowers/specs/2026-12-27-skills-for-every-agent-design.md`

## Global Constraints

- Keep `rmcp = "=3.1.4"`. A trial on 2026-12-27 answered `server/discover`, `skills/list` and `resources/list` with it, through `ServerCapabilities.extensions` and `ServerHandler::on_custom_request`.
- No new dependencies.
- Upstream skill files are never edited in the registry.
- Drafts and disabled skills are never served to agents.
- Group and skill names both follow `valid_name`: up to 64 characters, lowercase letters, digits, single inner hyphens. `local` is a reserved group.
- One group change takes one revision number (already so since `c2ce8a0`).
- Rust tests need network once: `ort-sys` downloads its library. Do not set `CARGO_NET_OFFLINE`.
- Commit per task. Do not push or deploy.

## Review Focus

- A registry with 83 skills and shared revision numbers is opened after the upgrade: nothing is lost and it opens again after a restart. (Task 2)
- A short name in `loadSkills` starts to match two groups after an import: the agent gets both full names, not a random skill. (Task 2)
- The same Pi skill is loaded once by short name and once by full name: its hook runs once. (Task 4)
- A skill has a Note to agents or YAML the client reads strictly: size, digest and frontmatter still match the served file. (Task 6)
- The owner unlists skills and then disables the group: unlisted skills become unreachable too. (Task 1)

## Files

| File | Responsibility |
|---|---|
| `src/skills.rs` | Store, listed flag, lookup by name, migration call |
| `src/skill_names.rs` (new) | Pure name rules: split, validate, slug, default group, version 1 to 2 key mapping |
| `src/skills_mcp.rs` | Tools, and wiring of the extension |
| `src/skills_ext.rs` (new) | Skills extension: addresses, entries, digests, reads |
| `src/skills_api.rs`, `src/skills_github.rs`, `skills-import/helper.mjs` | Group on discovery, import and rename |
| `src/skills_page.html` | Dashboard |
| `agent/pi/extensions/aiproxy/*.ts` | Pi client |
| `/work/crates/yuck-core/src/{setup/startup.rs,skills/install/mod.rs}` | yuck client |

---

### Task 1: Listed and unlisted skills

**Files:** Modify `src/skills.rs`, `src/skills_api.rs` (`apply_group`), `src/skills_mcp.rs`, `src/skills_page.html`, `README.md`, `CHANGELOG.md`. Test `tests/skills_store.rs`, `src/skills_github.rs` tests, `agent/pi/extensions/aiproxy/tests/skills_page.test.ts`.

**Interfaces — produces:**
- `Skill.unlisted: bool`, `#[serde(default, skip_serializing_if = "std::ops::Not::not")]`
- `Action::SetListed { revision: u64, listed: bool }` (JSON `set_listed`)
- `SkillsStore::catalog(&self, group: Option<&str>) -> Vec<CatalogEntry>`. `None`: enabled and listed. `Some(g)`: every enabled skill of repository group `g`; until Task 2 no key has a group, so this returns an empty list.
- `CatalogEntry.license` and `.compatibility` are left out of the JSON when `None`.

- [ ] **Step 1: Write the failing store test** `skills_unlisted_stay_loadable_but_leave_the_catalog`: publish and enable `a` and `b`; `SetListed{listed:false}` on `b`; assert `catalog(None)` names are `["a"]`, `load("b").is_ok()`; reopen the store and assert the same; disable `b` and assert `load("b").is_err()`; assert `SetListed` with a stale revision gives `Conflict`.
- [ ] **Step 2: Extend the group API test** `group_import_stages_together_and_members_keep_their_load_names`: one request with `example` listed and `second` unlisted returns 200 (mixed values are allowed for this action); a request that leaves out a published member returns 409.
- [ ] **Step 3: Run** `cargo test skills`. Expected: compile errors for `SetListed` and `catalog(None)`.
- [ ] **Step 4: Implement** the flag, the action (same checks as `SetEnabled`), the filter, and the `apply_group` arm (eligible: `skill.published.is_some()`).
- [ ] **Step 5: Add `group` to the `list_skills` tool** (optional string). Description: `List skills agents should know about. Some groups list only an entry skill that names the others; load those by name, or pass group to list a whole group.` Keep `additionalProperties: false`.
- [ ] **Step 6: Write the failing page test** `chooses which skills of a group agents see`: with members `router` and `rpg` published and listed, the selector `[data-action=group-listing]` shows `All skills`; choosing `Only router` posts to the group actions endpoint `{router:{action:'set_listed',revision:1,listed:true}, rpg:{action:'set_listed',revision:1,listed:false}}`; rendering `rpg` with `unlisted:true` selects `Only router` and shows `Unlisted` on its row.
- [ ] **Step 7: Implement the selector and a per-skill button** (`List` / `Unlist`, published skills only). `Custom` is a disabled option, shown only when it applies. Show a warning above the skills when more than 100 are enabled and listed: `Claude Code shows at most 100 skills per server. Unlist some.`
- [ ] **Step 8: Correct the state file's name** in the unreleased CHANGELOG entry: it is `aiproxy-skills.json`, not `skills.json`. Document the listed flag in the README.
- [ ] **Step 9: Run** `cargo test skills && cargo clippy --all-targets && (cd agent/pi/extensions/aiproxy && npx vitest run)`. Expected: all pass, no warnings.
- [ ] **Step 10: Commit** `feat: unlist skills so agents see short lists`

### Task 2: Group names in the registry

**Files:** Create `src/skill_names.rs`. Modify `src/lib.rs`, `src/skills.rs`, `src/skills_fetch.rs`, `src/skills_mcp.rs`. Test: unit tests in `src/skill_names.rs`, `tests/skills_store.rs`, `tests/skills_fetch.rs`.

**Interfaces — consumes:** Task 1. **Produces:**
- `split(key: &str) -> (Option<&str>, &str)` returns group and short name
- `valid_key(key: &str) -> bool`; at most one `:`, both parts `valid_name`, group not `local`
- `slug(text: &str) -> String`: lowercase, every other run of characters becomes one `-`, trimmed, at most 64, `"skills"` when empty
- `default_group(plugin: Option<&str>, repo: &str) -> String`; a result of `local` becomes `local-skills`
- `migrate(skills: BTreeMap<String, Skill>) -> BTreeMap<String, Skill>`
- `SkillsError::Ambiguous(String)`, message `several skills are named {short}: {full names, comma separated}; use a full name`, HTTP 409
- `LoadedSkill.group_note: Option<String>`, left out when `None`
- `AdminSnapshot.version` is `2`

- [ ] **Step 1: Write failing unit tests** for the name rules: `split("superpowers:brainstorming")`; `valid_key` rejects `a:b:c`, `:a`, `a:`, `local:a`, `A:b`; `slug("Awesome_GameDev.Skills") == "awesome-gamedev-skills"`; `default_group(Some("gamedev"), "awesome-gamedev-agent-skills") == "gamedev"`; `default_group(None, "local") == "local-skills"`.
- [ ] **Step 2: Write the failing migration test** `skills_version_one_moves_to_groups_and_keeps_a_backup`. State: version 1 with `x` from `o1/repo`, `y` from `o2/repo` and local `mine`, where `x` and `y` share revision numbers. After `open`: the keys are `mine`, `o1-repo:x`, `o2-repo:y` (two owners with one repository name: every such group gets the owner in front); `<file>.v1.bak` equals the original bytes; after one saved change a second `open` succeeds and leaves the backup unchanged. With one owner only, the group is `repo`.
- [ ] **Step 3: Write the failing lookup test** `skills_short_names_resolve_until_they_clash`: `load("x")` returns `name == "g:x"`; with `h:x` enabled too, `load("x")` is `Ambiguous` naming both; disabling `h:x` makes it resolve again; an ungrouped `x` wins over both; `read_file`, `bundle` and `load` accept both forms; `save_agent_draft("x", …)` creates an ungrouped skill and never resolves to a group.
- [ ] **Step 4: Run** `cargo test skill`. Expected: FAIL.
- [ ] **Step 5: Implement.** `catalog` returns the registry key as the name (today it returns the short `metadata.name`). `current()` resolves names; draft and admin actions use exact keys only. `validate_snapshot` compares the frontmatter name with the short part of the key. Copy the backup before the first migrated state is used, with create-new semantics; a backup that already exists is kept; any other copy error stops startup.
- [ ] **Step 6: Add `group_note`** for grouped skills, exact text with `G` as the group: `This skill belongs to the group G. A short skill name in its text, such as other-skill, means G:other-skill: load it with that name. A path such as ../other-skill/file.md means file.md in G:other-skill: load that skill first, then read the file.`
- [ ] **Step 7: Accept full names in `skills_fetch::fetch`** (`valid_key`), and add a fetch test for `g:x`.
- [ ] **Step 8: Run** `cargo test`. Expected: PASS. **Commit** `feat: name skills by group`

### Task 3: Groups in import and dashboard

**Files:** Modify `skills-import/helper.mjs`, `src/skills_github.rs`, `src/skills_api.rs`, `src/skills_page.html`, `README.md`, `CHANGELOG.md`. Test: `skills-import/helper.test.mjs`, `src/skills_github.rs` tests, `skills_page.test.ts`.

**Interfaces — consumes:** `default_group`, `split`, `valid_key`. **Produces:**
- Helper `pluginName(root) -> string | undefined`; discovery result gains `plugin?: string`
- Discover response gains `group: string` and `group_locked: boolean` (true when the repository already has a group)
- `/api/skills/import` and `/api/skills/import-group` take a required `group: string`
- `POST /api/skills/groups/{owner}/{repo}/rename` with `{"group": "new-name"}` returns the admin snapshot

- [ ] **Step 1: Write the failing helper test**: `plugin.json` name wins; one plugin in `marketplace.json` is used; two plugins, a missing file, invalid JSON or a symlink give `undefined` and do not stop discovery.
- [ ] **Step 2: Write failing API tests**: importing `example` from `test/repo` as group `g` creates `g:example`; the same short name from `other/repo` as group `h` also succeeds; importing `other/repo` as `g` gives 409 `Group g belongs to test/repo. Choose another name.`; importing `test/repo` again under another group gives 409; `local` and `Bad Name` give 400; rename moves every member in one save, keeps enabled, listed, draft and previous state, and gives 409 when another repository has the name; update checks still find the members after a rename.
- [ ] **Step 3: Run both suites.** Expected: FAIL.
- [ ] **Step 4: Implement.** `Imported.name` stays the short name; callers build the key. `check_group` and the single update check must send the short name to the helper, because it compares it with the frontmatter, and use the full name for the registry. `refuse_existing` checks full names. The plugin name from the helper is untrusted: pass it through `default_group`.
- [ ] **Step 5: Write the failing page test**: the import form shows `Group name` filled from discovery and read-only when locked; the import body contains it; skills already in this group are marked `already in registry`, while the same short name in another group can be selected; a group card is titled with the group name and has **Rename group**.
- [ ] **Step 6: Implement the page.** Rows in a group card show the short name, with the full name as tooltip. Buttons send full names.
- [ ] **Step 7: Document** full names, renaming, the backup file and the way back in README and CHANGELOG.
- [ ] **Step 8: Run** `cargo test && (cd skills-import && npm test) && (cd agent/pi/extensions/aiproxy && npx vitest run)`. Expected: PASS. **Commit** `feat: choose a group name when importing skills`

### Task 4: Pi extension accepts full names

**Files:** Modify `skill-hooks.ts`, `skill-install.ts`, `index.ts`, `mcp.ts` and `README.md` in `agent/pi/extensions/aiproxy/`. Test: `skill-hooks.test.ts`, `skill-install.test.ts`, `mcp.test.ts`, `loadConfig.test.ts`.

**Interfaces — produces:** `validSkillName` accepts `name` and `group:name`; `matchesSkillName(requested: string, full: string): boolean` is true for equal names, or when `requested` has no `:` and `full` ends with `":" + requested`; `LoadedSkill.group_note?: string`.

- [ ] **Step 1: Write failing tests**: `decodeSkill` accepts reply `g:x` for request `x` and rejects `g:y` for `x`, and `h:x` for `g:x`; loading `x` then `g:x` activates one hook; `loadSkills: "superpowers:brainstorming"` survives config parsing; startup text contains content, note and `group_note` in that order; the install folder for `g:x` is `g+x`, and a local tool namespace is `g-x`.
- [ ] **Step 2: Run** `npx vitest run`. Expected: FAIL. **Step 3: Implement.** Hook slots are keyed by the full name in the reply.
- [ ] **Step 4: Run** `npx vitest run && npm run typecheck`. Expected: PASS. An unchanged gateway that sends plain names must keep working, so the existing tests stay as they are.
- [ ] **Step 5: Commit** `feat: load grouped skills in the Pi extension`

### Task 5: yuck accepts full names (repository `/work`)

**Files:** Modify `crates/yuck-core/src/setup/startup.rs`, `crates/yuck-core/src/skills/mod.rs`, `crates/yuck-core/src/skills/intercept.rs`, `crates/yuck-core/src/skills/install/mod.rs`. Test beside each.

**Interfaces — produces:** `skills::same_skill(requested: &str, full: &str) -> bool`, the same rule as `matchesSkillName`.

- [ ] **Step 1: Write failing tests**: `restore_pins(&[("g:x", 5)], &["x"])` keeps the pin; `valid_skill_name` accepts `g:x` and rejects `a:b:c` and `../x`; the install folder for `g:x` is `g+x`; a loaded skill's text ends with `group_note` when the reply has one, both at startup and through `LoadSkillIntercept`.
- [ ] **Step 2: Run** `cargo test -p yuck-core skills` and `cargo test -p yuck-core setup`. Expected: FAIL. **Step 3: Implement.** Skill folders keep the reply's name, for example `g:x@5`.
- [ ] **Step 4: Run** `cargo test -p yuck-core && cargo clippy --all-targets`. Expected: PASS. **Commit** in `/work`: `feat: load aiproxy skills by group name`

### Task 6: Serve the MCP Skills extension

**Files:** Create `src/skills_ext.rs`. Modify `src/lib.rs`, `src/skills_mcp.rs`, `src/skills.rs` (read access for the new module only). Test: unit tests in `src/skills_ext.rs`, `tests/skills_mcp.rs`.

**Interfaces — consumes:** `split`, `Skill.unlisted`, `group_note`. **Produces:**
- `list(store: &SkillsStore) -> Value`, `get(store: &SkillsStore, uri: &str) -> Option<Value>`, `read(store: &SkillsStore, uri: &str) -> Option<Value>`: complete result objects
- Every result has `"resultType":"complete"`, `"ttlMs":60000`, `"cacheScope":"public"`
- An entry is `{uri, frontmatter, resources:[{uri, digest:"sha256:<64 hex>", size}]}`

- [ ] **Step 1: Write failing unit tests**
  - `gamedev:router` has the address `skill://gamedev/router/SKILL.md`; ungrouped `mine` has `skill://local/mine/SKILL.md`.
  - For every listed resource, the bytes from `read` have exactly the listed size and digest. The fixture has a Note to agents, a binary file and a nested file.
  - `frontmatter` equals the served file's YAML, including an unknown field such as `metadata: {a: [1, true]}`.
  - An unlisted skill is absent from `list` and present in `get` and `read`. A disabled skill and a draft are absent from all three.
  - A skill with a Pi extension serves only files below its own folder, with paths relative to it.
  - `read` gives `text` for UTF-8 and `blob` for other files. Unknown addresses, `..` and an address of another scheme give `None`.
- [ ] **Step 2: Run** `cargo test skills_ext`. Expected: FAIL. **Step 3: Implement.** The served `SKILL.md` is the approved text, then `\n\n## Note to agents\n\n<note>` when there is a note, then `\n\n## Skill group\n\n` for grouped skills with this text: `A short skill name here, such as other-skill, means skill://G/other-skill/SKILL.md on this MCP server. If your skill tool cannot open that address, call the load_skill tool with G:other-skill. A path such as ../other-skill/file.md is skill://G/other-skill/file.md.`
- [ ] **Step 4: Write the failing wire test** `skills_extension_answers_the_2026_07_28_protocol` against `/mcp/skills`: `server/discover` declares `resources` and `extensions["io.modelcontextprotocol/skills"]`; `skills/list`, `skills/get`, `resources/read` and an empty `resources/list` answer; an unknown address gives error `-32602`; `initialize` with 2025-03-26 and `tools/list` still work. Requests need the headers `mcp-protocol-version`, `mcp-method` and, for `resources/read`, `mcp-name`, plus `_meta` with protocol version, client info and client capabilities.
- [ ] **Step 5: Wire it** in `Handler`: `get_info` capabilities, `on_custom_request` for `skills/list` and `skills/get`, and `read_resource`. `ReadResourceResult` already has `with_ttl_ms` and `with_cache_scope`.
- [ ] **Step 6: Run** `cargo test && cargo clippy --all-targets`. Expected: PASS. **Commit** `feat: serve skills through the MCP Skills extension`

### Task 7: Prove it in real harnesses

**Files:** Modify `README.md`, `CHANGELOG.md`, and the spec's *Known limits*.

- [ ] **Step 1: Start a local aiproxy** on a loopback port with a temporary config and state file. Import `gamedev-skills/awesome-gamedev-agent-skills` (83 skills, group `gamedev`) and `obra/superpowers` (15). Publish and enable both. Set *Only router* for `gamedev`.
- [ ] **Step 2: Claude Code.** In a temporary project, add the server with `claude mcp add --transport http skills http://127.0.0.1:PORT/mcp/skills` at local scope, and start with `claude --debug=mcp`. Expected: 16 skills are shown, no entry is dropped in the debug log, `/skills:router` loads.
- [ ] **Step 3: Unlisted skills in Claude Code.** Ask for a Godot double jump. Record which path the agent uses to open `godot-2d-movement`: its address, or `load_skill`. Either is a pass. If neither works, stop and report.
- [ ] **Step 4: opencode**, if the owner wants it installed for this test: the same two checks.
- [ ] **Step 5: Pi and yuck** against the same server: load `brainstorming` by short name and `gamedev:rpg` by full name.
- [ ] **Step 6: Document** the setup line for each harness and the findings of step 3. Say that a client using `/mcp/skills` should leave `skills` out of `X-MCP-Servers` on `/mcp`, so it does not get the tools twice. Remove the temporary server entry and files.
- [ ] **Step 7: Commit** `docs: connect harnesses to aiproxy skills`

## Accepted limit

A yuck session saved before the upgrade has the short name in its pin. When it is resumed, files of a skill that is now grouped are not restored until the agent loads the skill again.

## Deploy order

1. Install the new Pi extension and yuck first. Both still work with the current gateway.
2. Back up `aiproxy-skills.json`, then deploy aiproxy.
3. Check the group names on `/skills` and rename them where needed, for example `awesome-gamedev-agent-skills` to `gamedev`.
