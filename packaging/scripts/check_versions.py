#!/usr/bin/env python3
"""Fail unless every copy of the app version agrees (and, with --tag, equals the tag).

The version lives in several files that different tools read: Cargo (core, CLI, diagnostics,
the version the UI shows), tauri.conf.json (bundle file names and the version the updater
manifest announces), package.json, the lock files, and the Homebrew cask, which builds its
download URL from the tag. Nothing ties them together, so a release tagged without bumping one
of them ships an updater manifest that no client accepts or a cask whose URL is a 404.

CI runs this on every change; the release job runs it with the tag before anything is built.

    python3 packaging/scripts/check_versions.py              # do the files agree?
    python3 packaging/scripts/check_versions.py --tag v0.2.0 # ...and are they this release?
"""

from __future__ import annotations

import argparse
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import render_cask  # noqa: E402
import repo  # noqa: E402

# A product token with a literal version, e.g. the User-Agent "Lightning/0.1.0". Such a copy is
# invisible to every other check here; `concat!("Lightning/", env!("CARGO_PKG_VERSION"))` has none.
_USER_AGENT_LITERAL = re.compile(r"Lightning(?:-[A-Za-z]+)*/(\d+\.\d+\.\d+[0-9A-Za-z.+-]*)")
_RUST_SOURCE_DIRS = ("crates", "apps/desktop/src-tauri/src")


class Report:
    def __init__(self) -> None:
        self.rows: list[tuple[str, str]] = []
        self.errors: list[str] = []

    def source(self, where: str, value: object, expected: str) -> None:
        self.rows.append((where, str(value)))
        if value != expected:
            self.errors.append(f"{where} is {value!r}, expected {expected!r}")

    def error(self, message: str) -> None:
        self.errors.append(message)


def _member_names(root: Path, report: Report, version: str) -> list[str]:
    names = []
    for member in repo.workspace_members(root):
        manifest = f"{member}/Cargo.toml"
        package = repo.read_toml(root, manifest).get("package", {})
        names.append(str(package.get("name")))
        declared = package.get("version")
        # `version.workspace = true` cannot drift; a literal can.
        if declared != {"workspace": True}:
            report.source(manifest, declared, version)
    return names


def _check_lock(root: Path, report: Report, lock: str, names: set[str], version: str) -> None:
    packages = repo.read_toml(root, lock).get("package", [])
    found = {p.get("name"): p.get("version") for p in packages if p.get("name") in names}
    stale = sorted(f"{name} {value}" for name, value in found.items() if value != version)
    report.rows.append((lock, version if not stale else ", ".join(stale)))
    if stale:
        report.error(
            f"{lock} still records {', '.join(stale)}: run `cargo update --workspace` "
            f"(or any cargo build without --locked) in its directory and commit the lock file"
        )
    missing = sorted(names - set(found))
    if missing:
        report.error(f"{lock} has no entry for {', '.join(missing)}")


def _check_literals(root: Path, report: Report, version: str) -> None:
    for directory in _RUST_SOURCE_DIRS:
        base = root / directory
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*.rs")):
            if "target" in path.relative_to(root).parts:
                continue
            text = path.read_text(encoding="utf-8", errors="replace")
            for number, line in enumerate(text.splitlines(), start=1):
                for match in _USER_AGENT_LITERAL.finditer(line):
                    where = f"{path.relative_to(root).as_posix()}:{number}"
                    report.rows.append((where, match.group(1)))
                    if match.group(1) != version:
                        report.error(
                            f"{where} hard-codes {match.group(0)!r}, expected version {version!r} "
                            f"(build the string from env!(\"CARGO_PKG_VERSION\") so it cannot drift)"
                        )


