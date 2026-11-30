// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import {
  alwaysAcceptFor,
  filterTargets,
  focusTarget,
  sheetChoice,
  ignoredRequests,
  overAutoLimit,
  pagedRequest,
  pendingRequests,
  personTargets,
  recentTargets,
  resolveSlot,
  rowWithMore,
  stripSends,
  transferForOffer,
} from "./requests-model.ts";

const NOW = Date.parse("2026-11-29T12:00:00Z");
const iso = (offsetMs) => new Date(NOW + offsetMs).toISOString();
const MIN = 60_000;

const request = (id, patch = {}) => ({
  id,
  node_id: "n-" + id,
  peer_kind: "person",
  peer_id: "p-" + id,
  shown_name: "Anna",
  not_in_people: false,
  name_conflict: false,
  share_id: "s-" + id,
  summary: { name: "a.pdf", file_count: 1, total_bytes: 100, is_dir: false },
  auto_accepted: false,
  state: "pending",
  created_at: iso(-MIN),
  updated_at: iso(-MIN),
  expires_at: iso(60 * MIN),
  ...patch,
});

const send = (id, patch = {}) => ({
  id,
  share_id: "s-" + id,
  peer_kind: "person",
  peer_id: "p1",
  node_id: "n1",
  peer_name: "Anna",
  name: "a.pdf",
  total_bytes: 100,
  file_count: 1,
  state: "waiting",
  attempts: 1,
  created_at: iso(-MIN),
  updated_at: iso(-MIN),
  expires_at: iso(24 * 60 * MIN),
  ...patch,
});

const transfer = (patch = {}) => ({
  task_id: "t1",
  direction: "send",
  name: "a.pdf",
  bytes_done: 0,
  total_bytes: 100,
  speed_bps: 0,
  channel: "p2p_direct",
  rtt_ms: null,
  state: "transferring",
  error: null,
  updated_at: iso(0),
  ...patch,
});

test("pending requests are the open ones, newest first; expired ones drop out", () => {
  const list = [
    request("old", { created_at: iso(-10 * MIN) }),
    request("new", { created_at: iso(-1 * MIN) }),
    request("gone", { expires_at: iso(-1) }),
    request("ignored", { state: "ignored" }),
  ];
  assert.deepEqual(
    pendingRequests(list, NOW).map((r) => r.id),
    ["new", "old"],
  );
  assert.deepEqual(
    ignoredRequests(list, NOW).map((r) => r.id),
    ["ignored"],
  );
});

test("the bar shows the newest request, and a new one does not take the slot", () => {
  const first = request("a", { created_at: iso(-5 * MIN) });
  const slot = resolveSlot([first], null, new Set(), NOW);
  assert.equal(slot.offer.id, "a");
  assert.equal(slot.phase, "pending");
  assert.equal(slot.count, 1);
  // The user is on "a" (focus); "b" arrives and is newer.
  const later = resolveSlot([first, request("b")], "a", new Set(), NOW);
  assert.equal(later.offer.id, "a");
  assert.equal(later.count, 2);
  assert.equal(later.index, 1);
});

test("an accepted request keeps the slot while it is received and after it ends", () => {
  const list = [request("a", { state: "accepted" }), request("b")];
  assert.equal(resolveSlot(list, "a", new Set(), NOW).phase, "receiving");
  list[0] = { ...list[0], state: "completed" };
  assert.equal(resolveSlot(list, "a", new Set(), NOW).phase, "completed");
  // Once its moment is over, the next pending request takes the slot.
  const next = resolveSlot(list, "a", new Set(["a"]), NOW);
  assert.equal(next.offer.id, "b");
  assert.equal(next.phase, "pending");
});

test("an ignored request gives way; one that expired on screen says so", () => {
  const list = [request("a", { state: "ignored" }), request("b")];
  assert.equal(resolveSlot(list, "a", new Set(), NOW).offer.id, "b");
  const expired = [request("a", { expires_at: iso(-1) })];
  assert.equal(resolveSlot(expired, "a", new Set(), NOW).phase, "expired");
  assert.equal(resolveSlot(expired, null, new Set(), NOW), null);
  const cancelled = [request("a", { state: "cancelled" })];
  assert.equal(resolveSlot(cancelled, "a", new Set(), NOW).phase, "cancelled");
  assert.equal(resolveSlot([request("a", { state: "failed" })], "a", new Set(), NOW).phase, "failed");
});

