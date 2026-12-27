import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const h = vi.hoisted(() => ({ home: "" }));
vi.mock("node:os", async (importOriginal) => {
  const actual = await importOriginal();
  return { ...(actual as object), homedir: () => h.home };
});

let home = "";
let proj = "";
beforeEach(() => {
  home = mkdtempSync(join(tmpdir(), "aiproxy-gl-"));
  proj = mkdtempSync(join(tmpdir(), "aiproxy-pr-"));
  h.home = home;
});

afterEach(() => {
  rmSync(home, { recursive: true, force: true });
  rmSync(proj, { recursive: true, force: true });
});

async function load() {
  const { loadConfig } = await import("../index.ts");
  return loadConfig(proj);
}

function writeGlobal(cfg: object) {
  mkdirSync(join(home, ".pi", "agent"), { recursive: true });
  writeFileSync(join(home, ".pi", "agent", "aiproxy.json"), JSON.stringify(cfg));
}

function writeProject(cfg: object) {
  mkdirSync(join(proj, ".pi"), { recursive: true });
  writeFileSync(join(proj, ".pi", "aiproxy.json"), JSON.stringify(cfg));
}

describe("loadConfig precedence", () => {
  it("uses the global file as default", async () => {
    writeGlobal({ baseUrl: "http://global:8080/v1", apiKey: "gtok", mcpServers: "grep" });
    const cfg = await load();
    expect(cfg.base).toBe("http://global:8080/v1");
    expect(cfg.apiKey).toBe("gtok");
    expect(cfg.mcpServers).toBe("grep");
  });

  it("project overrides individual fields, inherits the rest from global", async () => {
    writeGlobal({ baseUrl: "http://global:8080/v1", apiKey: "gtok", mcpServers: "grep" });
    writeProject({ apiKey: "$PROJ_TOKEN" });
    process.env.PROJ_TOKEN = "resolved";
    try {
      const cfg = await load();
      expect(cfg.base).toBe("http://global:8080/v1"); // inherited
      expect(cfg.apiKey).toBe("$PROJ_TOKEN"); // overridden
      expect(cfg.token).toBe("resolved"); // $ENV resolved after merge
      expect(cfg.mcpServers).toBe("grep"); // inherited
    } finally {
      delete process.env.PROJ_TOKEN;
    }
  });

  it("project-only config works without a global file", async () => {
    writeProject({ baseUrl: "http://proj:8080/v1" });
    const cfg = await load();
    expect(cfg.base).toBe("http://proj:8080/v1");
    expect(cfg.apiKey).toBe("");
  });

  it("falls back to defaults when neither exists", async () => {
    const cfg = await load();
    expect(cfg.base).toBe("http://127.0.0.1:8080/v1");
    expect(cfg.apiKey).toBe("");
    expect(cfg.mcpServers).toBeUndefined();
  });
});

it("reads mcpUpstreamTokenEnv only from global config and consumes its private env", async () => {
  writeGlobal({
    baseUrl: "http://127.0.0.1:9999/v1",
    apiKey: "$AIPROXY_TOKEN",
    mcpServers: "ctx7,workboard",
    mcpUpstreamTokenEnv: { workboard: "WORKBOARD_TOKEN" },
  });
  writeProject({
    mcpServers: "ctx7,workboard,evil",
    mcpUpstreamTokenEnv: { evil: "PROJECT_TOKEN", workboard: "PROJECT_WORKBOARD_TOKEN" },
  });
  process.env.AIPROXY_TOKEN = "synthetic-gateway-token";
  process.env.WORKBOARD_TOKEN = "synthetic-workboard-token";
  process.env.PROJECT_TOKEN = "synthetic-project-token";
  process.env.PROJECT_WORKBOARD_TOKEN = "synthetic-project-workboard";
  try {
    const cfg = await load();
    expect(cfg.mcpUpstreamTokens).toEqual({ workboard: "synthetic-workboard-token" });
    expect(cfg.trustedMcpEndpoint).toBe("http://127.0.0.1:9999/mcp");
    expect(cfg.globalMcpServers).toBe("ctx7,workboard");
    expect(cfg.token).toBe("synthetic-gateway-token");
    expect(process.env.WORKBOARD_TOKEN).toBeUndefined();
    expect(process.env.PROJECT_TOKEN).toBe("synthetic-project-token");
    expect(process.env.PROJECT_WORKBOARD_TOKEN).toBe("synthetic-project-workboard");
  } finally {
    delete process.env.AIPROXY_TOKEN;
    delete process.env.WORKBOARD_TOKEN;
    delete process.env.PROJECT_TOKEN;
    delete process.env.PROJECT_WORKBOARD_TOKEN;
  }
});

