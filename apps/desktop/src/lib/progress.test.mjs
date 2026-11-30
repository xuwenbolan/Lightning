// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { dictionaries } from "./i18n/index.ts";
import {
  bytesOf,
  cancelledText,
  formatEta,
  percent,
  progressView,
  routeInfo,
  throttleText,
  TransferClock,
} from "./progress.ts";

const en = dictionaries["en-US"];
const zh = dictionaries["zh-CN"];
const MB = 1024 * 1024;

const tr = (patch = {}) => ({
  task_id: "t1",
  direction: "receive",
  state: "transferring",
  phase: null,
  bytes_done: 0,
  total_bytes: 0,
  speed_bps: 0,
  channel: "unknown",
  peer: null,
  ...patch,
});

test("the percentage is rounded down and says 100 only once completed", () => {
  assert.equal(percent(tr({ bytes_done: 42.9, total_bytes: 100 })), 42);
  assert.equal(percent(tr({ bytes_done: 999, total_bytes: 1000 })), 99);
  assert.equal(percent(tr({ bytes_done: 1000, total_bytes: 1000 })), 99);
  assert.equal(percent(tr({ bytes_done: 1000, total_bytes: 1000, state: "completed" })), 100);
  assert.equal(percent(tr({ bytes_done: 5, total_bytes: 0 })), null);
});

test("time left: 5 s steps under a minute, minutes under an hour, then hours", () => {
  assert.equal(formatEta(en, 4, 1), null, "under 5 s the bar says it");
  assert.equal(formatEta(en, 0, 1), null);
  assert.equal(formatEta(en, 100, 0), null);
  assert.equal(formatEta(en, 5, 1), "About 5 s left");
  assert.equal(formatEta(en, 14, 1), "About 15 s left");
  assert.equal(formatEta(en, 57, 1), "About 55 s left");
  assert.equal(formatEta(en, 58, 1), "About 1 min left");
  assert.equal(formatEta(en, 4 * 60 + 10, 1), "About 4 min left");
  assert.equal(formatEta(en, 3599, 1), "About 1 h left");
  assert.equal(formatEta(en, 80 * 60, 1), "About 1 h 20 min left");
  assert.equal(formatEta(zh, 80 * 60, 1), "大约还剩 1 小时 20 分");
  assert.equal(formatEta(zh, 15, 1), "大约还剩 15 秒");
});

test("bytes of a total share the unit when they can", () => {
  assert.equal(bytesOf(en, 12.3 * MB, 29.1 * MB), "12.3 of 29.1 MB");
  assert.equal(bytesOf(zh, 12.3 * MB, 29.1 * MB), "12.3 / 29.1 MB");
  assert.equal(bytesOf(en, 900 * 1024, 1.2 * MB), "900 KB of 1.2 MB");
  assert.equal(bytesOf(en, 0, 2 * MB), "0 B of 2.0 MB");
});

test("each phase reads as the design says", () => {
  assert.equal(progressView(en, tr({ state: "queued" }), null).meta, "Waiting to start");
  const preparing = progressView(
    en,
    tr({ direction: "send", phase: "preparing", bytes_done: 34, total_bytes: 100 }),
    null,
  );
  assert.equal(preparing.meta, "Preparing · 34%");
  assert.equal(preparing.value, 0.34);
  const connecting = progressView(en, tr({ state: "connecting" }), null);
  assert.equal(connecting.meta, "Connecting…");
  assert.equal(connecting.value, undefined);
  const reconnecting = progressView(
    en,
    tr({ state: "connecting", bytes_done: 42, total_bytes: 100, speed_bps: 9 }),
    null,
  );
  assert.equal(reconnecting.meta, "Reconnecting (42%)");
  assert.equal(reconnecting.value, 0.42, "the bar stays where it was");
  assert.equal(reconnecting.note, "The connection dropped. Continuing where it stopped.");
  assert.equal(reconnecting.eta, null);
  const saving = progressView(en, tr({ phase: "saving", bytes_done: 9, total_bytes: 9 }), 9000);
  assert.equal(saving.meta, "Saving…");
  assert.equal(saving.value, undefined);
  assert.equal(saving.committing, true);
  const paused = progressView(en, tr({ state: "paused", bytes_done: 1, total_bytes: 4 }), null);
  assert.deepEqual([paused.meta, paused.value, paused.paused], ["Paused", 0.25, true]);
  const unsized = progressView(en, tr({ bytes_done: 12.3 * MB }), 0);
  assert.equal(unsized.meta, "Receiving · 12.3 MB");
  assert.equal(unsized.value, undefined);
});

