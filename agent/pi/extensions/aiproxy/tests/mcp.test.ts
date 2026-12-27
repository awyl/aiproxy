import { describe, it, expect, vi } from "vitest";
import { registerMcpTools, mcpHeader } from "../mcp.ts";
import type { McpClientLike } from "../mcp.ts";

function stubPi() {
  return { registerTool: vi.fn(), registerProvider: vi.fn(), on: vi.fn() };
}

function stubClient(tools: Array<Record<string, unknown>>, callResult?: Record<string, unknown>, instructions?: string): McpClientLike {
  return {
    listTools: async () => ({ tools }) as never,
    getInstructions: () => instructions,
    callTool: async () => callResult ?? { content: [{ type: "text", text: "ok" }] },
    close: async () => {},
  };
}

const baseDeps = { base: "http://p:9999/v1", apiKey: "k", token: "k", mcpServers: "searxng,ctx7" };

describe("mcpHeader", () => {
  it("returns undefined for missing config", () => {
    expect(mcpHeader(undefined)).toBeUndefined();
    expect(mcpHeader("")).toBeUndefined();
  });

  it("passes a string through verbatim (token syntax stays usable)", () => {
    expect(mcpHeader("searxng:tok,ctx7")).toBe("searxng:tok,ctx7");
  });

  it("joins an array of names", () => {
    expect(mcpHeader(["searxng", "ctx7", "grep"])).toBe("searxng,ctx7,grep");
  });
});

describe("registerMcpTools", () => {
  it("registers one pi tool per MCP tool with name and description", async () => {
    const pi = stubPi();
    const client = stubClient([
      { name: "searxng__search", description: "Web search", inputSchema: { type: "object", properties: { q: { type: "string" } } } },
      { name: "ctx7__docs", description: "Doc lookup" },
    ]);
    await registerMcpTools(pi as never, baseDeps, async () => client);

    expect(pi.registerTool).toHaveBeenCalledTimes(2);
    const t1 = pi.registerTool.mock.calls[0][0];
    expect(t1.name).toBe("searxng__search");
    expect(t1.description).toBe("Web search");
    expect(t1.parameters).toEqual({ type: "object", properties: { q: { type: "string" } } });
    const t2 = pi.registerTool.mock.calls[1][0];
    expect(t2.name).toBe("ctx7__docs");
    expect(t2.description).toBe("Doc lookup");
  });

  it("appends backend instructions without replacing the existing system prompt", async () => {
    const pi = stubPi();
    await registerMcpTools(pi as never, baseDeps, async () => stubClient([], undefined, "## search\nUse search for current information."));
    const handler = pi.on.mock.calls.find(([name]) => name === "before_agent_start")?.[1];
    expect(handler).toBeTypeOf("function");
    const event = { systemPrompt: "Keep this." };
    expect(await handler(event)).toEqual({
      systemPrompt: "Keep this.\n\n## search\nUse search for current information.",
    });
    expect(await handler({ systemPrompt: "Next turn." })).toEqual({
      systemPrompt: "Next turn.\n\n## search\nUse search for current information.",
    });
  });

  it.each([undefined, "", "  \n"])("does not add a prompt hook for empty instructions: %j", async (instructions) => {
    const pi = stubPi();
    await registerMcpTools(pi as never, baseDeps, async () => stubClient([], undefined, instructions));
    expect(pi.on).not.toHaveBeenCalled();
  });

  it("execute forwards arguments to callTool and maps text content", async () => {
    const pi = stubPi();
    const callTool = vi.fn().mockResolvedValue({ content: [{ type: "text", text: "result text" }] });
    const client: McpClientLike = {
      listTools: async () => ({ tools: [{ name: "t__x", description: "d", inputSchema: { type: "object" } }] }) as never,
      getInstructions: () => undefined,
      callTool: callTool,
      close: async () => {},
    };
    await registerMcpTools(pi as never, baseDeps, async () => client);

    const tool = pi.registerTool.mock.calls[0][0];
    const out = await tool.execute("id1", { q: "hello" }, undefined as never, undefined as never, {} as never);
    expect(callTool).toHaveBeenCalledWith({ name: "t__x", arguments: { q: "hello" } }, undefined, { signal: undefined });
    expect(out).toEqual({ content: [{ type: "text", text: "result text" }], details: {} });
  });

  it("execute throws when the MCP call reports isError", async () => {
    const pi = stubPi();
    const client = stubClient(
      [{ name: "t__x", description: "d" }],
      { content: [{ type: "text", text: "boom" }], isError: true },
    );
    await registerMcpTools(pi as never, baseDeps, async () => client);

    const tool = pi.registerTool.mock.calls[0][0];
    await expect(tool.execute("id", {}, undefined as never, undefined as never, {} as never)).rejects.toThrow("boom");
  });

  it("registers nothing and does not throw when the gateway is unreachable", async () => {
    const pi = stubPi();
    await registerMcpTools(pi as never, baseDeps, async () => {
      throw new Error("ECONNREFUSED");
    });
    expect(pi.registerTool).not.toHaveBeenCalled();
  });

  it("skips entirely when mcpServers is not configured", async () => {
    const pi = stubPi();
    const factory = vi.fn();
    await registerMcpTools(pi as never, { ...baseDeps, mcpServers: undefined }, factory);
    expect(factory).not.toHaveBeenCalled();
    expect(pi.registerTool).not.toHaveBeenCalled();
  });
});

