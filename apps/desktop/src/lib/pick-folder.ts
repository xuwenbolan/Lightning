// Where the Open dialog starts, without the shell, so it can be tested. Without a starting
// folder the Windows dialog opens in the process's working directory, which for an installed
// app is its install folder.
import { parentDir } from "./paths.ts";

/** The part of `localStorage` used here. */
export interface FolderMemory {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

/** The storage key for the folder a window's dialog last picked from. */
export const lastFolderKey = (windowLabel: string) => `lightning.pick-folder.${windowLabel}`;

/**
 * The folder to open the dialog in: the one the user last picked from in this window if it
 * still `exists`, else the first of `fallbacks` (Downloads, home, ...) that resolves.
 * Undefined leaves it to the system. A folder that is gone must not be passed: the dialog
 * would take its name for a file name to fill in.
 */
export async function startFolder(
  memory: FolderMemory | undefined,
  key: string,
  exists: (folder: string) => Promise<boolean>,
  fallbacks: Array<() => Promise<string>>,
): Promise<string | undefined> {
  let remembered: string | null | undefined;
  try {
    remembered = memory?.getItem(key);
  } catch {
    // Storage can be unavailable; a starting folder is only a convenience.
  }
  if (remembered) {
    const usable = await exists(remembered).catch(() => false);
    if (usable) return remembered;
  }
  for (const resolve of fallbacks) {
    try {
      const dir = await resolve();
      if (dir) return dir;
    } catch {
      // Not known on this system: try the next one.
    }
  }
  return undefined;
}

/**
 * The folder to start in next time after `picked` was chosen: the folder the first item is in,
 * so a picked folder is shown again among its siblings. Undefined when nothing was picked.
 */
export function folderOfPick(picked: string[]): string | undefined {
  const first = picked[0];
  if (!first) return undefined;
  const parent = parentDir(first);
  // "/a" → "" and "C:\a" → "C:", which on Windows means "the current folder on drive C".
  if (parent === "") return first.startsWith("/") ? "/" : undefined;
  if (/^[A-Za-z]:$/.test(parent)) return `${parent}\\`;
  return parent;
}

/** Remember the folder of `picked` for the next dialog in this window. */
export function rememberPick(memory: FolderMemory | undefined, key: string, picked: string[]) {
  const folder = folderOfPick(picked);
  if (!folder) return;
  try {
    memory?.setItem(key, folder);
  } catch {
    // Full or unavailable storage: the next dialog starts in Downloads again.
  }
}
