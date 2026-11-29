// Files and folders on their way into a transfer: picked in the system dialog, dropped on the
// window, pasted as paths or handed over by Explorer.
import { open } from "@tauri-apps/plugin-dialog";
import { isTauri } from "./tauri.ts";
import { baseName } from "./paths.ts";

export interface PickedItem {
  path: string;
  folder: boolean;
}

/** The system's Open dialog: several files, or one folder. Empty when cancelled. */
export async function pickPaths(folder: boolean): Promise<PickedItem[]> {
  if (!isTauri()) return [];
  const selected = await open({ multiple: !folder, directory: folder });
  if (!selected) return [];
  const list = Array.isArray(selected) ? selected : [selected];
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