test("the pager wraps around", () => {
  const pending = [request("a"), request("b"), request("c")];
  assert.equal(pagedRequest(pending, "a", 1), "b");
  assert.equal(pagedRequest(pending, "c", 1), "a");
  assert.equal(pagedRequest(pending, "a", -1), "c");
  assert.equal(pagedRequest(pending, null, 1), "b");
  assert.equal(pagedRequest([], "a", 1), null);
});

test("a request over the auto-accept limit is flagged only for a sender that auto-accepts", () => {
  const big = request("a", { summary: { name: "x", file_count: 1, total_bytes: 3e9, is_dir: false } });
  assert.equal(overAutoLimit(big, true, 2e9), true);
  assert.equal(overAutoLimit(big, false, 2e9), false);
  assert.equal(overAutoLimit(request("b"), true, 2e9), false);
});

test("the strip lists live sends and ones that ended in the last ten minutes, never cancelled", () => {
  const list = [
    send("live", { state: "queued" }),
    send("delivered", { state: "delivered", updated_at: iso(-5 * MIN) }),
    send("old", { state: "delivered", updated_at: iso(-11 * MIN) }),
    send("cancelled", { state: "cancelled" }),
    send("dismissed", { state: "refused" }),
    send("failed", { state: "failed", updated_at: iso(-60 * MIN) }),
  ];
  assert.deepEqual(
    stripSends(list, new Set(["dismissed"]), NOW)
      .map((s) => s.id)
      .sort(),
    ["delivered", "failed", "live"],
  );
});

test("a transfer row is matched by its offer id, else by peer, direction and time", () => {
  const offer = send("o1", { created_at: iso(-MIN) });
  const named = transfer({ task_id: "named", offer_id: "o1" });
  const byPeer = transfer({ task_id: "peer", peer: { kind: "person", id: "p1", name: "Anna" } });
  const before = transfer({
    task_id: "before",
    peer: { kind: "person", id: "p1", name: "Anna" },
    updated_at: iso(-10 * MIN),
  });
  assert.equal(transferForOffer([byPeer, named], offer, "send").task_id, "named");
  assert.equal(transferForOffer([before, byPeer], offer, "send").task_id, "peer");
  assert.equal(transferForOffer([before], offer, "send"), undefined);
  assert.equal(transferForOffer([byPeer], offer, "receive"), undefined);
});

const contact = (id, patch = {}) => ({
  id,
  node_id: "n" + id,
  name: id,
  platform: "mac_os",
  state: "accepted",
  origin: "invite",
  auto_accept: false,
  created_at: iso(-100 * MIN),
  ...patch,
});

test("suggestions join the People row only while there are fewer than four people", () => {
  const few = [contact("a"), contact("s", { state: "suggested" }), contact("b", { state: "blocked" })];
  assert.deepEqual(
    personTargets(few, {}).map((c) => c.id),
    ["a", "s"],
  );
  const many = ["a", "b", "c", "d"].map((id) => contact(id)).concat(contact("s", { state: "suggested" }));
  assert.deepEqual(
    personTargets(many, {}).map((c) => c.id),
    ["a", "b", "c", "d"],
  );
  // Recent first, then online, then name.
  const ordered = personTargets(
    [contact("z"), contact("y", { last_transfer_at: iso(-MIN) }), contact("x")],
    { z: { contact_id: "z", online: true } },
  );
  assert.deepEqual(
    ordered.map((c) => c.id),
    ["y", "z", "x"],
  );
});

test("a full row keeps one place for More…", () => {
  assert.deepEqual(rowWithMore([1, 2, 3], 7), { shown: [1, 2, 3], more: 0 });
  assert.deepEqual(rowWithMore([1, 2, 3, 4, 5, 6, 7, 8, 9], 7), { shown: [1, 2, 3, 4, 5, 6], more: 3 });
});