def _check_toolchain(root: Path, report: Report) -> None:
    channel = repo.read_toml(root, repo.TOOLCHAIN).get("toolchain", {}).get("channel")
    match = re.fullmatch(r"(\d+\.\d+)\.\d+", str(channel))
    if not match:
        report.error(
            f"{repo.TOOLCHAIN}: channel is {channel!r}; pin an exact release such as \"1.96.0\" "
            f"(a floating channel changes the compiler without a commit)"
        )
        return
    minor = match.group(1)
    report.rows.append((f"{repo.TOOLCHAIN} channel", str(channel)))
    # rust-version is a promise that this compiler is enough. The pinned toolchain is the only
    # one CI builds with, so that is the only minor the promise can name.
    report.source(
        f"{repo.WORKSPACE_MANIFEST} rust-version", repo.workspace_package(root).get("rust-version"), minor
    )
    report.source(
        f"{repo.DESKTOP_MANIFEST} rust-version", repo.desktop_package(root).get("rust-version"), minor
    )


def _check_cask(root: Path, report: Report) -> None:
    cask = repo.read_text(root, repo.CASK_TEMPLATE)
    for placeholder in ('version "__VERSION__"', 'sha256 "__SHA256__"'):
        if cask.count(placeholder) != 1:
            report.error(f"{repo.CASK_TEMPLATE} must contain `{placeholder}` exactly once")
    try:
        # The release job renders the template after the release is public; a template it
        # cannot render must be found here instead.
        render_cask.render(cask, "0.0.0", "0" * 64)
    except render_cask.CaskError as err:
        report.error(f"{repo.CASK_TEMPLATE}: {err}")
    # The cask rebuilds the download URL from the version: tag `v<version>`, and the DMG name the
    # Tauri bundler writes, `<productName>_<version>_<arch>.dmg`.
    slug = repo.repository_slug(root)
    expected = (
        f"https://github.com/{slug}/releases/download/v#{{version}}/"
        f"{repo.product_name(root)}_#{{version}}_#{{arch}}.dmg"
    )
    urls = re.findall(r'^\s*url\s+"([^"]+)"', cask, flags=re.M)
    report.rows.append((f"{repo.CASK_TEMPLATE} url", urls[0] if urls else "(none)"))
    if len(urls) != 1 or urls[0].lower() != expected.lower():
        report.error(f"{repo.CASK_TEMPLATE}: url must be \"{expected}\"")
    _check_cask_minimum_macos(root, report, cask)
    if not re.search(r'^\s*arch\s+arm:\s+"aarch64"', cask, flags=re.M):
        report.error(
            f"{repo.CASK_TEMPLATE}: `arch arm: \"aarch64\"` is missing "
            f"(#{{arch}} must be the architecture name in the DMG file name)"
        )


# Homebrew names macOS releases; tauri.conf.json gives the minimum as a version number. A
# minor version (13.3) has no name of its own: the cask names its release and macOS enforces
# the rest from the app's LSMinimumSystemVersion.
_MACOS_RELEASE_NAMES = {
    "11": "big_sur",
    "12": "monterey",
    "13": "ventura",
    "14": "sonoma",
    "15": "sequoia",
    "26": "tahoe",
}


def _check_cask_minimum_macos(root: Path, report: Report, cask: str) -> None:
    # Homebrew deprecates the string form (`">= :ventura"`) and will reject it; a bare release
    # name means "this or newer". The minimum must be the one the app is built for, or brew
    # installs an app that macOS refuses to start (or refuses a Mac the app supports).
    declared = re.findall(r"^\s*depends_on\s+macos:\s*(.+?)\s*$", cask, flags=re.M)
    if len(declared) != 1 or not re.fullmatch(r":[a-z_]+", declared[0]):
        report.error(
            f"{repo.CASK_TEMPLATE}: needs exactly one `depends_on macos: :<release>` "
            f"(a bare release name such as :ventura, not a string comparison)"
        )
        return
    minimum = repo.tauri_conf(root).get("bundle", {}).get("macOS", {}).get("minimumSystemVersion")
    if minimum is None:
        return
    expected = _MACOS_RELEASE_NAMES.get(str(minimum).split(".")[0])
    report.rows.append((f"{repo.CASK_TEMPLATE} depends_on macos", f"{declared[0]} (app minimum {minimum})"))
    if expected is None:
        report.error(f"{repo.TAURI_CONF}: minimumSystemVersion {minimum!r} has no Homebrew release name here")
    elif declared[0] != f":{expected}":
        report.error(
            f"{repo.CASK_TEMPLATE}: depends_on macos is {declared[0]}, but the app's "
            f"minimumSystemVersion {minimum} is :{expected}"
        )


