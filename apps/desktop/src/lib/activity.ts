// What the Activity page lists, in which group, and what can be tried again. Pure, so the
// rules of design-w2 5.1 and 5.3 are tested without a window.
import { errorAction, isNeutralFailure, toErrorCode, type ErrorAction } from "./errors.ts";
import type { IncomingOffer, OutgoingOffer, TransferProgressEvent } from "./tauri/index.ts";

/** States of a transfer that is not over (`TransferState::is_terminal` is false). */
export const RUNNING_STATES: readonly TransferProgressEvent["state"][] = [
  "queued",
  "connecting",
  "transferring",
  "paused",
];

/** Recent rows shown at first, and how many more each "Show Older" adds. */
export const RECENT_PAGE = 100;

/** Sends that are still under way (not `OutgoingState::is_final`). */
const OPEN_SEND: readonly OutgoingOffer["state"][] = ["queued", "waiting", "accepted", "failed"];

export interface ActivityGroups {
  /** Pending requests, newest first. */
  requests: IncomingOffer[];
  /**
   * Requests that failed and have no transfer row to say so (and to try again from): still
   * listed with the requests, so they can be accepted again.
   */
  failedRequests: IncomingOffer[];
  /** Ignored requests (a collapsed disclosure at the end of the requests). */
  ignored: IncomingOffer[];
  sends: OutgoingOffer[];
  /** Running transfers, in the order they started (rows must not swap while they report). */
  running: TransferProgressEvent[];
  /** Ended transfers, most recently ended first. */
  finished: TransferProgressEvent[];
}

const newest = <T extends { created_at: string }>(a: T, b: T) =>
  Date.parse(b.created_at) - Date.parse(a.created_at);

export function groupActivity(
  transfers: readonly TransferProgressEvent[],
  incoming: readonly IncomingOffer[],
  outgoing: readonly OutgoingOffer[],
): ActivityGroups {
  const running = transfers.filter((tr) => RUNNING_STATES.includes(tr.state));
  const finished = transfers
    .filter((tr) => !RUNNING_STATES.includes(tr.state))
    .sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at));
  const withRow = new Set(transfers.map((tr) => tr.offer_id).filter(Boolean));
  return {
    requests: incoming.filter((o) => o.state === "pending").sort(newest),
    failedRequests: incoming.filter((o) => o.state === "failed" && !withRow.has(o.id)).sort(newest),
    ignored: incoming.filter((o) => o.state === "ignored").sort(newest),
    sends: outgoing.filter((o) => OPEN_SEND.includes(o.state)),
    running,
    finished,
  };
}

/** The count on the Transfers tab: what is running plus what waits for an answer. */
export function transfersTabCount(groups: ActivityGroups): number {
  return groups.running.length + groups.requests.length;
}

/** How a failed transfer can be tried again, if it can (design-w2 5.3: only where it works). */
export type Retry =
  | { kind: "accept_offer"; offerId: string }
  | { kind: "link"; link: string };

/**
 * The retry of a failed (or interrupted) transfer: a request that can be accepted again, or
 * a link received in this session. Nothing else is retried: Lightning does not keep links
 * across a restart, and a send is sent again from the sending row instead.
 */
export function retryFor(
  tr: Pick<TransferProgressEvent, "task_id" | "direction" | "state" | "error_code" | "offer_id">,
  incoming: readonly IncomingOffer[],
  links: ReadonlyMap<string, string>,
): Retry | null {
  if (tr.direction !== "receive" || tr.state !== "failed") return null;
  if (errorAction(toErrorCode(tr.error_code))?.kind !== "retry") return null;
  if (tr.offer_id) {
    const offer = incoming.find((o) => o.id === tr.offer_id);
    return offer && offer.state === "failed" ? { kind: "accept_offer", offerId: offer.id } : null;
  }
  const link = links.get(tr.task_id);
  return link ? { kind: "link", link } : null;
}

/** How a finished row reads at a glance. */
export type Outcome = "ok" | "neutral" | "failed";

export function outcomeOf(tr: Pick<TransferProgressEvent, "state" | "error_code">): Outcome {
  if (tr.state === "completed") return "ok";
  if (tr.state === "cancelled") return "neutral";
  return isNeutralFailure(toErrorCode(tr.error_code)) ? "neutral" : "failed";
}

