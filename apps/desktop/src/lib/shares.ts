// Which shares Activity's Sharing tab lists as being shared now, and which as ended.
import type { ShareRecord } from "./tauri/index.ts";

/** Whether a share's expiry time has passed, even if the core has not swept it yet. */
export const isExpired = (share: ShareRecord, now = Date.now()) =>
  share.policy.expires_at !== null && Date.parse(share.policy.expires_at) <= now;

/** Whether a share is still being shared: active, and not past its expiry. */
export const isSharing = (share: ShareRecord, now = Date.now()) =>
  share.status === "active" && !isExpired(share, now);

/**
 * Split the share list into what is being shared now and what has ended (stopped, expired,
 * used up, files gone). A share whose time has passed counts as ended even in the minute
 * before the core sweeps it. Both keep the order they came in (newest first).
 */
export function splitShares(
  shares: readonly ShareRecord[],
  now = Date.now(),
): { active: ShareRecord[]; ended: ShareRecord[] } {
  const active: ShareRecord[] = [];
  const ended: ShareRecord[] = [];
  for (const share of shares) (isSharing(share, now) ? active : ended).push(share);
  return { active, ended };
}

/**
 * Whether an ended share may still be serving someone: a one-time (or limited) link that gave
 * out its last download is used up the moment that download is authorised, while it may still
 * be running. Such a share can still be stopped, which cuts it off; its record can only be
 * removed after that (or once the download is over).
 */
export const canStillStop = (share: ShareRecord) => share.status === "completed";

/**
 * Whether a cloud share's copy in cloud storage could not be deleted and nothing retries it any
 * more (the storage is no longer set up, or set up with another account). Removing the record leaves
 * that copy on the cloud storage, where it has to be deleted by hand.
 */
export const remoteCopyLeft = (share: ShareRecord) =>
  share.openlist?.cleanup?.state === "abandoned";
