import { useRef } from "react";
import type { Dictionary } from "@/lib/i18n";
import {
  ETA_AFTER_MS,
  formatEta,
  SPEED_AFTER_MS,
  throttleText,
  TransferClock,
  type Throttled,
} from "@/lib/progress";
import type { TransferProgressEvent } from "@/lib/tauri";
import { formatBytes } from "@/lib/utils";

/** Since when each transfer shown in a request or send row has been moving without a break. */
const clock = new TransferClock();

/**
 * Speed and time left of a request being received or a send being fetched, as Activity shows
 * them (design-w2 5.2): the speed once the bytes have moved for 2 s, the time left after 3 s,
 * re-worded at most once a second. Both null while nothing is moving.
 */
export function useRate(
  t: Dictionary,
  transfer: TransferProgressEvent | undefined,
): { speed: string | null; eta: string | null } {
  const eta = useRef<Throttled | null>(null);
  if (!transfer) {
    eta.current = null;
    return { speed: null, eta: null };
  }
  const now = Date.now();
  const moving = clock.observe(transfer, now);
  const settled = moving !== null && transfer.speed_bps > 0 && moving >= SPEED_AFTER_MS;
  eta.current = throttleText(
    eta.current,
    settled && moving >= ETA_AFTER_MS
      ? formatEta(t, transfer.total_bytes - transfer.bytes_done, transfer.speed_bps)
      : null,
    now,
  );
  return {
    speed: settled ? `${formatBytes(transfer.speed_bps)}/s` : null,
    eta: eta.current?.text ?? null,
  };
}
