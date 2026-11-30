#!/usr/bin/env python3
"""Helpers for the phase-0 benchmark scripts (docs/network-speed.md section 5).

The shell scripts run the measurements; this file turns their raw output into CSV rows and
the CSV files into a summary, so that the parsing can be tested and works the same on Linux
and macOS. Standard library only (Python 3.9+).

Subcommands:
  now                      print "<UTC ISO time> <Beijing HH:MM>"
  mtr FILE --src --dst --proto [--run-id --ts --slot]
                           one row of mtr.csv from `mtr --json` output
  iperf FILE --src --dst --test [--run-id --ts --slot]
                           one row of iperf.csv from `iperf3 -J` output
  transfer --src --dst --route ... one row of transfer.csv
  sha256 FILE              print "<SHA-256> <size in bytes>" of a file
  clock                    print the time in seconds since 1970, with milliseconds
  config --download-dir DIR [--relay URL]
                           print a config.toml for a throwaway Lightning data directory
  header {mtr,iperf,transfer}  print the CSV header
  summary DIR [--out FILE] per directed pair and Beijing time slot: medians and flags
"""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import hashlib
import io
import json
import statistics
import sys
import time
from pathlib import Path

BEIJING = dt.timezone(dt.timedelta(hours=8))  # no daylight saving time

MTR_FIELDS = [
    "run_id", "ts_utc", "slot_bjt", "src", "dst", "proto", "sent", "loss_pct", "avg_ms",
    "best_ms", "worst_ms", "stdev_ms", "hops", "as_path", "error",
]
IPERF_FIELDS = [
    "run_id", "ts_utc", "slot_bjt", "src", "dst", "test", "direction", "streams", "mbps",
    "retransmits", "jitter_ms", "loss_pct", "congestion", "error",
]
TRANSFER_FIELDS = [
    "ts_utc", "slot_bjt", "src", "dst", "route", "bytes", "seconds", "mbps", "sha256_ok",
    "exit_code", "lightning_version",
]
SUMMARY_FIELDS = [
    "src", "dst", "slot_bjt", "runs", "icmp_loss_pct_p50", "icmp_avg_ms_p50", "tcp443_loss_pct_p50",
    "tcp1_mbps_p50", "tcp4_mbps_p50", "tcp1_rev_mbps_p50", "udp50_loss_pct_p50",
    "udp50_rev_loss_pct_p50", "quic_mbps_p50", "as_paths", "flags",
]
HEADERS = {"mtr": MTR_FIELDS, "iperf": IPERF_FIELDS, "transfer": TRANSFER_FIELDS}

# The iperf3 tests the matrix runs, keyed by the name in iperf.csv.
IPERF_TESTS = {"tcp1", "tcp4", "tcp1_rev", "udp50", "udp50_rev"}

# Section 11's measurement times (Beijing). The summary files a row under the planned slot
# that started less than SLOT_MINUTES before it, so a matrix run that cron started a minute
# late, and a transfer timed by hand later in the same hour, meet that slot's matrix rows.
PLANNED_SLOTS = ("02:00", "10:00", "15:00", "20:30", "21:30", "22:30")
SLOT_MINUTES = 60

# Section 11, "interpreting the results".
PEAK_SLOTS = {"20:30", "21:30", "22:30"}
BAD_LOSS_PCT = 2.0
BAD_TCP_MBPS = 20.0
PARALLEL_GAIN = 2.0      # -P 4 at least this many times a single stream
UDP_QOS_LOSS_PCT = 5.0   # UDP loses this much more than ICMP shows


class BenchError(Exception):
    pass


def now(clock: dt.datetime | None = None) -> tuple[str, str]:
    moment = clock or dt.datetime.now(dt.timezone.utc)
    utc = moment.astimezone(dt.timezone.utc).replace(microsecond=0)
    return utc.isoformat().replace("+00:00", "Z"), utc.astimezone(BEIJING).strftime("%H:%M")


def _minutes(hhmm: str) -> int | None:
    hours, sep, minutes = hhmm.strip().partition(":")
    if not sep or not (hours.isdigit() and minutes.isdigit()):
        return None
    if int(hours) >= 24 or int(minutes) >= 60:
        return None
    return int(hours) * 60 + int(minutes)


def planned_slot(hhmm: str) -> str:
    """The planned slot a Beijing HH:MM belongs to, or the time itself outside every slot."""
    moment = _minutes(hhmm)
    if moment is None:
        return hhmm
    for slot in PLANNED_SLOTS:
        start = _minutes(slot) or 0
        if (moment - start) % (24 * 60) < SLOT_MINUTES:
            return slot
    return hhmm


