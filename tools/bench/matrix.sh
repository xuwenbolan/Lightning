#!/usr/bin/env bash
# One measurement slot of the node matrix (docs/network-speed.md section 5), from this
# machine to every other node in the peers file: mtr (ICMP and TCP 443) and iperf3 (one TCP
# stream, four streams, the reverse direction, UDP at 50 Mbit/s both ways).
#
#   Node:   matrix.sh --self node-a --peers peers.txt
#           Run from cron at the same minute on every node (clocks synced by NTP). First every
#           node runs mtr to every peer at once (light traffic), then iperf3 in rounds: in
#           round r, node i tests node i+r, so no node is the client or the server of more than
#           one test at a time, and the throughput numbers do not disturb each other.
#   Client: matrix.sh --client client-a --peers peers.txt
#           A measurement point that is not a node (home broadband, a phone hotspot). Tests the
#           nodes one after another and retries a node whose iperf3 server is busy.
#
# Results are appended to <out>/<name>/mtr.csv and iperf.csv; the raw JSON of every run is
# kept under <out>/<name>/raw/<run id>/. Nothing outside <out> is changed.
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

usage() {
  cat >&2 <<'EOF'
usage: matrix.sh (--self NAME | --client NAME) --peers FILE [options]

  --self NAME          this node's name in the peers file (node mode)
  --client NAME        a name for this measurement point (client mode, not in the peers file)
  --peers FILE         one node per line: <name> <host> [iperf3 port]
  --out DIR            results directory (default: ./bench-results)
  --only NAME          measure only this peer (repeatable)
  --mtr-count N        mtr probes per run (default 100)
  --iperf-seconds N    seconds per iperf3 test (default 15)
  --round-seconds N    length of one iperf3 round in node mode (default 120)
  --udp-rate RATE      iperf3 -b for the UDP tests (default 50M)
  --start EPOCH        the slot's start time in node mode (default: now, rounded down to
                       the minute; every node must use the same value)
  --skip-mtr | --skip-iperf
EOF
  exit 2
}

self="" client="" peers="" out="./bench-results" mtr_count=100 iperf_seconds=15
round_seconds=120 udp_rate=50M start="" skip_mtr=false skip_iperf=false
only=()
while [ $# -gt 0 ]; do
  case "$1" in
    --self) self="${2:?}"; shift 2 ;;
    --client) client="${2:?}"; shift 2 ;;
    --peers) peers="${2:?}"; shift 2 ;;
    --out) out="${2:?}"; shift 2 ;;
    --only) only+=("${2:?}"); shift 2 ;;
    --mtr-count) mtr_count="${2:?}"; shift 2 ;;
    --iperf-seconds) iperf_seconds="${2:?}"; shift 2 ;;
    --round-seconds) round_seconds="${2:?}"; shift 2 ;;
    --udp-rate) udp_rate="${2:?}"; shift 2 ;;
    --start) start="${2:?}"; shift 2 ;;
    --skip-mtr) skip_mtr=true; shift ;;
    --skip-iperf) skip_iperf=true; shift ;;
    -h | --help) usage ;;
    *) echo "unknown argument: $1" >&2; usage ;;
  esac
done
[ -n "$peers" ] || usage
if [ -n "$self" ] && [ -n "$client" ]; then usage; fi
if [ -z "$self" ] && [ -z "$client" ]; then usage; fi
for number in "$mtr_count" "$iperf_seconds" "$round_seconds"; do
  [[ "$number" =~ ^[1-9][0-9]*$ ]] || die "'$number' is not a positive number"
done
[[ "$udp_rate" =~ ^[0-9]+[KMG]?$ ]] || die "--udp-rate takes a number with an optional K, M or G"

need "$PYTHON"
$skip_mtr || need mtr
$skip_iperf || need iperf3

read_peers "$peers"
me="${self:-$client}"
check_name "$me"
index=-1
for i in "${!PEER_NAMES[@]}"; do
  if [ "${PEER_NAMES[$i]}" = "$self" ]; then index=$i; fi
done
if [ -n "$self" ] && [ "$index" -lt 0 ]; then
  die "$self is not in $peers (use --client for a measurement point that is not a node)"
fi
if [ -n "$client" ]; then
  for name in "${PEER_NAMES[@]}"; do
    [ "$name" != "$client" ] || die "$client is a node in $peers: use --self"
  done
fi

if ! $skip_mtr && [ "$(id -u)" != 0 ] && [ "$(uname -s)" = Darwin ]; then
  log "warning: mtr on macOS needs root (run with sudo), otherwise every mtr run fails"
fi

selected() {
  local name="$1" wanted
  [ "${#only[@]}" -eq 0 ] && return 0
  for wanted in "${only[@]}"; do
    [ "$wanted" = "$name" ] && return 0
  done
  return 1
}

read -r ts_utc slot_bjt <<< "$(bench_py now)"
run_id="$me-$(date -u +%Y%m%dT%H%M%SZ)"
dir="$out/$me"
raw="$dir/raw/$run_id"
mkdir -p "$raw"
log "run $run_id (Beijing slot $slot_bjt)"

