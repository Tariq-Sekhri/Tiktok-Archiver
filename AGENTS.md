# Desktop 2.0 development

- This app runs as the installed Tauri desktop app, not under PM2. Diagnose its desktop/worker processes, desktop logs, and Windows crash events.
- Never automatically replace the installed executable. Deployment requires an explicit user request. Relaunching the installed app is allowed when the user requests it.
- Keep existing discovery, download, retry, and Discord behavior. Comment any necessary changes to existing Rust core files and explain why the desktop needs them.
- Prefer Tauri APIs/plugins for desktop integration (tray, startup, dialogs, opener, single instance).
- Keep desktop development data separate from installed desktop configuration and state.
- Unexpected desktop exits must leave durable diagnostic evidence (exit code, stderr, Windows crash events, and a crash dump where possible); do not infer an intentional close from the worker's stdin EOF message.
- Never commit TikTok cookies, webhook URLs, local configuration, or generated installers.
