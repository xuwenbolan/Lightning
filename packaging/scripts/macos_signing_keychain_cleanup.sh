#!/usr/bin/env bash
# macos_signing_keychain_cleanup.sh <keychain>
#
# Undoes macos_signing_keychain.sh: restores the user keychain search list it saved, removes
# the user-domain trust it added (self-hosted runner only), and deletes the keychain. Safe to
# run when the import never ran or stopped halfway; it does what the records next to the
# keychain (<keychain>.*) say and nothing else. Never fails the job: every step is attempted.
set -uo pipefail
keychain=$1
status=0

if [ -f "$keychain.search-list" ]; then
  search=()
  while IFS= read -r entry; do
    # The deleted keychain is not put back.
    [ -n "$entry" ] && [ "$entry" != "$keychain" ] && search+=("$entry")
  done < "$keychain.search-list"
  if [ "${#search[@]}" -gt 0 ]; then
    security list-keychains -d user -s "${search[@]}" || status=1
  fi
  rm -f "$keychain.search-list"
fi

if [ -f "$keychain.user-trust.pem" ]; then
  echo "removing the user-domain trust added for this job" >&2
  security remove-trusted-cert "$keychain.user-trust.pem" || status=1
  rm -f "$keychain.user-trust.pem"
fi

if [ -e "$keychain" ]; then
  security delete-keychain "$keychain" || status=1
fi
# Written by the workflow's import step, if it got that far.
rm -f "$keychain.password"

if [ "$status" -ne 0 ]; then
  echo "::warning::cleaning up the signing keychain did not fully succeed (see above)" >&2
fi
exit 0
