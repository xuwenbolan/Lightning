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

// Only a link to one of this device's own shares may be copied as `own_share_link`, which also
// reaches the user's other desktops: tokens, invites, keys and the rest stay `private`. A new
// place that copies with that kind has to be added here on purpose.
test("only share-link copies are marked as such", async () => {
  const { readdirSync, readFileSync } = await import("node:fs");
  const { join, relative } = await import("node:path");
  const root = new URL("../", import.meta.url).pathname;
  const files = [];
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) walk(path);
      else if (/\.(ts|tsx)$/.test(entry.name)) files.push(path);
    }
  };
  walk(root);
  const marking = files
    .filter((path) => readFileSync(path, "utf8").includes('"own_share_link"'))
    .map((path) => relative(root, path).replaceAll("\\", "/"))
    .sort();
  assert.deepEqual(marking, [
    "components/CopyButton.tsx",
    "lib/copy-core.ts",
    "lib/tauri/types.ts",
    "pages/ActivityPage.tsx",
    "pages/QuickSend.tsx",
    "pages/send/CreatedBanner.tsx",
    // "Copy Link Instead": the link to a share this device just made in place of a send.
    "state/requests.ts",
    "state/transfer.ts",
  ]);
});
