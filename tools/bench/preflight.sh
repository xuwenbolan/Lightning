#!/usr/bin/env bash
# Checks that this machine is ready for the benchmark and records what it runs (kernel,
# congestion control, tool versions, clock sync) in <out>/<name>/host.txt. Changes nothing:
# where something is missing it prints the command to fix it.
#
#   preflight.sh --name node-a [--out DIR] [--bin PATH]
set -uo pipefail
# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

name="" out="./bench-results"
bin="${LIGHTNING_BIN:-lightning}"
while [ $# -gt 0 ]; do
  case "$1" in
    --name) name="${2:?}"; shift 2 ;;
    --out) out="${2:?}"; shift 2 ;;
    --bin) bin="${2:?}"; shift 2 ;;
    *) echo "usage: preflight.sh --name NAME [--out DIR] [--bin PATH]" >&2; exit 2 ;;
  esac
done
[ -n "$name" ] || { echo "usage: preflight.sh --name NAME [--out DIR] [--bin PATH]" >&2; exit 2; }
check_name "$name"
mkdir -p "$out/$name"
report="$out/$name/host.txt"

problems=0
note() { printf '%-22s %s\n' "$1" "$2" | tee -a "$report"; }
problem() { problems=$((problems + 1)); printf '  -> %s\n' "$*" | tee -a "$report"; }
version_of() { "$@" 2>&1 | head -n 1; }

: > "$report"
note "name" "$name"
note "checked (UTC)" "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
note "system" "$(uname -srm)"

if [ "$(uname -s)" = Linux ]; then
  cc="$(cat /proc/sys/net/ipv4/tcp_congestion_control 2> /dev/null || echo unknown)"
  note "tcp congestion" "$cc (available: $(cat /proc/sys/net/ipv4/tcp_available_congestion_control 2> /dev/null || echo unknown))"
  note "default qdisc" "$(cat /proc/sys/net/core/default_qdisc 2> /dev/null || echo unknown)"
  if [ "$cc" != bbr ]; then
    problem "TCP does not use BBR. On a node (not on a home machine): sudo modprobe tcp_bbr && sudo sysctl -w net.core.default_qdisc=fq net.ipv4.tcp_congestion_control=bbr"
  fi
  if command -v timedatectl > /dev/null 2>&1; then
    synced="$(timedatectl show -p NTPSynchronized --value 2> /dev/null || echo unknown)"
    note "clock synced (NTP)" "$synced"
    [ "$synced" = yes ] || problem "the clock is not NTP-synchronized; the matrix rounds need the nodes' clocks within a few seconds (sudo timedatectl set-ntp true)"
  fi
fi

for tool in "$PYTHON" mtr iperf3; do
  if command -v "$tool" > /dev/null 2>&1; then
    case "$tool" in
      mtr)
        note "$tool" "$(version_of mtr --version)"
        if ! grep -q -- '--json' <<< "$(mtr --help 2>&1)"; then
          problem "this mtr was built without JSON output, which the scripts read; install a build with --json (Debian/Ubuntu: the mtr or mtr-tiny package of mtr 0.92 or later)"
        fi
        ;;
      iperf3) note "$tool" "$(version_of iperf3 --version)" ;;
      *) note "$tool" "$(version_of "$tool" --version)" ;;
    esac
  else
    note "$tool" "missing"
    case "$tool" in
      mtr) problem "install mtr with JSON output (Debian/Ubuntu: sudo apt-get install mtr-tiny; macOS: brew install mtr, run with sudo)" ;;
      iperf3) problem "install iperf3 (Debian/Ubuntu: sudo apt-get install iperf3; macOS: brew install iperf3)" ;;
      *) problem "install Python 3.9 or later" ;;
    esac
  fi
done

if command -v iperf3 > /dev/null 2>&1; then
  if command -v ss > /dev/null 2>&1 && grep -q ':5201 ' <<< "$(ss -ltn 2> /dev/null)"; then
    note "iperf3 server" "listening on 5201"
  else
    note "iperf3 server" "not seen on 5201"
    problem "on a node, run the iperf3 server: iperf3 -s -D (or a systemd unit, see README); open TCP and UDP 5201 in the firewall"
  fi
fi

if command -v "$bin" > /dev/null 2>&1; then
  note "lightning" "$(version_of "$bin" --version)"
else
  note "lightning" "missing ($bin)"
  problem "build the CLI: cargo build --release --locked -p lightning-cli, then pass --bin target/release/lightning (or set LIGHTNING_BIN)"
fi

echo
if [ "$problems" = 0 ]; then
  echo "Ready. Recorded in $report."
else
  echo "$problems thing(s) to fix (also recorded in $report)."
  exit 1
fi