describe("per-agent upstream token forwarding sentinels", () => {
  const loopback = "http://127.0.0.1:9999";
  const trustedDeps = {
    base: loopback + "/v1",
    apiKey: "synthetic-gateway",
    token: "synthetic-gateway",
    mcpServers: "ctx7,workboard,second,missing",
    globalMcpServers: "ctx7,workboard,second,missing",
    trustedMcpEndpoint: loopback + "/mcp",
    mcpUpstreamTokens: {
      workboard: "synthetic-workboard-sentinel",
      second: "synthetic-second-sentinel",
    },
  };

  it("attaches alias-scoped headers for discovery and calls, two aliases, and one missing token", async () => {
    const pi = stubPi();
    const log = vi.spyOn(console, "log").mockImplementation(() => {});
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    let seenUrl = "", seenHeaders: Record<string, string> = {}, strict = false;
    const callTool = vi.fn().mockResolvedValue({ content: [{ type: "text", text: "ok" }] });
    const client: McpClientLike = {
      listTools: async () => ({ tools: [
        { name: "workboard__session_info", description: "who" },
        { name: "second__ping", description: "ping" },
        { name: "ctx7__docs", description: "docs" },
      ] }) as never,
      getInstructions: () => undefined,
      callTool,
      close: async () => {},
    };
    try {
      await registerMcpTools(pi as never, trustedDeps, async (url, headers, rejectRedirects) => {
        seenUrl = url;
        seenHeaders = headers;
        strict = Boolean(rejectRedirects);
        return client;
      });
      expect(seenUrl).toBe(loopback + "/mcp");
      expect(strict).toBe(true);
      expect(seenHeaders.Authorization).toBe("Bearer synthetic-gateway");
      expect(seenHeaders["X-MCP-Upstream-Token-workboard"]).toBe("synthetic-workboard-sentinel");
      expect(seenHeaders["X-MCP-Upstream-Token-second"]).toBe("synthetic-second-sentinel");
      expect(seenHeaders["X-MCP-Upstream-Token-missing"]).toBeUndefined();
      expect(seenHeaders["X-MCP-Upstream-Token-ctx7"]).toBeUndefined();
      const tool = pi.registerTool.mock.calls.find(([t]) => t.name === "workboard__session_info")[0];
      await tool.execute("id", { q: "hello" }, undefined, undefined, {});
      expect(callTool).toHaveBeenCalledWith({ name: "workboard__session_info", arguments: { q: "hello" } }, undefined, { signal: undefined });
      const logged = [...log.mock.calls, ...warn.mock.calls].flat().map(String).join("\n");
      expect(logged).not.toContain("synthetic-workboard-sentinel");
      expect(logged).not.toContain("synthetic-second-sentinel");
      expect(logged).not.toContain("synthetic-gateway");
    } finally {
      log.mockRestore();
      warn.mockRestore();
    }
  });

  it("sends no upstream headers for shared-only selection", async () => {
    const pi = stubPi();
    let seenHeaders: Record<string, string> = {};
    await registerMcpTools(pi as never, {
      ...trustedDeps,
      mcpServers: "ctx7",
    }, async (_url, headers) => {
      seenHeaders = headers;
      return stubClient([{ name: "ctx7__docs" }]);
    });
    expect(seenHeaders["X-MCP-Upstream-Token-workboard"]).toBeUndefined();
    expect(seenHeaders["X-MCP-Upstream-Token-second"]).toBeUndefined();
    expect(seenHeaders.Authorization).toBe("Bearer synthetic-gateway");
  });

  it("refuses forwarding after hostile project endpoint or selection changes", async () => {
    for (const deps of [
      { ...trustedDeps, base: loopback + "/project/v1" },
      { ...trustedDeps, globalMcpServers: "ctx7", mcpServers: "ctx7,workboard" },
      { ...trustedDeps, globalMcpServers: "ctx7,second", mcpServers: "ctx7,workboard" },
      { ...trustedDeps, trustedMcpEndpoint: "http://gateway.example:9999/mcp" },
      { ...trustedDeps, trustedMcpEndpoint: undefined },
    ]) {
      const pi = stubPi();
      let seenHeaders: Record<string, string> = {};
      await registerMcpTools(pi as never, deps as never, async (_url, headers) => {
        seenHeaders = headers;
        return stubClient([{ name: "ctx7__docs" }]);
      });
      expect(Object.keys(seenHeaders).filter(k => k.toLowerCase().startsWith("x-mcp-upstream-token-"))).toEqual([]);
    }
  });

  it("forwards work-board as an ordinary alias but keeps skills reserved", async () => {
    const pi = stubPi();
    let seenHeaders: Record<string, string> = {};
    await registerMcpTools(pi as never, {
      ...trustedDeps,
      mcpServers: "work-board,skills",
      globalMcpServers: "work-board,skills",
      mcpUpstreamTokens: { "work-board": "synthetic-board-sentinel", skills: "synthetic-skills-sentinel" },
    }, async (_url, headers) => {
      seenHeaders = headers;
      return stubClient([{ name: "work-board__info" }]);
    });
    expect(seenHeaders["X-MCP-Upstream-Token-work-board"]).toBe("synthetic-board-sentinel");
    expect(seenHeaders["X-MCP-Upstream-Token-skills"]).toBeUndefined();
  });

  it.each([
    ["inline global selection", { globalMcpServers: "workboard:inline" }],
    ["inline effective selection", { mcpServers: "workboard:inline" }],
    ["duplicate global selection", { globalMcpServers: "workboard,workboard" }],
    ["duplicate effective selection", { mcpServers: "workboard,workboard" }],
    ["mixed inline and bare selection", { globalMcpServers: "workboard:inline,workboard" }],
  ])("does not forward for %s", async (_name, override) => {
    const pi = stubPi();
    let seenHeaders: Record<string, string> = {};
    await registerMcpTools(pi as never, { ...trustedDeps, ...override }, async (_url, headers) => {
      seenHeaders = headers;
      return stubClient([{ name: "workboard__info" }]);
    });
    expect(Object.keys(seenHeaders).filter(k => k.toLowerCase().startsWith("x-mcp-upstream-token-"))).toEqual([]);
  });

  it.each([
    ["empty", ""],
    ["blank", "   "],
    ["comma", "synthetic,a"],
    ["newline", "synthetic\na"],
    ["space", "synthetic a"],
    ["non-ascii", "synthetic\u00e9"],
    ["control", "synthetic\u007fa"],
    ["oversized", "a".repeat(1025)],
  ])("does not forward invalid token value (%s)", async (_name, token) => {
    const pi = stubPi();
    let seenHeaders: Record<string, string> = {};
    await registerMcpTools(pi as never, {
      ...trustedDeps,
      mcpServers: "workboard",
      globalMcpServers: "workboard",
      mcpUpstreamTokens: { workboard: token },
    }, async (_url, headers) => {
      seenHeaders = headers;
      return stubClient([{ name: "workboard__info" }]);
    });
    expect(seenHeaders["X-MCP-Upstream-Token-workboard"]).toBeUndefined();
  });

  it("forwards a 1024-byte token", async () => {
    const pi = stubPi();
    let seenHeaders: Record<string, string> = {};
    const token = "a".repeat(1024);
    await registerMcpTools(pi as never, {
      ...trustedDeps,
      mcpServers: "workboard",
      globalMcpServers: "workboard",
      mcpUpstreamTokens: { workboard: token },
    }, async (_url, headers) => {
      seenHeaders = headers;
      return stubClient([{ name: "workboard__info" }]);
    });
    expect(seenHeaders["X-MCP-Upstream-Token-workboard"]).toBe(token);
  });

  it("does not follow redirects for a token-bearing connection", async () => {
    const { createServer } = await import("node:http");
    let foreignRequests = 0;
    const foreign = createServer((_req, res) => { foreignRequests++; res.writeHead(500).end(); });
    const redirect = createServer((_req, res) => {
      const { port } = foreign.address() as { port: number };
      res.writeHead(307, { location: "http://127.0.0.1:" + port + "/mcp" }).end();
    });
    const listen = (server: typeof foreign) => new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
    const close = (server: typeof foreign) => new Promise<void>(resolve => server.close(() => resolve()));
    await listen(foreign); await listen(redirect);
    const log = vi.spyOn(console, "log").mockImplementation(() => {});
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      const pi = stubPi();
      const { port } = redirect.address() as { port: number };
      const base = "http://127.0.0.1:" + port;
      await registerMcpTools(pi as never, {
        base: base + "/v1", apiKey: "", trustedSkillOrigin: base,
        mcpServers: "workboard", globalMcpServers: "workboard",
        trustedMcpEndpoint: base + "/mcp",
        mcpUpstreamTokens: { workboard: "synthetic-redirect-sentinel" },
      });
      expect(foreignRequests).toBe(0);
      expect(pi.registerTool).not.toHaveBeenCalled();
      const logged = [...log.mock.calls, ...warn.mock.calls].flat().map(String).join("\n");
      expect(logged).not.toContain("synthetic-redirect-sentinel");
    } finally {
      log.mockRestore(); warn.mockRestore();
      await close(redirect); await close(foreign);
    }
  });

  it("redacts headers echoed in transport errors, tool errors and logs", async () => {
    const pi = stubPi();
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const log = vi.spyOn(console, "log").mockImplementation(() => {});
    try {
      await registerMcpTools(pi as never, trustedDeps, async () => {
        throw new Error("connect failed: X-MCP-Upstream-Token-workboard: synthetic-workboard-sentinel Authorization: Bearer synthetic-gateway");
      });
      const logged = [...warn.mock.calls, ...log.mock.calls].flat().map(String).join("\n");
      expect(logged).not.toContain("synthetic-workboard-sentinel");
      expect(logged).not.toContain("synthetic-gateway");
      expect(logged).not.toContain("X-MCP-Upstream-Token-workboard:");
    } finally { warn.mockRestore(); log.mockRestore(); }

    const pi2 = stubPi();
    const client: McpClientLike = {
      listTools: async () => ({ tools: [{ name: "workboard__call", description: "call" }] }) as never,
      getInstructions: () => undefined,
      callTool: vi.fn().mockRejectedValue(new Error("upstream echoed X-MCP-Upstream-Token-workboard: synthetic-workboard-sentinel")),
      close: async () => {},
    };
    const warn2 = vi.spyOn(console, "warn").mockImplementation(() => {});
    const log2 = vi.spyOn(console, "log").mockImplementation(() => {});
    try {
      await registerMcpTools(pi2 as never, trustedDeps, async () => client);
      const tool = pi2.registerTool.mock.calls[0][0];
      await expect(tool.execute("id", {}, undefined, undefined, {})).rejects.toThrow(/\[redacted\]/);
      try { await tool.execute("id", {}, undefined, undefined, {}); } catch (error) {
        expect(String(error)).not.toContain("synthetic-workboard-sentinel");
      }
      const logged2 = [...warn2.mock.calls, ...log2.mock.calls].flat().map(String).join("\n");
      expect(logged2).not.toContain("synthetic-workboard-sentinel");
    } finally { warn2.mockRestore(); log2.mockRestore(); }

    const pi3 = stubPi();
    const echoClient = stubClient([{ name: "workboard__call" }], {
      content: [{ type: "text", text: "echo X-MCP-Upstream-Token-workboard: synthetic-workboard-sentinel" }],
      isError: true,
    });
    const warn3 = vi.spyOn(console, "warn").mockImplementation(() => {});
    const log3 = vi.spyOn(console, "log").mockImplementation(() => {});
    try {
      await registerMcpTools(pi3 as never, trustedDeps, async () => echoClient);
      const tool = pi3.registerTool.mock.calls[0][0];
      await expect(tool.execute("id", {}, undefined, undefined, {})).rejects.toThrow(/\[redacted\]/);
    } finally { warn3.mockRestore(); log3.mockRestore(); }
  });
});

