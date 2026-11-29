#!/usr/bin/env python3
"""Check the in-app updater settings a release depends on.

The public key in tauri.conf.json is compiled into the app and is the only thing an installed
copy trusts for updates. A build made with a placeholder (or with a key whose private half is
not the one in the release secrets) installs fine and then can never update itself, so a
release must not be built while the key is not real. The update endpoint must also point at
the repository the release is published to.

    python3 packaging/scripts/check_updater_config.py --allow-placeholder    # CI: report only
    python3 packaging/scripts/check_updater_config.py --repo owner/name      # release: enforce
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import minisign  # noqa: E402
import repo  # noqa: E402

# The key the test fixtures were signed with. Its private half was thrown away when the
# fixtures were made, so a build that trusts it could never be updated.
_FIXTURE_KEY_ID = "8B273A9F0B1CFD51"

OWNER_STEPS = """\
The updater public key in apps/desktop/src-tauri/tauri.conf.json (plugins.updater.pubkey) is
not a real key yet. Only the repository owner can fix this, once:

  1. On a trusted machine, outside the repository:
       cd apps/desktop && npm ci
       npm run tauri -- signer generate -w ~/.tauri/lightning-updater.key
     Choose a strong password. This writes the private key (lightning-updater.key) and the
     public key (lightning-updater.key.pub).
  2. Put the content of lightning-updater.key.pub (one base64 line) into
     plugins.updater.pubkey in apps/desktop/src-tauri/tauri.conf.json and commit that.
  3. Add two repository secrets (Settings > Secrets and variables > Actions, or the `release`
     environment):
       TAURI_SIGNING_PRIVATE_KEY           the content of lightning-updater.key
       TAURI_SIGNING_PRIVATE_KEY_PASSWORD  the password from step 1
  4. Back up lightning-updater.key and the password offline (password manager, encrypted
     drive). If they are lost, no installed copy can ever be updated again: every user has to
     reinstall by hand. Never commit the private key.
"""


def check(root: Path, expected_repo: str | None) -> tuple[list[str], list[str], minisign.PublicKey | None]:
    """Returns (errors, key_problems, key). Key problems are separate so that CI can tolerate a
    placeholder while still failing on everything else."""
    errors: list[str] = []
    key_problems: list[str] = []
    conf = repo.tauri_conf(root)
    updater = conf.get("plugins", {}).get("updater")
    if not isinstance(updater, dict):
        return [f"{repo.TAURI_CONF} has no plugins.updater section"], [], None

    key = None
    try:
        key = minisign.parse_public_key(str(updater.get("pubkey", "")))
    except minisign.MinisignError as err:
        key_problems.append(f"plugins.updater.pubkey: {err}")
    else:
        if key.key_id_hex == _FIXTURE_KEY_ID:
            key = None
            key_problems.append(
                "plugins.updater.pubkey is the test fixture key from packaging/scripts/tests; "
                "its private key does not exist"
            )

    # Without this the bundler writes no update packages and no signatures at all.
    if conf.get("bundle", {}).get("createUpdaterArtifacts") is not True:
        errors.append(f"{repo.TAURI_CONF}: bundle.createUpdaterArtifacts must be true")

    endpoints = updater.get("endpoints")
    if not isinstance(endpoints, list) or not endpoints:
        errors.append(f"{repo.TAURI_CONF}: plugins.updater.endpoints is empty")
        endpoints = []
    for endpoint in endpoints:
        if not str(endpoint).startswith("https://"):
            errors.append(f"{repo.TAURI_CONF}: update endpoint {endpoint!r} is not https")

    slug = expected_repo or repo.repository_slug(root)
    wanted = f"https://github.com/{slug}/releases/latest/download/latest.json"
    if not any(str(endpoint).lower() == wanted.lower() for endpoint in endpoints):
        errors.append(
            f"{repo.TAURI_CONF}: no update endpoint is {wanted}. Installed copies would look "
            f"for updates somewhere this release is not published"
        )
    return errors, key_problems, key


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=repo.ROOT, help="repository root")
    parser.add_argument(
        "--repo",
        help="owner/name the release is published to (default: the repository in Cargo.toml)",
    )
    parser.add_argument(
        "--allow-placeholder",
        action="store_true",
        help="report a missing key as a warning instead of failing (CI and rehearsals with a throwaway key)",
    )
    parser.add_argument(
        "--github-output",
        type=Path,
        default=os.environ.get("GITHUB_OUTPUT"),
        help="append key_configured= to this file (defaults to $GITHUB_OUTPUT)",
    )
    args = parser.parse_args(argv)

    try:
        errors, key_problems, key = check(args.root, args.repo)
    except repo.RepoError as err:
        print(f"::error::{err}")
        return 1

    for message in errors:
        print(f"::error::{message}")
    if key is not None:
        print(f"updater public key: minisign key {key.key_id_hex}")
    if key_problems and args.allow_placeholder:
        # Not an annotation: until the owner has made the key this is true of every run, and a
        # warning on each pull request would only teach people to ignore warnings.
        for message in key_problems:
            print(f"note: {message}")
        print("note: releases are blocked until the owner sets the key (see CONTRIBUTING.md, Releasing)")
    elif key_problems:
        for message in key_problems:
            print(f"::error::{message}")
        print()
        print(OWNER_STEPS)

    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as handle:
            handle.write(f"key_configured={'true' if key is not None else 'false'}\n")
    failed = bool(errors) or (bool(key_problems) and not args.allow_placeholder)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