/** The action for a failed row other than retry, if the failure has one that fits this row. */
export function rowAction(
  tr: Pick<TransferProgressEvent, "direction" | "state" | "error_code" | "offer_id">,
): ErrorAction | null {
  if (tr.state !== "failed") return null;
  const action = errorAction(toErrorCode(tr.error_code));
  if (!action || action.kind === "retry") return null;
  // Choosing another folder helps a receive only; a link instead fits a send to someone.
  if (action.kind === "change_folder" && tr.direction !== "receive") return null;
  if (action.kind === "copy_link_instead" && !(tr.direction === "send" && tr.offer_id)) return null;
  if (action.kind === "show_request" && !tr.offer_id) return null;
  return action;
}

/**
 * Link receives started in this window, matched with their transfer rows. The core shows the
 * row as soon as the receive starts (`ActiveTransfer::begin`), before `receive_ticket`
 * answers, so the first new receive row that is not a phone's is the oldest waiting link's.
 * The receive of an accepted request (or one taken without asking) opens its row the same
 * way and names its offer only from its second event on: such a row gives its link up again,
 * to the row that opened while it held the link, if one did (else no retry is offered rather
 * than a wrong one). The sure way would be the core naming the task of a link receive.
 */
export class LinkClaims {
  private waiting: { job: number; link: string; at: number }[] = [];
  private seen = new Set<string>();
  private claimed = new Map<string, string>();
  /** When each claimed link was asked for, to hand it on if the claim was wrong. */
  private askedAt = new Map<string, number>();
  /** Rows that opened like a link receive while no link was waiting for one. */
  private unclaimed: { taskId: string; at: number }[] = [];
  /** Waiting longer than this, the receive ended before it showed a row. */
  static readonly MAX_WAIT_MS = 30_000;

  /** A receive of `link` was just asked for. */
  expect(job: number, link: string, now: number): void {
    this.waiting.push({ job, link, at: now });
  }

  /** The receive `job` answered; it no longer waits for a row. */
  settle(job: number): void {
    this.waiting = this.waiting.filter((w) => w.job !== job);
  }

  /** The link of each transfer row that is a link receive of this window, by task id. */
  links(): ReadonlyMap<string, string> {
    return this.claimed;
  }

  /** A transfer event. True when `links()` changed. */
  observe(
    tr: Pick<
      TransferProgressEvent,
      "task_id" | "direction" | "offer_id" | "channel" | "state" | "bytes_done"
    >,
    now: number,
  ): boolean {
    if (tr.offer_id) this.unclaimed = this.unclaimed.filter((u) => u.taskId !== tr.task_id);
    if (this.claimed.has(tr.task_id)) {
      if (!tr.offer_id) return false;
      // Not the link's row: the link goes to the row that opened meanwhile, if any.
      const link = this.claimed.get(tr.task_id)!;
      const asked = this.askedAt.get(tr.task_id) ?? now;
      this.claimed = new Map(this.claimed);
      this.claimed.delete(tr.task_id);
      this.askedAt.delete(tr.task_id);
      const instead = this.unclaimed.findIndex(
        (u) => u.at >= asked && u.at - asked <= LinkClaims.MAX_WAIT_MS,
      );
      if (instead >= 0) {
        const [row] = this.unclaimed.splice(instead, 1);
        this.claimed.set(row.taskId, link);
        this.askedAt.set(row.taskId, asked);
      }
      return true;
    }
    const first = !this.seen.has(tr.task_id);
    this.seen.add(tr.task_id);
    this.waiting = this.waiting.filter((w) => now - w.at <= LinkClaims.MAX_WAIT_MS);
    this.unclaimed = this.unclaimed.filter((u) => now - u.at <= LinkClaims.MAX_WAIT_MS);
    if (!first || tr.direction !== "receive" || tr.offer_id || tr.channel === "lan_bridge") {
      return false;
    }
    // The first event of a receive is the row being opened, before any byte arrived.
    if (!RUNNING_STATES.includes(tr.state) || tr.bytes_done > 0) return false;
    const next = this.waiting.shift();
    if (!next) {
      this.unclaimed.push({ taskId: tr.task_id, at: now });
      return false;
    }
    this.claimed = new Map(this.claimed).set(tr.task_id, next.link);
    this.askedAt.set(tr.task_id, next.at);
    return true;
  }
}
