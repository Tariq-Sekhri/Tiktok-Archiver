import type { Config, Preferences, Snapshot, Video } from "../ui/types";

// All fixtures are invented. No filesystem, native runtime, cookies, desktop
// bridge, remote video service, webhook, or installed-app state is accessed.
// Edit DEMO to change what the screenshots show.
const DEMO = {
  now: new Date("2026-10-12T14:00:00Z").getTime(),
  archiveDir: "D:\\Demo Archive",
  creators: [
    { name: "demo_trailnotes", videos: 14, schedule: "normal", theme: "mountain", title: "Ridge walk" },
    { name: "demo_kitchen", videos: 11, schedule: "daily", theme: "kitchen", title: "Weeknight noodles" },
    { name: "demo_makers", videos: 9, schedule: "normal", theme: "workshop", title: "Shelf build" },
    { name: "demo_citywalks", videos: 8, schedule: "normal", theme: "city", title: "Night market" },
    { name: "demo_garden", videos: 6, schedule: "weekly", theme: "garden", title: "Tomato update" },
    { name: "demo_studio", videos: 5, schedule: "daily", theme: "studio", title: "Ink sketch" },
  ],
  favorites: 7,
  pending: 4,
  failed: 3,
  missing: 1,
  destinations: [
    { id: "demo-destination-1", name: "Archive channel", sources: ["demo_trailnotes", "demo_kitchen", "favorite"] },
    { id: "demo-destination-2", name: "Highlights channel", sources: ["demo_makers", "demo_citywalks"] },
    { id: "demo-destination-3", name: "Studio channel", sources: ["demo_studio"] },
  ],
  notes: "Archive checklist\n\n- Review this week's new videos\n- Move demo_garden to the weekly schedule\n- Add a destination for favourites\n- Retry the three failed downloads tonight\n\nEverything on these screens is fictional demo data.",
};

export const isBrowserPreview = true;
export const isAppAvailable = () => true;
export const getVersion = async () => "2.0.0";
export const listen = async <T>(_event: string, _handler: (event: { payload: T }) => void) => () => {};
export const open = async (_options?: unknown) => DEMO.archiveDir;
export const confirm = async (_message: string, _options?: unknown) => false;
export const convertFileSrc = (_path: string) => "";

const resolutions = [{ width: 1080, height: 1920 }, { width: 720, height: 1280 }, { width: 1080, height: 1920 }, { width: 576, height: 1024 }];
const queue = DEMO.creators.flatMap((c) => Array.from({ length: c.videos }, (_, i) => ({ creator: c.name, i })))
  .sort((a, b) => a.i - b.i || a.creator.localeCompare(b.creator));
const tail = DEMO.pending + DEMO.failed + DEMO.missing;
const queued = new Map(Array.from({ length: tail }, (_, k) => [queue.length - 1 - k * 2,
  k < DEMO.pending ? "pending" : k < DEMO.pending + DEMO.failed ? "failed" : "missing"] as const));
