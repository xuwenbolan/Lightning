// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { joinBytes, MAX_SIZE_BYTES, MIN_SIZE_BYTES, splitBytes } from "./size.ts";

const MB = 1024 ** 2;
const GB = 1024 ** 3;

test("a stored size reads back in the unit it was typed in", () => {
  assert.deepEqual(splitBytes(2 * GB), { value: 2, unit: "GB" });
  assert.deepEqual(splitBytes(512 * MB), { value: 512, unit: "MB" });
  assert.deepEqual(splitBytes(1536 * MB), { value: 1536, unit: "MB" }, "1.5 GB is not a whole GB");
  assert.deepEqual(splitBytes(1024 * GB), { value: 1024, unit: "GB" });
  // A hand-edited value that is a whole number of neither is rounded, never shown as 0.
  assert.deepEqual(splitBytes(1000), { value: 1, unit: "MB" });
});

test("only whole numbers between 1 MB and 1 TB are sizes", () => {
  assert.equal(joinBytes("2", "GB"), 2 * GB);
  assert.equal(joinBytes(" 300 ", "MB"), 300 * MB);
  assert.equal(joinBytes("1", "MB"), MIN_SIZE_BYTES);
  assert.equal(joinBytes("1024", "GB"), MAX_SIZE_BYTES);
  for (const bad of ["", "0", "1.5", "-1", "2 GB", "1025", "abc", "99999"]) {
    assert.equal(joinBytes(bad, "GB"), null, bad);
  }
  assert.equal(joinBytes("0", "MB"), null);
});