if [ -n "$self" ]; then
  if [ -z "$start" ]; then
    now_s="$(epoch_now)"
    start=$((now_s - now_s % 60))
  fi
  [[ "$start" =~ ^[0-9]+$ ]] || die "--start takes seconds since 1970"
fi

wait_until() {
  local target="$1" now_s
  now_s="$(epoch_now)"
  if [ "$now_s" -lt "$target" ]; then
    sleep $((target - now_s))
  elif [ $((now_s - target)) -gt 5 ]; then
    log "warning: this round starts $((now_s - target)) s after its planned time (a late start, or the previous round ran long)"
  fi
}

# --- mtr ---------------------------------------------------------------------------------
mtr_one() {
  local peer="$1" host="$2" proto="$3" file
  file="$raw/mtr-$proto-$peer.json"
  local args=(--json -z -b -c "$mtr_count")
  [ "$proto" = tcp443 ] && args+=(-T -P 443)
  # Generous limit: count probes at one per second, plus name and AS lookups.
  limited $((mtr_count * 3 + 60)) mtr "${args[@]}" "$host" > "$file" 2> "$file.err" || true
  [ -s "$file.err" ] || rm -f "$file.err"
  bench_py mtr "$file" --proto "$proto" --src "$me" --dst "$peer" \
    --run-id "$run_id" --ts "$ts_utc" --slot "$slot_bjt" > "$file.csv"
}

if ! $skip_mtr; then
  log "mtr to every peer (ICMP, then TCP 443), $mtr_count probes each"
  pids=()
  for i in "${!PEER_NAMES[@]}"; do
    peer="${PEER_NAMES[$i]}"
    if [ "$peer" = "$me" ] || ! selected "$peer"; then continue; fi
    ( mtr_one "$peer" "${PEER_HOSTS[$i]}" icmp; mtr_one "$peer" "${PEER_HOSTS[$i]}" tcp443 ) &
    pids+=("$!")
  done
  for pid in "${pids[@]}"; do wait "$pid" || true; done
  for file in "$raw"/mtr-*.json.csv; do
    [ -e "$file" ] || continue
    append_csv "$dir/mtr.csv" mtr < "$file"
    rm -f "$file"
  done
fi

# --- iperf3 ------------------------------------------------------------------------------
iperf_one() {
  local peer="$1" host="$2" port="$3" test="$4" attempts="$5" pause="$6" file attempt
  file="$raw/iperf-$test-$peer.json"
  local args=(-c "$host" -p "$port" -t "$iperf_seconds" -J --connect-timeout 5000)
  case "$test" in
    tcp1) ;;
    tcp4) args+=(-P 4) ;;
    tcp1_rev) args+=(-R) ;;
    # 1200-byte datagrams: no IP fragmentation on any path QUIC itself would use.
    udp50) args+=(-u -b "$udp_rate" -l 1200) ;;
    udp50_rev) args+=(-u -b "$udp_rate" -l 1200 -R) ;;
  esac
  for ((attempt = 1; attempt <= attempts; attempt++)); do
    limited $((iperf_seconds + 30)) iperf3 "${args[@]}" > "$file" 2> "$file.err" || true
    [ -s "$file.err" ] || rm -f "$file.err"
    if ! grep -q 'server is busy' "$file" 2> /dev/null; then break; fi
    if [ "$attempt" -lt "$attempts" ]; then sleep "$pause"; fi
  done
  bench_py iperf "$file" --test "$test" --src "$me" --dst "$peer" \
    --run-id "$run_id" --ts "$ts_utc" --slot "$slot_bjt" | append_csv "$dir/iperf.csv" iperf
}

iperf_peer() {
  local i="$1" attempts="$2" pause="$3" test
  for test in tcp1 tcp4 tcp1_rev udp50 udp50_rev; do
    iperf_one "${PEER_NAMES[$i]}" "${PEER_HOSTS[$i]}" "${PEER_PORTS[$i]}" "$test" "$attempts" "$pause"
  done
}

if ! $skip_iperf; then
  count="${#PEER_NAMES[@]}"
  if [ -n "$self" ]; then
    # mtr phase: both protocols one after the other, plus slack for lookups.
    phase=$((2 * mtr_count + 60))
    $skip_mtr && phase=0
    for ((round = 1; round < count; round++)); do
      target=$(((index + round) % count))
      wait_until $((start + phase + (round - 1) * round_seconds))
      peer="${PEER_NAMES[$target]}"
      selected "$peer" || continue
      log "round $round: iperf3 to $peer"
      iperf_peer "$target" 3 5
    done
  else
    for i in "${!PEER_NAMES[@]}"; do
      selected "${PEER_NAMES[$i]}" || continue
      log "iperf3 to ${PEER_NAMES[$i]}"
      iperf_peer "$i" 10 20
    done
  fi
fi

log "done: $dir"
