import { readFileSync } from "node:fs";
import { JSDOM } from "jsdom";
import { expect, it } from "vitest";

const html = readFileSync(new URL("../../../../../src/mcp_page.html", import.meta.url), "utf8");

it("keeps YAML read-only and shows custom lifecycle failures inside the card", async () => {
  const calls: string[] = [];
  const yaml = { name: "yaml-server", source: "yaml", transport: "http", endpoint: "https://example.test", status: "disconnected", enabled: true };
  const custom = { name: "custom", source: "dashboard", transport: "http", endpoint: "https://example.test", status: "stopped", enabled: false, problem: "" };
  let exists = false;
  const dom = new JSDOM(html, {
    url: "https://example.test/mcp", runScripts: "dangerously",
    beforeParse(window) {
      window.confirm = () => true;
      window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
        const path = String(input);
        const method = init?.method ?? "GET";
        calls.push(method + " " + path);
        if (method === "GET") return Response.json({ allow_stdio: false, servers: exists ? [yaml, custom] : [yaml] });
        if (path.endsWith("/start")) Object.assign(custom, { status: "error", enabled: true, problem: "MCP initialization failed" });
        else if (path.endsWith("/stop")) Object.assign(custom, { status: "stopped", enabled: false, problem: "" });
        else exists = method !== "DELETE";
        return Response.json(custom);
      }) as typeof window.fetch;
    },
  });
  const doc = dom.window.document;
  const settle = async () => { for (let i = 0; i < 5; i++) await new Promise(r => setTimeout(r, 0)); };
  const input = (id: string, value: string) => { (doc.getElementById(id) as HTMLInputElement).value = value; };
  const card = () => doc.querySelector('[data-server="custom"]')!;
  function click(action: string) { card().querySelector<HTMLButtonElement>('button[data-action="' + action + '"]')!.click(); }
  try {
    await settle();
    expect(doc.querySelector('[data-server="yaml-server"]')?.textContent).toContain("YAML");
    expect(doc.querySelector('[data-server="yaml-server"] button')).toBeNull();
    expect(doc.querySelector('#transport option[value="stdio"]')).toBeNull();
    expect(calls).toEqual(["GET /api/mcp/servers"]);
    input("server-name", "custom");
    input("server-url", "https://example.test/mcp");
    doc.querySelector<HTMLButtonElement>("#add-server button[type=submit]")!.click();
    await settle();
    expect(card()?.textContent).toContain("Stopped");
    click("start");
    await settle();
    expect(card().textContent).toContain("MCP initialization failed");
    click("stop");
    await settle();
    expect(card().textContent).toContain("Stopped");
    click("delete");
    await settle();
    expect(card()).toBeNull();
    expect(calls.filter(c => !c.startsWith("GET"))).toEqual([
      "POST /api/mcp/servers", "POST /api/mcp/servers/custom/start",
      "POST /api/mcp/servers/custom/stop", "DELETE /api/mcp/servers/custom",
    ]);
  } finally { dom.window.close(); }
});
