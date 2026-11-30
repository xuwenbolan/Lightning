// Keeps the UI on one design system: the .lt-* classes and tokens of src/index.css.
// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const SRC = fileURLToPath(new URL("..", import.meta.url));
// index.css imports the stylesheet in parts (src/styles/); read them in its order.
const css = [...readFileSync(join(SRC, "index.css"), "utf8").matchAll(/@import "\.\/(styles\/[\w-]+\.css)";/g)]
  .map((m) => readFileSync(join(SRC, m[1]), "utf8"))
  .join("\n");
const components = readdirSync(SRC, { recursive: true })
  .filter((file) => file.endsWith(".tsx"))
  .map((file) => [file, readFileSync(join(SRC, file), "utf8")]);
const markup = components.map(([, source]) => source).join("\n");

const defined = new Set([...css.matchAll(/\.(lt-[a-z0-9-]+)/g)].map((m) => m[1]));
const used = new Set([...markup.matchAll(/(?<![\w-])(lt-[a-z0-9-]+)/g)].map((m) => m[1]));

test("every .lt-* class in the stylesheet is used by a component", () => {
  assert.deepEqual([...defined].filter((name) => !used.has(name)).sort(), []);
});

test("every lt-* class a component uses is defined in the stylesheet", () => {
  assert.deepEqual([...used].filter((name) => !defined.has(name)).sort(), []);
});

test("every var() in the stylesheet refers to a declared token", () => {
  const declared = new Set([...css.matchAll(/(--[\w-]+)\s*:/g)].map((m) => m[1]));
  const referenced = new Set([...css.matchAll(/var\((--[\w-]+)/g)].map((m) => m[1]));
  assert.deepEqual([...referenced].filter((name) => !declared.has(name)).sort(), []);
});

test("every token is used", () => {
  const declared = new Set([...css.matchAll(/(--[\w-]+)\s*:/g)].map((m) => m[1]));
  const referenced = new Set([...css.matchAll(/var\((--[\w-]+)/g)].map((m) => m[1]));
  assert.deepEqual([...declared].filter((name) => !referenced.has(name)).sort(), []);
});

test("components take colours and sizes from the stylesheet, not from inline styles", () => {
  for (const [file, source] of components) {
    // The one legitimate inline style is a value computed at run time (the progress fraction).
    const inline = [...source.matchAll(/style=\{/g)].length;
    assert.equal(inline, file.endsWith("primitives.tsx") ? 1 : 0, `${file}: inline style`);
    assert.doesNotMatch(source, /#[0-9a-f]{6}\b|rgba?\(/i, `${file}: colour literal`);
  }
});