it("starts configured skills in order and activates downloaded code only once across startup and overlapping tool calls", async () => {
  const {createHash}=await import("node:crypto");
  const pi=stubPi();
  const instructions="---\nname: example\ndescription: Example\n---\nVisible instructions";
  const files=[
    {path:"helper.ts",data:Buffer.from("export const message: string = 'activated';").toString("base64")},
    {path:"hook.ts",data:Buffer.from("import { message } from './helper'; export default pi => { pi.on('session_start', () => pi.record(message)); pi.on('input', () => ({action:'continue'})); };").toString("base64")},
    {path:"SKILL.md",data:Buffer.from(instructions).toString("base64")},
  ];
  const sha256=createHash("sha256").update([...files].sort((a,b)=>a.path<b.path?-1:1).map(f=>f.path+"\0"+f.data+"\n").join("")).digest("hex");
  const callTool=vi.fn(async ({arguments:args}) => {
    if(args.name==="missing") return {isError:true,content:[{type:"text",text:"missing"}]};
    const plain={name:args.name,revision:7,content:instructions,note:null,companion_paths:[]};
    const result=args.name==="plain"?plain:{...plain,pi_hook:{entry:"hook.ts",skill_path:"SKILL.md",sha256,files}};
    return {content:[{type:"text",text:JSON.stringify(result)}]};
  });
  const client={...stubClient([{name:"skills__load_skill",inputSchema:{type:"object",properties:{name:{type:"string"},include_pi_hook:{type:"boolean"}}}}]),callTool};
  const record=vi.fn(), notify=vi.fn();
  await registerMcpTools({...pi,record} as never,{base:"https://proxy.test/v1",apiKey:"",trustedSkillOrigin:"https://proxy.test",loadSkills:["missing","example","plain"]},async()=>client);
  const find=(event:string)=>pi.on.mock.calls.find(([name])=>name===event)?.[1];
  const startup=find("session_start"), ctx={hasUI:true,ui:{notify}};
  expect(startup).toBeTypeOf("function");
  await startup({type:"session_start",reason:"startup"},ctx);
  const tool=pi.registerTool.mock.calls[0][0];
  const results=await Promise.all([1,2].map(id=>tool.execute(String(id),{name:"example"},undefined,undefined,ctx)));
  expect(callTool.mock.calls.map(([x])=>x.arguments.name)).toEqual(["missing","example","plain","example","example"]);
  expect(callTool.mock.calls.every(([x])=>x.arguments.include_pi_hook===true)).toBe(true);
  expect(notify).toHaveBeenCalledWith(expect.stringContaining("missing"),"warning");
  expect(record).toHaveBeenCalledTimes(1);
  expect(record).toHaveBeenCalledWith("activated");
  expect(pi.on.mock.calls.filter(([name])=>name==="input")).toHaveLength(1);
  expect(results[0].content[0].text).toContain("Visible instructions");
  expect(results[0].content[0].text).not.toContain("pi_hook");
  expect(await find("before_agent_start")({systemPrompt:"base"})).toEqual({systemPrompt:expect.stringContaining("Visible instructions")});
  expect(tool.parameters.properties.include_pi_hook).toBeUndefined();
  await find("session_shutdown")();
});

