import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { browserPreview, reloadBrowserAfterBuild } from "./scripts/browser-preview.mjs";
export default defineConfig(({ mode }) => ({
  plugins: [react(), reloadBrowserAfterBuild(), ...(mode === "browser" ? [browserPreview()] : [])],
  clearScreen: false,
  server: { host: "127.0.0.1", port: mode === "browser" ? 1421 : 1420, strictPort: true },
  envPrefix: ["VITE_", "TAURI_"],
}));
