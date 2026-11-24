/**
 * aiproxy MCP registration: connects to the gateway's MCP multiplexer
 * (streamable-HTTP) and exposes its tools as native pi tools — no mcp.json.
 */
import type { ExtensionAPI, ExtensionContext, SessionStartEvent } from "@earendil-works/pi-coding-agent";
import { createSkillHookActivator, decodeSkill, skillOrigin, type LoadedSkill } from "./skill-hooks.ts";

const LOAD_SKILL = "skills__load_skill";

export interface McpToolDef {
  name: string;
  description?: string;
  inputSchema?: Record<string, unknown>;
}

interface McpToolResult {
  content?: Array<{ type: string; text?: string }>;
  isError?: boolean;
}

export interface McpClientLike {
  listTools(): Promise<{ tools: McpToolDef[] }>;
  getInstructions(): string | undefined;
  callTool(params: { name: string; arguments?: Record<string, unknown> }, discriminator?: undefined, options?: { signal?: AbortSignal }): Promise<McpToolResult>;
  close(): Promise<void>;
}

export type McpClientFactory = (url: string, headers: Record<string, string>, rejectRedirects?: boolean) => Promise<McpClientLike>;

/** X-MCP-Servers header value: names (and optional per-server tokens) passthrough. */
export function mcpHeader(mcpServers?: string | string[]): string | undefined {
  if (!mcpServers) return undefined;
  const v = Array.isArray(mcpServers) ? mcpServers.join(",") : mcpServers.trim();
  return v.length > 0 ? v : undefined;
}

/** Default factory: MCP SDK streamable-HTTP client. */
const defaultClientFactory: McpClientFactory = async (url, headers, rejectRedirects) => {
  const { Client } = await import("@modelcontextprotocol/sdk/client/index.js");
  const { StreamableHTTPClientTransport } = await import("@modelcontextprotocol/sdk/client/streamableHttp.js");
  const transport = new StreamableHTTPClientTransport(new URL(url), {
    requestInit: { headers, ...(rejectRedirects ? { redirect: "error" } : {}) },
  });
  const client = new Client({ name: "pi-aiproxy", version: "0.4.5" });
  await client.connect(transport);
  return client as unknown as McpClientLike;
};

export interface McpDeps {
  base: string;
  apiKey: string;
  token?: string;
  mcpServers?: string | string[];
  loadSkills?: string[];
  trustedSkillOrigin?: string;
}

function textOf(result: McpToolResult): string {
  const parts = (result.content ?? [])
    .filter((c) => c.type === "text" && typeof c.text === "string")
    .map((c) => c.text as string);
  return parts.join("\n");
}

function addPromptSection(event: { systemPrompt: string; systemPromptOptions?: object }, key: string, content: string) {
  const options = event.systemPromptOptions as { sections?: Record<string, string>; forceSystemPrompt?: string } | undefined;
  if (options?.sections && options.forceSystemPrompt === undefined) {
    options.sections[key] = content;
    return;
  }
  return { systemPrompt: event.systemPrompt + "\n\n" + content };
}

