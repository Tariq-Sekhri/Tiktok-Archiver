# Desktop 2.0 development

- This app runs as the installed Tauri desktop app, not under PM2. Diagnose its desktop/worker processes, desktop logs, and Windows crash events.
- Never build or replace the installed executable, even when asked: refuse and point to the release flow below. Relaunching the installed app is allowed when the user requests it.
- Release flow: test with `npm start`, run `npm run bump -- <major|minor|patch>`, commit, and push `main`. The "Publish signed desktop update" workflow publishes the bumped version to the `desktop-latest` channel, and the installed app updates itself.
- Keep existing discovery, download, retry, and Discord behavior. Comment any necessary changes to existing Rust core files and explain why the desktop needs them.
- Prefer Tauri APIs/plugins for desktop integration (tray, startup, dialogs, opener, single instance).
- Development (`npm start`) uses the `development/` data folder, refreshed from the installed app's settings and state on each launch; only the videos folder is shared. Never point development at the installed app's data folder.
- Unexpected desktop exits must leave durable diagnostic evidence (exit code, stderr, Windows crash events, and a crash dump where possible); do not infer an intentional close from the worker's stdin EOF message.
- Never commit TikTok cookies, webhook URLs, local configuration, or generated installers.
