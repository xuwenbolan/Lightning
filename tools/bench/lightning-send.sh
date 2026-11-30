#!/usr/bin/env bash
# The sending end of a timed Lightning transfer (docs/network-speed.md section 5):
# makes a file of random bytes, shares it with `lightning send` from a throwaway data
# directory, and prints the link and the command for the receiving end.
#
#   lightning-send.sh --name node-b --size 1G [--relay https://relay.example.com] [--duration 3600]
#
# The share stays up until --duration runs out or Ctrl+C; then the link is revoked and the
# throwaway data directory and the random file are deleted. Never touches the data directory
# of an installed Lightning app.
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

usage() {
  cat >&2 <<'EOF'
usage: lightning-send.sh --name NAME [options]

  --name NAME        this end's name (as in the peers file)
  --size SIZE        size of the random file: bytes, or a number with K, M or G (default 1G)
  --file PATH        share this file instead of a random one (kept afterwards)
  --relay URL        relay for this run (network.custom_relay_url); the receiver uses the same
  --duration SECS    how long to keep sharing (default 3600)
  --bin PATH         the lightning CLI (default: $LIGHTNING_BIN, or `lightning` on PATH)
  --out DIR          results directory (default: ./bench-results)
EOF
  exit 2
}

name="" size=1G file="" relay="" duration=3600 out="./bench-results"
bin="${LIGHTNING_BIN:-lightning}"
while [ $# -gt 0 ]; do
  case "$1" in
    --name) name="${2:?}"; shift 2 ;;
    --size) size="${2:?}"; shift 2 ;;
    --file) file="${2:?}"; shift 2 ;;
    --relay) relay="${2:?}"; shift 2 ;;
    --duration) duration="${2:?}"; shift 2 ;;
    --bin) bin="${2:?}"; shift 2 ;;
    --out) out="${2:?}"; shift 2 ;;
    -h | --help) usage ;;
    *) echo "unknown argument: $1" >&2; usage ;;
  esac
done
[ -n "$name" ] || usage
check_name "$name"
[[ "$duration" =~ ^[1-9][0-9]*$ ]] || die "--duration takes a number of seconds"
need "$PYTHON" "$bin"

bytes_of() {
  local value="$1" number unit
  [[ "$value" =~ ^([0-9]+)([KMG]?)$ ]] || die "'$value' is not a size (for example 1G, 200M)"
  number="${BASH_REMATCH[1]}"
  unit="${BASH_REMATCH[2]}"
  case "$unit" in
    K) echo $((number * 1024)) ;;
    M) echo $((number * 1024 * 1024)) ;;
    G) echo $((number * 1024 * 1024 * 1024)) ;;
    *) echo "$number" ;;
  esac
}

mkdir -p "$out/$name"
work="$(mktemp -d "$out/$name/send.XXXXXX")"
work="$(cd "$work" && pwd)"
data="$work/data"
mkdir -p "$data" "$work/downloads"
bench_py config --download-dir "$work/downloads" --relay "$relay" > "$data/config.toml"

random_file=false
if [ -z "$file" ]; then
  bytes="$(bytes_of "$size")"
  file="$work/lightning-bench-$bytes.bin"
  log "writing $bytes random bytes"
  head -c "$bytes" /dev/urandom > "$file"
  random_file=true
fi
[ -f "$file" ] || die "$file is not a file"
read -r sha bytes <<< "$(bench_py sha256 "$file")"

sender_pid=""
cleanup() {
  if [ -n "$sender_pid" ] && kill -0 "$sender_pid" 2> /dev/null; then
    # The CLI treats SIGTERM like Ctrl+C: it revokes the share before it exits. (SIGINT
    # would be ignored: a script's background jobs start with SIGINT ignored.)
    kill -TERM "$sender_pid" 2> /dev/null || true
    wait "$sender_pid" 2> /dev/null || true
  fi
  if $random_file; then rm -f "$file"; fi
  rm -rf "$data" "$work/downloads"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

"$bin" --data-dir "$data" send "$file" > "$work/send.log" 2> "$work/send.err" &
sender_pid=$!

link=""
for _ in $(seq 1 600); do
  if ! kill -0 "$sender_pid" 2> /dev/null; then
    cat "$work/send.err" >&2
    die "lightning send stopped before printing a link"
  fi
  # The link is the line after "Link     :".
  link="$(awk 'found { print; exit } /^Link +:/ { found = 1 }' "$work/send.log")"
  [ -n "$link" ] && break
  sleep 1
done
[ -n "$link" ] || die "no link after 10 minutes (importing a large file takes a while; see $work/send.log)"
printf '%s\n' "$link" > "$work/link.txt"

relay_arg=""
[ -n "$relay" ] && relay_arg=" --relay $relay"
cat <<EOF

Sharing $bytes bytes, SHA-256 $sha
Link (also in $work/link.txt):
$link

On the receiving end:
  tools/bench/lightning-recv.sh --name <receiver> --from $name --route <label>$relay_arg \\
    --sha256 $sha --link '$link'

Sharing for $duration s; Ctrl+C stops earlier.
EOF

end=$(($(epoch_now) + duration))
while kill -0 "$sender_pid" 2> /dev/null && [ "$(epoch_now)" -lt "$end" ]; do
  sleep 5
done
if ! kill -0 "$sender_pid" 2> /dev/null; then
  log "lightning send ended by itself (see $work/send.log)"
fi
