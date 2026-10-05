import type { Snapshot } from "./types";

export function runTiming(data: Snapshot) {
  // Older installed desktops expose cycle messages but omit timing fields.
  const cycles = data.activity
    .filter(({ message }) => /poll cycle (starting|succeeded:|finished with)/.test(message))
    .sort((a, b) => Date.parse(b.time) - Date.parse(a.time));
  const durations = cycles
    .filter(({ message }) => /poll cycle (succeeded:|finished with)/.test(message))
    .map(({ message }) => Number(message.match(/elapsed_ms=(\d+)/)?.[1]))
    .filter(Number.isFinite)
    .slice(0, 20);
  const startedAt = data.run_started_at ||
    (cycles[0]?.message.includes("poll cycle starting") ? cycles[0].time : undefined);
  const average = typeof data.avg_run_seconds === "number" && Number.isFinite(data.avg_run_seconds)
    ? data.avg_run_seconds
    : durations.length ? durations.reduce((sum, ms) => sum + ms, 0) / durations.length / 1000 : undefined;
  const completed = !!cycles[0] && !cycles[0].message.includes("poll cycle starting");
  const cooldown = data.activity.find(({ message }) => message.includes("poll cooldown until: "));
  const reportedDeadline = cooldown?.message.match(/poll cooldown until: (\S+)/)?.[1];
  // Older desktops use a fixed five-minute cooldown and expose only cycle logs.
  const nextRunAt = data.next_run_at || (completed
    ? reportedDeadline && Date.parse(cooldown!.time) >= Date.parse(cycles[0].time)
      ? reportedDeadline
      : new Date(Date.parse(cycles[0].time) + (data.config?.poll_interval_minutes ?? 5) * 60000).toISOString()
    : undefined);
  return { startedAt, average, completed, nextRunAt, lastRunSeconds: data.last_run_seconds ?? (durations.length ? durations[0] / 1000 : undefined) };
}
