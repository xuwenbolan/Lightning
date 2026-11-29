#!/usr/bin/env bash
# macos_signing_keychain.sh <keychain> <keychain-password> <p12> <p12-password> <identity-name>
#
# Imports the release certificate into a fresh keychain on a CI runner and prints the SHA-1
# of the code-signing identity it yields (use it as APPLE_SIGNING_IDENTITY).
#
# The certificate is self-signed. macOS imports it but does not take it as a valid signing
# identity until it is trusted for code signing ("no identity found" otherwise).
#
#   GitHub-hosted runner   trusts it in the admin domain (sudo, no prompt there), else in
#                          the user domain. The runner is thrown away after the job, and so
#                          is that trust.
#   self-hosted runner     (the owner's own Mac, packaging/runner/release-runner.sh) nothing
#                          permanent, and never the admin domain. If the identity is already
#                          valid (the owner trusts the certificate already) no trust is added
#                          at all; otherwise a user-domain trust is added and recorded, and
#                          macos_signing_keychain_cleanup.sh removes it.
#
# Whatever this changes outside the keychain file is recorded next to it (<keychain>.*) for
# macos_signing_keychain_cleanup.sh, which the workflow runs in an always() step.
set -euo pipefail
keychain=$1 keychain_password=$2 p12=$3 p12_password=$4 name=$5

if [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ]; then
  self_hosted=false
else
  # Unset or anything else: assume a machine that outlives the job.
  self_hosted=true
fi

identity_hash() {
  security find-identity -v -p codesigning "$keychain" | awk -v n="\"$name\"" 'index($0, n) {print $2; exit}'
}

# The search list as it was, restored by the cleanup script (one path per line).
security list-keychains -d user | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//' > "$keychain.search-list"

security create-keychain -p "$keychain_password" "$keychain"
if [ "$self_hosted" = true ]; then
  # No settings: never locks by itself. A Mac that sleeps or locks its screen while the job
  # waits would otherwise lock it, and codesign then asks for a password nobody knows (it is
  # random). The keychain is deleted when the job ends.
  security set-keychain-settings "$keychain"
else
  security set-keychain-settings -lut 21600 "$keychain"
fi
security unlock-keychain -p "$keychain_password" "$keychain"
security import "$p12" -P "$p12_password" -A -t cert -f pkcs12 -k "$keychain" >&2
security set-key-partition-list -S apple-tool:,apple: -k "$keychain_password" "$keychain" > /dev/null
# codesign and Tauri look the identity up through the search list.
search=("$keychain")
while IFS= read -r entry; do
  if [ -n "$entry" ]; then search+=("$entry"); fi
done < "$keychain.search-list"
security list-keychains -d user -s "${search[@]}"

cert="$(mktemp)"
trap 'rm -f "$cert"' EXIT
security find-certificate -c "$name" -p "$keychain" > "$cert"

hash="$(identity_hash)"
if [ -n "$hash" ]; then
  echo "the identity is already valid; no trust setting added" >&2
elif [ "$self_hosted" = true ]; then
  # A trust setting the owner made themselves is theirs: neither changed nor removed.
  if security dump-trust-settings 2> /dev/null | grep -Fq "$name"; then
    echo "::error::'$name' already has a user trust setting on this Mac and is still not a valid identity; not changing it" >&2
    exit 1
  fi
  echo "self-hosted runner: trusting the certificate in the user domain for this job only (macOS may ask for the login password)" >&2
  # Recorded first, so the cleanup also undoes a half-finished attempt.
  cp "$cert" "$keychain.user-trust.pem"
  security add-trusted-cert -r trustRoot -p codeSign -k "$keychain" "$cert" >&2
else
  if ! sudo -n security add-trusted-cert -d -r trustRoot -p codeSign \
      -k /Library/Keychains/System.keychain "$cert" >&2; then
    echo "admin-domain trust failed; trying the user domain" >&2
    security add-trusted-cert -r trustRoot -p codeSign -k "$keychain" "$cert" >&2
  fi
fi

echo "code-signing identities in $keychain:" >&2
security find-identity -p codesigning "$keychain" >&2
hash="$(identity_hash)"
if [ -z "$hash" ]; then
  echo "::error::'$name' is not a valid code-signing identity after import and trust" >&2
  exit 1
fi
echo "$hash"
