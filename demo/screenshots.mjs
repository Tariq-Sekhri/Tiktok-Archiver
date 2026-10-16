import { build, preview } from "vite";
import { chromium } from "playwright-core";
import { mkdir } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import path from "node:path";

const out = path.resolve(process.argv[2] ?? fileURLToPath(new URL("./screenshots", import.meta.url)));
const base = "http://127.0.0.1:5321/";
const shots = [
  { name: "library", url: "" },
  { name: "favorites", url: "?filter=favorites" },
  { name: "failed", url: "?filter=failed" },
  { name: "creators", url: "?page=creators" },
  { name: "schedules", url: "?page=creators", click: "button:has-text('Schedules')" },
  { name: "discord", url: "?page=discord", click: "button.dc-text-button:has-text('Expand all')" },
  { name: "todo", url: "?page=todo" },
  { name: "settings", url: "?page=settings" },
];

await mkdir(out, { recursive: true });
const configFile = fileURLToPath(new URL("./vite.config.ts", import.meta.url));
await build({ configFile, logLevel: "error" });
const server = await preview({ configFile, logLevel: "error", preview: { host: "127.0.0.1", port: 5321, strictPort: true } });
const browser = await chromium.launch({ channel: process.env.DEMO_BROWSER ?? "chrome" });
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, colorScheme: "dark" });
  page.on("request", (request) => {
    if (!request.url().startsWith(base) && !request.url().startsWith("data:")) throw new Error(`Unexpected request: ${request.url()}`);
  });
  for (const shot of shots) {
    await page.goto(base + shot.url, { waitUntil: "domcontentloaded" });
    await page.waitForSelector(".app-shell", { timeout: 60000 });
    await page.addStyleTag({ content: "body::after{display:none!important}" });
    if (shot.click) await page.locator(shot.click).first().click();
    await page.waitForTimeout(1200);
    await page.screenshot({ path: path.join(out, `${shot.name}.png`) });
    console.log(path.join(out, `${shot.name}.png`));
  }
} finally {
  await browser.close();
  await server.close();
  process.exit();
}
