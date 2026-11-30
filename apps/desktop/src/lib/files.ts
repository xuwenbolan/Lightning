// Files and folders on their way into a transfer: picked in the system dialog, dropped on the
// window, pasted as paths or handed over by Explorer.
import { downloadDir, homeDir, desktopDir } from "@tauri-apps/api/path";
import { open } from "@tauri-apps/plugin-dialog";
import { api, currentWindowLabel, isTauri } from "./tauri/index.ts";
import { baseName } from "./paths.ts";
import { lastFolderKey, rememberPick, startFolder } from "./pick-folder.ts";

export interface PickedItem {
  path: string;
  folder: boolean;
}

function storage(): Storage | undefined {
  try {
    return window.localStorage;
  } catch {
    return undefined;
  }
}

/**
 * The system's Open dialog: several files, or one folder. Empty when cancelled. It starts
 * where this window's last pick was made if that folder still exists, else in Downloads.
 */
export async function pickPaths(folder: boolean): Promise<PickedItem[]> {
  if (!isTauri()) return [];
  const memory = storage();
  const key = lastFolderKey(currentWindowLabel());
  const defaultPath = await startFolder(memory, key, api.isFolder, [
    downloadDir,
    homeDir,
    desktopDir,
  ]);
  const selected = await open({ multiple: !folder, directory: folder, defaultPath });
  if (!selected) return [];
  const list = Array.isArray(selected) ? selected : [selected];
  rememberPick(memory, key, list);
  return list.map((path) => ({ path, folder }));
}

/**
 * What kind of thing each path is, for paths that arrive without that information (a drop, a
 * paste, Explorer). The webview cannot stat a path, so a name without an extension is taken
 * for a folder; this only decides the icon, and a path the core cannot use is reported when
 * it is sent.
 */
export function describePaths(paths: string[]): PickedItem[] {
  return paths.map((path) => ({ path, folder: !/\.[^\\/.]+$/.test(baseName(path)) }));
}

/** `incoming` appended to `items`, without paths that are already there. */
export function mergeItems(items: PickedItem[], incoming: PickedItem[]): PickedItem[] {
  const known = new Set(items.map((item) => item.path));
  const added = incoming.filter((item) => !known.has(item.path) && known.add(item.path));
  return added.length === 0 ? items : [...items, ...added];
}
