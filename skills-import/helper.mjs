import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { mkdtemp, readdir, lstat, readFile, rm } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveSource, installSkills } from 'skills';
import { fileAt, piEntries, copyPiSkill as copyPiBundle } from './pi-bundle.mjs';
export { piEntries };
export const copyPiSkill = (root, dir, name, entry) => copyPiBundle(root, dir, name, entry, collect);

const exec = promisify(execFile);
const sha = value => typeof value === 'string' && /^[a-f0-9]{40}$/i.test(value);
const slug = value => typeof value === 'string' && value !== '.' && value !== '..' && /^[A-Za-z0-9_.-]{1,128}$/.test(value);
const skillName = value => typeof value === 'string' && value.length <= 64 && /^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(value);
const folder = value => value === '.' || (typeof value === 'string' && value.length <= 512 && value.split('/').every(slug));

const trackedRef = value => value == null || (typeof value === 'string' && value.length <= 256 && value.split('/').every(slug));

export function validateRequest(input) {
  const match = typeof input.url === 'string' && input.url.match(/^https:\/\/github\.com\/([A-Za-z0-9_.-]+)\/([A-Za-z0-9_.-]+?)\/?$/);
  if (!match) throw new Error('Enter a public HTTPS GitHub repository URL, not a skill-folder URL.');
  const owner = match[1], repo = match[2].replace(/\.git$/, '');
  if (!slug(owner) || !slug(repo)) throw new Error('Invalid repository name.');
  const result = {...input, url: 'https://github.com/'+owner+'/'+repo};
  if (input.action === 'import') {
    if (!sha(input.commit) || !folder(input.path) || !skillName(input.name)) throw new Error('Invalid skill selection; use Find skills again.');
  } else if (input.action === 'update') {
    if (!folder(input.path) || !skillName(input.name) || !trackedRef(input.ref)) throw new Error('Invalid saved skill source.');
  } else if (input.action === 'group') {
    if ((input.commit != null && !sha(input.commit)) || !trackedRef(input.ref) || !Array.isArray(input.skills) ||
        !input.skills.length || input.skills.length > 256 || input.skills.some(s => !folder(s?.path) || !skillName(s.name))) {
      throw new Error('Invalid skill selection; use Find skills again.');
    }
    input.skills.forEach(validateOptions);
  } else if (input.action !== 'discover') throw new Error('Unknown importer action.');
  validateOptions(input);
  return result;
}

function validateOptions(input) {
  if (input.server != null && typeof input.server !== 'boolean') throw new Error('Invalid server import mode.');
  if (input.server && input.pi_entry != null) throw new Error('Choose either a server manifest or a Pi extension.');
  if (input.pi_entry != null && (!folder(input.pi_entry) || input.pi_entry === '.')) throw new Error('Invalid Pi extension selection.');
}

export function choices(skills) {
  return skills.flatMap(skill => [
    {name:skill.name, description:skill.description, path:skill.path},
    ...(skill.duplicates ?? []).map(path => ({name:skill.name,description:'Alternate folder with this skill name',path})),
  ]).filter(skill => folder(skill.path) && skillName(skill.name));
}

async function collect(root, prefix = '', state = {files:Object.create(null), total:0, count:0}) {
  for (const entry of await readdir(join(root,prefix), {withFileTypes:true})) {
    const path = prefix ? prefix+'/'+entry.name : entry.name;
    if (entry.isDirectory()) {
      await collect(root,path,state);
      continue;
    }
    if (!entry.isFile()) throw new Error('Skills must contain only regular files; symlinks are not supported.');
    const stat = await lstat(join(root,path));
    if (!stat.isFile() || stat.size > 512*1024) throw new Error('Skill file is too large or not regular.');
    if (state.count >= 128 || state.total + stat.size > 2*1024*1024) throw new Error('Skill exceeds file count or size limit.');
    const bytes = await readFile(join(root,path));
    if (bytes.length !== stat.size) throw new Error('Skill file changed while reading.');
    state.total += bytes.length;
    state.count++;
    state.files[path] = {data:bytes.toString('base64'), executable:!!(stat.mode & 0o111), blob:null};
  }
  return state.files;
}

export async function materialize(source, name, staging) {
  const dir = await mkdtemp(join(staging, 'copy-'));
  try {
    const result = await installSkills(source, {
      cwd:dir, skills:[name], agents:['universal'], mode:'copy',
      lockfile:false, telemetry:false, duplicates:'error', symlinks:'reject',
    });
    if (result.failed.length || result.skipped.length || result.installed.length !== 1) throw new Error(result.failed[0]?.message ?? 'Selected skill could not be copied.');
    const root = join(dir,'.agents','skills',name);
    if (result.installed[0].path !== root) throw new Error('Unexpected skill destination.');
    return {name,files:await collect(root)};
  } finally { await rm(dir,{recursive:true,force:true}); }
}

