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
