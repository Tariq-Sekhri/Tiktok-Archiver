import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { invoke, convertFileSrc, isAppAvailable, listen, getVersion, open, confirm } from "./runtime";
import {
  Archive,
  ArrowDownToLine,
  ArrowLeft,
  ArrowRight,
  Check,
  ChevronRight,
  CircleHelp,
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
  "Library" | "Creators" | "Discord" | "Todo" | "Settings" | "Advanced";
const nav = [
  { name: "Library", icon: LayoutGrid },
  { name: "Creators", icon: Users },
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
function ArchiveSummary({ data }: { data: Snapshot }) {
  const stats = [
    ["Saved videos", data.videos.filter((video) => video.status === "downloaded").length.toLocaleString()],
    ["Tracked creators", `${data.config.accounts.filter((account) => !account.endsWith(":false")).length}${data.config.download_fav ? " + Favorites" : ""}`],
    ["Archive size", bytes(data.total_bytes)],
    ["Last successful check", date(data.last_success)],
  ];
  return <dl className="archive-summary" aria-label="About your archive">
    {stats.map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value}</dd></div>)}
  </dl>;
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
    if (!isAppAvailable()) return;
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
            {!data.preferences.setup_complete && <button
              className="text-button help-link"
              onClick={() => setShowSetup(true)}
            >
              <CircleHelp size={16} />
              Setup guide <ChevronRight size={15} />
            </button>}
            <small className="version">
              Desktop <AppVersion />
            </small>
          </div>
        </aside>
        <main>
          <header className="topbar">
            <div className="header-status" role="status">
              <strong>{data.phase}</strong>
              <small>Last successful check: {date(data.last_success)}</small>
              {data.pending_mode && (
                <small>Next operation: {data.pending_mode}</small>
              )}
            </div>
            <div className="top-actions">
              <div className="archiver-controls" aria-label="Archiver controls">
                <button
                  className="primary"
                  disabled={busy || !data.connected || data.stopping}
                  onClick={() => void action("check")}
                >
                  <RefreshCw size={16} /> Check now
                </button>
                <button
                  disabled={busy || !data.connected}
                  onClick={() => void action(data.paused ? "resume" : "pause")}
                >
                  {data.paused ? <Play size={16} /> : <Pause size={16} />}
                  {data.paused ? "Resume" : "Pause"}
                </button>
                <button
                  disabled={busy || data.stopping}
                  onClick={() =>
                    void action(data.worker_running ? "stop" : "start")
                  }
                >
                  {data.worker_running ? "Stop archiver" : "Start archiver"}
                </button>
              </div>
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
          <div className={`content${page === "Library" ? " library-content" : ""}`}>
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
                <div className="page-heading library-heading">
                  <div>
                    <h1>Your library</h1>
                    <p>
                      The videos you care about, right here on your computer.
                    </p>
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
                  addCreators={() => setPage("Creators")}
                />
              </>
            )}
            {page === "Creators" && (
              <Creators data={data} busy={busy} saveConfig={saveConfig} />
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
          data.config.accounts
            .map((entry, index) => ({ entry, index }))
            .sort(
              (a, b) =>
                Number(a.entry.endsWith(":false")) -
                  Number(b.entry.endsWith(":false")) ||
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
  const [adding, setAdding] = useState(false);
  const [newWebhook, setNewWebhook] = useState("");
  const [newSource, setNewSource] = useState("");
  const [newNickname, setNewNickname] = useState("");
  const [sourceEnabled, setSourceEnabled] = useState<Record<string, boolean>>(
    () => ({ ...data.config.discord_source_enabled }),
  );
  const [collapsedSources, setCollapsedSources] = useState<Record<string, boolean>>({});
  const [limit, setLimit] = useState(
    data.config.discord_max_upload_bytes / 1e6,
  );
  const sources = [
    ...new Set([
      ...data.config.accounts.map((a) => a.replace(/:false$/, "")),
      "favorite",
      ...draft.map((destination) => destination.source),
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
      <Section
        title="Upload destinations"
        description="Manage webhooks by creator. The creator switch pauses all their uploads and remembers each webhook's setting."
      >
        <button disabled={busy || adding} onClick={() => setAdding(true)}>
          <Plus size={16} /> Add destination
        </button>
        {adding && (
          <form
            className="discord-add"
            onSubmit={(event) => {
              event.preventDefault();
              const webhook_url = newWebhook.trim();
              if (!webhook_url || !newSource) return;
              if (
                !draft.some(
                  (row) =>
                    row.source === newSource && row.webhook_url === webhook_url,
                )
              ) {
                setDraft([
                  ...draft,
                  {
                    key: crypto.randomUUID(),
                    source: newSource,
                    webhook_url,
                    nickname: newNickname.trim(),
                    enabled: false,
                  },
                ]);
              }
              setNewWebhook("");
              setNewSource("");
              setNewNickname("");
              setAdding(false);
            }}
          >
            <label className="field">
              <span>Nickname</span>
              <input
                value={newNickname}
                placeholder="e.g. Archive channel"
                onChange={(event) => setNewNickname(event.target.value)}
              />
            </label>
            <label className="field">
              <span>Webhook URL</span>
              <input
                type="url"
                autoComplete="off"
                autoFocus
                required
                value={newWebhook}
                onChange={(event) => setNewWebhook(event.target.value)}
              />
            </label>
            <label className="field">
              <span>Source</span>
              <select
                required
                value={newSource}
                onChange={(event) => setNewSource(event.target.value)}
              >
                <option value="" disabled>
                  Choose a creator or Favorites
                </option>
                {sources.map((source) => (
                  <option key={source} value={source}>
                    {source === "favorite" ? "My Favorites" : `@${source}`}
                  </option>
                ))}
              </select>
            </label>
            <div className="discord-actions">
              <button
                className="primary"
                type="submit"
                disabled={busy || !newWebhook.trim() || !newSource}
              >
                <Plus size={16} /> Add
              </button>
              <button
                type="button"
                onClick={() => {
                  setAdding(false);
                  setNewWebhook("");
                  setNewSource("");
                  setNewNickname("");
                }}
              >
                Cancel
              </button>
            </div>
          </form>
        )}
        {!draft.length && !adding && (
          <p className="hint">
            No destinations yet. Add one to send a creator’s videos or Favorites
            to Discord.
          </p>
        )}
        {sources
          .filter((source) => draft.some((row) => row.source === source))
          .map((source) => {
            const destinations = draft.filter((row) => row.source === source);
            const enabled = sourceEnabled[source] ?? true;
            const collapsed = collapsedSources[source] ?? true;
            const sourceLabel =
              source === "favorite" ? "My Favorites" : `@${source}`;
            return (
              <div className="discord-group" key={source}>
                <div className="discord-group-heading">
                  <button
                    type="button"
                    className="discord-group-collapse"
                    aria-label={`${collapsed ? "Expand" : "Collapse"} ${sourceLabel} webhooks`}
                    aria-expanded={!collapsed}
                    aria-controls={`discord-destinations-${source}`}
                    title={collapsed ? "Expand webhooks" : "Collapse webhooks"}
                    onClick={() => setCollapsedSources((current) => ({
                      ...current,
                      [source]: !collapsed,
                    }))}
                  >
                    <ChevronRight size={18} />
                    <span className="discord-group-label">
                      <strong>{sourceLabel}</strong>
                      <small>{`${destinations.filter((row) => row.enabled).length} of ${destinations.length} webhooks enabled${enabled ? "" : " · Uploads paused"}`}</small>
                    </span>
                  </button>
                  <Toggle
                    label={sourceLabel}
                    switchOnly
                    checked={enabled}
                    disabled={busy}
                    onChange={(value) =>
                      setSourceEnabled({ ...sourceEnabled, [source]: value })
                    }
                  />
                  <button
                    disabled={busy || adding}
                    onClick={() => {
                      setNewSource(source);
                      setAdding(true);
                    }}
                  >
                    <Plus size={16} /> Add webhook
                  </button>
                </div>
                <div
                  className="discord-destinations"
                  id={`discord-destinations-${source}`}
                  hidden={collapsed}
                >
                  {destinations.map((row, index) => {
                    return (
                      <div className="discord-row" key={row.key}>
                        <Toggle
                          label={row.nickname?.trim() || `Webhook ${index + 1}`}
                          description={
                            enabled ? undefined : "Paused by creator switch"
                          }
                          checked={row.enabled}
                          disabled={busy}
                          onChange={(enabled) =>
                            setDraft(
                              draft.map((item) =>
                                item.key === row.key
                                  ? { ...item, enabled }
                                  : item,
                              ),
                            )
                          }
                        />
                        <details className="discord-edit">
                          <summary>Edit webhook</summary>
                          <label className="field">
                            <span>Nickname</span>
                            <input
                              value={row.nickname ?? ""}
                              placeholder={`Webhook ${index + 1}`}
                              onChange={(event) =>
                                setDraft(
                                  draft.map((item) =>
                                    item.key === row.key
                                      ? {
                                          ...item,
                                          nickname: event.target.value,
                                        }
                                      : item,
                                  ),
                                )
                              }
                            />
                          </label>
                          <label className="field">
                            <span>Webhook URL</span>
                            <input
                              type="text"
                              autoComplete="off"
                              value={row.webhook_url}
                              onChange={(e) =>
                                setDraft(
                                  draft.map((item) =>
                                    item.key === row.key
                                      ? { ...item, webhook_url: e.target.value }
                                      : item,
                                  ),
                                )
                              }
                            />
                          </label>
                          <div className="discord-actions">
                            <label className="field">
                              <span>Source</span>
                              <select
                                value={row.source}
                                onChange={(event) =>
                                  setDraft(
                                    draft.map((item) =>
                                      item.key === row.key
                                        ? {
                                            ...item,
                                            source: event.target.value,
                                          }
                                        : item,
                                    ),
                                  )
                                }
                              >
                                {sources.map((source) => (
                                  <option key={source} value={source}>
                                    {source === "favorite"
                                      ? "My Favorites"
                                      : `@${source}`}
                                  </option>
                                ))}
                              </select>
                            </label>
                            <button
                              aria-label="Remove destination"
                              onClick={() =>
                                setDraft(
                                  draft.filter((item) => item.key !== row.key),
                                )
                              }
                            >
                              <Trash2 size={16} /> Remove
                            </button>
                          </div>
                        </details>
                      </div>
                    );
                  })}
                </div>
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
              discord_uploads: draft.reduce<Config["discord_uploads"]>(
                (uploads, { source, enabled, webhook_url, nickname }) => {
                  (uploads[source] ??= []).push({
                    enabled,
                    webhook_url: webhook_url.trim(),
                    nickname: nickname?.trim() ?? "",
                  });
                  return uploads;
                },
                {},
              ),
              discord_source_enabled: sourceEnabled,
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
          To sign out, stop the archiver using the header and wait for its check
          to finish.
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
      <Section title="About TikTok Archiver">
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
  const [ids, setIds] = useState("");
  return (
    <>
      <div className="page-heading">
        <div>
          <div className="eyebrow">MORE CONTROL WHEN YOU NEED IT</div>
          <h1>Advanced</h1>
          <p>Download providers and targeted recovery.</p>
        </div>
      </div>
      <div className="tabs advanced-tabs">
        {[
          ["configuration", "Configuration"],
          ["tools", "Recovery tools"],
        ].map(([key, label]) => (
          <button
            key={key}
            className={tab === key ? "selected" : ""}
            onClick={() => {
              setTab(key);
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
        </>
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
