# Shared helpers for the benchmark scripts. Sourced, not run.
# shellcheck shell=bash

BENCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHON="${PYTHON:-python3}"

log() { printf '[%s] %s\n' "$(date -u +%H:%M:%S)" "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

need() {
  local tool
  for tool in "$@"; do
    command -v "$tool" > /dev/null 2>&1 || die "$tool is not installed (see tools/bench/README.md)"
  done
}

bench_py() { "$PYTHON" -I "$BENCH_DIR/bench.py" "$@"; }

# Runs "$@" for at most $1 seconds when a timeout tool exists (GNU coreutils `timeout`, or
# `gtimeout` from Homebrew on macOS); otherwise runs it as it is.
limited() {
  local seconds="$1"
  shift
  if command -v timeout > /dev/null 2>&1; then
    timeout "$seconds" "$@"
  elif command -v gtimeout > /dev/null 2>&1; then
    gtimeout "$seconds" "$@"
  else
    "$@"
  fi
}

# A name used in file names and CSV columns: letters, digits, dot, dash, underscore.
check_name() {
  [[ "$1" =~ ^[A-Za-z0-9._-]+$ ]] || die "'$1' is not a valid name (letters, digits, . _ -)"
}

# Appends one CSV row (stdin) to $1, writing the header for kind $2 first if the file is new.
append_csv() {
  local file="$1" kind="$2" row
  row="$(cat)"
  [ -n "$row" ] || return 0
  if [ ! -s "$file" ]; then
    bench_py header "$kind" > "$file"
  fi
  printf '%s\n' "$row" >> "$file"
}

# Reads a peers file into the arrays PEER_NAMES / PEER_HOSTS / PEER_PORTS.
# Format, one node per line: <name> <host> [iperf3 port, default 5201]; '#' starts a comment.
read_peers() {
  local file="$1" line name host port rest
  PEER_NAMES=()
  PEER_HOSTS=()
  PEER_PORTS=()
  [ -r "$file" ] || die "cannot read peers file $file"
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%%#*}"
    read -r name host port rest <<< "$line"
    [ -n "${name:-}" ] || continue
    [ -n "${host:-}" ] || die "$file: no host for $name"
    [ -z "${rest:-}" ] || die "$file: unexpected text after $name $host $port"
    check_name "$name"
    port="${port:-5201}"
    [[ "$port" =~ ^[0-9]+$ ]] || die "$file: '$port' is not a port number ($name)"
    PEER_NAMES+=("$name")
    PEER_HOSTS+=("$host")
    PEER_PORTS+=("$port")
  done < "$file"
  [ "${#PEER_NAMES[@]}" -gt 0 ] || die "$file lists no nodes"
}

epoch_now() { date +%s; }
