import { readFile, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const root = new URL("../", import.meta.url);
const files = ["package.json", "package-lock.json", "src-tauri/tauri.conf.json", "src-tauri/Cargo.toml", "src-tauri/Cargo.lock"];
const contents = new Map(await Promise.all(files.map(async (file) => [file, await readFile(new URL(file, root), "utf8")])));
const packageJson = JSON.parse(contents.get("package.json"));
const lock = JSON.parse(contents.get("package-lock.json"));
const tauri = JSON.parse(contents.get("src-tauri/tauri.conf.json"));
const cargoPattern = /(^\[package\]\r?\nname = "viewman"\r?\nversion = ")([^"]+)(")/m;
const lockPattern = /(^\[\[package\]\]\r?\nname = "viewman"\r?\nversion = ")([^"]+)(")/m;

function versions() {
  return {
    "package.json": packageJson.version,
    "package-lock.json": lock.version,
    'package-lock.json packages[""]': lock.packages?.[""]?.version,
    "src-tauri/tauri.conf.json": tauri.version,
    "src-tauri/Cargo.toml": contents.get("src-tauri/Cargo.toml").match(cargoPattern)?.[2],
    "src-tauri/Cargo.lock": contents.get("src-tauri/Cargo.lock").match(lockPattern)?.[2],
  };
}

const args = process.argv.slice(2);
const checking = args[0] === "--check";
const version = checking ? packageJson.version : args[0];
if ((checking ? args.length > 2 : args.length !== 1) || !/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version ?? "")) {
  throw new Error("Usage: node scripts/version.mjs <major.minor.patch> | --check [v<major.minor.patch>]");
}
const current = versions();
if (Object.values(current).some((value) => value === undefined)) {
  throw new Error("Cannot find all version fields; no files were changed.");
}

if (checking) {
  const mismatches = Object.entries(current).filter(([, value]) => value !== version);
  if (mismatches.length) throw new Error(`Version mismatch: ${JSON.stringify(current)}`);
  if (args[1] && args[1] !== `v${version}`) throw new Error(`Expected tag v${version}, received ${args[1]}`);
  const changelog = await readFile(new URL("CHANGELOG.md", root), "utf8");
  if (!changelog.includes(`## [${version}] - `)) throw new Error(`CHANGELOG.md is missing ${version}`);
  console.log(`All version fields match ${version}${args[1] ? ` (${args[1]})` : ""}; changelog entry found.`);
} else {
  packageJson.version = version;
  lock.version = version;
  lock.packages[""].version = version;
  tauri.version = version;
  const updated = new Map([
    ["package.json", `${JSON.stringify(packageJson, null, 2)}\n`],
    ["package-lock.json", `${JSON.stringify(lock, null, 2)}\n`],
    ["src-tauri/tauri.conf.json", `${JSON.stringify(tauri, null, 2)}\n`],
    ["src-tauri/Cargo.toml", contents.get("src-tauri/Cargo.toml").replace(cargoPattern, (_, before, _old, after) => `${before}${version}${after}`)],
    ["src-tauri/Cargo.lock", contents.get("src-tauri/Cargo.lock").replace(lockPattern, (_, before, _old, after) => `${before}${version}${after}`)],
  ]);
  for (const [file, content] of updated) {
    const original = contents.get(file);
    const normalized = content.replace(/\r\n/g, "\n");
    await writeFile(new URL(file, root), original.includes("\r\n") ? normalized.replace(/\n/g, "\r\n") : normalized);
  }
  console.log(`Set ${fileURLToPath(root)} to ${version}. Update CHANGELOG.md, then run npm run version:check.`);
}
