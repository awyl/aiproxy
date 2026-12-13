import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

function git(cwd: string, ...args: string[]): Promise<string> {
  return new Promise(resolve => {
    execFile("git", args, { cwd, timeout: 2000 }, (error, stdout) => resolve(error ? "" : stdout.trim()));
  });
}

const valid = (name: string | undefined): name is string => !!name && /^[a-z0-9][a-z0-9._-]{0,99}$/i.test(name);

export async function resolveProject(cwd: string): Promise<string | undefined> {
  const shallow = await git(cwd, "rev-parse", "--is-shallow-repository");
  if (shallow === "false") {
    const root = await git(cwd, "rev-list", "--max-parents=0", "HEAD");
    if (/^[a-f0-9]+$/.test(root)) {
      const name = /^init (\S+)$/.exec(await git(cwd, "show", "-s", "--format=%s", root))?.[1];
      if (valid(name)) return name;
    }
  }
  const origin = await git(cwd, "remote", "get-url", "origin");
  let path = origin;
  if (origin.includes("://")) {
    try { path = new URL(origin).pathname; } catch { return undefined; }
  } else {
    path = origin.replace(/^[^/]+:/, "");
  }
  const name = path.replace(/\/+$/, "").split("/").at(-1)?.replace(/\.git$/, "");
  return valid(name) ? name : undefined;
}

export function registerPresence(pi: ExtensionAPI, cfg: { base: string; token?: string }): void {
  const url = cfg.base.replace(/\/+$/, "") + "/presence";
  const headers: Record<string, string> = cfg.token ? { Authorization: "Bearer " + cfg.token } : {};
  let active: { id: string; timer?: ReturnType<typeof setInterval>; pending?: Promise<void>; sent?: boolean } | undefined;
  const stop = async () => {
    const session = active;
    active = undefined;
    if (!session) return;
    clearInterval(session.timer);
    if (!session.sent) return;

    // Wait for the last POST, so it cannot normally recreate the deleted row.
    await session.pending;
    try {
      await fetch(`${url}/${session.id}`, {
        method: "DELETE", redirect: "error", headers, signal: AbortSignal.timeout(1000),
      });
    } catch {
      // Unreachable gateways and ungraceful exits still rely on expiry.
    }
  };
  pi.on("session_start", async (_event, ctx) => {
    const previous = stop();
    const session: NonNullable<typeof active> = { id: randomUUID() };
    active = session;
    void resolveProject(ctx.cwd).then(project => {
      if (active !== session) return;
      const beat = () => {
        if (active !== session || session.pending) return;
        const label = Array.from((pi.getSessionName() || "Pi").replace(/[\x00-\x1f\x7f-\x9f]/g, " ")).slice(0, 100).join("").trim() || "Pi";
        session.sent = true;
        session.pending = fetch(url, {
          method: "POST",
          redirect: "error",
          headers: { "Content-Type": "application/json", ...headers },
          body: JSON.stringify({ id: session.id, project, label }),
          signal: AbortSignal.timeout(3000),
        }).then(() => {}, () => {}).finally(() => { session.pending = undefined; });
      };
      beat();
      session.timer = setInterval(beat, 20_000);
      session.timer.unref?.();
    }).catch(() => {});
    await previous;
  });
  pi.on("session_shutdown", stop);
}
