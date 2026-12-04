import { homedir } from "node:os";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { localProcessEnv, type VerifiedInstall } from "./skill-install.ts";

export async function connectSkillMcp(install: VerifiedInstall, signal: AbortSignal) {
  if (!install.mcp) return;
  signal.throwIfAborted();
  const { command, args, cwd } = install.mcp;
  const client = new Client({ name: "pi-aiproxy-local", version: "1" });
  const disconnected = new AbortController();
  client.onclose = () => disconnected.abort(new Error("Local MCP process disconnected"));
  const transport = new StdioClientTransport({
    command, args, cwd, env: localProcessEnv(homedir()),
    stderr: "pipe", maxBufferSize: 2 * 1024 * 1024,
  });
  let stderr = "";
  transport.stderr?.on("data", chunk => { stderr = (stderr + chunk).slice(-2048); });
  try {
    await client.connect(transport, { signal });
    const { tools, nextCursor } = await client.listTools(undefined, { signal });
    if (!tools.length || tools.length > 512 || nextCursor) throw new Error("Expected one page of 1–512 local MCP tools");
    disconnected.signal.throwIfAborted();
    return { tools, client, disconnected: disconnected.signal };
  } catch (error) {
    await client.close();
    throw new Error(`${error instanceof Error ? error.message : String(error)}${stderr ? ": " + JSON.stringify(stderr.trim()) : ""}`);
  }
}
