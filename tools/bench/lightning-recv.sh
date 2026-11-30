#!/usr/bin/env bash
# The receiving end of a timed Lightning transfer: downloads the link that lightning-send.sh
# printed with `lightning recv`, checks the SHA-256 and appends one row per run to
# <out>/<name>/transfer.csv.
#
#   lightning-recv.sh --name client-a --from node-b --route direct --sha256 <hex> --link '<link>'
#
# Every run starts from an empty throwaway data directory (a new node, an empty blob store),
# so a repeat cannot be served from what an earlier run already fetched. The time includes
# starting the node and connecting (a few seconds), so use files of 1 GiB as section 11 says.
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

usage() {
  cat >&2 <<'EOF'
usage: lightning-recv.sh --name NAME --from NAME --route LABEL --sha256 HEX --link LINK [options]

  --name NAME        this end's name
  --from NAME        the sending end's name
  --route LABEL      what this run measures, for example direct, relay-a, proxy, as you set
                     it up (Lightning does not report the path it used yet)
  --sha256 HEX       the SHA-256 lightning-send.sh printed
  --link LINK        the link lightning-send.sh printed
  --relay URL        relay for this run (network.custom_relay_url), the same as the sender's
  --repeat N         runs one after the other (default 1)
  --timeout SECS     give up on one run after this long (default 3600)
  --bin PATH         the lightning CLI (default: $LIGHTNING_BIN, or `lightning` on PATH)
  --out DIR          results directory (default: ./bench-results)
EOF
  exit 2
}

name="" from="" route="" sha="" link="" relay="" repeat=1 run_timeout=3600 out="./bench-results"
bin="${LIGHTNING_BIN:-lightning}"
while [ $# -gt 0 ]; do
  case "$1" in
    --name) name="${2:?}"; shift 2 ;;
    --from) from="${2:?}"; shift 2 ;;
    --route) route="${2:?}"; shift 2 ;;
    --sha256) sha="${2:?}"; shift 2 ;;
    --link) link="${2:?}"; shift 2 ;;
    --relay) relay="${2:?}"; shift 2 ;;
    --repeat) repeat="${2:?}"; shift 2 ;;
    --timeout) run_timeout="${2:?}"; shift 2 ;;
    --bin) bin="${2:?}"; shift 2 ;;
    --out) out="${2:?}"; shift 2 ;;
    -h | --help) usage ;;
    *) echo "unknown argument: $1" >&2; usage ;;
  esac
done
[ -n "$name" ] && [ -n "$from" ] && [ -n "$route" ] && [ -n "$sha" ] && [ -n "$link" ] || usage
for value in "$name" "$from" "$route"; do check_name "$value"; done
[[ "$sha" =~ ^[0-9a-f]{64}$ ]] || die "--sha256 takes 64 lower-case hex digits"
[[ "$repeat" =~ ^[1-9][0-9]*$ ]] || die "--repeat takes a positive number"
[[ "$run_timeout" =~ ^[1-9][0-9]*$ ]] || die "--timeout takes a number of seconds"
need "$PYTHON" "$bin"

mkdir -p "$out/$name"
version="$("$bin" --version 2> /dev/null | head -n 1 || true)"
work=""
trap '[ -z "$work" ] || rm -rf "$work"' EXIT

for ((run = 1; run <= repeat; run++)); do
  work="$(mktemp -d "$out/$name/recv.XXXXXX")"
  work="$(cd "$work" && pwd)"
  mkdir -p "$work/data" "$work/downloads"
  bench_py config --download-dir "$work/downloads" --relay "$relay" > "$work/data/config.toml"

  read -r ts slot <<< "$(bench_py now)"
  log "run $run/$repeat from $from ($route)"
  begin="$(bench_py clock)"
  code=0
  limited "$run_timeout" "$bin" --data-dir "$work/data" recv "$link" --out "$work/downloads" \
    > "$work/recv.log" 2> "$work/recv.err" || code=$?
  finish="$(bench_py clock)"
  seconds="$("$PYTHON" -I -c 'import sys; print(f"{float(sys.argv[2]) - float(sys.argv[1]):.3f}")' "$begin" "$finish")"

  got_sha="" got_bytes=0
  received="$(find "$work/downloads" -type f | head -n 1)"
  if [ "$code" = 0 ] && [ -n "$received" ]; then
    read -r got_sha got_bytes <<< "$(bench_py sha256 "$received")"
  elif [ "$code" != 0 ]; then
    log "lightning recv failed (exit $code):"
    tail -n 5 "$work/recv.err" >&2 || true
  fi
  ok=false
  [ "$got_sha" = "$sha" ] && ok=true
  if [ "$code" = 0 ] && ! $ok; then
    log "the received file does not match the SHA-256"
  fi

  bench_py transfer --src "$from" --dst "$name" --route "$route" --bytes "$got_bytes" \
    --seconds "$seconds" --sha256-ok "$ok" --exit-code "$code" --version "$version" \
    --ts "$ts" --slot "$slot" | tee -a /dev/stderr | append_csv "$out/$name/transfer.csv" transfer
  rm -rf "$work"
  work=""
done
log "results: $out/$name/transfer.csv"