def _number(value: object) -> float | None:
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, (int, float)):
        return float(value)
    try:
        return float(str(value).strip())
    except ValueError:
        return None


def _fmt(value: float | None, digits: int = 2) -> str:
    return "" if value is None else f"{value:.{digits}f}"


def parse_mtr(text: str) -> dict[str, str]:
    """The last hop of an `mtr --json -z` report: loss and RTT to the peer, and the AS path."""
    try:
        report = json.loads(text)["report"]
        hubs = report["hubs"]
    except (ValueError, KeyError, TypeError) as error:
        raise BenchError(f"not mtr --json output: {error}") from None
    if not isinstance(hubs, list) or not hubs:
        return {"error": "no hops"}
    last = hubs[-1]
    path: list[str] = []
    for hub in hubs:
        asn = str(hub.get("ASN", "")).strip()
        if asn.startswith("AS") and asn[2:].isdigit() and (not path or path[-1] != asn):
            path.append(asn)
    sent = _number(last.get("Snt"))
    return {
        "sent": _fmt(sent, 0),
        "loss_pct": _fmt(_number(last.get("Loss%")), 1),
        "avg_ms": _fmt(_number(last.get("Avg")), 1),
        "best_ms": _fmt(_number(last.get("Best")), 1),
        "worst_ms": _fmt(_number(last.get("Wrst")), 1),
        "stdev_ms": _fmt(_number(last.get("StDev")), 1),
        "hops": str(len(hubs)),
        "as_path": " ".join(path),
        "error": "",
    }


def parse_iperf(text: str) -> dict[str, str]:
    """Throughput as the receiving side saw it, plus retransmits (TCP) or jitter and loss (UDP)."""
    try:
        data = json.loads(text)
    except ValueError as error:
        raise BenchError(f"not iperf3 -J output: {error}") from None
    if not isinstance(data, dict):
        raise BenchError("not iperf3 -J output")
    error = data.get("error")
    start = data.get("start", {}) or {}
    test = start.get("test_start", {}) or {}
    end = data.get("end", {}) or {}
    row = {
        "direction": "dst_to_src" if test.get("reverse") else "src_to_dst",
        "streams": str(test.get("num_streams", "")),
        "mbps": "", "retransmits": "", "jitter_ms": "", "loss_pct": "",
        "congestion": str(end.get("sender_tcp_congestion", "")),
        "error": str(error).replace("\n", " ") if error else "",
    }
    if error or not end:
        row["error"] = row["error"] or "no result"
        return row
    if test.get("protocol") == "UDP":
        # sum_received is the receiving side's view (iperf3 3.11+); `sum` is the same in
        # older versions.
        received = end.get("sum_received") or end.get("sum") or {}
        overall = end.get("sum") or received
        row["mbps"] = _fmt(_bits_to_mbps(received.get("bits_per_second")))
        row["jitter_ms"] = _fmt(_number(overall.get("jitter_ms")), 3)
        row["loss_pct"] = _fmt(_number(overall.get("lost_percent")), 2)
    else:
        received = end.get("sum_received") or {}
        sent = end.get("sum_sent") or {}
        row["mbps"] = _fmt(_bits_to_mbps(received.get("bits_per_second")))
        retransmits = _number(sent.get("retransmits"))
        row["retransmits"] = _fmt(retransmits, 0)
    return row


def _bits_to_mbps(value: object) -> float | None:
    bits = _number(value)
    return None if bits is None else bits / 1_000_000


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def lightning_config(download_dir: str, relay: str = "") -> str:
    """config.toml for a data directory used by one benchmark run only: downloads go to
    `download_dir`, mDNS is off (the path under test is the internet one), and `relay`, when
    given, is the relay both ends use (`network.custom_relay_url`). Every other setting keeps
    its default. JSON strings are valid TOML basic strings."""
    if relay and not relay.startswith(("https://", "http://")):
        raise BenchError(f"the relay must be an http(s) URL, not {relay!r}")
    lines = [f"download_dir = {json.dumps(download_dir)}", "", "[network]", "lan_discovery = false"]
    if relay:
        lines.append(f"custom_relay_url = {json.dumps(relay)}")
    return "\n".join(lines) + "\n"


