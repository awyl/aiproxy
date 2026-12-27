import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, writeFile, readFile, readdir, rm, symlink, lstat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { resolveSource } from 'skills';
import { choices, copyGroup, materialize, pluginName, validateRequest, run } from './helper.mjs';

const commit = 'a'.repeat(40);
test('reads the published npm/stdio recipe without running it and chooses only advertised instructions', async () => {
  const {serverImport} = await import('./helper.mjs');
  const dir = await mkdtemp(join(tmpdir(),'aiproxy-server-'));
  const integrity = 'sha512-'+Buffer.alloc(64).toString('base64');
  const pkg = {registryType:'npm',registryBaseUrl:'https://registry.npmjs.org',identifier:'rea-agents',
    version:'7.0.0',runtimeHint:'npx',transport:{type:'stdio'},packageArguments:[{type:'positional',value:'mcp'}]};
  const write = value => writeFile(join(dir,'server.json'),JSON.stringify({name:'io.github.morluto/rea',packages:value}));
  const choices = [{name:'unrelated',path:'.agents/skills/unrelated'}, {name:'reverse-engineer-anything',path:'.cursor-plugin/skills/reverse-engineer-anything'}];
  const registry = async (url, options) => {
    assert.equal(String(url),'https://registry.npmjs.org/rea-agents/7.0.0');
    assert.equal(options.redirect,'error');
    return Response.json({name:pkg.identifier,version:pkg.version,dist:{integrity},
      bin:{rea:'scripts/rea.mjs','rea-agents':'scripts/rea.mjs'}});
  };
  try {
    assert.deepEqual(await serverImport(dir,choices,registry),{});
    await mkdir(join(dir,'.cursor-plugin'));
    await writeFile(join(dir,'.cursor-plugin','plugin.json'),JSON.stringify({name:'rea',skills:'.cursor-plugin/skills'}));
    await write([pkg]);
    assert.deepEqual((await serverImport(dir,choices,registry)).server,
      {name:'reverse-engineer-anything',path:choices[1].path,
       recipe:{package:pkg.identifier,version:pkg.version,integrity,mcp:{bin:'rea-agents',args:['mcp']}}});
    for (const packages of [[{...pkg,transport:{type:'sse'}}],[{...pkg,registryBaseUrl:'https://elsewhere.test'}],[pkg,pkg],
      [{...pkg,packageArguments:[{type:'positional',value:'{secret}'}]}]]) {
      await write(packages);
      assert.match((await serverImport(dir,choices,() => assert.fail('registry lookup'))).server_warning,/server.json/);
    }
    await write([pkg]);
    assert.match((await serverImport(dir,choices,async () => new Response(null,{status:404}))).server_warning,/server.json/);
    const differentBins=async () => Response.json({name:pkg.identifier,version:pkg.version,dist:{integrity},bin:{rea:'one',other:'two'}});
    assert.match((await serverImport(dir,choices,differentBins)).server_warning,/server.json/);
    await rm(join(dir,'server.json'));
    await symlink('/etc/passwd',join(dir,'server.json'));
    assert.match((await serverImport(dir,choices,() => assert.fail('registry lookup'))).server_warning,/server.json/);
  } finally { await rm(dir,{recursive:true,force:true}); }
});

