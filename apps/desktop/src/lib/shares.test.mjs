// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { canStillStop, isExpired, isSharing, remoteCopyLeft, splitShares } from "./shares.ts";

const NOW = Date.parse("2026-11-29T12:00:00Z");
const share = (id, status, expires_at = null) => ({ id, status, policy: { expires_at } });

test("a share past its expiry is ended even before the core sweeps it", () => {
  const lapsed = share("lapsed", "active", "2026-11-29T11:59:59Z");
  assert.equal(isExpired(lapsed, NOW), true);
  assert.equal(isSharing(lapsed, NOW), false);
  // Exactly at the expiry time it is over.
  assert.equal(isSharing(share("edge", "active", "2026-11-29T12:00:00Z"), NOW), false);
  assert.equal(isSharing(share("later", "active", "2026-11-29T12:00:01Z"), NOW), true);
  assert.equal(isSharing(share("forever", "active"), NOW), true);
});

test("the share list splits into what is shared now and what has ended, order kept", () => {
  const list = [
    share("a", "active"),
    share("b", "revoked"),
    share("c", "active", "2026-11-29T11:00:00Z"),
    share("d", "completed"),
    share("e", "active", "2026-11-30T00:00:00Z"),
    share("f", "expired", "2026-11-28T00:00:00Z"),
    share("g", "failed"),
  ];
  const { active, ended } = splitShares(list, NOW);
  assert.deepEqual(
    active.map((s) => s.id),
    ["a", "e"],
  );
  assert.deepEqual(
    ended.map((s) => s.id),
    ["b", "c", "d", "f", "g"],
  );
  assert.deepEqual(splitShares([], NOW), { active: [], ended: [] });
});

test("only a used-up link can still be stopped once it has ended", () => {
  assert.equal(canStillStop(share("used-up", "completed")), true);
  for (const status of ["revoked", "expired", "failed"]) {
    assert.equal(canStillStop(share(status, status)), false, status);
  }
});

test("a cloud copy is left behind only when its deletion was given up", () => {
  const cloud = (cleanup) => ({ ...share("x", "revoked"), openlist: { public_link: false, cleanup } });
  assert.equal(remoteCopyLeft(cloud({ state: "abandoned", attempts: 3 })), true);
  assert.equal(remoteCopyLeft(cloud({ state: "pending", attempts: 1 })), false);
  assert.equal(remoteCopyLeft(cloud(null)), false);
  assert.equal(remoteCopyLeft(share("p2p", "revoked")), false);
});
