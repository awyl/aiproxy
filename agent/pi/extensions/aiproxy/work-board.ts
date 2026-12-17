import { createHash, randomUUID } from "node:crypto";
import { basename, join, resolve } from "node:path";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import { defaultClientFactory, textOf, type McpClientFactory } from "./mcp.ts";
import { resolveProject } from "./presence.ts";

type SessionOptions = NonNullable<Parameters<ExtensionCommandContext["newSession"]>[0]>;
type Replacement = Parameters<NonNullable<SessionOptions["withSession"]>>[0];
type Card = { id: number; project: string; title: string; thread: unknown[] };
type SessionLink = { card: string; previous: string | null; id: number };
const clean = (text: string) => text.replace(/[\x00-\x1f\x7f-\x9f]/g, " ");

export function registerWorkBoard(
  pi: ExtensionAPI, cfg: { base: string; token?: string; workBoardToken?: string | null }, connect: McpClientFactory = defaultClientFactory,
) {
  pi.registerCommand("work", {
    description: "Work Board: accept a card, /work done <result>, /work blocked <question>, or /work back",
    async handler(args, ctx) {
      try {
        await ctx.waitForIdle();
        const project = await resolveProject(ctx.cwd);
        if (!project) throw new Error("No Git project name. Use an init <project> first commit or a Git origin.");
        const base = cfg.base.replace(/\/v1\/?$/, "").replace(/\/$/, "");
        const sessionDir = resolve(ctx.sessionManager.getSessionDir());
        const sessionPath = ctx.sessionManager.getSessionFile();
        const key = createHash("sha256").update(JSON.stringify([base, ctx.cwd, project])).digest("hex").slice(0, 20);
        const linksDir = join(sessionDir, "aiproxy-work", key);
        const workerFile = join(linksDir, "worker");
        mkdirSync(linksDir, { recursive: true, mode: 0o700 });
        try {
          writeFileSync(workerFile, "pi-" + randomUUID(), { flag: "wx", mode: 0o600 });
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
        }
        const worker = readFileSync(workerFile, "utf8");
        const linkPath = (id: number) => join(linksDir, String(id) + ".json");
        const readLink = (path: string): SessionLink | undefined => {
          if (!existsSync(path)) return undefined;
          const link: SessionLink = JSON.parse(readFileSync(path, "utf8"));
          if (!Number.isSafeInteger(link.id) || link.id < 1 || !link.card || !existsSync(link.card))
            throw new Error("Saved card session is missing. Restore it before continuing.");
          return link;
        };
        const sessionLink = sessionPath ? join(linksDir, "session-" + basename(sessionPath) + ".json") : undefined;
        const current = sessionLink && existsSync(sessionLink) ? readLink(sessionLink) : undefined;
        const action = args.trim();
        if (action === "back") {
          if (!current) throw new Error("This is not a Work Board session.");
          const result = current.previous ? await ctx.switchSession(current.previous) : await ctx.newSession();
          if (result.cancelled) throw new Error("Session switch was cancelled.");
          return;
        }
        if (cfg.workBoardToken === null) throw new Error("Dedicated Work Board key is configured but unavailable.");
        const boardToken = cfg.workBoardToken === undefined ? cfg.token : cfg.workBoardToken;
        const client = await connect(base + "/mcp/work-board", boardToken ? { Authorization: "Bearer " + boardToken } : {}, true);
        let card: Card | null = null;
        let previousCard: SessionLink | undefined;
        const call = async (name: string, values: Record<string, unknown> = {}) => {
          const result = await client.callTool({ name, arguments: { project, worker, ...values } }, undefined, {
            signal: AbortSignal.timeout(8000),
          });
          const text = textOf(result);
          if (result.isError) throw new Error(clean(text));
          return JSON.parse(text);
        };
        try {
          const report = /^(done|blocked)\s+([\s\S]+)$/.exec(action);
          if (report) {
            if (!current) throw new Error("Open a card session first.");
            await call("report_work", { id: current.id, outcome: report[1], text: report[2] });
            ctx.ui.notify("Posted to Work Board. Use /work back to return to your chat.", "info");
            return;
          }
          if (action) throw new Error("Use /work, /work done <result>, /work blocked <question>, or /work back.");
          if (current) throw new Error("Use /work back before opening another card.");
          const ready: Card[] = await call("list_ready_work");
          if (!ready.length) { ctx.ui.notify("No ready cards for " + project, "info"); return; }
          const options = new Map(ready.map(c => [`#${c.id} ${clean(c.title).slice(0, 140)}`, c]));
          const selected = await ctx.ui.select("Work Board · " + project, [...options.keys()]);
          const chosen = selected ? options.get(selected) : undefined;
          if (!chosen) return;
          if (!Number.isSafeInteger(chosen.id) || chosen.id < 1) throw new Error("Invalid card ID.");
          previousCard = readLink(linkPath(chosen.id));
          card = await call("claim_work", { id: chosen.id });
          if (!card) throw new Error("Card is no longer available or this worker already has an active card.");
        } finally { await client.close().catch(() => {}); }

        const claimed = card;
        const previous = sessionPath && existsSync(sessionPath) ? sessionPath : null;
        const withSession = async (next: Replacement) => {
          const path = next.sessionManager.getSessionFile();
          if (!path) throw new Error("Work Board requires a saved Pi session.");
          const link = JSON.stringify({ card: path, previous, id: claimed.id });
          for (const dest of [linkPath(claimed.id), join(linksDir, "session-" + basename(path) + ".json")]) {
            const temp = dest + "." + process.pid + ".tmp";
            writeFileSync(temp, link, { mode: 0o600 });
            renameSync(temp, dest);
          }
          await next.sendUserMessage("Work on the approved card below in this checkout. Do not push or deploy. Report the result or question to the operator so they can post it with /work done or /work blocked. Card data:\n" +
            JSON.stringify({ id: claimed.id, title: claimed.title, thread: claimed.thread }));
        };
        const switched = previousCard
          ? await ctx.switchSession(previousCard.card, { withSession })
          : await ctx.newSession({ withSession });
        if (switched.cancelled) throw new Error("Session switch was cancelled. Recover the claim from the board.");
      } catch (error) {
        // The command context can be stale after a successful session replacement.
        const message = "Work Board: " + clean(error instanceof Error ? error.message : String(error));
        try { ctx.ui.notify(message, "error"); } catch { console.warn(message); }
      }
    },
  });
}
