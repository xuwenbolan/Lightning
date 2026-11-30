import { ArrowLeftRight, Cloud, Repeat, Smartphone, Wifi, type LucideIcon } from "lucide-react";
import type { Dictionary } from "@/lib/i18n";
import { routeInfo, type RouteGlyph } from "@/lib/progress";
import type { ChannelKind } from "@/lib/tauri";

const GLYPHS: Record<RouteGlyph, LucideIcon> = {
  lan: Wifi,
  direct: ArrowLeftRight,
  relay: Repeat,
  cloud: Cloud,
  phone: Smartphone,
};

/**
 * How a transfer's bytes travel (design-w2 5.4): LAN, Direct, Relay, cloud storage or the
 * phone bridge, with "· Proxy" when a relay or the storage server was reached through one.
 * Nothing for a route that is not known yet. The tooltip explains it; screen readers hear
 * "via LAN" as part of the row.
 */
export function RouteChip({
  t,
  channel,
  viaProxy,
  rttMs,
}: {
  t: Dictionary;
  channel: ChannelKind;
  viaProxy?: boolean | null;
  rttMs?: number | null;
}) {
  const info = routeInfo(t, channel, viaProxy, rttMs);
  if (!info) return null;
  const Glyph = GLYPHS[info.glyph];
  return (
    <span className="lt-route-chip" title={info.tooltip}>
      <Glyph aria-hidden strokeWidth={2} />
      <span aria-hidden>{info.label}</span>
      <span className="lt-visually-hidden">{info.spoken}</span>
    </span>
  );
}
