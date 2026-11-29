#!/usr/bin/env python3
"""Turn the bundles of the build jobs into the exact set of files a release publishes.

`build` checks that every expected bundle is there (and nothing else), that each update
package carries a signature the shipped app will accept (right key, untouched bytes, signed
for this version), and then writes what the build jobs cannot write on their own:

  latest.json      the manifest the in-app updater downloads; one file for all platforms,
                   written once, so no platform can be lost to a concurrent upload
  SHA256SUMS.txt   checksums for people who install by hand
  release-notes.md the release text: the CHANGELOG section plus how the builds are signed

`verify-upload` compares what GitHub stored in the draft release with those files, so that a
release is only made public when it is complete.

    python3 packaging/scripts/assemble_release.py build --dir dist --tag v0.2.0 --repo owner/name
    python3 packaging/scripts/assemble_release.py verify-upload --dir dist --assets-json release.json
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import minisign  # noqa: E402
import render_cask  # noqa: E402
import repo  # noqa: E402

MANIFEST = "latest.json"
CHECKSUMS = "SHA256SUMS.txt"
NOTES = "release-notes.md"
# One per build job, describing how that job signed. Read here, never published.
BUILD_INFO = re.compile(r"build-info-[A-Za-z0-9_-]+\.json")


class AssembleError(Exception):
    pass


def updater_packages(product: str, version: str) -> dict[str, tuple[str, tuple[str, ...]]]:
    """Build target -> (update package, keys in latest.json).

    The updater looks up `{os}-{arch}-{installer}` and then `{os}-{arch}`; both are written so
    that every version of the plugin finds its entry.
    """
    return {
        "x86_64-pc-windows-msvc": (
            f"{product}_{version}_x64-setup.exe",
            ("windows-x86_64", "windows-x86_64-nsis"),
        ),
        "aarch64-apple-darwin": (
            f"{product}_aarch64.app.tar.gz",
            ("darwin-aarch64", "darwin-aarch64-app"),
        ),
    }


def dmg_name(product: str, version: str) -> str:
    return f"{product}_{version}_aarch64.dmg"


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _load_build_info(directory: Path) -> dict[str, dict]:
    infos: dict[str, dict] = {}
    for path in sorted(directory.iterdir()):
        if BUILD_INFO.fullmatch(path.name):
            try:
                info = json.loads(path.read_text(encoding="utf-8"))
            except json.JSONDecodeError as err:
                raise AssembleError(f"{path.name} is not valid JSON: {err}") from err
            infos[str(info.get("target"))] = info
    return infos


def _signing_notes(infos: dict[str, dict]) -> list[str]:
    """What a person installing by hand should expect from the operating system. Stated from
    what the build jobs actually did, so the text cannot promise a signature that is not there."""
    lines = []
    mac = infos.get("aarch64-apple-darwin", {})
    if mac.get("notarized") is True:
        lines.append("- **macOS**: signed with a Developer ID certificate and notarized by Apple.")
    elif mac.get("macos_signing") == "certificate":
        lines.append(
            "- **macOS**: signed with the project's own certificate, **not notarized by Apple**. "
            "Gatekeeper refuses the first launch; allow it once under System Settings > "
            "Privacy & Security > Open Anyway."
        )
    else:
        lines.append(
            "- **macOS**: ad-hoc signed, **not notarized by Apple**. Gatekeeper refuses the "
            "first launch (allow it once under System Settings > Privacy & Security > Open "
            "Anyway), and macOS asks for the Local Network permission again after every update."
        )
    windows = infos.get("x86_64-pc-windows-msvc", {})
    if windows.get("authenticode") is True:
        lines.append("- **Windows**: the installer carries an Authenticode signature.")
    else:
        lines.append(
            "- **Windows**: the installer is **not Authenticode-signed**, so SmartScreen warns "
            "about an unknown publisher (More info > Run anyway)."
        )
    return lines


def build(args: argparse.Namespace) -> int:
    root: Path = args.root
    directory: Path = args.dir
    tag: str = args.tag
    version = tag[1:] if tag.startswith("v") else ""
    if not repo.is_semver(version):
        raise AssembleError(f"tag {tag!r} is not v<MAJOR.MINOR.PATCH[-prerelease]>")
    tree_version = repo.workspace_package(root).get("version")
    if tree_version != version:
        raise AssembleError(f"tag {tag} does not match the version in the tree ({tree_version})")

    product = repo.product_name(root)
    packages = updater_packages(product, version)
    dmg = dmg_name(product, version)
    # The cask rebuilds this name from the version; if the two ever differ, `brew install`
    # downloads a 404.
    cask_url = render_cask.download_url(repo.read_text(root, repo.CASK_TEMPLATE), version, allow_prerelease=True)
    if cask_url.rsplit("/", 1)[-1] != dmg:
        raise AssembleError(f"the cask downloads {cask_url.rsplit('/', 1)[-1]!r} but the bundle is {dmg!r}")

    infos = _load_build_info(directory)
    missing_infos = sorted(set(packages) - set(infos))
    if missing_infos:
        raise AssembleError(f"no build-info file from the build of {', '.join(missing_infos)}")

    expected = {dmg}
    for package, _ in packages.values():
        expected |= {package, package + ".sig"}
    present = {
        path.name
        for path in directory.iterdir()
        if path.is_file()
        and not BUILD_INFO.fullmatch(path.name)
        and path.name not in (MANIFEST, CHECKSUMS, NOTES)
    }
    problems = [f"missing: {name}" for name in sorted(expected - present)]
    # Whatever is in this directory gets published; nothing unreviewed may ride along.
    problems += [f"unexpected: {name}" for name in sorted(present - expected)]
    if problems:
        raise AssembleError("the bundles are not the expected set (" + "; ".join(problems) + ")")

    configured_key = None
    if not args.throwaway_keys:
        pubkey = repo.tauri_conf(root).get("plugins", {}).get("updater", {}).get("pubkey", "")
        try:
            configured_key = minisign.parse_public_key(str(pubkey))
        except minisign.MinisignError as err:
            raise AssembleError(f"plugins.updater.pubkey in {repo.TAURI_CONF}: {err}") from err

    platforms: dict[str, dict[str, str]] = {}
    for target, (package, keys) in packages.items():
        info = infos[target]
        if args.throwaway_keys:
            # A rehearsal may sign with a key made up for that one job; it says which.
            try:
                key = minisign.parse_public_key(str(info.get("updater_pubkey", "")))
            except minisign.MinisignError as err:
                raise AssembleError(f"{target}: updater_pubkey in its build-info: {err}") from err
        else:
            if info.get("signing") != "release":
                raise AssembleError(
                    f"{target} was built with a throwaway updater key; such a build can never "
                    f"update itself and must not be published"
                )
            key = configured_key
        signature_text = (directory / (package + ".sig")).read_text(encoding="utf-8").strip()
        try:
            signature = minisign.parse_signature(signature_text)
            minisign.verify_file(directory / package, signature, key)
        except minisign.MinisignError as err:
            raise AssembleError(f"{package}: {err}") from err
        signed_version = signature.trusted_field("version")
        # The app refuses an update whose manifest version is not the version that was signed.
        if signed_version is None:
            raise AssembleError(f"{package}: the signature does not record a version")
        if signed_version.removeprefix("v") != version:
            raise AssembleError(f"{package}: signed as version {signed_version}, released as {version}")
        entry = {
            "signature": signature_text,
            "url": f"https://github.com/{args.repo}/releases/download/{tag}/{package}",
        }
        for key_name in keys:
            platforms[key_name] = entry
        print(f"ok  {package}: signed by key {signature.key_id_hex} for version {signed_version}")

    for name in sorted(expected):
        if not re.fullmatch(r"[A-Za-z0-9._-]+", name):
            # GitHub rewrites other characters in asset names, and the URLs above would be wrong.
            raise AssembleError(f"{name!r} contains characters GitHub renames in release assets")

    release_url = f"https://github.com/{args.repo}/releases/tag/{tag}"
    changes = repo.changelog_section(repo.read_text(root, repo.CHANGELOG), version)
    now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
    manifest = {
        "version": version,
        "notes": changes or f"See {release_url}",
        "pub_date": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": platforms,
    }
    (directory / MANIFEST).write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

    for info_path in [p for p in directory.iterdir() if BUILD_INFO.fullmatch(p.name)]:
        info_path.unlink()

    sums = {name: sha256_of(directory / name) for name in sorted(expected | {MANIFEST})}
    (directory / CHECKSUMS).write_text(
        "".join(f"{digest}  {name}\n" for name, digest in sums.items()), encoding="utf-8"
    )

    notes = [changes] if changes else []
    notes += [
        "## Installing",
        "",
        f"- **macOS (Apple silicon)**: `{dmg}`",
        f"- **Windows 11 (x64)**: `{packages['x86_64-pc-windows-msvc'][0]}`",
        "",
        "The other files are for the in-app updater.",
        "",
        *_signing_notes(infos),
        "",
        f"`{CHECKSUMS}` lists the SHA-256 of every file: `shasum -a 256 -c {CHECKSUMS}` (macOS) "
        f"or `Get-FileHash <file>` (Windows). Updates installed from inside the app are checked "
        f"against the project's update signing key before they are applied.",
    ]
    (directory / NOTES).write_text("\n".join(notes) + "\n", encoding="utf-8")

    print(f"wrote {MANIFEST}, {CHECKSUMS}, {NOTES}")
    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as handle:
            handle.write(f"dmg_name={dmg}\n")
            handle.write(f"dmg_sha256={sums[dmg]}\n")
            # The cask explains Gatekeeper's refusal only for a build that is not notarized.
            notarized = infos.get("aarch64-apple-darwin", {}).get("notarized") is True
            handle.write(f"macos_notarized={'true' if notarized else 'false'}\n")
    return 0


def verify_upload(args: argparse.Namespace) -> int:
    directory: Path = args.dir
    release = json.loads(Path(args.assets_json).read_text(encoding="utf-8"))
    uploaded = {asset["name"]: asset for asset in release.get("assets", [])}
    local = {path.name: path for path in directory.iterdir() if path.is_file() and path.name != NOTES}

    problems = [f"not uploaded: {name}" for name in sorted(set(local) - set(uploaded))]
    problems += [f"not ours: {name}" for name in sorted(set(uploaded) - set(local))]
    for name in sorted(set(local) & set(uploaded)):
        asset = uploaded[name]
        if asset.get("state", "uploaded") != "uploaded":
            problems.append(f"{name}: upload state is {asset.get('state')}")
        elif asset.get("size") != local[name].stat().st_size:
            problems.append(f"{name}: {asset.get('size')} bytes on GitHub, {local[name].stat().st_size} here")
        elif str(asset.get("digest") or "").startswith("sha256:"):
            if asset["digest"] != "sha256:" + sha256_of(local[name]):
                problems.append(f"{name}: the content on GitHub differs from the file built here")
    if problems:
        raise AssembleError("the draft release is not complete (" + "; ".join(problems) + ")")
    print(f"the draft release holds all {len(local)} files, unchanged")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)

    build_parser = commands.add_parser("build", help="check the bundles and write the release files")
    build_parser.add_argument("--root", type=Path, default=repo.ROOT, help="repository root")
    build_parser.add_argument("--dir", type=Path, required=True, help="directory with the bundles")
    build_parser.add_argument("--tag", required=True, help="release tag, e.g. v0.2.0")
    build_parser.add_argument("--repo", required=True, help="owner/name the release is published to")
    build_parser.add_argument(
        "--throwaway-keys",
        action="store_true",
        help="rehearsal only: accept bundles signed with the throwaway key named in each build-info file",
    )
    build_parser.add_argument("--github-output", type=Path, default=os.environ.get("GITHUB_OUTPUT"))
    build_parser.set_defaults(run=build)

    verify_parser = commands.add_parser("verify-upload", help="compare a draft release with the files")
    verify_parser.add_argument("--dir", type=Path, required=True, help="directory that was uploaded")
    verify_parser.add_argument("--assets-json", required=True, help="the release as returned by the GitHub API")
    verify_parser.set_defaults(run=verify_upload)

    args = parser.parse_args(argv)
    try:
        return args.run(args)
    except (AssembleError, repo.RepoError, render_cask.CaskError) as err:
        print(f"::error::{err}")
        return 1


if __name__ == "__main__":
    sys.exit(main())
