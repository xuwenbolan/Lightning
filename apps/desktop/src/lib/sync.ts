// Keeping the lists in step with the core without refetching them. A core event carries the
// record that changed, so it is merged into the list the window already has; a list is fetched
// whole only at startup, after a resync, and after an action of this window whose result no
// event reports.
import type { ClipboardItem, ShareRecord, TransferProgressEvent } from "./tauri/index.ts";

/**
 * One list that is both fetched and changed by events. A fetch takes time, and events keep
 * arriving meanwhile: applied only to the old list they would be lost when the fetched copy
 * replaces it, so they are replayed on top of it. Changes must therefore be safe to apply
 * twice. Of overlapping fetches only the one started last is used.
 *
 * The feed holds the current value itself and publishes every new one, so code that reacts to
 * an event reads the list as it is now, not as the last render saw it.
 */
export class Feed<T> {
  value: T;
  private readonly load: () => Promise<T>;
  private readonly publish: (value: T) => void;
  private generation = 0;
  private inFlight = 0;
  private replay: ((list: T) => T)[] = [];

  // Plain fields rather than parameter properties: the tests load this file with Node's
  // type stripping, which only erases types.
  constructor(initial: T, load: () => Promise<T>, publish: (value: T) => void) {
    this.value = initial;
    this.load = load;
    this.publish = publish;
  }

  private set(value: T): void {
    this.value = value;
    this.publish(value);
  }

  async refresh(): Promise<void> {
    const generation = ++this.generation;
    this.inFlight++;
    try {
      const fresh = await this.load();
      if (generation !== this.generation) return;
      this.set(this.replay.reduce<T>((list, change) => change(list), fresh));
    } finally {
      if (--this.inFlight === 0) this.replay = [];
    }
  }

  apply(change: (list: T) => T): void {
    if (this.inFlight > 0) this.replay.push(change);
    this.set(change(this.value));
  }
}

/**
 * A transfer row changed. It keeps its place in the list, so rows do not jump while two
 * transfers report progress in turn; a new transfer goes on top. A report older than the row
 * (an event that was overtaken by a fetch) is ignored.
 *
 * A send whose preparation worked ends with `completed` in phase `preparing`: the share is
 * what the user looks at from then on, and the core has removed the row; so does this.
 */
export function upsertTransfer(
  list: TransferProgressEvent[],
  transfer: TransferProgressEvent,
): TransferProgressEvent[] {
  if (transfer.state === "completed" && transfer.phase === "preparing") {
    return list.filter((row) => row.task_id !== transfer.task_id);
  }
  const index = list.findIndex((row) => row.task_id === transfer.task_id);
  if (index < 0) return [transfer, ...list];
  if (Date.parse(list[index].updated_at) > Date.parse(transfer.updated_at)) return list;
  return list.map((row, i) => (i === index ? transfer : row));
}

/** The transfer states that are over (`TransferState::is_terminal`). */
const ENDED: readonly TransferProgressEvent["state"][] = ["completed", "failed", "cancelled"];

/**
 * Activity after the core removed the records `taskIds` (`delete_transfer`, or the ids
 * `clear_finished_transfers` answers). Only those go: a transfer that ended after the core
 * cleared stays listed, and a running one is never taken off.
 */
export function withoutEndedTransfers(
  list: TransferProgressEvent[],
  taskIds: readonly string[],
): TransferProgressEvent[] {
  const removed = new Set(taskIds);
  return list.filter((row) => !ENDED.includes(row.state) || !removed.has(row.task_id));
}

/** The channel a transfer ended up on (`channel_advice`), written onto its row. */
export function patchTransferChannel(
  list: TransferProgressEvent[],
  taskId: string,
  channel: TransferProgressEvent["channel"],
  rttMs: number | null,
): TransferProgressEvent[] {
  return list.map((row) => (row.task_id === taskId ? { ...row, channel, rtt_ms: rttMs } : row));
}

/** The core removed these ended shares' records. */
export function withoutShares(list: ShareRecord[], ids: readonly string[]): ShareRecord[] {
  const removed = new Set(ids);
  return list.filter((row) => !removed.has(row.id));
}

/** A share changed or was created; new shares go on top, like `list_shares` (newest first). */
export function upsertShare(list: ShareRecord[], share: ShareRecord): ShareRecord[] {
  const index = list.findIndex((row) => row.id === share.id);
  if (index < 0) return [share, ...list];
  return list.map((row, i) => (i === index ? share : row));
}

const byPinnedThenNewest = (a: ClipboardItem, b: ClipboardItem) =>
  Number(b.pinned) - Number(a.pinned) || Date.parse(b.created_at) - Date.parse(a.created_at);

/**
 * A clipboard entry arrived. Mirrors `StateDb::insert_clipboard`: the same content copied again
 * replaces its earlier unpinned entry, the list is pinned first and then newest first, and
 * unpinned entries beyond `maxUnpinned` fall off the end.
 */
export function upsertClipboard(
  list: ClipboardItem[],
  item: ClipboardItem,
  maxUnpinned: number,
): ClipboardItem[] {
  const kept = list.filter(
    (row) => row.id !== item.id && (row.pinned || row.content_hash !== item.content_hash),
  );
  const sorted = [...kept, item].sort(byPinnedThenNewest);
  let unpinned = 0;
  return sorted.filter((row) => row.pinned || ++unpinned <= maxUnpinned);
}

/** An entry was pinned or unpinned by this window. */
export function setClipboardPinned(
  list: ClipboardItem[],
  id: string,
  pinned: boolean,
): ClipboardItem[] {
  return list.map((row) => (row.id === id ? { ...row, pinned } : row)).sort(byPinnedThenNewest);
}

/**
 * Whether a presence report and the device list disagree, i.e. the list is out of date: a
 * device was added or removed (possibly in another window), or one went on- or offline, which
 * also moves its "last seen" time.
 */
export function devicesOutdated(
  deviceIds: string[],
  previous: Record<string, { online: boolean }>,
  report: { device_id: string; online: boolean }[],
): boolean {
  if (report.length !== deviceIds.length) return true;
  const known = new Set(deviceIds);
  return report.some((entry) => {
    if (!known.has(entry.device_id)) return true;
    const before = previous[entry.device_id];
    // The first report after launch has nothing to compare with; the list is fresh then.
    return before !== undefined && before.online !== entry.online;
  });
}

/**
 * The finished receive that saved `files` (what `receive_ticket` resolved with), so its file
 * can be revealed or opened by transfer id: Rust only acts on paths it recorded itself. The
 * record names the file, or the top-level folder the files were saved under.
 */
export function receivedTransferId(
  transfers: readonly TransferProgressEvent[],
  files: readonly string[],
): string | null {
  if (files.length === 0) return null;
  const inside = (path: string, folder: string) =>
    path === folder || path.startsWith(`${folder}/`) || path.startsWith(`${folder}\\`);
  let best: TransferProgressEvent | null = null;
  for (const tr of transfers) {
    const local = tr.local_path;
    if (tr.direction !== "receive" || tr.state !== "completed" || !local) continue;
    if (!files.some((file) => inside(file, local))) continue;
    // The same file received twice: the latest record is the one that wrote it.
    if (best === null || Date.parse(tr.updated_at) > Date.parse(best.updated_at)) best = tr;
  }
  return best?.task_id ?? null;
}