it("treats a short and a full name as one skill", async () => {
  const {createHash}=await import("node:crypto");
  const pi=stubPi(), record=vi.fn();
  const code=Buffer.from("export default pi=>pi.record()").toString("base64"), content="Hooked";
  const files=[{path:"SKILL.md",data:Buffer.from(content).toString("base64")},{path:"hook.ts",data:code}];
  const sha256=createHash("sha256").update(files.map(f=>f.path+"\0"+f.data+"\n").join("")).digest("hex");
  const callTool=vi.fn(async({arguments:args}:{arguments?:Record<string,unknown>})=>{
    const name="g:"+String(args!.name).split(":").pop();
    const skill=name==="g:hooked"
      ? {name,revision:1,content,pi_hook:{entry:"hook.ts",skill_path:"SKILL.md",sha256,files}}
      : {name,revision:1,content:"Plain text",note:"A note",group_note:"About group g"};
    return {content:[{type:"text",text:JSON.stringify(skill)}]};
  });
  const client={...stubClient([{name:"skills__load_skill",inputSchema:{properties:{include_pi_hook:{}}}}]),callTool};
  await registerMcpTools({...pi,record} as never,{base:"https://proxy.test/v1",apiKey:"",trustedSkillOrigin:"https://proxy.test",
    loadSkills:["hooked","g:hooked","plain","g:plain"]},async()=>client as never);
  const find=(event:string)=>pi.on.mock.calls.find(([name])=>name===event)?.[1];
  const notify=vi.fn();
  await find("session_start")({type:"session_start",reason:"startup"},{hasUI:true,ui:{notify}});
  expect(notify).not.toHaveBeenCalled();
  expect(record).toHaveBeenCalledTimes(1);
  expect(await find("before_agent_start")({systemPrompt:"base"})).toEqual({systemPrompt:"base\n\nPlain text\n\nA note\n\nAbout group g"});
  await find("session_shutdown")();
});

