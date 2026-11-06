import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { invoke, convertFileSrc, isAppAvailable, isBrowserPreview, listen, getVersion, open, confirm } from "./runtime";
import {
  Archive,
  ArrowDown,
  ArrowDownToLine,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  CircleHelp,
  Clock,
  Download,
  ExternalLink,
  FileText,
  FolderOpen,
  Heart,
  Images,
  LayoutGrid,
  LoaderCircle,
  MessageCircle,
  MoreHorizontal,
  Pencil,
  Pause,
  Play,
  Lock,
  Plus,
  Power,
  RefreshCw,
  Search,
  Settings2,
  ShieldCheck,
  SlidersHorizontal,
  Trash2,
  Users,
  X,
} from "lucide-react";
import type { Config, Preferences, Snapshot, Story, StoryCheck, TrackingSchedule, Video } from "./types";
import { runTiming } from "./runTiming";
import Todo from "./Todo";
import { OptimisticSettings, changedFields } from "./optimisticSettings";
import { pick, readUrlParams, writeUrlParams } from "./urlState";
import icon from "../assets/tta-tray-icon.svg";

type Page =
  "Library" | "Creators" | "Discord" | "Todo" | "Settings";
const nav = [
  { name: "Library", icon: LayoutGrid },
  { name: "Creators", icon: Users },
  { name: "Discord", icon: MessageCircle },
  { name: "Todo", icon: FileText },
  { name: "Settings", icon: Settings2 },
] as const;
const pageFromUrl = (): Page =>
  nav.find(({ name }) => name.toLowerCase() === readUrlParams().get("page")?.toLowerCase())?.name ?? "Library";
const searchFromUrl = () => readUrlParams().get("q") ?? "";
const bytes = (n: number) =>
  n >= 1e9
    ? `${(n / 1e9).toFixed(1)} GB`
    : n >= 1e6
      ? `${(n / 1e6).toFixed(1)} MB`
      : `${Math.round(n / 1e3)} KB`;
const date = (value?: string) =>
  value
    ? new Date(value).toLocaleString([], {
        month: "short",
        day: "numeric",
        hour: "numeric",
        minute: "2-digit",
      })
    : "No completed check yet";
