import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";

const root = resolve(import.meta.dirname, "..");
const env = { ...process.env };
const args = process.argv.slice(2);
const key = join(homedir(), ".tauri", "tiktok-archiver.key");
// Prefer this app's local key over a global key inherited from another project.
if (existsSync(key)) {
  const config = JSON.parse(
    readFileSync(join(root, "src-tauri", "tauri.conf.json")),
  );
  if (
    readFileSync(`${key}.pub`, "utf8").trim() !== config.plugins.updater.pubkey
  ) {
    throw new Error("Local signing key does not match the desktop public key.");
  }
  if (env.TAURI_SIGNING_PRIVATE_KEY !== key) {
    env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "";
  }
  env.TAURI_SIGNING_PRIVATE_KEY = key;
  env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ??= "";
}
if (!env.TAURI_SIGNING_PRIVATE_KEY && !args.includes("--config")) {
  console.log("No local signing key: building an unsigned review installer.");
  args.push("--config", "src-tauri/tauri.unsigned.conf.json");
}
const result = spawnSync(
  process.execPath,
  [
    join(root, "node_modules", "@tauri-apps", "cli", "tauri.js"),
    "build",
    ...args,
  ],
  { cwd: root, env, stdio: "inherit" },
);
if (result.error) throw result.error;
process.exit(result.status ?? 1);
