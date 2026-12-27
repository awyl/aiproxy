import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it, vi } from "vitest";
import { ensureSkillInstall } from "../skill-install.ts";

it("serializes real npm installs, skips lifecycle scripts, repairs corruption, and rejects unapproved changes", async () => {
  const root = await mkdtemp(join(tmpdir(), "aiproxy-install-test-"));
  try {
    const fixture = join(root, "package");
    await mkdir(fixture);
    await writeFile(join(fixture, "package.json"), JSON.stringify({
      name: "fixture", version: "1.2.3", bin: { fixture: "cli.js" },
      scripts: { postinstall: "node -e \"require('fs').writeFileSync('RAN', 'bad')\"" },
    }));
    const cli = "#!/usr/bin/env node\nconsole.log('fixture');\n";
    await writeFile(join(fixture, "cli.js"), cli, {mode: 0o755});
    execFileSync("tar", ["-czf", join(root, "fixture.tgz"), "-C", root, "package"]);
    const bytes = await readFile(join(root, "fixture.tgz"));
    const recipe = { package: "fixture", version: "1.2.3", integrity: "sha512-" + createHash("sha512").update(bytes).digest("base64"), mcp: { bin: "fixture", args: [] as string[] } };
    const approved = (recipe: object) => ({ recipe, sha256: createHash("sha256").update(JSON.stringify(recipe)).digest("hex") });
    const fetchTarball = vi.fn(async () => bytes);
    const confirm = vi.fn(async () => false);
    const badTarball = vi.fn(async () => Buffer.from("not the approved tarball"));
    await expect(ensureSkillInstall("https://proxy.test", "invalid-integrity", approved(recipe), confirm,
      AbortSignal.timeout(10_000), {root: join(root, "installs"), fetchTarball: badTarball})).rejects.toThrow("integrity mismatch");
    const run = (args: string[] = [], consent = confirm) => ensureSkillInstall("http://host.containers.internal:9999", "fixture", approved({...recipe, mcp:{...recipe.mcp,args}}), consent, AbortSignal.timeout(20_000), { root: join(root, "installs"), fetchTarball });
    const [first, second] = await Promise.all([run(), run()]);
    expect(first).toEqual(second);
    expect(fetchTarball).toHaveBeenCalledTimes(1);
    expect(confirm).not.toHaveBeenCalled();
    await expect(readFile(join(first.packageDir, "RAN"))).rejects.toMatchObject({code:"ENOENT"});
    await writeFile(first.mcp!.command, "corrupted");
    const repaired = await run();
    expect(await readFile(repaired.mcp!.command, "utf8")).toBe(cli);
    expect(fetchTarball).toHaveBeenCalledTimes(1);
    await expect(run(["changed"])).rejects.toThrow(/approval/);
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(await run()).toEqual(repaired);
    await rm(join(repaired.packageDir, "..", ".."), {recursive:true,force:true});
    const rebuilt = await run();
    expect(await readFile(rebuilt.mcp!.command, "utf8")).toBe(cli);
    expect(fetchTarball).toHaveBeenCalledTimes(2);
    expect(confirm).toHaveBeenCalledTimes(1);
    const changed = await run(["changed"], vi.fn(async () => true));
    expect(changed.mcp?.args).toEqual(["changed"]);
    const grouped = await ensureSkillInstall("https://proxy.test", "g:fixture", approved(recipe), confirm,
      AbortSignal.timeout(20_000), { root: join(root, "installs"), fetchTarball });
    expect(grouped.packageDir).toContain("/g+fixture/");
  } finally { await rm(root, {recursive:true,force:true}); }
}, 30_000);
