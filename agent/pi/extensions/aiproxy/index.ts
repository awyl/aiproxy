/**
 * aiproxy extension for pi.
 *
 * Glues the two halves of the gateway integration together:
 *  - provider.ts — model provider (one entry, models discovered from the proxy)
 *  - mcp.ts      — native pi tools backed by the proxy's MCP multiplexer
 *
 * Configuration lives in pi's own per-machine config file
 * (`~/.pi/agent/aiproxy.json` or project `.pi/aiproxy.json`), not in the
 * proxy's yaml — the proxy and pi can run on different machines.
 */
import { readFileSync, existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerProxyProvider } from "./provider.ts";
import { registerMcpTools, trustedMcpEndpointFromBase } from "./mcp.ts";
import { skillOrigin, validSkillName } from "./skill-hooks.ts";
import { registerPresence } from "./presence.ts";
import { registerUsage } from "./usage.ts";

type RawConfig = {
  baseUrl?: string;
  apiKey?: string;
  mcpServers?: string | string[];
  mcpUpstreamTokenEnv?: unknown;
  loadSkills?: string;
  installSkills?: string;
};

function readConfigFile(path: string): RawConfig | undefined {
  try {
    if (!existsSync(path)) return undefined;
    const raw = readFileSync(path, "utf8")
      .replace(/\/\*[\s\S]*?\*\//g, "")
      .replace(/(^|[^:])\/\/.*$/gm, "$1");
    return JSON.parse(raw) as RawConfig;
  } catch {
    return undefined;
  }
}

/**
 * Global ~/.pi/agent/aiproxy.json is the default; project .pi/aiproxy.json
 * overrides individual fields (per-field merge, like pi's mcp.json).
 */
function skillNames(value: unknown): string[] {
  return typeof value === "string"
    ? [...new Set(value.split(",").map(name => name.trim()).filter(validSkillName))]
    : [];
}

export function loadConfig(cwd = process.cwd()): {
  base: string;
  apiKey: string;
  token?: string;
  mcpServers?: string | string[];
  globalMcpServers?: string | string[];
  mcpUpstreamTokens: Record<string, string>;
  trustedMcpEndpoint?: string;
  loadSkills: string[];
  installSkills: string[];
  trustedInstallBase?: string;
  trustedSkillOrigin?: string;
} {
  const global = readConfigFile(join(homedir(), ".pi/agent/aiproxy.json")) ?? {};
  const project = readConfigFile(join(cwd, ".pi/aiproxy.json")) ?? {};
  const merged = { ...global, ...project };

  const privateEnvNames = new Set<string>();
  const privateValues = new Set<string>();
  const mcpUpstreamTokens: Record<string, string> = {};
  const globalApiKey = global.apiKey?.trim() || "";
  const globalApiKeyEnv = globalApiKey.startsWith("$") ? globalApiKey.slice(1) : undefined;
  const globalToken = globalApiKeyEnv !== undefined
    ? process.env[globalApiKeyEnv]?.trim() || undefined
    : globalApiKey || undefined;
  const rawTokenEnv = global.mcpUpstreamTokenEnv;
  if (rawTokenEnv && typeof rawTokenEnv === "object" && !Array.isArray(rawTokenEnv)) {
    const entries = Object.entries(rawTokenEnv as Record<string, unknown>);
    const aliasCounts = new Map<string, number>();
    const parsed: Array<{ alias: string; envName: string }> = [];
    for (const [rawAlias, rawEnv] of entries) {
      const alias = rawAlias.trim().toLowerCase();
      const envName = typeof rawEnv === "string" ? rawEnv.trim() : "";
      if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(envName)) continue;
      if (envName === "AIPROXY_TOKEN" || envName === globalApiKeyEnv) continue;
      privateEnvNames.add(envName);
      if (!/^[a-z0-9][a-z0-9-]*$/.test(alias)) continue;
      aliasCounts.set(alias, (aliasCounts.get(alias) ?? 0) + 1);
      parsed.push({ alias, envName });
    }
    const values = new Map<string, string>();
    for (const envName of privateEnvNames) {
      const value = process.env[envName]?.trim();
      if (value) {
        values.set(envName, value);
        if (value !== globalToken) privateValues.add(value);
      }
      delete process.env[envName];
    }
    for (const { alias, envName } of parsed) {
      if ((aliasCounts.get(alias) ?? 0) > 1) continue;
      const value = values.get(envName);
      if (value && value !== globalToken) mcpUpstreamTokens[alias] = value;
    }
  }

  const base = merged.baseUrl?.trim() || "http://127.0.0.1:8080/v1";
  const rawApiKey = merged.apiKey?.trim() || "";
  const resolvedToken = rawApiKey.startsWith("$")
    ? process.env[rawApiKey.slice(1)]?.trim()
    : rawApiKey || undefined;
  const privateApiKey = (rawApiKey.startsWith("$") && privateEnvNames.has(rawApiKey.slice(1)))
    || (resolvedToken !== undefined && privateValues.has(resolvedToken));
  const apiKey = privateApiKey ? "" : rawApiKey;
  const token = privateApiKey ? undefined : resolvedToken;
  const globalBase = global.baseUrl?.trim();
  return {
    base, apiKey, token, mcpServers: merged.mcpServers,
    globalMcpServers: global.mcpServers,
    mcpUpstreamTokens,
    trustedMcpEndpoint: trustedMcpEndpointFromBase(globalBase),
    loadSkills: skillNames(global.loadSkills), installSkills: skillNames(global.installSkills),
    trustedSkillOrigin: skillOrigin(globalBase), trustedInstallBase: globalBase,
  };
}

export default async function (pi: ExtensionAPI) {
  const cfg = loadConfig();

  // Expose token as env so MCP and other tools can use it without repeating
  if (cfg.token) {
    process.env.AIPROXY_TOKEN = cfg.token;
  }

  const targetOf = await registerProxyProvider(pi, cfg);
  await registerMcpTools(pi, cfg);
  registerUsage(pi, cfg, targetOf);
  registerPresence(pi, cfg);
}
