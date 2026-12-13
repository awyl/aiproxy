# Skill import hook review implementation plan

> **For agentic workers:** Follow test-driven development and verify before handoff.

**Goal:** Make executable Pi extensions opt-in on GitHub imports and show group approval blockers inline.

- [x] In `agent/pi/extensions/aiproxy/tests/skills_page.test.ts`, verify default single and group imports omit advertised hooks, explicit group opt-in sends only the chosen entry, and approval stays blocked with an inline explanation until the executable draft is opened. Run the tests red.
- [x] In `src/skills_page.html`, use an instructions-only default in both selectors and show the blocker beside the group approval action. Keep exact digest approval and existing drafts unchanged.
- [x] Run Pi tests and typecheck, and verify the import/review workflow with the live Superpowers declaration if available.
