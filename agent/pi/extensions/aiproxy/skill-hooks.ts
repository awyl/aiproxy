import { createHash } from "node:crypto";
import { mkdtemp, mkdir, writeFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createJiti } from "jiti";
import * as host from "@earendil-works/pi-coding-agent";
import type { ExtensionAPI, ExtensionContext, SessionShutdownEvent, SessionStartEvent } from "@earendil-works/pi-coding-agent";

const MAX_FILE = 512 * 1024;
const MAX_BUNDLE = 4 * 1024 * 1024;
type File = { path: string; data: string };
type Bundle = { entry: string; skill_path: string; sha256: string; files: File[] };
export type LoadedSkill = { name: string; revision: number; content: string; note?: string | null; group_note?: string; pi_hook?: unknown };

/** A skill name, or group:name. */
export const validSkillName = (name: string) => {
  const parts = name.split(":");
  return parts.length <= 2 && parts.every(part => part.length <= 64 && /^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(part));
};

/** Whether a reply's full name answers a request that may have used the short name. */
export const matchesSkillName = (requested: string, full: string) =>
  full === requested || (!requested.includes(":") && full.endsWith(":" + requested));

export function skillOrigin(raw: string | undefined): string | undefined {
  try {
    if (!raw) return;
    const url = new URL(raw);
    if (url.username || url.password || url.search || url.hash) return;
    if (url.protocol === "https:" || url.protocol === "http:") return url.origin;
  } catch { /* Invalid origins never grant code trust. */ }
}

export function decodeSkill(text: string, expected: string): LoadedSkill {
  if (text.length > 8 * 1024 * 1024) throw new Error("Skill response is too large");
  const value = JSON.parse(text);
  if (!value || typeof value !== "object" || typeof value.name !== "string" ||
      !validSkillName(expected) || !validSkillName(value.name) || !matchesSkillName(expected, value.name) ||
      !Number.isSafeInteger(value.revision) || value.revision < 1 || typeof value.content !== "string" ||
      [value.note, value.group_note].some(note => note != null && typeof note !== "string")) {
    throw new Error("Invalid skill response");
  }
  return value;
}

