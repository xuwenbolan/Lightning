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
failed=0
for name in send-clipboard pull-clipboard send-files; do
  out="$here/signed/$name.shortcut"
  # Sign into a temporary file: a crash or an empty result must not replace what is there.
  tmp="$(mktemp "$here/signed/.$name.XXXXXX")"
  if shortcuts sign --mode anyone --input "$here/unsigned/$name.shortcut" --output "$tmp" \
      && [ -s "$tmp" ] && [ "$(head -c 4 "$tmp")" = "AEA1" ]; then
    mv "$tmp" "$out"
    echo "signed $name"
  else
    rm -f "$tmp"
    echo "$name: signing failed or produced no signed Shortcut; kept unsigned/$name.shortcut," \
      "left signed/$name.shortcut as it was" >&2
    failed=1
  fi
done
exit "$failed"
