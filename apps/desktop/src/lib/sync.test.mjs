// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import {
  devicesOutdated,
  Feed,
  patchTransferChannel,
  receivedTransferId,
  setClipboardPinned,
  upsertClipboard,
  upsertShare,
  upsertTransfer,
  withoutEndedTransfers,
  withoutShares,
} from "./sync.ts";

/** A promise resolved from outside, to hold a fetch in flight. */
function deferred() {
  let resolve;
  const promise = new Promise((r) => (resolve = r));
  return { promise, resolve };
}

const transfer = (task_id, state, updated_at, extra = {}) => ({
  task_id,
  direction: "receive",
  name: task_id,
  bytes_done: 0,
  total_bytes: 0,
  speed_bps: 0,
  channel: "unknown",
  rtt_ms: null,
  state,
  error: null,
  updated_at,
  ...extra,
});
const clip = (id, content_hash, created_at, pinned = false) => ({
  id,
  kind: "text",
  content_hash,
  text: id,
  image_b64: null,
  file_name: null,
  size_bytes: 1,
  source_device_id: "d",
  source_device_name: "d",
  pinned,
  created_at,
});
const ids = (list) => list.map((row) => row.id ?? row.task_id);

test("a feed publishes the fetched list", async () => {
  const seen = [];
  const feed = new Feed([], async () => ["a", "b"], (value) => seen.push(value));
  await feed.refresh();
  assert.deepEqual(feed.value, ["a", "b"]);
  assert.deepEqual(seen, [["a", "b"]]);
});

test("an event that arrives during a fetch is not lost when the fetched list lands", async () => {
  const fetching = deferred();
  const feed = new Feed(["old"], () => fetching.promise, () => {});
  const refreshed = feed.refresh();
  // The event is visible at once, on top of the list the window still has…
  feed.apply((list) => [...list, "event"]);
  assert.deepEqual(feed.value, ["old", "event"]);
  // …and again on top of the fetched list, which was read before the event happened.
  fetching.resolve(["fresh"]);
  await refreshed;
  assert.deepEqual(feed.value, ["fresh", "event"]);
});

test("of two overlapping fetches the one started last wins, whichever finishes first", async () => {
  const first = deferred();
  const second = deferred();
  const loads = [first.promise, second.promise];
  const feed = new Feed([], () => loads.shift(), () => {});
  const a = feed.refresh();
  const b = feed.refresh();
  second.resolve(["newer"]);
  await b;
  first.resolve(["stale"]);
  await a;
  assert.deepEqual(feed.value, ["newer"]);
});

test("events are replayed only while a fetch is in flight", async () => {
  let rows = ["a"];
  const feed = new Feed([], async () => rows, () => {});
  await feed.refresh();
  feed.apply((list) => [...list, "event"]);
  rows = ["a", "event-from-db"];
  await feed.refresh();
  // The fetch started after the event: the core's list already contains it.
  assert.deepEqual(feed.value, ["a", "event-from-db"]);
});

test("a failed fetch leaves the list as it was and reports the failure", async () => {
  const feed = new Feed(["kept"], async () => Promise.reject("db is locked"), () => {});
  await assert.rejects(feed.refresh(), /db is locked/);
  assert.deepEqual(feed.value, ["kept"]);
  // The feed is usable afterwards.
  feed.apply((list) => [...list, "event"]);
  assert.deepEqual(feed.value, ["kept", "event"]);
});

test("a new transfer goes on top; an update keeps the row where it is", () => {
  let list = [transfer("a", "transferring", "2026-01-01T00:00:00Z")];
  list = upsertTransfer(list, transfer("b", "connecting", "2026-01-01T00:00:05Z"));
  assert.deepEqual(ids(list), ["b", "a"]);
  // `a` reports progress after `b` started: the rows must not swap.
  list = upsertTransfer(list, transfer("a", "transferring", "2026-01-01T00:00:06Z", { bytes_done: 9 }));
  assert.deepEqual(ids(list), ["b", "a"]);
  assert.equal(list[1].bytes_done, 9);
});

