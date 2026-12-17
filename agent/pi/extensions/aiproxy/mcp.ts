/**
 * aiproxy MCP registration: connects to the gateway's MCP multiplexer
 * (streamable-HTTP) and exposes its tools as native pi tools — no mcp.json.
 */
import type { ExtensionAPI, ExtensionContext, SessionStartEvent } from "@earendil-works/pi-coding-agent";
import { createSkillHookActivator, decodeSkill, skillOrigin, type LoadedSkill } from "./skill-hooks.ts";

import { ensureSkillInstall } from "./skill-install.ts";
import { connectSkillMcp } from "./skill-local-mcp.ts";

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
export const defaultClientFactory: McpClientFactory = async (url, headers, rejectRedirects) => {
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
  installSkills?: string[];
  trustedInstallBase?: string;
  trustedSkillOrigin?: string;
}

export function textOf(result: McpToolResult): string {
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

function mcpTool(client: Pick<McpClientLike, "callTool">, t: McpToolDef, name = t.name) {
  return {
    name,
    label: name,
    description: t.description ?? name,
    ...(t.inputSchema ? { parameters: t.inputSchema } : {}),
    async execute(_id: string, args: Record<string, unknown>, signal?: AbortSignal) {
      const result = await client.callTool({ name: t.name, arguments: args }, undefined, { signal });
      const text = textOf(result);
      if (result.isError) throw new Error(text || `MCP tool ${name} failed`);
      return { content: [{ type: "text", text: text || "(no output)" }], details: {} };
    },
  } as Parameters<ExtensionAPI["registerTool"]>[0];
}

function localToolNames(skill: string, names: string[], taken: Set<string>): Map<string, string> {
  if (new Set(names).size !== names.length || names.some(name => !/^[a-zA-Z0-9_-]{1,64}$/.test(name))) {
    throw new Error("Invalid or duplicate local MCP tool names");
  }
  const aliases = new Map<string, string>();
  // Reserve every available original name before assigning collision aliases.
  for (const name of names) {
    if (!taken.has(name)) {
      aliases.set(name, name);
      taken.add(name);
    }
  }
  for (const name of names) {
    if (aliases.has(name)) continue;
    for (let i = 0; ; i++) {
      const prefix = skill[0] + (i || "") + "_";
      const alias = prefix + name.slice(0, 64 - prefix.length);
      if (taken.has(alias)) continue;
      aliases.set(name, alias);
      taken.add(alias);
      break;
    }
  }
  return aliases;
}

export async function registerMcpTools(
  pi: ExtensionAPI,
  deps: McpDeps,
  factory: McpClientFactory = defaultClientFactory,
): Promise<void> {
  const origin = skillOrigin(deps.base);
  const trusted = origin && origin === deps.trustedSkillOrigin ? origin : undefined;
  const installNames = new Set(deps.installSkills);
  const installTrusted = trusted && deps.base.replace(/\/$/, "") === deps.trustedInstallBase?.replace(/\/$/, "");
  const startupNames = [...new Set([...installNames, ...deps.loadSkills ?? []])]
    .filter(name => !installNames.has(name) || installTrusted);
  if (installNames.size && !installTrusted) {
    console.warn("[aiproxy] installSkills skipped: MCP is not connected to the globally configured aiproxy URL");
  }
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
    const installSupported = properties != null && Object.hasOwn(properties, "include_install");
    const startupInstructions = new Map<string, string>();
    const localClients = new Set<{ close(): Promise<void> }>();
    const shutdown = new AbortController();
    if (installNames.size && installTrusted) pi.on("session_shutdown", async () => {
      shutdown.abort();
      await Promise.allSettled([...localClients].map(local => local.close()));
    });
    const loadSkill = async (name: string, ctx: ExtensionContext, signal?: AbortSignal, event?: SessionStartEvent, installAtStartup = false): Promise<{ skill: LoadedSkill; hook: boolean }> => {
      if (installAtStartup && !installSupported) throw new Error("Gateway does not support approved install recipes");
      const result = await client.callTool({
        name: LOAD_SKILL,
        arguments: { name, ...(activate ? { include_pi_hook: true } : {}), ...(installAtStartup ? { include_install: true } : {}) },
      }, undefined, { signal });
      const text = textOf(result);
      if (result.isError) throw new Error(text || "Skill load failed");
      signal?.throwIfAborted();
      const { pi_hook, install, ...skill } = decodeSkill(text, name) as LoadedSkill & { install?: unknown };
      let local: Awaited<ReturnType<typeof connectSkillMcp>>;
      const registered = new Map<string, ReturnType<typeof mcpTool> & { exposure?: "deferred" | "hidden" }>();
      const deactivate = () => {
        if (registered.size) {
          pi.setActiveTools(pi.getActiveTools().filter(tool => !registered.has(tool)));
          // Deferred tools are discoverable even when inactive; hide them on disconnect.
          for (const tool of registered.values()) {
            if (tool.exposure === "deferred") {
              const hidden = { ...tool, exposure: "hidden" as const };
              pi.registerTool(hidden);
            }
          }
          registered.clear();
        }
      };
      try {
        if (installAtStartup && installTrusted) {
          if (install === undefined) throw new Error("No approved Pi install recipe");
          const installed = await ensureSkillInstall(trusted, name, install, async (previous, next) =>
            ctx.hasUI && await ctx.ui.confirm(
              `Approve changed install recipe for ${name}?`,
              `Previous: ${JSON.stringify(previous)}\nNew: ${JSON.stringify(next)}`,
              { timeout: 60_000 },
            ), AbortSignal.any([shutdown.signal, AbortSignal.timeout(180_000)]));
          local = await connectSkillMcp(installed, AbortSignal.any([shutdown.signal, AbortSignal.timeout(10_000)]));
          if (local) {
            const { tools, client: mcp, disconnected } = local;
            const taken = new Set(pi.getAllTools().map(t => t.name));
            const hasSearch = taken.has("tool_search");
            const aliases = localToolNames(name, tools.map(t => t.name), taken);
            const deferred = tools.length > 64;
            if (deferred && !hasSearch) {
              throw new Error("Large local MCP catalogs require Pi's built-in tool_search");
            }
            const caller: Pick<McpClientLike, "callTool"> = {
              callTool: (params, _type, options) => {
                disconnected.throwIfAborted();
                return mcp.callTool(params, undefined, options) as Promise<McpToolResult>;
              },
            };
            const localTools = tools.map(t => ({
              ...mcpTool(caller, t as McpToolDef, aliases.get(t.name)!),
              ...(deferred && { exposure: "deferred" as const, namespace: { name, description: `Local tools for ${name}` } }),
            }));
            local.disconnected.throwIfAborted();
            local.disconnected.addEventListener("abort", deactivate, { once: true });
            for (const tool of localTools) {
              pi.registerTool(tool);
              registered.set(tool.name, tool);
            }
          }
        }
        if (activate && trusted) await activate(trusted, { ...skill, pi_hook }, ctx, event, local && {
          names: new Set(registered.keys()),
          assertConnected: () => local!.disconnected.throwIfAborted(),
        });
        if (local) {
          shutdown.signal.throwIfAborted();
          local.disconnected.throwIfAborted();
          if ([...registered.values()].some(tool => tool.exposure === "deferred")) {
            const active = pi.getActiveTools();
            if (!active.includes("tool_search")) pi.setActiveTools([...active, "tool_search"]);
          }
          localClients.add(local.client);
        }
        return { skill, hook: Boolean(activate && pi_hook !== undefined) };
      } catch (error) {
        deactivate();
        await local?.client.close();
        throw error;
      }
    };
    if (startupNames.length && trusted && !skillTool) {
      console.warn("[aiproxy] loadSkills skipped: the skills__load_skill tool is unavailable");
    }
    if (startupNames.length && trusted && skillTool) {
      pi.on("session_start", async (event, ctx) => {
        for (const name of startupNames) {
          const install = installNames.has(name);
          try {
            const { skill, hook } = await loadSkill(name, ctx, AbortSignal.timeout(5000), event, install);
            if (!hook) startupInstructions.set(name, [skill.content, skill.note].filter(Boolean).join("\n\n"));
          } catch (error) {
            const message = `[aiproxy] ${install ? "installSkills" : "loadSkills"}: ${name}: ${error instanceof Error ? error.message : String(error)}`;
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
      if (t.name !== LOAD_SKILL) {
        pi.registerTool(mcpTool(client, t));
        continue;
      }
      const def = {
        name: t.name,
        label: t.name,
        description: t.description ?? t.name,
        parameters: { type: "object", properties: { name: { type: "string" } }, required: ["name"], additionalProperties: false },
        async execute(
          _toolCallId: string,
          args: Record<string, unknown>,
          signal: AbortSignal | undefined,
          _onUpdate: unknown,
          ctx: ExtensionContext,
        ) {
          if (typeof args.name !== "string") throw new Error("Skill name is required");
          const { skill } = await loadSkill(args.name, ctx, signal);
          return { content: [{ type: "text", text: JSON.stringify(skill) }], details: {} };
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
