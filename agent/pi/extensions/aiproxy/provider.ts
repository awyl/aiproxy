/**
 * aiproxy provider registration: one provider entry fronting the gateway,
 * model IDs and capabilities come from the gateway.
 */
import type { Model, Context, SimpleStreamOptions } from "@earendil-works/pi-ai";
import { getApiProvider } from "@earendil-works/pi-ai/compat";
import { cleanStream } from "./thinking.ts";
import { parseProxyModels, registerModelRefresh } from "./model-refresh.ts";

export interface ProxyModel {
  id: string;
  target?: string;
  display_name?: string | null;
  surface?: string;
  metadata?: Record<string, unknown>;
}

/**
 * Models that need thinking-stream cleanup (M3 on openai-completions).
 */
const THINK_CLEAN_MODELS = new Set(["minimax/MiniMax-M3"]);

/**
 * MIRRORS pi's provider attribution — dist/core/provider-attribution.js in
 * @earendil-works/pi-coding-agent. pi only fires these for provider ids
 * "opencode"/"opencode-go"/"openrouter"/"nvidia" (or their hosts); models
 * registered by this extension get provider="aiproxy" hardcoded by pi's
 * applyExtension(), so pi's attribution never fires for us and we replicate
 * it here via the before_provider_headers hook.
 *
 * !!! MAINTENANCE: re-check provider-attribution.js whenever pi is upgraded —
 * header names, gates, or new providers must be mirrored here. !!!
 *
 * Known deviations from pi:
 * - openrouter/nvidia attribution is telemetry-gated in pi
 *   (isInstallTelemetryEnabled); we mirror the gate conservatively and do NOT
 *   send those headers for now — revisit if telemetry opt-in is ever wired up.
 */
export function attributionHeaders(
  kind: string,
  sessionId: string | undefined,
): Record<string, string> | undefined {
  // getSessionHeaders: session affinity for opencode backends (prompt cache)
  if (kind === "opencode-go") {
    if (!sessionId) return undefined;
    return { "x-opencode-session": sessionId, "x-opencode-client": "pi" };
  }
  // getDefaultAttributionHeaders (openrouter/nvidia) — telemetry-gated in pi;
  // gated off here too (see deviation note above).
  return undefined;
}

/** Map proxy surface name → pi api id. The proxy's surface is authoritative. */
export const SURFACE_API: Record<string, string> = {
  chat: "openai-completions",
  messages: "anthropic-messages",
  responses: "openai-responses",
};

/**
 * pi-ai api ids that must never be used against the proxy. The proxy fronts a
 * plain OpenAI Responses endpoint, so provider-specific drivers — which inject
 * their own OAuth and codex headers and target chatgpt.com directly — are
 * remapped to the generic wire (pi.dev's openai-codex catalog says
 * `openai-codex-responses`; going through aiproxy means `openai-responses`).
 */
const API_ALIASES: Record<string, string> = {
  "openai-codex-responses": "openai-responses",
};

/**
 * pi-ai's anthropic client appends `/v1/messages` to the base URL (the Anthropic
 * SDK convention), while aiproxy mounts the messages route at `/v1/messages`.
 * The provider baseUrl ends in `/v1`, so messages-wire models need the root.
 */
function wireBaseUrl(api: string, base: string): string | undefined {
  return api === "anthropic-messages" ? base.replace(/\/v1\/?$/, "") : undefined;
}

/**
 * Strip subscription suffix from provider ID for catalog lookup.
 * "opencode-go=alice" → "opencode-go", "opencode-go" → "opencode-go"
 */
function stripSubSuffix(id: string): string {
  const eq = id.indexOf('=');
  return eq >= 0 ? id.slice(0, eq) : id;
}

