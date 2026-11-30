#!/usr/bin/env bash
# Build the pre-made Shortcuts and sign them for anyone to import. macOS 12+ only (the
# `shortcuts` command line tool signs through the owner's Apple ID; it needs network).
#
#   packaging/ios-shortcuts/sign.sh
#
# Writes unsigned/*.shortcut (ignored by git), signed/*.shortcut and named/*.shortcut
# (ignored by git). A Shortcut file carries no name of its own: Shortcuts names an imported
# file after the file. So every one is signed as a file with its Chinese name, and two
# copies of the result are kept:
#   - signed/<ascii>.shortcut: what the desktop app builds in (include_bytes!) and serves to
#     a phone, under the Chinese name, when no iCloud link is filled in
#     (crates/lightning-core/src/service/ios_shortcut_links.rs); commit them to ship them.
#   - named/<中文>.shortcut: the same bytes under the name they should import with, to
#     AirDrop or open on the Mac before sharing the iCloud links.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
command -v shortcuts >/dev/null || { echo "needs macOS with the shortcuts tool" >&2; exit 1; }
python3 "$here/build_shortcuts.py" --out "$here/unsigned"
mkdir -p "$here/signed" "$here/named"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failed=0
for entry in send-clipboard:发送剪贴板 pull-clipboard:拉取剪贴板 send-files:发送文件; do
  name="${entry%%:*}"
  title="${entry#*:}"
  mkdir -p "$work/in" "$work/out"
  cp "$here/unsigned/$name.shortcut" "$work/in/$title.shortcut"
  signed="$work/out/$title.shortcut"
  # Signed outside signed/: a crash or an empty result must not replace what is there.
  if shortcuts sign --mode anyone --input "$work/in/$title.shortcut" --output "$signed" \
      && [ -s "$signed" ] && [ "$(head -c 4 "$signed")" = "AEA1" ]; then
    tmp="$(mktemp "$here/signed/.$name.XXXXXX")"
    cp "$signed" "$tmp"
    mv "$tmp" "$here/signed/$name.shortcut"
    cp "$signed" "$here/named/$title.shortcut"
    echo "signed $name ($title)"
  else
    echo "$name: signing failed or produced no signed Shortcut; kept unsigned/$name.shortcut," \
      "left signed/$name.shortcut as it was" >&2
    failed=1
  fi
done
exit "$failed"