def csv_line(fields: list[str], row: dict[str, str]) -> str:
    buffer = io.StringIO()
    writer = csv.DictWriter(buffer, fieldnames=fields, extrasaction="raise", lineterminator="\n")
    writer.writerow({name: row.get(name, "") for name in fields})
    return buffer.getvalue()


def header_line(fields: list[str]) -> str:
    return ",".join(fields) + "\n"


def _read_csv(path: Path) -> list[dict[str, str]]:
    if not path.exists():
        return []
    with path.open(newline="", encoding="utf-8") as handle:
        return list(csv.DictReader(handle))


def _median(values: list[float]) -> float | None:
    return statistics.median(values) if values else None


def _values(rows: list[dict[str, str]], key: str) -> list[float]:
    found = []
    for row in rows:
        number = _number(row.get(key))
        if number is not None and not row.get("error"):
            found.append(number)
    return found


def summarize(directory: Path) -> list[dict[str, str]]:
    """One row per directed pair and Beijing time slot, from every CSV file below `directory`
    (each node writes its own; copy them into one directory first)."""
    def load(name: str) -> list[dict[str, str]]:
        rows = [row for path in sorted(directory.rglob(name)) for row in _read_csv(path)]
        for row in rows:
            row["slot_bjt"] = planned_slot(row.get("slot_bjt") or "")
        return rows

    mtr = load("mtr.csv")
    iperf = load("iperf.csv")
    transfer = load("transfer.csv")

    keys: set[tuple[str, str, str]] = set()
    for row in mtr + iperf + transfer:
        keys.add((row.get("src", ""), row.get("dst", ""), row.get("slot_bjt", "")))

    summary = []
    for src, dst, slot in sorted(keys):
        def pick(rows: list[dict[str, str]], **match: str) -> list[dict[str, str]]:
            return [
                row for row in rows
                if row.get("src") == src and row.get("dst") == dst and row.get("slot_bjt") == slot
                and all(row.get(k) == v for k, v in match.items())
            ]

        icmp = pick(mtr, proto="icmp")
        tcp443 = pick(mtr, proto="tcp443")
        tests = {name: pick(iperf, test=name) for name in IPERF_TESTS}
        quic = [row for row in pick(transfer) if row.get("sha256_ok") == "true" and row.get("exit_code") == "0"]
        runs = {row.get("run_id") for row in icmp + tcp443 + [r for rs in tests.values() for r in rs]}
        runs.discard(None)
        runs.discard("")

        icmp_loss = _median(_values(icmp, "loss_pct"))
        tcp1 = _median(_values(tests["tcp1"], "mbps"))
        tcp4 = _median(_values(tests["tcp4"], "mbps"))
        udp_loss = _median(_values(tests["udp50"], "loss_pct"))
        quic_mbps = _median([v for v in (_number(r.get("mbps")) for r in quic) if v is not None])

        flags = []
        if slot in PEAK_SLOTS and (
            (icmp_loss is not None and icmp_loss > BAD_LOSS_PCT) or (tcp1 is not None and tcp1 < BAD_TCP_MBPS)
        ):
            flags.append("bad_at_peak")
        if tcp1 and tcp4 is not None and tcp4 >= PARALLEL_GAIN * tcp1:
            flags.append("parallel_helps")
        if udp_loss is not None and udp_loss - (icmp_loss or 0.0) >= UDP_QOS_LOSS_PCT:
            flags.append("udp_qos_suspected")
        if quic_mbps is not None and tcp1 and quic_mbps < 0.5 * tcp1:
            flags.append("quic_below_tcp")

        paths = sorted({row.get("as_path", "") for row in icmp + tcp443 if row.get("as_path")})
        summary.append({
            "src": src, "dst": dst, "slot_bjt": slot, "runs": str(len(runs) or len(quic)),
            "icmp_loss_pct_p50": _fmt(icmp_loss, 1),
            "icmp_avg_ms_p50": _fmt(_median(_values(icmp, "avg_ms")), 1),
            "tcp443_loss_pct_p50": _fmt(_median(_values(tcp443, "loss_pct")), 1),
            "tcp1_mbps_p50": _fmt(tcp1),
            "tcp4_mbps_p50": _fmt(tcp4),
            "tcp1_rev_mbps_p50": _fmt(_median(_values(tests["tcp1_rev"], "mbps"))),
            "udp50_loss_pct_p50": _fmt(udp_loss),
            "udp50_rev_loss_pct_p50": _fmt(_median(_values(tests["udp50_rev"], "loss_pct"))),
            "quic_mbps_p50": _fmt(quic_mbps),
            "as_paths": " | ".join(paths),
            "flags": " ".join(flags),
        })
    return summary