test("speed after 2 s of moving, time left after 3 s, both only while moving", () => {
  const moving = tr({
    peer: { kind: "contact", id: "c", name: "Anna" },
    bytes_done: 12.3 * MB,
    total_bytes: 29.1 * MB,
    speed_bps: 8.4 * MB,
  });
  assert.equal(progressView(en, moving, 1000).meta, "Receiving from Anna · 42% · 12.3 of 29.1 MB");
  assert.equal(progressView(en, moving, 1000).eta, null);
  const at2 = progressView(en, moving, 2000);
  assert.equal(at2.meta, "Receiving from Anna · 42% · 12.3 of 29.1 MB · 8.4 MB/s");
  assert.equal(at2.eta, null);
  // 16.8 MB to go at 8.4 MB/s: 2 s, which the bar says by itself.
  assert.equal(progressView(en, moving, 3000).eta, null);
  const late = progressView(en, { ...moving, bytes_done: 0, total_bytes: 200 * MB }, 3000);
  assert.equal(late.eta, "About 25 s left");
  assert.equal(
    progressView(zh, { ...moving, direction: "send" }, 3000).meta,
    "正在发给 Anna · 42% · 12.3 / 29.1 MB · 8.4 MB/s",
  );
  // A transfer that is not moving shows neither.
  assert.equal(progressView(en, moving, null).meta, "Receiving from Anna · 42% · 12.3 of 29.1 MB");
});

test("the clock restarts after a break in the moving", () => {
  const clock = new TransferClock();
  const row = (state, phase = null) => ({ task_id: "a", state, phase });
  assert.equal(clock.observe(row("connecting"), 0), null);
  assert.equal(clock.observe(row("transferring"), 100), 0);
  assert.equal(clock.observe(row("transferring"), 2600), 2500);
  assert.equal(clock.observe(row("connecting"), 2700), null);
  assert.equal(clock.observe(row("transferring"), 3000), 0);
  assert.equal(clock.observe(row("transferring", "saving"), 3100), null);
  clock.observe(row("transferring"), 4000);
  clock.keepOnly([]);
  assert.equal(clock.observe(row("transferring"), 9000), 0);
});

test("the time left is re-worded at most once a second, shown and hidden at once", () => {
  let shown = throttleText(null, "About 20 s left", 0);
  assert.deepEqual(shown, { text: "About 20 s left", at: 0 });
  shown = throttleText(shown, "About 15 s left", 400);
  assert.equal(shown.text, "About 20 s left");
  shown = throttleText(shown, "About 15 s left", 1000);
  assert.deepEqual(shown, { text: "About 15 s left", at: 1000 });
  assert.equal(throttleText(shown, null, 1100), null);
});

test("a cancelled transfer says how far it got", () => {
  assert.equal(cancelledText(en, { bytes_done: 42, total_bytes: 100, state: "cancelled" }), "Cancelled at 42%");
  assert.equal(cancelledText(zh, { bytes_done: 42, total_bytes: 100, state: "cancelled" }), "已在 42% 时取消");
  assert.equal(cancelledText(en, { bytes_done: 0, total_bytes: 100, state: "cancelled" }), "Cancelled");
});

test("the route chip says how the bytes travel, with the proxy only where one can be", () => {
  assert.equal(routeInfo(en, "unknown", true, 5), null);
  const lan = routeInfo(en, "lan_direct", null, 2);
  assert.deepEqual(lan, {
    glyph: "lan",
    label: "LAN",
    spoken: "via LAN",
    tooltip: "Same network, direct connection. 2 ms",
  });
  assert.equal(routeInfo(zh, "lan_direct", null, 2).tooltip, "同一网络内直连，2 毫秒");
  assert.equal(routeInfo(zh, "lan_direct", null, null).spoken, "经局域网");
  assert.equal(routeInfo(en, "p2p_direct", true, null).label, "Direct", "no proxy on a direct path");
  assert.equal(routeInfo(en, "relay", true, 80).label, "Relay · Proxy");
  assert.equal(routeInfo(zh, "relay", true, 80).label, "中转 · 代理");
  assert.equal(routeInfo(en, "relay", false, null).tooltip, "Through a relay server; the relay can't read your files");
  assert.equal(routeInfo(en, "open_list", true, 30).label, "Cloud · Proxy");
  assert.equal(routeInfo(en, "open_list", true, 30).tooltip, "Through your cloud storage server via your proxy");
  assert.equal(routeInfo(en, "lan_bridge", null, null).label, "Phone");
});
