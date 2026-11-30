import * as common from "./common.ts";
import * as send from "./send.ts";
import * as requests from "./requests.ts";
import * as activity from "./activity.ts";
import * as clipboard from "./clipboard.ts";
import * as people from "./people.ts";
import * as settings from "./settings.ts";
import * as onboarding from "./onboarding.ts";
import * as errors from "./errors.ts";

export type SupportedLocale = "zh-CN" | "en-US";

export function resolveLocale(setting: string): SupportedLocale {
  if (setting === "zh-CN" || setting === "en-US") return setting;
  const nav = typeof navigator !== "undefined" ? navigator.language : "zh-CN";
  return nav.toLowerCase().startsWith("zh") ? "zh-CN" : "en-US";
}

/**
 * A message whose wording depends on a count, keyed by CLDR plural category. Chinese only has
 * `other`; English also needs `one` ("1 file" / "2 files").
 */
export type Plural = { other: string } & Partial<
  Record<Exclude<Intl.LDMLPluralRule, "other">, string>
>;

const pluralRules = new Map<SupportedLocale, Intl.PluralRules>();

/**
 * Fill the `{name}` placeholders of a message. Values are inserted literally: a device or file
 * name containing `$&` or `$1` stays as it is (`String.replace` with a string would expand it).
 */
export function fmt(template: string, values: Record<string, string | number>): string {
  const parts = template.split(PLACEHOLDER);
  const texts = parts.map((part, i) => {
    if (i % 2 === 0) return part;
    return Object.hasOwn(values, part) ? String(values[part]) : `{${part}}`;
  });
  return joinParts(texts, parts.map((_, i) => i % 2 === 1 && Object.hasOwn(values, parts[i]))).join("");
}

const PLACEHOLDER = /\{(\w+)\}/g;
/** Han, kana, Hangul and CJK punctuation: text that takes no space next to its own kind. */
const CJK = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\u3000-\u303f\uff00-\uffef]/u;
const isCjk = (ch: string | undefined) => ch !== undefined && CJK.test(ch);

/**
 * The texts of a filled template (`filled[i]`: a value went in at `i`), with the space next
 * to a value dropped where both sides of it are CJK: Chinese templates put a space around a
 * name for Latin ones ("屏蔽 Anna"), which reads wrong around a Chinese one ("屏蔽安娜").
 */
export function joinParts(texts: string[], filled: boolean[]): string[] {
  const out = [...texts];
  for (let i = 0; i < out.length; i++) {
    if (!filled[i] || out[i] === "") continue;
    const value = out[i];
    const before = out[i - 1];
    if (before !== undefined && !filled[i - 1] && before.endsWith(" ")) {
      if (isCjk(before.at(-2)) && isCjk(value[0])) out[i - 1] = before.slice(0, -1);
    }
    const after = out[i + 1];
    if (after !== undefined && !filled[i + 1] && after.startsWith(" ")) {
      if (isCjk(after[1]) && isCjk(value.at(-1))) out[i + 1] = after.slice(1);
    }
  }
  return out;
}

/**
 * A space between digits and Han characters, as the rest of the Chinese copy writes them:
 * `Intl` gives "3天前", the app says "3 天前".
 */
export function spaceDigits(text: string): string {
  return text.replace(/(\d)(\p{Script=Han})/gu, "$1 $2").replace(/(\p{Script=Han})(\d)/gu, "$1 $2");
}

/** The form of `forms` that `n` takes in `locale`, with `{n}` (and any other value) filled in. */
export function plural(
  locale: SupportedLocale,
  forms: Plural,
  n: number,
  values: Record<string, string | number> = {},
): string {
  let rules = pluralRules.get(locale);
  if (!rules) {
    rules = new Intl.PluralRules(locale);
    pluralRules.set(locale, rules);
  }
  return fmt(forms[rules.select(n)] ?? forms.other, { ...values, n });
}

const zhCN = {
  ...common.zh,
  ...send.zh,
  ...requests.zh,
  ...activity.zh,
  ...clipboard.zh,
  ...people.zh,
  ...settings.zh,
  ...onboarding.zh,
  ...errors.zh,
};

/** zh-CN is the source of truth for the key set; count-dependent messages are `Plural` maps. */
export type Dictionary = {
  [K in keyof typeof zhCN]: (typeof zhCN)[K] extends string ? string : Plural;
};

const enUS: Dictionary = {
  ...common.en,
  ...send.en,
  ...requests.en,
  ...activity.en,
  ...clipboard.en,
  ...people.en,
  ...settings.en,
  ...onboarding.en,
  ...errors.en,
};

export const dictionaries: Record<SupportedLocale, Dictionary> = {
  "zh-CN": zhCN,
  "en-US": enUS,
};
