// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { dictionaries } from "./i18n/index.ts";
import {
  clipboardLanReason,
  deviceLine,
  distinctNames,
  groupedDeviceId,
  initials,
  isUnnamed,
  liveSendFor,
  matchesQuery,
  mmss,
  neighbourAfterRemoval,
  peopleSections,
  personStatus,
  recentTargets,
  resultEndsAt,
  sendStatus,
  sendsFor,
  sortDevices,
  typeAhead,
} from "./people.ts";
import {
  INITIAL_PEOPLE_VIEW,
  peopleViewAfter,
  replaceSheet,
  sameSelection,
} from "../pages/people/view.ts";

const en = dictionaries["en-US"];
const zh = dictionaries["zh-CN"];
const rel = (iso) => `@${iso.slice(0, 10)}`;
const NOW = Date.parse("2026-11-29T12:00:00Z");
const ago = (s) => new Date(NOW - s * 1000).toISOString();

const contact = (id, extra = {}) => ({
  id,
  node_id: `${id}0123456789abcdef0123456789abcdef`,
  name: id,
  platform: "mac_os",
  state: "accepted",
  origin: "invite",
  auto_accept: false,
  created_at: ago(86400 * 30),
  ...extra,
});
const device = (id, extra = {}) => ({
  id,
  name: id,
  platform: "windows",
  iroh_node_id: `node-${id}`,
  auto_accept_files: true,
  sync_clipboard: true,
  last_seen_at: null,
  created_at: ago(86400),
  ...extra,
});
const offer = (id, state, extra = {}) => ({
  id,
  share_id: "s",
  peer_kind: "person",
  peer_id: "anna",
  node_id: "n",
  peer_name: "Anna",
  name: "Report.pdf",
  total_bytes: 2_400_000,
  file_count: 1,
  state,
  attempts: 0,
  created_at: ago(60),
  updated_at: ago(30),
  expires_at: ago(-86400),
  ...extra,
});

test("initials: two Latin words, one CJK character, else the first grapheme", () => {
  assert.equal(initials("Anna Li"), "AL");
  assert.equal(initials("ben wu"), "BW");
  assert.equal(initials("chen-laptop"), "CL");
  assert.equal(initials("Studio"), "S");
  assert.equal(initials("陈晓明"), "陈");
  assert.equal(initials("👩‍💻 Dev"), "👩‍💻");
  assert.equal(initials("   "), "?");
  assert.equal(initials("Émile Zola"), "ÉZ");
});

test("a Device ID is the first 16 hex characters in four groups", () => {
  assert.equal(groupedDeviceId("A1B2C3D4E5F60718ffff"), "a1b2 c3d4 e5f6 0718");
  assert.equal(groupedDeviceId("abc"), "abc");
  // The request bar's short form is the same format, cut to two groups.
  assert.equal(groupedDeviceId("A1B2C3D4E5F60718ffff", 2), "a1b2 c3d4");
});

test("search ignores case and accents and also matches the asserted name", () => {
  assert.ok(matchesQuery("emile", "Émile"));
  assert.ok(matchesQuery("", "anything"));
  assert.ok(matchesQuery("ann", "Somebody", "Anna"));
  assert.ok(!matchesQuery("zed", "Anna", null));
});

test("same names get the platform, then the start of the Device ID", () => {
  const label = (p) => ({ windows: "Windows", mac_os: "macOS" })[p];
  const names = distinctNames(
    [
      { id: "1", name: "Anna", platform: "windows", nodeId: "aaaa1111" },
      { id: "2", name: "anna", platform: "mac_os", nodeId: "bbbb2222" },
      { id: "3", name: "Ben", platform: "mac_os", nodeId: "cccc3333" },
      { id: "4", name: "Ben", platform: "mac_os", nodeId: "dddd4444" },
      { id: "5", name: "Solo", platform: "mac_os", nodeId: "eeee" },
    ],
    label,
  );
  assert.equal(names.get("1"), "Anna · Windows");
  assert.equal(names.get("2"), "anna · macOS");
  assert.equal(names.get("3"), "Ben · cccc");
  assert.equal(names.get("4"), "Ben · dddd");
  assert.equal(names.get("5"), "Solo");
});