const videos: Video[] = queue.map(({ creator, i }, index) => {
  const status = queued.get(index) ?? "downloaded";
  const downloaded = status === "downloaded";
  return {
    id: `742${1_318_406_274_515_093 + index * 9_731_337_113 + i * 104_729}`,
    creator,
    source: creator,
    favorite: index % Math.max(1, Math.floor(queue.length / DEMO.favorites)) === 2,
    url: `https://example.invalid/demo-video/${index + 1}`,
    status,
    resolution: downloaded ? resolutions[index % resolutions.length] : undefined,
    duration: 12 + ((index * 17) % 75),
    downloaded_at: downloaded ? new Date(DEMO.now - index * 47000 - (index % 3) * 9000).toISOString() : undefined,
    path: `demo-${index + 1}`,
    bytes: downloaded ? 2_400_000 + ((index * 3_731_000) % 21_000_000) : 0,
    failures: status === "failed" ? 2 + (index % 2) : 0,
    available: status !== "missing",
  };
});
const webhookUrl = (id: string) => `https://discord.com/api/webhooks/000000000000000000/${id}`;
const destinations = DEMO.destinations.map(({ id, name }) => ({ id, name, webhook_url: webhookUrl(id) }));
const config: Config = {
  accounts: DEMO.creators.map((c) => c.name),
  download_dir: DEMO.archiveDir,
  download_fav: true,
  poll_accounts: true,
  poll_interval_minutes: 5,
  download_providers: ["yt-dlp", "ttsave", "documentaves"],
  discord_max_upload_bytes: 25000000,
  discord_saved_webhooks_migrated: true,
  discord_saved_webhooks: destinations,
  discord_source_enabled: Object.fromEntries(DEMO.destinations.flatMap((d) => d.sources).map((s) => [s, true])),
  discord_uploads: DEMO.destinations.reduce<Config["discord_uploads"]>((uploads, d) => {
    for (const source of d.sources) (uploads[source] ??= []).push({ enabled: true, webhook_url: webhookUrl(d.id), nickname: d.name });
    return uploads;
  }, {}),
  tracking_schedules: [
    { id: "daily", name: "Daily", interval_minutes: 1440 },
    { id: "weekly", name: "Weekly", interval_minutes: 10080 },
  ],
  creator_schedules: Object.fromEntries(DEMO.creators.filter((c) => c.schedule !== "normal").map((c) => [c.name, c.schedule])),
};
const activityTime = (minutesAgo: number) => new Date(DEMO.now - minutesAgo * 60000).toISOString();
let state: Snapshot = {
  config,
  preferences: { setup_complete: true, watcher_enabled: true, close_to_tray: true, visible_browser: false, download_notifications: true },
  autostart: true,
  connected: true,
  chrome_available: true,
  data_dir: `${DEMO.archiveDir}\\.state`,
  videos,
  total_bytes: videos.reduce((sum, v) => sum + v.bytes, 0),
  worker_running: true,
  worker_mode: "watch",
  stopping: false,
  phase: "Waiting",
  next_run_at: new Date(Date.now() + 192000).toISOString(),
  avg_run_seconds: 46,
  last_run_seconds: 41,
  login_ready: true,
  last_success: activityTime(2),
  paused: false,
  activity: [
    { time: activityTime(3), level: "info", message: "poll cycle starting" },
    { time: activityTime(2), level: "info", message: `poll cycle succeeded: ${DEMO.creators.length} creators checked, ${DEMO.pending} videos queued elapsed_ms=41200` },
  ],
  uploads: {},
  health: {},
  creator_checks: Object.fromEntries(DEMO.creators.map((c, i) => [c.name, activityTime(2 + i * (c.schedule === "normal" ? 0 : 300))])),
};
let notes = DEMO.notes;

export async function invoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  let result: unknown;
  switch (command) {
    case "snapshot": result = structuredClone(state); break;
    case "get_notes": result = notes; break;
    case "save_notes": notes = String(args.text ?? ""); break;
    case "save_config": state.config = structuredClone(args.value as Config); break;
    case "save_preferences": state.preferences = structuredClone(args.value as Preferences); state.autostart = Boolean(args.autostart); break;
    case "get_config_yaml": result = JSON.stringify(state.config, null, 2); break;
    case "read_logs": result = state.activity.map((a) => `[${a.time}] ${a.message}`).join("\n"); break;
    case "check_update": case "update_status": result = { phase: "idle", version: null, notes: null, downloaded: 0, total: null, error: null }; break;
    case "engine_action":
      if (args.action === "pause") state.paused = true;
      if (args.action === "start" || args.action === "resume") state.paused = false;
      break;
    case "open_location": case "open_tiktok_url": case "sign_out": break;
    default: throw new Error(`The fictional demo does not implement ${command}.`);
  }
  return result as T;
}