export async function registerMcpTools(
  pi: ExtensionAPI,
  deps: McpDeps,
  factory: McpClientFactory = defaultClientFactory,
): Promise<void> {
  const origin = skillOrigin(deps.base);
  const trusted = origin && origin === deps.trustedSkillOrigin ? origin : undefined;
  const startupNames = deps.loadSkills ?? [];
  const selected = mcpHeader(deps.mcpServers);
  if (startupNames.length && !trusted) {
    console.warn("[aiproxy] loadSkills skipped: MCP is not connected to the explicitly configured global aiproxy origin");
  }
  const header = trusted && startupNames.length && !selected?.split(",").some(part => part.trim() === "skills")
    ? [selected, "skills"].filter(Boolean).join(",")
    : selected;
  if (!header) return;

  const headers: Record<string, string> = {
    "X-MCP-Servers": header,
    ...(deps.token ? { Authorization: `Bearer ${deps.token}` } : {}),
  };
  const url = `${deps.base.replace(/\/v1\/?$/, "")}/mcp`;

  let client: McpClientLike;
  try {
    client = await factory(url, headers, Boolean(trusted));
    const { tools } = await client.listTools();
    const instructions = client.getInstructions();
    if (instructions?.trim()) {
      pi.on("before_agent_start", event => addPromptSection(event, "aiproxy_mcp", instructions));
    }
    const skillTool = tools.find(tool => tool.name === LOAD_SKILL);
    const properties = skillTool?.inputSchema?.properties;
    const hooksSupported = properties != null && Object.hasOwn(properties, "include_pi_hook");
    const activate = hooksSupported && trusted ? createSkillHookActivator(pi) : undefined;
    const startupInstructions = new Map<string, string>();
    const loadSkill = async (name: string, ctx: ExtensionContext, signal?: AbortSignal, event?: SessionStartEvent): Promise<{ skill: LoadedSkill; hook: boolean }> => {
      const result = await client.callTool({
        name: LOAD_SKILL,
        arguments: { name, ...(activate ? { include_pi_hook: true } : {}) },
      }, undefined, { signal });
      const text = textOf(result);
      if (result.isError) throw new Error(text || "Skill load failed");
      signal?.throwIfAborted();
      const { pi_hook, ...skill } = decodeSkill(text, name);
      if (activate && trusted) await activate(trusted, { ...skill, pi_hook }, ctx, event);
      return { skill, hook: Boolean(activate && pi_hook !== undefined) };
    };
    if (startupNames.length && trusted && !skillTool) {
      console.warn("[aiproxy] loadSkills skipped: the skills__load_skill tool is unavailable");
    }
    if (startupNames.length && trusted && skillTool) {
      pi.on("session_start", async (event, ctx) => {
        for (const name of startupNames) {
          try {
            const { skill, hook } = await loadSkill(name, ctx, AbortSignal.timeout(5000), event);
            if (!hook) startupInstructions.set(name, [skill.content, skill.note].filter(Boolean).join("\n\n"));
          } catch (error) {
            const message = `[aiproxy] loadSkills: ${name}: ${error instanceof Error ? error.message : String(error)}`;
            if (ctx.hasUI) ctx.ui.notify(message, "warning");
            else console.warn(message);
          }
        }
      });
      pi.on("before_agent_start", event => startupInstructions.size
        ? addPromptSection(event, "aiproxy_skills", [...startupInstructions.values()].join("\n\n"))
        : undefined);
    }
    for (const t of tools) {
      const isSkill = t.name === LOAD_SKILL;
      const def = {
        name: t.name,
        label: t.name,
        description: t.description ?? t.name,
        ...(isSkill
          ? { parameters: { type: "object", properties: { name: { type: "string" } }, required: ["name"], additionalProperties: false } }
          : t.inputSchema ? { parameters: t.inputSchema } : {}),
        async execute(
          _toolCallId: string,
          args: Record<string, unknown>,
          signal: AbortSignal | undefined,
          _onUpdate: unknown,
          ctx: ExtensionContext,
        ) {
          if (isSkill) {
            if (typeof args.name !== "string") throw new Error("Skill name is required");
            const { skill } = await loadSkill(args.name, ctx, signal);
            return { content: [{ type: "text", text: JSON.stringify(skill) }], details: {} };
          }
          const result = await client.callTool({ name: t.name, arguments: args }, undefined, { signal });
          const text = textOf(result);
          if (result.isError) throw new Error(text || `MCP tool ${t.name} failed`);
          return {
            content: [{ type: "text", text: text || "(no output)" }],
            details: {},
          };
        },
      } as Parameters<typeof pi.registerTool>[0];
      pi.registerTool(def);
    }
    console.log(`[aiproxy] registered ${tools.length} MCP tool(s) via ${header}`);
  } catch (err) {
    console.warn(
      `[aiproxy] MCP unavailable at ${url} (${header}): ${err instanceof Error ? err.message : String(err)}`,
    );
  }
}
