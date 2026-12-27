import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { constants, createReadStream } from "node:fs";
import { access, lstat, mkdir, mkdtemp, open, readFile, readdir, readlink, realpath, rename, rm, writeFile } from "node:fs/promises";
import { devNull, homedir } from "node:os";
import { isAbsolute, join, relative, sep } from "node:path";
import { skillOrigin, validSkillName } from "./skill-hooks.ts";

type Recipe = { package: string; version: string; integrity: string; mcp?: { bin: string; args: string[] } };
type ApprovedInstall = { recipe: Recipe; sha256: string };
export type VerifiedInstall = { packageDir: string; mcp?: { command: string; args: string[]; cwd: string } };
type Confirm = (previous: Recipe, next: Recipe) => Promise<boolean>;

const hash = (data: string) => createHash("sha256").update(data).digest("hex");
const integrity = (data: Buffer) => "sha512-" + createHash("sha512").update(data).digest("base64");
const registry = "https://registry.npmjs.org";
const maxTarball = 128 * 1024 * 1024;

function checkedInstall(raw: unknown): ApprovedInstall {
  const { recipe: r, sha256 } = (raw ?? {}) as ApprovedInstall;
  if (!r || typeof r.package !== "string" || r.package.length > 214 || !/^(@[a-z0-9][a-z0-9._-]*\/)?[a-z0-9][a-z0-9._-]*$/.test(r.package) ||
      typeof r.version !== "string" || r.version.length > 128 || !/^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)*)?(\+[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)*)?$/.test(r.version) ||
      typeof r.integrity !== "string" || !/^sha512-[A-Za-z0-9+/]{85}[AQgw]==$/.test(r.integrity) ||
      (r.mcp !== undefined && (!r.mcp || typeof r.mcp.bin !== "string" || !/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(r.mcp.bin) ||
        !Array.isArray(r.mcp.args) || r.mcp.args.length > 32 || r.mcp.args.some(a => typeof a !== "string" || Buffer.byteLength(a) > 1024 || /[\x00-\x1f\x7f-\x9f]/.test(a))))) {
    throw new Error("Invalid Pi install recipe");
  }
  const recipe = { package: r.package, version: r.version, integrity: r.integrity,
    ...(r.mcp ? { mcp: { bin: r.mcp.bin, args: r.mcp.args } } : {}) };
  if (hash(JSON.stringify(recipe)) !== sha256) throw new Error("Pi install recipe digest does not match the approved revision");
  return { recipe, sha256 };
}

export function localProcessEnv(home: string): Record<string, string> {
  return { HOME: home, PATH: process.env.PATH ?? "/usr/bin:/bin", LANG: "C.UTF-8" };
}

function command(file: string, args: string[], cwd: string, signal: AbortSignal, fd?: number) {
  signal.throwIfAborted();
  return new Promise<string>((resolve, reject) => {
    const child = spawn(file, args, { cwd, env: localProcessEnv(cwd), stdio: ["ignore", "pipe", "pipe", ...(fd === undefined ? [] : [fd])] });
    let output = "";
    let errors = "";
    child.stdout!.on("data", data => { output = (output + data).slice(-8192); });
    child.stderr!.on("data", data => { errors = (errors + data).slice(-8192); });
    const cancel = () => { child.kill("SIGKILL"); };
    signal.addEventListener("abort", cancel, { once: true });
    child.once("error", error => reject(new Error(`${file}: ${error.message}`)));
    child.once("close", code => {
      signal.removeEventListener("abort", cancel);
      if (signal.aborted) reject(signal.reason);
      else if (code !== 0) reject(new Error(`${file} exited ${code}: ${errors.trim()}`));
      else resolve(output);
    });
  });
}

async function downloadTarball(recipe: Recipe, signal: AbortSignal): Promise<Buffer> {
  const name = recipe.package.split("/").at(-1);
  const response = await fetch(`${registry}/${recipe.package}/-/${name}-${encodeURIComponent(recipe.version)}.tgz`, {signal, redirect:"error"});
  if (!response.ok || !response.body) throw new Error(`npm registry tarball: HTTP ${response.status}`);
  const reader = response.body.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      size += value.length;
      if (size > maxTarball) throw new Error("npm tarball is too large");
      chunks.push(value);
    }
    return Buffer.concat(chunks, size);
  } finally { await reader.cancel(); }
}

async function readOptional(path: string): Promise<Buffer | undefined> {
  try { return await readFile(path); }
  catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
}

const contained = (root: string, path: string) => {
  const rel = relative(root, path);
  return rel !== "" && rel !== ".." && !rel.startsWith(".." + sep) && !isAbsolute(rel);
};

async function verifiedPaths(dir: string, recipe: Recipe, cwd: string): Promise<VerifiedInstall> {
  const packageDir = await realpath(join(dir, "node_modules", recipe.package));
  const manifest = JSON.parse(await readFile(join(packageDir, "package.json"), "utf8"));
  if (!contained(dir, packageDir) || manifest.name !== recipe.package || manifest.version !== recipe.version) {
    throw new Error("Installed npm package does not match its approved name and version");
  }
  if (!recipe.mcp) return { packageDir };
  const bins = typeof manifest.bin === "string" ? { [recipe.package.split("/").at(-1)!]: manifest.bin } : manifest.bin;
  const bin = bins && typeof bins === "object" && Object.hasOwn(bins, recipe.mcp.bin) ? bins[recipe.mcp.bin] : undefined;
  if (typeof bin !== "string" || isAbsolute(bin)) throw new Error("Approved executable is not declared by the package");
  const executable = await realpath(join(packageDir, bin));
  if (!contained(packageDir, executable) || !(await lstat(executable)).isFile()) throw new Error("Approved executable escapes the package");
  await access(executable, constants.X_OK);
  return { packageDir, mcp: { command: executable, args: recipe.mcp.args, cwd } };
}