def _common(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--src", required=True)
    parser.add_argument("--dst", required=True)
    parser.add_argument("--run-id", default="")
    parser.add_argument("--ts", default="", help="UTC time of the run (default: now)")
    parser.add_argument("--slot", default="", help="Beijing time slot HH:MM (default: now)")


def _stamp(args: argparse.Namespace) -> tuple[str, str]:
    ts, slot = now()
    return args.ts or ts, args.slot or slot


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("now")

    p = sub.add_parser("header")
    p.add_argument("kind", choices=sorted(HEADERS))

    p = sub.add_parser("mtr")
    p.add_argument("file", type=Path)
    p.add_argument("--proto", required=True, choices=["icmp", "tcp443"])
    _common(p)

    p = sub.add_parser("iperf")
    p.add_argument("file", type=Path)
    p.add_argument("--test", required=True, choices=sorted(IPERF_TESTS))
    _common(p)

    p = sub.add_parser("transfer")
    p.add_argument("--src", required=True)
    p.add_argument("--dst", required=True)
    p.add_argument("--route", required=True)
    p.add_argument("--bytes", required=True, type=int)
    p.add_argument("--seconds", required=True, type=float)
    p.add_argument("--sha256-ok", required=True, choices=["true", "false"])
    p.add_argument("--exit-code", required=True, type=int)
    p.add_argument("--version", default="")
    p.add_argument("--ts", default="")
    p.add_argument("--slot", default="")

    p = sub.add_parser("sha256")
    p.add_argument("file", type=Path)

    sub.add_parser("clock")

    p = sub.add_parser("config")
    p.add_argument("--download-dir", required=True)
    p.add_argument("--relay", default="")

    p = sub.add_parser("summary")
    p.add_argument("dir", type=Path)
    p.add_argument("--out", type=Path)

    args = parser.parse_args(argv)
    out = sys.stdout
    try:
        if args.command == "now":
            out.write(" ".join(now()) + "\n")
        elif args.command == "header":
            out.write(header_line(HEADERS[args.kind]))
        elif args.command in ("mtr", "iperf"):
            text = args.file.read_text(encoding="utf-8", errors="replace") if args.file.exists() else ""
            ts, slot = _stamp(args)
            base = {"run_id": args.run_id, "ts_utc": ts, "slot_bjt": slot, "src": args.src, "dst": args.dst}
            if args.command == "mtr":
                try:
                    row = parse_mtr(text) if text.strip() else {"error": "no output"}
                except BenchError as error:
                    row = {"error": str(error)}
                out.write(csv_line(MTR_FIELDS, {**base, "proto": args.proto, **row}))
            else:
                try:
                    row = parse_iperf(text) if text.strip() else {"error": "no output"}
                except BenchError as error:
                    row = {"error": str(error)}
                out.write(csv_line(IPERF_FIELDS, {**base, "test": args.test, **row}))
        elif args.command == "transfer":
            ts, slot = now()
            mbps = args.bytes * 8 / args.seconds / 1_000_000 if args.seconds > 0 and args.exit_code == 0 else None
            out.write(csv_line(TRANSFER_FIELDS, {
                "ts_utc": args.ts or ts, "slot_bjt": args.slot or slot, "src": args.src, "dst": args.dst,
                "route": args.route, "bytes": str(args.bytes), "seconds": f"{args.seconds:.2f}",
                "mbps": _fmt(mbps), "sha256_ok": args.sha256_ok, "exit_code": str(args.exit_code),
                "lightning_version": args.version,
            }))
        elif args.command == "sha256":
            out.write(f"{sha256_file(args.file)} {args.file.stat().st_size}\n")
        elif args.command == "clock":
            out.write(f"{time.time():.3f}\n")
        elif args.command == "config":
            out.write(lightning_config(args.download_dir, args.relay))
        elif args.command == "summary":
            rows = summarize(args.dir)
            target = args.out.open("w", newline="", encoding="utf-8") if args.out else out
            try:
                writer = csv.DictWriter(target, fieldnames=SUMMARY_FIELDS, lineterminator="\n")
                writer.writeheader()
                writer.writerows(rows)
            finally:
                if args.out:
                    target.close()
    except (OSError, BenchError) as error:
        print(f"bench.py: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
