# Fictional screenshot demo

Run from the repository root:

```powershell
node node_modules/vite/bin/vite.js --config demo/vite.config.ts
```

Open `http://127.0.0.1:5321`. Build the standalone demo with:

```powershell
node node_modules/vite/bin/vite.js build --config demo/vite.config.ts
```

The demo reuses the current desktop UI but replaces its runtime module. Creators,
video records, thumbnails, notes, archive paths, schedules, and destinations are
fictional fixtures. Changes exist only in memory and reset on reload. External
connections are blocked by CSP. The installed desktop bridge is not imported,
started, read, or written. Real videos are not included or played.

Do not run the regular `--mode browser` preview for screenshots: it connects to
the installed app and exposes its real data.

## Screenshots

To change what the screenshots show, edit the `DEMO` object at the top of
`demo/runtime.ts` (creators, video counts, statuses, Discord destinations, notes).
Thumbnails are generated from each creator's `theme` and `title`.

Regenerate every screen (1440×900, demo badge hidden) with:

```powershell
node demo/screenshots.mjs                  # writes to demo/screenshots
node demo/screenshots.mjs C:\path\to\out   # or any folder
```

The script builds the demo, serves it on port 5321, captures each page with the
installed Chrome (`DEMO_BROWSER=msedge` to use Edge), and fails if the page makes
any request outside the demo server. Add pages or dialogs in its `shots` list.