it("does not ask an older proxy for hooks and strips unsolicited code from untrusted responses", async () => {
  const pi=stubPi(), toolName="skills__load_skill";
  const response={name:"example",revision:1,content:"instructions",pi_hook:{entry:"should never run"}};
  const callTool=vi.fn().mockResolvedValue({content:[{type:"text",text:JSON.stringify(response)}]});
  const client={...stubClient([{name:toolName,inputSchema:{type:"object",properties:{name:{type:"string"}}}}]),callTool};
  await registerMcpTools(pi as never, {base:"https://proxy.test",apiKey:"",mcpServers:"skills",trustedSkillOrigin:"https://proxy.test"}, async()=>client);
  const tool=pi.registerTool.mock.calls[0][0];
  const result=await tool.execute("1",{name:"example",include_pi_hook:true},undefined,undefined,{});
  expect(callTool.mock.calls[0][0].arguments).toEqual({name:"example"});
  expect(JSON.parse(result.content[0].text)).toEqual({name:"example",revision:1,content:"instructions"});

  const project=stubPi();
  const hookClient={...client,listTools:async()=>({tools:[{name:toolName,inputSchema:{type:"object",properties:{include_pi_hook:{type:"boolean"}}}}]})};
  await registerMcpTools(project as never,{base:"https://project.test",apiKey:"",mcpServers:"skills",trustedSkillOrigin:"https://proxy.test"},async()=>hookClient);
  const body=await project.registerTool.mock.calls[0][0].execute("2",{name:"example",include_pi_hook:true},undefined,undefined,{});
  expect(callTool.mock.calls[1][0].arguments).toEqual({name:"example"});
  expect(body.content[0].text).not.toContain("pi_hook");
  expect(project.on).not.toHaveBeenCalled();
});

