# Desktop 2.0 development

- This app runs as the installed Tauri desktop app, not under PM2. Diagnose its desktop/worker processes, desktop logs, and Windows crash events.
- After finishing changes, build and replace the installed desktop executable locally, then relaunch and verify it. Preserve app data and a backup of the previous executable. Stop the desktop and its workers before replacement; retain crash diagnostics.
- Release flow: validate locally with `npm run test:migration`, `npm run test:desktop`, and `npm start`; keep version 2.1.0 unless the user explicitly requests a version change, build with `npm run desktop:build`, replace the installed EXE, and verify the installed app. Commit and push when requested. There are no GitHub Actions build/release workflows or in-app updater; do not restore them.
- Keep existing discovery, download, retry, and Discord behavior. Comment any necessary changes to existing Rust core files and explain why the desktop needs them.
- Prefer Tauri APIs/plugins for desktop integration (tray, startup, dialogs, opener, single instance). Keep the Tauri single-instance plugin enabled for installed builds; subsequent launches must focus the existing desktop, not start another worker. Development remains isolated and may run alongside the installed app.
- Do not add or use a bump script or automatically change versions.
- Development (`npm start`) uses the `development/` data folder, refreshed from the installed app's settings and state on each launch; only the videos folder is shared. Never point development at the installed app's data folder.
- Unexpected desktop exits must leave durable diagnostic evidence (exit code, stderr, Windows crash events, and a crash dump where possible); do not infer an intentional close from the worker's stdin EOF message.
- Never commit TikTok cookies, webhook URLs, local configuration, or generated installers.
