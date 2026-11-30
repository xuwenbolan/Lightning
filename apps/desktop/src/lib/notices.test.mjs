// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import {
  answerNameNotice,
  NAME_NOTICE_KEY,
  nameNoticeAnswered,
  orderNotices,
  wantsNameNotice,
} from "./notices.ts";

const config = (patch = {}) => ({
  onboarding_completed: true,
  display_name: undefined,
  privacy: { share_identity: true, share_presence: true },
  ...patch,
});

test("notices that say something was lost come first, the others keep their order", () => {
  const relay = { kind: "relay_url_ignored" };
  const repaired = { kind: "config_recovered", backup_path: null, reset_keys: [], full_reset: false };
  const db = { kind: "state_db_recovered", backup_path: "/x" };
  const identity = { kind: "identity_reset", backup_path: "/y" };
  assert.deepEqual(orderNotices([relay, db, repaired, identity]), [db, identity, relay, repaired]);
});

test("the name notice asks once, after onboarding, while people would see no name", () => {
  assert.equal(wantsNameNotice(config(), false), true, "no name set");
  assert.equal(wantsNameNotice(config({ display_name: "  " }), false), true, "blank is no name");
  assert.equal(wantsNameNotice(config({ display_name: "Anna" }), false), false);
  assert.equal(
    wantsNameNotice(config({ display_name: "Anna", privacy: { share_identity: false } }), false),
    true,
    "a name nobody sees",
  );
  assert.equal(wantsNameNotice(config(), true), false, "answered before");
  assert.equal(wantsNameNotice(config({ onboarding_completed: false }), false), false);
});

test("the answer is kept on this install; no storage counts as answered", () => {
  const store = new Map();
  const storage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v) };
  assert.equal(nameNoticeAnswered(storage), false);
  answerNameNotice(storage);
  assert.equal(store.get(NAME_NOTICE_KEY), "1");
  assert.equal(nameNoticeAnswered(storage), true);
  assert.equal(nameNoticeAnswered(undefined), true);
  const broken = { getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("denied"); } };
  assert.equal(nameNoticeAnswered(broken), true);
  answerNameNotice(broken);
});