def check(root: Path, tag: str | None) -> tuple[Report, str]:
    report = Report()
    version = str(repo.workspace_package(root).get("version"))
    report.rows.append((f"{repo.WORKSPACE_MANIFEST} [workspace.package]", version))
    if not repo.is_semver(version):
        report.error(
            f"{repo.WORKSPACE_MANIFEST}: version {version!r} is not MAJOR.MINOR.PATCH[-prerelease]"
        )

    members = _member_names(root, report, version)
    desktop = repo.desktop_package(root)
    report.source(repo.DESKTOP_MANIFEST, desktop.get("version"), version)
    tauri_value, tauri_where = repo.tauri_version(root)
    report.source(tauri_where, tauri_value, version)
    report.source(repo.PACKAGE_JSON, repo.read_json(root, repo.PACKAGE_JSON).get("version"), version)
    lock = repo.read_json(root, repo.PACKAGE_LOCK)
    report.source(f"{repo.PACKAGE_LOCK} version", lock.get("version"), version)
    report.source(
        f"{repo.PACKAGE_LOCK} packages[\"\"]", lock.get("packages", {}).get("", {}).get("version"), version
    )

    _check_lock(root, report, repo.WORKSPACE_LOCK, set(members), version)
    # The desktop crate has its own lock file; it records itself and the path crates it uses.
    desktop_deps = set(desktop_lock_names(root, members)) | {str(desktop.get("name"))}
    _check_lock(root, report, repo.DESKTOP_LOCK, desktop_deps, version)

    _check_literals(root, report, version)
    _check_toolchain(root, report)
    _check_cask(root, report)

    if tag is not None:
        report.rows.append(("tag", tag))
        if tag != f"v{version}":
            report.error(
                f"tag {tag!r} does not match the version in the tree: expected 'v{version}'. "
                f"Bump every file listed above to the release version first, then tag that commit"
            )
        changelog = repo.read_text(root, repo.CHANGELOG)
        if repo.changelog_section(changelog, version) is None:
            report.error(
                f"{repo.CHANGELOG} has no `## [{version}]` section: the release notes and the "
                f"text the in-app updater shows are taken from it"
            )
    return report, version


def desktop_lock_names(root: Path, members: list[str]) -> list[str]:
    """Workspace crates the desktop crate depends on directly or through one another."""
    packages = repo.read_toml(root, repo.DESKTOP_LOCK).get("package", [])
    locked = {p.get("name") for p in packages}
    return [name for name in members if name in locked]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=repo.ROOT, help="repository root")
    parser.add_argument("--tag", help="release tag to compare with, e.g. v0.2.0")
    parser.add_argument(
        "--github-output",
        type=Path,
        default=os.environ.get("GITHUB_OUTPUT"),
        help="append version= and prerelease= to this file (defaults to $GITHUB_OUTPUT)",
    )
    args = parser.parse_args(argv)

    try:
        report, version = check(args.root, args.tag)
    except repo.RepoError as err:
        print(f"::error::{err}")
        return 1

    width = max(len(where) for where, _ in report.rows)
    for where, value in report.rows:
        print(f"  {where.ljust(width)}  {value}")
    if report.errors:
        print()
        for message in report.errors:
            print(f"::error::{message}")
        return 1

    print(f"\nversion {version}: all sources agree")
    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as handle:
            handle.write(f"version={version}\n")
            handle.write(f"prerelease={'true' if repo.is_prerelease(version) else 'false'}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
