import { resolve, join } from "node:path";
import { spawnSync } from "node:child_process";

const root = resolve(import.meta.dirname, "..");
// Local deployment needs only the EXE; there is no updater channel or installer.
const result = spawnSync(
  process.execPath,
  [join(root, "node_modules", "@tauri-apps", "cli", "tauri.js"),
    "build", "--no-bundle", ...process.argv.slice(2)],
  { cwd: root, env: process.env, stdio: "inherit" },
);
if (result.error) throw result.error;
process.exit(result.status ?? 1);
