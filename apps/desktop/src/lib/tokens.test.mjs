// Contrast contract of the colour tokens in src/index.css, for both themes and both skins.
// Run with: node --test "src/**/*.test.mjs"   (Node 22.18+; no dependencies)
//
// Text needs 4.5:1 (WCAG 1.4.3), marks that carry meaning 3:1 (WCAG 1.4.11). Change a token and
// this says which pairing it broke.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

// index.css imports the stylesheet in parts (src/styles/); read them in its order.
const index = readFileSync(new URL("../index.css", import.meta.url), "utf8");
const css = [...index.matchAll(/@import "\.\/(styles\/[\w-]+\.css)";/g)]
  .map((m) => readFileSync(new URL(`../${m[1]}`, import.meta.url), "utf8"))
  .join("\n")
  .replace(
  /\/\*[\s\S]*?\*\//g,
  "",
);

/** Custom properties declared by the first rule whose selector is exactly `selector`. */
function declarations(selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const rule = new RegExp(`(?:^|[}\\s])${escaped}\\s*\\{([^}]*)\\}`).exec(css);
  assert.ok(rule, `no rule for ${selector}`);
  return Object.fromEntries(
    [...rule[1].matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]),
  );
}

const ROOT = declarations(":root");
const DARK = declarations(".dark");
const WINDOWS = declarations('html[data-platform="windows"]');
const WINDOWS_DARK = declarations('html[data-platform="windows"].dark');

// Same order as the cascade on <html>: the skin beats the theme, skin + theme beats both.
const THEMES = {
  "macOS light": { ...ROOT },
  "macOS dark": { ...ROOT, ...DARK },
  "Windows light": { ...ROOT, ...WINDOWS },
  "Windows dark": { ...ROOT, ...DARK, ...WINDOWS, ...WINDOWS_DARK },
};

