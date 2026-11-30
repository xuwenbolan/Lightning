// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { dictionaries, fmt, plural, resolveLocale, spaceDigits } from "./i18n/index.ts";

const SRC = fileURLToPath(new URL("..", import.meta.url));

/** All messages of a dictionary entry: the string itself, or every form of a plural. */
const forms = (value) => (typeof value === "string" ? [value] : Object.values(value));
const placeholders = (text) => [...new Set(text.match(/\{\w+\}/g) ?? [])].sort();

test("plural picks the form the count takes in the locale", () => {
  const files = dictionaries["en-US"].receiveDone;
  assert.equal(plural("en-US", files, 1), "Received 1 file");
  assert.equal(plural("en-US", files, 2), "Received 2 files");
  // English treats zero as plural.
  assert.equal(plural("en-US", files, 0), "Received 0 files");
  assert.equal(plural("zh-CN", dictionaries["zh-CN"].receiveDone, 1), "已接收 1 个文件");
});

test("plural falls back to `other` when a category has no form", () => {
  assert.equal(plural("en-US", { other: "{n} things" }, 1), "1 things");
});

test("resolveLocale keeps a supported setting and maps anything else to the system language", () => {
  assert.equal(resolveLocale("en-US"), "en-US");
  assert.equal(resolveLocale("zh-CN"), "zh-CN");
  assert.ok(["zh-CN", "en-US"].includes(resolveLocale("auto")));
});

test("both languages have the same shape for every message", () => {
  const zh = dictionaries["zh-CN"];
  const en = dictionaries["en-US"];
  assert.deepEqual(Object.keys(en).sort(), Object.keys(zh).sort());
  for (const key of Object.keys(zh)) {
    assert.equal(typeof en[key], typeof zh[key], `${key}: string in one language, plural in the other`);
    for (const value of [zh[key], en[key]]) {
      if (typeof value === "string") continue;
      assert.ok(typeof value.other === "string", `${key}: a plural needs an "other" form`);
      for (const text of Object.values(value)) assert.match(text, /\{n\}/, `${key}: plural form without {n}`);
    }
  }
});

test("a translation uses the same placeholders as the original", () => {
  const zh = dictionaries["zh-CN"];
  const en = dictionaries["en-US"];
  for (const key of Object.keys(zh)) {
    const expected = placeholders(forms(zh[key])[0]);
    for (const text of [...forms(zh[key]), ...forms(en[key])]) {
      assert.deepEqual(placeholders(text), expected, `${key}: "${text}"`);
    }
  }
});

test("English has no \"(s)\" pseudo-plurals", () => {
  for (const [key, value] of Object.entries(dictionaries["en-US"])) {
    for (const text of forms(value)) assert.doesNotMatch(text, /\(s\)/, key);
  }
});

test("every message is used by the UI", () => {
  const sources = readdirSync(SRC, { recursive: true })
    .filter((file) => /\.tsx?$/.test(file) && !/(^|[\\/])i18n[\\/]/.test(file))
    .map((file) => readFileSync(join(SRC, file), "utf8"))
    .join("\n");
  // Messages are read as `t.key` (or `dictionaries[locale].key`).
  const unused = Object.keys(dictionaries["zh-CN"]).filter(
    (key) => !new RegExp(`(?<![\\w$])(?:t|\\])\\.${key}\\b`).test(sources),
  );
  assert.deepEqual(unused, []);
});

test("fmt drops the space next to a name only between two CJK neighbours", () => {
  assert.equal(fmt("屏蔽 {name}", { name: "安娜" }), "屏蔽安娜");
  assert.equal(fmt("屏蔽 {name}", { name: "Anna" }), "屏蔽 Anna");
  assert.equal(fmt("等待 {name} 接收", { name: "安娜" }), "等待安娜接收");
  assert.equal(fmt("等待 {name} 接收", { name: "Anna Li" }), "等待 Anna Li 接收");
  assert.equal(fmt("{name} 想发给你{summary}", { name: "安娜", summary: "「a.pdf」" }), "安娜想发给你「a.pdf」");
  // Numbers keep their space; English is untouched.
  assert.equal(fmt("还有 {n} 个", { n: 3 }), "还有 3 个");
  assert.equal(fmt("Block {name}", { name: "安娜" }), "Block 安娜");
  // A placeholder without a value stays as it is.
  assert.equal(fmt("屏蔽 {name}", {}), "屏蔽 {name}");
  // Values are still inserted literally.
  assert.equal(fmt("屏蔽 {name}", { name: "$&" }), "屏蔽 $&");
});

test("relative times put a space between the number and the Chinese unit", () => {
  const rtf = new Intl.RelativeTimeFormat("zh-CN", { numeric: "auto", style: "short" });
  assert.equal(spaceDigits(rtf.format(-3, "day")), "3 天前");
  assert.equal(spaceDigits(rtf.format(-1, "day")), "昨天");
  assert.equal(spaceDigits("5 min ago"), "5 min ago");
});
