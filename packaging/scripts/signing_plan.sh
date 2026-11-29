#!/usr/bin/env bash
# Decide how a release build job signs, before anything is compiled, and refuse a setup that
# is only half there.
#
# GitHub hands a workflow an unset secret as an empty string. Passed on as it is, Tauri takes
# an empty APPLE_SIGNING_IDENTITY or APPLE_ID for "configured" and fails deep inside the bundle
# step (or tries to notarize with empty credentials). So this script only ever sees whether
# each secret exists, and the workflow exports a value to Tauri only when the plan says so.
#
# Input (environment):
#   SIGNING      release | throwaway (a rehearsal with a made-up updater key)
#   RUNNER_OS    Windows | macOS | Linux
#   HAS_<SECRET> "true" when that secret is set, for TAURI_SIGNING_PRIVATE_KEY,
#                MACOS_CERT_P12, MACOS_CERT_PASSWORD, MACOS_SIGNING_IDENTITY,
#                APPLE_ID, APPLE_PASSWORD, APPLE_TEAM_ID
# Output (appended to $GITHUB_OUTPUT when set, and printed):
#   macos_signing=certificate|adhoc|none    notarize=true|false
set -euo pipefail

signing="${SIGNING:?SIGNING must be release or throwaway}"
os="${RUNNER_OS:?RUNNER_OS must be set}"

has() {
  local name="HAS_$1"
  [ "${!name:-false}" = "true" ]
}

failed=0
fail() {
  echo "::error::$*"
  failed=1
}

# Prints the names from "$@" whose secret is not set.
missing() {
  local name out=""
  for name in "$@"; do
    has "$name" || out="${out:+$out, }$name"
  done
  printf '%s' "$out"
}

macos_signing=none
notarize=false

case "$signing" in
  throwaway)
    # A rehearsal never touches release secrets, whatever happens to be configured.
    [ "$os" = macOS ] && macos_signing=adhoc
    ;;
  release)
    if ! has TAURI_SIGNING_PRIVATE_KEY; then
      fail "The secret TAURI_SIGNING_PRIVATE_KEY is not set: update packages cannot be signed, and an unsigned release could never be updated. See CONTRIBUTING.md (Releasing)."
    fi
    if [ "$os" = macOS ]; then
      certificate=(MACOS_CERT_P12 MACOS_CERT_PASSWORD MACOS_SIGNING_IDENTITY)
      notary=(APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID)
      absent="$(missing "${certificate[@]}")"
      if [ -z "$absent" ]; then
        macos_signing=certificate
      elif has MACOS_CERT_P12 || has MACOS_CERT_PASSWORD || has MACOS_SIGNING_IDENTITY; then
        fail "macOS code signing is half configured (missing: $absent). Set MACOS_CERT_P12, MACOS_CERT_PASSWORD and MACOS_SIGNING_IDENTITY together, or remove all three to ship an ad-hoc signed build."
      else
        macos_signing=adhoc
      fi
      absent="$(missing "${notary[@]}")"
      if [ -z "$absent" ]; then
        if [ "$macos_signing" = certificate ]; then
          notarize=true
        else
          fail "Notarization credentials are set but there is no signing certificate. Apple only notarizes apps signed with a Developer ID certificate: add MACOS_CERT_P12, MACOS_CERT_PASSWORD and MACOS_SIGNING_IDENTITY, or remove APPLE_ID, APPLE_PASSWORD and APPLE_TEAM_ID."
        fi
      elif has APPLE_ID || has APPLE_PASSWORD || has APPLE_TEAM_ID; then
        fail "Notarization is half configured (missing: $absent). Set APPLE_ID, APPLE_PASSWORD and APPLE_TEAM_ID together, or remove all three to ship without notarization."
      fi
      if [ "$failed" = 0 ] && [ "$macos_signing" = adhoc ]; then
        echo "::warning::No macOS signing certificate is configured: the app is ad-hoc signed. macOS treats every such build as a new app (it asks for the Local Network permission again after each update) and Gatekeeper blocks the first launch."
      elif [ "$failed" = 0 ] && [ "$notarize" = false ]; then
        echo "::warning::The macOS build is signed but not notarized: Gatekeeper blocks the first launch until the user allows it."
      fi
    fi
    ;;
  *)
    fail "SIGNING must be release or throwaway, not '$signing'"
    ;;
esac

[ "$failed" = 0 ] || exit 1

echo "macos_signing=$macos_signing"
echo "notarize=$notarize"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  {
    echo "macos_signing=$macos_signing"
    echo "notarize=$notarize"
  } >> "$GITHUB_OUTPUT"
fi
