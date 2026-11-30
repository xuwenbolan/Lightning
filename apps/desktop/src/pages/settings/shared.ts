import type { Dictionary } from "@/lib/i18n";
import type { SettingsProblems } from "@/lib/settings";
import type { AppConfig, ConfigApplied, HotkeyConfig } from "@/lib/tauri";
import type { UrlProblem } from "@/lib/validate";

/** The actions on the Settings page that report a result, each next to its own control. */
export type FeedbackKey = "save" | "winMenu" | "diagnostics";

export type ShortcutName = keyof HotkeyConfig;

/** What every category of the Settings page gets from the page (see `SettingsPage`). */
export interface SectionContext {
  t: Dictionary;
  draft: AppConfig;
  problems: SettingsProblems;
  /** Apply a change right away (switches, pop-ups). */
  apply: (patch: (c: AppConfig) => AppConfig) => Promise<ConfigApplied | null>;
  /** Edit a text field locally; `textProps` saves it. */
  edit: (patch: (c: AppConfig) => AppConfig) => void;
  textProps: {
    onBlur: () => void;
    onKeyDown: (e: React.KeyboardEvent<HTMLInputElement>) => void;
  };
  /** A row's description: the problem with its field if there is one, else the usual text. */
  describe: (problem: string | null, usual?: React.ReactNode) => React.ReactNode;
  urlMessage: (problem: UrlProblem | null, schemeHint: string) => string | null;
  /** The result of an action, next to its control. */
  result: (key: FeedbackKey) => React.ReactNode;
  /** The refusal of the last save, when it names this field (a dotted key); else null. */
  fieldError: (key: string) => React.ReactNode | null;
}