test("a send whose preparation worked leaves Activity", () => {
  const preparing = { direction: "send", phase: "preparing" };
  let list = [transfer("a", "transferring", "2026-01-01T00:00:00Z", preparing)];
  list = upsertTransfer(list, transfer("b", "completed", "2026-01-01T00:00:01Z"));
  // The core removed the row and says so with `completed` in phase `preparing`.
  const prepared = transfer("a", "completed", "2026-01-01T00:00:02Z", preparing);
  list = upsertTransfer(list, prepared);
  assert.deepEqual(ids(list), ["b"]);
  // Replayed on a fetched list (which no longer has it), it adds nothing.
  assert.deepEqual(ids(upsertTransfer(list, prepared)), ["b"]);
  // A preparation that failed or was cancelled stays, to say so.
  const failed = transfer("c", "failed", "2026-01-01T00:00:03Z", preparing);
  assert.deepEqual(ids(upsertTransfer(list, failed)), ["c", "b"]);
});

test("a transfer report older than the row is ignored", () => {
  const done = transfer("a", "completed", "2026-01-01T00:00:10Z");
  const list = upsertTransfer([done], transfer("a", "transferring", "2026-01-01T00:00:05Z"));
  assert.equal(list[0].state, "completed");
  // Applying the same report twice changes nothing (events are replayed after a fetch).
  assert.deepEqual(upsertTransfer([done], done), [done]);
});

test("channel advice is written onto its transfer only", () => {
  const list = patchTransferChannel(
    [transfer("a", "completed", "2026-01-01T00:00:00Z"), transfer("b", "completed", "2026-01-01T00:00:00Z")],
    "a",
    "relay",
    310,
  );
  assert.deepEqual([list[0].channel, list[0].rtt_ms], ["relay", 310]);
  assert.deepEqual([list[1].channel, list[1].rtt_ms], ["unknown", null]);
});

test("a share is replaced in place or added on top", () => {
  const list = [{ id: "s1", downloads: 0 }, { id: "s2", downloads: 0 }];
  assert.deepEqual(ids(upsertShare(list, { id: "s3", downloads: 0 })), ["s3", "s1", "s2"]);
  const updated = upsertShare(list, { id: "s2", downloads: 4 });
  assert.deepEqual(ids(updated), ["s1", "s2"]);
  assert.equal(updated[1].downloads, 4);
});

test("a clipboard entry goes below the pinned ones, newest first", () => {
  const list = [clip("pin", "h0", "2026-01-01T00:00:00Z", true), clip("old", "h1", "2026-01-02T00:00:00Z")];
  const next = upsertClipboard(list, clip("new", "h2", "2026-01-03T00:00:00Z"), 100);
  assert.deepEqual(ids(next), ["pin", "new", "old"]);
});

test("copying the same content again replaces its earlier unpinned entry", () => {
  const list = [clip("pin", "same", "2026-01-01T00:00:00Z", true), clip("old", "same", "2026-01-02T00:00:00Z")];
  const next = upsertClipboard(list, clip("new", "same", "2026-01-03T00:00:00Z"), 100);
  // The pinned entry with that content stays; the unpinned duplicate goes.
  assert.deepEqual(ids(next), ["pin", "new"]);
  // Replaying the same event leaves one entry.
  assert.deepEqual(ids(upsertClipboard(next, clip("new", "same", "2026-01-03T00:00:00Z"), 100)), ["pin", "new"]);
});

test("unpinned clipboard entries beyond the history limit fall off; pinned ones never do", () => {
  const list = [
    clip("pin", "p", "2020-01-01T00:00:00Z", true),
    clip("b", "b", "2026-01-02T00:00:00Z"),
    clip("a", "a", "2026-01-01T00:00:00Z"),
  ];
  const next = upsertClipboard(list, clip("c", "c", "2026-01-03T00:00:00Z"), 2);
  assert.deepEqual(ids(next), ["pin", "c", "b"]);
});

