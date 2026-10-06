import { invoke as nativeInvoke, convertFileSrc as nativeFileSrc, isTauri } from "@tauri-apps/api/core";
import { listen as nativeListen, type EventCallback } from "@tauri-apps/api/event";
import { getVersion as nativeVersion } from "@tauri-apps/api/app";
import { open as nativeOpen, confirm as nativeConfirm } from "@tauri-apps/plugin-dialog";
import { version } from "../package.json";

// The same production bundle runs in WebView2 and the installed HTTP interface.
export const isBrowserPreview = !isTauri();
export const isAppAvailable = () => isTauri() || isBrowserPreview;
async function invokeRaw<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!isBrowserPreview) return nativeInvoke<T>(command, args);
  const response = await fetch("/__preview/invoke", {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ command, args }),
  });
  // An empty or non-JSON body means the preview middleware isn't loaded, e.g. a
  // stale Vite server that didn't pick up a config change.
  const result = await response.json().catch(() => {
    throw new Error(`Browser interface unavailable (HTTP ${response.status}). Make sure TikTok Archiver is running.`);
  });
  if (!response.ok) throw new Error(result.error || "Browser preview request failed");
  return result as T;
}
const backgroundReads = new Set(["snapshot", "get_notes", "get_config_yaml", "read_logs", "update_status", "check_update"]);
export async function invoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  try { return await invokeRaw<T>(command, args); }
  catch (error) {
    // Include autosaves on nested pages in the app's error toast channel.
    if (!backgroundReads.has(command)) window.dispatchEvent(new CustomEvent("archiver-ui-error", { detail: String(error) }));
    throw error;
  }
}
export const convertFileSrc = (path: string) => isBrowserPreview
  ? `/__preview/media?path=${encodeURIComponent(path)}` : nativeFileSrc(path);
export async function listen<T>(event: string, handler: EventCallback<T>) {
  return isBrowserPreview ? () => {} : nativeListen(event, handler);
}
export const getVersion = () => isBrowserPreview ? Promise.resolve(version) : nativeVersion();
export async function open(options: Parameters<typeof nativeOpen>[0] = {}) {
  return isBrowserPreview ? window.prompt(options?.title || "Enter a local path") : nativeOpen(options);
}
export async function confirm(message: string, options?: Parameters<typeof nativeConfirm>[1]) {
  return isBrowserPreview ? window.confirm(message) : nativeConfirm(message, options);
}
