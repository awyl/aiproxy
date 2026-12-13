import { expect, it, vi } from "vitest";
import { registerProxyProvider } from "../provider.ts";

it("registers startup capabilities with only one request to the gateway", async () => {
  const base = "http://proxy.test/v1";
  const fetchImpl = vi.fn().mockResolvedValue({
    ok: true,
    json: async () => ({
      data: [{
        id: "openai-codex/example", surface: "responses",
        metadata: { contextWindow: 272_000, maxTokens: 128_000, reasoning: true,
          thinkingLevelMap: { xhigh: "xhigh", max: "max" } },
      }],
    }),
  });
  const pi = { registerProvider: vi.fn(), on: vi.fn() };
  await registerProxyProvider(pi as never, { base, apiKey: "fixture" }, { fetchImpl });
  expect(fetchImpl.mock.calls.map(([url]) => url)).toEqual([base + "/models"]);
  expect(pi.registerProvider.mock.calls[0][1].models[0]).toMatchObject({
    api: "openai-responses", contextWindow: 272_000, maxTokens: 128_000,
    reasoning: true, thinkingLevelMap: { xhigh: "xhigh", max: "max" },
  });
});
