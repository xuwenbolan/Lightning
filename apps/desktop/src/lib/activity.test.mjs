// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import {
  groupActivity,
  LinkClaims,
  outcomeOf,
  retryFor,
  rowAction,
  transfersTabCount,
} from "./activity.ts";

const transfer = (patch = {}) => ({
  task_id: "t",
  direction: "receive",
  name: "a.pdf",
  bytes_done: 0,
  total_bytes: 0,
  speed_bps: 0,
  channel: "unknown",
  rtt_ms: null,
  state: "connecting",
  error: null,
  updated_at: "2026-11-29T10:00:00Z",
  ...patch,
});
const offer = (patch = {}) => ({
  id: "o",
  state: "pending",
  created_at: "2026-11-29T10:00:00Z",
  ...patch,
});

test("activity groups: requests newest first, failed requests only without a row, ignored apart", () => {
  const groups = groupActivity(
    [
      transfer({ task_id: "run", state: "transferring" }),
      transfer({ task_id: "old", state: "completed", updated_at: "2026-11-29T09:00:00Z" }),
      transfer({ task_id: "new", state: "failed", updated_at: "2026-11-29T11:00:00Z", offer_id: "f1" }),
    ],
    [
      offer({ id: "p1", created_at: "2026-11-29T08:00:00Z" }),
      offer({ id: "p2", created_at: "2026-11-29T09:00:00Z" }),
      offer({ id: "f1", state: "failed" }),
      offer({ id: "f2", state: "failed" }),
      offer({ id: "i1", state: "ignored" }),
      offer({ id: "done", state: "completed" }),
    ],
    [{ id: "s1", state: "waiting" }, { id: "s2", state: "delivered" }],
  );
  assert.deepEqual(groups.requests.map((o) => o.id), ["p2", "p1"]);
  assert.deepEqual(groups.failedRequests.map((o) => o.id), ["f2"]);
  assert.deepEqual(groups.ignored.map((o) => o.id), ["i1"]);
  assert.deepEqual(groups.sends.map((o) => o.id), ["s1"]);
  assert.deepEqual(groups.running.map((t) => t.task_id), ["run"]);
  assert.deepEqual(groups.finished.map((t) => t.task_id), ["new", "old"]);
  assert.equal(transfersTabCount(groups), 3);
});

test("only what can be tried again gets Try Again", () => {
  const failed = (patch) => transfer({ state: "failed", ...patch });
  const links = new Map([["t", "lightning://v3/x"]]);
  const incoming = [offer({ id: "o1", state: "failed" }), offer({ id: "o2", state: "completed" })];
  assert.deepEqual(retryFor(failed({ error_code: "peer_unreachable" }), incoming, links), {
    kind: "link",
    link: "lightning://v3/x",
  });
  assert.deepEqual(
    retryFor(failed({ error_code: "timeout", offer_id: "o1" }), incoming, links),
    { kind: "accept_offer", offerId: "o1" },
  );
  // The request is over (or gone): nothing to accept again.
  assert.equal(retryFor(failed({ error_code: "timeout", offer_id: "o2" }), incoming, links), null);
  // A failure that trying again does not fix, a link of an earlier session, a send.
  assert.equal(retryFor(failed({ error_code: "share_expired" }), incoming, links), null);
  assert.equal(retryFor(failed({ task_id: "x", error_code: "timeout" }), incoming, links), null);
  assert.equal(retryFor(failed({ direction: "send", error_code: "timeout" }), incoming, links), null);
  // Interrupted counts as failed and can be tried again; cancelled is the user's choice.
  assert.ok(retryFor(failed({ error_code: "interrupted" }), incoming, links));
  assert.equal(retryFor(transfer({ state: "cancelled" }), incoming, links), null);
});

