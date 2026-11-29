// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { writeClipboard } from "./copy-core.ts";

function writers(native) {
  const web = [];
  return {
    web,
    writers: {
      native: async () => {
        if (native === "throws") throw new Error("the system clipboard could not be written");
        return native;
      },
      web: async (text) => {
        web.push(text);
        return true;
      },
    },
  };
}

test("a sensitive copy is not retried through the web APIs when the native write fails", async () => {
  for (const native of ["failed", "throws"]) {
    const { web, writers: w } = writers(native);
    assert.equal(await writeClipboard("lightning://v2/secret", {}, w), false);
    assert.equal(await writeClipboard("lightning://v2/secret", { sensitive: true }, w), false);
    assert.deepEqual(web, [], "the web write would put the link in the clipboard history");
  }
});

test("ordinary text falls back to the web APIs when the native write fails", async () => {
  const { web, writers: w } = writers("throws");
  assert.equal(await writeClipboard("hello", { sensitive: false }, w), true);
  assert.deepEqual(web, ["hello"]);
});

test("the native write is used when it works, and the web APIs only without the shell", async () => {
  const done = writers("done");
  assert.equal(await writeClipboard("token", {}, done.writers), true);
  assert.deepEqual(done.web, []);
  // The browser preview has no shell and no clipboard history: the web APIs are fine there.
  const absent = writers("absent");
  assert.equal(await writeClipboard("token", {}, absent.writers), true);
  assert.deepEqual(absent.web, ["token"]);
});

test("a failing web write is reported, not thrown", async () => {
  const w = {
    native: async () => "absent",
    web: async () => {
      throw new Error("denied");
    },
  };
  assert.equal(await writeClipboard("x", { sensitive: false }, w), false);
});
