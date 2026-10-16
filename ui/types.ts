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
  archive_stories?: boolean;
  story_creators?: Record<string, boolean>;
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
export interface StoryAsset {
  index: number;
  media_type: "photo" | "video" | "unknown";
  path: string;
  bytes: number;
  width?: number;
  height?: number;
  duration?: number;
}
export interface Story {
  id: string;
  creator: string;
  folder: string;
  url: string;
  media_type: "photo" | "video" | "unknown";
  status: "downloaded" | "pending" | "failed" | "missing" | "unavailable";
  attempts: number;
  error?: string;
  error_kind?: string;
  next_attempt_at?: string;
  discovered_at: string;
  published_at?: string;
  completed_at?: string;
  expected_assets: number;
  assets: StoryAsset[];
}
export interface StoryCheck {
  last_checked_at: string;
  outcome: "no_stories" | "complete" | "partial" | "blocked" | "failed";
  message?: string;
  stories_seen: number;
  archived: number;
  failed: number;
  consecutive_failures: number;
  next_check_at?: string;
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
  stories?: Story[];
  story_checks?: Record<string, StoryCheck>;
}
