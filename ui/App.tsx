import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { invoke, convertFileSrc, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
import { open, save, confirm } from "@tauri-apps/plugin-dialog";
import {
  Archive,
  ArrowDownToLine,
  ArrowLeft,
  ArrowRight,
  Check,
  ChevronRight,
  CircleHelp,
  Clock3,
  Download,
  ExternalLink,
  FileText,
  FolderOpen,
  Heart,
  LayoutGrid,
  LoaderCircle,
  MessageCircle,
  MoreHorizontal,
  Pause,
  Play,
  Plus,
  RefreshCw,
  Search,
  Settings2,
  ShieldCheck,
  SlidersHorizontal,
  Terminal,
  Trash2,
  Users,
  X,
} from "lucide-react";
import type { Config, Preferences, Snapshot, Video } from "./types";
import Todo from "./Todo";
import Updates from "./Updates";
import icon from "../assets/tta-tray-icon.svg";

type Page =
  | "Library"
  | "Creators"
  | "Activity"
  | "Discord"
  | "Todo"
  | "Settings"
  | "Advanced";
const nav = [
  { name: "Library", icon: LayoutGrid },
  { name: "Creators", icon: Users },
  { name: "Activity", icon: Clock3 },
  { name: "Discord", icon: MessageCircle },
  { name: "Todo", icon: FileText },
  { name: "Settings", icon: Settings2 },
  { name: "Advanced", icon: Terminal },
] as const;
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
const idsFrom = (value: string) =>
  value
    .split(/[\s,]+/)
    .map((v) => v.trim())
    .filter(Boolean);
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
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  label: string;
  description?: string;
  disabled?: boolean;
}) {
  return (
    <label className="toggle-row">
      <span>
        <strong>{label}</strong>
        {description && <small>{description}</small>}
      </span>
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
  children,
}: {
  title: string;
  description?: string;
  children: ReactNode;
}) {
  return (
    <section className="panel">
      <div className="section-title">
        <h2>{title}</h2>
        {description && <p>{description}</p>}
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
export default function App() {
  const [data, setData] = useState<Snapshot>();
  const [page, setPage] = useState<Page>("Library");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [connectionError, setConnectionError] = useState("");
  const [player, setPlayer] = useState<Video>();
  const [showSetup, setShowSetup] = useState(false);
  const [search, setSearch] = useState("");
  const [setupDismissed, setSetupDismissed] = useState(false);
  const flushNotes = useRef<() => Promise<void>>(async () => {});
  const refresh = useCallback(async () => {
    try {
      setData(await invoke<Snapshot>("snapshot"));
      setConnectionError("");
    } catch (e) {
      setConnectionError(String(e));
    }
  }, []);
  useEffect(() => {
    if (!isTauri()) return;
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
      clearInterval(timer);
      listeners.forEach((p) => void p.then((unlisten) => unlisten()));
    };
  }, [refresh]);
  const task = async (fn: () => Promise<unknown>, message?: string) => {
    setBusy(true);
    setError("");
    try {
      await fn();
      await refresh();
      if (message) setNotice(message);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  const action = (action: string, ids: string[] = []) =>
    task(
      async () => {
        if (action === "quit") await flushNotes.current();
        await invoke("engine_action", { action, ids });
      },
      ["retry", "recheck-favorites"].includes(action)
        ? "Queued. The current check will finish first."
        : undefined,
    );
  const saveConfig = (config: Config) =>
    task(
      () => invoke("save_config", { value: config }),
      "Settings saved. The watcher reads changes on its next check.",
    );
  const openLocation = (kind: string, video?: Video) =>
    task(() =>
      invoke("open_location", {
        kind,
        id: video?.id ?? null,
        source: video?.source ?? null,
      }),
    );
  useEffect(() => {
    if (notice) {
      const timer = setTimeout(() => setNotice(""), 6500);
      return () => clearTimeout(timer);
    }
  }, [notice]);
  if (!isTauri())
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
  const savePreferences = (preferences: Preferences, autostart: boolean) =>
    task(
      () => invoke("save_preferences", { value: preferences, autostart }),
      "Preferences saved.",
    );
  const connected = data.connected;
  const status = data.stopping
    ? "Finishing check"
    : data.pending_mode === "login" || data.worker_mode === "login"
      ? "Connecting TikTok"
      : data.paused && data.worker_running
        ? "Paused"
        : data.worker_running
          ? "Watching"
          : "Stopped";
  return (
    <>
      <div className="app-shell">
        <aside className="sidebar">
          <div className="brand">
            <img src={icon} alt="" />
            <div>
              TikTok Archiver<small>YOUR PERSONAL COLLECTION</small>
            </div>
          </div>
          <div className="workspace-label">WORKSPACE</div>
          <nav>
            {nav.map(({ name, icon: Icon }) => (
              <button
                key={name}
                className={page === name ? "nav-item active" : "nav-item"}
                onClick={() => setPage(name)}
              >
                <Icon size={19} />
                {name}
                {name === "Library" && data.videos.length > 0 && (
                  <span className="nav-count">
                    {
                      data.videos.filter((v) => v.status === "downloaded")
                        .length
                    }
                  </span>
                )}
              </button>
            ))}
          </nav>
          <div className="sidebar-bottom">
            <div className="session">
              <span className={`status-dot ${connected ? "green" : ""}`} />
              <div>
                {connected ? "TikTok connected" : "TikTok disconnected"}
                <small>Stored on this computer</small>
              </div>
            </div>
            <button
              className="text-button help-link"
              onClick={() => setShowSetup(true)}
            >
              <CircleHelp size={16} />
              Setup guide <ChevronRight size={15} />
            </button>
            <small className="version">
              Desktop <AppVersion />
            </small>
          </div>
        </aside>
        <main>
          <header className="topbar">
            <span>
              <span className="breadcrumb">Workspace</span>
              <ChevronRight size={14} />
              {page}
            </span>
            <div className="top-actions">
              <span className="pill">
                <span
                  className={`status-dot ${data.worker_running && !data.paused ? "green" : ""}`}
                />
                {status}
              </span>
              <button
                className="icon-button"
                title="Open download folder"
                aria-label="Open download folder"
                disabled={busy}
                onClick={() => void openLocation("archive")}
              >
                <FolderOpen size={18} />
              </button>
            </div>
          </header>
          <div className="content">
            {(error || connectionError) && (
              <div className="alert error" role="alert">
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
            {data.last_error && (
              <div className="alert warning">
                <span>
                  <strong>The archiver needs a look.</strong> {data.last_error}
                </span>
                <button onClick={() => setPage("Activity")}>
                  View activity
                </button>
              </div>
            )}
            {data.stopping && (
              <div className="alert">
                <LoaderCircle size={16} className="spin" />
                The current check is finishing. Your next operation will begin
                afterward.
              </div>
            )}
            <Updates settings={page === "Settings"} flushRef={flushNotes} />
            {page === "Library" && (
              <>
                <div className="page-heading">
                  <div>
                    <div className="eyebrow">
                      SAVED FOR LATER. KEPT FOR GOOD.
                    </div>
                    <h1>Your library</h1>
                    <p>
                      The videos you care about, right here on your computer.
                    </p>
                  </div>
                  <button
                    className="primary"
                    disabled={busy || !connected || data.stopping}
                    onClick={() => void action("check")}
                  >
                    <RefreshCw size={17} />
                    Check now
                  </button>
                </div>
                <div className="stats">
                  <div>
                    <span>Saved videos</span>
                    <strong>
                      {data.videos
                        .filter((v) => v.status === "downloaded")
                        .length.toLocaleString()}
                    </strong>
                    <small>Ready to watch offline</small>
                  </div>
                  <div>
                    <span>Tracked creators</span>
                    <strong>
                      {
                        data.config.accounts.filter(
                          (a) => !a.endsWith(":false"),
                        ).length
                      }
                    </strong>
                    <small>
                      Plus{" "}
                      {data.config.download_fav
                        ? "your Favorites"
                        : "Favorites when enabled"}
                    </small>
                  </div>
                  <div>
                    <span>Archive size</span>
                    <strong>{bytes(data.total_bytes)}</strong>
                    <small>Files in your download folder</small>
                  </div>
                  <div>
                    <span>Last successful check</span>
                    <strong className="stat-date">
                      {date(data.last_success)}
                    </strong>
                    <small>{data.phase}</small>
                  </div>
                </div>
                <Library
                  data={data}
                  search={search}
                  setSearch={setSearch}
                  busy={busy}
                  play={setPlayer}
                  action={action}
                  openLocation={openLocation}
                  addCreators={() => setPage("Creators")}
                />
              </>
            )}
            {page === "Creators" && (
              <Creators data={data} busy={busy} saveConfig={saveConfig} />
            )}
            {page === "Activity" && (
              <ActivityPage
                data={data}
                busy={busy}
                action={action}
                openLocation={openLocation}
              />
            )}
            {page === "Discord" && (
              <Discord data={data} busy={busy} saveConfig={saveConfig} />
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
            {page === "Advanced" && (
              <Advanced
                data={data}
                busy={busy}
                task={task}
                action={action}
                openLocation={openLocation}
              />
            )}
            <div hidden={page !== "Todo"}>
              <Todo flushRef={flushNotes} />
            </div>
            <footer>
              <ShieldCheck size={14} />
              Your archive stays on this computer.
              <span>
                {connected
                  ? "Chrome session connected"
                  : "Connect TikTok to start archiving"}
              </span>
            </footer>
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
                  "This video could not play in the built-in player. Use Open in player to open it with your installed video app.",
                )
              }
            />
            <button onClick={() => void openLocation("video", player)}>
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
type Action = (action: string, ids?: string[]) => Promise<void>;
type Task = (fn: () => Promise<unknown>, message?: string) => Promise<void>;
type OpenLocation = (kind: string, video?: Video) => Promise<void>;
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
  const [filter, setFilter] = useState("all");
  const [creator, setCreator] = useState("all");
  const [pageNumber, setPageNumber] = useState(1);
  useEffect(() => {
    setPageNumber(1);
  }, [filter, creator, search]);
  const videos = data.videos.filter(
    (v) =>
      (filter === "all" ||
        (filter === "favorites" ? v.favorite : v.status === filter)) &&
      (creator === "all" || v.creator === creator) &&
      `${v.creator} ${v.id}`.toLowerCase().includes(search.toLowerCase()),
  );
  const pageCount = Math.max(1, Math.ceil(videos.length / 48));
  const currentPage = Math.min(pageNumber, pageCount);
  const visibleVideos = videos.slice((currentPage - 1) * 48, currentPage * 48);
  return (
    <>
      <div className="library-toolbar">
        <div className="tabs">
          {[
            ["all", "All videos"],
            ["favorites", "Favorites"],
            ["pending", "Pending"],
            ["failed", "Failed"],
            ["missing", "Missing"],
          ].map(([key, label]) => (
            <button
              key={key}
              className={filter === key ? "selected" : ""}
              onClick={() => setFilter(key)}
            >
              {key === "favorites" && <Heart size={14} />} {label}
            </button>
          ))}
        </div>
        <div className="filters">
          <div className="search">
            <Search size={16} />
            <input
              aria-label="Search videos"
              placeholder="Search creator or video ID"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
          </div>
          <select
            aria-label="Filter creator"
            value={creator}
            onChange={(e) => setCreator(e.target.value)}
          >
            <option value="all">All creators</option>
            {[...new Set(data.videos.map((v) => v.creator))].sort().map((c) => (
              <option key={c}>{c}</option>
            ))}
          </select>
        </div>
      </div>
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
                </div>
                <div className="card-actions">
                  <button
                    aria-label={`Open TikTok for ${v.id}`}
                    title="View on TikTok"
                    onClick={() => void openLocation("tiktok", v)}
                  >
                    <ExternalLink size={15} />
                  </button>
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
        {videos.length} video{videos.length === 1 ? "" : "s"} · duplicates in
        creator and Favorites folders appear separately
      </div>
      {pageCount > 1 && (
        <div className="pagination">
          <button
            disabled={currentPage === 1}
            onClick={() => setPageNumber(currentPage - 1)}
          >
            <ArrowLeft size={15} />
            Previous
          </button>
          <span>
            Page {currentPage} of {pageCount}
          </span>
          <button
            disabled={currentPage === pageCount}
            onClick={() => setPageNumber(currentPage + 1)}
          >
            Next
            <ArrowRight size={15} />
          </button>
        </div>
      )}
    </>
  );
}
function Creators({
  data,
  busy,
  saveConfig,
}: Shared & { saveConfig: (c: Config) => Promise<void> }) {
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
  return (
    <>
      <div className="page-heading">
        <div>
          <div className="eyebrow">MAKE IT YOURS</div>
          <h1>Creators & Favorites</h1>
          <p>Choose what the archiver keeps an eye on.</p>
        </div>
      </div>
      <Section
        title="Tracked creators"
        description="Existing posts and new posts are discovered when a creator is checked."
      >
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
          <button className="primary" disabled={busy || !input.trim()}>
            <Plus size={17} />
            Add creator
          </button>
        </form>
        {data.config.accounts.length ? (
          data.config.accounts.map((entry, index) => {
            const name = entry.replace(/:false$/, "");
            const enabled = !entry.endsWith(":false");
            const count = data.videos.filter(
              (v) => v.creator === name && v.status === "downloaded",
            ).length;
            return (
              <div className="creator-row" key={`${entry}:${index}`}>
                <div className="avatar">{name.slice(0, 1).toUpperCase()}</div>
                <div className="creator-name">
                  <strong>@{name}</strong>
                  <small>{count} saved videos</small>
                </div>
                <span className={`badge ${enabled ? "downloaded" : ""}`}>
                  {enabled ? "Tracking" : "Paused"}
                </span>
                <button
                  disabled={busy}
                  onClick={() =>
                    void saveConfig({
                      ...data.config,
                      accounts: data.config.accounts.map((a, i) =>
                        i === index ? `${name}${enabled ? ":false" : ""}` : a,
                      ),
                    })
                  }
                >
                  {enabled ? <Pause size={15} /> : <Play size={15} />}{" "}
                  {enabled ? "Pause" : "Track"}
                </button>
                <button
                  className="icon-button"
                  aria-label={`Remove ${name}`}
                  disabled={busy}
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
          })
        ) : (
          <Empty
            title="Who do you want to keep?"
            description="Paste a profile link or type a creator's username above."
          />
        )}
        <p className="hint">
          Removing a creator stops tracking. Their saved videos stay in your
          library.
        </p>
      </Section>
      <Section
        title="Your TikTok Favorites"
        description="Archive Favorites from the TikTok account connected on this computer."
      >
        <Toggle
          checked={data.config.download_fav}
          disabled={busy}
          onChange={(v) => void saveConfig({ ...data.config, download_fav: v })}
          label="Save my Favorites"
          description="Favorites are kept in their own folder."
        />
        <Toggle
          checked={data.config.poll_accounts}
          disabled={busy}
          onChange={(v) =>
            void saveConfig({ ...data.config, poll_accounts: v })
          }
          label="Check creator profiles"
          description="Turn this off to watch only your Favorites."
        />
      </Section>
    </>
  );
}
function ActivityPage({
  data,
  busy,
  action,
  openLocation,
}: Shared & { action: Action; openLocation: OpenLocation }) {
  const [level, setLevel] = useState("all");
  return (
    <>
      <div className="page-heading">
        <div>
          <div className="eyebrow">BEHIND THE SCENES</div>
          <h1>Activity</h1>
          <p>Know what is happening and what needs your attention.</p>
        </div>
        <button disabled={busy} onClick={() => void openLocation("logs")}>
          <FolderOpen size={16} />
          Open logs
        </button>
      </div>
      <Section title="Archiver status">
        <div className="status-banner">
          <div className="status-orb">
            <RefreshCw size={24} />
          </div>
          <div>
            <h3>{data.phase}</h3>
            <p>Last successful check: {date(data.last_success)}</p>
            {data.pending_mode && (
              <small>Next operation: {data.pending_mode}</small>
            )}
          </div>
        </div>
        <div className="button-row">
          <button
            className="primary"
            disabled={busy || !data.connected || data.stopping}
            onClick={() => void action("check")}
          >
            <RefreshCw size={16} />
            Check now
          </button>
          <button
            disabled={busy || !data.connected}
            onClick={() => void action(data.paused ? "resume" : "pause")}
          >
            {data.paused ? <Play size={16} /> : <Pause size={16} />}{" "}
            {data.paused ? "Resume" : "Pause"}
          </button>
          <button
            disabled={busy || data.stopping}
            onClick={() => void action(data.worker_running ? "stop" : "start")}
          >
            {data.worker_running ? "Stop archiver" : "Start archiver"}
          </button>
        </div>
        <p className="hint">
          Pause and stop let an active check finish. Scheduled checks wait about
          5 minutes between cycles.
        </p>
      </Section>
      <Section
        title="Recent activity"
        description="Live output from this desktop session. Older details are available in Advanced → Logs."
      >
        <div className="tabs small-tabs">
          {["all", "warning", "error"].map((l) => (
            <button
              key={l}
              className={level === l ? "selected" : ""}
              onClick={() => setLevel(l)}
            >
              {l === "all"
                ? "Everything"
                : l === "warning"
                  ? "Warnings"
                  : "Errors"}
            </button>
          ))}
        </div>
        <div className="activity-list">
          {data.activity
            .filter((a) => level === "all" || a.level === level)
            .map((item, i) => (
              <div className="activity-row" key={`${item.time}:${i}`}>
                <span className={`activity-dot ${item.level}`} />
                <time>{date(item.time)}</time>
                <p>{item.message}</p>
              </div>
            ))}
          {!data.activity.length && (
            <p className="hint">
              Your activity will appear here when the archiver starts.
            </p>
          )}
        </div>
      </Section>
    </>
  );
}
function Discord({
  data,
  busy,
  saveConfig,
}: Shared & { saveConfig: (c: Config) => Promise<void> }) {
  const [draft, setDraft] = useState(data.config.discord_uploads);
  const [limit, setLimit] = useState(
    data.config.discord_max_upload_bytes / 1e6,
  );
  const sources = [
    ...new Set([
      ...data.config.accounts.map((a) => a.replace(/:false$/, "")),
      "favorite",
      ...Object.keys(draft),
    ]),
  ];
  const jobs = Object.values(data.uploads) as {
    source?: string;
    upload_source?: string;
    id?: string | number;
    status?: unknown;
    last_error?: string;
  }[];
  return (
    <>
      <div className="page-heading">
        <div>
          <div className="eyebrow">OPTIONAL CONNECTIONS</div>
          <h1>Send to Discord</h1>
          <p>Send new downloads to channels you choose.</p>
        </div>
      </div>
      <div className="callout">
        <MessageCircle size={21} />
        <div>
          <strong>Your local archive always comes first.</strong>
          <p>
            Uploads are off until enabled. Only the video is sent. Existing
            videos are not automatically uploaded, and failed uploads are not
            retried.
          </p>
        </div>
      </div>
      <Section
        title="Upload destinations"
        description="Create an incoming webhook in your Discord channel, then paste its URL here."
      >
        {sources.map((source) => {
          const row = draft[source] ?? { enabled: false, webhook_url: "" };
          return (
            <div className="discord-row" key={source}>
              <Toggle
                label={source === "favorite" ? "My Favorites" : `@${source}`}
                checked={row.enabled}
                onChange={(enabled) =>
                  setDraft({ ...draft, [source]: { ...row, enabled } })
                }
              />
              <label className="field">
                <span>Webhook URL</span>
                <input
                  type="password"
                  autoComplete="off"
                  placeholder="https://discord.com/api/webhooks/…"
                  value={row.webhook_url}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      [source]: { ...row, webhook_url: e.target.value },
                    })
                  }
                />
              </label>
            </div>
          );
        })}
        <label className="field compact">
          <span>Maximum upload size (MB)</span>
          <input
            type="number"
            min="0.1"
            step="0.1"
            value={limit}
            onChange={(e) => setLimit(Number(e.target.value))}
          />
          <small>
            Files above this size are kept locally and skipped for Discord.
          </small>
        </label>
        <button
          className="primary"
          disabled={busy}
          onClick={() =>
            void saveConfig({
              ...data.config,
              discord_uploads: draft,
              discord_max_upload_bytes: Math.round(limit * 1e6),
            })
          }
        >
          <Check size={16} />
          Save Discord settings
        </button>
      </Section>
      <Section title="Upload history">
        {jobs.length ? (
          <div className="upload-list">
            {jobs.map((job, i) => (
              <div className="upload-row" key={i}>
                <span>
                  {job.upload_source ?? job.source ?? "Video"} ·{" "}
                  {String(job.id ?? "")}
                </span>
                <code>
                  {typeof job.status === "string"
                    ? job.status
                    : JSON.stringify(job.status)}
                </code>
                {job.last_error && <small>{job.last_error}</small>}
              </div>
            ))}
          </div>
        ) : (
          <p className="hint">
            No uploads yet. Enabled sources will send their next completed
            downloads.
          </p>
        )}
      </Section>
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
  const [prefs, setPrefs] = useState(data.preferences);
  const [startup, setStartup] = useState(data.autostart);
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
          <div className="eyebrow">JUST THE WAY YOU LIKE IT</div>
          <h1>Settings</h1>
          <p>Your account, files, and desktop preferences.</p>
        </div>
        <button onClick={setup}>Open setup guide</button>
      </div>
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
            <p>Sign in through Chrome. TikTok handles your password.</p>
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
        <p className="hint">
          To sign out, stop the archiver in Activity and wait for its check to
          finish.
        </p>
      </Section>
      <Section
        title="Download folder"
        description="Saved videos are grouped by creator, with Favorites in a separate folder."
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
      <Section title="Desktop behavior">
        <Toggle
          checked={startup}
          onChange={setStartup}
          label="Start with Windows"
          description="Launch quietly in the system tray when you sign in to Windows."
        />
        <Toggle
          checked={prefs.close_to_tray}
          onChange={(v) => setPrefs({ ...prefs, close_to_tray: v })}
          label="Keep archiving when I close the window"
          description="The tray icon stays available. Choose Quit from its menu to exit."
        />
        <Toggle
          checked={prefs.visible_browser}
          onChange={(v) => setPrefs({ ...prefs, visible_browser: v })}
          label="Show the browser while archiving"
          description="Useful for advanced troubleshooting. Changes take effect after the current check."
        />
        <button
          className="primary"
          disabled={busy}
          onClick={() => void savePreferences(prefs, startup)}
        >
          Save desktop preferences
        </button>
      </Section>
      <Section title="About your archive">
        <p>
          TikTok Archiver <AppVersion /> · Windows desktop
        </p>
        <p>
          The app uses your local Chrome session for discovery and public
          downloader services for video files. An optional Discord connection
          sends enabled downloads to your selected channels.
        </p>
        <p className="hint">
          Setup and saved sessions belong to this desktop app. Your existing
          command-line or PM2 installation is separate.
        </p>
        <button onClick={() => void openLocation("data")}>
          <FolderOpen size={16} />
          Open app data
        </button>
      </Section>
    </>
  );
}
function Advanced({
  data,
  busy,
  task,
  action,
  openLocation,
}: Shared & { task: Task; action: Action; openLocation: OpenLocation }) {
  const [tab, setTab] = useState("configuration");
  const [yaml, setYaml] = useState("");
  const [logs, setLogs] = useState("");
  const [level, setLevel] = useState("errors");
  const [ids, setIds] = useState("");
  useEffect(() => {
    void invoke<string>("get_config_yaml").then(setYaml);
  }, []);
  const loadLogs = (l: string) =>
    task(async () => setLogs(await invoke<string>("read_logs", { level: l })));
  const exportReport = () =>
    task(async () => {
      const path = await save({
        title: "Export troubleshooting report",
        defaultPath: "tiktok-archiver-diagnostics.txt",
        filters: [{ name: "Text report", extensions: ["txt"] }],
      });
      if (path) await invoke("export_diagnostics", { path });
    }, "Diagnostics exported without saved cookies or configuration files.");
  return (
    <>
      <div className="page-heading">
        <div>
          <div className="eyebrow">MORE CONTROL WHEN YOU NEED IT</div>
          <h1>Advanced</h1>
          <p>Direct configuration, detailed logs, and targeted recovery.</p>
        </div>
      </div>
      <div className="tabs advanced-tabs">
        {[
          ["configuration", "Configuration"],
          ["logs", "Logs"],
          ["tools", "Recovery tools"],
        ].map(([key, label]) => (
          <button
            key={key}
            className={tab === key ? "selected" : ""}
            onClick={() => {
              setTab(key);
              if (key === "logs") void loadLogs(level);
            }}
          >
            {label}
          </button>
        ))}
      </div>
      {tab === "configuration" && (
        <>
          <Section title="Download providers">
            <p>
              Providers are tried in order. All valid MP4s are kept at their
              supplied resolution.
            </p>
            <div className="button-row">
              {["ttsave", "documentaves"].map((provider) => (
                <label className="checkbox-label" key={provider}>
                  <input
                    type="checkbox"
                    checked={data.config.download_providers.includes(provider)}
                    onChange={(e) =>
                      void task(() =>
                        invoke("save_config", {
                          value: {
                            ...data.config,
                            download_providers: e.target.checked
                              ? [...data.config.download_providers, provider]
                              : data.config.download_providers.filter(
                                  (p) => p !== provider,
                                ),
                          },
                        }),
                      )
                    }
                  />
                  {provider === "ttsave" ? "TTSave" : "Documentaves"}
                </label>
              ))}
            </div>
          </Section>
          <Section
            title="Raw configuration"
            description="The same config.yaml format used by the original archiver. Webhook URLs are visible here; keep this private."
          >
            <textarea
              className="code-editor"
              aria-label="Raw YAML configuration"
              spellCheck={false}
              value={yaml}
              onChange={(e) => setYaml(e.target.value)}
            />
            <div className="button-row">
              <button
                className="primary"
                disabled={busy}
                onClick={() =>
                  void task(
                    () => invoke("save_config_yaml", { yaml }),
                    "Configuration saved.",
                  )
                }
              >
                Validate & save
              </button>
              <button
                disabled={busy}
                onClick={() =>
                  void task(async () =>
                    setYaml(await invoke<string>("get_config_yaml")),
                  )
                }
              >
                Reload saved
              </button>
              <button onClick={() => void openLocation("config")}>
                Open file
              </button>
            </div>
          </Section>
        </>
      )}
      {tab === "logs" && (
        <Section title="Detailed logs">
          <div className="button-row">
            <select
              aria-label="Log type"
              value={level}
              onChange={(e) => {
                setLevel(e.target.value);
                void loadLogs(e.target.value);
              }}
            >
              <option value="errors">Recoverable errors</option>
              <option value="critical">Critical errors</option>
              <option value="info">Routine activity</option>
              <option value="diagnostic">Diagnostics</option>
            </select>
            <button disabled={busy} onClick={() => void loadLogs(level)}>
              <RefreshCw size={15} />
              Refresh
            </button>
            <button disabled={busy} onClick={() => void exportReport()}>
              <ArrowDownToLine size={16} />
              Export diagnostics
            </button>
          </div>
          <pre className="log-view">
            {logs || "No entries in this log yet."}
          </pre>
          <p className="hint">
            Showing the most recent 200 KB. Detailed logs may include creator
            names and local paths.
          </p>
        </Section>
      )}
      {tab === "tools" && (
        <>
          <Section
            title="Targeted video recovery"
            description="Enter discovered video IDs separated by spaces, commas, or new lines."
          >
            <textarea
              className="ids-input"
              aria-label="Video IDs"
              placeholder="7000000000000000009"
              value={ids}
              onChange={(e) => setIds(e.target.value)}
            />
            <div className="button-row">
              <button
                className="primary"
                disabled={busy || !ids.trim()}
                onClick={() => void action("retry", idsFrom(ids))}
              >
                <RefreshCw size={16} />
                Retry these downloads
              </button>
              <button
                disabled={busy || !ids.trim()}
                onClick={() =>
                  void task(async () => {
                    if (
                      await confirm(
                        "Remove only these Favorites discovery records? Their video files stay on disk, and TikTok can rediscover them on the next check.",
                        { title: "Recheck Favorites", kind: "warning" },
                      )
                    )
                      await invoke("engine_action", {
                        action: "recheck-favorites",
                        ids: idsFrom(ids),
                      });
                  }, "Favorites recheck queued.")
                }
              >
                Recheck Favorites records
              </button>
            </div>
            <p className="hint">
              Recovery waits for the current check before using the browser.
              Discord uploads retain their original one-attempt behavior.
            </p>
          </Section>
          <Section title="Engine controls">
            <div className="button-row">
              <button
                disabled={busy || !data.connected || data.stopping}
                onClick={() => void action("restart")}
              >
                Restart archiver worker
              </button>
              <button disabled={busy} onClick={() => void openLocation("data")}>
                Open app data
              </button>
              <button disabled={busy} onClick={() => void action("quit")}>
                Quit after current check
              </button>
            </div>
            <p className="hint">
              Restarting affects this desktop worker only. It does not control
              PM2.
            </p>
          </Section>
        </>
      )}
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
            A little setup.
            <br />A lasting collection.
          </h2>
          <p>Your favorite creators and videos, saved automatically.</p>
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
          <small>LOCAL FILES. YOUR COLLECTION.</small>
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