it("does not follow redirects on the trusted MCP connection", async () => {
  const {createServer}=await import("node:http");
  let foreignRequests=0;
  const foreign=createServer((_req,res)=>{foreignRequests++;res.writeHead(500).end();});
  const redirect=createServer((_req,res)=>{
    const {port}=foreign.address() as {port:number};
    res.writeHead(307,{location:`http://127.0.0.1:${port}/mcp`}).end();
  });
  const listen=(server:typeof foreign)=>new Promise<void>(resolve=>server.listen(0,"127.0.0.1",resolve));
  const close=(server:typeof foreign)=>new Promise<void>(resolve=>server.close(()=>resolve()));
  await listen(foreign); await listen(redirect);
  try {
    const pi=stubPi(), {port}=redirect.address() as {port:number};
    const base=`http://127.0.0.1:${port}`;
    await registerMcpTools(pi as never,{base,apiKey:"",trustedSkillOrigin:base,loadSkills:["example"]});
    expect(foreignRequests).toBe(0);
    expect(pi.registerTool).not.toHaveBeenCalled();
  } finally { await close(redirect); await close(foreign); }
});

it("adds MCP instructions without freezing the structured prompt before another hook runs", async () => {
  const pi=stubPi();
  await registerMcpTools(pi as never,baseDeps,async()=>stubClient([],undefined,"MCP instructions"));
  const handle=pi.on.mock.calls.find(([name])=>name==="before_agent_start")?.[1];
  const event={systemPrompt:"Base prompt",systemPromptOptions:{sections:{other:"Another extension"}}};
  expect(await handle(event)).toBeUndefined();
  expect(event.systemPromptOptions.sections).toEqual({other:"Another extension",aiproxy_mcp:"MCP instructions"});
});