test("order: devices online first; People online, then recent, then name", () => {
  const devices = sortDevices([device("b"), device("a"), device("c")], { c: { online: true } });
  assert.deepEqual(
    devices.map((d) => d.id),
    ["c", "a", "b"],
  );

  const { people, suggested, blocked } = peopleSections(
    [
      contact("zoe", { last_transfer_at: ago(10) }),
      contact("amy"),
      contact("bob", { last_transfer_at: ago(100) }),
      contact("on"),
      contact("s1", { state: "suggested", last_transfer_at: ago(500) }),
      contact("s2", { state: "suggested", last_transfer_at: ago(5) }),
      contact("x", { state: "blocked", name: "Xavier" }),
      contact("w", { state: "blocked", name: "Walt" }),
    ],
    { on: { online: true } },
  );
  assert.deepEqual(
    people.map((c) => c.id),
    ["on", "zoe", "bob", "amy"],
  );
  assert.deepEqual(
    suggested.map((c) => c.id),
    ["s2", "s1"],
  );
  assert.deepEqual(
    blocked.map((c) => c.name),
    ["Walt", "Xavier"],
  );
});

test("send targets: recent first; suggestions only while there are fewer than 4 People; never blocked", () => {
  const few = [
    contact("a", { last_transfer_at: ago(100) }),
    contact("b", { last_transfer_at: ago(10) }),
    contact("s", { state: "suggested" }),
    contact("x", { state: "blocked" }),
  ];
  assert.deepEqual(
    recentTargets(few, {}).map((c) => c.id),
    ["b", "a", "s"],
  );
  const many = ["p", "q", "r", "t"]
    .map((id) => contact(id))
    .concat(contact("s", { state: "suggested" }));
  assert.ok(!recentTargets(many, {}).some((c) => c.id === "s"));
});

test("type-ahead finds the next name with the prefix, wrapping around", () => {
  const labels = ["Anna", "Ben", "Anton", "Émile"];
  assert.equal(typeAhead(labels, 1, "a"), 2);
  assert.equal(typeAhead(labels, 3, "a"), 0);
  assert.equal(typeAhead(labels, 0, "em"), 3);
  assert.equal(typeAhead(labels, 0, "q"), -1);
});

test("after a removal the next row is selected, else the previous one", () => {
  assert.equal(neighbourAfterRemoval(["a", "b", "c"], "b"), "c");
  assert.equal(neighbourAfterRemoval(["a", "b", "c"], "c"), "b");
  assert.equal(neighbourAfterRemoval(["a"], "a"), null);
});

test("a tile reports the live send, else a delivery or refusal of the last 10 s", () => {
  const live = offer("o1", "waiting");
  const delivered = offer("o2", "delivered", { created_at: ago(5), updated_at: ago(2) });
  assert.equal(liveSendFor([delivered, live], "person", "anna", NOW)?.id, "o1");
  assert.equal(liveSendFor([delivered], "person", "anna", NOW)?.id, "o2");
  const old = offer("o3", "delivered", { updated_at: ago(11) });
  assert.equal(liveSendFor([old], "person", "anna", NOW), undefined);
  assert.equal(liveSendFor([offer("o4", "cancelled")], "person", "anna", NOW), undefined);
  assert.equal(liveSendFor([live], "device", "anna", NOW), undefined);
  assert.equal(resultEndsAt(delivered), Date.parse(delivered.updated_at) + 10_000);
  assert.equal(resultEndsAt(live), null);
});

test("sends listed under a person: live ones and those ended in the last 10 minutes, no cancelled", () => {
  const list = sendsFor(
    [
      offer("live", "queued"),
      offer("recent", "refused", { updated_at: ago(300) }),
      offer("old", "delivered", { updated_at: ago(3600) }),
      offer("gone", "cancelled"),
    ],
    "person",
    "anna",
    NOW,
  );
  assert.deepEqual(list.map((o) => o.id).sort(), ["live", "recent"]);
});

test("send status is honest: no percentage before bytes count; matched by offer id", () => {
  const accepted = offer("o1", "accepted");
  assert.deepEqual(sendStatus(accepted, []), { kind: "connecting" });
  const row = {
    task_id: "t",
    direction: "send",
    name: "Report.pdf",
    bytes_done: 1_000_000,
    total_bytes: 2_400_000,
    speed_bps: 1,
    channel: "relay",
    rtt_ms: null,
    state: "transferring",
    error: null,
    updated_at: ago(1),
    offer_id: "o1",
  };
  assert.deepEqual(sendStatus(accepted, [row]), { kind: "transferring", percent: 41 });
  assert.deepEqual(sendStatus(accepted, [{ ...row, bytes_done: 0 }]), { kind: "connecting" });
  assert.deepEqual(sendStatus(undefined, [], { ...row, phase: "preparing", bytes_done: 0 }), {
    kind: "preparing",
    percent: null,
  });
  assert.equal(sendStatus(undefined, []), null);
});