test('prefers the canonical matching skill and supports an npm package with a single executable', async () => {
  const {serverImport} = await import('./helper.mjs');
  const dir=await mkdtemp(join(tmpdir(),'aiproxy-server-'));
  try {
    const name='rust-anything', version='5.1.1';
    await writeFile(join(dir,'server.json'),JSON.stringify({name:'io.github.owner/'+name,
      packages:[{registryType:'npm',identifier:name,version,transport:{type:'stdio'}}]}));
    const registry=async () => Response.json({name,version,dist:{integrity:'sha512-'+Buffer.alloc(64).toString('base64')},bin:{[name]:'bin.js'}});
    const canonical={name,path:'skills/'+name};
    assert.equal((await serverImport(dir,[{name,path:'plugin/skills/'+name},canonical],registry)).server.path,canonical.path);
    assert.equal((await serverImport(dir,[],registry)).server.path,undefined);
  } finally { await rm(dir,{recursive:true,force:true}); }
});
test('reject unsafe sources and selections before fetching', () => {
  for (const url of ['file:///etc', '/tmp/repo', 'https://user:secret@github.com/a/b', 'http://github.com/a/b', 'https://evil.test/a/b', 'https://github.com/a/b/tree/main/skill']) {
    assert.throws(() => validateRequest({action:'discover', url}));
  }
  assert.equal(validateRequest({action:'discover',url:'https://github.com/a/b.git'}).url, 'https://github.com/a/b');
  for (const path of ['../secret', '/absolute', 'folder/../secret', 'folder\\secret']) {
    assert.throws(() => validateRequest({action:'import',url:'https://github.com/a/b',commit,path,name:'example'}));
  }
  assert.throws(() => validateRequest({action:'import',url:'https://github.com/a/b',commit:'main',path:'skill',name:'example'}));
});
test('duplicate names expand into explicit folder choices', () => {
  assert.deepEqual(choices([{name:'example',description:'Example',path:'skills/example',duplicates:['plugin/skills/example']}]), [
    {name:'example',description:'Example',path:'skills/example'},
    {name:'example',description:'Alternate folder with this skill name',path:'plugin/skills/example'},
  ]);
  assert.deepEqual(choices([{name:'Unsupported_Name',description:'Invalid registry name',path:'skill'}]),[]);
});
test('copy companion files without executing scripts; reject links; clean staging', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'aiproxy-helper-test-'));
  try {
    const fixture = join(dir,'fixture'), staging = join(dir,'staging');
    await mkdir(join(fixture,'scripts'),{recursive:true}); await mkdir(staging);
    await writeFile(join(fixture,'SKILL.md'),'---\nname: example\ndescription: Example\n---\nInstructions');
    await writeFile(join(fixture,'whole-app.md'),'Companion');
    await writeFile(join(fixture,'__proto__'),'Retain this file');
    await writeFile(join(fixture,'scripts','report.sh'),'#!/bin/sh\ntouch "'+join(dir,'SCRIPT-RAN')+'"\n',{mode:0o755});
    let source = await resolveSource(fixture);
    try {
      const result=await materialize(source,'example',staging);
      assert.equal(Buffer.from(result.files['whole-app.md'].data,'base64').toString(),'Companion');
      assert.equal(result.files['scripts/report.sh'].executable,true);
      assert(Object.hasOwn(result.files,'__proto__'));
      await assert.rejects(lstat(join(dir,'SCRIPT-RAN')),{code:'ENOENT'});
      assert.deepEqual(await readdir(staging),[]);
    } finally {await source.dispose();}
    await symlink('/etc/passwd',join(fixture,'unsafe-link'));
    source=await resolveSource(fixture);
    try {
      await assert.rejects(materialize(source,'example',staging), /symlink/i);
      assert.deepEqual(await readdir(staging),[]);
    } finally {await source.dispose();}
    await rm(join(fixture,'unsafe-link'));
    await writeFile(join(fixture,'oversize.md'),Buffer.alloc(512*1024+1));
    source=await resolveSource(fixture);
    try {await assert.rejects(materialize(source,'example',staging), /large|limit/i);}
    finally {await source.dispose();}
    assert.deepEqual(await readdir(staging),[]);
  } finally {await rm(dir,{recursive:true,force:true});}
});

test('live repository discovery copies the selected full-path skill at the discovered commit', {skip:process.env.AIPROXY_LIVE_SKILLS_TEST !== '1'}, async () => {
  const url='https://github.com/erkamyaman/rust-anything';
  const found=await run({action:'discover',url});
  const selected=found.skills.find(skill=>skill.path==='skills/rust-anything');
  assert(selected);
  const imported=await run({action:'import',url,commit:found.commit,path:selected.path,name:selected.name});
  assert.equal(imported.commit,found.commit);
  assert(imported.files['SKILL.md']);
  assert(imported.files['whole-app.md']);
});

test('copies a group from one checkout and names the member that fails', async () => {
  const root=await mkdtemp(join(tmpdir(),'aiproxy-group-'));
  try {
    for (const name of ['one','two']) {
      await mkdir(join(root,'skills',name),{recursive:true});
      await writeFile(join(root,'skills',name,'SKILL.md'),'---\nname: '+name+'\ndescription: Example\n---\nInstructions');
    }
    const member=name=>({name,path:'skills/'+name,server:false});
    const skills=[member('one'),member('two')];
    const copied=await copyGroup(root,skills,skills);
    assert.deepEqual(copied.map(skill=>[skill.name,Object.keys(skill.files)]),[['one',['SKILL.md']],['two',['SKILL.md']]]);
    await assert.rejects(copyGroup(root,skills,[member('one'),member('gone')]),/^Error: gone: .*not found/);
    const group={action:'group',url:'https://github.com/a/b',commit,skills};
    validateRequest(group);
    for (const bad of [[],[{name:'one',path:'../one'}],[{...member('one'),pi_entry:'../x.ts'}],Array(257).fill(member('one'))]) {
      assert.throws(()=>validateRequest({...group,skills:bad}));
    }
  } finally {await rm(root,{recursive:true,force:true});}
});