function resolve(theme, value) {
  let out = value;
  for (let depth = 0; /var\(/.test(out); depth++) {
    assert.ok(depth < 8, `var() cycle in ${value}`);
    out = out.replace(/var\((--[\w-]+)\)/g, (_, name) => {
      assert.ok(name in theme, `${name} is not defined`);
      return theme[name];
    });
  }
  return out;
}

/** "#rrggbb" or "rgb(r g b / a)" → [r, g, b, a]. */
function parseColor(text) {
  const hex = /^#([0-9a-f]{6})$/i.exec(text);
  if (hex) return [0, 2, 4].map((i) => parseInt(hex[1].slice(i, i + 2), 16)).concat(1);
  const short = /^#([0-9a-f]{3})$/i.exec(text);
  if (short) return [...short[1]].map((c) => parseInt(c + c, 16)).concat(1);
  const rgb = /^rgb\(\s*(\d+)\s+(\d+)\s+(\d+)\s*(?:\/\s*([\d.]+))?\s*\)$/.exec(text);
  assert.ok(rgb, `unsupported colour: ${text}`);
  return [Number(rgb[1]), Number(rgb[2]), Number(rgb[3]), rgb[4] === undefined ? 1 : Number(rgb[4])];
}

/** Paint `layers` (bottom first) on top of each other; the bottom one must be opaque. */
function flatten(layers) {
  return layers.reduce((under, [r, g, b, a]) => [
    r * a + under[0] * (1 - a),
    g * a + under[1] * (1 - a),
    b * a + under[2] * (1 - a),
    1,
  ]);
}

function luminance([r, g, b]) {
  const lin = (c) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

function contrast(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

// Where content sits, as stacks of tokens from the window up. The sidebar's solid colour stands
// in for the native material, which cannot be known here.
const SURFACES = {
  paper: ["--paper"],
  surface: ["--paper", "--surface"],
  sidebar: ["--sidebar-solid"],
  "hovered row": ["--paper", "--fill-1"],
  "selected row": ["--paper", "--fill-2"],
  "selected sidebar item": ["--sidebar-solid", "--fill-2"],
  "lit field": ["--paper", "--control"],
  // A push button or a focused field in a row of a group: the lightest stack in the dark theme.
  "control in a group": ["--paper", "--surface", "--control"],
  "tile under the pointer": ["--paper", "--surface", "--tint-soft"],
  // The request bar is the one tinted surface.
  "request bar": ["--paper", "--request-bg"],
  // A monogram in a list row or a tile, and one in a selected row.
  "monogram on paper": ["--paper", "--avatar-bg"],
  "monogram on a surface": ["--paper", "--surface", "--avatar-bg"],
  "monogram in a selected row": ["--paper", "--fill-2", "--avatar-bg"],
};

/** Everywhere text sits, except inside a monogram (only its letters go there). */
const WINDOW_SURFACES = Object.keys(SURFACES).filter((name) => !name.startsWith("monogram"));

const TEXT = 4.5;
const MARK = 3;

// [token, minimum ratio, surfaces it appears on]
const PAIRINGS = [
  ["--label", TEXT, WINDOW_SURFACES],
  ["--label-2", TEXT, WINDOW_SURFACES],
  ["--danger", TEXT, ["request bar"]],
  [
    "--danger",
    TEXT,
    ["paper", "surface", "sidebar", "tile under the pointer", "control in a group"],
  ],
  ["--ok-text", TEXT, ["paper", "surface", "sidebar", "tile under the pointer"]],
  ["--tint", MARK, ["paper", "surface", "sidebar", "selected row", "selected sidebar item"]],
  ["--ok", MARK, ["paper", "surface", "sidebar", "selected row"]],
  ["--danger", MARK, ["selected row"]],
  ["--tint-fill", MARK, ["paper", "surface"]],
  [
    "--avatar-fg",
    TEXT,
    ["monogram on paper", "monogram on a surface", "monogram in a selected row"],
  ],
];

for (const [themeName, theme] of Object.entries(THEMES)) {
  const color = (token) => parseColor(resolve(theme, theme[token]));
  const surface = (name) => flatten(SURFACES[name].map(color));

  test(`${themeName}: tokens keep their contrast on every surface they are used on`, () => {
    for (const [token, minimum, surfaces] of PAIRINGS) {
      for (const name of surfaces) {
        const under = surface(name);
        const ratio = contrast(flatten([under, color(token)]), under);
        assert.ok(
          ratio >= minimum,
          `${token} on ${name}: ${ratio.toFixed(2)}:1, needs ${minimum}:1`,
        );
      }
    }
  });

  test(`${themeName}: the default button's label reads on the accent fill`, () => {
    const ratio = contrast(color("--on-tint"), color("--tint-fill"));
    assert.ok(ratio >= TEXT, `--on-tint on --tint-fill: ${ratio.toFixed(2)}:1`);
  });

  test(`${themeName}: the count badge's number reads on its fill`, () => {
    const ratio = contrast(color("--badge-fg"), color("--badge-bg"));
    assert.ok(ratio >= TEXT, `--badge-fg on --badge-bg: ${ratio.toFixed(2)}:1`);
  });

  test(`${themeName}: the success badge's glyph reads on the status green`, () => {
    const ratio = contrast(color("--on-ok"), color("--ok"));
    assert.ok(ratio >= MARK, `--on-ok on --ok: ${ratio.toFixed(2)}:1`);
  });

  test(`${themeName}: the focus ring has a line that stands out from the window`, () => {
    for (const token of ["--focus", "--focus-inset"]) {
      // Each shadow is "[inset] x y blur spread <colour>"; split on commas outside parentheses.
      const shadows = resolve(theme, theme[token]).split(/,(?![^(]*\))/);
      const best = Math.max(
        ...shadows.map((shadow) => {
          const colour = /(#[0-9a-f]{3,6}|rgb\([^)]*\))\s*$/i.exec(shadow.trim());
          assert.ok(colour, `no colour in ${shadow}`);
          const paper = surface("paper");
          return contrast(flatten([paper, parseColor(colour[1])]), paper);
        }),
      );
      assert.ok(best >= MARK, `${token}: strongest line is ${best.toFixed(2)}:1`);
    }
  });
}

test("--label-3 stays below the text threshold on purpose: decoration and disabled only", () => {
  // If this starts passing 4.5:1 the hierarchy has been flattened; if content that carries
  // information uses it, move that content to --label-2 instead of raising this token.
  for (const [themeName, theme] of Object.entries(THEMES)) {
    const paper = flatten([parseColor(resolve(theme, theme["--paper"]))]);
    const ratio = contrast(flatten([paper, parseColor(resolve(theme, theme["--label-3"]))]), paper);
    assert.ok(ratio < TEXT, `${themeName}: --label-3 is ${ratio.toFixed(2)}:1`);
  }
  const informative = [".lt-kbd", ".lt-icon-btn", ".lt-field::placeholder", ".lt-search input::placeholder"];
  for (const selector of informative) {
    const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const rule = new RegExp(`(?:^|[}\\s])${escaped}\\s*\\{([^}]*)\\}`).exec(css);
    assert.ok(rule, `no rule for ${selector}`);
    assert.doesNotMatch(rule[1], /--label-3/, `${selector} carries information`);
  }
});