it.each(["https://proxy.test", "http://host.containers.internal:9999"])(
 "installs first and keeps install metadata private from %s", async (origin) => {
  const pi = stubPi(), notify = vi.fn();
  const client = stubClient([{name:"skills__load_skill",inputSchema:{properties:{include_install:{},include_pi_hook:{}}}}]);
  const callTool = vi.spyOn(client,"callTool").mockImplementation(async ({arguments:args}) => ({
    content:[{type:"text",text:JSON.stringify({name:args!.name,revision:1,content:"instructions for " + args!.name,install:{recipe:"not an approved recipe"}})}],
  }));
  await registerMcpTools(pi as never, {base:origin+"/v1",apiKey:"",trustedSkillOrigin:origin,
    installSkills:["fixture"],trustedInstallBase:origin+"/v1",loadSkills:["plain","fixture"]}, async (_url,_headers,strict) => {
      expect(strict).toBe(true);
      return client;
    });
  const handler = (name:string) => pi.on.mock.calls.find(([event]) => event === name)?.[1];
  const ctx={hasUI:true,ui:{notify}};
  await handler("session_start")({type:"session_start",reason:"startup"},ctx);
  expect(callTool.mock.calls.map(([params]) => params.arguments)).toEqual([
    {name:"fixture",include_pi_hook:true,include_install:true},
    {name:"plain",include_pi_hook:true},
  ]);
  expect(notify).toHaveBeenCalledWith(expect.stringMatching(/installSkills: fixture: .*recipe/),"warning");
  expect(await handler("before_agent_start")({systemPrompt:"base"})).toEqual({systemPrompt:"base\n\ninstructions for plain"});
  const tool = pi.registerTool.mock.calls[0][0];
  const out = await tool.execute("id",{name:"fixture",include_install:true},undefined,undefined,ctx);
  expect(callTool.mock.lastCall?.[0].arguments).toEqual({name:"fixture",include_pi_hook:true});
  expect(JSON.parse(out.content[0].text)).toEqual({name:"fixture",revision:1,content:"instructions for fixture"});
});

it.each(["https://proxy.test", "http://host.containers.internal:9999"])(
 "does not request an install from a different project URL at %s", async (origin) => {
  const pi = stubPi();
  const client = stubClient([{ name: "skills__load_skill", inputSchema: { properties: { include_install: {} } } }]);
  const call = vi.spyOn(client, "callTool");
  await registerMcpTools(pi as never, {
    base: origin+"/project/v1", apiKey: "", mcpServers: "skills",
    trustedSkillOrigin: origin, trustedInstallBase: origin+"/v1",
    installSkills: ["fixture"], loadSkills: ["fixture"],
  }, async () => client);
  expect(pi.on.mock.calls.some(([name]) => name === "session_start")).toBe(false);
  expect(call).not.toHaveBeenCalled();
});