const runDuration = (seconds: number) => {
  const total = Math.max(0, Math.floor(seconds));
  const minutes = Math.floor(total / 60);
  const remainder = total % 60;
  return `${minutes ? `${minutes} min ` : ""}${remainder} ${remainder === 1 ? "second" : "seconds"}`;
};
// Gaps longer than this are idle time (cooldowns, pauses, app closed), not
// one item's start-to-finish flow, so they are excluded from the average.
const MAX_ITEM_GAP_SECONDS = 15 * 60;
const RECENT_ITEM_SAMPLES = 50;
// Mirrors MAX_DOWNLOAD_FAILURES in src/db/video.rs: the engine stops retrying
// a video after this many failed attempts.
const MAX_DOWNLOAD_FAILURES = 5;
function PendingStats({ videos }: { videos: Video[] }) {
  const queued = videos.filter((v) => v.status === "pending").length;
  const failed = videos.filter((v) => v.status === "failed");
  const unavailable = failed.filter((v) => !v.available).length;
  const gaveUp = failed.filter((v) => v.available && (v.failures ?? 0) >= MAX_DOWNLOAD_FAILURES).length;
  const retrying = failed.length - unavailable - gaveUp;
  const pending = queued + retrying;
  const times = [...new Set(videos
    .filter((v) => v.status === "downloaded" && v.downloaded_at)
    .map((v) => `${v.id}|${v.downloaded_at}`))]
    .map((key) => Date.parse(key.split("|")[1].replace(" ", "T")))
    .filter(Number.isFinite)
    .sort((a, b) => a - b);
  const now = Date.now();
  const gaps: number[] = [];
  const recentGaps: number[] = [];
  for (let i = times.length - 1; i > 0 && gaps.length < RECENT_ITEM_SAMPLES; i--) {
    const gap = (times[i] - times[i - 1]) / 1000;
    if (gap > 0 && gap <= MAX_ITEM_GAP_SECONDS) {
      gaps.push(gap);
      if (now - times[i - 1] <= 3600_000) recentGaps.push(gap);
    }
  }
  // Prefer the last hour so a change in download speed shows up right away
  // instead of being blended with slower history.
  const samples = recentGaps.length >= 5 ? recentGaps : gaps;
  const average = samples.length ? samples.reduce((sum, gap) => sum + gap, 0) / samples.length : undefined;
  const lastHour = times.filter((time) => now - time <= 3600_000).length;
  const last = times.at(-1);
  // With work left but nothing finished for an hour, an average-based ETA
  // would be fiction; say it is stalled instead.
  const stalled = pending > 0 && lastHour === 0;
  const remaining = average === undefined || stalled ? undefined : average * pending;
  const hours = remaining === undefined ? 0 : Math.floor(remaining / 3600);
  const minutes = remaining === undefined ? 0 : Math.round((remaining % 3600) / 60);
  const estimate = pending === 0 ? "All caught up" : stalled ? "Stalled" : remaining === undefined ? "n/a" : `${hours ? `${hours} h ` : ""}${minutes} min`;
  return <dl className="pending-stats" aria-label="Pending download estimate">
    <div><dt>Queued</dt><dd title="Not downloaded yet">{queued.toLocaleString()}</dd></div>
    <div><dt>Retrying</dt><dd title={`Failed fewer than ${MAX_DOWNLOAD_FAILURES} times; tried again next check`}>{retrying.toLocaleString()}</dd></div>
    <div><dt>Gave up</dt><dd title={`Failed ${MAX_DOWNLOAD_FAILURES} times; no longer retried. See the Failed tab`}>{gaveUp.toLocaleString()}</dd></div>
    <div><dt>Unavailable</dt><dd title="Deleted or private on TikTok; not retried. See the Failed tab">{unavailable.toLocaleString()}</dd></div>
    <div><dt>Avg per item</dt><dd title={`Start-to-finish time per video, from the last ${samples.length} completions`}>{average === undefined ? "n/a" : runDuration(average)}</dd></div>
    <div><dt>Est. remaining</dt><dd title={stalled ? "Videos are waiting but none finished in the last hour" : undefined}>{estimate}</dd></div>
    <div><dt>Est. finish</dt><dd>{remaining === undefined || pending === 0 ? "n/a" : new Date(now + remaining * 1000).toLocaleString([], { weekday: "short", hour: "numeric", minute: "2-digit" })}</dd></div>
    <div><dt>Done last hour</dt><dd>{lastHour.toLocaleString()}</dd></div>
    <div><dt>Last completed</dt><dd>{last === undefined ? "n/a" : new Date(last).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}</dd></div>
  </dl>;
}
const DEFAULT_WAIT_MINUTES = 5;
const creatorFrom = (value: string) =>
  value
    .trim()
    .replace(/^https:\/\/(www\.)?tiktok\.com\/@/, "")
    .split(/[/?#]/)[0]
    .replace(/^@/, "");
function Toggle({
  checked,
  onChange,
  label,
  description,
  disabled = false,
  switchOnly = false,
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  label: string;
  description?: string;
  disabled?: boolean;
  switchOnly?: boolean;
}) {
  return (
    <label className="toggle-row">
      {!switchOnly && <span>
        <strong>{label}</strong>
        {description && <small>{description}</small>}
      </span>}
      <input
        type="checkbox"
        role="switch"
        aria-label={label}
        checked={checked}
        disabled={disabled}
        onChange={(e) => onChange(e.target.checked)}
      />
      <span className="switch" aria-hidden="true" />
    </label>
  );
}
function Empty({
  title,
  description,
  children,
}: {
  title: string;
  description: string;
  children?: ReactNode;
}) {
  return (
    <div className="empty">
      <Archive size={32} />
      <h3>{title}</h3>
      <p>{description}</p>
      {children}
    </div>
  );
}
function Section({
  title,
  description,
  action,
  children,
}: {
  title: string;
  description?: string;
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="panel">
      <div className={`section-title${action ? " with-action" : ""}`}>
        <div>
          <h2>{title}</h2>
          {description && <p>{description}</p>}
        </div>
        {action}
      </div>
      {children}
    </section>
  );
}
function AppVersion() {
  const [version, setVersion] = useState("");
  useEffect(() => {
    void getVersion()
      .then(setVersion)
      .catch(() => {});
  }, []);
  return <>{version}</>;
}
function ArchiveSummary({ data }: { data: Snapshot }) {
  const downloaded = data.videos.filter((video) => video.status === "downloaded");
  const stats = [
    ["Saved videos", downloaded.length.toLocaleString()],
    ["Tracked creators", data.config.accounts.filter((account) => !account.endsWith(":false")).length.toLocaleString()],
    ["TikTok Favorites", downloaded.filter((video) => video.favorite).length.toLocaleString()],
    ["Archive size", bytes(data.total_bytes)],
  ];
  return <dl className="archive-summary" aria-label="About your archive">
    {stats.map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value}</dd></div>)}
  </dl>;
}
export default function App() {
  const [data, setData] = useState<Snapshot>();
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const [page, setPage] = useState<Page>(pageFromUrl);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [connectionError, setConnectionError] = useState("");
  const [player, setPlayer] = useState<Video>();
  const [showSetup, setShowSetup] = useState(false);
  const [search, setSearch] = useState(searchFromUrl);
  const [setupDismissed, setSetupDismissed] = useState(false);
  const flushNotes = useRef<() => Promise<void>>(async () => {});
  // Settings edits render immediately and persist in order in the background,
  // so switches never wait on (or get disabled by) a save round trip.
  const [settings] = useState(() => new OptimisticSettings<Snapshot>(setData));
  // Each page change gets its own history entry with a fresh query, so
  // page-specific state (library sort/filters) starts clean as on remount.
  const navigate = (next: Page, nextSearch = search) => {
    setSearch(nextSearch);
    if (next === page) return;
    writeUrlParams(
      { page: next === "Library" ? null : next.toLowerCase(), q: nextSearch.trim() ? nextSearch : null },
      { push: true, reset: true },
    );
    setPage(next);
  };
  useEffect(() => {
    writeUrlParams({ q: search.trim() ? search : null });
  }, [search]);
  useEffect(() => {
    const restore = () => {
      setPage(pageFromUrl());
      setSearch(searchFromUrl());
    };
    window.addEventListener("popstate", restore);
    return () => window.removeEventListener("popstate", restore);
  }, []);
  // One snapshot at a time: if a request is slow, the 3-second timer must not
  // stack new ones behind it (each held a backend thread until it finished).
  const refreshing = useRef(false);
  const refresh = useCallback(async () => {
    if (refreshing.current) return;
    refreshing.current = true;
    try {
      await settings.refresh(() => invoke<Snapshot>("snapshot"));
      setConnectionError("");
    } catch (e) {
      setConnectionError(String(e));
    } finally {
      refreshing.current = false;
    }
  }, [settings]);
  const persistConfig = async (value: Snapshot) => {
    await invoke("save_config", { value: value.config });
    // The browser preview proxies to the installed desktop, which may be an
    // older build that silently drops settings it does not know yet.
    if (!isBrowserPreview) return;
    const saved = await invoke<Snapshot>("snapshot");
    const dropped = Object.keys(value.config).filter((key) => !(key in saved.config));
    if (dropped.length)
      throw new Error(
        `The running desktop app is older than this preview and did not save: ${dropped.join(", ")}. Install the new desktop build to use these settings.`,
      );
  };
  useEffect(() => {
    if (!isAppAvailable()) return;
    const onMutationError = (event: Event) => setError((event as CustomEvent<string>).detail);
    window.addEventListener("archiver-ui-error", onMutationError);
    void refresh();
    const timer = setInterval(() => void refresh(), 3000);
    const listeners = [
      listen("archiver-refresh", () => void refresh()),
      listen<string>("archiver-error", (e) => setError(e.payload)),
      listen("archiver-request-quit", () => {
        void flushNotes
          .current()
          .then(() => invoke("engine_action", { action: "quit", ids: [] }))
          .catch((e) => setError(String(e)));
      }),
    ];
    return () => {
      window.removeEventListener("archiver-ui-error", onMutationError);
      clearInterval(timer);
      listeners.forEach((p) => void p.then((unlisten) => unlisten()));
    };
  }, [refresh]);
  const task = async (fn: () => Promise<unknown>, message?: string) => {
    setBusy(true);
    setError("");
    try {
      await fn();
      // Archive snapshots can be slow; controls unlock when the action ends.
      void refresh();
      if (message) setNotice(message);
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };
  const action = async (action: string, ids: string[] = []) => {
    const parsedId = ids[0]?.match(/(?:\/video\/)?(\d{15,})/)?.[1];
    const targetIds = new Set(action === "download-video" ? [parsedId] : ids);
    const patch = (s: Snapshot): Snapshot => {
      if (["retry", "download-video", "recheck-favorites"].includes(action)) return { ...s,
        pending_mode: s.worker_running && ["watch", "dev"].includes(s.worker_mode ?? "") && action !== "recheck-favorites"
          ? undefined : action === "download-video" ? "retry" : action,
        stopping: s.worker_running && action === "recheck-favorites",
        videos: s.videos.map((v) => targetIds.has(v.id) && v.status !== "downloaded"
          ? { ...v, status: "pending", failures: 0, available: true, confirmed_unavailable: false } : v),
      };
      if (action === "confirm-unavailable") return { ...s,
        videos: s.videos.map((v) => targetIds.has(v.id) ? { ...v, confirmed_unavailable: true, available: false } : v),
      };
      if (action === "pause") return { ...s, paused: true, worker_running: false, stopping: false,
        preferences: { ...s.preferences, watcher_enabled: false } };
      if (["resume", "start", "restart", "check", "acknowledge-error"].includes(action)) return { ...s, paused: false,
        ...(action === "acknowledge-error" ? { health: {}, last_error: undefined } : {}),
        worker_running: true, stopping: false, next_run_at: undefined, pending_mode: undefined,
        preferences: { ...s.preferences, watcher_enabled: true }, phase: "Starting the archiver" };
      if (action === "quit") return { ...s, quitting: true, worker_running: false };
      if (action === "login") return { ...s, pending_mode: "login", stopping: s.worker_running, phase: "Opening TikTok sign-in" };
      if (action === "finish-login") return { ...s, login_ready: false, phase: "Saving TikTok session" };
      if (action === "cancel-login") return { ...s, login_ready: false, stopping: true, phase: "Cancelling sign-in" };
      if (action === "stop") return { ...s, stopping: s.worker_running, pending_mode: undefined,
        preferences: { ...s.preferences, watcher_enabled: false } };
      return s;
    };
    setError("");
    try {
      await settings.save(patch, async () => {
        if (action === "quit") await flushNotes.current();
        await invoke("engine_action", { action, ids });
      });
      void refresh();
      return true;
    } catch (error) {
      setError(String(error));
      void refresh();
      return false;
    }
  };
  const saveConfig = async (config: Config) => {
    if (!data) return;
    // Apply only the fields this edit changed so queued edits compose.
    const changes = changedFields(data.config, config);
    setError("");
    try {
      await settings.save((s) => ({ ...s, config: { ...s.config, ...changes } }), persistConfig);
    } catch (e) {
      setError(String(e));
    }
    void refresh();
  };
  const saveDiscordConfig = async (value: Config) => {
    try {
      // Patch only Discord fields so changes made on another page are
      // preserved when Discord's debounce finishes.
      await settings.save((s) => ({ ...s, config: {
        ...s.config,
        discord_uploads: value.discord_uploads,
        discord_source_enabled: value.discord_source_enabled,
        discord_saved_webhooks: value.discord_saved_webhooks,
        discord_saved_webhooks_migrated: value.discord_saved_webhooks_migrated,
        discord_max_upload_bytes: value.discord_max_upload_bytes,
      } }), persistConfig);
      void refresh();
    } catch (error) {
      setError("Could not save Discord changes. Return to Discord to retry.");
      throw error;
    }
  };
  const openLocation = async (kind: string, video?: Video) => {
    // Opening a browser/player/folder does not mutate the archive or lock UI.
    try {
      if (kind === "tiktok" && video) {
        await invoke("open_tiktok_url", { url: video.url });
        return;
      }
      await invoke("open_location", {
        kind,
        id: video?.id ?? null,
        source: video?.source ?? null,
      });
    } catch (error) {
      setError(String(error));
    }
  };
  useEffect(() => {
    if (notice) {
      const timer = setTimeout(() => setNotice(""), 6500);
      return () => clearTimeout(timer);
    }
  }, [notice]);
  useEffect(() => {
    if (!error) return;
    const timer = setTimeout(() => setError(""), 8000);
    return () => clearTimeout(timer);
  }, [error]);
  if (!isAppAvailable())
    return (
      <div className="standalone">
        <img src={icon} />
        <h1>TikTok Archiver</h1>
        <p>
          This is a desktop app. Launch it with <code>npm start</code> to use
          your local archive.
        </p>
        <p>
          The web preview has no connection to your TikTok session or files.
        </p>
      </div>
    );
  if (!data)
    return (
      <div className="standalone">
        <img src={icon} />
        <h1>Opening your archive</h1>
        {connectionError ? (
          <>
            <p role="alert">{connectionError}</p>
            <button onClick={() => void refresh()}>Try again</button>
          </>
        ) : (
          <LoaderCircle className="spin" />
        )}
      </div>
    );
  const savePreferences = async (preferences: Preferences, autostart: boolean) => {
    setError("");
    try {
      const changes = changedFields(data.preferences, preferences);
      await settings.save(
        (s) => ({ ...s, preferences: { ...s.preferences, ...changes }, autostart }),
        (s) => invoke("save_preferences", { value: s.preferences, autostart: s.autostart }),
      );
    } catch (e) {
      setError(String(e));
    }
    void refresh();
  };
  const timing = runTiming(data);
  const nextRun = timing.nextRunAt ? new Date(timing.nextRunAt) : undefined;
  const remaining = nextRun ? Math.max(0, Math.ceil((nextRun.getTime() - now) / 1000)) : 0;
  const waiting = data.worker_running && (!!nextRun ||
    (["watch", "dev"].includes(data.worker_mode) && !timing.startedAt && timing.completed));
  const elapsed = timing.startedAt ? Math.max(0, (now - new Date(timing.startedAt).getTime()) / 1000) : undefined;
  const health = data.health;
  const healthLabel = health.status === "attention" ? "Action required"
    : (health.consecutive_failures ?? 0) >= 10 ? "Critical check failure"
    : undefined;
  const runnerState = data.quitting
    ? "Exiting"
    : data.stopping
      ? "Finishing current run"
      : data.paused
        ? "Paused"
      : healthLabel
        ? healthLabel
      : data.worker_running && !["watch", "dev"].includes(data.worker_mode)
        ? data.phase
        : waiting
          ? !nextRun || remaining > 0 ? "Waiting" : "Starting next run"
          : data.worker_running
            ? data.worker_mode === "watch" || data.worker_mode === "dev" ? "Running" : data.phase
            : "Stopped";
  return (
    <>
      <div className="app-shell">
        <aside className="sidebar">
          <div className="brand">
            <img src={icon} alt="" />
            <div>
              TikTok Archiver
            </div>
          </div>
          <nav>
            {nav.map(({ name, icon: Icon }) => (
              <button
                key={name}
                className={page === name ? "nav-item active" : "nav-item"}
                onClick={() => navigate(name)}
              >
                <Icon size={19} />
                {name}
              </button>
            ))}
          </nav>
          <div className="sidebar-controls">
            <div className={`header-status${healthLabel ? " unhealthy" : ""}`} role="status">
              <strong>{runnerState}</strong>
              {data.worker_running && !waiting && !healthLabel && ["watch", "dev"].includes(data.worker_mode) && (
                <span className="runner-schedule runner-timing">
                  <span aria-label="Current run duration">{elapsed === undefined ? "n/a" : runDuration(elapsed)}</span>
                  <span title="Estimated total duration based on previous completed runs">Est. total {timing.average === undefined ? "n/a" : runDuration(Math.round(timing.average))}</span>
                </span>
              )}
              {waiting && health.status !== "attention" && !data.paused && !data.stopping && !data.quitting && (
                <span className="runner-schedule runner-waiting">
                  <span aria-label="Time until next run">{Math.floor(remaining / 60)}:{String(remaining % 60).padStart(2, "0")}</span>
                  <time dateTime={timing.nextRunAt} title="Next run time">{nextRun ? nextRun.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) : "n/a"}</time>
                </span>
              )}
              {data.pending_mode && (
                <small>Next operation: {data.pending_mode}</small>
              )}
            </div>
            <div className="top-actions">
              <div className="archiver-controls" aria-label="Archiver controls">
                <button
                  className="primary"
                  disabled={busy || !data.connected || data.stopping || data.quitting || !!data.pending_mode || (data.worker_running && !waiting)}
                  onClick={() => void action("check")}
                >
                  <RefreshCw size={16} /> Run now
                </button>
                <button
                  disabled={busy || !data.connected || data.quitting}
                  onClick={() => void action(data.paused ? "resume" : "pause")}
                >
                  {data.paused ? <Play size={16} /> : <Pause size={16} />}
                  {data.paused ? "Resume" : "Pause"}
                </button>
                <button
                  disabled={busy || !data.connected || data.quitting}
                  title="Stop the current run and restart immediately"
                  onClick={() => void action("restart")}
                >
                  <RefreshCw size={16} /> Restart
                </button>
                <button
                  disabled={busy || data.quitting}
                  title="Save notes, stop the current run, and exit immediately"
                  onClick={() => void action("quit")}
                >
                  <Power size={16} /> Exit app
                </button>
              </div>
            </div>
          </div>
          <div className="sidebar-bottom">
            {!data.preferences.setup_complete && <button
              className="text-button help-link"
              onClick={() => setShowSetup(true)}
            >
              <CircleHelp size={16} />
              Setup guide <ChevronRight size={15} />
            </button>}
          </div>
        </aside>
        <main>
          <div className={`content${page === "Library" ? " library-content" : ""}`}>
            {(error || connectionError) && (
              <div className="alert error error-toast" role="alert">
                <span>{error || connectionError}</span>
                <button
                  aria-label="Dismiss error"
                  onClick={() => {
                    setError("");
                    setConnectionError("");
                  }}
                >
                  <X size={16} />
                </button>
              </div>
            )}
            {notice && (
              <div className="alert success" role="status">
                <Check size={17} />
                {notice}
              </div>
            )}
            {healthLabel ? (
              <div className={`alert ${health.status === "recovering" ? "warning" : "error"} health-alert`} role="alert">
                <div>
                  <strong>{healthLabel}.</strong> {health.message}
                  {!!health.consecutive_failures && <p>{health.consecutive_failures} consecutive failed check{health.consecutive_failures === 1 ? "" : "s"}
                    {health.streak_started_at && <> · Since {new Date(health.streak_started_at).toLocaleString()}</>}
                  </p>}
                  {health.last_error && <details><summary>Error details</summary><pre>{health.last_error}</pre></details>}
                  <p>Reset the failure count to 0 and restart checking. New failures will be reported again.</p>
                  <button disabled={busy || data.stopping || data.quitting}
                    onClick={() => void task(() => action("acknowledge-error"))}>
                    <Check size={16} /> OK, resume
                  </button>
                </div>
              </div>
            ) : data.last_error && (
              <div className="alert warning" role="alert">
                <span>
                  <strong>The archiver needs a look.</strong> {data.last_error}
                </span>
              </div>
            )}
            {data.stopping && (
              <div className="alert">
                <LoaderCircle size={16} className="spin" />
                The current check is finishing. Your next operation will begin
                afterward.
              </div>
            )}
            {page === "Library" && (
              <>
                <div className="page-heading library-heading">
                  <div className="library-title">
                    <h1>Your library</h1>
                    <button
                      className="icon-button library-folder"
                      title="Open download folder"
                      aria-label="Open download folder"
                      disabled={busy}
                      onClick={() => void openLocation("archive")}
                    >
                      <FolderOpen size={28} />
                    </button>
                    <VideoDownloader busy={busy} action={action} />
                  </div>
                  <ArchiveSummary data={data} />
                </div>
                <Library
                  data={data}
                  search={search}
                  setSearch={setSearch}
                  busy={busy}
                  play={setPlayer}
                  action={action}
                  openLocation={openLocation}
                  addCreators={() => navigate("Creators")}
                />
              </>
            )}
            {page === "Creators" && (
              <Creators
                data={data}
                busy={busy}
                saveConfig={saveConfig}
                openCreator={(name) => {
                  navigate("Library", `@${name}`);
                }}
              />
            )}
            {page === "Discord" && (
              <Discord data={data} busy={busy} saveConfig={saveDiscordConfig} />
            )}
            {page === "Settings" && (
              <SettingsPage
                data={data}
                busy={busy}
                task={task}
                action={action}
                saveConfig={saveConfig}
                savePreferences={savePreferences}
                openLocation={openLocation}
                setup={() => setShowSetup(true)}
              />
            )}
            <div hidden={page !== "Todo"}>
              <Todo flushRef={flushNotes} />
            </div>
          </div>
        </main>
      </div>
      {((!data.preferences.setup_complete && !setupDismissed) || showSetup) && (
        <Setup
          data={data}
          busy={busy}
          task={task}
          action={action}
          close={() => {
            setShowSetup(false);
            setSetupDismissed(true);
          }}
          refresh={refresh}
        />
      )}
      {(error || connectionError) &&
        ((!data.preferences.setup_complete && !setupDismissed) ||
          showSetup) && (
          <div className="setup-error alert error" role="alert">
            <span>{error || connectionError}</span>
            <button
              aria-label="Dismiss setup error"
              onClick={() => {
                setError("");
                setConnectionError("");
              }}
            >
              <X size={16} />
            </button>
          </div>
        )}
      {player && (
        <div className="modal-backdrop" onClick={() => setPlayer(undefined)}>
          <section
            className="player-modal"
            role="dialog"
            aria-modal="true"
            aria-label={`Video by ${player.creator}`}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-heading">
              <div>
                <h2>@{player.creator}</h2>
                <small>{player.id}</small>
              </div>
              <button
                className="icon-button"
                aria-label="Close video"
                onClick={() => setPlayer(undefined)}
              >
                <X />
              </button>
            </div>
            <video
              src={convertFileSrc(player.path)}
              controls
              autoPlay
              onError={() =>
                setError(
                  "This video could not play in the built-in player. Use Open in player to watch it in TMS.",
                )
              }
            />
            <button
              title="Watch this video in TMS"
              onClick={() => void openLocation("video", player)}
            >
              <ExternalLink size={16} />
              Open in player
            </button>
          </section>
        </div>
      )}
    </>
  );
}
type Shared = { data: Snapshot; busy: boolean };
type Action = (action: string, ids?: string[]) => Promise<boolean>;
type Task = (fn: () => Promise<unknown>, message?: string) => Promise<boolean>;
// Downloads one video from a pasted link. IDs already in the archive retry
// instead, so this also replaces the old Advanced recovery form.
function VideoDownloader({ busy, action }: { busy: boolean; action: Action }) {
  const [input, setInput] = useState("");
  return (
    <form
      className="search video-downloader"
      onSubmit={async (e) => {
        e.preventDefault();
        if (await action("download-video", [input.trim()])) setInput("");
      }}
    >
      <Download size={16} />
      <input
        aria-label="TikTok video link or ID"
        placeholder="Paste a TikTok video link or ID"
        value={input}
        onChange={(e) => setInput(e.target.value)}
      />
      <button className="primary" disabled={busy || !input.trim()}>
        Download
      </button>
    </form>
  );
}
type OpenLocation = (kind: string, video?: Video) => Promise<unknown>;
function UnavailableConfirmation({ video, onCancel, onConfirm }: {
  video: Video;
  onCancel: () => void;
  onConfirm: () => Promise<boolean>;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);
  return (
    <dialog ref={dialog} className="confirmation-dialog" aria-labelledby="unavailable-title"
      aria-describedby="unavailable-description"
      onCancel={(event) => { event.preventDefault(); if (!saving) onCancel(); }}>
      <div className="modal-heading">
        <strong id="unavailable-title">Confirm unavailable</strong>
        <button className="icon-button" aria-label="Close confirmation" disabled={saving} onClick={onCancel}><X size={18} /></button>
      </div>
      <div className="confirmation-video"><strong>@{video.creator}</strong><small>{video.id}</small></div>
      <p id="unavailable-description">Hide this video from Failed and stop automatic retries. The entry stays in All videos, where you can retry it later.</p>
      {error && <p className="alert error" role="alert">{error}</p>}
      <div className="confirmation-actions">
        <button autoFocus disabled={saving} onClick={onCancel}>Cancel</button>
        <button className="primary" disabled={saving} onClick={async () => {
          setSaving(true);
          setError("");
          try {
            if (await onConfirm()) onCancel();
            else setError("Could not confirm this video. Try again.");
          } finally { setSaving(false); }
        }}>{saving ? <LoaderCircle size={15} className="spin" /> : <Check size={15} />} Confirm</button>
      </div>
    </dialog>
  );
}
function Library({
  data,
  search,
  setSearch,
  busy,
  play,
  action,
  openLocation,
  addCreators,
}: Shared & {
  search: string;
  setSearch: (s: string) => void;
  play: (v: Video) => void;
  action: Action;
  openLocation: OpenLocation;
  addCreators: () => void;
}) {
  const [filter, setFilter] = useState(() =>
    pick(readUrlParams().get("filter"), ["all", "favorites", "pending", "failed", "missing", "stories"], "all"));
  const [sortField, setSortField] = useState(() => pick(readUrlParams().get("sort"), ["date", "name"], "date"));
  const [sortDirection, setSortDirection] = useState(() => pick(readUrlParams().get("dir"), ["asc", "desc"], "desc"));
  const [selectedResolutions, setSelectedResolutions] = useState<string[] | null>(() => {
    const res = readUrlParams().get("res");
    return res === null ? null : res === "none" ? [] : res.split(",").filter(Boolean);
  });
  useEffect(() => {
    writeUrlParams({
      filter: filter === "all" ? null : filter,
      sort: sortField === "date" ? null : sortField,
      dir: sortDirection === "desc" ? null : sortDirection,
      res: selectedResolutions === null ? null : selectedResolutions.join(",") || "none",
    });
  }, [filter, sortField, sortDirection, selectedResolutions]);
  const [visibleCount, setVisibleCount] = useState(48);
  const [confirmUnavailable, setConfirmUnavailable] = useState<Video>();
  const loadMoreRef = useRef<HTMLButtonElement>(null);
  const pendingCount = data.videos.filter((video) => video.status === "pending").length;
  const failedCount = data.videos.filter((video) => video.status === "failed" && !video.confirmed_unavailable).length;
  const missingCount = data.videos.filter((video) => video.status === "missing").length;
  const [suggestionsOpen, setSuggestionsOpen] = useState(false);
  const [activeSuggestion, setActiveSuggestion] = useState(-1);
  const usernameQuery = search.trim().replace(/^@/, "").toLowerCase();
  const usernames = [...new Set([
    ...data.config.accounts.map((account) => account.replace(/:false$/, "")),
    ...data.videos.map((video) => video.creator),
  ].map((username) => username.trim().replace(/^@/, "").toLowerCase()).filter(Boolean))];
  const suggestions = usernameQuery
    ? usernames.filter((username) => username.startsWith(usernameQuery)).sort((a, b) => a.localeCompare(b))
    : [];
  const showSuggestions = suggestionsOpen && suggestions.length > 0;
  const chooseUsername = (username: string) => {
    setSearch(username);
    setSuggestionsOpen(false);
    setActiveSuggestion(-1);
  };
  useEffect(() => {
    setVisibleCount(48);
  }, [filter, selectedResolutions, sortField, sortDirection, search]);
  const matchingVideos = data.videos.filter(
    (v) =>
      (filter === "all" ||
        (filter === "favorites" ? v.favorite : v.status === filter && (filter !== "failed" || !v.confirmed_unavailable))) &&
      `${v.creator} ${v.id}`.toLowerCase().includes(search.trim().replace(/^@/, "").toLowerCase()),
  );
  const resolutionKey = (v: Video) => {
    if (!v.resolution) return "Unknown";
    const edge = Math.min(v.resolution.width, v.resolution.height);
    if (edge >= 1800) return "2160p";
    if (edge >= 1260) return "1440p";
    if (edge >= 900) return "1080p";
    if (edge >= 600) return "720p";
    if (edge >= 420) return "480p";
    if (edge >= 300) return "360p";
    if (edge >= 200) return "240p";
    return "Other";
  };
  const resolutionOrder = ["2160p", "1440p", "1080p", "720p", "480p", "360p", "240p", "Other", "Unknown"];
  const resolutionCounts = new Map<string, number>();
  for (const video of matchingVideos) {
    const key = resolutionKey(video);
    resolutionCounts.set(key, (resolutionCounts.get(key) ?? 0) + 1);
  }
  const resolutions = [...resolutionCounts.keys()].sort(
    (a, b) => resolutionOrder.indexOf(a) - resolutionOrder.indexOf(b),
  );
  const videos = matchingVideos
    .filter((v) => selectedResolutions === null || selectedResolutions.includes(resolutionKey(v)))
    .sort((a, b) => {
      let result = 0;
      if (sortField === "name") {
        const filename = (video: Video) => video.path.split(/[\\/]/).pop() || `${video.id}.mp4`;
        result = filename(a).localeCompare(filename(b), undefined, { numeric: true, sensitivity: "base" });
      } else {
        const av = a.downloaded_at ? Date.parse(a.downloaded_at) : null;
        const bv = b.downloaded_at ? Date.parse(b.downloaded_at) : null;
        const missingA = av === null || !Number.isFinite(av);
        const missingB = bv === null || !Number.isFinite(bv);
        if (missingA || missingB) return missingA === missingB ? 0 : missingA ? 1 : -1;
        result = av - bv;
      }
      return sortDirection === "asc" ? result : -result;
    });
  const visibleVideos = videos.slice(0, visibleCount);
  const hasMore = visibleCount < videos.length;
  useEffect(() => {
    const target = loadMoreRef.current;
    if (!target || !hasMore) return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        setVisibleCount((count) => Math.min(count + 48, videos.length));
      }
    }, { rootMargin: "0px 0px 200px 0px" });
    observer.observe(target);
    return () => observer.disconnect();
  }, [hasMore, visibleCount, videos.length]);
  return (
    <>
      <div className="library-toolbar">
        <div className="library-navigation">
        <div className="tabs">
          {[
            ["all", "All videos"],
            ["favorites", "Favorites"],
            ["pending", "Pending"],
            ["failed", "Failed"],
            ["missing", "Missing"],
            // Stories are a separate archive; they never enter video counts.
            ...(data.config.archive_stories || data.stories?.length ? [["stories", "Stories"]] : []),
          ].map(([key, label]) => (
            <button
              key={key}
              className={filter === key ? "selected" : ""}
              title={key === "missing" ? "Previously downloaded, but the MP4 is no longer in its archive folder" : undefined}
              onClick={() => setFilter(key)}
            >
              {key === "favorites" && <Heart size={14} />}
              {key === "stories" && <Images size={14} />} {label}
              {key === "pending" && pendingCount > 0 && (
                <sup className="filter-count" aria-label={`${pendingCount} pending videos`}>{pendingCount.toLocaleString()}</sup>
              )}
              {key === "failed" && failedCount > 0 && (
                <sup className="filter-count" aria-label={`${failedCount} failed videos`}>{failedCount.toLocaleString()}</sup>
              )}
              {key === "missing" && missingCount > 0 && (
                <sup className="filter-count" aria-label={`${missingCount} missing videos`}>{missingCount.toLocaleString()}</sup>
              )}
            </button>
          ))}
        </div>

        </div>
        <div className="filters">
        {filter !== "stories" && <>
        <div className="sort-buttons" role="group" aria-label="Sort videos">
          {[["date", "Date"], ["name", "Name"]].map(([key, label]) => (
            <button
              key={key}
              aria-pressed={sortField === key}
              aria-label={sortField === key ? `Sort by ${label}, ${sortDirection === "asc" ? "ascending" : "descending"}. Click to reverse direction` : `Sort by ${label}`}
              className={sortField === key ? "selected" : ""}
              onClick={() => {
                if (sortField === key) setSortDirection((direction) => direction === "asc" ? "desc" : "asc");
                else setSortField(key);
              }}
            >
              {label}
              {sortField === key && (sortDirection === "asc" ? <ArrowUp size={14} /> : <ArrowDown size={14} />)}
            </button>
          ))}
        </div>
          <div className="library-controls">
            <details className="resolution-filter">
              <summary>Resolution ({selectedResolutions === null ? "All" : `${selectedResolutions.length}/${resolutions.length}`})</summary>
              <div className="resolution-options">
                <div className="resolution-actions">
                  <button type="button" onClick={() => setSelectedResolutions(null)}>All resolutions</button>
                  <button type="button" onClick={() => setSelectedResolutions([])}>None</button>
                </div>
                {resolutions.map((resolution) => {
                  const selected = selectedResolutions === null || selectedResolutions.includes(resolution);
                  return <label key={resolution}>
                    <input
                      type="checkbox"
                      checked={selected}
                      onChange={() => {
                        const current = selectedResolutions ?? resolutions;
                        const next = selected ? current.filter((value) => value !== resolution) : [...current, resolution];
                        setSelectedResolutions(next.length === resolutions.length ? null : next);
                      }}
                    />
                    <span>{resolution}</span>
                    <small>{resolutionCounts.get(resolution)?.toLocaleString()}</small>
                  </label>;
                })}
              </div>
            </details>
          </div>
          </>}
          <div className="search username-search">
            <Search size={16} />
            <input
              aria-label="Search videos"
              placeholder="Search creator or video ID"
              value={search}
              role="combobox"
              autoComplete="off"
              aria-autocomplete="list"
              aria-expanded={showSuggestions}
              aria-controls={showSuggestions ? "library-usernames" : undefined}
              aria-activedescendant={showSuggestions && activeSuggestion >= 0 && activeSuggestion < suggestions.length ? `library-username-${activeSuggestion}` : undefined}
              onFocus={() => { setSuggestionsOpen(true); setActiveSuggestion(-1); }}
              onBlur={() => setSuggestionsOpen(false)}
              onChange={(e) => {
                setSearch(e.target.value);
                setSuggestionsOpen(true);
                setActiveSuggestion(-1);
              }}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  setSuggestionsOpen(false);
                  setActiveSuggestion(-1);
                } else if (suggestions.length && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
                  e.preventDefault();
                  setSuggestionsOpen(true);
                  setActiveSuggestion((index) => e.key === "ArrowDown"
                    ? (index + 1) % suggestions.length
                    : (index <= 0 ? suggestions.length - 1 : index - 1));
                } else if (e.key === "Enter" && showSuggestions && activeSuggestion >= 0 && activeSuggestion < suggestions.length) {
                  e.preventDefault();
                  chooseUsername(suggestions[activeSuggestion]);
                }
              }}
            />
            {showSuggestions && (
              <div className="username-suggestions" id="library-usernames" role="listbox" aria-label="Matching usernames">
                {suggestions.map((username, index) => (
                  <button
                    type="button"
                    key={username}
                    id={`library-username-${index}`}
                    role="option"
                    aria-selected={activeSuggestion === index}
                    tabIndex={-1}
                    className={activeSuggestion === index ? "selected" : ""}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => chooseUsername(username)}
                  >
                    {username}
                  </button>
                ))}
              </div>
            )}
          </div>
        </div>
      </div>
      {filter === "stories" ? (
        <StoriesView data={data} busy={busy} search={search} action={action} />
      ) : <>
      {filter === "pending" && <PendingStats videos={data.videos} />}
      {videos.length === 0 ? (
        <Empty
          title={
            data.videos.length
              ? "No matching videos"
              : "A home for your favorite videos"
          }
          description={
            data.videos.length
              ? "Try another filter or search."
              : "Add a creator or turn on Favorites, then let the archiver bring your collection together."
          }
        >
          <button onClick={addCreators}>
            <Plus size={16} />
            Manage creators
          </button>
        </Empty>
      ) : (
        <div className="video-grid">
          {visibleVideos.map((v) => (
            <article className="video-card" key={`${v.source}:${v.id}`}>
              <button
                className="video-cover"
                aria-label={`Play ${v.id} by ${v.creator}`}
                disabled={v.status !== "downloaded"}
                onClick={() => play(v)}
              >
                {v.status === "downloaded" ? (
                  <>
                    <video
                      src={convertFileSrc(v.path)}
                      preload="metadata"
                      muted
                      tabIndex={-1}
                    />
                    <span className="play-overlay">
                      <Play size={24} fill="currentColor" />
                    </span>
                  </>
                ) : (
                  <div className="cover-placeholder">
                    <Download size={28} />
                    <span>
                      {v.status === "missing"
                        ? "File missing"
                        : v.status === "failed"
                          ? "Download needs attention"
                          : "Waiting to download"}
                    </span>
                  </div>
                )}
                {v.favorite && (
                  <span className="favorite-badge">
                    <Heart size={13} fill="currentColor" />
                  </span>
                )}
                <span className="quality">
                  {v.resolution
                    ? `${v.resolution.width} × ${v.resolution.height}`
                    : v.status}
                </span>
              </button>
              <div className="video-details">
                <strong>@{v.creator}</strong>
                <small>{v.id}</small>
                <div className="video-meta">
                  <span>
                    {v.bytes
                      ? bytes(v.bytes)
                      : v.available
                        ? "Discovered"
                        : "Source unavailable"}
                  </span>
                  <span className={`badge ${v.status}`}>{v.status}</span>
                  {v.confirmed_unavailable && <span className="badge">Confirmed unavailable</span>}
                </div>
                <div className="card-actions">
                  {v.status === "failed" && !v.confirmed_unavailable && (
                    <button disabled={busy} title="Confirm unavailable and hide from Failed"
                      onClick={() => setConfirmUnavailable(v)}>
                      <Check size={14} /> Confirm unavailable
                    </button>
                  )}
                  <a
                    href={v.url}
                    target="_blank"
                    rel="noopener noreferrer"
                    aria-label={`Open TikTok for ${v.id}`}
                    title="View on TikTok"
                    onClick={(event) => {
                      event.preventDefault();
                      void openLocation("tiktok", v);
                    }}
                  >
                    <ExternalLink size={15} />
                  </a>
                  {v.status === "downloaded" ? (
                    <button
                      aria-label={`Reveal ${v.id} in folder`}
                      title="Show file"
                      onClick={() => void openLocation("reveal", v)}
                    >
                      <FolderOpen size={15} />
                    </button>
                  ) : (
                    <button
                      disabled={busy}
                      onClick={() => void action("retry", [v.id])}
                    >
                      <RefreshCw size={14} />
                      Retry
                    </button>
                  )}
                </div>
              </div>
            </article>
          ))}
        </div>
      )}
      <div className="list-summary">
        {visibleVideos.length} of {videos.length} video{videos.length === 1 ? "" : "s"} · duplicates in
        creator and Favorites folders appear separately
      </div>
      {hasMore && (
        <div className="library-load-more">
          <button
            ref={loadMoreRef}
            onClick={() => setVisibleCount((count) => Math.min(count + 48, videos.length))}
          >
            Load {Math.min(48, videos.length - visibleCount)} more videos
          </button>
        </div>
      )}
      </>}
      {confirmUnavailable && <UnavailableConfirmation
        video={confirmUnavailable}
        onCancel={() => setConfirmUnavailable(undefined)}
        onConfirm={() => {
          setConfirmUnavailable(undefined);
          return action("confirm-unavailable", [confirmUnavailable.id]);
        }}
      />}
    </>
  );
}
const storyStatusLabel: Record<Story["status"], string> = {
  downloaded: "Archived",
  pending: "Waiting to download",
  failed: "Download needs attention",
  missing: "File missing",
  unavailable: "Expired before archiving",
};
function StoryMedia({ asset, autoPlay = false }: { asset: Story["assets"][number]; autoPlay?: boolean }) {
  if (asset.media_type !== "video") return <img src={convertFileSrc(asset.path)} alt="" loading="lazy" />;
  return autoPlay
    ? <video src={convertFileSrc(asset.path)} controls autoPlay />
    : <video src={convertFileSrc(asset.path)} preload="metadata" muted tabIndex={-1} />;
}
// Archived Stories stay viewable after TikTok expires them; only incomplete
// ones that TikTok still offers can be retried.
function StoriesView({ data, busy, search, action }: Shared & { search: string; action: Action }) {
  const [viewing, setViewing] = useState<{ story: Story; index: number }>();
  const query = search.trim().replace(/^@/, "").toLowerCase();
  const stories = (data.stories ?? []).filter((story) =>
    `${story.creator} ${story.folder} ${story.id}`.toLowerCase().includes(query));
  if (!stories.length)
    return <Empty
      title={data.stories?.length ? "No matching Stories" : "No Stories yet"}
      description={data.stories?.length
        ? "Try another search."
        : "Turn on Stories for a creator in Tracking & Downloads. Their Stories are saved during that creator's next check."} />;
  return (
    <>
      <div className="video-grid">
        {stories.map((story) => {
          const cover = story.assets[0];
          const when = story.published_at ?? story.discovered_at;
          return (
            <article className="video-card story-card" key={story.id}>
              <button
                className="video-cover"
                aria-label={`View Story ${story.id} by ${story.creator}`}
                disabled={!cover}
                onClick={() => cover && setViewing({ story, index: 0 })}
              >
                {cover ? <>
                  <StoryMedia asset={cover} />
                  {cover.media_type === "video" && <span className="play-overlay"><Play size={24} fill="currentColor" /></span>}
                </> : (
                  <div className="cover-placeholder">
                    <Download size={28} />
                    <span>{storyStatusLabel[story.status]}</span>
                  </div>
                )}
                {story.assets.length > 1 && <span className="favorite-badge story-count"><Images size={13} /> {story.assets.length}</span>}
                <span className="quality">
                  {cover?.width && cover.height ? `${cover.width} × ${cover.height}` : story.media_type}
                </span>
              </button>
              <div className="video-details">
                <strong>@{story.creator}</strong>
                <small>{story.id}</small>
                <div className="video-meta">
                  <span title={story.published_at ? "Posted" : "Discovered"}>{date(when)}</span>
                  <span className="badge">{story.media_type === "unknown" ? "Story" : story.media_type}</span>
                  <span className={`badge ${story.status === "unavailable" ? "failed" : story.status}`}>{story.status}</span>
                </div>
                {story.error && story.status !== "downloaded" && (
                  <small className="story-error" title={story.error}>
                    {story.error}
                    {story.next_attempt_at && story.status === "failed" && ` · next try ${date(story.next_attempt_at)}`}
                  </small>
                )}
                <div className="card-actions">
                  <a
                    href={story.url}
                    target="_blank"
                    rel="noopener noreferrer"
                    aria-label={`Open TikTok for Story ${story.id}`}
                    title="View on TikTok (Stories expire after 24 hours)"
                    onClick={(event) => {
                      event.preventDefault();
                      void invoke("open_tiktok_url", { url: story.url }).catch(() => {});
                    }}
                  >
                    <ExternalLink size={15} />
                  </a>
                  {(story.status === "failed" || story.status === "missing") && (
                    <button
                      disabled={busy}
                      title="Try again during this creator's next check, if TikTok still offers the Story"
                      onClick={() => void action("retry-story", [story.id])}
                    >
                      <RefreshCw size={14} /> Retry
                    </button>
                  )}
                </div>
              </div>
            </article>
          );
        })}
      </div>
      <div className="list-summary">
        {stories.length} Stor{stories.length === 1 ? "y" : "ies"} · kept after they expire on TikTok
      </div>
      {viewing && <StoryViewer {...viewing} onIndex={(index) => setViewing({ ...viewing, index })} onClose={() => setViewing(undefined)} />}
    </>
  );
}
function StoryViewer({ story, index, onIndex, onClose }: {
  story: Story;
  index: number;
  onIndex: (index: number) => void;
  onClose: () => void;
}) {
  const asset = story.assets[index];
  const count = story.assets.length;
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
      if (event.key === "ArrowLeft" && index > 0) onIndex(index - 1);
      if (event.key === "ArrowRight" && index < count - 1) onIndex(index + 1);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [index, count, onIndex, onClose]);
  if (!asset) return null;
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <section className="player-modal story-viewer" role="dialog" aria-modal="true"
        aria-label={`Story by ${story.creator}`} onClick={(e) => e.stopPropagation()}>
        <div className="modal-heading">
          <div>
            <h2>@{story.creator}</h2>
            <small>{story.id}{count > 1 && ` · ${index + 1} of ${count}`}</small>
          </div>
          <button className="icon-button" aria-label="Close Story" onClick={onClose}><X /></button>
        </div>
        <div className="story-stage">
          {count > 1 && <button className="icon-button" aria-label="Previous photo" disabled={index === 0} onClick={() => onIndex(index - 1)}><ArrowLeft /></button>}
          <StoryMedia key={asset.path} asset={asset} autoPlay />
          {count > 1 && <button className="icon-button" aria-label="Next photo" disabled={index === count - 1} onClick={() => onIndex(index + 1)}><ArrowRight /></button>}
        </div>
      </section>
    </div>
  );
}
const SCHEDULE_UNITS = [
  { label: "minutes", minutes: 1 },
  { label: "hours", minutes: 60 },
  { label: "days", minutes: 24 * 60 },
  { label: "weeks", minutes: 7 * 24 * 60 },
];
const splitInterval = (minutes: number) => {
  const unit = [...SCHEDULE_UNITS].reverse().find((u) => minutes % u.minutes === 0) ?? SCHEDULE_UNITS[0];
  return { amount: minutes / unit.minutes, unit };
};
const describeInterval = (minutes: number) => {
  const { amount, unit } = splitInterval(minutes);
  return amount === 1 ? `Every ${unit.label.slice(0, -1)}` : `Every ${amount} ${unit.label}`;
};
const shortSpan = (ms: number) => {
  const minutes = Math.max(1, Math.round(ms / 60000));
  if (minutes < 60) return `${minutes}m`;
  if (minutes < 48 * 60) return `${Math.round(minutes / 60)}h`;
  return `${Math.round(minutes / (24 * 60))}d`;
};
function ScheduleForm({
  initial,
  onSave,
  onCancel,
}: {
  initial?: TrackingSchedule;
  onSave: (name: string, intervalMinutes: number) => Promise<void>;
  onCancel: () => void;
}) {
  const split = splitInterval(initial?.interval_minutes ?? 7 * 24 * 60);
  const [name, setName] = useState(initial?.name ?? "");
  const [amount, setAmount] = useState(String(split.amount));
  const [unit, setUnit] = useState(split.unit.minutes);
  const valid = name.trim() !== "" && Number.isInteger(Number(amount)) && Number(amount) >= 1;
  return (
    <form
      className="schedule-form"
      onSubmit={(e) => {
        e.preventDefault();
        if (valid) void onSave(name.trim(), Number(amount) * unit);
      }}
    >
      <input
        aria-label="Schedule name"
        placeholder="Name, e.g. Weekly"
        maxLength={40}
        autoFocus
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <span>Every</span>
      <input
        aria-label="Check every"
        type="number"
        min="1"
        step="1"
        value={amount}
        onChange={(e) => setAmount(e.target.value)}
      />
      <select aria-label="Interval unit" value={unit} onChange={(e) => setUnit(Number(e.target.value))}>
        {SCHEDULE_UNITS.map((u) => (
          <option key={u.minutes} value={u.minutes}>
            {u.label}
          </option>
        ))}
      </select>
      <button className="primary" disabled={!valid}>
        {initial ? "Save" : "Add"}
      </button>
      <button type="button" onClick={onCancel}>
        Cancel
      </button>
    </form>
  );
}
function SchedulesDialog({
  data,
  saveConfig,
  onClose,
}: Shared & { saveConfig: (c: Config) => Promise<void>; onClose: () => void }) {
  const [editing, setEditing] = useState<string | null>(null);
  useEffect(() => {
    const close = (e: KeyboardEvent) => e.key === "Escape" && !editing && onClose();
    window.addEventListener("keydown", close);
    return () => window.removeEventListener("keydown", close);
  }, [editing]);
  const schedules = data.config.tracking_schedules ?? [];
  const assignments = data.config.creator_schedules ?? {};
  const save = async (next: TrackingSchedule[], creator_schedules = assignments) => {
    await saveConfig({ ...data.config, tracking_schedules: next, creator_schedules });
    setEditing(null);
  };
  const remove = async (schedule: TrackingSchedule) => {
    const users = Object.keys(assignments).filter((name) => assignments[name] === schedule.id);
    if (
      users.length &&
      !(await confirm(
        `${users.length} creator${users.length === 1 ? "" : "s"} on "${schedule.name}" will move to Normal.`,
        { title: "Delete schedule", kind: "warning" },
      ))
    )
      return;
    await save(
      schedules.filter((s) => s.id !== schedule.id),
      Object.fromEntries(Object.entries(assignments).filter(([, id]) => id !== schedule.id)),
    );
  };
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <section
        className="schedule-modal"
        role="dialog"
        aria-modal="true"
        aria-label="Check schedules"
        onClick={(e) => e.stopPropagation()}
      >
      <div className="modal-heading">
        <div>
          <h2>Check schedules</h2>
          <small>Normal checks a creator on every run. Add slower schedules for creators who rarely post.</small>
        </div>
        <button className="icon-button" aria-label="Close schedules" onClick={onClose}>
          <X />
        </button>
      </div>
      <div className="schedule-list">
        <div className="schedule-row">
          <div>
            <strong>Normal</strong>
            <small>Every run · every {data.config.poll_interval_minutes ?? DEFAULT_WAIT_MINUTES} min</small>
          </div>
          <span className="schedule-locked">
            <Lock size={13} />
            Built in
          </span>
        </div>
        {schedules.map((schedule) =>
          editing === schedule.id ? (
            <ScheduleForm
              key={schedule.id}
              initial={schedule}
              onCancel={() => setEditing(null)}
              onSave={(name, interval_minutes) =>
                save(schedules.map((s) => (s.id === schedule.id ? { ...s, name, interval_minutes } : s)))
              }
            />
          ) : (
            <div className="schedule-row" key={schedule.id}>
              <div>
                <strong>{schedule.name}</strong>
                <small>
                  {describeInterval(schedule.interval_minutes)} ·{" "}
                  {Object.values(assignments).filter((id) => id === schedule.id).length} creator(s)
                </small>
              </div>
              <button className="icon-button" aria-label={`Edit ${schedule.name}`} onClick={() => setEditing(schedule.id)}>
                <Pencil size={15} />
              </button>
              <button className="icon-button" aria-label={`Delete ${schedule.name}`} onClick={() => void remove(schedule)}>
                <Trash2 size={16} />
              </button>
            </div>
          ),
        )}
        {editing === "new" ? (
          <ScheduleForm
            onCancel={() => setEditing(null)}
            onSave={(name, interval_minutes) =>
              save([...schedules, { id: crypto.randomUUID(), name, interval_minutes }])
            }
          />
        ) : (
          <button className="schedule-add" onClick={() => setEditing("new")}>
            <Plus size={16} />
            Add schedule
          </button>
        )}
      </div>
      </section>
    </div>
  );
}
function CreatorScheduleMenu({
  name,
  enabled,
  value,
  schedules,
  disabled,
  onToggle,
  onChange,
  onManage,
}: {
  name: string;
  enabled: boolean;
  value: string;
  schedules: TrackingSchedule[];
  disabled: boolean;
  onToggle: () => void;
  onChange: (value: string) => void;
  onManage: () => void;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const outside = (e: MouseEvent) => !ref.current?.contains(e.target as Node) && setOpen(false);
    const escape = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("mousedown", outside);
    window.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("mousedown", outside);
      window.removeEventListener("keydown", escape);
    };
  }, [open]);
  const options = [
    { id: "normal", label: "Normal", detail: "Every run" },
    ...schedules.map((s) => ({ id: s.id, label: s.name, detail: describeInterval(s.interval_minutes) })),
  ];
  const current = options.find((o) => o.id === value) ?? options[0];
  const tone = disabled || !enabled
    ? "is-paused"
    : current.id === "normal" ? "is-tracking is-normal" : "is-tracking";
  const title = disabled ? "Set Creators to Active to manage individual creators." : undefined;
  return (
    <div className={`schedule-menu creator-tracking ${tone}`} ref={ref}>
      <button
        className="schedule-toggle"
        aria-pressed={enabled}
        aria-label={`${enabled ? "Turn off" : "Turn on"} @${name} (${current.label})`}
        title={title}
        disabled={disabled}
        onClick={onToggle}
      >
        {enabled ? <Clock size={14} /> : <Pause size={14} />}
        <span>{enabled ? current.label : "Off"}</span>
      </button>
      <button
        className="schedule-pick"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={`Choose schedule for @${name}`}
        title={title}
        disabled={disabled}
        onClick={() => setOpen(!open)}
      >
        <ChevronDown size={14} />
      </button>
      {open && (
        <div className="schedule-menu-list" role="menu">
          {options.map((o) => (
            <button
              key={o.id}
              role="menuitemradio"
              aria-checked={o.id === current.id}
              onClick={() => {
                setOpen(false);
                if (o.id !== current.id || !enabled) onChange(o.id);
              }}
            >
              <span>
                <strong>{o.label}</strong>
                <small>{o.detail}</small>
              </span>
              {o.id === current.id && <Check size={14} />}
            </button>
          ))}
          <button
            role="menuitem"
            className="schedule-menu-manage"
            onClick={() => {
              setOpen(false);
              onManage();
            }}
          >
            <Settings2 size={14} />
            Manage schedules…
          </button>
        </div>
      )}
    </div>
  );
}
function Creators({
  data,
  busy,
  saveConfig,
  openCreator,
}: Shared & {
  saveConfig: (c: Config) => Promise<void>;
  openCreator: (name: string) => void;
}) {
  const [input, setInput] = useState("");
  const add = async () => {
    const name = creatorFrom(input);
    if (!name) return;
    await saveConfig({
      ...data.config,
      accounts: [...data.config.accounts, name],
    });
    setInput("");
  };
  const [managing, setManaging] = useState(false);
  const schedules = data.config.tracking_schedules ?? [];
  // Priority order: Normal (every run) first, then custom schedules by how often they check.
  const checkInterval = (entry: string) =>
    schedules.find((s) => s.id === data.config.creator_schedules?.[entry.replace(/:false$/, "")])
      ?.interval_minutes ?? 0;
  // Normal and Off need no schedule entry; Off keeps the existing ":false" flag.
  // A creator turned off keeps its schedule for when it is turned back on;
  // picking a schedule from the menu also turns the creator on.
  const setSchedule = (index: number, name: string, value: string) => {
    const creator_schedules = { ...data.config.creator_schedules };
    if (value === "normal") delete creator_schedules[name];
    else creator_schedules[name] = value;
    void saveConfig({
      ...data.config,
      accounts: data.config.accounts.map((a, i) => (i === index ? name : a)),
      creator_schedules,
    });
  };
  const setStories = (name: string, on: boolean) => {
    const story_creators = { ...data.config.story_creators };
    if (on) story_creators[name] = true;
    else delete story_creators[name];
    void saveConfig({ ...data.config, story_creators });
  };
  return (
    <>
      <div className="page-heading">
        <div>
          <h1>Tracking & Downloads</h1>
        </div>
      </div>
      <Section title="What to track">
        <Toggle
          checked={data.config.download_fav}
          onChange={(v) => void saveConfig({ ...data.config, download_fav: v })}
          label="Track Favorites"
          description="Check your TikTok Favorites for new videos and download them to the Favorites folder."
        />
        <Toggle
          checked={!!data.config.archive_stories}
          onChange={(v) => void saveConfig({ ...data.config, archive_stories: v })}
          label="Archive Stories"
          description="During each chosen creator's scheduled check, save their Stories (photos and videos) to the Stories folder. Choose creators below. Stories stay local and are never sent to Discord. Viewing Stories while signed in may show your TikTok account as a viewer."
        />
      </Section>
      {managing && (
        <SchedulesDialog data={data} busy={busy} saveConfig={saveConfig} onClose={() => setManaging(false)} />
      )}
      <Section
        title="Creators"
        action={
          <div className="creator-actions">
          <button className="creator-schedules" onClick={() => setManaging(true)}>
            <Clock size={16} />
            Schedules
          </button>
          <button
            className={`creator-tracking ${data.config.poll_accounts ? "is-tracking" : "is-paused"}`}
            aria-pressed={data.config.poll_accounts}
            aria-label={data.config.poll_accounts ? "Creators active. Pause all creators" : "Creators inactive. Resume all creators"}
            onClick={() =>
              void saveConfig({ ...data.config, poll_accounts: !data.config.poll_accounts })
            }
          >
            {data.config.poll_accounts ? <Pause size={18} /> : <Play size={18} />}
            {data.config.poll_accounts ? "Active" : "Inactive"}
          </button>
          </div>
        }
      >
        {!data.config.poll_accounts && (
          <p className="creator-tracking-notice" role="status">
            {data.config.download_fav
              ? "Creator tracking is off. No creators are being checked. Favorites tracking is still on."
              : "Nothing is being tracked. Favorites and creator tracking are both off."}
          </p>
        )}
        <form
          className="add-creator"
          onSubmit={(e) => {
            e.preventDefault();
            void add();
          }}
        >
          <input
            placeholder="@username or TikTok profile link"
            aria-label="Creator username or link"
            value={input}
            onChange={(e) => setInput(e.target.value)}
          />
          <button className="primary" disabled={!input.trim()}>
            <Plus size={17} />
            Add creator
          </button>
        </form>
        {data.config.accounts.length ? (
          <div className="creator-grid">
          {data.config.accounts
            .map((entry, index) => ({ entry, index }))
            .sort(
              (a, b) =>
                Number(a.entry.endsWith(":false")) -
                  Number(b.entry.endsWith(":false")) ||
                checkInterval(a.entry) - checkInterval(b.entry) ||
                a.entry
                  .replace(/:false$/, "")
                  .localeCompare(b.entry.replace(/:false$/, ""), undefined, {
                    sensitivity: "base",
                  }),
            )
            .map(({ entry, index }) => {
              const name = entry.replace(/:false$/, "");
              const enabled = !entry.endsWith(":false");
              const count = data.videos.filter(
                (v) => v.creator === name && v.status === "downloaded",
              ).length;
              const schedule = schedules.find((s) => s.id === data.config.creator_schedules?.[name]);
              const lastCheck = data.creator_checks?.[name];
              const nextCheck = schedule && lastCheck
                ? new Date(lastCheck).getTime() + schedule.interval_minutes * 60000 - Date.now()
                : 0;
              const storiesOn = !!data.config.story_creators?.[name];
              const storyCheck = data.story_checks?.[name];
              return (
                <div className={`creator-row${data.config.poll_accounts ? "" : " tracking-off"}`} key={`${entry}:${index}`}>
                  <div className="avatar">{name.slice(0, 1).toUpperCase()}</div>
                  <div className="creator-name">
                    <button
                      className="creator-name-link"
                      onClick={() => openCreator(name)}
                      aria-label={`View @${name} in library`}
                    >
                      <strong>@{name}</strong>
                      <small>
                        {count} Videos
                        {schedule && enabled && data.config.poll_accounts &&
                          (nextCheck > 0 ? ` · next check in ${shortSpan(nextCheck)}` : " · due next run")}
                        {data.config.archive_stories && storiesOn && storyCheck && ` · ${storyCheckLabel(storyCheck)}`}
                      </small>
                    </button>
                  </div>
                  {data.config.archive_stories && (
                    <button
                      className={`story-toggle${storiesOn ? " on" : ""}`}
                      aria-pressed={storiesOn}
                      aria-label={`${storiesOn ? "Stop archiving" : "Archive"} @${name}'s Stories`}
                      title={storyCheck?.message ?? (storiesOn ? "Stories are archived during this creator's checks" : "Stories are not archived for this creator")}
                      onClick={() => setStories(name, !storiesOn)}
                    >
                      <Images size={14} /> Stories {storiesOn ? "on" : "off"}
                    </button>
                  )}
                  <CreatorScheduleMenu
                    name={name}
                    enabled={enabled}
                    value={schedule?.id ?? "normal"}
                    schedules={schedules}
                    disabled={!data.config.poll_accounts}
                    onToggle={() =>
                      void saveConfig({
                        ...data.config,
                        accounts: data.config.accounts.map((a, i) =>
                          i === index ? `${name}${enabled ? ":false" : ""}` : a,
                        ),
                      })
                    }
                    onChange={(value) => setSchedule(index, name, value)}
                    onManage={() => setManaging(true)}
                  />
                  <button
                    className="icon-button"
                    aria-label={`Remove ${name}`}
                    onClick={() =>
                      void saveConfig({
                        ...data.config,
                        accounts: data.config.accounts.filter(
                          (_, i) => i !== index,
                        ),
                      })
                    }
                  >
                    <Trash2 size={16} />
                  </button>
                </div>
              );
            })}
          </div>
        ) : (
          <Empty
            title="Who do you want to keep?"
            description="Paste a profile link or type a creator's username above."
          />
        )}
      </Section>
    </>
  );
}
function storyCheckLabel(check: StoryCheck) {
  const label = {
    no_stories: "no Stories",
    complete: `${check.stories_seen} Stor${check.stories_seen === 1 ? "y" : "ies"} checked`,
    partial: "Stories partly checked",
    blocked: "Stories blocked",
    failed: "Story check failed",
  }[check.outcome];
  const retry = check.next_check_at && new Date(check.next_check_at).getTime() > Date.now()
    ? `, retry in ${shortSpan(new Date(check.next_check_at).getTime() - Date.now())}` : "";
  return label + retry;
}
const DISCORD_WEBHOOK = /^https:\/\/(discord\.com|discordapp\.com)\/api\/webhooks\/[^\s/]+\/[^\s]+$/;
const sourceName = (source: string) => source === "favorite" ? "My Favorites" : `@${source}`;
function Discord({
  data,
  busy,
  saveConfig,
}: Shared & { saveConfig: (c: Config) => Promise<void> }) {
  const [draft, setDraft] = useState(() =>
    Object.entries(data.config.discord_uploads).flatMap(
      ([source, destinations]) =>
        destinations
          .filter((destination) => destination.webhook_url.trim())
          .map((destination) => ({
            ...destination,
            source,
            key: crypto.randomUUID(),
          })),
    ),
  );
  const [savedWebhooks, setSavedWebhooks] = useState(() => {
    const saved = [...(data.config.discord_saved_webhooks ?? [])];
    if (data.config.discord_saved_webhooks_migrated) return saved;
    const urls = new Set(saved.map((row) => row.webhook_url.trim()));
    for (const row of draft) {
      const url = row.webhook_url.trim();
      if (urls.has(url)) continue;
      urls.add(url);
      saved.push({ id: crypto.randomUUID(), name: row.nickname?.trim() || `Webhook ${saved.length + 1}`, webhook_url: url });
    }
    return saved;
  });
  const [sourceEnabled, setSourceEnabled] = useState<Record<string, boolean>>(
    () => ({ ...data.config.discord_source_enabled }),
  );
  // Start compact: the webhook list only opens by itself when it is empty.
  const [webhooksOpen, setWebhooksOpen] = useState(() => !savedWebhooks.length);
  const [openSources, setOpenSources] = useState<Record<string, boolean>>({});
  const [linkSource, setLinkSource] = useState("");
  const [linkWebhook, setLinkWebhook] = useState("");
  const [newName, setNewName] = useState("");
  const [newUrl, setNewUrl] = useState("");
  const [autosaveError, setAutosaveError] = useState("");
  const settings = {
    discord_uploads: draft.reduce<Config["discord_uploads"]>(
      (uploads, { source, enabled, webhook_url, nickname }) => {
        (uploads[source] ??= []).push({ enabled, webhook_url: webhook_url.trim(), nickname: nickname?.trim() ?? "" });
        return uploads;
      }, {},
    ),
    discord_source_enabled: sourceEnabled,
    discord_saved_webhooks: savedWebhooks.map((row) => ({ ...row, name: row.name.trim(), webhook_url: row.webhook_url.trim() })),
    discord_saved_webhooks_migrated: true,
  };
  const validDiscordSettings = savedWebhooks.every((row) => row.name.trim()) && [...draft, ...savedWebhooks].every((row) =>
    DISCORD_WEBHOOK.test(row.webhook_url.trim()),
  );
  const signature = JSON.stringify(settings);
  // Compare against persisted choices so the first migration autosaves too.
  const observedSettings = useRef(JSON.stringify({ ...settings,
    discord_saved_webhooks: data.config.discord_saved_webhooks ?? [],
    discord_saved_webhooks_migrated: data.config.discord_saved_webhooks_migrated ?? false,
  }));
  const pendingSettings = useRef<typeof settings | null>(null);
  const latestSettings = useRef(settings);
  const latestValid = useRef(validDiscordSettings);
  const latestConfig = useRef(data.config);
  const latestSave = useRef(saveConfig);
  const saveQueue = useRef(Promise.resolve());
  latestSettings.current = settings;
  latestValid.current = validDiscordSettings;
  latestConfig.current = data.config;
  latestSave.current = saveConfig;
  const flushDiscordSettings = useCallback(() => {
    const value = pendingSettings.current;
    if (!value) return;
    pendingSettings.current = null;
    saveQueue.current = saveQueue.current
      .then(() => latestSave.current({ ...latestConfig.current, ...value }))
      .then(() => {
        if (pendingSettings.current && JSON.stringify(pendingSettings.current) === JSON.stringify(value)) {
          pendingSettings.current = null;
        }
        setAutosaveError("");
      })
      .catch(() => {
        if (latestValid.current) pendingSettings.current ??= latestSettings.current;
        setAutosaveError("Could not save Discord changes. Try again.");
      });
  }, []);
  useEffect(() => {
    if (observedSettings.current === signature) return;
    observedSettings.current = signature;
    setAutosaveError("");
    pendingSettings.current = validDiscordSettings ? settings : null;
    if (!validDiscordSettings) return;
    const timer = setTimeout(flushDiscordSettings, 500);
    return () => clearTimeout(timer);
  }, [signature, validDiscordSettings, flushDiscordSettings]);
  // Save a valid edit if the user leaves this page before the debounce expires.
  useEffect(() => () => flushDiscordSettings(), [flushDiscordSettings]);
  const sources = [
    ...new Set([
      ...data.config.accounts.map((a) => a.replace(/:false$/, "")),
      "favorite",
      ...draft.map((destination) => destination.source),
    ]),
  ];
  const savedFor = (url: string) => savedWebhooks.find((row) => row.webhook_url.trim() === url.trim());
  const usersOf = (url: string) => draft.filter((row) => row.webhook_url.trim() === url.trim());
  const attached = (source: string, url: string) =>
    draft.some((row) => row.source === source && row.webhook_url.trim() === url.trim());
  const usable = savedWebhooks.filter((row) => row.name.trim() && DISCORD_WEBHOOK.test(row.webhook_url.trim()));
  // Linking is an explicit choice to send, so new destinations start on.
  const attach = (source: string, webhook: { name: string; webhook_url: string }) => {
    const webhook_url = webhook.webhook_url.trim();
    if (!attached(source, webhook_url)) {
      setDraft((current) => [...current, { key: crypto.randomUUID(), source, webhook_url, nickname: webhook.name.trim(), enabled: true }]);
    }
    setOpenSources((current) => ({ ...current, [source]: true }));
  };
  const updateWebhook = (id: string, change: { name?: string; webhook_url?: string }) => {
    const webhook = savedWebhooks.find((row) => row.id === id);
    if (!webhook) return;
    setSavedWebhooks(savedWebhooks.map((row) => row.id === id ? { ...row, ...change } : row));
    // Destinations store resolved URLs for the worker, so keep them in step.
    setDraft(draft.map((row) => row.webhook_url.trim() === webhook.webhook_url.trim()
      ? { ...row, webhook_url: change.webhook_url ?? row.webhook_url, nickname: change.name ?? row.nickname }
      : row));
  };
  const removeWebhook = async (id: string) => {
    const webhook = savedWebhooks.find((row) => row.id === id);
    if (!webhook) return;
    const users = usersOf(webhook.webhook_url);
    if (users.length && !(await confirm(
      `Remove "${webhook.name || "this webhook"}"? It also stops uploads to it from ${users.length === 1 ? "1 source" : `${users.length} sources`}.`,
      { title: "Remove webhook", kind: "warning" },
    ))) return;
    setSavedWebhooks((current) => current.filter((row) => row.id !== id));
    setDraft((current) => current.filter((row) => row.webhook_url.trim() !== webhook.webhook_url.trim()));
  };
  const newValid = DISCORD_WEBHOOK.test(newUrl.trim());
  const createWebhook = () => {
    if (!newValid) return undefined;
    const url = newUrl.trim();
    const existing = savedFor(url);
    const webhook = existing ?? { id: crypto.randomUUID(), name: newName.trim() || `Webhook ${savedWebhooks.length + 1}`, webhook_url: url };
    if (!existing) setSavedWebhooks((current) => [...current, webhook]);
    setNewName("");
    setNewUrl("");
    return webhook;
  };
  const creatingInLink = linkWebhook === "new";
  const linkReady = !!linkSource && (creatingInLink ? newValid : !!linkWebhook);
  const newWebhookFields = (
    <>
      <input className="dc-name" value={newName} placeholder="Name" aria-label="New webhook name" onChange={(event) => setNewName(event.target.value)} />
      <input className="dc-url" value={newUrl} placeholder="https://discord.com/api/webhooks/..." aria-label="New webhook URL" type="url" autoComplete="off" spellCheck={false} onChange={(event) => setNewUrl(event.target.value)} />
    </>
  );
  const groups = sources.filter((source) => draft.some((row) => row.source === source));
  const allOpen = groups.length > 0 && groups.every((source) => openSources[source]);
  const anyOn = groups.some((source) => sourceEnabled[source] ?? true);
  return (
    <>
      <div className="page-heading">
        <div>
          <h1>Send to Discord</h1>
        </div>
      </div>
      <section className="panel dc-panel">
        <form
          className="dc-link"
          onSubmit={(event) => {
            event.preventDefault();
            if (!linkReady) return;
            const webhook = creatingInLink ? createWebhook() : savedWebhooks.find((row) => row.id === linkWebhook);
            if (!webhook) return;
            attach(linkSource, webhook);
            setLinkWebhook("");
          }}
        >
          <select value={linkSource} aria-label="Source" onChange={(event) => setLinkSource(event.target.value)}>
            <option value="" disabled>Send from...</option>
            {sources.map((source) => <option key={source} value={source}>{sourceName(source)}</option>)}
          </select>
          <ArrowRight size={14} className="dc-arrow" aria-hidden="true" />
          <select value={linkWebhook} aria-label="Webhook" onChange={(event) => setLinkWebhook(event.target.value)}>
            <option value="" disabled>To webhook...</option>
            {usable.map((row) => (
              <option key={row.id} value={row.id} disabled={!!linkSource && attached(linkSource, row.webhook_url)}>{row.name}</option>
            ))}
            <option value="new">+ New webhook...</option>
          </select>
          {creatingInLink && newWebhookFields}
          <button className="primary" type="submit" disabled={busy || !linkReady}><Plus size={14} /> Link</button>
        </form>
        {(autosaveError || !validDiscordSettings) && (
          <p className="warning-text dc-warning" role="alert">
            {autosaveError || "Each webhook needs a name and a complete Discord webhook URL before changes save."}
            {autosaveError && <button className="dc-text-button" disabled={!validDiscordSettings} onClick={() => flushDiscordSettings()}>Retry</button>}
          </p>
        )}
      </section>
      <section className="panel dc-panel">
        <div className="dc-bar">
          <h2>Sources <small>{groups.length}</small></h2>
          {groups.length > 0 && (
            <span className="dc-row">
              {groups.length > 1 && (
                <button className="dc-text-button" onClick={() => setOpenSources(Object.fromEntries(groups.map((source) => [source, !allOpen])))}>
                  {allOpen ? "Collapse all" : "Expand all"}
                </button>
              )}
              {/* Master switch: flips every source switch; each webhook keeps its own setting. */}
              <Toggle label="Send all sources to Discord" switchOnly checked={anyOn} disabled={busy}
                onChange={(value) => setSourceEnabled({ ...sourceEnabled, ...Object.fromEntries(groups.map((source) => [source, value])) })} />
            </span>
          )}
        </div>
        {!groups.length && <p className="hint dc-empty">Nothing is sent yet. Pick a creator or Favorites above and link a webhook.</p>}
        {groups.map((source) => {
          const destinations = draft.filter((row) => row.source === source);
          const enabled = sourceEnabled[source] ?? true;
          const open = openSources[source] ?? false;
          const label = sourceName(source);
          const available = usable.filter((row) => !attached(source, row.webhook_url));
          return (
            <div className={`dc-group${enabled ? "" : " is-paused"}`} key={source}>
              <div className="dc-row dc-head">
                <button
                  type="button"
                  className="dc-toggle"
                  aria-expanded={open}
                  aria-controls={`dc-${source}`}
                  onClick={() => setOpenSources((current) => ({ ...current, [source]: !open }))}
                >
                  <ChevronRight size={14} />
                  <strong>{label}</strong>
                </button>
                <span className="dc-chips">
                  {!open && destinations.map((row) => (
                    <span key={row.key} className={`dc-chip${row.enabled && enabled ? " is-on" : ""}`}>
                      {savedFor(row.webhook_url)?.name || row.nickname?.trim() || "Unsaved"}
                    </span>
                  ))}
                  {!enabled && <span className="dc-paused">Paused</span>}
                </span>
                <Toggle label={`Send ${label} to Discord`} switchOnly checked={enabled} disabled={busy}
                  onChange={(value) => setSourceEnabled({ ...sourceEnabled, [source]: value })} />
              </div>
              <div className="dc-children" id={`dc-${source}`} hidden={!open}>
                {destinations.map((row) => {
                  const saved = savedFor(row.webhook_url);
                  const name = saved?.name || row.nickname?.trim() || "Unsaved webhook";
                  return (
                    <div className="dc-row" key={row.key}>
                      <Toggle label={`Send ${label} to ${name}`} switchOnly checked={row.enabled} disabled={busy}
                        onChange={(value) => setDraft(draft.map((item) => item.key === row.key ? { ...item, enabled: value } : item))} />
                      <select
                        className="dc-swap"
                        aria-label={`Webhook for ${label}`}
                        value={saved?.id ?? ""}
                        onChange={(event) => {
                          const next = savedWebhooks.find((item) => item.id === event.target.value);
                          if (next) setDraft(draft.map((item) => item.key === row.key ? { ...item, webhook_url: next.webhook_url.trim(), nickname: next.name.trim() } : item));
                        }}
                      >
                        {!saved && <option value="">{name}</option>}
                        {usable.map((item) => (
                          <option key={item.id} value={item.id} disabled={item.id !== saved?.id && attached(source, item.webhook_url)}>{item.name}</option>
                        ))}
                      </select>
                      {!enabled && <small className="dc-muted">Paused by source</small>}
                      {!saved && (
                        <button className="dc-text-button" title="Add this URL to your webhooks so other sources can reuse it"
                          onClick={() => setSavedWebhooks([...savedWebhooks, { id: crypto.randomUUID(), name: name === "Unsaved webhook" ? `Webhook ${savedWebhooks.length + 1}` : name, webhook_url: row.webhook_url.trim() }])}>
                          Save
                        </button>
                      )}
                      <button className="icon-button dc-remove" aria-label={`Stop sending ${label} to ${name}`} title="Unlink"
                        onClick={() => setDraft(draft.filter((item) => item.key !== row.key))}>
                        <X size={14} />
                      </button>
                    </div>
                  );
                })}
                {available.length > 0 && (
                  <div className="dc-row">
                    <select className="dc-swap dc-add" value="" aria-label={`Link another webhook to ${label}`} disabled={busy}
                      onChange={(event) => {
                        const webhook = savedWebhooks.find((row) => row.id === event.target.value);
                        if (webhook) attach(source, webhook);
                      }}>
                      <option value="" disabled>+ Link webhook...</option>
                      {available.map((row) => <option key={row.id} value={row.id}>{row.name}</option>)}
                    </select>
                  </div>
                )}
              </div>
            </div>
          );
        })}
      </section>
      <section className="panel dc-panel">
        <div className="dc-bar">
          <button type="button" className="dc-toggle" aria-expanded={webhooksOpen} aria-controls="dc-webhooks" onClick={() => setWebhooksOpen(!webhooksOpen)}>
            <ChevronRight size={14} />
            <h2>Webhooks <small>{savedWebhooks.length}</small></h2>
          </button>
          {!webhooksOpen && <span className="dc-chips">{savedWebhooks.map((row) => <span key={row.id} className="dc-chip">{row.name || "Unnamed"}</span>)}</span>}
        </div>
        <div id="dc-webhooks" hidden={!webhooksOpen}>
          {savedWebhooks.map((webhook) => {
            const users = usersOf(webhook.webhook_url);
            return (
              <div className="dc-row dc-webhook" key={webhook.id}>
                <input className="dc-name" value={webhook.name} placeholder="Name" aria-label="Webhook name"
                  aria-invalid={!webhook.name.trim()} onChange={(event) => updateWebhook(webhook.id, { name: event.target.value })} />
                <input className="dc-url" type="url" autoComplete="off" spellCheck={false} value={webhook.webhook_url} aria-label={`${webhook.name} URL`}
                  aria-invalid={!DISCORD_WEBHOOK.test(webhook.webhook_url.trim())} onChange={(event) => updateWebhook(webhook.id, { webhook_url: event.target.value })} />
                <small className="dc-muted" title={users.map((row) => sourceName(row.source)).join(", ") || undefined}>
                  {users.length ? `${users.length} source${users.length === 1 ? "" : "s"}` : "Unused"}
                </small>
                <button className="icon-button dc-remove" aria-label={`Remove ${webhook.name || "webhook"}`} title="Remove webhook" disabled={busy}
                  onClick={() => void removeWebhook(webhook.id)}>
                  <Trash2 size={14} />
                </button>
              </div>
            );
          })}
          <form className="dc-row dc-webhook" onSubmit={(event) => { event.preventDefault(); createWebhook(); }}>
            {!creatingInLink && newWebhookFields}
            {creatingInLink && <small className="dc-muted">Finish the new webhook above.</small>}
            <button type="submit" disabled={busy || creatingInLink || !newValid}><Plus size={14} /> Add</button>
          </form>
        </div>
      </section>
    </>
  );
}
function SettingsPage({
  data,
  busy,
  task,
  action,
  saveConfig,
  savePreferences,
  openLocation,
  setup,
}: Shared & {
  task: Task;
  action: Action;
  saveConfig: (c: Config) => Promise<void>;
  savePreferences: (p: Preferences, a: boolean) => Promise<void>;
  openLocation: OpenLocation;
  setup: () => void;
}) {
  const [folder, setFolder] = useState(data.config.download_dir);
  const enabledProviders = [...new Set(data.config.download_providers.map((id) =>
    id === "ssstik" ? "documentaves" : id === "ytdlp" ? "yt-dlp" : id))];
  const [waitMinutes, setWaitMinutes] = useState(String(data.config.poll_interval_minutes ?? DEFAULT_WAIT_MINUTES));
  const validWait = waitMinutes.trim() !== "" && Number.isInteger(Number(waitMinutes)) && Number(waitMinutes) >= 1 && Number(waitMinutes) <= 60;
  // Autosave the wait interval shortly after typing stops.
  useEffect(() => {
    const minutes = Number(waitMinutes);
    if (!validWait || minutes === (data.config.poll_interval_minutes ?? DEFAULT_WAIT_MINUTES)) return;
    const timer = setTimeout(() => void saveConfig({ ...data.config, poll_interval_minutes: minutes }), 500);
    return () => clearTimeout(timer);
  }, [waitMinutes]);
  const browse = async () => {
    const path = await open({
      directory: true,
      multiple: false,
      title: "Choose your download folder",
    });
    if (typeof path === "string") setFolder(path);
  };
  return (
    <>
      <div className="page-heading">
        <div>
          <h1>Settings</h1>
        </div>
        <button onClick={setup}>Open setup guide</button>
      </div>
      <div className="settings-cards">
      <Section title="TikTok connection">
        <div className="connection-row">
          <div className="avatar">
            <ShieldCheck size={22} />
          </div>
          <div>
            <strong>
              {data.connected
                ? "TikTok session connected"
                : "Connect your TikTok account"}
            </strong>
          </div>
          <span className={`badge ${data.connected ? "downloaded" : ""}`}>
            {data.connected ? "Connected" : "Disconnected"}
          </span>
        </div>
        <div className="button-row">
          <button
            disabled={
              busy || data.worker_mode === "login" || !!data.pending_mode
            }
            onClick={() =>
              void task(async () => {
                if (
                  data.connected &&
                  !(await confirm(
                    "Reconnect opens a fresh TikTok sign-in and replaces the saved browser session. Your videos stay saved.",
                    { title: "Reconnect TikTok", kind: "warning" },
                  ))
                )
                  return;
                await invoke("engine_action", { action: "login", ids: [] });
              })
            }
          >
            <ExternalLink size={16} />
            {data.connected ? "Reconnect TikTok" : "Connect TikTok"}
          </button>
          {data.connected && (
            <button
              disabled={busy || data.worker_running || !!data.pending_mode}
              onClick={() =>
                void task(async () => {
                  if (
                    await confirm(
                      "Remove the saved TikTok login from this desktop app? Your saved videos will remain.",
                      { title: "Sign out", kind: "warning" },
                    )
                  )
                    await invoke("sign_out");
                }, "Signed out.")
              }
            >
              Sign out
            </button>
          )}
        </div>
        {(data.worker_mode === "login" || data.pending_mode === "login") && (
          <div className="callout">
            <div>
              <strong>
                {data.login_ready
                  ? "Finish signing in in Chrome, then save here."
                  : "Waiting for the sign-in window…"}
              </strong>
              <p>
                Use TikTok's normal login page. Return here once your feed is
                visible.
              </p>
              <div className="button-row">
                <button
                  className="primary"
                  disabled={!data.login_ready || busy}
                  onClick={() => void action("finish-login")}
                >
                  I’m signed in · save session
                </button>
                <button
                  disabled={busy || data.worker_mode !== "login"}
                  onClick={() => void action("cancel-login")}
                >
                  Cancel
                </button>
              </div>
            </div>
          </div>
        )}
        {!data.chrome_available && (
          <p className="warning-text">
            Google Chrome is required. Install Chrome, then try connecting
            again.
          </p>
        )}
      </Section>
      <Section
        title="Download folder"
      >
        <div className="folder-picker">
          <input
            aria-label="Download folder"
            value={folder}
            onChange={(e) => setFolder(e.target.value)}
          />
          <button onClick={() => void task(browse)} disabled={busy}>
            <FolderOpen size={16} />
            Browse
          </button>
        </div>
        <div className="button-row">
          <button
            disabled={busy || folder === data.config.download_dir}
            onClick={() =>
              void saveConfig({ ...data.config, download_dir: folder })
            }
          >
            Save folder
          </button>
          <button onClick={() => void openLocation("archive")}>
            Open folder
          </button>
        </div>
        <p className="hint">
          Changing the folder does not move existing files. Stop the archiver
          before changing it.
        </p>
      </Section>
      <Section title="Download providers">
        <p className="hint">Enabled providers are tried in order. Move your preferred provider to the top.</p>
        {[
          ...enabledProviders,
          ...["yt-dlp", "ttsave", "documentaves"].filter((id) => !enabledProviders.includes(id)),
        ].map((id) => {
          const enabled = enabledProviders;
          const index = enabled.indexOf(id);
          const name = id === "yt-dlp" ? "yt-dlp" : id === "ttsave" ? "TTSave" : "Documentaves";
          const move = (offset: number) => {
            const next = [...enabled];
            [next[index], next[index + offset]] = [next[index + offset], next[index]];
            void saveConfig({ ...data.config, download_providers: next });
          };
          return <div className="provider-setting" key={id}>
            <Toggle checked={index >= 0} label={name}
              description={index >= 0 ? `Priority ${index + 1}` : "Disabled"}
              disabled={busy || (index >= 0 && enabled.length === 1)}
              onChange={(checked) => void saveConfig({ ...data.config, download_providers: checked ? [...enabled, id] : enabled.filter((p) => p !== id) })} />
            {index >= 0 && <div className="button-row provider-order">
              <button className="icon-button" aria-label={`Move ${name} up`} title="Move up" disabled={busy || index === 0} onClick={() => move(-1)}><ArrowUp size={16} /></button>
              <button className="icon-button" aria-label={`Move ${name} down`} title="Move down" disabled={busy || index === enabled.length - 1} onClick={() => move(1)}><ArrowDown size={16} /></button>
            </div>}
          </div>;
        })}
      </Section>
      <Section title="Wait between runs">
        <form onSubmit={(event) => event.preventDefault()}>
          <label className="field compact">
            <span>Minutes between runs</span>
            <input
              aria-label="Minutes between runs"
              type="number"
              min="1"
              max="60"
              step="1"
              value={waitMinutes}
              onChange={(event) => setWaitMinutes(event.target.value)}
              onBlur={() => {
                if (!validWait) setWaitMinutes(String(data.config.poll_interval_minutes ?? 5));
              }}
            />
          </label>
          <div className="button-row">
            <button
              type="button"
              disabled={Number(waitMinutes) === DEFAULT_WAIT_MINUTES}
              onClick={() => setWaitMinutes(String(DEFAULT_WAIT_MINUTES))}
            >
              Restore default
            </button>
          </div>
        </form>
      </Section>
      <Section title="Desktop behavior">
        <Toggle
          checked={data.autostart}
          onChange={(v) => void savePreferences(data.preferences, v)}
          label="Start with Windows"
          description="Launch quietly in the system tray when you sign in to Windows."
        />
        <Toggle
          checked={data.preferences.close_to_tray}
          onChange={(v) => void savePreferences({ ...data.preferences, close_to_tray: v }, data.autostart)}
          label="Keep archiving when I close the window"
          description="The tray icon stays available. Choose Quit from its menu to exit."
        />
        <Toggle
          checked={data.preferences.visible_browser}
          onChange={(v) => void savePreferences({ ...data.preferences, visible_browser: v }, data.autostart)}
          label="Show the browser while archiving"
          description="Useful for advanced troubleshooting. Changes take effect after the current check."
        />
        <Toggle
          checked={data.preferences.download_notifications ?? false}
          onChange={(v) => void savePreferences({ ...data.preferences, download_notifications: v }, data.autostart)}
          label="Download notifications"
          description="Show a desktop notification when new videos finish downloading."
        />
      </Section>
      </div>
    </>
  );
}
function Setup({
  data,
  busy,
  task,
  action,
  close,
  refresh,
}: Shared & {
  task: Task;
  action: Action;
  close: () => void;
  refresh: () => Promise<void>;
}) {
  const [step, setStep] = useState(0);
  const [draft, setDraft] = useState<Config>(data.config);
  const [creator, setCreator] = useState("");
  const [startup, setStartup] = useState(
    data.preferences.setup_complete ? data.autostart : true,
  );
  const titles = [
    "Welcome home",
    "Connect TikTok",
    "Choose a home for your videos",
    "Choose what to keep",
    "You’re ready to archive",
  ];
  const next = () => setStep(Math.min(step + 1, 4));
  const finish = () =>
    task(async () => {
      await invoke("save_config", { value: draft });
      await invoke("save_preferences", {
        value: { ...data.preferences, setup_complete: true },
        autostart: startup,
      });
      await invoke("engine_action", { action: "start", ids: [] });
      await refresh();
      close();
    }, "Setup complete. Your first check is starting.");
  return (
    <div className="modal-backdrop setup-backdrop">
      <section
        className="setup-modal"
        role="dialog"
        aria-modal="true"
        aria-label="Set up TikTok Archiver"
      >
        <aside className="setup-sidebar">
          <img src={icon} alt="" />
          <h2>
            Set up TikTok Archiver
          </h2>
          <ol>
            {[
              "Welcome",
              "TikTok connection",
              "Download folder",
              "Creators & Favorites",
              "Finish setup",
            ].map((label, i) => (
              <li
                key={label}
                className={i === step ? "current" : i < step ? "done" : ""}
              >
                <span>{i < step ? <Check size={14} /> : i + 1}</span>
                {label}
              </li>
            ))}
          </ol>
        </aside>
        <div className="setup-body">
          {
            <button
              className="setup-close icon-button"
              aria-label="Finish setup later"
              onClick={close}
            >
              <X />
            </button>
          }
          <div className="eyebrow">STEP {step + 1} OF 5</div>
          <h1>{titles[step]}</h1>
          {step === 0 && (
            <>
              <p className="setup-lead">
                Save the TikToks you care about, without downloading them one by
                one.
              </p>
              <div className="welcome-features">
                <div>
                  <Users />
                  <span>
                    <strong>Follow your favorite creators</strong>
                    <small>Keep their existing posts and catch new ones.</small>
                  </span>
                </div>
                <div>
                  <Heart />
                  <span>
                    <strong>Keep your Favorites</strong>
                    <small>
                      Build an offline collection from your TikTok account.
                    </small>
                  </span>
                </div>
                <div>
                  <FolderOpen />
                  <span>
                    <strong>Keep your files</strong>
                    <small>Videos live in folders on your computer.</small>
                  </span>
                </div>
              </div>
              <div className="callout">
                <ShieldCheck size={20} />
                <p>
                  Login happens on TikTok in Chrome. This app saves a local
                  session and uses third-party downloader services to retrieve
                  videos. Discord sharing is optional and starts off.
                </p>
              </div>
            </>
          )}
          {step === 1 && (
            <>
              <p className="setup-lead">
                Sign in on TikTok’s own page. Then come back here to save your
                session.
              </p>
              <div
                className={`connection-card ${data.connected ? "connected" : ""}`}
              >
                <ShieldCheck size={32} />
                <h3>
                  {data.connected
                    ? "Your TikTok session is connected"
                    : "Connect through Google Chrome"}
                </h3>
                <p>
                  {data.connected
                    ? "Your saved session is ready for the archiver."
                    : "Chrome will open TikTok. Complete sign-in and wait until you see your feed."}
                </p>
                {data.connected ? (
                  <span className="badge downloaded">
                    <Check size={13} />
                    Connected
                  </span>
                ) : (
                  <button
                    className="primary"
                    disabled={
                      busy ||
                      data.worker_mode === "login" ||
                      !!data.pending_mode ||
                      !data.chrome_available
                    }
                    onClick={() => void action("login")}
                  >
                    <ExternalLink size={16} />
                    Open TikTok sign-in
                  </button>
                )}
              </div>
              {!data.chrome_available && (
                <p className="warning-text">
                  Install Google Chrome to continue, then reopen this step.
                </p>
              )}
              {(data.worker_mode === "login" ||
                data.pending_mode === "login") && (
                <div className="button-row">
                  <button
                    className="primary"
                    disabled={busy || !data.login_ready}
                    onClick={() => void action("finish-login")}
                  >
                    {data.login_ready
                      ? "I’m signed in · save session"
                      : "Opening sign-in…"}
                  </button>
                  <button
                    disabled={busy || data.worker_mode !== "login"}
                    onClick={() => void action("cancel-login")}
                  >
                    Cancel sign-in
                  </button>
                </div>
              )}
              <p className="hint">
                Use Settings → Reconnect to switch TikTok accounts later.
              </p>
            </>
          )}
          {step === 2 && (
            <>
              <p className="setup-lead">
                Pick a folder with room for your collection. You can browse it
                any time.
              </p>
              <label className="field">
                <span>Download folder</span>
                <div className="folder-picker">
                  <input
                    value={draft.download_dir}
                    onChange={(e) =>
                      setDraft({ ...draft, download_dir: e.target.value })
                    }
                  />
                  <button
                    disabled={busy}
                    onClick={() =>
                      void task(async () => {
                        const path = await open({
                          directory: true,
                          multiple: false,
                          title: "Choose a download folder",
                        });
                        if (typeof path === "string")
                          setDraft({ ...draft, download_dir: path });
                      })
                    }
                  >
                    Browse
                  </button>
                </div>
              </label>
              <div className="folder-example">
                <FolderOpen />
                <code>
                  your folder / creator / video.mp4
                  <br />
                  your folder / favs / video.mp4
                </code>
              </div>
              <p className="hint">
                Videos stay on your computer, including when you stop tracking a
                creator.
              </p>
            </>
          )}
          {step === 3 && (
            <>
              <p className="setup-lead">
                Add a creator, save your Favorites, or do both.
              </p>
              <form
                className="add-creator"
                onSubmit={(e) => {
                  e.preventDefault();
                  const name = creatorFrom(creator);
                  if (name) {
                    setDraft({
                      ...draft,
                      accounts: [...new Set([...draft.accounts, name])],
                    });
                    setCreator("");
                  }
                }}
              >
                <input
                  placeholder="@username or profile link"
                  aria-label="Setup creator username"
                  value={creator}
                  onChange={(e) => setCreator(e.target.value)}
                />
                <button disabled={!creator.trim()}>
                  <Plus size={16} />
                  Add
                </button>
              </form>
              <div className="creator-chips">
                {draft.accounts.map((name, i) => (
                  <span key={`${name}:${i}`}>
                    @{name.replace(/:false$/, "")}
                    <button
                      aria-label={`Remove ${name}`}
                      onClick={() =>
                        setDraft({
                          ...draft,
                          accounts: draft.accounts.filter(
                            (_, index) => index !== i,
                          ),
                        })
                      }
                    >
                      <X size={13} />
                    </button>
                  </span>
                ))}
              </div>
              <Toggle
                checked={draft.download_fav}
                onChange={(download_fav) =>
                  setDraft({ ...draft, download_fav })
                }
                label="Save my TikTok Favorites"
                description="From the account you just connected."
              />
              <p className="hint">
                The first check discovers existing posts too. Add or pause
                creators later from the Creators screen.
              </p>
            </>
          )}
          {step === 4 && (
            <>
              <p className="setup-lead">
                The archiver runs quietly. Open it any time from your system
                tray.
              </p>
              <div className="setup-summary">
                <div>
                  <span>TikTok</span>
                  <strong>
                    {data.connected ? "Connected" : "Sign-in required"}
                  </strong>
                </div>
                <div>
                  <span>Creators</span>
                  <strong>{draft.accounts.length}</strong>
                </div>
                <div>
                  <span>Favorites</span>
                  <strong>{draft.download_fav ? "Enabled" : "Off"}</strong>
                </div>
                <div>
                  <span>Download folder</span>
                  <strong title={draft.download_dir}>
                    {draft.download_dir}
                  </strong>
                </div>
              </div>
              <Toggle
                checked={startup}
                onChange={setStartup}
                label="Start with Windows"
                description="Launch in the tray when you sign in to Windows."
              />
              <p className="hint">
                Closing the window keeps the archiver running. Use the tray menu
                to pause or quit. Discord stays off until you enable it.
              </p>
            </>
          )}
          <div className="setup-actions">
            {step > 0 ? (
              <button disabled={busy} onClick={() => setStep(step - 1)}>
                <ArrowLeft size={16} />
                Back
              </button>
            ) : (
              <span />
            )}
            {step < 4 ? (
              <button
                className="primary"
                disabled={
                  busy ||
                  (step === 1 && !data.connected) ||
                  (step === 2 && !draft.download_dir.trim())
                }
                onClick={next}
              >
                Continue
                <ArrowRight size={16} />
              </button>
            ) : (
              <button
                className="primary"
                disabled={busy || !data.connected}
                onClick={() => void finish()}
              >
                {busy ? (
                  <LoaderCircle size={17} className="spin" />
                ) : (
                  <Check size={17} />
                )}
                Start archiving
              </button>
            )}
          </div>
        </div>
      </section>
    </div>
  );
}
