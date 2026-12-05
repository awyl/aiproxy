import ts from 'typescript';
import { isBuiltin } from 'node:module';
import { lstat, readFile } from 'node:fs/promises';
import { join, posix } from 'node:path';

const packagePath = (dir, file) => posix.join(dir, file);
const safe = path => typeof path === 'string' && path.length <= 512 &&
  path.split('/').every(p => /^[A-Za-z0-9_.-]{1,128}$/.test(p) && p !== '.' && p !== '..' && p.toLowerCase() !== '.git');
const moduleFile = /\.(?:[cm]?[jt]s)$/;

export async function fileAt(root, path) {
  if (!safe(path)) throw new Error('Unsafe Pi bundle path: '+path);
  let current = root;
  const parts = path.split('/');
  let stat;
  for (const [i, part] of parts.entries()) {
    current = join(current, part);
    try { stat = await lstat(current); }
    catch (error) { if (error.code === 'ENOENT' || error.code === 'ENOTDIR') return null; throw error; }
    if (i === parts.length-1 ? !stat.isFile() : !stat.isDirectory()) {
      throw new Error('Expected regular file or directory (no symlinks): '+path);
    }
  }
  if (stat.size > 512*1024) throw new Error('Pi bundle file is too large: '+path);
  const bytes = await readFile(current);
  if (bytes.length !== stat.size) throw new Error('Pi bundle file changed while reading.');
  return {bytes,executable:!!(stat.mode & 0o111)};
}

function ancestors(dir) {
  const chain = [dir];
  while (dir !== '.') { dir = posix.dirname(dir); chain.push(dir); }
  return chain;
}

export async function piEntries(root, skillDir) {
  for (const dir of ancestors(skillDir)) {
    const pkg = await fileAt(root, packagePath(dir,'package.json'));
    if (!pkg) continue;
    let pi;
    try { pi = JSON.parse(pkg.bytes.toString('utf8')).pi; }
    catch { continue; } // An unrelated package is not a Pi declaration.
    if (!pi?.extensions) continue;
    if (!Array.isArray(pi.skills)) continue;
    if (!pi.skills.some(raw => {
      if (typeof raw !== 'string' || posix.isAbsolute(raw)) return false;
      const prefix = packagePath(dir,posix.normalize(raw).replace(/\/$/,''));
      return prefix === '.' || prefix === skillDir || skillDir.startsWith(prefix+'/');
    })) continue;
    if (!Array.isArray(pi.extensions) || !pi.extensions.length || pi.extensions.length > 16) {
      throw new Error('Invalid Pi extensions declaration.');
    }
    return [...new Set(pi.extensions.map(raw => {
      if (typeof raw !== 'string' || posix.isAbsolute(raw) || !safe(raw.replace(/^\.\//,'')) || !moduleFile.test(raw)) {
        throw new Error('Unsupported Pi extension entry.');
      }
      return packagePath(dir,raw);
    }))];
  }
  return [];
}

function imports(path, bytes) {
  const source = ts.createSourceFile(path, bytes.toString('utf8'), ts.ScriptTarget.Latest, true);
  if (source.parseDiagnostics.length) throw new Error('Invalid Pi extension source: '+path);
  const names = [];
  const add = node => {
    if (!node || !ts.isStringLiteralLike(node)) throw new Error('Unsupported dynamic module dependency: '+path);
    names.push(node.text);
  };
  function visit(node) {
    if ((ts.isImportDeclaration(node) && !node.importClause?.isTypeOnly) ||
        (ts.isExportDeclaration(node) && !node.isTypeOnly)) {
      if (node.moduleSpecifier) add(node.moduleSpecifier);
    }
    if (ts.isImportEqualsDeclaration(node) && !node.isTypeOnly && ts.isExternalModuleReference(node.moduleReference)) add(node.moduleReference.expression);
    if (ts.isCallExpression(node) &&
        (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
         (ts.isIdentifier(node.expression) && node.expression.text === 'require'))) add(node.arguments[0]);
    ts.forEachChild(node, visit);
  }
  visit(source);
  return names;
}

async function dependency(root, from, name) {
  if (isBuiltin(name) || name === '@earendil-works/pi-coding-agent') return null;
  if (!name.startsWith('./') && !name.startsWith('../')) throw new Error('Unsupported external Pi dependency: '+name);
  const path=packagePath(posix.dirname(from),name);
  if (!safe(path)) throw new Error('Pi dependency outside repository or unsafe: '+name);
  const candidates = posix.extname(path) ? [path] : [
    ...['.js','.mjs','.cjs','.ts','.mts','.cts','.json'].map(ext=>path+ext),
    ...['.js','.mjs','.cjs','.ts','.mts','.cts','.json'].map(ext=>path+'/index'+ext),
  ];
  for (const candidate of candidates) {
    const info = await fileAt(root,candidate);
    if (info) return [candidate,info];
  }
  throw new Error('Missing Pi dependency '+name+' from '+from);
}

export async function copyPiSkill(root, skillDir, name, entry, collect) {
  if (!(await piEntries(root,skillDir)).includes(entry)) throw new Error('Pi extension entry is not declared for this skill.');
  const prefix = skillDir === '.' ? '' : skillDir+'/';
  // A root-level skill uses only its Markdown and the dependency closure, not the entire repository.
  const files = Object.create(null);
  let count = 0, total = 0;
  const keep = (path, info) => {
    if (Object.hasOwn(files,path)) return;
    total += info.bytes.length;
    if (++count > 128 || total > 2*1024*1024) throw new Error('Pi skill exceeds file count or size limit.');
    files[path] = {data:info.bytes.toString('base64'),executable:info.executable,blob:null};
  };
  const skill_path = prefix+'SKILL.md';
  const skill = await fileAt(root,skill_path);
  if (!skill) throw new Error('Missing SKILL.md for Pi skill.');
  keep(skill_path,skill);
  if (prefix) {
    for (const [path,file] of Object.entries(await collect(join(root,skillDir)))) {
      keep(prefix+path,{bytes:Buffer.from(file.data,'base64'),executable:file.executable});
    }
  }
  const scanned = new Set();
  async function visit(path, info) {
    if (scanned.has(path)) return;
    scanned.add(path);
    if (!info) throw new Error('Missing Pi extension entry: '+path);
    if (!moduleFile.test(path) && !path.endsWith('.json')) throw new Error('Unsupported Pi dependency file: '+path);
    keep(path,info);
    for (const dir of ancestors(posix.dirname(path))) {
      const pkgPath = packagePath(dir,'package.json'), pkg = await fileAt(root,pkgPath);
      if (pkg) keep(pkgPath,pkg);
    }
    if (moduleFile.test(path)) for (const name of imports(path,info.bytes)) {
      const item = await dependency(root,path,name);
      if (item) await visit(...item);
    }
  }
  await visit(entry,await fileAt(root,entry));
  return {name,files,hook:{entry,skill_path}};
}
