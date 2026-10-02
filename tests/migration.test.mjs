import { test } from "node:test";
import assert from "node:assert/strict";
import { parseStateJson } from "../scripts/migration-json.mjs";
test("Rebasing a copied Discord queue preserves exact TikTok IDs and terminal status", () => {
  const original =
    '{"job":{"id":7000000000000000009,"path":"old","status":"failed","attempts":1}}';
  const queue = parseStateJson(original);
  queue.job.path = "new";
  const written = JSON.stringify(queue);
  assert.match(written, /"id":7000000000000000009/);
  assert.equal(JSON.parse(written).job.status, "failed");
  assert.equal(JSON.parse(written).job.attempts, 1);
  assert.equal(JSON.parse(written).job.path, "new");
});
