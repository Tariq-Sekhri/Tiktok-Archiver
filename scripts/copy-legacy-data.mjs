// One-time, local migration. Reads the live installation and never controls PM2.
import fs from "node:fs/promises";
import path from "node:path";
import crypto from "node:crypto";
import { createReadStream } from "node:fs";
import YAML from "yaml";
import { parseStateJson } from "./migration-json.mjs";

const [sourceArg, destinationArg] = process.argv.slice(2);
if (
  !sourceArg ||
  !destinationArg ||
  !path.isAbsolute(sourceArg) ||
  !path.isAbsolute(destinationArg)
)
  throw new Error("Pass absolute legacy and desktop data directories");
const source = path.resolve(sourceArg),
  destination = path.resolve(destinationArg);
if (
  destination === source ||
  destination.startsWith(source + path.sep) ||
  source.startsWith(destination + path.sep)
)
  throw new Error("The live and desktop data roots must be separate");
const hash = async (file) => {
  const digest = crypto.createHash("sha256");
  for await (const chunk of createReadStream(file)) digest.update(chunk);
  return digest.digest("hex");
};
const sourceConfigPath = path.join(source, "config.yaml");
const originalConfigHash = await hash(sourceConfigPath);
const originalExeHash = await hash(path.join(source, "Tiktok-Archiver.exe"));
const config = YAML.parse(await fs.readFile(sourceConfigPath, "utf8"));
const sourceArchive = path.resolve(source, config.download_dir);
const targetArchive = path.join(destination, "downloads");
if (process.argv.includes("--inventory")) {
  const inventory = async (dir) => {
    let files = 0,
      bytes = 0,
      videos = 0;
    for (const entry of await fs.readdir(dir, { withFileTypes: true })) {
      const file = path.join(dir, entry.name);
      if (entry.isSymbolicLink()) continue;
      if (entry.isDirectory()) {
        const nested = await inventory(file);
        files += nested.files;
        bytes += nested.bytes;
        videos += nested.videos;
      } else if (entry.isFile()) {
        files++;
        bytes += (await fs.stat(file)).size;
        if (entry.name.toLowerCase().endsWith(".mp4")) videos++;
      }
    }
    return { files, bytes, videos };
  };
  console.log(
    JSON.stringify({
      sourceArchive,
      archive: await inventory(sourceArchive),
      state: await inventory(path.join(source, "state")),
    }),
  );
  process.exit(0);
}
let files = 0,
  copiedBytes = 0,
  skipped = [],
  verifiedVideos = 0,
  totalVideoBytes = 0;
let progressTime = Date.now();
const pending = new Set();
let copyFailure;

async function copyTree(from, to, relative = "") {
  await fs.mkdir(to, { recursive: true });
  for (const entry of await fs.readdir(from, { withFileTypes: true })) {
    const input = path.join(from, entry.name),
      output = path.join(to, entry.name),
      label = path.join(relative, entry.name);
    if (entry.isSymbolicLink()) {
      skipped.push({ file: label, reason: "ephemeral profile link" });
      continue;
    }
    if (entry.isDirectory()) {
      await copyTree(input, output, label);
      continue;
    }
    if (!entry.isFile()) continue;
    const operation = copyOne(input, output, label, entry.name)
      .catch((error) => {
        copyFailure ??= error;
      })
      .finally(() => pending.delete(operation));
    pending.add(operation);
    if (pending.size >= 8) await Promise.race(pending);
    if (copyFailure) throw copyFailure;
  }
}
async function copyOne(input, output, label, name) {
  try {
    const meta = await fs.stat(input);
    let verified = false;
    try {
      await fs.copyFile(input, output, fs.constants.COPYFILE_EXCL);
    } catch (error) {
      if (error.code !== "EEXIST") throw error;
      if (
        (await fs.stat(output)).size !== meta.size ||
        (await hash(input)) !== (await hash(output))
      ) {
        if (!process.argv.includes("--resume"))
          throw new Error(
            `Desktop file already exists with different contents: ${label}`,
          );
        await fs.copyFile(input, output);
      } else verified = true;
    }
    if (name.toLowerCase().endsWith(".mp4")) {
      if (!verified && (await hash(input)) !== (await hash(output)))
        throw new Error(`Video verification failed: ${label}`);
      verifiedVideos++;
      totalVideoBytes += meta.size;
    }
    files++;
    copiedBytes += meta.size;
    if (Date.now() - progressTime > 10000) {
      console.log(
        `Copied ${files} files, ${(copiedBytes / 1e9).toFixed(2)} GB; verified ${verifiedVideos} videos`,
      );
      progressTime = Date.now();
    }
  } catch (error) {
    // In-use browser caches/locks have no archive records or login cookies.
    if (
      /\\(?:Cache|Code Cache|GPUCache|DawnCache|ShaderCache)\\|(?:^|\\)(?:LOCK|SingletonLock|SingletonCookie|SingletonSocket)$/.test(
        label,
      ) &&
      ["EPERM", "EBUSY", "EACCES", "ENOENT"].includes(error.code)
    ) {
      skipped.push({ file: label, reason: "active browser cache/lock" });
    } else {
      throw error;
    }
  }
}