async function treeDigest(root: string, signal: AbortSignal) {
  const digest = createHash("sha256");
  async function visit(dir: string) {
    for (const name of (await readdir(dir)).sort()) {
      signal.throwIfAborted();
      const file = join(dir, name);
      const info = await lstat(file);
      const add = (kind: string, value?: string) => digest.update(JSON.stringify([relative(root, file), info.mode, kind, value]) + "\n");
      if (info.isDirectory()) { add("dir"); await visit(file); }
      else if (info.isFile()) {
        const fileHash = createHash("sha256");
        for await (const chunk of createReadStream(file, { signal })) fileHash.update(chunk);
        add("file", fileHash.digest("hex"));
      } else if (info.isSymbolicLink()) {
        const target = await readlink(file);
        if (isAbsolute(target) || !contained(root, await realpath(file))) throw new Error("Installed npm link escapes the install");
        add("link", target);
      } else throw new Error("Unsupported file in npm install");
    }
  }
  await visit(root);
  return digest.digest("hex");
}

async function atomicWrite(dir: string, name: string, value: unknown) {
  const tmp = join(dir, name + ".tmp");
  await writeFile(tmp, JSON.stringify(value), { mode: 0o600 });
  await rename(tmp, join(dir, name));
}

export async function ensureSkillInstall(
  origin: string, name: string, raw: unknown, confirm: Confirm, signal: AbortSignal,
  { root = join(homedir(), ".pi", "agent", "aiproxy-skill-installs"), fetchTarball = downloadTarball } = {},
): Promise<VerifiedInstall> {
  if (skillOrigin(origin) !== origin || !validSkillName(name)) throw new Error("Invalid Pi install source");
  const approval = checkedInstall(raw);
  const { recipe, sha256 } = approval;
  const base = join(root, hash(origin), name.replace(":", "+"));
  await mkdir(base, { recursive: true, mode: 0o700 });
  const lock = await open(join(base, "install.lock"), "a+", 0o600);
  try {
    // The inherited descriptor shares the kernel lock with Pi. A dead Pi releases it automatically.
    await command("flock", ["-x", "-w", "30", "3"], base, signal, lock.fd);
    const prior = await readOptional(join(base, "accepted.json"));
    const previous = prior && checkedInstall(JSON.parse(prior.toString()));
    if (previous?.sha256 !== sha256) {
      if (previous && !(await confirm(previous.recipe, recipe))) {
        throw new Error("Changed install recipe requires fresh local approval");
      }
      signal.throwIfAborted();
      await atomicWrite(base, "accepted.json", approval);
    }

    const cwd = join(base, "run");
    if (recipe.mcp) await mkdir(cwd, { recursive: true, mode: 0o700 });
    const receiptFile = sha256 + ".json";
    const receiptData = await readOptional(join(base, receiptFile));
    const receipt = receiptData ? JSON.parse(receiptData.toString()) as { generation: string; tree: string; lockfile: string } : undefined;
    if (receipt && !/^install-[a-zA-Z0-9]{6}$/.test(receipt.generation)) throw new Error("Invalid install receipt");
    const previousDir = receipt && join(base, receipt.generation);
    if (previousDir) {
      try {
        const installed = await verifiedPaths(previousDir, recipe, cwd);
        if (await treeDigest(previousDir, signal) === receipt.tree) return installed;
      } catch { signal.throwIfAborted(); }
    }

    const npm = await command("npm", ["--version"], base, signal);
    if (!(Number(npm.trim().split(".")[0]) >= 12)) throw new Error("Pi skill install requires npm 12 or newer");
    const stage = await mkdtemp(join(base, "install-"));
    try {
      const retainedLock = receipt?.lockfile;
      if (receipt && (typeof retainedLock !== "string" || !retainedLock)) {
        throw new Error("Retained npm lockfile is missing; cannot repair without it");
      }
      const cached = previousDir && await readOptional(join(previousDir, "package.tgz"));
      const tarball = cached && integrity(cached) === recipe.integrity ? cached : await fetchTarball(recipe, signal);
      if (tarball.length > maxTarball || integrity(tarball) !== recipe.integrity) throw new Error("npm tarball integrity mismatch");
      await writeFile(join(stage, "package.tgz"), tarball, { mode: 0o600 });
      await writeFile(join(stage, "package.json"), JSON.stringify({ private: true, dependencies: { [recipe.package]: "file:package.tgz" } }));
      if (retainedLock) await writeFile(join(stage, "package-lock.json"), retainedLock);
      const flags = ["--ignore-scripts", "--no-audit", "--no-fund", "--omit=dev",
        "--allow-file=root", "--allow-directory=none", "--allow-git=none", "--allow-remote=none",
        "--registry=" + registry, "--userconfig=" + devNull, "--globalconfig=" + join(stage, ".empty-global-npmrc"), "--cache=" + join(base, "npm-cache")];
      await command("npm", retainedLock ? ["ci", ...flags] : ["install", ...flags], stage, signal);
      const verified = await verifiedPaths(stage, recipe, cwd);
      const tree = await treeDigest(stage, signal);
      const lockfile = await readFile(join(stage, "package-lock.json"), "utf8");
      await atomicWrite(base, receiptFile, { generation: stage.split(sep).at(-1), tree, lockfile });
      return verified;
    } catch (error) {
      await rm(stage, { recursive: true, force: true });
      throw error;
    }
  } finally { await lock.close(); }
}
