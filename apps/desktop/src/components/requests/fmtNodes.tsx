import { Fragment } from "react";
import { joinParts } from "@/lib/i18n";

/**
 * `fmt` for messages whose values are elements (a name in medium weight, a monospaced ID):
 * the template's own word order is kept, so each language places the name where it belongs.
 * `texts` gives the plain text of an element value, for the spacing `fmt` does (no space
 * between two CJK neighbours).
 */
export function fmtNodes(
  template: string,
  values: Record<string, React.ReactNode>,
  texts: Record<string, string> = {},
): React.ReactNode {
  const parts = template.split(/(\{\w+\})/g);
  const keys = parts.map((part) => {
    const key = /^\{(\w+)\}$/.exec(part)?.[1];
    return key !== undefined && key in values ? key : undefined;
  });
  const spaced = joinParts(
    parts.map((part, i) => {
      const key = keys[i];
      if (key === undefined) return part;
      const value = values[key];
      return texts[key] ?? (typeof value === "string" || typeof value === "number" ? String(value) : "");
    }),
    keys.map((key) => key !== undefined),
  );
  return keys.map((key, i) => {
    return <Fragment key={i}>{key !== undefined ? values[key] : spaced[i]}</Fragment>;
  });
}
