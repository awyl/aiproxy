import { createHash } from "node:crypto";
import { it, expect, vi } from "vitest";
import { createSkillHookActivator, decodeSkill, type LoadedSkill } from "../skill-hooks.ts";

function skill(code: string, revision = 3): LoadedSkill {
  const content = "A real approved skill";
  const files = [
    { path: "SKILL.md", data: Buffer.from(content).toString("base64") },
    { path: "hook.mjs", data: Buffer.from(code).toString("base64") },
  ];
  const sha256 = createHash("sha256").update(files.map(file => file.path + "\0" + file.data + "\n").join("")).digest("hex");
  return { name: "example", content, revision, pi_hook: { entry: "hook.mjs", skill_path: "SKILL.md", sha256, files } };
}

function session() {
  const hooks = new Map<string, ((...args: any[]) => unknown)[]>();
  const register = vi.fn();
  const pi = { register, on(name: string, cb: (...args: any[]) => unknown) {
    const list = hooks.get(name) ?? [];
    list.push(cb);
    hooks.set(name, list);
  } };
  const activate = createSkillHookActivator(pi as never);
  return {
    register, hooks,
    load: (payload: LoadedSkill, ctx: object = {}) => activate("https://test.example", payload, ctx as never),
    close: async (ctx: object = {}) => {
      for (const hook of hooks.get("session_shutdown") ?? []) await hook({type:"session_shutdown",reason:"quit"},ctx);
    },
  };
}

it("accepts the full name of the requested skill and nothing else", () => {
  const reply = (name: string) => JSON.stringify({ name, revision: 1, content: "text" });
  for (const [asked, got] of [["x", "x"], ["x", "g:x"], ["g:x", "g:x"]]) {
    expect(decodeSkill(reply(got), asked).name).toBe(got);
  }
  for (const [asked, got] of [["x", "g:y"], ["x", "g:my-x"], ["g:x", "h:x"], ["g:x", "x"], ["x", "../a:x"], ["x", "a:b:x"], ["a:b:c", "a:b:c"]]) {
    expect(() => decodeSkill(reply(got), asked), asked + " " + got).toThrow("Invalid skill response");
  }
});

it("shares the import and an in-flight initializer between overlapping loads", async () => {
  const s = session(), fresh = session();
  const payload = skill("export default pi=>{ pi.register(); pi.on('session_start',(_e,c)=>c.initialize()); };");
  let resume!: () => void, seen!: () => void;
  const wasStarted = new Promise<void>(resolve => { seen = resolve; });
  const initialize = vi.fn(() => new Promise<void>(resolve => { resume = resolve; seen(); }));
  try {
    const first = s.load(payload, { initialize });
    await wasStarted;
    const second = s.load(payload, { initialize });
    resume();
    await Promise.all([first, second]);
    expect(s.register).toHaveBeenCalledTimes(1);
    expect(initialize).toHaveBeenCalledTimes(1);
    await expect(s.load(skill("export default () => {}",4))).rejects.toThrow(/pinned to revision 3/);
    await fresh.load(skill("export default pi=>pi.register()",4));
    expect(fresh.register).toHaveBeenCalledTimes(1);
  } finally {
    resume?.();
    await s.close();
    await fresh.close();
  }
});

it("never retries a factory that registered a hook before failing", async () => {
  const s = session();
  try {
    const payload = skill("export default pi=>{ pi.on('input',()=>{}); throw new Error('after registering'); };");
    for (let i=0;i<2;i++) {
      await expect(s.load(payload)).rejects.toThrow(/start a new session.*after registering/);
    }
    expect(s.hooks.get("input")).toHaveLength(1);
  } finally { await s.close(); }
});

it("checks unsafe paths and digest mismatches before evaluating the module", async () => {
  const s = session();
  try {
    const payload = skill("export default pi=>pi.register()");
    const hook = payload.pi_hook as { files: { path: string }[]; sha256: string };
    hook.files[0].path = "../SKILL.md";
    await expect(s.load(payload)).rejects.toThrow(/unsafe/i);
    hook.files[0].path = "SKILL.md";
    hook.sha256 = "0".repeat(64);
    await expect(s.load(payload)).rejects.toThrow(/does not match/i);
    expect(s.register).not.toHaveBeenCalled();
  } finally { await s.close(); }
});

it("does not delete the bundle until shutdown callbacks finish", async () => {
  const { existsSync } = await import("node:fs");
  const s = session();
  const payload = skill(`
    import { existsSync } from 'node:fs';
    export default pi=>pi.on('session_shutdown',async (event,ctx)=>{
      const path=new URL('./SKILL.md',import.meta.url);
      await Promise.resolve();
      ctx.report(event.reason,path,existsSync(path));
    });
  `);
  await s.load(payload);
  const report = vi.fn();
  await s.close({report});
  expect(report).toHaveBeenCalledWith("quit",expect.any(URL),true);
  expect(existsSync(report.mock.calls[0][1])).toBe(false);
});

it("runs the remaining shutdown callbacks and removes the bundle if one callback throws", async () => {
  const { existsSync } = await import("node:fs");
  const s = session();
  await s.load(skill(`
    export default pi=>{
      pi.on('session_shutdown',()=>{throw new Error('shutdown failure');});
      pi.on('session_shutdown',(_e,ctx)=>ctx.report(new URL('./SKILL.md',import.meta.url)));
    };
  `));
  const report=vi.fn();
  await expect(s.close({report})).rejects.toThrow(/shutdown failure/);
  expect(report).toHaveBeenCalledTimes(1);
  expect(existsSync(report.mock.calls[0][0])).toBe(false);
});
