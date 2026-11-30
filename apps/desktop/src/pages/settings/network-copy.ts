// What Settings > Network says about the network status and a connection test. Pure: the
// component renders these lines, the tests check them.
import { problemText, toErrorCode } from "../../lib/errors.ts";
import { fmt, type Dictionary } from "../../lib/i18n/index.ts";
import type {
  NetworkStatus,
  NetworkTestRow,
  ProxyMode,
  RouteKind,
} from "../../lib/tauri/index.ts";

export type Tone = "ok" | "off" | "danger";
export interface StatusLine {
  tone: Tone;
  text: string;
}

export const PROXY_MODES: ProxyMode[] = ["auto", "system", "manual", "off"];

export function modeLabel(t: Dictionary, mode: ProxyMode): string {
  return {
    auto: t.proxyModeAuto,
    system: t.proxyModeSystem,
    manual: t.proxyModeManual,
    off: t.proxyModeOff,
  }[mode];
}

export function modeDescription(t: Dictionary, mode: ProxyMode): string {
  return {
    auto: t.proxyModeAutoDesc,
    system: t.proxyModeSystemDesc,
    manual: t.proxyModeManualDesc,
    off: t.proxyModeOffDesc,
  }[mode];
}

function sourceLabel(t: Dictionary, source: NetworkStatus["proxy"]["source"]): string {
  switch (source) {
    case "macos":
      return t.netSourceMac;
    case "windows":
      return t.netSourceWindows;
    case "env":
      return t.netSourceEnv;
    default:
      return t.netSourceDesktop;
  }
}

/**
 * The status lines under the Proxy pop-up: how requests leave now (one line), then what else
 * the user should know (a proxy app in TUN mode, a PAC this system cannot use, a restart).
 * Every line has a word for its state; the dot only repeats it.
 */
export function statusLines(t: Dictionary, status: NetworkStatus): StatusLine[] {
  const { proxy, tun } = status;
  const lines: StatusLine[] = [];
  const addr = proxy.display ?? "";
  if (proxy.error_code === "proxy_unreachable" || proxy.error_code === "proxy_refused") {
    lines.push({
      tone: "danger",
      text: fmt(proxy.error_code === "proxy_refused" ? t.netProxyRefused : t.netProxyError, {
        addr,
      }),
    });
  } else {
    switch (proxy.effective) {
      case "direct":
        lines.push({ tone: "ok", text: t.netDirect });
        break;
      case "system":
        lines.push({
          tone: "ok",
          text: addr
            ? fmt(t.netSystem, { addr, source: sourceLabel(t, proxy.source) })
            : fmt(t.netSystemNoAddr, { source: sourceLabel(t, proxy.source) }),
        });
        break;
      case "pac":
        lines.push({ tone: "ok", text: t.netPac });
        break;
      case "manual":
        lines.push({ tone: "ok", text: fmt(t.netManual, { addr }) });
        break;
    }
  }
  if (proxy.pac_detected && proxy.effective !== "pac" && proxy.mode !== "off" && proxy.mode !== "manual") {
    lines.push({ tone: "off", text: t.netPacUnsupported });
  }
  if (tun.detected) {
    lines.push({
      tone: "off",
      text: tun.interface ? fmt(t.netTun, { iface: tun.interface }) : t.netTunNoIface,
    });
  }
  if (status.restart_required) lines.push({ tone: "off", text: t.netRestartRequired });
  return lines;
}

/** The proxy app captures LAN traffic: devices nearby may not be found. */
export const tunCapturesLan = (status: NetworkStatus) =>
  status.tun.detected && status.tun.lan_bypassed === false;

/**
 * Lines that keep Lightning out of a proxy app's tunnel, one per app family. Proxy apps match
 * the process name, which has `.exe` on Windows.
 */
export function directRules(platform: string): { app: string; line: string }[] {
  const name = platform === "windows" ? "Lightning.exe" : "Lightning";
  return [
    { app: "mihomo / Clash", line: `PROCESS-NAME,${name},DIRECT` },
    { app: "sing-box", line: `{ "process_name": ["${name}"], "outbound": "direct" }` },
    { app: "Surge", line: `PROCESS-NAME,${name},DIRECT` },
  ];
}

export function routeLabel(t: Dictionary, route: RouteKind): string {
  return {
    direct: t.netRouteDirect,
    proxy: t.netRouteProxy,
    lan: t.netRouteLan,
    blocked: t.netRouteBlocked,
  }[route];
}

export function targetLabel(t: Dictionary, target: NetworkTestRow["target"]): string {
  return { relay: t.netTargetRelay, openlist: t.netTargetStorage, updater: t.netTargetUpdates }[
    target
  ];
}

/** Relay, cloud storage, updates: the order of the result table, whatever the core sent. */
export function orderedRows(rows: NetworkTestRow[]): NetworkTestRow[] {
  const rank = { relay: 0, openlist: 1, updater: 2 } as const;
  return [...rows].sort((a, b) => rank[a.target] - rank[b.target]);
}

/** One cell of the result table: "Proxy · 142 ms", or "Failed: <what went wrong>". */
export function testRowText(t: Dictionary, row: NetworkTestRow): StatusLine {
  if (!row.ok) {
    const error = problemText(t, { code: toErrorCode(row.error_code), detail: "" });
    return { tone: "danger", text: fmt(t.netTestFailed, { error }) };
  }
  const route = routeLabel(t, row.route);
  return {
    tone: "ok",
    text:
      row.latency_ms === null
        ? fmt(t.netTestOkNoTime, { route })
        : fmt(t.netTestOk, { route, n: row.latency_ms }),
  };
}

/** The results read out as one sentence ("Relay: proxy, 142 milliseconds. …"). */
export function testAnnouncement(t: Dictionary, rows: NetworkTestRow[]): string {
  return orderedRows(rows)
    .map((row) => {
      const target = targetLabel(t, row.target);
      if (!row.ok) return fmt(t.netTestSayFailed, { target });
      const route = routeLabel(t, row.route).toLowerCase();
      return fmt(t.netTestSayOk, { target, route, n: row.latency_ms ?? 0 });
    })
    .join(" ");
}
