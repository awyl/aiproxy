# Skills for every agent

## Goal

aiproxy is the one place to manage skills. Every agent the owner starts, in any harness, can find and load them. Large collections must not flood the agent's context, and two repositories may use the same skill name.

The owner does not know in advance which agent needs which skill. The design therefore has no per-agent skill lists.

## What exists today

- Skills are keyed by their short name. Two repositories with a `code-review` skill cannot both be imported.
- `list_skills` returns every enabled skill. The 83 skills of `gamedev-skills/awesome-gamedev-agent-skills` cost about 9,800 tokens (estimate, 4 characters per token). Its own `router` skill names the other 82, so listing `router` alone costs about 100.
- Agents reach skills only through aiproxy's own tools. Claude Code and opencode can also show skills natively from a server that speaks the MCP Skills extension (`io.modelcontextprotocol/skills`, SEP-2640, Final).

## 1. Listed and unlisted skills

- Every skill has a listed flag. The default is listed.
- `list_skills` returns enabled and listed skills. `load_skill`, `read_skill_file` and the bundle download work for every enabled skill, listed or not.
- `list_skills` accepts an optional `group`. It then returns all enabled skills of that group, unlisted ones too. This is the way in when a group has no router skill.
- A group card on `/skills` has a selector **Agents see**: *All skills*, *Only <skill>*, and *Custom* when neither applies. Each published skill also has its own list/unlist button.
- Listing is not access control. Disabling a skill still blocks it completely.

## 2. Group names

- A skill's full name is `group:name`, for example `superpowers:brainstorming`. This is the form skill files already use to refer to each other. Skills written in the dashboard or by an agent have no group and keep their plain name.
- The name in `SKILL.md` stays the short name. aiproxy never edits upstream files.
- One repository has one group, and one group belongs to one repository. The default is the plugin name from `.claude-plugin/plugin.json`, then the only plugin in `.claude-plugin/marketplace.json`, then the repository name. The owner can change it at import, or later with **Rename group**.
- `local` is reserved, because section 3 uses it.
- Looking up a name: an exact full name wins. Otherwise a name without `:` finds the one enabled skill with that short name. If several match, the error lists their full names.
- Replies always carry the full name. Clients use it as the identity, so loading the same skill by its short and its full name counts as one skill.
- A grouped skill's `load_skill` reply has a `group_note`. It explains that short names in the text mean the same group, and how to open a `../other-skill/file` path.

### Existing registries

The state file moves from version 1 to version 2. On opening a version 1 file, aiproxy first copies it to `<file>.v1.bak`, then puts GitHub skills in a group named after their repository. The backup is never overwritten. To go back to an older aiproxy, restore that file.

## 3. MCP Skills extension

- Served at the existing public endpoint `/mcp/skills`, next to the tools. A user adds it once per harness: `claude mcp add --transport http skills https://HOST/mcp/skills`. Skills then appear as `/skills:router`.
- Not served at the combined `/mcp` endpoint. That endpoint is a hand-written JSON-RPC handler for protocol 2025-03-26. Declaring the newer protocol there would affect every other MCP server behind it.
- `skills/list` returns enabled and listed skills. `skills/get` and `resources/read` answer for every enabled skill. Drafts and disabled skills are never served.
- Addresses: `skill://<group>/<name>/<path>`, and `skill://local/<name>/<path>` for skills without a group.
- The served `SKILL.md` is the approved file plus the Note to agents and the group note at the end. Sizes and digests describe the served bytes. The frontmatter is unchanged.
- For a skill imported with a Pi extension, only the files in the skill's own folder are served.
- Claude Code shows at most 100 skills per server. `/skills` warns when more than 100 are enabled and listed.

## Clients

| Client | Path | Change needed |
|---|---|---|
| Claude Code 2.1.331+, opencode | Skills extension | None in the client |
| Pi | `load_skill` through the aiproxy extension | Accept full names |
| yuck | `load_skill` | Match short config names to full names |
| Other MCP clients | `load_skill` | None |

## Known limits

- Tested with Claude Code 2.1.354: it shows the listed skills as `/skills:<name>`, and opens an *unlisted* skill by the address that the served text gives (`/skills:router` opened `godot-2d-movement`). It also reads files of neighbouring skills.
- Claude Code uses the extension only in interactive sessions connected directly to Anthropic, not with `claude -p`, the Agent SDK or a custom `ANTHROPIC_BASE_URL`. There, agents use `list_skills` and `load_skill`.
- Two listed skills with the same short name are both offered, as `<group>:<name>`.
- opencode was not tested.
- Scripts inside a skill need the files on disk. Pi and Claude Code agents must still run `aiproxy skills fetch`; yuck writes the files itself. A script in a neighbouring skill needs both skills fetched into neighbouring folders.

## Not included

Search in `list_skills`, per-agent lists, a skills-extension version of `/mcp`, automatic choice of the router skill.
