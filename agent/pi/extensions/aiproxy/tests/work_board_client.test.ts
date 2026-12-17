import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

const project = vi.hoisted(() => ({ resolveProject: vi.fn() }));
vi.mock("../presence.ts", () => project);

import { registerWorkBoard } from "../work-board.ts";

function clientFor(cards: Record<string, unknown>[]) {
  const calls: { name: string; arguments?: Record<string, unknown> }[] = [];
  const client = {
    calls,
    listTools: async () => ({ tools: [
      { name: "list_ready_work" }, { name: "claim_work" }, { name: "report_work" },
    ] }),
    getInstructions: () => undefined,
    callTool: vi.fn(async ({ name, arguments: args }: { name: string; arguments?: Record<string, unknown> }) => {
      calls.push({ name, arguments: args });
      if (name === "list_ready_work") return { content: [{ type: "text", text: JSON.stringify(cards) }] };
      if (name === "claim_work") return { content: [{ type: "text", text: JSON.stringify(cards[0] ?? null) }] };
      return { content: [{ type: "text", text: JSON.stringify({ ok: true }) }] };
    }),
    close: vi.fn(async () => {}),
  };
  return client;
}

function context(root: string, session: string, select: string) {
  mkdirSync(root, { recursive: true });
  writeFileSync(session, "session");
  return {
    cwd: root,
    waitForIdle: vi.fn(async () => {}),
    sessionManager: { getSessionDir: () => root, getSessionFile: () => session },
    ui: { select: vi.fn(async () => select), notify: vi.fn() },
    newSession: vi.fn(async (options?: { withSession?: (ctx: any) => Promise<void> }) => {
      const next = join(root, "resumed.jsonl");
      writeFileSync(next, "new session");
      await options?.withSession?.({ sessionManager: { getSessionFile: () => next }, sendUserMessage: vi.fn(async () => {}) });
      return { cancelled: false };
    }),
    switchSession: vi.fn(async (_path: string, options?: { withSession?: (ctx: any) => Promise<void> }) => {
      await options?.withSession?.({ sessionManager: { getSessionFile: () => join(root, "reentered.jsonl") }, sendUserMessage: vi.fn(async () => {}) });
      return { cancelled: false };
    }),
  };
}

describe("Work Board Pi client", () => {
  let root = "";
  beforeEach(() => {
    root = mkdtempSync(join(tmpdir(), "aiproxy-work-board-"));
    project.resolveProject.mockResolvedValue("inventory");
  });
  afterEach(() => rmSync(root, { recursive: true, force: true }));

  it("uses one MCP endpoint, stable worker, selected card only, reports, and reuses saved chat", async () => {
    const first = join(root, "first.jsonl");
    const resumed = join(root, "resumed.jsonl");
    const card = { id: 7, project: "inventory", title: "Count monitors", thread: [{ author: "operator", text: "Do it" }] };
    const firstClient = clientFor([card]);
    const secondClient = clientFor([card]);
    const thirdClient = clientFor([card]);
    const clients = [firstClient, secondClient, thirdClient];
    const connect = vi.fn(async () => clients.shift()!);
    const pi = { registerCommand: vi.fn() };
    registerWorkBoard(pi as never, { base: "http://gateway/v1", token: "global-key" }, connect);
    expect(pi.registerCommand).toHaveBeenCalledWith("work", expect.anything());
    const handler = pi.registerCommand.mock.calls[0][1].handler;

    const original = context(root, first, "#7 Count monitors");
    await handler("", original);
    expect(connect).toHaveBeenCalledWith("http://gateway/mcp/work-board", { Authorization: "Bearer global-key" }, true);
    expect(firstClient.calls.map((call: any) => call.name)).toEqual(["list_ready_work", "claim_work"]);
    const worker = (firstClient as any).calls[0].arguments.worker;
    expect(worker).toMatch(/^pi-/);
    expect((firstClient as any).calls.every((call: any) => call.arguments.project === "inventory" && call.arguments.worker === worker)).toBe(true);

    const resumedContext = context(root, resumed, "");
    await handler("done Counted monitors", resumedContext);
    expect((secondClient as any).calls[0]).toMatchObject({ name: "report_work", arguments: { id: 7, outcome: "done", text: "Counted monitors", project: "inventory", worker } });

    const backContext = context(root, resumed, "");
    await handler("back", backContext);
    expect(backContext.switchSession).toHaveBeenCalledWith(first);

    const reentry = context(root, first, "#7 Count monitors");
    await handler("", reentry);
    expect((thirdClient as any).calls.map((call: any) => call.name)).toEqual(["list_ready_work", "claim_work"]);
    expect((thirdClient as any).calls[0].arguments.worker).toBe(worker);
    expect(reentry.switchSession).toHaveBeenCalledWith(resumed, expect.objectContaining({ withSession: expect.any(Function) }));
  });

  it("does not claim when card selection is cancelled", async () => {
    const client = clientFor([{ id: 8, project: "inventory", title: "No claim", thread: [] }]);
    const connect = vi.fn(async () => client);
    const pi = { registerCommand: vi.fn() };
    registerWorkBoard(pi as never, { base: "http://gateway/v1", token: "global-key" }, connect);
    await pi.registerCommand.mock.calls[0][1].handler("", context(root, join(root, "cancelled.jsonl"), ""));
    expect(client.calls.map((call: any) => call.name)).toEqual(["list_ready_work"]);
  });

  it("uses default global token, but configured unusable dedicated token fails without fallback", async () => {
    const connect = vi.fn(async () => clientFor([]));
    const pi = { registerCommand: vi.fn() };
    registerWorkBoard(pi as never, { base: "http://gateway/v1", token: "global-key", workBoardToken: undefined }, connect);
    const handler = pi.registerCommand.mock.calls[0][1].handler;
    await handler("", context(root, join(root, "s.jsonl"), ""));
    expect(connect).toHaveBeenCalledWith("http://gateway/mcp/work-board", { Authorization: "Bearer global-key" }, true);

    const blockedConnect = vi.fn(async () => clientFor([]));
    const blockedPi = { registerCommand: vi.fn() };
    registerWorkBoard(blockedPi as never, { base: "http://gateway/v1", token: "global-key", workBoardToken: null }, blockedConnect);
    await blockedPi.registerCommand.mock.calls[0][1].handler("", context(root, join(root, "blocked.jsonl"), ""));
    expect(blockedConnect).not.toHaveBeenCalled();
  });
});
