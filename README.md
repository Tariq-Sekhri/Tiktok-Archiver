# TikTok Archiver desktop 2.0

Version **2.0.0** is a Windows Tauri desktop app around the existing Rust archiver,
with a React interface, tray controls, Windows startup, and local executable deployment.
Desktop development is on `main`; the original command-line archiver remains available.
Installing the desktop replaces the installed desktop executable while preserving
its app data. It does not deploy to or restart a legacy PM2 installation.

### Desktop development

Requires Windows, Google Chrome, Node.js, Rust, and the Tauri Windows prerequisites
(Visual Studio C++ build tools and WebView2).

```powershell
npm ci
.\start.ps1
# or: npm start
```

`npm start` runs alongside the installed app, like Time Tracker's dev build. Each
launch refreshes the `development/` data folder from the installed app's settings,
notes, and state through a consistent SQLite backup (or a legacy import), so
the copied config uses the real videos folder. Changes made in development are
replaced on the next launch. The development watcher doesn't start automatically
(Run now still downloads and uploads for real); development never changes the
Windows startup entry or starts the crash monitor.

Release locally after testing:

```powershell
npm run desktop:build
# Stop the installed desktop and workers, delete the old installed EXE and replace it without an EXE backup,
# then relaunch and verify it. Commit and push when requested.
```

GitHub Actions publishing and the in-app updater have been removed.
Deployment replaces the installed EXE locally while preserving app data.
Use `npm run tauri -- info` to inspect the toolchain.

For fast browser UI development, run `npm run dev:browser` and open
`http://localhost:1421`. The browser refreshes after UI changes finish compiling
and after `npm run build` finishes successfully.
This starts/connects the installed desktop with `--browser-dev`; the browser uses
its real archive, settings, notes, and watcher controls. UI-only edits need no Rust
rebuild. Backend edits ship through the release flow above.
The optional development bridge binds only to loopback, uses a per-process credential
kept out of the browser, and reuses native command validation and persistence.

### Browser and Tailscale access

