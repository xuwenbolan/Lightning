// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { parseLaunchHints, resolveDark, resolveMaterial } from "./appearance.ts";

test("an explicit theme wins over the OS appearance", () => {
  assert.equal(resolveDark("dark", false), true);
  assert.equal(resolveDark("light", true), false);
});

test("the system theme follows the OS appearance", () => {
  assert.equal(resolveDark("system", true), true);
  assert.equal(resolveDark("system", false), false);
});

test("stored launch hints round-trip", () => {
  assert.deepEqual(parseLaunchHints('{"theme":"dark","onboarded":true}'), {
    theme: "dark",
    onboarded: true,
  });
  assert.deepEqual(parseLaunchHints('{"theme":"system"}'), { theme: "system", onboarded: false });
});

test("unreadable launch hints count as nothing stored", () => {
  for (const raw of [null, "", "not json", "null", "42", "[]", '{"theme":1}', '{"onboarded":true}']) {
    assert.equal(parseLaunchHints(raw), null, String(raw));
  }
});

test("only a reported native material lets surfaces go transparent", () => {
  assert.equal(resolveMaterial("native"), "native");
  for (const reported of ["solid", undefined, null, "", "mica", true]) {
    assert.equal(resolveMaterial(reported), "solid", String(reported));
  }
});