function checkedBundle(value: unknown, content: string): Bundle {
  const bundle = value as Bundle;
  if (!bundle || typeof bundle.entry !== "string" || !/\.[cm]?[jt]s$/.test(bundle.entry) ||
      typeof bundle.skill_path !== "string" || !/^(?:.*\/)?SKILL\.md$/.test(bundle.skill_path) ||
      typeof bundle.sha256 !== "string" || !/^[a-f0-9]{64}$/.test(bundle.sha256) ||
      !Array.isArray(bundle.files) || !bundle.files.length || bundle.files.length > 256) {
    throw new Error("Invalid Pi hook bundle");
  }
  const names = new Map<string, { path: string; file: boolean }>();
  let total = 0;
  for (const file of bundle.files) {
    if (!file || typeof file.path !== "string" || file.path.length > 512 || typeof file.data !== "string" ||
        file.data.length > Math.ceil(MAX_FILE / 3) * 4) throw new Error("Invalid Pi hook file");
    const parts = file.path.split("/");
    let path = "";
    for (const [index, part] of parts.entries()) {
      const lower = part.toLowerCase();
      if (!part || part.length > 128 || /[^ -~]|[\\:<>"|?*]/.test(part) || /[. ]$/.test(part) ||
          /^(?:con|prn|aux|nul|com[0-9]|lpt[0-9])$/i.test(part.split(".")[0].trimEnd()) ||
          lower === ".git" || lower === "node_modules") throw new Error("Unsafe Pi hook file path");
      path += (path ? "/" : "") + part;
      const key = path.toLowerCase();
      const isFile = index === parts.length - 1;
      const prev = names.get(key);
      if (prev && (prev.path !== path || prev.file || isFile)) throw new Error("Colliding Pi hook file path");
      names.set(key, { path, file: isFile });
    }
    const bytes = Buffer.from(file.data, "base64");
    total += bytes.length;
    if (bytes.toString("base64") !== file.data || bytes.length > MAX_FILE || total > MAX_BUNDLE) {
      throw new Error("Invalid or oversized Pi hook file");
    }
  }
  const files = [...bundle.files].sort((a,b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0);
  const hash = createHash("sha256");
  for (const {path,data} of files) hash.update(path + "\0" + data + "\n");
  const markdown = files.find(file => file.path === bundle.skill_path);
  if (!files.some(file => file.path === bundle.entry) || !markdown ||
      Buffer.from(markdown.data,"base64").toString("utf8") !== content ||
      hash.digest("hex") !== bundle.sha256) throw new Error("Pi hook bundle does not match the approved skill revision");
  return {...bundle, files};
}

type LifecycleHook<Event> = (event: Event, ctx: ExtensionContext) => unknown;

function capture<Event>(hooks: LifecycleHook<Event>[], handler: LifecycleHook<Event>) {
  const callback: LifecycleHook<Event> = (event, ctx) => handler(event, ctx);
  hooks.push(callback);
  return () => { const index = hooks.indexOf(callback); if (index >= 0) hooks.splice(index, 1); };
}

export function createSkillHookActivator(pi: ExtensionAPI) {
  const slots = new Map<string, { revision: number; digest: string; ready: Promise<void> }>();
  const directories = new Set<string>();
  const shutdown: LifecycleHook<SessionShutdownEvent>[] = [];
  let closed = false;
  pi.on("session_shutdown", async (event, ctx) => {
    if (closed) return;
    closed = true;
    await Promise.allSettled([...slots.values()].map(slot => slot.ready));
    const failures: unknown[] = [];
    for (const close of [...shutdown]) {
      try { await close(event, ctx); }
      catch (error) { failures.push(error); }
    }
    const removed = await Promise.allSettled([...directories].map(dir => rm(dir, { recursive: true, force: true })));
    for (const result of removed) if (result.status === "rejected") failures.push(result.reason);
    if (failures.length) throw new AggregateError(failures, failures.map(String).join("; "));
  });
  const jiti = createJiti(import.meta.url, {
    tryNative: false,
    fsCache: false,
    moduleCache: false,
    virtualModules: { "@earendil-works/pi-coding-agent": host },
  });

  return async (origin: string, skill: LoadedSkill, ctx: ExtensionContext, event?: SessionStartEvent,
    local?: { names: Set<string>; assertConnected(): void }) => {
    if (closed) throw new Error("Cannot load a Pi hook after session shutdown");
    const key = origin + "/" + skill.name;
    const previous = slots.get(key);
    if (previous && previous.revision !== skill.revision) {
      throw new Error(`Pi hook for ${skill.name} is already pinned to revision ${previous.revision}; start a new session to load revision ${skill.revision}`);
    }
    if (skill.pi_hook === undefined) {
      if (previous) throw new Error(`Missing Pi hook for active skill ${skill.name}`);
      return;
    }
    const bundle = checkedBundle(skill.pi_hook, skill.content);
    if (previous) {
      if (previous.digest !== bundle.sha256) throw new Error(`Pi hook digest changed for ${skill.name} revision ${skill.revision}`);
      return previous.ready;
    }
    // Reserve before even the first filesystem operation. A failed factory may already have registered hooks.
    const ready = Promise.resolve().then(async () => {
      const dir = await mkdtemp(join(tmpdir(), "aiproxy-pi-skill-"));
      directories.add(dir);
      for (const {path,data} of bundle.files) {
        const dest = join(dir,path);
        await mkdir(dirname(dest), { recursive: true, mode: 0o700 });
        await writeFile(dest, Buffer.from(data,"base64"), { flag: "wx", mode: 0o600 });
      }
      const register = await jiti.import(join(dir,bundle.entry), { default: true });
      if (typeof register !== "function") throw new Error("Pi hook entry must export an extension factory");
      const startup: LifecycleHook<SessionStartEvent>[] = [];
      const pending: Array<() => void> = [];
      let ready = !local;
      const subscribe = (fn: () => () => void) => {
        if (ready) return fn();
        let unsubscribe: (() => void) | undefined;
        let cancelled = false;
        pending.push(() => { if (!cancelled) unsubscribe = fn(); });
        return () => { cancelled = true; unsubscribe?.(); };
      };
      await register({
        ...pi,
        ...(local && { registerTool: (tool: Parameters<ExtensionAPI["registerTool"]>[0]) => {
          if (local.names.has(tool.name)) throw new Error(`Pi hook tool name collides with local MCP: ${tool.name}`);
          pi.registerTool(tool);
        } }),
        on: (name: string, handler: LifecycleHook<SessionStartEvent> | LifecycleHook<SessionShutdownEvent>) => {
          // On old Pi an appended handler can run in the current dispatch.
          if (name === "session_start") return capture(startup, handler as LifecycleHook<SessionStartEvent>);
          // Keep the downloaded files until these callbacks have finished.
          if (name === "session_shutdown") return subscribe(() => capture(shutdown, handler as LifecycleHook<SessionShutdownEvent>));
          return subscribe(() => Reflect.apply(pi.on, pi, [name, handler]));
        },
      });
      local?.assertConnected();
      for (const initialize of [...startup]) await initialize(event ?? {type: "session_start", reason: "startup"}, ctx);
      local?.assertConnected();
      ready = true;
      for (const attach of pending) attach();
    }).catch(error => {
      throw new Error(`Pi hook for ${skill.name} failed; start a new session before retrying: ${error instanceof Error ? error.message : String(error)}`);
    });
    slots.set(key, {revision:skill.revision,digest:bundle.sha256,ready});
    return ready;
  };
}
