// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import test from "node:test";
import { dictionaries } from "./i18n/index.ts";
import {
  metaLine,
  tightQuotes,
  expiryText,
  minutesUntil,
  sendSummary,
  summaryText,
  summaryTitle,
  truncateMiddle,
} from "./summary.ts";

const en = dictionaries["en-US"];
const zh = dictionaries["zh-CN"];
const summary = (patch) => ({ name: "", file_count: 1, total_bytes: 10, is_dir: false, ...patch });

test("a long name is cut in the middle and keeps its extension", () => {
  assert.equal(truncateMiddle("short.pdf"), "short.pdf");
  const cut = truncateMiddle("Quarterly-report-final-final-really-final-v2.pdf", 30);
  assert.equal([...cut].length, 30);
  assert.ok(cut.endsWith(".pdf"), cut);
  assert.ok(cut.startsWith("Quarterly"), cut);
  assert.ok(cut.includes("…"));
  // A long "extension" is not one: the cut is plain.
  assert.equal([...truncateMiddle("a".repeat(30) + ".verylongextension", 20)].length, 20);
  // Code points, never half an emoji or a surrogate pair.
  const emoji = truncateMiddle("😀".repeat(50) + ".png", 12);
  assert.equal([...emoji].length, 12);
  assert.ok(!/[\uD800-\uDFFF]/.test(emoji.replace(/\p{Extended_Pictographic}/gu, "")));
});

test("the summary says one file by name, a folder by name, several by number", () => {
  assert.equal(summaryText(en, "en-US", summary({ name: "Q3 Report.pdf" })), "“Q3 Report.pdf”");
  assert.equal(summaryText(zh, "zh-CN", summary({ name: "Q3 Report.pdf" })), "「Q3 Report.pdf」");
  assert.equal(
    summaryText(en, "en-US", summary({ name: "Photos", is_dir: true, file_count: 40 })),
    "“Photos” folder",
  );
  assert.equal(summaryText(zh, "zh-CN", summary({ name: "照片", is_dir: true, file_count: 40 })), "「照片」文件夹");
  assert.equal(
    summaryText(en, "en-US", summary({ name: "3 items", file_count: 3, top_names: ["a", "b", "c"] })),
    "3 items",
  );
  assert.equal(summaryText(zh, "zh-CN", summary({ file_count: 3, top_names: ["a", "b", "c"] })), "3 个项目");
  // A sender that did not say.
  assert.equal(summaryText(en, "en-US", summary({ file_count: 0 })), "Files");
  assert.equal(summaryText(zh, "zh-CN", summary({ file_count: 0 })), "文件");
});

test("the title behind a count lists the names", () => {
  assert.equal(summaryTitle(summary({ top_names: ["a", "b"] })), "a\nb");
  assert.equal(summaryTitle(summary({ name: "one.txt" })), "one.txt");
  // One folder of many files is the one item; several items are counted.
  const folder = sendSummary({ name: "Photos", file_count: 40, total_bytes: 9 });
  assert.equal(summaryText(en, "en-US", folder), "“Photos”");
  const several = sendSummary({ name: "3 items", file_count: 12, total_bytes: 9 });
  assert.equal(summaryText(zh, "zh-CN", several), "3 个项目");
});

test("expiry is said in hours, then minutes, then less than a minute", () => {
  const now = Date.parse("2026-11-29T10:00:00Z");
  const at = (ms) => new Date(now + ms).toISOString();
  assert.equal(expiryText(en, "en-US", at(23.5 * 3600_000), now), "Expires in 23 h");
  assert.equal(expiryText(zh, "zh-CN", at(23.5 * 3600_000), now), "23 小时后过期");
  assert.equal(expiryText(en, "en-US", at(42 * 60_000 + 5000), now), "Expires in 42 min");
  assert.equal(expiryText(zh, "zh-CN", at(42 * 60_000 + 5000), now), "42 分钟后过期");
  assert.equal(expiryText(en, "en-US", at(30_000), now), "Expires in less than a minute");
  assert.equal(expiryText(zh, "zh-CN", at(30_000), now), "不到 1 分钟后过期");
  assert.equal(expiryText(en, "en-US", at(-1), now), null);
  assert.equal(minutesUntil(at(90_000), now), 2);
  assert.equal(minutesUntil(at(-5), now), 0);
});


test("a row's line joins with a middle dot, tight against Chinese corner quotes", () => {
  assert.equal(metaLine(["安娜", "「a.pdf」", "2 MB"]), "安娜 ·「a.pdf」· 2 MB");
  assert.equal(metaLine(["Anna", null, "“a.pdf”", "2 MB"]), "Anna · “a.pdf” · 2 MB");
  assert.equal(tightQuotes("安娜 · 3 个项目"), "安娜 · 3 个项目");
});
