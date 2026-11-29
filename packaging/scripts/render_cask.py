#!/usr/bin/env python3
"""Fill the Homebrew cask template for one release.

packaging/homebrew/Casks/lightning.rb is a template: the release job writes the version and
the SHA-256 of the published DMG into it and pushes the result to the tap repository. The
caveat that explains Gatekeeper's refusal is kept only for a build that is not notarized, so
that the cask never tells users to work around a check their build passes.

    python3 packaging/scripts/render_cask.py --version 0.2.0 --sha256 <64 hex> --output lightning.rb
    python3 packaging/scripts/render_cask.py --version 0.2.0 --sha256 <64 hex> --notarized
    python3 packaging/scripts/render_cask.py --version 0.2.0 --print-url     # where brew will download from
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import repo  # noqa: E402


class CaskError(Exception):
    pass


# The part of the caveats that only applies to a build Apple has not notarized. The marker
# lines never reach a rendered cask.
NOT_NOTARIZED = re.compile(
    r"^[ \t]*# not-notarized:begin\n(.*?)^[ \t]*# not-notarized:end\n", flags=re.S | re.M
)


def _check_version(version: str, allow_prerelease: bool = False) -> None:
    if not repo.is_semver(version):
        raise CaskError(f"version {version!r} is not MAJOR.MINOR.PATCH")
    if repo.is_prerelease(version) and not allow_prerelease:
        # `brew upgrade` would move every user of the tap onto it.
        raise CaskError(f"{version} is a pre-release: the tap only carries stable releases")


def render(template: str, version: str, sha256: str, notarized: bool = False) -> str:
    _check_version(version)
    if not re.fullmatch(r"[0-9a-f]{64}", sha256):
        raise CaskError("sha256 must be 64 lowercase hex digits")
    for placeholder in ("__VERSION__", "__SHA256__"):
        if template.count(placeholder) != 1:
            raise CaskError(f"the template must contain {placeholder} exactly once")
    if len(NOT_NOTARIZED.findall(template)) != 1 or template.count("not-notarized:") != 2:
        raise CaskError("the template must contain one `# not-notarized:begin` ... `# not-notarized:end` block")
    cask = NOT_NOTARIZED.sub(lambda block: "" if notarized else block.group(1), template)
    return cask.replace("__VERSION__", version).replace("__SHA256__", sha256)


def download_url(template: str, version: str, allow_prerelease: bool = False) -> str:
    """The URL Homebrew builds from the cask for this version, i.e. Ruby's interpolation of
    `#{version}` and `#{arch}` done by hand, so the release job can fetch it before the cask
    is pushed and prove it is not a 404."""
    _check_version(version, allow_prerelease)
    url = re.search(r'^\s*url\s+"([^"]+)"', template, flags=re.M)
    arch = re.search(r'^\s*arch\s+arm:\s+"([^"]+)"', template, flags=re.M)
    if not url or not arch:
        raise CaskError("the template has no `url \"...\"` or no `arch arm: \"...\"`")
    resolved = url.group(1).replace("#{version}", version).replace("#{arch}", arch.group(1))
    if "#{" in resolved:
        raise CaskError(f"the url uses an interpolation this script does not know: {resolved}")
    return resolved


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=repo.ROOT, help="repository root")
    parser.add_argument("--version", required=True, help="release version without the leading v")
    parser.add_argument("--sha256", help="SHA-256 of the DMG the cask downloads")
    parser.add_argument(
        "--notarized",
        action="store_true",
        help="the release is notarized by Apple: leave out the Gatekeeper caveat",
    )
    parser.add_argument("--output", type=Path, help="write the cask here (default: stdout)")
    parser.add_argument("--print-url", action="store_true", help="print the download URL and exit")
    args = parser.parse_args(argv)

    try:
        template = repo.read_text(args.root, repo.CASK_TEMPLATE)
        if args.print_url:
            print(download_url(template, args.version))
            return 0
        if not args.sha256:
            parser.error("--sha256 is required unless --print-url is given")
        cask = render(template, args.version, args.sha256, args.notarized)
    except (CaskError, repo.RepoError) as err:
        print(f"::error::{err}")
        return 1

    if args.output:
        args.output.write_text(cask, encoding="utf-8")
    else:
        sys.stdout.write(cask)
    return 0


if __name__ == "__main__":
    sys.exit(main())