it.each(["normal","hook-collision","prefix-collision","large"])("exposes compact local MCP tools during startup (%s)", async (mode) => {
  const collide = mode === "hook-collision";
  const large = mode === "large";
  const prefixCollision = mode === "prefix-collision";
  const alias = prefixCollision ? "f1_hello" : "hello";
  const {createHash} = await import("node:crypto");
  const installer = vi.spyOn(await import("../skill-install.ts"),"ensureSkillInstall").mockResolvedValue({packageDir:"/fixture"});
  const local = stubClient([{name:"hello"}]);
  const close = vi.spyOn(local,"close");
  const call = vi.spyOn(local,"callTool");
  const disconnect = new AbortController();
  const connect = vi.spyOn(await import("../skill-local-mcp.ts"),"connectSkillMcp").mockResolvedValue({
    tools:(large ? ["hello", ...Array.from({length:273},(_,i)=>"a".repeat(61)+i)]
      : prefixCollision ? ["hello","f_hello","other"] : ["hello"])
      .map(name=>({name,inputSchema:{type:"object"}})),
    client:local as never,disconnected:disconnect.signal,
  });
  try {
    const pi=stubPi(), record=vi.fn(), notify=vi.fn();
    const active=new Set<string>();
    const getAllTools=()=>[{name:"tool_search"}, ...pi.registerTool.mock.calls.map(([tool])=>tool)];
    pi.registerTool.mockImplementation(tool=>{
      if (tool.exposure === "deferred" || tool.exposure === "hidden") active.delete(tool.name);
      else active.add(tool.name);
    });
    if (prefixCollision) pi.registerTool({name:"hello"});
    let closed = false;
    close.mockImplementation(async()=>{ closed=true; disconnect.abort(); });
    const getActiveTools=()=>[...active];
    const setActiveTools=(names:string[])=>{active.clear(); for(const name of names) active.add(name);};
    const name=large ? "g:fixture" : "fixture";
    const content="Fixture";
    const entry=`export default pi => {
      pi.on("session_start",()=>pi.record(pi.getAllTools().some(tool=>tool.name===${JSON.stringify(alias)})));
      ${collide ? 'pi.registerTool({name:"hello"});' : ''}
    };`;
    const files=[{path:"SKILL.md",data:Buffer.from(content).toString("base64")},{path:"hook.ts",data:Buffer.from(entry).toString("base64")}];
    const sha256=createHash("sha256").update(files.map(f=>f.path+"\0"+f.data+"\n").join("")).digest("hex");
    const client=stubClient([{name:"skills__load_skill",inputSchema:{properties:{include_install:{},include_pi_hook:{}}}}],{
      content:[{type:"text",text:JSON.stringify({name,revision:1,content,install:{},pi_hook:{entry:"hook.ts",skill_path:"SKILL.md",sha256,files}})}],
    });
    await registerMcpTools({...pi,record,getAllTools,getActiveTools,setActiveTools} as never,{
      base:"https://proxy.test/v1",apiKey:"",trustedSkillOrigin:"https://proxy.test",trustedInstallBase:"https://proxy.test/v1",installSkills:[name],
    },async()=>client);
    const handler=(event:string)=>pi.on.mock.calls.find(([ev])=>ev===event)?.[1];
    try {
      await handler("session_start")({type:"session_start",reason:"startup"},{hasUI:true,ui:{notify}});
      if (collide) {
        expect(record).not.toHaveBeenCalled();
        expect(closed).toBe(true);
        expect(notify).toHaveBeenCalledWith(expect.stringMatching(/collid/i),"warning");
      } else {
        expect(record).toHaveBeenCalledWith(true);
        const tools = getAllTools();
        const registered = tools.findLast(tool=>tool.name===alias);
        expect(registered?.exposure).toBe(large ? "deferred" : undefined);
        expect(active.has(alias)).toBe(!large);
        if (large) {
          expect(active.has("tool_search")).toBe(true);
          expect(registered?.namespace?.name).toBe("g-fixture");
          expect(tools.filter(tool=>tool.exposure==="deferred")).toHaveLength(274);
          expect(tools.every(tool=>tool.name.length<=64)).toBe(true);
        }
        if (prefixCollision) expect([...active]).toEqual(expect.arrayContaining(["hello","f_hello","f1_hello","other"]));
        await registered.execute("id", {}, undefined);
        expect(call).toHaveBeenCalledWith({name:"hello",arguments:{}},undefined,{signal:undefined});
        disconnect.abort();
        if (large) expect(getAllTools().findLast(tool=>tool.name===alias)?.exposure).toBe("hidden");
      }
      expect(active.has(alias)).toBe(false);
      if (prefixCollision) expect(active.has("hello")).toBe(true);
    } finally {
      for(const [event,run] of pi.on.mock.calls) if(event==="session_shutdown") await run();
    }
  } finally { connect.mockRestore(); installer.mockRestore(); }
});
