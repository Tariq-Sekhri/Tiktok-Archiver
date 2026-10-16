import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const runtime = fileURLToPath(new URL("./runtime.ts", import.meta.url));

// This configuration deliberately excludes browser-preview.mjs: the demo must
// never launch the installed desktop or access its authenticated control bridge.
export default defineConfig({
  root,
  plugins: [
    {
      name: "fictional-archive-demo",
      enforce: "pre",
      resolveId(source, importer) {
        if (source === "./runtime" && importer?.replace(/\\/g, "/").includes("/ui/")) return runtime;
      },
      transform(code, id) {
        if (!id.replace(/\\/g, "/").endsWith("/ui/App.tsx")) return;
        return 'import { demoPoster } from "/demo/runtime.ts";\n' + code.replace(
          /src=\{convertFileSrc\((v|player)\.path\)\}/g,
          'poster={demoPoster($1.path)} src={convertFileSrc($1.path)}',
        );
      },
      transformIndexHtml() {
        return [
          { tag: "meta", attrs: { "http-equiv": "Content-Security-Policy", content: "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self' data:; connect-src 'self' ws://127.0.0.1:5321 ws://localhost:5321; font-src 'self' data:; object-src 'none'; frame-src 'none'; form-action 'none'" }, injectTo: "head-prepend" },
          { tag: "style", children: 'body::after{content:"DEMO · FICTIONAL DATA";position:fixed;right:16px;bottom:12px;z-index:10000;padding:7px 11px;border:1px solid #746294;border-radius:8px;background:#191320;color:#d8c5ff;font:11px system-ui;letter-spacing:.08em;pointer-events:none}', injectTo: "head" },
        ];
      },
      configureServer(server) {
        server.middlewares.use((req, res, next) => {
          if (req.url?.startsWith("/__preview/")) {
            res.writeHead(403, { "Content-Type": "text/plain" });
            res.end("The fictional demo has no desktop connection.");
          } else next();
        });
      },
    },
    react(),
  ],
  server: { host: "127.0.0.1", port: 5321, strictPort: true },
  build: { outDir: "demo/dist", emptyOutDir: true },
});
