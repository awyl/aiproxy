import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it, vi } from "vitest";
import { connectSkillMcp } from "../skill-local-mcp.ts";

it.each([0, 1, 274, 513])("closes a real stdio child with %i advertised tools", async (count) => {
  vi.stubEnv("AIPROXY_TOKEN", "fixture-secret");
  const dir = await mkdtemp(join(tmpdir(), "aiproxy-mcp-test-"));
  try {
    const workDir = join(dir, "runtime");
    await mkdir(workDir);
    const script = join(dir, "fixture.cjs");
    await writeFile(script, `
const fs = require("node:fs");
process.stdin.on("end", () => fs.writeFileSync("closed", String(process.env.AIPROXY_TOKEN)));
require("node:readline").createInterface({input:process.stdin}).on("line", line => {
  const {id,method,params} = JSON.parse(line);
  if(id === undefined) return;
  const result = method === "initialize"
    ? {protocolVersion:params.protocolVersion,capabilities:{tools:{}},serverInfo:{name:"fixture",version:"1"}}
    : {tools:Array.from({length:${count}}, (_, i) => ({name:"hello_"+i,inputSchema:{type:"object"}}))};
  console.log(JSON.stringify({jsonrpc:"2.0",id,result}));
});
`);
    const result = connectSkillMcp({packageDir:dir,mcp:{command:process.execPath,args:[script],cwd:workDir}}, AbortSignal.timeout(3000));
    if (!count || count > 512) await expect(result).rejects.toThrow("local MCP tools");
    else {
      const connected = await result;
      try { expect(connected?.tools).toHaveLength(count); }
      finally { await connected?.client.close(); }
    }
    expect(await readFile(join(workDir, "closed"), "utf8")).toBe("undefined");
  } finally {
    vi.unstubAllEnvs();
    await rm(dir, {recursive:true,force:true});
  }
});

it("signals when the local MCP child exits after discovery", async () => {
  const dir = await mkdtemp(join(tmpdir(), "aiproxy-mcp-exit-"));
  try {
    const script = join(dir, "exit.cjs");
    await writeFile(script, `
require("node:readline").createInterface({input:process.stdin}).on("line", line => {
  const {id,method,params}=JSON.parse(line);
  if(id === undefined) return;
  const result=method === "initialize"
    ? {protocolVersion:params.protocolVersion,capabilities:{tools:{}},serverInfo:{name:"fixture",version:"1"}}
    : {tools:[{name:"hello",inputSchema:{type:"object"}}]};
  console.log(JSON.stringify({jsonrpc:"2.0",id,result}));
  if(method === "tools/list") setTimeout(() => process.exit(0), 100);
});
`);
    const connected = await connectSkillMcp({packageDir:dir,mcp:{command:process.execPath,args:[script],cwd:dir}}, AbortSignal.timeout(3000));
    try { await expect.poll(() => connected?.disconnected?.aborted).toBe(true); }
    finally { await connected?.client.close(); }
  } finally { await rm(dir,{recursive:true,force:true}); }
});
