// Which startup notices show, in which order. Pure, for the tests.
import type { AppConfig, StartupNotice } from "./tauri/index.ts";

/** `localStorage` key: the "add your name" notice was answered (added, or Not Now). */
export const NAME_NOTICE_KEY = "lt.notice.name";

/** Notices that say something was lost come first, and in the danger style. */
export const isDangerNotice = (notice: StartupNotice) =>
  notice.kind === "state_db_recovered" || notice.kind === "identity_reset";

/** Danger first, the others in the order they arrived. */
export function orderNotices(notices: StartupNotice[]): StartupNotice[] {
  return [...notices.filter(isDangerNotice), ...notices.filter((n) => !isDangerNotice(n))];
}

/**
 * The "add your name" notice: after onboarding, while people would not see a name (none set,
 * or Show My Name off), until it has been answered once on this install.
 */
export function wantsNameNotice(config: AppConfig, answered: boolean): boolean {
  if (answered || !config.onboarding_completed) return false;
  const named = (config.display_name ?? "").trim() !== "";
  return !named || !config.privacy.share_identity;
}

/** Whether the name notice was answered; a webview without storage counts as answered. */
export function nameNoticeAnswered(storage: Pick<Storage, "getItem"> | undefined): boolean {
  if (!storage) return true;
  try {
    return storage.getItem(NAME_NOTICE_KEY) !== null;
  } catch {
    return true;
  }
}

export function answerNameNotice(storage: Pick<Storage, "setItem"> | undefined): void {
  try {
    storage?.setItem(NAME_NOTICE_KEY, "1");
  } catch {
    // Private mode or no storage: the notice may come back next time; nothing breaks.
  }
}
