#!/usr/bin/env bash
# macos_signing_keychain.sh <keychain> <keychain-password> <p12> <p12-password> <identity-name>
#
# Imports the release certificate into a fresh keychain on a CI runner and prints the SHA-1
# of the code-signing identity it yields (use it as APPLE_SIGNING_IDENTITY).
#
# The certificate is self-signed. macOS imports it but does not take it as a valid signing
# identity until it is trusted for code signing ("no identity found" otherwise), so this
# trusts it on the runner: first in the admin domain (sudo, no prompt on hosted runners),
# else in the user domain. The runner is thrown away after the job, and so is that trust.
set -euo pipefail
keychain=$1 keychain_password=$2 p12=$3 p12_password=$4 name=$5

security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
security import "$p12" -P "$p12_password" -A -t cert -f pkcs12 -k "$keychain" >&2
security set-key-partition-list -S apple-tool:,apple: -k "$keychain_password" "$keychain" > /dev/null
# codesign and Tauri look the identity up through the search list.
# shellcheck disable=SC2046
security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')

cert="$(mktemp)"
trap 'rm -f "$cert"' EXIT
security find-certificate -c "$name" -p "$keychain" > "$cert"
if ! sudo -n security add-trusted-cert -d -r trustRoot -p codeSign \
    -k /Library/Keychains/System.keychain "$cert" >&2; then
  echo "admin-domain trust failed; trying the user domain" >&2
  security add-trusted-cert -r trustRoot -p codeSign -k "$keychain" "$cert" >&2
fi

echo "code-signing identities in $keychain:" >&2
security find-identity -p codesigning "$keychain" >&2
hash="$(security find-identity -v -p codesigning "$keychain" | awk -v n="\"$name\"" 'index($0, n) {print $2; exit}')"
if [ -z "$hash" ]; then
  echo "::error::'$name' is not a valid code-signing identity after import and trust" >&2
  exit 1
fi
echo "$hash"
