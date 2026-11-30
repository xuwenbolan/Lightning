// The decisions behind the request bar, the sending strip and the send tiles, without React,
// so they can be tested: which request is on screen, which sends are still worth showing,
// which transfer row belongs to which send, and what a tile says.
import type {
  Contact,
  ContactPresence,
  DevicePresence,
  IncomingOffer,
  OutgoingOffer,
  TransferProgressEvent,
  TrustedDevice,
} from "../lib/tauri/index.ts";

/** Somebody files can be sent to: one of the user's devices, or a person. */
export type SendTarget =
  | { kind: "device"; device: TrustedDevice }
  | { kind: "person"; contact: Contact };

export const targetId = (target: SendTarget) =>
  target.kind === "device" ? target.device.id : target.contact.id;
export const targetName = (target: SendTarget) =>
  target.kind === "device" ? target.device.name : target.contact.name;
/** `data-drop-target` of a target: files dropped on an element carrying it go there. */
export const targetDropKey = (target: SendTarget) => `${target.kind}:${targetId(target)}`;

const time = (iso: string | null | undefined) => (iso ? Date.parse(iso) || 0 : 0);
const newestFirst = <T extends { created_at: string }>(a: T, b: T) =>
  time(b.created_at) - time(a.created_at);

// ---------------------------------------------------------------- incoming requests

/** Requests waiting for the user, newest first. One past its time is no longer one. */
export function pendingRequests(incoming: readonly IncomingOffer[], now = Date.now()) {
  return incoming
    .filter((offer) => offer.state === "pending" && time(offer.expires_at) > now)
    .sort(newestFirst);
}

/** Requests the user put aside that can still be accepted, newest first. */
export function ignoredRequests(incoming: readonly IncomingOffer[], now = Date.now()) {
  return incoming
    .filter((offer) => offer.state === "ignored" && time(offer.expires_at) > now)
    .sort(newestFirst);
}

/** What the request bar shows for the request in its slot. */
export type SlotPhase = "pending" | "receiving" | "completed" | "failed" | "cancelled" | "expired";

/** How long an ended request stays in the bar before the next one takes the slot. */
export const LINGER_MS: Partial<Record<SlotPhase, number>> = {
  completed: 4000,
  cancelled: 3000,
  expired: 3000,
};

export interface Slot {
  offer: IncomingOffer;
  phase: SlotPhase;
  /** Its place among the pending requests (0 = newest); -1 once it is no longer pending. */
  index: number;
  /** Pending requests in all. */
  count: number;
}

/**
 * The request in the bar's slot. `focusId` is the one the user is dealing with (paged to,
 * accepted, opened from a notification); it keeps the slot while it is received, and for a
 * moment after it ended, until it is in `done`. Without one, the newest pending request.
 * A request arriving meanwhile never takes the slot: it only adds to the count.
 */
export function resolveSlot(
  incoming: readonly IncomingOffer[],
  focusId: string | null,
  done: ReadonlySet<string>,
  now = Date.now(),
): Slot | null {
  const pending = pendingRequests(incoming, now);
  const count = pending.length;
  const focus = focusId && !done.has(focusId) ? incoming.find((o) => o.id === focusId) : undefined;
  if (focus) {
    const phase = phaseOf(focus, now);
    if (phase === "pending") return { offer: focus, phase, index: pending.indexOf(focus), count };
    if (phase) return { offer: focus, phase, index: -1, count };
  }
  const first = pending[0];
  return first ? { offer: first, phase: "pending", index: 0, count } : null;
}

function phaseOf(offer: IncomingOffer, now: number): SlotPhase | null {
  switch (offer.state) {
    case "pending":
      return time(offer.expires_at) > now ? "pending" : "expired";
    case "accepted":
      return "receiving";
    case "completed":
      return "completed";
    case "failed":
      return "failed";
    case "cancelled":
      return "cancelled";
    case "expired":
      return "expired";
    // Ignored: the bar moves on to the next request.
    case "ignored":
      return null;
  }
}

/**
 * Where ⇧⌘R or a clicked notification puts keyboard focus in the bar: on the request it asked
 * for (`requestedId`; none: whichever is in the slot), on Accept, or on Details when the name
 * is borrowed. Nothing when the request asked for is no longer the one in the slot (dealt
 * with, withdrawn, expired): another request's Accept must never end up under the user's ↩.
 */