test("targets are recent first across devices and people, without blocked or removed ones", () => {
  const devices = [
    { id: "d1", name: "Studio", platform: "mac_os", iroh_node_id: "x", created_at: iso(0) },
    { id: "d2", name: "Old PC", platform: "windows", iroh_node_id: "y", created_at: iso(0) },
  ];
  const contacts = [contact("Anna", { last_transfer_at: iso(-2 * MIN) }), contact("Ben", { state: "blocked" })];
  const outgoing = [send("o", { peer_id: "d2", created_at: iso(-MIN) })];
  const presence = { d1: { device_id: "d1", online: true }, gone: {} };
  const targets = recentTargets(devices, contacts, outgoing, presence, {});
  assert.deepEqual(
    targets.map((t) => (t.kind === "device" ? t.device.id : t.contact.id)),
    ["d2", "Anna", "d1"],
  );
  const removed = recentTargets(devices, [], [], { d1: { device_id: "d1", not_trusted_back: true } }, {});
  assert.deepEqual(
    removed.map((t) => t.device.id),
    ["d2"],
  );
  assert.equal(filterTargets(targets, "  stu ").length, 1);
  assert.equal(filterTargets(targets, "").length, 3);
});

test("a choice in the details sheet belongs to the request it was made on", () => {
  // Ticked "always accept" (and armed Block) on A; the sheet moves on to B.
  const onA = { offerId: "a", always: true, blockArmed: true };
  assert.deepEqual(sheetChoice(onA, "a", false), { always: true, blockArmed: true });
  assert.deepEqual(sheetChoice(onA, "b", false), { always: false, blockArmed: false });
  // A sender already taken without asking shows it ticked, whatever was chosen elsewhere.
  assert.deepEqual(sheetChoice(null, "b", true), { always: true, blockArmed: false });
  assert.deepEqual(sheetChoice({ offerId: "b", always: false }, "b", true).always, true);
});

test("always accept is applied only to the request's own sender, and only when it changes something", () => {
  const anna = { id: "p-a", name: "Anna", auto_accept: false, state: "accepted" };
  const ben = { id: "p-b", name: "Ben", auto_accept: false, state: "accepted" };
  const offer = request("a", { peer_id: "p-a" });
  assert.deepEqual(alwaysAcceptFor(offer, undefined, anna, true), { kind: "person", contactId: "p-a" });
  assert.equal(alwaysAcceptFor(offer, undefined, anna, false), undefined);
  // A record of someone else (a sheet left over from another request) is never changed.
  assert.equal(alwaysAcceptFor(offer, undefined, ben, true), undefined);
  assert.equal(alwaysAcceptFor(offer, undefined, { ...anna, auto_accept: true }, true), undefined);
  assert.equal(alwaysAcceptFor({ ...offer, not_in_people: true }, undefined, anna, true), undefined);
  const studio = { id: "d1", name: "Studio", auto_accept_files: false, sync_clipboard: true };
  const fromDevice = request("d", { peer_kind: "device", peer_id: "d1" });
  assert.deepEqual(alwaysAcceptFor(fromDevice, studio, undefined, true), {
    kind: "device",
    deviceId: "d1",
    syncClipboard: true,
  });
  assert.equal(alwaysAcceptFor(fromDevice, { ...studio, id: "d2" }, undefined, true), undefined);
});

test("focus goes to the request asked for, never to another one in its place", () => {
  const a = request("a", { created_at: iso(-2 * MIN) });
  const b = request("b", { created_at: iso(-MIN) });
  const slot = resolveSlot([a, b], "gone", new Set(), NOW);
  // The notification's request was dealt with elsewhere: the slot falls back to B, focus does not.
  assert.equal(slot.offer.id, "b");
  assert.equal(focusTarget(slot, "gone"), null);
  assert.equal(focusTarget(slot, "b"), "accept");
  // ⇧⌘R asks for no particular one.
  assert.equal(focusTarget(slot, null), "accept");
  assert.equal(focusTarget({ ...slot, offer: { ...b, name_conflict: true } }, "b"), "details");
  assert.equal(focusTarget(null, null), null);
  assert.equal(focusTarget({ ...slot, phase: "receiving" }, "b"), null);
});
