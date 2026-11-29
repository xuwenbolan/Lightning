"""What the release tooling reads from the checkout: every copy of the version, the product
name, and the repository the app is released from.

Kept in one place so that the version check, the updater check, the cask renderer and the
release assembler cannot disagree about where a value comes from.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

if sys.version_info < (3, 11):  # tomllib
    sys.exit("the release scripts need Python 3.11 or newer")

import tomllib

ROOT = Path(__file__).resolve().parents[2]

WORKSPACE_MANIFEST = "Cargo.toml"
WORKSPACE_LOCK = "Cargo.lock"
DESKTOP_DIR = "apps/desktop"
DESKTOP_MANIFEST = "apps/desktop/src-tauri/Cargo.toml"
DESKTOP_LOCK = "apps/desktop/src-tauri/Cargo.lock"
TAURI_CONF = "apps/desktop/src-tauri/tauri.conf.json"
PACKAGE_JSON = "apps/desktop/package.json"
PACKAGE_LOCK = "apps/desktop/package-lock.json"
TOOLCHAIN = "rust-toolchain.toml"
CASK_TEMPLATE = "packaging/homebrew/Casks/lightning.rb"
CHANGELOG = "CHANGELOG.md"

# MAJOR.MINOR.PATCH with an optional pre-release part. Build metadata (`+...`) is refused on
# purpose: the version ends up in file names and URLs.
SEMVER = re.compile(
    r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?"
)


class RepoError(Exception):
    """A file the release tooling depends on is missing or not in the expected shape."""


def is_semver(version: str) -> bool:
    return SEMVER.fullmatch(version) is not None


def is_prerelease(version: str) -> bool:
    match = SEMVER.fullmatch(version)
    return bool(match and match.group(4))


def read_toml(root: Path, relative: str) -> dict:
    try:
        return tomllib.loads((root / relative).read_text(encoding="utf-8"))
    except FileNotFoundError as err:
        raise RepoError(f"{relative} is missing") from err
    except tomllib.TOMLDecodeError as err:
        raise RepoError(f"{relative} is not valid TOML: {err}") from err


def read_json(root: Path, relative: str) -> dict:
    try:
        value = json.loads((root / relative).read_text(encoding="utf-8"))
    except FileNotFoundError as err:
        raise RepoError(f"{relative} is missing") from err
    except json.JSONDecodeError as err:
        raise RepoError(f"{relative} is not valid JSON: {err}") from err
    if not isinstance(value, dict):
        raise RepoError(f"{relative} is not a JSON object")
    return value


def read_text(root: Path, relative: str) -> str:
    try:
        return (root / relative).read_text(encoding="utf-8")
    except FileNotFoundError as err:
        raise RepoError(f"{relative} is missing") from err


def workspace_package(root: Path) -> dict:
    package = read_toml(root, WORKSPACE_MANIFEST).get("workspace", {}).get("package")
    if not isinstance(package, dict):
        raise RepoError(f"{WORKSPACE_MANIFEST} has no [workspace.package]")
    return package


def workspace_members(root: Path) -> list[str]:
    return list(read_toml(root, WORKSPACE_MANIFEST).get("workspace", {}).get("members", []))


def desktop_package(root: Path) -> dict:
    package = read_toml(root, DESKTOP_MANIFEST).get("package")
    if not isinstance(package, dict):
        raise RepoError(f"{DESKTOP_MANIFEST} has no [package]")
    return package


def tauri_conf(root: Path) -> dict:
    return read_json(root, TAURI_CONF)


def tauri_version(root: Path) -> tuple[str, str]:
    """The version Tauri builds with, and where it comes from.

    tauri.conf.json may state it, point at a JSON file that has it (`"../package.json"`), or
    leave it out, in which case the Tauri CLI takes the version of the crate.
    """
    value = tauri_conf(root).get("version")
    if value is None:
        return str(desktop_package(root).get("version")), f"{DESKTOP_MANIFEST} (tauri.conf.json has none)"
    if not isinstance(value, str):
        raise RepoError(f"{TAURI_CONF}: \"version\" is not a string")
    if value.endswith(".json"):
        target = (root / TAURI_CONF).parent / value
        try:
            relative = target.resolve().relative_to(root.resolve()).as_posix()
        except ValueError as err:
            raise RepoError(f"{TAURI_CONF}: \"version\" points outside the repository") from err
        return str(read_json(root, relative).get("version")), f"{relative} (via tauri.conf.json)"
    return value, TAURI_CONF


def product_name(root: Path) -> str:
    name = tauri_conf(root).get("productName")
    if not isinstance(name, str) or not name:
        raise RepoError(f"{TAURI_CONF} has no productName")
    return name


def repository_slug(root: Path) -> str:
    """`owner/name` of the GitHub repository in [workspace.package].repository."""
    url = workspace_package(root).get("repository", "")
    match = re.fullmatch(r"https://github\.com/([^/\s]+/[^/\s]+?)(?:\.git)?/?", str(url))
    if not match:
        raise RepoError(f"{WORKSPACE_MANIFEST}: repository is not a https://github.com/<owner>/<name> URL")
    return match.group(1)


def same_slug(left: str, right: str) -> bool:
    # GitHub owner and repository names are case-insensitive.
    return left.lower() == right.lower()


def changelog_section(text: str, version: str) -> str | None:
    """The body under `## [version]` in CHANGELOG.md, or None when there is no such heading."""
    lines = text.splitlines()
    heading = re.compile(r"##\s+\[?v?" + re.escape(version) + r"\]?(?:\s|$)")
    for index, line in enumerate(lines):
        if heading.match(line):
            body: list[str] = []
            for following in lines[index + 1 :]:
                # The next release heading, or the link definitions at the foot of the file.
                if re.match(r"##\s", following) or re.match(r"\[[^\]]+\]:\s", following):
                    break
                body.append(following)
            return "\n".join(body).strip()
    return None
