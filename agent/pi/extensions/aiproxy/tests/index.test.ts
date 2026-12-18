import { describe, it, expect, vi, beforeAll, afterAll } from "vitest";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const h = vi.hoisted(() => ({ home: "" }));
vi.mock("node:os", async (importOriginal) => {
  const actual = await importOriginal();
  return { ...(actual as object), homedir: () => h.home };
});

let home = "";
beforeAll(() => {
  home = mkdtempSync(join(tmpdir(), "aiproxy-ext-"));
  h.home = home;
  mkdirSync(join(home, ".pi", "agent"), { recursive: true });
  writeFileSync(
    join(home, ".pi", "agent", "aiproxy.json"),
    JSON.stringify({ baseUrl: "http://cfg:9999/v1", apiKey: "cfgtok" }),
  );
});

afterAll(() => {
  rmSync(home, { recursive: true, force: true });
});

describe("index (glue)", () => {
  it("sets AIPROXY_TOKEN env from config and registers both halves", async () => {
    const before = process.env.AIPROXY_TOKEN;
    // The factory registers the provider with its own fetch, which would reach
    // out to the configured baseUrl — a real network call that made this test
    // flaky (5s timeout) whenever the suite ran in parallel.
    const realFetch = globalThis.fetch;
    globalThis.fetch = (async () =>
      new Response(JSON.stringify({ data: [] }), {
        status: 200,
        headers: { "content-type": "application/json" },
      })) as typeof fetch;
    try {
      const { default: factory } = await import("../index.ts");
      const pi = { registerTool: vi.fn(), registerProvider: vi.fn(), registerCommand: vi.fn(), on: vi.fn() };
      await factory(pi as never);
      expect(process.env.AIPROXY_TOKEN).toBe("cfgtok");
      expect(pi.registerProvider).toHaveBeenCalledTimes(1);
      expect(pi.registerTool).not.toHaveBeenCalled(); // no mcpServers configured
      expect(pi.registerCommand).not.toHaveBeenCalledWith("work", expect.anything());
    } finally {
      globalThis.fetch = realFetch;
      if (before === undefined) delete process.env.AIPROXY_TOKEN;
      else process.env.AIPROXY_TOKEN = before;
    }
  });

  it("wires alias target routing into the usage widget", async () => {
    const before = process.env.AIPROXY_TOKEN;
    const realFetch = globalThis.fetch;
    globalThis.fetch = (async (url: string | URL | Request) => {
      const body = String(url).endsWith("/usage") ? [
        { provider: "openai-codex=bob", windows: [{ label: "5h", used_percent: 84 }] },
        { provider: "openai-codex=alice", windows: [{ label: "5h", used_percent: 42 }] },
      ] : { data: [{ id: "default/planner", target: "openai-codex=alice/gpt-6.1-sol", surface: "responses" }] };
      return new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });
    }) as typeof fetch;
    try {
      const { default: factory } = await import("../index.ts");
      const pi = { registerTool: vi.fn(), registerProvider: vi.fn(), on: vi.fn() };
      await factory(pi as never);
      const setWidget = vi.fn();
      const ctx = {
        model: { provider: "aiproxy", id: "default/planner" },
        ui: { setWidget },
      };
      for (const [event, handler] of pi.on.mock.calls) {
        if (event === "before_provider_headers") await handler({ headers: {} }, ctx);
      }
      for (const [event, handler] of pi.on.mock.calls) {
        if (event === "agent_start") await handler({}, ctx);
      }
      expect(setWidget).toHaveBeenCalledWith("aiproxy-usage", ["[aiproxy] 5h 42%"], { placement: "belowEditor" });
    } finally {
      globalThis.fetch = realFetch;
      if (before === undefined) delete process.env.AIPROXY_TOKEN;
      else process.env.AIPROXY_TOKEN = before;
    }
  });

  it("keeps private upstream tokens out of provider requests, logs and child environments", async () => {
    const { spawnSync } = await import("node:child_process");
    const { readFileSync } = await import("node:fs");
    const cfgPath = join(home, ".pi", "agent", "aiproxy.json");
    const original = readFileSync(cfgPath, "utf8");
    writeFileSync(cfgPath, JSON.stringify({
      baseUrl: "http://127.0.0.1:9999/v1",
      apiKey: "$AIPROXY_TOKEN",
      mcpUpstreamTokenEnv: { workboard: "WORKBOARD_TOKEN" },
    }));
    const beforeGateway = process.env.AIPROXY_TOKEN;
    const beforeWorkboard = process.env.WORKBOARD_TOKEN;
    process.env.AIPROXY_TOKEN = "synthetic-index-gateway";
    process.env.WORKBOARD_TOKEN = "synthetic-index-workboard";
    const realFetch = globalThis.fetch;
    const seen: Array<{ url: string; headers: Record<string, string> }> = [];
    globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
      seen.push({ url: String(url), headers: Object.fromEntries(new Headers(init?.headers).entries()) });
      return new Response(JSON.stringify({ data: [] }), { status: 200, headers: { "content-type": "application/json" } });
    }) as typeof fetch;
    const log = vi.spyOn(console, "log").mockImplementation(() => {});
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      const { default: factory } = await import("../index.ts");
      const pi = { registerTool: vi.fn(), registerProvider: vi.fn(), registerCommand: vi.fn(), on: vi.fn() };
      await factory(pi as never);
      expect(process.env.WORKBOARD_TOKEN).toBeUndefined();
      expect(JSON.stringify(seen)).not.toContain("synthetic-index-workboard");
      expect(JSON.stringify(seen)).toContain("Bearer synthetic-index-gateway");
      const child = spawnSync(process.execPath, ["-e", "process.stdout.write(process.env.WORKBOARD_TOKEN ?? '')"], { env: process.env, encoding: "utf8" });
      expect(child.stdout).toBe("");
      const logged = [...log.mock.calls, ...warn.mock.calls].flat().map(String).join("\n");
      expect(logged).not.toContain("synthetic-index-workboard");
    } finally {
      log.mockRestore(); warn.mockRestore();
      globalThis.fetch = realFetch;
      writeFileSync(cfgPath, original);
      if (beforeGateway === undefined) delete process.env.AIPROXY_TOKEN; else process.env.AIPROXY_TOKEN = beforeGateway;
      if (beforeWorkboard === undefined) delete process.env.WORKBOARD_TOKEN; else process.env.WORKBOARD_TOKEN = beforeWorkboard;
    }
  });

  it("does not touch the env when no config exists", async () => {
    h.home = join(home, "does-not-exist");
    try {
      vi.resetModules();
      const { default: factory } = await import("../index.ts");
      const pi = { registerTool: vi.fn(), registerProvider: vi.fn(), on: vi.fn() };
      delete process.env.AIPROXY_TOKEN;
      await factory(pi as never);
      expect(process.env.AIPROXY_TOKEN).toBeUndefined();
      expect(pi.registerProvider).toHaveBeenCalledTimes(1);
    } finally {
      h.home = home;
      vi.resetModules();
    }
  });
});