test('names a repository after its only plugin', async () => {
  const dir = await mkdtemp(join(tmpdir(),'aiproxy-plugin-'));
  const at = name => join(dir,'.claude-plugin',name);
  const marketplace = plugins => writeFile(at('marketplace.json'),JSON.stringify({name:'market',plugins}));
  try {
    assert.equal(await pluginName(dir),undefined);
    await mkdir(join(dir,'.claude-plugin'));
    await marketplace([{name:'one'},{name:'two'}]);
    assert.equal(await pluginName(dir),undefined);
    await marketplace([{name:'one'}]);
    assert.equal(await pluginName(dir),'one');
    await writeFile(at('plugin.json'),'{broken');
    assert.equal(await pluginName(dir),'one');
    await writeFile(at('plugin.json'),JSON.stringify({name:'gamedev'}));
    assert.equal(await pluginName(dir),'gamedev');
    for (const name of [7,'','x'.repeat(129)]) {
      await writeFile(at('plugin.json'),JSON.stringify({name}));
      assert.equal(await pluginName(dir),'one');
    }
    await rm(at('plugin.json')); await rm(at('marketplace.json'));
    await symlink('/etc/passwd',at('plugin.json'));
    assert.equal(await pluginName(dir),undefined);
  } finally { await rm(dir,{recursive:true,force:true}); }
});

test('file count limit includes files in nested directories', async () => {
  const dir=await mkdtemp(join(tmpdir(),'aiproxy-helper-count-'));
  let source;
  try {
    const fixture=join(dir,'fixture');
    await mkdir(join(fixture,'assets'),{recursive:true});
    await writeFile(join(fixture,'SKILL.md'),'---\nname: example\ndescription: Example\n---\nInstructions');
    for(let i=0;i<127;i++) await writeFile(join(fixture,'assets','file-'+i),'x');
    source=await resolveSource(fixture);
    const copied=await materialize(source,'example',dir);
    assert.equal(Object.keys(copied.files).length,128);
    await writeFile(join(fixture,'assets','one-too-many'),'x');
    await assert.rejects(materialize(source,'example',dir),/count|limit/i);
    assert(!(await readdir(dir)).some(name=>name.startsWith('copy-')));
  } finally {
    await source?.dispose();
    await rm(dir,{recursive:true,force:true});
  }
});

test('stages a declared Pi entry and its relative imports from the captured tree without executing them', async () => {
  const { piEntries, copyPiSkill } = await import('./helper.mjs');
  const root = await mkdtemp(join(tmpdir(), 'aiproxy-pi-tree-'));
  try {
    const put = async (path, contents) => {
      await mkdir(join(root, path, '..'), {recursive: true});
      await writeFile(join(root, path), contents);
    };
    await put('package.json', JSON.stringify({type:'module',pi:{extensions:['./pi/start.ts'],skills:['./skills']}}));
    await put('skills/example/SKILL.md','---\nname: example\ndescription: Example\n---\nInstructions');
    await put('skills/example/reference.md','Reference');
    await put('pi/start.ts',"import { run } from './helper'; throw new Error('DO NOT RUN'); export default run;");
    await put('pi/helper.ts',"export const run = () => {};");
    await put('pi/unrelated.ts',"export default 42;");
    assert.deepEqual(await piEntries(root, 'skills/example'), ['pi/start.ts']);
    assert.deepEqual(await piEntries(root, 'unrelated/skill'), []);
    const bundle = await copyPiSkill(root, 'skills/example', 'example', 'pi/start.ts');
    assert.deepEqual(bundle.hook, {entry:'pi/start.ts',skill_path:'skills/example/SKILL.md'});
    assert.deepEqual(Object.keys(bundle.files).sort(), ['package.json','pi/helper.ts','pi/start.ts','skills/example/SKILL.md','skills/example/reference.md']);
    await assert.rejects(copyPiSkill(root,'skills/example','example','pi/unrelated.ts'),/not declared/);
    await put('pi/start.ts',"import '../escape/../../outside.js'; export default () => {};");
    await assert.rejects(copyPiSkill(root,'skills/example','example','pi/start.ts'),/outside|unsafe/);
    await put('pi/start.ts',"import 'unreviewed-dep'; export default () => {};");
    await assert.rejects(copyPiSkill(root,'skills/example','example','pi/start.ts'),/external/);
    await put('pi/start.ts',"import './link.js'; export default () => {};");
    await symlink('/etc/passwd',join(root,'pi/link.js'));
    await assert.rejects(copyPiSkill(root,'skills/example','example','pi/start.ts'),/regular|symlink/);
  } finally { await rm(root,{recursive:true,force:true}); }
});