/** Build a model entry from catalog metadata. */
export function fromCatalog(
  id: string,
  meta: Record<string, unknown>,
  surface?: string,
  base = "http://127.0.0.1:8080/v1",
) {
  const api =
    SURFACE_API[surface ?? ""] ??
    API_ALIASES[meta.api as string] ??
    (meta.api as string) ??
    "openai-completions";
  const msgBase = wireBaseUrl(api, base);
  return {
    id,
    name: (meta.name as string) ?? id,
    api,
    ...(msgBase ? { baseUrl: msgBase } : {}),
    reasoning: (meta.reasoning as boolean) ?? false,
    thinkingLevelMap: (meta.thinkingLevelMap as Record<string, string | null>) ?? undefined,
    input: (meta.input as ("text" | "image")[]) ?? ["text"],
    cost: (meta.cost as { input: number; output: number; cacheRead: number; cacheWrite: number }) ?? { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    contextWindow: (meta.contextWindow as number) ?? 128_000,
    maxTokens: (meta.maxTokens as number) ?? 16_384,
    headers: (meta.headers as Record<string, string>) ?? undefined,
    compat: meta.compat as any,
  };
}

export interface ProxyProviderConfig {
  base: string;
  apiKey: string;
  token?: string;
}

export interface ProxyProviderOptions {
  fetchImpl?: typeof fetch;
}



export async function registerProxyProvider(
  pi: import("@earendil-works/pi-coding-agent").ExtensionAPI,
  cfg: ProxyProviderConfig,
  opts: ProxyProviderOptions = {},
): Promise<(id: string) => string> {
  const { base, apiKey, token } = cfg;

  const fetchImpl = opts.fetchImpl ?? fetch;
  async function fetchModels(signal: AbortSignal): Promise<ProxyModel[]> {
    const res = await fetchImpl(`${base}/models`, {
      headers: token ? { Authorization: `Bearer ${token}` } : undefined,
      signal,
      cache: "no-store",
    });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return parseProxyModels(await res.json());
  }

  // Discover models once before startup selection, then refresh while running.
  const models = await fetchModels(AbortSignal.timeout(10_000)).catch((err: unknown) => {
    console.warn(`[aiproxy] could not fetch ${base}/models: ${err instanceof Error ? err.message : String(err)}`);
    return [];
  });

  let targets = new Map(models.map(m => [m.id, m.target ?? m.id]));
  const targetOf = (id: string) => targets.get(id) ?? id;

  function applyModels(nextModels: ProxyModel[]): void {
    pi.registerProvider("aiproxy", {
      name: "aiproxy",
      baseUrl: base,
      apiKey,
      authHeader: true,
      api: "openai-completions",
      streamSimple: (model: Model<any>, context: Context, options?: SimpleStreamOptions) => {
        const driver = getApiProvider("openai-completions");
        if (!driver) throw new Error("openai-completions api provider not registered");
        const baseStream = driver.streamSimple({ ...model, api: "openai-completions" }, context, options);
        // MiniMax M3 emits thinking twice (reasoning fields + inline <think>); clean it
        if (THINK_CLEAN_MODELS.has(targetOf(model.id))) return cleanStream(baseStream);
        return baseStream;
      },
      models: nextModels.map((m) => {
        const meta = m.metadata;
        const model = fromCatalog(m.id, meta ?? {}, m.surface, base);
        if (m.target || !meta) model.name = m.display_name ?? m.id;
        return model;
      }),
    });
    targets = new Map(nextModels.map(m => [m.id, m.target ?? m.id]));
  }

  applyModels(models);
  registerModelRefresh(pi, models, fetchModels, applyModels);

  // Fire pi's attribution for aiproxy models — see attributionHeaders above.
  // The hook runs inside pi's transformHeaders for EVERY provider request;
  // ctx carries the current model + session id, so this covers all wire
  // surfaces (chat / messages / responses), unlike a streamSimple capture.
  pi.on("before_provider_headers", (event, ctx) => {
    const model = ctx.model;
    if (!model || model.provider !== "aiproxy") return;
    const kind = stripSubSuffix(targetOf(model.id).split("/")[0] ?? "");
    const sessionId = ctx.sessionManager?.getSessionId?.();
    const extra = attributionHeaders(kind, sessionId);
    if (!extra) return;
    for (const [k, v] of Object.entries(extra)) {
      if (event.headers[k] == null) event.headers[k] = v; // pi's own value wins
    }
  });

  if (models.length > 0) {
    console.log(`[aiproxy] registered ${models.length} model(s) from ${base}`);
  }
  return targetOf;
}
