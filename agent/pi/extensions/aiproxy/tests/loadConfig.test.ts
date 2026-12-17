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

it("reads dedicated Work Board key from global config only", async () => {
  writeGlobal({ baseUrl: "http://gateway:8080/v1", apiKey: "global-key", workBoardApiKey: "board-key" });
  writeProject({ workBoardApiKey: "project-key" });
  expect(await load()).toMatchObject({ workBoardToken: "board-key" });
});

it("returns null for unresolved dedicated key and wrong-origin project override", async () => {
  writeGlobal({ baseUrl: "http://gateway:8080/v1", apiKey: "global-key", workBoardApiKey: "$BOARD_KEY" });
  expect((await load()).workBoardToken).toBeNull();
  writeGlobal({ baseUrl: "http://gateway:8080/v1", apiKey: "global-key", workBoardApiKey: "board-key" });
  writeProject({ baseUrl: "http://other:8080/v1", workBoardApiKey: "project-key" });
  expect((await load()).workBoardToken).toBeNull();
});

it("preserves dedicated key on same-origin project path", async () => {
  writeGlobal({ baseUrl: "http://gateway:8080/v1", workBoardApiKey: "board-key" });
  writeProject({ baseUrl: "http://gateway:8080/other/v1", workBoardApiKey: "project-key" });
  expect((await load()).workBoardToken).toBe("board-key");
});

it("marks a malformed dedicated key unusable without throwing", async () => {
  writeGlobal({ baseUrl: "http://gateway:8080/v1", workBoardApiKey: 42 });
  expect((await load()).workBoardToken).toBeNull();
});

it("does not implicitly trust the default base for skills", async () => {
  writeProject({ baseUrl: "http://127.0.0.1:8080/v1" });
  expect(await load()).toMatchObject({
    trustedSkillOrigin: undefined,
    trustedInstallBase: undefined,
  });
});

it("takes startup skill names and code trust only from the global file", async () => {
  writeGlobal({baseUrl:"http://host.containers.internal:9999/v1",loadSkills:"using-superpowers, ponytail,ponyTail,ponytail,, i-have-adhd",installSkills:"fixture, fixture, OTHER, another"});
  writeProject({baseUrl:"https://project.test/v1",loadSkills:"project-skill",installSkills:"project-install"});
  expect(await load()).toMatchObject({
    base:"https://project.test/v1",
    trustedSkillOrigin:"http://host.containers.internal:9999",
    trustedInstallBase:"http://host.containers.internal:9999/v1",
    loadSkills:["using-superpowers","ponytail","i-have-adhd"],
     installSkills:["fixture","another"],
  });
});
