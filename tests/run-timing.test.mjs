import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import ts from "typescript";

const code = ts.transpileModule(readFileSync(new URL("../ui/runTiming.ts", import.meta.url), "utf8"), {
  compilerOptions: { module: ts.ModuleKind.ESNext },
}).outputText;
const { runTiming } = await import(`data:text/javascript;base64,${Buffer.from(code).toString("base64")}`);
const entry = (time, message) => ({ time: `2026-10-05T${time}Z`, message });

test("Older desktop activity supplies the current start and historical estimate", () => {
  const result = runTiming({ activity: [
    entry("10:00:00", "[Info]: poll cycle starting"),
    entry("09:50:00", "[Info]: poll cycle succeeded: elapsed_ms=240000"),
    entry("09:40:00", "[Info]: poll cycle finished with 1 error(s): elapsed_ms=360000"),
  ] });
  assert.equal(result.startedAt, "2026-10-05T10:00:00Z");
  assert.equal(result.average, 300);
  assert.equal(result.completed, false);
});

test("A completed cycle stops the timer; missing durations leave the estimate unavailable", () => {
  const result = runTiming({ activity: [
    entry("10:00:00", "poll cycle starting"),
    entry("10:04:00", "poll cycle succeeded:"),
  ] });
  assert.equal(result.startedAt, undefined);
  assert.equal(result.average, undefined);
  assert.equal(result.completed, true);
  assert.equal(runTiming({ activity: [] }).average, undefined);
});

test("Native timing takes precedence over activity history", () => {
  const result = runTiming({ run_started_at: "2026-10-05T10:01:00Z", avg_run_seconds: 123, activity: [] });
  assert.equal(result.startedAt, "2026-10-05T10:01:00Z");
  assert.equal(result.average, 123);
});

test("Waiting recovers the last run duration and five-minute deadline on older desktops", () => {
  const result = runTiming({ activity: [entry("10:04:00", "poll cycle succeeded: elapsed_ms=240000")] });
  assert.equal(result.lastRunSeconds, 240);
  assert.equal(result.nextRunAt, "2026-10-05T10:09:00.000Z");
});

test("The worker's actual retry deadline overrides the configured normal wait", () => {
  const result = runTiming({ config: { poll_interval_minutes: 10 }, activity: [
    entry("10:04:01", "poll cooldown until: 2026-10-05T10:04:06Z"),
    entry("10:04:00", "poll cycle finished with 1 error(s): elapsed_ms=240000"),
  ] });
  assert.equal(result.nextRunAt, "2026-10-05T10:04:06Z");
  assert.equal(runTiming({ next_run_at: "2026-10-05T10:14:00Z", last_run_seconds: 200, activity: [] }).nextRunAt, "2026-10-05T10:14:00Z");
});

test("An old cooldown is ignored once a new run starts", () => {
  const result = runTiming({ activity: [
    entry("10:09:00", "poll cycle starting"),
    entry("10:04:01", "poll cooldown until: 2026-10-05T10:09:00Z"),
    entry("10:04:00", "poll cycle succeeded: elapsed_ms=240000"),
  ] });
  assert.equal(result.nextRunAt, undefined);
});
