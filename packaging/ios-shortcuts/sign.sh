#!/usr/bin/env bash
# Build the pre-made Shortcuts and sign them for anyone to import. macOS 12+ only (the
# `shortcuts` command line tool signs through the owner's Apple ID; it needs network).
#
#   packaging/ios-shortcuts/sign.sh
#
# Writes unsigned/*.shortcut (ignored by git) and signed/*.shortcut. The signed files are
# what the desktop app serves to a phone when no iCloud link is filled in
# (crates/lightning-core/src/service/ios_shortcut_links.rs); commit them to ship them.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
command -v shortcuts >/dev/null || { echo "needs macOS with the shortcuts tool" >&2; exit 1; }
python3 "$here/build_shortcuts.py" --out "$here/unsigned"
mkdir -p "$here/signed"
for name in send-clipboard pull-clipboard send-files; do
  shortcuts sign --mode anyone --input "$here/unsigned/$name.shortcut" --output "$here/signed/$name.shortcut"
  head -c 4 "$here/signed/$name.shortcut" | grep -q AEA1 || { echo "$name: not a signed Shortcut" >&2; exit 1; }
  echo "signed $name"
done