test("the action of a failed row fits the row", () => {
  const failed = (patch) => transfer({ state: "failed", ...patch });
  assert.deepEqual(rowAction(failed({ error_code: "no_space" })), { kind: "change_folder" });
  assert.equal(rowAction(failed({ direction: "send", error_code: "no_space" })), null);
  assert.equal(rowAction(failed({ direction: "send", error_code: "not_allowed" })), null);
  assert.deepEqual(rowAction(failed({ direction: "send", error_code: "not_allowed", offer_id: "o" })), {
    kind: "copy_link_instead",
  });
  assert.equal(rowAction(failed({ error_code: "timeout" })), null, "retry is not a row action");
  assert.equal(rowAction(transfer({ state: "completed", error_code: "no_space" })), null);
});

test("cancelled and interrupted rows are neutral", () => {
  assert.equal(outcomeOf({ state: "completed" }), "ok");
  assert.equal(outcomeOf({ state: "cancelled" }), "neutral");
  assert.equal(outcomeOf({ state: "failed", error_code: "interrupted" }), "neutral");
  assert.equal(outcomeOf({ state: "failed", error_code: "timeout" }), "failed");
  assert.equal(outcomeOf({ state: "failed" }), "failed");
});

test("a link receive is matched with the row it opened", () => {
  const claims = new LinkClaims();
  // A row of another transfer that was already running is not taken.
  assert.equal(claims.observe(transfer({ task_id: "before", bytes_done: 5 }), 0), false);
  claims.expect(1, "link-1", 0);
  claims.expect(2, "link-2", 0);
  // A phone's upload and a row seen before are not link receives.
  assert.equal(claims.observe(transfer({ task_id: "phone", channel: "lan_bridge" }), 1), false);
  assert.equal(claims.observe(transfer({ task_id: "before" }), 1), false);
  assert.equal(claims.observe(transfer({ task_id: "a" }), 2), true);
  assert.equal(claims.observe(transfer({ task_id: "b", state: "queued" }), 3), true);
  assert.deepEqual([...claims.links()], [["a", "link-1"], ["b", "link-2"]]);
  // Later events of the row change nothing.
  assert.equal(claims.observe(transfer({ task_id: "a", state: "failed" }), 4), false);
  // Nothing waits any more.
  assert.equal(claims.observe(transfer({ task_id: "c" }), 5), false);
});

test("a request's receive that looked like a link gives the link up", () => {
  const claims = new LinkClaims();
  claims.expect(1, "link-1", 0);
  assert.equal(claims.observe(transfer({ task_id: "offer-row" }), 1), true);
  // Its second event names its offer: it was not the link's row.
  assert.equal(claims.observe(transfer({ task_id: "offer-row", offer_id: "o" }), 2), true);
  assert.equal(claims.links().size, 0);
});

test("a request's row that took the link hands it to the link's own row", () => {
  const claims = new LinkClaims();
  claims.expect(1, "link-1", 10);
  // The request's row opens first and takes the link; the link's own row opens after it.
  assert.equal(claims.observe(transfer({ task_id: "offer-row" }), 11), true);
  assert.equal(claims.observe(transfer({ task_id: "link-row" }), 12), false);
  assert.equal(claims.observe(transfer({ task_id: "offer-row", offer_id: "o" }), 13), true);
  assert.deepEqual([...claims.links()], [["link-row", "link-1"]]);
  // A row that opened before the link was asked for never gets it.
  const early = new LinkClaims();
  early.observe(transfer({ task_id: "early" }), 1);
  early.expect(1, "link-1", 5);
  early.observe(transfer({ task_id: "offer-row" }), 6);
  early.observe(transfer({ task_id: "offer-row", offer_id: "o" }), 7);
  assert.equal(early.links().size, 0);
});

test("a receive that answered, or waited too long, takes no row", () => {
  const claims = new LinkClaims();
  claims.expect(1, "link-1", 0);
  claims.settle(1);
  assert.equal(claims.observe(transfer({ task_id: "a" }), 1), false);
  claims.expect(2, "link-2", 0);
  assert.equal(claims.observe(transfer({ task_id: "b" }), LinkClaims.MAX_WAIT_MS + 1), false);
});
