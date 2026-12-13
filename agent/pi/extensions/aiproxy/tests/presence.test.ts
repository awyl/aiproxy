import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { expect, it, vi } from "vitest";
import { registerPresence, resolveProject as project } from "../presence.ts";

it("uses the first init title before origin, and never guesses from the folder", async () => {
  const cwd = mkdtempSync(join(tmpdir(), "aiproxy-project-"));
  const git = (...args: string[]) => execFileSync("git", args, { cwd, stdio: "ignore" });
  try {
    expect(await project(cwd)).toBeUndefined();
    git("init", "-q");
    git("remote", "add", "origin", "git@example.com:owner/from-origin.git");
    expect(await project(cwd)).toBe("from-origin");
    git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "--allow-empty", "-qm", "init from-first-commit");
    expect(await project(cwd)).toBe("from-first-commit");
    git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "--allow-empty", "-qm", "init not-the-root");
    git("clone", "-q", "--depth=1", pathToFileURL(cwd).href, "shallow");
    const shallow = join(cwd, "shallow");
    execFileSync("git", ["remote", "set-url", "origin", "https://example.com/team/from-shallow-origin.git"], { cwd: shallow });
    expect(await project(shallow)).toBe("from-shallow-origin");
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
});

it("finishes an in-flight heartbeat before deleting its own presence on shutdown", async () => {
  const { promise, resolve } = Promise.withResolvers<Response>();
  const fetchMock = vi.fn<typeof fetch>()
    .mockReturnValueOnce(promise)
    .mockResolvedValue(new Response(null, { status: 204 }));
  vi.stubGlobal("fetch", fetchMock);
  const pi = { on: vi.fn(), getSessionName: () => "Example" };
  registerPresence(pi as never, { base: "http://proxy.test/v1", token: "key" });
  const handler = (name: string) => pi.on.mock.calls.find(([event]) => event === name)![1];
  try {
    handler("session_start")({}, { cwd: tmpdir() });
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    const id = JSON.parse(fetchMock.mock.calls[0][1]!.body as string).id;
    const stopping = handler("session_shutdown")();
    expect(fetchMock).toHaveBeenCalledTimes(1);
    resolve(new Response(null, { status: 204 }));
    await stopping;
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(fetchMock).toHaveBeenLastCalledWith(`http://proxy.test/v1/presence/${id}`, expect.objectContaining({
      method: "DELETE",
      headers: { Authorization: "Bearer key" },
      signal: expect.any(AbortSignal),
    }));
  } finally {
    resolve(new Response(null, { status: 204 }));
    await handler("session_shutdown")();
    vi.unstubAllGlobals();
  }
});