test("person status: send first, then presence, then the last transfer or when they were added", () => {
  const anna = contact("anna", { name: "Anna" });
  assert.equal(personStatus(en, rel, anna, undefined, { kind: "waiting" }).text, en.peopleWaiting);
  // A percentage says what it is a percentage of.
  assert.equal(personStatus(en, rel, anna, undefined, { kind: "transferring", percent: 41 }).text, "Sending 41%");
  assert.equal(personStatus(zh, rel, anna, undefined, { kind: "transferring", percent: 41 }).text, "正在发送 41%");
  assert.deepEqual(personStatus(en, rel, anna, { online: true, channel: "lan_direct" }, null), {
    tone: "ok",
    text: "Online · LAN",
  });
  assert.equal(personStatus(zh, rel, anna, { online: true, channel: "relay" }, null).text, "在线");
  assert.equal(
    personStatus(en, rel, anna, { online: false, channel: "unknown" }, null).tone,
    "off",
  );
  // Presence unknown: never a dot.
  const sent = personStatus(
    en,
    rel,
    { ...anna, origin: "sent_to", last_transfer_at: ago(60) },
    undefined,
    null,
  );
  assert.equal(sent.tone, "none");
  assert.match(sent.text, /^Sent @/);
  assert.match(personStatus(en, rel, anna, undefined, null).text, /^Added @/);
  assert.equal(
    personStatus(en, rel, { ...anna, state: "blocked" }, undefined, { kind: "waiting" }).text,
    "Blocked",
  );
  assert.equal(
    personStatus(en, rel, { ...anna, state: "suggested" }, undefined, null).text,
    "Suggested",
  );
});

test("device status: removed on the other device comes before presence", () => {
  const studio = device("studio");
  const channel = (c) => c;
  assert.deepEqual(
    deviceLine(
      en,
      rel,
      studio,
      { online: true, channel: "p2p_direct", not_trusted_back: true },
      null,
      channel,
    ),
    { tone: "danger", text: en.peopleRemovedThere },
  );
  assert.equal(
    deviceLine(en, rel, studio, { online: true, channel: "lan_direct" }, null, channel).text,
    "Online · lan_direct",
  );
  assert.equal(deviceLine(en, rel, studio, undefined, null, channel).text, en.deviceChecking);
});

test("the clipboard reason says why a desktop does not sync now", () => {
  const channel = (c) => (c === "relay" ? "Relay" : c);
  assert.match(
    clipboardLanReason(en, "Studio", { online: true, on_lan: false, channel: "relay" }, channel),
    /Relay/,
  );
  assert.equal(
    clipboardLanReason(
      en,
      "Studio",
      { online: true, on_lan: true, channel: "lan_direct" },
      channel,
    ),
    "Studio is on this local network now, so it syncs.",
  );
  assert.equal(clipboardLanReason(en, "Studio", undefined, channel), null);
  assert.equal(
    clipboardLanReason(en, "Studio", { online: true, not_trusted_back: true }, channel),
    null,
  );
});

test("countdown text is m:ss and never negative", () => {
  assert.equal(mmss(581_000), "9:41");
  assert.equal(mmss(59_001), "1:00");
  assert.equal(mmss(-5), "0:00");
});

test("a phone pairing that ends: paired closes the sheet and names the phone; expired keeps it", () => {
  const code = { pairing_id: "p1" };
  const view = {
    ...INITIAL_PEOPLE_VIEW,
    sheet: { kind: "invite" },
    pairing: { code, name: "Phone", expired: false },
  };
  const phone = device("ph", { iroh_node_id: null, name: "Pixel" });
  const paired = peopleViewAfter(
    view,
    { event: "phone_pairing", pairing_id: "p1", outcome: { state: "paired", device: phone } },
    en,
  );
  assert.deepEqual(paired.patch, { pairing: null, sheet: null });
  assert.equal(paired.added, phone);
  const expired = peopleViewAfter(
    view,
    { event: "phone_pairing", pairing_id: "p1", outcome: { state: "expired" } },
    en,
  );
  assert.equal(expired.patch.pairing.expired, true);
  assert.equal(
    peopleViewAfter(
      view,
      { event: "phone_pairing", pairing_id: "other", outcome: { state: "expired" } },
      en,
    ),
    null,
  );
  assert.ok(sameSelection({ kind: "person", id: "a" }, { kind: "person", id: "a", focus: true }));
  assert.ok(!sameSelection({ kind: "person", id: "a" }, { kind: "device", id: "a" }));
});

