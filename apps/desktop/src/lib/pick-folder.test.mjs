// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { folderOfPick, lastFolderKey, rememberPick, startFolder } from "./pick-folder.ts";

function memory(entries = {}) {
  const map = new Map(Object.entries(entries));
  return {
    map,
    getItem: (key) => map.get(key) ?? null,
    setItem: (key, value) => void map.set(key, value),
  };
}

const KEY = lastFolderKey("quick-send");
const yes = async () => true;
const no = async () => false;

test("each window remembers its own folder", () => {
  assert.notEqual(lastFolderKey("main"), lastFolderKey("quick-send"));
});

test("the dialog starts where the last pick was made", async () => {
  const mem = memory({ [KEY]: "D:\\Photos" });
  const never = async () => assert.fail("no fallback when a folder is remembered");
  assert.equal(await startFolder(mem, KEY, yes, [never]), "D:\\Photos");
});

test("a remembered folder that is gone is not used", async () => {
  const mem = memory({ [KEY]: "E:\\Unplugged" });
  const downloads = async () => "C:\\Users\\me\\Downloads";
  assert.equal(await startFolder(mem, KEY, no, [downloads]), "C:\\Users\\me\\Downloads");
  // A failing check counts as gone.
  const broken = async () => {
    throw new Error("not allowed");
  };
  assert.equal(await startFolder(mem, KEY, broken, [downloads]), "C:\\Users\\me\\Downloads");
});

test("without a remembered folder it starts in the first folder the system knows", async () => {
  const missing = async () => {
    throw new Error("unknown path");
  };
  const downloads = async () => "C:\\Users\\me\\Downloads";
  assert.equal(await startFolder(memory(), KEY, yes, [downloads]), "C:\\Users\\me\\Downloads");
  // Downloads unknown: home.
  assert.equal(await startFolder(memory(), KEY, yes, [missing, async () => "/home/me"]), "/home/me");
  // Nothing known, or no storage at all: left to the system.
  assert.equal(await startFolder(undefined, KEY, yes, [missing]), undefined);
  const broken = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {},
  };
  assert.equal(await startFolder(broken, KEY, yes, [downloads]), "C:\\Users\\me\\Downloads");
});

test("the folder to remember is the one the first picked item is in", () => {
  assert.equal(folderOfPick(["C:\\Users\\me\\Desktop\\a.txt", "C:\\x\\b.txt"]), "C:\\Users\\me\\Desktop");
  assert.equal(folderOfPick(["/Users/me/Documents/Project"]), "/Users/me/Documents");
  // Drive roots stay roots, not "the current folder on drive C".
  assert.equal(folderOfPick(["C:\\a.txt"]), "C:\\");
  assert.equal(folderOfPick(["C:\\"]), "C:\\");
  assert.equal(folderOfPick(["/a.txt"]), "/");
  assert.equal(folderOfPick([]), undefined);
});

test("a pick is remembered for the next dialog, a cancelled one changes nothing", async () => {
  const mem = memory();
  rememberPick(mem, KEY, []);
  assert.equal(mem.map.size, 0);
  rememberPick(mem, KEY, ["/Users/me/Movies/clip.mov"]);
  assert.equal(await startFolder(mem, KEY, yes, []), "/Users/me/Movies");
  // Storage that refuses writes is not an error.
  const full = {
    getItem: () => null,
    setItem: () => {
      throw new Error("quota exceeded");
    },
  };
  assert.doesNotThrow(() => rememberPick(full, KEY, ["/a/b.txt"]));
});
