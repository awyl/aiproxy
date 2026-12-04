# Local dependencies for shared Pi skills

## Goal

A dashboard owner can define and approve a local dependency for a shared skill. A Pi user lists the skill once in the global `~/.pi/agent/aiproxy.json`. When Pi starts, it installs the dependency if needed, connects any declared local MCP server, and does everything `loadSkills` does for that skill: loads its instructions and activates any approved Pi hooks through the existing loader. The exact prompt behavior of ordinary and hook-bearing skills is unchanged.

```json
{
  "installSkills": "reverse-engineer-anything",
  "loadSkills": "ponytail"
}
```

V1 is Pi only. No `skills__install_skill` tool, Claude adapter, global package install, upstream interactive setup, or automatic uninstall. aiproxy stores and serves approved metadata; it never runs package code on the server.

## Definition and approval

- Add an optional install definition to a skill draft in the existing authenticated Skills dashboard. V1 supports an exact npm package name and version, its registry tarball integrity hash, and an optional local MCP declaration consisting of a package-provided executable and an argument array. No shell command field, arbitrary artifact URLs, env overrides, `sudo`, or npm lifecycle scripts. Required OS packages and analysis engines are user-managed prerequisites.
- Review the package, version, integrity, executable and arguments together. Approve them for the exact skill revision, using the existing draft/publish boundary. Editing the recipe requires a new approval. Draft tokens cannot attach, change, or approve it; importing a skill must not infer an executable install recipe from its text.
- Pi’s executable install path accepts only the explicitly configured global aiproxy origin, under the same trust boundary as Pi hooks. Project config cannot supply the list or redirect the install fetch. Use the exact enabled, approved revision for install metadata, instructions and hooks. Ordinary skill loads remain compatible and never trigger installs.

## Startup and persistence

1. Read `installSkills` as an ordered, comma-separated global list. Deduplicate it against `loadSkills`: installation wins, each name is processed once, install entries run before load-only entries.
2. Fetch and verify the approved revision. The global list authorizes a first install. Persist the accepted install definition identity and, separately, whether the installation passed verification. A change to the package, version, integrity, executable or arguments requires fresh local confirmation displaying the old and new definitions. A text-only skill revision change does not. If confirmation is declined or unavailable, skip that skill; do not run the new definition or silently substitute the old one.
3. Verify the actual installed package and any declared executable, not just the receipt. Reuse verified installs without downloading again. A missing or damaged install can be repaired from the same accepted definition. Stage installs privately under the user's Pi-managed storage, serialize concurrent installs, and only publish a verified result. Verify the direct tarball against the approved digest and retain the resolved npm lockfile for repair; a direct pin is not a review of every transitive dependency.
4. If local MCP is declared, start the installed executable over stdio, without a shell or forwarded aiproxy credentials. Use bounded init/tool discovery, register its tools in the Pi session, and stop its child on session shutdown or partial startup failure. The process operates on the Pi host’s files and runs with the user’s permissions; it is not sandboxed by this feature.
5. Only then call the existing shared skill loader. Report missing recipes, unavailable approvals, install failures or MCP failures with the skill and failed step, then continue with the remaining startup entries. Do not report a failed skill as ready. Removing a name from the config stops starting/loading it on later boots but does not remove its installed files.

## Alternatives

- **Chosen:** One declarative recipe and one startup path. This avoids asking the model to run install commands or duplicating client configuration.
- **Rejected:** An agent-callable installer or arbitrary setup script. Neither is needed for explicit startup opt-in; both widen what may execute locally.
- **Not a substitute:** Hosting the MCP backend on aiproxy. A remote process cannot access files, apps or prerequisite engines that exist only on the Pi machine.

## Acceptance

- Prove the first start installs exactly once, exposes a benign fixture MCP tool, and runs the existing instructions/hook path before the first prompt. A second process reuses the install and reconnects tools; listing it twice does not duplicate activation.
- Verify persistence, same-definition repair, concurrent starts, and changed-definition handling with approval, decline, and no interactive UI. A failed install never replaces a working copy or registers a partial set of tools.
- Verify the dashboard approval boundary, same-revision fetch, the global-origin restriction, and that ordinary Markdown loads stay unchanged. Use a disposable package and local MCP fixture for the first end-to-end proof, not the user's workstation.
