"""A miniature checkout for the release-script tests.

The tests never touch the real repository's files: each one builds a small tree in a
temporary directory that has every file the scripts read, in the shape the real ones have,
and then breaks exactly one thing.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import sys
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))

FIXTURES = Path(__file__).resolve().parent / "fixtures"
MINISIGN = FIXTURES / "minisign"
# A key pair made with `tauri signer generate` for these tests only. The private half was
# deleted once the signatures below were made.
FIXTURE_PUBKEY = (MINISIGN / "pubkey.txt").read_text().strip()

CASK = '''cask "lightning" do
  arch arm: "aarch64"

  version "__VERSION__"
  sha256 "__SHA256__"

  url "https://github.com/acme/Lightning/releases/download/v#{version}/Lightning_#{version}_#{arch}.dmg"
  name "Lightning"

  depends_on macos: :ventura

  app "Lightning.app"

  caveats <<~EOS
    # not-notarized:begin
    Not notarized: macOS refuses the first launch.

    # not-notarized:end
    Uninstalling keeps your settings.
  EOS
end
'''

CRATES = ("lightning-proto", "lightning-core")


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def make_tree(root: Path, version: str = "1.2.3", pubkey: str = "REPLACE_WITH_TAURI_ED25519_PUBLIC_KEY") -> Path:
    members = ", ".join(f'"crates/{name}"' for name in CRATES)
    write(
        root / "Cargo.toml",
        f"""[workspace]
members = [{members}]

[workspace.package]
version = "{version}"
rust-version = "1.96"
repository = "https://github.com/acme/Lightning"
""",
    )
    for name in CRATES:
        write(
            root / f"crates/{name}/Cargo.toml",
            f'[package]\nname = "{name}"\nversion.workspace = true\n',
        )
        write(root / f"crates/{name}/src/lib.rs", "pub fn nothing() {}\n")
    locked = "".join(f'[[package]]\nname = "{name}"\nversion = "{version}"\n\n' for name in CRATES)
    write(root / "Cargo.lock", "version = 4\n\n" + locked + '[[package]]\nname = "serde"\nversion = "1.0.0"\n')
    write(
        root / "apps/desktop/src-tauri/Cargo.toml",
        f'[package]\nname = "lightning-desktop"\nversion = "{version}"\nrust-version = "1.96"\n',
    )
    write(
        root / "apps/desktop/src-tauri/Cargo.lock",
        "version = 4\n\n" + locked + f'[[package]]\nname = "lightning-desktop"\nversion = "{version}"\n',
    )
    write(root / "apps/desktop/src-tauri/src/lib.rs", "pub fn run() {}\n")
    write_json(
        root / "apps/desktop/src-tauri/tauri.conf.json",
        {
            "productName": "Lightning",
            "version": version,
            "bundle": {"createUpdaterArtifacts": True, "macOS": {"minimumSystemVersion": "13.3"}},
            "plugins": {
                "updater": {
                    "pubkey": pubkey,
                    "endpoints": ["https://github.com/acme/Lightning/releases/latest/download/latest.json"],
                }
            },
        },
    )
    write_json(root / "apps/desktop/package.json", {"name": "ui", "version": version})
    write_json(
        root / "apps/desktop/package-lock.json",
        {"name": "ui", "version": version, "packages": {"": {"name": "ui", "version": version}}},
    )
    write(root / "rust-toolchain.toml", '[toolchain]\nchannel = "1.96.0"\n')
    write(root / "packaging/homebrew/Casks/lightning.rb", CASK)
    write(
        root / "CHANGELOG.md",
        f"# Changelog\n\n## [Unreleased]\n\n## [{version}] - 2026-01-01\n\n### Added\n\n- First release.\n\n"
        "## [0.0.9] - 2025-01-01\n\n- Older.\n\n[Unreleased]: https://example.invalid\n",
    )
    return root


def write_json(path: Path, value: dict) -> None:
    write(path, json.dumps(value, indent=2) + "\n")


def edit_json(path: Path, change) -> None:
    value = json.loads(path.read_text(encoding="utf-8"))
    change(value)
    write_json(path, value)


def replace_in(path: Path, old: str, new: str) -> None:
    text = path.read_text(encoding="utf-8")
    assert old in text, f"{old!r} not in {path}"
    write(path, text.replace(old, new))


def run_main(main, *args: str) -> tuple[int, str]:
    """Runs a script's main() and returns (exit code, everything it printed).

    $GITHUB_OUTPUT is hidden: under GitHub Actions it is set, and a script under test must
    not write its outputs into the step that runs the tests.
    """
    out = io.StringIO()
    environment = {k: v for k, v in os.environ.items() if k != "GITHUB_OUTPUT"}
    with (
        mock.patch.dict(os.environ, environment, clear=True),
        contextlib.redirect_stdout(out),
        contextlib.redirect_stderr(out),
    ):
        try:
            code = main(list(args))
        except SystemExit as exit_request:  # argparse errors
            code = exit_request.code if isinstance(exit_request.code, int) else 2
    return code, out.getvalue()