await fs.mkdir(destination, { recursive: true });
console.log("Copying the archive into independent desktop storage…");
await copyTree(sourceArchive, targetArchive, "downloads");
await Promise.all(pending);
if (copyFailure) throw copyFailure;
console.log(
  "Copying persisted state, sessions, upload history, profiles, and logs…",
);
await copyTree(
  path.join(source, "state"),
  path.join(destination, "state"),
  "state",
);
await Promise.all(pending);
if (copyFailure) throw copyFailure;

config.accounts = (config.accounts ?? []).map(
  (name) => String(name).replace(/:false$/, "") + ":false",
);
config.download_dir = targetArchive;
config.download_fav = false;
config.poll_accounts = false;
for (const value of Object.values(config.discord_uploads ?? {}))
  for (const upload of Array.isArray(value) ? value : [value])
    upload.enabled = false;
await fs.writeFile(
  path.join(destination, "config.yaml"),
  YAML.stringify(config),
);
const trayPath = path.join(destination, "state", "tray_state.json");
const tray = JSON.parse(await fs.readFile(trayPath, "utf8").catch(() => "{}"));
tray.polling_enabled = false;
await fs.writeFile(trayPath, JSON.stringify(tray, null, 2));
await fs.writeFile(
  path.join(destination, "desktop.json"),
  JSON.stringify(
    {
      setup_complete: true,
      watcher_enabled: false,
      close_to_tray: true,
      visible_browser: false,
    },
    null,
    2,
  ),
);

const queuePath = path.join(destination, "state", "discord_uploads.json");
try {
  // TikTok IDs exceed JavaScript's integer precision. Preserve their exact JSON
  // number tokens while rebasing paths; the Rust engine still expects i64 IDs.
  const queue = parseStateJson(await fs.readFile(queuePath, "utf8"));
  for (const job of Object.values(queue)) {
    if (typeof job.path === "string") {
      const relative = path.relative(sourceArchive, job.path);
      if (!relative.startsWith("..") && !path.isAbsolute(relative))
        job.path = path.join(targetArchive, relative);
    }
  }
  await fs.writeFile(queuePath, JSON.stringify(queue, null, 2));
} catch (error) {
  if (error.code !== "ENOENT") throw error;
}
try {
  await fs.copyFile(
    new URL("../todo.md", import.meta.url),
    path.join(destination, "todo-notes.txt"),
    fs.constants.COPYFILE_EXCL,
  );
} catch (error) {
  if (error.code !== "EEXIST") throw error;
}

if (
  (await hash(sourceConfigPath)) !== originalConfigHash ||
  (await hash(path.join(source, "Tiktok-Archiver.exe"))) !== originalExeHash
)
  throw new Error(
    "Live config or executable changed during migration; inspect before using the copy",
  );
const report = {
  source,
  destination,
  sourceArchive,
  targetArchive,
  files,
  copiedBytes,
  verifiedVideos,
  totalVideoBytes,
  skipped,
  disabled: {
    creatorTracking: true,
    favorites: true,
    profilePolling: true,
    discordUploads: true,
    watcher: true,
  },
  sourceConfigUnchanged: true,
  sourceExecutableUnchanged: true,
  completedAt: new Date().toISOString(),
};
await fs.writeFile(
  path.join(destination, "migration-report.json"),
  JSON.stringify(report, null, 2),
);
console.log(
  JSON.stringify({
    files,
    copiedGB: (copiedBytes / 1e9).toFixed(2),
    verifiedVideos,
    skippedCacheFiles: skipped.length,
    allDesktopFeaturesDisabled: true,
    liveConfigAndExecutableUnchanged: true,
  }),
);