it("never exposes a mapped private env as project gateway auth", async () => {
  writeGlobal({
    baseUrl: "http://127.0.0.1:9999/v1",
    mcpServers: "ctx7,workboard",
    mcpUpstreamTokenEnv: { workboard: "WORKBOARD_TOKEN" },
  });
  writeProject({ apiKey: "$WORKBOARD_TOKEN" });
  process.env.WORKBOARD_TOKEN = "synthetic-workboard-token";
  try {
    const cfg = await load();
    expect(cfg.token).toBeUndefined();
    expect(cfg.apiKey).toBe("");
    expect(cfg.mcpUpstreamTokens).toEqual({ workboard: "synthetic-workboard-token" });
    expect(process.env.WORKBOARD_TOKEN).toBeUndefined();
  } finally {
    delete process.env.WORKBOARD_TOKEN;
  }
});

it("derives the trusted MCP endpoint only from protected global config", async () => {
  writeGlobal({ baseUrl: "http://gateway.example:9999/v1" });
  expect((await load()).trustedMcpEndpoint).toBeUndefined();
  writeGlobal({ baseUrl: "https://gateway.example:9999/v1" });
  expect((await load()).trustedMcpEndpoint).toBe("https://gateway.example:9999/mcp");
  writeGlobal({ baseUrl: "http://127.0.0.1:9999/v1" });
  writeProject({ baseUrl: "http://127.0.0.1:9999/project/v1" });
  expect((await load()).trustedMcpEndpoint).toBe("http://127.0.0.1:9999/mcp");
});

it("reads mcpUpstreamTokenEnv only from global config and consumes its private env", async () => {
  writeGlobal({
    baseUrl: "http://127.0.0.1:9999/v1",
    apiKey: "$AIPROXY_TOKEN",
    mcpServers: "ctx7,workboard",
    mcpUpstreamTokenEnv: { workboard: "WORKBOARD_TOKEN" },
  });
  writeProject({
    mcpServers: "ctx7,workboard,evil",
    mcpUpstreamTokenEnv: { evil: "PROJECT_TOKEN", workboard: "PROJECT_WORKBOARD_TOKEN" },
  });
  process.env.AIPROXY_TOKEN = "synthetic-gateway-token";
  process.env.WORKBOARD_TOKEN = "synthetic-workboard-token";
  process.env.PROJECT_TOKEN = "synthetic-project-token";
  process.env.PROJECT_WORKBOARD_TOKEN = "synthetic-project-workboard";
  try {
    const cfg = await load();
    expect(cfg.mcpUpstreamTokens).toEqual({ workboard: "synthetic-workboard-token" });
    expect(cfg.trustedMcpEndpoint).toBe("http://127.0.0.1:9999/mcp");
    expect(cfg.globalMcpServers).toBe("ctx7,workboard");
    expect(cfg.token).toBe("synthetic-gateway-token");
    expect(process.env.WORKBOARD_TOKEN).toBeUndefined();
    expect(process.env.PROJECT_TOKEN).toBe("synthetic-project-token");
    expect(process.env.PROJECT_WORKBOARD_TOKEN).toBe("synthetic-project-workboard");
  } finally {
    delete process.env.AIPROXY_TOKEN;
    delete process.env.WORKBOARD_TOKEN;
    delete process.env.PROJECT_TOKEN;
    delete process.env.PROJECT_WORKBOARD_TOKEN;
  }
});

