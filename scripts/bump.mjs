// Bumps every desktop version field in one step, like Time Tracker's bump.
// Usage: npm run bump -- <major|ma|minor|mi|patch|p>
import { readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const types = { major: "major", ma: "major", minor: "minor", mi: "minor", patch: "patch", p: "patch" };
const type = types[process.argv[2]?.toLowerCase()];
if (!type) {
  console.error("Usage: npm run bump -- <major|ma|minor|mi|patch|p>");
  process.exit(1);
}

const read = (file) => readFileSync(join(root, file), "utf8");
const current = JSON.parse(read("package.json")).version;
const match = /^(\d+)\.(\d+)\.(\d+)$/.exec(current);
if (!match) throw new Error(`package.json has an invalid version: ${current}`);
const [major, minor, patch] = match.slice(1).map(Number);
const next = type === "major" ? `${major + 1}.0.0` : type === "minor" ? `${major}.${minor + 1}.0` : `${major}.${minor}.${patch + 1}`;

// Each edit replaces exactly one version field. Matching the current version
// (not any version) catches files that drifted out of sync.
const field = (pattern) => (text, file) => {
  const matches = text.match(new RegExp(pattern.source, `${pattern.flags.replace("g", "")}g`)) ?? [];
  if (matches.length !== 1) throw new Error(`${file}: expected one version ${current} field, found ${matches.length}`);
  return text.replace(pattern, `$1${next}$2`);
};
const v = current.replaceAll(".", "\\.");
const json = new RegExp(`^(  "version": ")${v}(")`, "m");
// Only the root package entry of the lockfile; dependencies may share the version.
const lockRoot = new RegExp(`("packages": \\{\\s*"": \\{\\s*"name": "tiktok-archiver-desktop",\\s*"version": ")${v}(")`);
const toml = new RegExp(`^(version = ")${v}(")`, "m");
const crate = (name) => new RegExp(`(name = "${name}"\\r?\\nversion = ")${v}(")`);

const edits = [
  ["package.json", [field(json)]],
  ["package-lock.json", [field(json), field(lockRoot)]],
  ["src-tauri/tauri.conf.json", [field(json)]],
  ["src-tauri/Cargo.toml", [field(toml)]],
  ["Cargo.toml", [field(toml)]],
  // The desktop crate and the engine crate it embeds share the app version.
  ["src-tauri/Cargo.lock", [field(crate("tiktok-archiver-desktop")), field(crate("Tiktok-Archiver"))]],
  ["Cargo.lock", [field(crate("Tiktok-Archiver"))]],
];

// Validate every file before writing so a failure leaves no partial bump.
const results = edits.map(([file, steps]) => [file, steps.reduce((text, step) => step(text, file), read(file))]);
for (const [file, text] of results) writeFileSync(join(root, file), text);

console.log(`Bumped ${current} -> ${next} (${type})`);
for (const [file] of results) console.log(`  ${file}`);
console.log("Commit and push to main to publish it as an in-app update.");
