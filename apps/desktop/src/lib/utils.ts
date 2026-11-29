import type React from "react";
import { clsx, type ClassValue } from "clsx";
import { twMerge } from "tailwind-merge";

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

export function formatBytes(bytes: number): string {
  if (bytes === 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const idx = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const val = bytes / Math.pow(1024, idx);
  return `${val.toFixed(val >= 100 || idx === 0 ? 0 : 1)} ${units[idx]}`;
}

export const isMac = () => document.documentElement.dataset.platform === "macos";

/** The platform's primary command modifier is down (⌘ on macOS, Ctrl elsewhere). */
export const isMod = (e: KeyboardEvent | React.KeyboardEvent) => (isMac() ? e.metaKey : e.ctrlKey);

/**
 * Human-readable shortcut in the platform's own notation:
 * `shortcut("Enter")` → "⌘↩" on macOS, "Ctrl+Enter" on Windows.
 */
export function shortcut(key: string, { shift = false } = {}): string {
  if (isMac()) {
    const glyph: Record<string, string> = {
      Enter: "↩",
      Escape: "⎋",
      Backspace: "⌫",
    };
    return `${shift ? "⇧" : ""}⌘${glyph[key] ?? key.toUpperCase()}`;
  }
  return `Ctrl+${shift ? "Shift+" : ""}${key.length === 1 ? key.toUpperCase() : key}`;
}

const MAC_MODS: Record<string, string> = {
  Ctrl: "⌃",
  Control: "⌃",
  Alt: "⌥",
  Option: "⌥",
  Shift: "⇧",
  Cmd: "⌘",
  Command: "⌘",
  Super: "⌘",
  CmdOrCtrl: "⌘",
  CommandOrControl: "⌘",
};
const MAC_ORDER = ["⌃", "⌥", "⇧", "⌘"];
const WIN_MODS: Record<string, string> = {
  Control: "Ctrl",
  Option: "Alt",
  Cmd: "Win",
  Command: "Win",
  Super: "Win",
  CmdOrCtrl: "Ctrl",
  CommandOrControl: "Ctrl",
};

/** A stored global shortcut ("Cmd+Shift+V") in the platform's notation: "⇧⌘V" or "Ctrl+Shift+V". */
export function displayCombo(combo: string): string {
  const parts = combo.split("+").filter(Boolean);
  const key = parts.pop() ?? "";
  if (isMac()) {
    const mods = parts.map((p) => MAC_MODS[p] ?? p);
    mods.sort((a, b) => MAC_ORDER.indexOf(a) - MAC_ORDER.indexOf(b));
    return mods.join("") + key;
  }
  return [...parts.map((p) => WIN_MODS[p] ?? p), key].join("+");
}

/** Turn a key press into a global shortcut string, or null while only modifiers are held. */
export function comboFromEvent(e: React.KeyboardEvent): string | null {
  const mods: string[] = [];
  if (e.ctrlKey) mods.push("Ctrl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (e.metaKey) mods.push(isMac() ? "Cmd" : "Super");
  if (mods.length === 0) return null;
  if (["Control", "Shift", "Alt", "Meta", "OS"].includes(e.key)) return null;
  // Use the physical key: with ⌥ held, macOS turns "V" into "√".
  const key =
    /^Key([A-Z])$/.exec(e.code)?.[1] ??
    /^Digit(\d)$/.exec(e.code)?.[1] ??
    (/^F\d{1,2}$/.test(e.code) ? e.code : null) ??
    e.code;
  return [...mods, key].join("+");
}