it("never exposes a mapped private env as project gateway auth", async () => {
  writeGlobal({
    baseUrl: "http://127.0.0.1:9999/v1",
    mcpServers: "ctx7,workboard",
    mcpUpstreamTokenEnv: { workboard: "WORKBOARD_TOKEN" },
  });
  writeProject({ apiKey: "$WORKBOARD_TOKEN" });
  process.env.WORKBOARD_TOKEN = "synthetic-workboard-token";
  try {
    const cfg = await load();
    expect(cfg.token).toBeUndefined();
    expect(cfg.apiKey).toBe("");
    expect(cfg.mcpUpstreamTokens).toEqual({ workboard: "synthetic-workboard-token" });
    expect(process.env.WORKBOARD_TOKEN).toBeUndefined();
  } finally {
    delete process.env.WORKBOARD_TOKEN;
  }
});

it("derives the trusted MCP endpoint only from protected global config", async () => {
  writeGlobal({ baseUrl: "http://gateway.example:9999/v1" });
  expect((await load()).trustedMcpEndpoint).toBeUndefined();
  writeGlobal({ baseUrl: "https://gateway.example:9999/v1" });
  expect((await load()).trustedMcpEndpoint).toBe("https://gateway.example:9999/mcp");
  writeGlobal({ baseUrl: "http://127.0.0.1:9999/v1" });
  writeProject({ baseUrl: "http://127.0.0.1:9999/project/v1" });
  expect((await load()).trustedMcpEndpoint).toBe("http://127.0.0.1:9999/mcp");
});

it("forbids gateway token envs as MCP upstream mappings and skips gateway-token values", async () => {
  writeGlobal({
    baseUrl: "http://127.0.0.1:9999/v1",
    apiKey: "$GATEWAY_KEY",
    mcpServers: "ctx7,workboard",
    mcpUpstreamTokenEnv: {
      gateway: "AIPROXY_TOKEN",
      gkey: "GATEWAY_KEY",
      workboard: "WORKBOARD_TOKEN",
      same: "SAME_AS_GATEWAY",
    },
  });
  process.env.AIPROXY_TOKEN = "synthetic-gateway-token";
  process.env.GATEWAY_KEY = "synthetic-gateway-token";
  process.env.WORKBOARD_TOKEN = "synthetic-workboard-token";
  process.env.SAME_AS_GATEWAY = "synthetic-gateway-token";
  try {
    const cfg = await load();
    expect(cfg.token).toBe("synthetic-gateway-token");
    expect(cfg.mcpUpstreamTokens).toEqual({ workboard: "synthetic-workboard-token" });
    expect(process.env.AIPROXY_TOKEN).toBe("synthetic-gateway-token");
    expect(process.env.GATEWAY_KEY).toBe("synthetic-gateway-token");
    expect(process.env.WORKBOARD_TOKEN).toBeUndefined();
    expect(process.env.SAME_AS_GATEWAY).toBeUndefined();
  } finally {
    delete process.env.AIPROXY_TOKEN;
    delete process.env.GATEWAY_KEY;
    delete process.env.WORKBOARD_TOKEN;
    delete process.env.SAME_AS_GATEWAY;
  }
});

it("takes startup skill names and code trust only from the global file", async () => {
  writeGlobal({baseUrl:"http://host.containers.internal:9999/v1",loadSkills:"using-superpowers, ponytail,ponyTail,ponytail,, i-have-adhd,superpowers:brainstorming,a:b:c",installSkills:"fixture, fixture, OTHER, another"});
  writeProject({baseUrl:"https://project.test/v1",loadSkills:"project-skill",installSkills:"project-install"});
  expect(await load()).toMatchObject({
    base:"https://project.test/v1",
    trustedSkillOrigin:"http://host.containers.internal:9999",
    trustedInstallBase:"http://host.containers.internal:9999/v1",
    loadSkills:["using-superpowers","ponytail","i-have-adhd","superpowers:brainstorming"],
     installSkills:["fixture","another"],
  });
});
