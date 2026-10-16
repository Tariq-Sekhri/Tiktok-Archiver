export interface Config {
  accounts: string[];
  download_dir: string;
  download_fav: boolean;
  poll_accounts: boolean;
  poll_interval_minutes?: number;
  download_providers: string[];
  discord_max_upload_bytes: number;
  discord_source_enabled?: Record<string, boolean>;
  discord_saved_webhooks?: { id: string; name: string; webhook_url: string }[];
  discord_saved_webhooks_migrated?: boolean;
  discord_uploads: Record<
    string,
    { enabled: boolean; webhook_url: string; nickname?: string }[]
  >;
  tracking_schedules?: TrackingSchedule[];
  creator_schedules?: Record<string, string>;
}
export interface TrackingSchedule {
  id: string;
  name: string;
  interval_minutes: number;
}
export interface Preferences {
  setup_complete: boolean;
  watcher_enabled: boolean;
  close_to_tray: boolean;
  visible_browser: boolean;
  download_notifications: boolean;
}
export interface Video {
  id: string;
  creator: string;
  source: string;
  favorite: boolean;
  url: string;
  status: "downloaded" | "pending" | "failed" | "missing";
  confirmed_unavailable?: boolean;
  failures?: number;
  resolution?: { width: number; height: number };
  duration?: number;
  downloaded_at?: string;
  path: string;
  bytes: number;
  available: boolean;
}
export interface Activity {
  time: string;
  level: string;
  message: string;
}
export interface Snapshot {
  config: Config;
  preferences: Preferences;
  autostart: boolean;
  connected: boolean;
  chrome_available: boolean;
  data_dir: string;
  videos: Video[];
  total_bytes: number;
  worker_running: boolean;
  worker_mode: string;
  pending_mode?: string;
  stopping: boolean;
  phase: string;
  next_run_at?: string;
  run_started_at?: string;
  avg_run_seconds?: number;
  last_run_seconds?: number;
  quitting?: boolean;
  login_ready: boolean;
  last_success?: string;
  last_error?: string;
  paused: boolean;
  activity: Activity[];
  uploads: Record<string, unknown>;
  health: {
    status?: "" | "recovering" | "blocked" | "degraded" | "attention";
    message?: string;
    last_error?: string;
    consecutive_failures?: number;
    streak_started_at?: string;
  };
  creator_checks?: Record<string, string>;
}