test("pinning moves an entry to the pinned group and back", () => {
  const list = [clip("b", "b", "2026-01-02T00:00:00Z"), clip("a", "a", "2026-01-01T00:00:00Z")];
  const pinned = setClipboardPinned(list, "a", true);
  assert.deepEqual(ids(pinned), ["a", "b"]);
  assert.deepEqual(ids(setClipboardPinned(pinned, "a", false)), ["b", "a"]);
});

test("the device list is refetched when a presence report disagrees with it", () => {
  const report = (...entries) => entries.map(([device_id, online]) => ({ device_id, online }));
  const was = { a: { online: true }, b: { online: false } };
  assert.equal(devicesOutdated(["a", "b"], was, report(["a", true], ["b", false])), false);
  // A device paired or removed in another window.
  assert.equal(devicesOutdated(["a"], was, report(["a", true], ["b", false])), true);
  assert.equal(devicesOutdated(["a", "b"], was, report(["a", true])), true);
  assert.equal(devicesOutdated(["a", "b"], was, report(["a", true], ["c", false])), true);
  // Going on- or offline moves "last seen", which lives on the device row.
  assert.equal(devicesOutdated(["a", "b"], was, report(["a", false], ["b", false])), true);
  // The first report after launch has nothing to compare with.
  assert.equal(devicesOutdated(["a", "b"], {}, report(["a", true], ["b", false])), false);
});

test("a finished receive is found by the files it saved, also inside a received folder", () => {
  const row = (task_id, local_path, updated_at, extra = {}) => ({
    task_id,
    direction: "receive",
    state: "completed",
    local_path,
    updated_at,
    ...extra,
  });
  const transfers = [
    row("old", "/dl/photo.jpg", "2026-01-01T00:00:00Z"),
    row("new", "/dl/photo.jpg", "2026-01-02T00:00:00Z"),
    row("folder", "C:\\dl\\Album", "2026-01-01T00:00:00Z"),
    row("sent", "/dl/report.pdf", "2026-01-03T00:00:00Z", { direction: "send" }),
    row("failed", "/dl/report.pdf", "2026-01-03T00:00:00Z", { state: "failed" }),
  ];
  assert.equal(receivedTransferId(transfers, ["/dl/photo.jpg"]), "new");
  assert.equal(receivedTransferId(transfers, ["C:\\dl\\Album\\a.jpg", "C:\\dl\\Album\\b.jpg"]), "folder");
  // A sibling whose name starts like the folder is not inside it.
  assert.equal(receivedTransferId(transfers, ["C:\\dl\\Album 2\\a.jpg"]), null);
  assert.equal(receivedTransferId(transfers, ["/dl/report.pdf"]), null);
  assert.equal(receivedTransferId(transfers, []), null);
});

test("removing records takes ended transfers only", () => {
  const row = (task_id, state) => ({ task_id, state, updated_at: "2026-01-01T00:00:00Z" });
  const list = [
    row("run", "transferring"),
    row("wait", "queued"),
    row("ok", "completed"),
    row("bad", "failed"),
    row("stop", "cancelled"),
  ];
  // "Clear finished": what the core removed goes; one that ended since stays.
  assert.deepEqual(
    withoutEndedTransfers(list, ["ok", "bad"]).map((r) => r.task_id),
    ["run", "wait", "stop"],
  );
  // One row: only that one, and never a running one even when named.
  assert.deepEqual(
    withoutEndedTransfers(list, ["ok", "run"]).map((r) => r.task_id),
    ["run", "wait", "bad", "stop"],
  );
});

test("removed share records leave the list, the others stay in order", () => {
  const list = [{ id: "s1" }, { id: "s2" }, { id: "s3" }];
  assert.deepEqual(
    withoutShares(list, ["s2", "gone"]).map((s) => s.id),
    ["s1", "s3"],
  );
  assert.deepEqual(withoutShares(list, []), list);
});