test("a sheet replaced by a pasted invite withdraws the phone pairing code it showed", () => {
  const code = { pairing_id: "pc1" };
  const phone = {
    ...INITIAL_PEOPLE_VIEW,
    sheet: { kind: "invite", invite: "device", segment: "phone" },
    pairing: { code, name: "iPhone", expired: false },
  };
  const pasted = replaceSheet(phone, { kind: "enter", code: "lightning://invite/v1/x" });
  assert.equal(pasted.withdraw, "pc1");
  assert.deepEqual(pasted.patch, {
    sheet: { kind: "enter", code: "lightning://invite/v1/x" },
    pairing: null,
    shortcut: null,
    ios: null,
  });
  assert.equal(pasted.closeIos, null);
  // An expired code needs no withdrawing; closing goes the same way.
  assert.equal(replaceSheet({ ...phone, pairing: { code, name: "", expired: true } }, null).withdraw, null);
  assert.equal(replaceSheet(phone, null).withdraw, "pc1");
  // ⇧⌘N on the device invite already open leaves it (and its code) alone.
  assert.deepEqual(replaceSheet(phone, { kind: "invite", invite: "device", segment: "computer" }), {
    patch: {},
    withdraw: null,
    closeIos: null,
  });
});

test("the iPhone guide closes with its sheet and hears of its page code and first contact", () => {
  const pageCode = { pairing_id: "pg1" };
  const iphone = device("ip", { iroh_node_id: null, name: "iPhone" });
  const ios = {
    setup: { setup_id: "s1" },
    name: "",
    credentials: { device: iphone },
    connected: false,
    page: { code: pageCode, expired: false, paired: null },
  };
  const view = {
    ...INITIAL_PEOPLE_VIEW,
    sheet: { kind: "invite", invite: "device", segment: "phone" },
    ios,
  };
  // Closing the sheet closes the guide and withdraws the unused page code.
  const closed = replaceSheet(view, null);
  assert.deepEqual(closed.closeIos, { setupId: "s1", pageCode: "pg1" });
  assert.equal(closed.patch.ios, null);
  // A used or expired page code needs no withdrawing.
  const used = { ...ios, page: { ...ios.page, paired: "iPhone web page" } };
  assert.deepEqual(replaceSheet({ ...view, ios: used }, null).closeIos, {
    setupId: "s1",
    pageCode: null,
  });
  // The page code paired: the guide stays open (no `added`, the sheet stays) and says so.
  const pagePhone = device("pp", { iroh_node_id: null, name: "iPhone web page" });
  const paired = peopleViewAfter(
    view,
    { event: "phone_pairing", pairing_id: "pg1", outcome: { state: "paired", device: pagePhone } },
    en,
  );
  assert.equal(paired.added, undefined);
  assert.equal(paired.patch.sheet, undefined);
  assert.equal(paired.patch.ios.page.paired, "iPhone web page");
  const expired = peopleViewAfter(
    view,
    { event: "phone_pairing", pairing_id: "pg1", outcome: { state: "expired" } },
    en,
  );
  assert.equal(expired.patch.ios.page.expired, true);
  // The Shortcuts' iPhone ran a Shortcut for the first time: connected, once.
  const seen = peopleViewAfter(view, { event: "phone_first_seen", device_id: "ip" }, en);
  assert.equal(seen.patch.ios.connected, true);
  assert.equal(
    peopleViewAfter({ ...view, ios: { ...ios, connected: true } }, { event: "phone_first_seen", device_id: "ip" }, en),
    null,
  );
  assert.equal(peopleViewAfter(view, { event: "phone_first_seen", device_id: "other" }, en), null);
});

test("a peer the core could only call Unnamed gets no made-up initials", () => {
  assert.equal(isUnnamed("Unnamed a1b2c3d4"), true);
  assert.equal(isUnnamed("Unnamed Person"), false);
  assert.equal(isUnnamed("Anna"), false);
});