export function focusTarget(
  slot: Slot | null,
  requestedId: string | null,
): "accept" | "details" | null {
  if (!slot || slot.phase !== "pending") return null;
  if (requestedId && slot.offer.id !== requestedId) return null;
  return slot.offer.name_conflict ? "details" : "accept";
}

/** The pending request `delta` places from `id` (wrapping), for the pager. */
export function pagedRequest(
  pending: readonly IncomingOffer[],
  id: string | null,
  delta: number,
): string | null {
  if (pending.length === 0) return null;
  const at = Math.max(
    0,
    pending.findIndex((o) => o.id === id),
  );
  return pending[(at + delta + pending.length) % pending.length].id;
}

/**
 * Whether the sender would normally be taken without asking and the request is here only
 * because it is larger than the limit: the bar says so.
 */
export function overAutoLimit(
  offer: IncomingOffer,
  autoAccepts: boolean,
  limitBytes: number,
): boolean {
  return autoAccepts && offer.summary.total_bytes > limitBytes;
}

/** "Always accept" set from the details sheet, applied before the request is accepted. */
export type AlwaysAccept =
  | { kind: "person"; contactId: string }
  | { kind: "device"; deviceId: string; syncClipboard: boolean };

/**
 * What was chosen in the details sheet, and for which request. The sheet stays mounted from
 * one request to the next, so a choice only counts on the request it was made on.
 */
export interface SheetChoice {
  offerId: string;
  always?: boolean;
  blockArmed?: boolean;
}

/** The sheet's controls for `offerId`: its own choice, or the defaults. */
export function sheetChoice(
  choice: SheetChoice | null,
  offerId: string,
  already: boolean,
): { always: boolean; blockArmed: boolean } {
  const mine = choice?.offerId === offerId ? choice : null;
  return { always: already || (mine?.always ?? already), blockArmed: mine?.blockArmed ?? false };
}

/**
 * The "always accept" to apply on Accept: only when it was ticked on this request, the
 * sender is not already taken without asking, and is the request's own sender (a device or
 * contact record that belongs to someone else is never changed).
 */
export function alwaysAcceptFor(
  offer: IncomingOffer,
  device: TrustedDevice | undefined,
  contact: Contact | undefined,
  checked: boolean,
): AlwaysAccept | undefined {
  if (!checked || offer.not_in_people) return undefined;
  if (offer.peer_kind === "device") {
    if (!device || device.id !== offer.peer_id || device.auto_accept_files) return undefined;
    return { kind: "device", deviceId: device.id, syncClipboard: device.sync_clipboard };
  }
  if (!contact || contact.id !== offer.peer_id || contact.auto_accept) return undefined;
  return { kind: "person", contactId: contact.id };
}

// ---------------------------------------------------------------- outgoing sends

const FINAL: ReadonlySet<OutgoingOffer["state"]> = new Set([
  "delivered",
  "refused",
  "cancelled",
  "expired",
]);
export const isLiveSend = (offer: OutgoingOffer) => !FINAL.has(offer.state);

/** How long an ended send stays in the strip. */
export const STRIP_KEEP_MS = 10 * 60_000;

/**
 * The sends the strip lists: every one still under way, and those that ended (delivered,
 * refused, expired) in the last ten minutes. Cancelled ones never; `dismissed` ones neither.
 */
export function stripSends(
  outgoing: readonly OutgoingOffer[],
  dismissed: ReadonlySet<string>,
  now = Date.now(),
): OutgoingOffer[] {
  return outgoing
    .filter(
      (offer) =>
        !dismissed.has(offer.id) &&
        offer.state !== "cancelled" &&
        (isLiveSend(offer) || now - time(offer.updated_at) < STRIP_KEEP_MS),
    )
    .sort(newestFirst);
}

const ENDED_TRANSFER = new Set(["completed", "failed", "cancelled"]);

/**
 * The transfer row of a send (`direction: "send"`) or of an accepted request (`"receive"`).
 * The core names the offer on the row; rows from before that are matched by the peer and
 * the time instead (design-w2 3.1).
 */
export function transferForOffer(
  transfers: readonly TransferProgressEvent[],
  offer: { id: string; peer_id: string; created_at: string },
  direction: "send" | "receive",
): TransferProgressEvent | undefined {
  const named = transfers.find((t) => t.offer_id === offer.id);
  if (named) return named;
  const since = time(offer.created_at);
  return transfers
    .filter(
      (t) =>
        !t.offer_id &&
        t.direction === direction &&
        t.peer?.id === offer.peer_id &&
        t.phase !== "preparing" &&
        time(t.updated_at) >= since,
    )
    .sort((a, b) => time(b.updated_at) - time(a.updated_at))[0];
}

