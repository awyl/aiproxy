# Manifest-first GitHub skill import

## Intent

Paste a GitHub URL and get a ready-to-review Pi install recipe from the upstream declaration, without picking through unrelated skills or writing JSON. Move the manual recipe editor under the skill that owns it and give its action a package icon.

## Approach

Use root `server.json` from the existing pinned GitHub checkout. This keeps upstream in charge of the package and arguments. Do not scrape READMEs, add a per-repository recipe table, execute a launcher, or treat any `package.json` as a server declaration.

When the manifest offers one supported exact npm/stdio package, look up the verified release metadata on the public npm registry for the executable and integrity hash. Preview the package, version, executable, arguments and any attached instructions. Stage a single draft for approval. Import never runs the package, enables the skill, or changes local Pi config. Keep local confirmation for recipe changes.

Attach a clear match from the same checkout: an exact name at the canonical top-level skill path, a single skill from a matching upstream plugin's explicitly advertised skill directory, or the only skill in the repository. If no match is clear, import the server without choosing unrelated Markdown; use short generated instructions that identify the server. If there is no supported manifest, show the existing skill chooser, with a reason if a manifest was present. Do not silently replace or remove an existing executable recipe on a failed lookup.

**Check for update** reads the same manifest at the latest tracked commit. Stage a new draft for a recipe-only change, even if the skill Markdown and companion files are unchanged. For imports from 0.7.0, attach a manifest recipe only when its matched instructions are the saved skill; do not rebind the skill to another server. Explicit instructions-only imports stay instructions-only. An unsupported or unavailable manifest never clears a published recipe.

GitHub-imported skills are read-only locally: hide both edit actions and reject text or install recipe edits through the store (including MCP draft writes). Keep Check for update, review, publish, enable/disable, rollback and remove. Locally created skills stay editable.

Keep one editor, in the selected local skill card. Switch cards when another package icon is clicked. Its accessible name and revision-safe save flow stay the same. Do not change the draft-token panel.