const scenes: Record<string, { palette: string[]; art: (c: string[]) => string }> = {
  mountain: {
    palette: ["#98d9ce", "#417b85", "#24475c", "#fff7df"],
    art: ([, mid, dark, sun]) => `<circle cx="390" cy="205" r="85" fill="${sun}" opacity=".85"/><path d="M0 570L145 315L285 570L400 390L540 600V960H0Z" fill="${mid}"/><path d="M0 760L220 500L540 820V960H0Z" fill="${dark}"/><path d="M250 960Q170 770 315 630Q390 555 290 510" fill="none" stroke="#eee5cc" stroke-width="22" opacity=".5"/>`,
  },
  kitchen: {
    palette: ["#f3c98b", "#c4553b", "#5a2c2a", "#fff3dc"],
    art: ([, mid, dark, light]) => `<rect y="620" width="540" height="340" fill="${dark}"/><ellipse cx="270" cy="560" rx="200" ry="70" fill="${light}"/><path d="M80 560Q270 820 460 560Z" fill="${mid}"/><path d="M150 520Q210 470 250 520T350 520" fill="none" stroke="${dark}" stroke-width="10" opacity=".6"/><path d="M200 380Q180 330 210 290M270 370Q250 320 280 270M340 380Q320 330 350 290" fill="none" stroke="${light}" stroke-width="10" stroke-linecap="round" opacity=".7"/><rect x="380" y="250" width="12" height="320" rx="6" fill="${light}" transform="rotate(20 386 410)"/><rect x="410" y="250" width="12" height="320" rx="6" fill="${light}" transform="rotate(24 416 410)"/>`,
  },
  workshop: {
    palette: ["#c9b79c", "#8a5a36", "#3a2a22", "#efe2c9"],
    art: ([, mid, dark, light]) => `<rect y="700" width="540" height="260" fill="${dark}"/><rect x="90" y="260" width="360" height="40" fill="${mid}"/><rect x="90" y="420" width="360" height="40" fill="${mid}"/><rect x="90" y="580" width="360" height="40" fill="${mid}"/><rect x="90" y="260" width="30" height="440" fill="${dark}"/><rect x="420" y="260" width="30" height="440" fill="${dark}"/><rect x="150" y="350" width="50" height="70" fill="${light}"/><rect x="220" y="330" width="40" height="90" fill="#6f8f7a"/><circle cx="340" cy="530" r="40" fill="${light}"/>`,
  },
  city: {
    palette: ["#2b2d5c", "#e0748a", "#14152e", "#ffd88a"],
    art: ([, mid, dark, light]) => `<circle cx="140" cy="190" r="60" fill="${light}" opacity=".9"/><path d="M0 520H70V380H150V470H210V300H300V440H360V350H450V480H540V960H0Z" fill="${dark}"/>${Array.from({ length: 18 }, (_, i) => `<rect x="${30 + (i % 6) * 85}" y="${560 + Math.floor(i / 6) * 90}" width="34" height="44" fill="${i % 4 ? light : mid}" opacity=".85"/>`).join("")}<path d="M0 850H540" stroke="${mid}" stroke-width="10"/>`,
  },
  garden: {
    palette: ["#cfe8b8", "#4f8a4a", "#2c4a2a", "#e85c41"],
    art: ([, mid, dark, red]) => `<rect y="720" width="540" height="240" fill="#6b4a33"/><path d="M270 720V300" stroke="${dark}" stroke-width="16"/>${[340, 430, 520, 610].map((y, i) => `<ellipse cx="${i % 2 ? 340 : 200}" cy="${y}" rx="80" ry="34" fill="${mid}" transform="rotate(${i % 2 ? -25 : 25} ${i % 2 ? 340 : 200} ${y})"/>`).join("")}<circle cx="215" cy="470" r="38" fill="${red}"/><circle cx="330" cy="560" r="44" fill="${red}"/><circle cx="235" cy="640" r="34" fill="${red}"/>`,
  },
  studio: {
    palette: ["#ece6f6", "#7d6bd1", "#2f2650", "#f2b5c8"],
    art: ([, mid, dark, pink]) => `<rect x="70" y="220" width="400" height="520" rx="12" fill="#fff" transform="rotate(-4 270 480)"/><path d="M130 600Q200 360 280 520T420 360" fill="none" stroke="${dark}" stroke-width="14" stroke-linecap="round"/><circle cx="330" cy="330" r="60" fill="${pink}" opacity=".8"/><rect x="380" y="560" width="22" height="260" rx="10" fill="${mid}" transform="rotate(35 391 690)"/>`,
  },
};

export function demoPoster(path: string) {
  const index = Number(path.replace("demo-", "")) || 1;
  const video = videos[index - 1];
  const creator = DEMO.creators.find((c) => c.name === video?.creator) ?? DEMO.creators[0];
  const scene = scenes[creator.theme] ?? scenes.mountain;
  const [bg, , dark] = scene.palette;
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="540" height="960" viewBox="0 0 540 960"><rect width="540" height="960" fill="${bg}"/>${scene.art(scene.palette)}<rect y="800" width="540" height="160" fill="${dark}" opacity=".55"/><text x="36" y="870" fill="white" font-family="sans-serif" font-size="36" font-weight="bold">${creator.title}</text><text x="36" y="915" fill="white" font-family="sans-serif" font-size="21" opacity=".85">Part ${(index % 9) + 1}</text></svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}