The installed desktop serves the same interface at **http://localhost:1422**
(also **http://127.0.0.1:1422**), including archive video playback, settings,
notes, and runner controls. The UI is embedded in the EXE; no Node.js or Vite
server is needed for installed browser access. Phone layouts use bottom navigation,
larger touch controls, stacked forms, and a compact video grid.
Keep the desktop running, including
in the tray; its Windows startup setting starts the browser interface too.
Native folder pickers, Chrome login, and filesystem-opening actions run on the
Windows host. Remote browsers enter host filesystem paths when prompted.

To expose it within your connected tailnet using the same Serve approach as TMS:

```powershell
.\scripts\expose-tailscale.ps1
# Equivalent: tailscale serve --bg --yes --https=8443 http://127.0.0.1:1422
```

Open **https://<your-machine-tailnet-name>:8443** on a device connected to
Tailscale. The script prints the actual DNS address. Port 8443 is separate from
TMS's HTTPS port 443 and preserves its existing path mappings. The proxy target
uses explicit IPv4 loopback, so an IPv6 `localhost` resolution cannot break it.
Local browser access keeps working independently of Tailscale.

The listener binds only to IPv4 loopback. Remote access requires Tailscale Serve's
authenticated user identity header. Links from other apps can open the UI;
archive data and settings requests must use the same origin.
Access follows your tailnet permissions; people with access can manage this archive.
No public Funnel endpoint is configured. Serve's background mapping survives
restarts; disable only this listener with `tailscale serve --https=8443 off`.

### Desktop screens

- Setup: connect TikTok in Chrome, save the session with a button, select a folder,
  add creators, enable Favorites, and choose whether to start with Windows.
  Setup can be closed and reopened without signing in.
- Library: browse all videos, Favorites, pending, failed, and missing downloads;
  search and sort by date or creator name in either direction. Cards show resolution,
  duration when available, and download status. Play local MP4s in the built-in
  player, open the exact video in TMS, reveal files, or retry downloads. Paste a
  full TikTok video link to download a new video, or an archived ID to retry it.
  Page, search, filters, and sort order survive a browser reload through the URL.
- Creators: add usernames or profile links, pause/remove creators, and control
  profile polling and Favorites. Normal checks every run and uses bright green;
  custom schedules use a softer green and check only when due. Create, edit, and
  remove named schedules; removing one returns its creators to Normal. Failed
  profile checks remain due for the next run. Saved files remain when a creator
  is removed, and the quality-upgrade queue prioritizes actively tracked creators.
- Runner: sidebar controls show current run duration, a historical total estimate,
  last run duration, and the actual next-run countdown. Run now, pause/resume,
  or exit gracefully after the active check; detailed activity is in Advanced.
- Discord: multiple named destinations per creator or Favorites, source and
  destination switches, upload size, and persisted history. A source switch
  remembers each destination's setting. Changes autosave; the existing opt-in
  and one-attempt upload behavior is unchanged.
- Todo: a freeform scratchpad like Time Tracker's Notes screen. The current
  `todo.md` is copied into `todo-notes.txt` once when desktop notes are first opened.
  Notes autosave, flush before quitting, and keep the previous save on disk.
  There is no import feature; subsequent edits only affect the app's notes.
- Settings: reconnect/sign out, download folder, provider enable/order controls (yt-dlp,
  TTSave, Documentaves), Windows startup, close-to-tray,
  visible-browser troubleshooting, optional download-completion notifications,
  and a configurable wait between runs (1–60 minutes, default 5). Changes autosave
  and the wait setting applies to the next cooldown, including edits during a run.
  The sidebar version and refresh button provide signed in-app update checks.
- Advanced: validated YAML editing, provider selection/order, detailed logs,
  sanitized diagnostic export, exact-video retry, and Favorites cache recovery.

### Desktop data and startup

In Settings, enable **yt-dlp** under **Download providers** and use the arrows
to choose its priority. YAML accepts `download_providers: [yt-dlp, ttsave, documentaves]`.
Existing provider selections stay unchanged. On first use, a missing or outdated
yt-dlp is replaced with the current stable release after SHA256 verification in
that installation's state folder (TikTok requires version 2026.08.19 or newer).
It tries a disposable export of the saved TikTok cookies, then retries anonymously;
completed MP4s use the normal retry, hardlink, and Discord handling.

Desktop data lives in `%LOCALAPPDATA%/ca.sekhrit.tiktok-archiver/`; development
builds use a refreshed copy in its `development/` subfolder. Config, cookies, Chrome profile, archive
state, logs, preferences, and notes are separate from the legacy executable's files.
Existing PM2 settings and downloads are not automatically migrated or shared.
Keep each running installation's download folder separate.

Windows startup uses Tauri's autostart plugin with `--background`: after setup,
the window stays hidden in the tray while the watcher starts. The option is
enabled by default in the wizard and can be changed in Settings. No PM2 or
custom scheduled-task/startup script is needed for installed desktop operation.
`start.ps1` is only the development/build launcher.

For a requested one-time legacy copy, the development utility
`scripts/copy-legacy-data.mjs` copies the archive and state into a separate desktop
data directory, verifies MP4 hashes, preserves exact TikTok IDs, rebases upload
paths, and disables every creator, Favorites, profile polling, Discord uploads,
and the persisted watcher flag. It never changes the source executable/config
or controls PM2. Do not run it while the desktop destination is open.

Close the window to keep archiving. The tray menu opens the app, checks now,
pauses/resumes, or quits after the active check. Login and targeted recovery wait
for the current check so two workers cannot use the same browser/state concurrently.
Fatal engine exits are isolated from the GUI and recovery is bounded; errors remain
visible in Activity. Login cancellation closes its input so Chrome can shut down normally.

On Windows the desktop also launches an app-owned `--archiver-monitor` process,
which runs the embedded diagnostics watcher and its optional ProcDump observer.
The worker, Chrome/download tools, and WebView2 are descendants of the desktop;
the monitor is a separate descendant that intentionally survives desktop failure
to save exit codes, resource samples, Windows events, and available crash dumps.
Task Manager decides how these descendants are displayed; a Windows job controls
worker lifetime, not Task Manager grouping. An existing standalone crash monitor
retains ownership through its mutex until it is stopped during a requested
deployment/migration. Development diagnostics use a separate monitor mutex.

The core discovery, provider downloads, resolution metadata, retries, and Discord
logic remain in the original modules. Commented desktop-only hooks select data
paths, wake/stop between cycles, cancel interactive login on EOF, and route fatal
notifications to the GUI. The original command-line entry point remains available.

Desktop settings, preferences, cookies, notes, library metadata, schedules, and queues
live in `archiver.sqlite3` under the app data folder. Videos and browser profiles
remain files. SQLite is not encryption: don't share the database or legacy files. Export diagnostics omits configuration,
cookies, and browser profiles and removes configured webhook secrets from log text.

### SQLite migration and rollback

The first desktop launch imports the known JSON/YAML/text stores into SQLite in
one transaction. Invalid input aborts the import; no partial archive is activated.
Original files are retained byte-for-byte and are never written by the new desktop
or worker. Once imported, SQLite is authoritative; changes to legacy files are not
re-imported. Video and Story records occupy individual rows, and video saves merge
only the fields edited by that desktop/worker snapshot. No-op video saves do not
write. The GUI reads video records without retaining a second full working map.

Logs, crash evidence, browser profiles, downloaded media, and process-control files
stay outside the database. Keep the database and any `-wal`/`-shm` companions together
while running; use SQLite's backup API for live backups (as development does).
To roll back, stop the desktop, worker, and monitor completely, preserve the current
database, and restore the previous EXE. That EXE reads the untouched legacy snapshot;
changes made since migration remain in SQLite and need reconciliation before rollback.
Do not delete the legacy files until the migration has been accepted.

### Local desktop deployment

Run the migration and desktop tests, then test with `npm start`.
Use `npm run desktop:build` to create
`src-tauri/target/release/tiktok-archiver-desktop.exe` without an installer.
Stop all installed desktop, worker, and monitor processes and confirm they have exited.
Delete the old installed EXE and any `tiktok-archiver-desktop.exe.backup-*` files,
copy the new EXE into place, verify its hash matches the build, and relaunch.
Do not create or retain executable backups. Keep the data folder and
diagnostics intact. Verify the installed browser interface at port 1422.
GitHub Actions and automatic update checking/installing are disabled.

## Original command-line archiver
Minimal TikTok account watcher and downloader written in Rust (v2.0.0).
It watches configured TikTok accounts, keeps a JSON state of seen videos, and downloads missing videos through an authenticated Chrome session while logging activity to level-specific log files under `state/`.


### Requirements
- Rust toolchain (edition 2021)
- Google Chrome (used via `headless_chrome` for discovery, playback, and media-source capture)
- Windows (the app uses Windows process flags and shows native alerts on critical failure)

### Install from release
Existing command-line builds are available on the Releases page; pushes no longer build or publish executables. Download the latest `.exe` from the [Releases](https://github.com/Tariq-Sekhri/Tiktok-Archiver/releases) page, place `config.yaml` next to it, and run it directly. State files are created in a `state/` folder beside the executable.

### First‑time setup
1. **Build**
```bash
cargo build
```
2. **Choose accounts and (optionally) download directory**

`config.yaml` is created on first run. When using `cargo run`, it lives in the project root; when running a release binary, it lives next to the executable.

```bash
cargo run
```
```yaml
accounts:
  - some_username
download_dir: downloads
download_fav: false
```
- `accounts`: list of usernames to watch; append `:false` to temporarily disable one.
- `download_dir`: base directory where per‑user folders and videos are stored.
- `download_fav`: when `true`, also watch and download videos from the signed‑in account’s Favorites tab (see below).

### Discord uploads (optional, per creator)

Uploads use Discord incoming webhooks. In the desktop Discord page, click **Add
destination**, paste the URL, and choose a creator or **My Favorites**. Only added
destinations appear, and webhook URLs remain visible. Each source can have several
destinations, each with its own `enabled` flag (off by default). Desktop Discord
settings autosave after adding, editing, enabling, or removing destinations.
Create a webhook in the target channel and keep its URL in the ignored local
`config.yaml`; treat the URL as a secret. Several users may share one webhook,
or one user may post to several channels. Older single-destination settings still
load automatically; saving in the desktop writes destination lists.

```yaml
accounts:
  - example_creator
  - another_creator
download_dir: downloads
discord_max_upload_bytes: 10000000 # 10 MB cutoff
discord_uploads:
  example_creator:
    - enabled: false # set true to upload future completed downloads
      webhook_url: "https://discord.com/api/webhooks/WEBHOOK_ID/WEBHOOK_TOKEN"
    - enabled: false
      webhook_url: "https://discord.com/api/webhooks/SECOND_ID/SECOND_TOKEN"
  another_creator:
    - enabled: false
      webhook_url: "https://discord.com/api/webhooks/OTHER_ID/OTHER_TOKEN"
  favorite:
    - enabled: false # independent of creator uploads; requires download_fav: true
      webhook_url: "https://discord.com/api/webhooks/FAVORITES_ID/FAVORITES_TOKEN"
```

Newly completed profile downloads and linked copies are routed by the video's
creator username. Favorites use the separate `favorite` entry, allowing uploads
from any creator without enabling that creator individually. Existing archives are not automatically
backfilled. Posts contain only the video attachment, without a creator caption
or TikTok link. Files above the cutoff, or rejected as oversized by Discord, are skipped
without affecting the local archive.

Default/dev mode runs a separate upload worker. `state/discord_uploads.json`
persists queued jobs, attempts, confirmed message IDs, skipped files, and failures; it does
not store webhook tokens. Jobs resume after restart and pause when their creator
or destination is disabled. Removed destinations leave their pending jobs paused,
and editing a URL never redirects a queued job to a different channel.
Targeted `retry` mode queues completed videos for the next watcher
run. Profile/Favorites copies sharing a webhook and thread upload only once;
different destinations receive their own copy. Each video gets one upload attempt
per destination. Network errors, server errors, rate limits, and other failures
are recorded and never retried. Attempts are persisted before sending, so a crash
or lost confirmation cannot trigger a repeated upload after restart. A crash before
the request is sent can therefore leave a video unposted. Failed/skipped jobs are
not automatically requeued by config changes.

Changing a webhook does not backfill previously downloaded videos.
For a forum/media channel, target an existing thread by appending
`?thread_id=THREAD_ID` to its parent channel webhook URL.

On the very first run, if no TikTok cookies are present, the app will open a browser window and walk you through logging in, then save cookies into `state/saved_cookies.json`. You can always run:
```bash
cargo run login
```
later to explicitly trigger the login flow (for switching accounts or refreshing cookies).

### Favorites (`download_fav`)
Set `download_fav: true` in `config.yaml` to archive videos you have favorited on TikTok.

Favorites use the same browser session and cookies as the rest of the app. Each poll cycle opens the **profile of whichever account is signed in** (the one in `state/saved_cookies.json`), goes to that account’s **Favorites** tab, discovers new items, and downloads them to `<download_dir>/favs/<video_id>.mp4`. They are tracked separately from the `accounts` list under the `favorite` key in `seen_videos.json`.

To archive a different user’s favorites, run `cargo run login` while signed into that TikTok account so the saved cookies match.

### Running the watcher
Run the default mode (poll + download):
```bash
cargo run
```

Debug mode — visible browser window and verbose tracing to stderr:
```bash
cargo run dev
```

Each poll cycle:
- Launches a headless Chrome session (visible in `dev` mode) using saved cookies
- Optionally checks the signed‑in account’s Favorites tab, scrolling until no new video IDs appear
- Opens each pending Favorite one at a time, starts playback, captures TikTok's browser-provided media source, and verifies the MP4 before recording success
- Visits each tracked account’s profile, scrolls until no new video IDs appear, then downloads that profile's pending videos through the same signed-in browser session
- Appends newly discovered videos into `state/seen_videos.json`
- Downloads to `<download_dir>/<username>/<video_id>.mp4` (or `<download_dir>/favs/` for favorites), one video at a time with a delay between videos
- Waits 5 minutes in the command-line archiver, or the configured 1–60 minutes
  in the desktop, then repeats. Desktop custom schedules skip creators until due.

Each completed file is written as a partial file, checked for a valid MP4 container, then moved into place. Failed downloads retain durable retry state and are paused after the configured failure threshold.

Valid videos are saved regardless of resolution. Their actual width and height are persisted in `state/seen_videos.json`, so future quality comparisons can use any threshold without migrating stored quality labels.

While the desktop watcher is running, videos with a shorter edge below 1080 pixels are eligible for provider checks every hour. Per-video check times survive restarts in `state/quality_checks.json`. Checks run after normal polling in bounded batches, so an overdue backlog may take several polls. Older files without dimensions are measured gradually. A verified higher-resolution MP4 replaces every local copy while preserving download dates and status. Failed or lower-resolution responses leave the current files intact. Upgrades never enqueue Discord uploads. The compact `state/archiver.log` records each replacement's video ID, old and new dimensions, and provider, plus a summary of each check batch.

Chrome chooses an available debugging port automatically. Before launching a session, the archiver removes leftover Chrome processes using that exact archiver profile; discovery and provider profiles are recovered separately. A failed launch gets one cleanup/retry. Browser failures end the current cycle before other scans or quality upgrades, and cleanup verifies that the owned processes actually exited.

The desktop shows a persistent health banner with error details through cooldowns and restarts. Ten consecutive failed checks escalate to a critical warning; automatic retries continue without a blocking worker popup. Choose **OK, resume** in the banner to reset the consecutive count to zero and restart checking immediately. The previous failure remains in the support log, and new failures start a new streak. A successful full check also clears the warning. A deeper scan that times out after reading a valid viewport retains that result and schedules reconciliation again.

### Running in the background and diagnosing exits

The app runs as the installed Tauri desktop, with its own archiver worker. Enable
Windows startup in Settings and leave the app in the tray. PM2 is not used for
the desktop app.

`scripts/watch-desktop.ps1` monitors the installed desktop from a separate process:

```powershell
.\scripts\watch-desktop.ps1 -Background
```

It adopts an existing installed desktop or launches it, records every observed
exit code, and restarts abnormal exits with a delay capped at 60 seconds. A clean
exit is respected; the monitor waits for the next manual launch. Only one monitor
runs per Windows session. It does not replace or build the executable.

Diagnostics are local under
`%LOCALAPPDATA%\ca.sekhrit.tiktok-archiver\diagnostics`: `lifecycle.jsonl`,
`latest-exit.json`, desktop stdout/stderr, saved Windows Application crash events,
and memory/handle/thread samples every 30 seconds. JSONL files rotate at 10 MiB.
Microsoft-signed `procdump64.exe` in `diagnostics\tools` enables native crash dumps
under `diagnostics\dumps` using unhandled-exception capture. Download it from
[Microsoft Sysinternals](https://learn.microsoft.com/en-us/sysinternals/downloads/procdump).
Dumps and diagnostics stay outside the repository.

The installed crash monitor can be registered separately in the per-user Windows
Run key as `TikTok Archiver Crash Monitor`, invoking the local copy of this script
with `-Background`. It coexists with Tauri's desktop startup registration by
adopting the desktop process. A worker message saying "Desktop app closed" means
its stdin pipe closed; inspect Windows crash events and the monitor's exit code
before deciding that the user intentionally exited.

### State files
All persistent state lives under `state/` (project root when using `cargo run`, or beside the executable for release builds):

- `saved_cookies.json`: TikTok cookies captured during login
- `seen_videos.json`: per‑account (and `favorite`) lists of discovered videos and download status
- `poll_health.json`: persisted failure count, recovery/blocked status, latest error, and alert state
- `creator_checks.json`: desktop timestamps of successful creator checks
- `quality_checks.json`: persisted per-video quality-check deadlines
- `tiktok_profile/`: persistent Chrome profile used for signed-in discovery
- `public_downloader_profile/`: separate Chrome profile used for provider downloads
- `archiver.log` / `archiver.YYYY-MM-DD.log`: operational, error, and critical logs, one file per day for the last week
- `diagnostic.log`: detailed diagnostics when running in dev or targeted-retry mode

Logs rotate daily: `archiver.log` holds today, earlier days are kept as `archiver.YYYY-MM-DD.log` for 7 days. Critical records are synced before alerting or exit; logging failures are sent to stderr instead of being silently discarded.

### Troubleshooting
- If you see messages about missing cookies or config, follow the printed instructions in the terminal and rerun `cargo run login` or fix `config.yaml`.
- If a browser download fails, check `state/archiver.log`, run `cargo run dev` to watch the post load, and refresh the saved login with `cargo run login` if needed.
- If polls keep failing, inspect the in-app warning and `state/poll_health.json` / `state/archiver.log` for the last error.
- For browser or login issues, try `cargo run dev` to watch what Chrome is doing, or `cargo run login` to refresh cookies.
