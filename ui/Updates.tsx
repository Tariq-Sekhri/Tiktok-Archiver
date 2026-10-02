import { useEffect, useState, type MutableRefObject } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getVersion } from "@tauri-apps/api/app";
import { confirm } from "@tauri-apps/plugin-dialog";

type UpdateStatus = {
  phase: string;
  version: string | null;
  notes: string | null;
  downloaded: number;
  total: number | null;
  error: string | null;
};
export default function Updates({
  settings,
  flushRef,
}: {
  settings: boolean;
  flushRef: MutableRefObject<() => Promise<void>>;
}) {
  const [status, setStatus] = useState<UpdateStatus>();
  const [version, setVersion] = useState("");
  const [working, setWorking] = useState(false);
  const [localError, setLocalError] = useState("");
  const [dismissed, setDismissed] = useState(false);
  useEffect(() => {
    let active = true;
    void getVersion().then((v) => {
      if (active) setVersion(v);
    });
    void invoke<UpdateStatus>("check_update")
      .then((s) => {
        if (active) setStatus(s);
      })
      .catch((e) => {
        if (active) setLocalError(String(e));
      });
    const timer = setInterval(() => {
      void invoke<UpdateStatus>("update_status")
        .then((s) => {
          if (active) setStatus(s);
        })
        .catch(() => {});
    }, 500);
    return () => {
      active = false;
      clearInterval(timer);
    };
  }, []);
  const running =
    working ||
    ["downloading", "waiting", "installing"].includes(status?.phase ?? "");
  const check = async () => {
    setLocalError("");
    setDismissed(false);
    setWorking(true);
    try {
      setStatus(await invoke<UpdateStatus>("check_update"));
    } catch (e) {
      setLocalError(String(e));
    } finally {
      setWorking(false);
    }
  };
  const install = async () => {
    if (
      !(await confirm(
        "Save your Todo notes, finish the current archive operation, and install this update? The app will restart afterward.",
        { title: "Install update", kind: "info" },
      ))
    )
      return;
    setWorking(true);
    setLocalError("");
    try {
      await flushRef.current();
      await invoke("install_update");
    } catch (e) {
      setLocalError(String(e));
    } finally {
      setWorking(false);
    }
  };
  const available = !!status?.version;
  if (!settings && (!available || dismissed) && !running) return null;
  const text =
    status?.phase === "checking"
      ? "Checking for updates…"
      : status?.phase === "downloading"
        ? "Downloading and verifying update…"
        : status?.phase === "waiting"
          ? "Waiting for the current archive operation to finish…"
          : status?.phase === "installing"
            ? "Installing update. The app will restart…"
            : status?.phase === "current"
              ? "You’re up to date."
              : available
                ? `Version ${status?.version} is available.`
                : "Updates are checked when the app opens. Installation is your choice.";
  return (
    <div className={running ? "update-overlay" : ""}>
      <section className="update-card" aria-live="polite">
        <strong>App updates{version ? ` · ${version}` : ""}</strong>
        <p>{text}</p>
        {status?.notes && (
          <details>
            <summary>What’s new</summary>
            <p className="update-notes">{status.notes}</p>
          </details>
        )}
        {status?.phase === "downloading" && (
          <>
            <progress
              value={status.total ? status.downloaded : undefined}
              max={status.total ?? undefined}
              aria-label="Update download"
            />
            <p>
              {(status.downloaded / 1048576).toFixed(1)} MB
              {status.total
                ? ` of ${(status.total / 1048576).toFixed(1)} MB`
                : ""}
            </p>
          </>
        )}
        {(localError || (settings && status?.error)) && (
          <p className="warning-text" role="alert">
            {localError || status?.error}
          </p>
        )}
        {!running && (
          <div className="button-row">
            <button
              disabled={status?.phase === "checking"}
              onClick={() => void check()}
            >
              Check for updates
            </button>
            {available && (
              <button className="primary" onClick={() => void install()}>
                Install update
              </button>
            )}
            {!settings && (
              <button onClick={() => setDismissed(true)}>Later</button>
            )}
          </div>
        )}
        <p className="hint">Your videos, notes, and preferences stay saved.</p>
      </section>
    </div>
  );
}