async function remoteCommit(url, ref) {
  // Resolve the moving ref once. Discovery and import then use the immutable SHA.
  const target = ref ? (sha(ref) ? null : ['refs/heads/'+ref,'refs/tags/'+ref,'refs/tags/'+ref+'^{}']) : ['HEAD'];
  if (target === null) return ref;
  const {stdout} = await exec('git', ['ls-remote',url,...target], {timeout:20000,maxBuffer:64*1024});
  const rows = stdout.trim().split('\n').map(line => line.split(/\s+/));
  const preferred = rows.find(row => row[1] === 'refs/heads/'+ref)
    ?? rows.find(row => row[1] === 'refs/tags/'+ref+'^{}')
    ?? rows.find(row => row[1] === 'refs/tags/'+ref)
    ?? rows.find(row => row[1] === 'HEAD');
  if (!preferred || !sha(preferred[0])) throw new Error('Repository or tracked ref was not found.');
  return preferred[0];
}

const npm = 'https://registry.npmjs.org';
const exactVersion = /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)*)?(\+[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)*)?$/;
const packageName = /^(@[a-z0-9][a-z0-9._-]*\/)?[a-z0-9][a-z0-9._-]*$/;
const binName = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/;

async function npmRelease(pkg, fetchRelease) {
  const url = npm+'/'+encodeURIComponent(pkg.identifier)+'/'+encodeURIComponent(pkg.version);
  const response = await fetchRelease(url,{redirect:'error',signal:AbortSignal.timeout(8000)});
  if (!response.ok || !response.body) throw new Error('npm release metadata is unavailable');
  const decoder = new TextDecoder('utf-8',{fatal:true});
  let size=0, json='';
  const reader=response.body.getReader();
  try {
    for (;;) {
      const {value,done}=await reader.read();
      if (done) break;
      size+=value.length;
      if (size>512*1024) throw new Error('npm release metadata is too large');
      json+=decoder.decode(value,{stream:true});
    }
    json+=decoder.decode();
  } finally { await reader.cancel(); }
  const release=JSON.parse(json), base=pkg.identifier.split('/').at(-1);
  const integrity=release.dist?.integrity;
  if (release.name!==pkg.identifier || release.version!==pkg.version ||
      typeof integrity!=='string' || !/^sha512-[A-Za-z0-9+/]{85}[AQgw]==$/.test(integrity)) {
    throw new Error('npm release does not provide matching SHA-512 integrity');
  }
  const bins = typeof release.bin==='string' ? {[base]:release.bin} : release.bin;
  const entries=Object.entries(bins ?? {});
  if (!entries.length || entries.some(([name,path])=>!binName.test(name) || typeof path!=='string' || !path) ||
      new Set(entries.map(([,path])=>path)).size!==1) throw new Error('npm release does not declare one unambiguous executable');
  const bin=entries.find(([name])=>name===base)?.[0] ?? entries[0][0];
  return {package:pkg.identifier,version:pkg.version,integrity,mcp:{bin,args:(pkg.packageArguments ?? []).map(arg=>arg.value)}};
}

