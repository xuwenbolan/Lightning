#!/usr/bin/env bash
# Download a release archive of a build tool, refuse it unless its SHA-256 is the one recorded
# next to the call, and unpack it.
#
# The tools CI runs (actionlint, cargo-audit) are pinned this way instead of being installed
# from whatever a package index serves that day: the version is chosen in the workflow, and a
# replaced download does not run.
#
#   fetch_tool.sh <url> <sha256> <dest-dir> [strip-components]
set -euo pipefail

if [ "$#" -lt 3 ]; then
  echo "usage: fetch_tool.sh <url> <sha256> <dest-dir> [strip-components]" >&2
  exit 2
fi
url="$1"
expected="$2"
dest="$3"
strip="${4:-0}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl --fail --silent --show-error --location --retry 3 --output "$work/archive" "$url"
actual="$(sha256sum "$work/archive" | cut -d' ' -f1)"
if [ "$actual" != "$expected" ]; then
  echo "::error::$url has SHA-256 $actual, expected $expected. Not unpacked." >&2
  exit 1
fi

mkdir -p "$dest"
tar -xzf "$work/archive" -C "$dest" --strip-components="$strip"
