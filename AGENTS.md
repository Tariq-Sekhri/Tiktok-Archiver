# Desktop 2.0 development

- Never automatically copy builds into the deployed PM2 app, replace its executable, or restart PM2. Deployment requires an explicit user request.
- Keep existing discovery, download, retry, and Discord behavior. Comment any necessary changes to existing Rust core files and explain why the desktop needs them.
- Prefer Tauri APIs/plugins for desktop integration (tray, startup, dialogs, opener, single instance).
- Keep desktop development data separate from legacy PM2 configuration and state.
- Never commit TikTok cookies, webhook URLs, local configuration, or generated installers.