export async function serverImport(root, skills, fetchRelease=fetch) {
  try {
    const file=await fileAt(root,'server.json');
    if (!file) return {};
    const manifest=JSON.parse(file.bytes.toString('utf8'));
    const name=typeof manifest.name==='string' && manifest.name.split('/').at(-1);
    if (!skillName(name)) throw new Error('invalid server name');
    const packages=(Array.isArray(manifest.packages) ? manifest.packages : []).filter(p=>
      p?.registryType==='npm' && (p.registryBaseUrl===undefined || p.registryBaseUrl===npm) &&
      p.transport?.type==='stdio' && (p.runtimeHint===undefined || p.runtimeHint==='npx') &&
      typeof p.identifier==='string' && p.identifier.length<=214 && packageName.test(p.identifier) &&
      typeof p.version==='string' && p.version.length<=128 && exactVersion.test(p.version) &&
      [p.runtimeArguments,p.environmentVariables].every(v=>v===undefined || (Array.isArray(v) && !v.length)) &&
      (p.packageArguments===undefined || (Array.isArray(p.packageArguments) && p.packageArguments.length<=32 &&
        p.packageArguments.every(a=>a?.type==='positional' && typeof a.value==='string' && !/[{}\x00-\x1f\x7f-\x9f]/.test(a.value) &&
          Buffer.byteLength(a.value)<=1024 && !a.variables && !a.isRepeated))));
    if (packages.length!==1) throw new Error('expected one supported pinned npm/stdio package');
    let skill=skills.find(s=>s.name===name && s.path==='skills/'+name);
    if (!skill) {
      for (const path of ['.cursor-plugin/plugin.json','.claude-plugin/plugin.json']) {
        const plugin=await fileAt(root,path);
        if (!plugin) continue;
        const declaration=JSON.parse(plugin.bytes.toString('utf8'));
        const directory=typeof declaration.skills==='string' && declaration.skills.replace(/^\.\//,'').replace(/\/$/,'');
        if (declaration.name!==name || !folder(directory) || directory==='.') continue;
        const advertised=skills.filter(s=>s.path.startsWith(directory+'/'));
        if (advertised.length===1) {skill=advertised[0]; break;}
      }
    }
    skill ??= skills.length===1 ? skills[0] : undefined;
    const recipe=await npmRelease(packages[0],fetchRelease);
    return {server:{name:skill?.name ?? name,path:skill?.path,recipe}};
  } catch (error) {
    return {server_warning:'Could not use server.json: '+error.message.slice(0,240)};
  }
}

export async function pluginName(root) {
  const named = value => typeof value?.name==='string' && value.name && value.name.length<=128 ? value.name : undefined;
  const read = async file => {
    try {return JSON.parse((await fileAt(root,'.claude-plugin/'+file)).bytes.toString('utf8'));}
    catch {return undefined;}
  };
  const plugins = (await read('marketplace.json'))?.plugins;
  return named(await read('plugin.json')) ?? (Array.isArray(plugins) && plugins.length===1 ? named(plugins[0]) : undefined);
}

async function copySelected(root, skills, {server,server_warning}, input) {
  if (input.server && (!server || server.name!==input.name || (server.path ?? '.')!==input.path)) {
    throw new Error(server_warning ?? 'Server manifest selection changed; look up the repository again.');
  }
  const matched = input.server || (server?.name===input.name && server.path && !input.pi_entry);
  if (input.server && !server.path) {
    const skill='---\nname: '+input.name+'\ndescription: Local MCP server from '+server.recipe.package+'\n---\n\nUse the local MCP tools for '+input.name+'.\n';
    return {name:input.name,files:{'SKILL.md':{data:Buffer.from(skill).toString('base64'),executable:false}},recipe:server.recipe};
  }
  if (input.pi_entry) return copyPiSkill(root,input.path,input.name,input.pi_entry);
  if (!skills.some(s=>s.path===input.path && s.name===input.name)) throw new Error('Selected skill was not found at the chosen folder.');
  const selected=await resolveSource(join(root,input.path));
  try {
    return {...await materialize(selected,input.name,process.cwd()),...(matched && {recipe:server.recipe})};
  } finally {await selected.dispose();}
}

export async function copyGroup(root, skills, members) {
  const metadata = members.every(member=>member.server===false) ? {} : await serverImport(root,skills);
  const copied = [];
  for (const member of members) {
    try { copied.push(await copySelected(root,skills,member.server===false ? {} : metadata,member)); }
    catch (error) { throw new Error(member.name+': '+error.message); }
  }
  return copied;
}

export async function run(input) {
  input = validateRequest(input);
  const commit = (input.action === 'import' || input.action === 'group') && input.commit || await remoteCommit(input.url,input.ref);
  if (input.action === 'discover' || input.action === 'group' || input.pi_entry || input.server || (input.action==='update' && input.server==null)) {
    // The skills SDK does not expose the checkout path. Resolve skills against a single pinned tree
    // so package discovery and the selected Markdown/code cannot come from different revisions.
    const root = await mkdtemp(join(process.cwd(),'repo-'));
    const git = (...args) => exec('git',args,{cwd:root,timeout:90000,maxBuffer:1024*1024});
    try {
      await git('init','--quiet');
      await git('fetch','--quiet','--depth','1','--no-tags',input.url,commit);
      await git('checkout','--quiet','--detach','FETCH_HEAD');
      if ((await git('rev-parse','HEAD')).stdout.trim() !== commit) throw new Error('Repository commit did not match the requested snapshot.');
      const discovered = await resolveSource(root,{fullDepth:true});
      try {
        const skills = choices(discovered.skills);
        if (skills.length > 256) throw new Error('Repository contains too many skills.');
        if (input.action === 'group') return {skills:(await copyGroup(root,skills,input.skills)).map(skill=>({...skill,commit}))};
        const metadata = input.server===false ? {} : await serverImport(root,skills);
        const {server,server_warning} = metadata;
        if (input.action === 'discover') {
          if (!skills.length && !server && !server_warning) throw new Error('Repository contains no supported skills.');
          if (!server) for (const skill of skills) {
            const entries = await piEntries(root,skill.path);
            if (entries.length) skill.pi_entries = entries;
          }
          return {commit,skills,plugin:await pluginName(root),...metadata};
        }
        return {...await copySelected(root,skills,metadata,input),commit};
      } finally {await discovered.dispose();}
    } finally {await rm(root,{recursive:true,force:true});}
  }
  const url = input.path === '.' ? input.url : input.url+'/tree/'+commit+'/'+input.path;
  const source = await resolveSource(url, {ref:commit, fullDepth:input.action === 'discover'});
  try {
    if (source.source.commit !== commit) throw new Error('Repository commit did not match the requested snapshot.');
    const actual = source.skills.find(skill => skill.name === input.name);
    if (!actual || (actual.path !== input.path && actual.path !== '.')) throw new Error('Selected skill was not found at the chosen folder.');
    return {...await materialize(source,input.name,process.cwd()), commit};
  } finally {await source.dispose();}
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    let body = '';
    for await (const chunk of process.stdin) {
      body += chunk;
      if (body.length > 512*1024) throw new Error('Importer request is too large.');
    }
    console.log(JSON.stringify(await run(JSON.parse(body))));
  } catch (error) {
    console.log(JSON.stringify({error:error.message ?? 'Skill import failed.'}));
    process.exitCode = 1;
  }
}
