import { useEffect, useRef, useState, type MutableRefObject } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Check, FileText, LoaderCircle } from "lucide-react";

export default function Todo({
  flushRef,
}: {
  flushRef: MutableRefObject<() => Promise<void>>;
}) {
  const [text, setText] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [status, setStatus] = useState("Loading notes…");
  const [error, setError] = useState("");
  const latest = useRef("");
  const saved = useRef("");
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const queue = useRef<Promise<void>>(Promise.resolve());
  const flush = async () => {
    if (timer.current) clearTimeout(timer.current);
    const value = latest.current;
    const job = queue.current
      .catch(() => {})
      .then(async () => {
        if (value === saved.current) return;
        setStatus("Saving…");
        try {
          await invoke("save_notes", { text: value });
          saved.current = value;
          if (latest.current === value) {
            setStatus("Saved to disk");
            setError("");
          }
        } catch (e) {
          setStatus("Not saved");
          setError(String(e));
          throw e;
        }
      });
    queue.current = job;
    return job;
  };
  flushRef.current = flush;
  const load = async () => {
    try {
      const value = await invoke<string>("get_notes");
      latest.current = value;
      saved.current = value;
      setText(value);
      setLoaded(true);
      setStatus("Saved to disk");
      setError("");
    } catch (e) {
      setError(String(e));
      setStatus("Could not load notes");
    }
  };
  useEffect(() => {
    void load();
    return () => {
      if (timer.current) clearTimeout(timer.current);
    };
  }, []);
  const edit = (value: string) => {
    latest.current = value;
    setText(value);
    setStatus("Unsaved changes");
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => void flush().catch(() => {}), 400);
  };
  return (
    <>
      <div className="page-heading">
        <div>
          <div className="eyebrow">A PLACE FOR YOUR NEXT IDEA</div>
          <h1>Todo & notes</h1>
          <p>Your own scratchpad. Write freely, just like in Time Tracker.</p>
        </div>
        <span className="pill" role="status">
          {status === "Saved to disk" ? (
            <Check size={14} />
          ) : status === "Saving…" ? (
            <LoaderCircle className="spin" size={14} />
          ) : (
            <FileText size={14} />
          )}{" "}
          {status}
        </span>
      </div>
      {error && (
        <div className="alert error" role="alert">
          <span>{error}</span>
          <button
            onClick={() => void (loaded ? flush() : load()).catch(() => {})}
          >
            Retry
          </button>
        </div>
      )}
      <section className="panel notes-panel">
        <div className="notes-toolbar">
          <div>
            <FileText size={17} />
            <span>Personal notes</span>
            <small>Autosaves as you type</small>
          </div>
          <button
            disabled={!loaded || status === "Saved to disk"}
            onClick={() => void flush().catch(() => {})}
          >
            Save now
          </button>
        </div>
        <textarea
          className="notes-editor"
          aria-label="Todo notes"
          placeholder={"* High\n  * your next idea\n* low\n* not planned"}
          value={text}
          disabled={!loaded}
          spellCheck={false}
          onChange={(e) => edit(e.target.value)}
          onBlur={() => void flush().catch(() => {})}
        />
        <div className="notes-caption">
          <span>
            Saved locally as todo-notes.txt in this app’s data folder.
          </span>
          <span>{text.length.toLocaleString()} characters</span>
        </div>
      </section>
      <p className="hint">
        The first launch copies the existing todo list once. Future edits save
        to the app’s notes. A copy of the previous save is kept beside your
        notes.
      </p>
    </>
  );
}