/** Every send still being prepared, for the strip rows that have no offer yet. */
export function preparingSends(transfers: readonly TransferProgressEvent[]) {
  return transfers.filter(
    (t) =>
      t.direction === "send" && t.phase === "preparing" && !!t.peer && !ENDED_TRANSFER.has(t.state),
  );
}

/** Done as a fraction, once bytes are counted; undefined before (no percentage then). */
export function fraction(transfer: TransferProgressEvent | undefined): number | undefined {
  if (!transfer || transfer.total_bytes <= 0 || transfer.bytes_done <= 0) return undefined;
  return Math.min(1, transfer.bytes_done / transfer.total_bytes);
}

export const percentOf = (value: number) => Math.floor(value * 100);

// ---------------------------------------------------------------- who to offer as targets

/** The People shown as tiles: accepted ones, plus suggestions while there are few of those. */
export function personTargets(
  contacts: readonly Contact[],
  presence: Readonly<Record<string, ContactPresence>>,
): Contact[] {
  const accepted = contacts.filter((c) => c.state === "accepted");
  const shown =
    accepted.length < 4 ? [...accepted, ...contacts.filter((c) => c.state === "suggested")] : accepted;
  return shown.sort(
    (a, b) =>
      Number(b.state === "accepted") - Number(a.state === "accepted") ||
      time(b.last_transfer_at) - time(a.last_transfer_at) ||
      Number(!!presence[b.id]?.online) - Number(!!presence[a.id]?.online) ||
      a.name.localeCompare(b.name),
  );
}

/** Tiles in the People row before the last one turns into "More…". */
export const PEOPLE_ROW = 7;

/** The tiles of a row of `max`: all of them, or `max - 1` and the number behind "More…". */
export function rowWithMore<T>(items: readonly T[], max: number): { shown: T[]; more: number } {
  if (items.length <= max) return { shown: [...items], more: 0 };
  return { shown: items.slice(0, max - 1), more: items.length - (max - 1) };
}

/** A device that answered it no longer has this one as its own: nothing can go to it. */
export const removedBack = (presence: DevicePresence | undefined) => !!presence?.not_trusted_back;

/**
 * Every target, the most recent first across both circles (a person's last transfer, the
 * last send to a device), then the online ones, then by name. Blocked people and devices
 * that removed this one are left out.
 */
export function recentTargets(
  devices: readonly TrustedDevice[],
  contacts: readonly Contact[],
  outgoing: readonly OutgoingOffer[],
  devicePresence: Readonly<Record<string, DevicePresence>>,
  contactPresence: Readonly<Record<string, ContactPresence>>,
): SendTarget[] {
  const lastSend = new Map<string, number>();
  for (const offer of outgoing) {
    lastSend.set(offer.peer_id, Math.max(lastSend.get(offer.peer_id) ?? 0, time(offer.created_at)));
  }
  const scored = [
    ...devices
      .filter((device) => !removedBack(devicePresence[device.id]))
      .map((device) => ({
        target: { kind: "device", device } as SendTarget,
        recent: lastSend.get(device.id) ?? 0,
        online: !!devicePresence[device.id]?.online,
        name: device.name,
      })),
    ...contacts
      .filter((contact) => contact.state !== "blocked")
      .map((contact) => ({
        target: { kind: "person", contact } as SendTarget,
        recent: Math.max(time(contact.last_transfer_at), lastSend.get(contact.id) ?? 0),
        online: !!contactPresence[contact.id]?.online,
        name: contact.name,
      })),
  ];
  return scored
    .sort(
      (a, b) =>
        b.recent - a.recent || Number(b.online) - Number(a.online) || a.name.localeCompare(b.name),
    )
    .map((entry) => entry.target);
}

/** Targets whose name contains `query` (case-insensitive, ignoring spaces at the ends). */
export function filterTargets(targets: readonly SendTarget[], query: string): SendTarget[] {
  const q = query.trim().toLocaleLowerCase();
  if (!q) return [...targets];
  return targets.filter((target) => targetName(target).toLocaleLowerCase().includes(q));
}
