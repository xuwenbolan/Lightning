import hashlib
import json
import shutil
import tempfile
import unittest
from pathlib import Path

import support
from support import FIXTURE_PUBKEY, MINISIGN, make_tree, write_json

import assemble_release

WINDOWS = "x86_64-pc-windows-msvc"
MACOS = "aarch64-apple-darwin"
EXE = "Lightning_1.2.3_x64-setup.exe"
APP = "Lightning_aarch64.app.tar.gz"
DMG = "Lightning_1.2.3_aarch64.dmg"


def make_bundles(directory: Path, signature: str = "sample.v1.2.3.sig") -> Path:
    """What the two build jobs hand over for version 1.2.3. The fixture signature covers the
    content of sample.bin whatever the file is called, so it stands in for both packages."""
    directory.mkdir(parents=True, exist_ok=True)
    for package in (EXE, APP):
        shutil.copy(MINISIGN / "sample.bin", directory / package)
        shutil.copy(MINISIGN / signature, directory / (package + ".sig"))
    (directory / DMG).write_bytes(b"not really a disk image")
    write_json(directory / f"build-info-{WINDOWS}.json", {"target": WINDOWS, "signing": "release", "authenticode": False})
    write_json(
        directory / f"build-info-{MACOS}.json",
        {"target": MACOS, "signing": "release", "macos_signing": "adhoc", "notarized": False},
    )
    return directory


class AssembleReleaseTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        base = Path(self._tmp.name)
        self.root = make_tree(base / "repo", pubkey=FIXTURE_PUBKEY)
        self.dist = make_bundles(base / "dist")

    def build(self, *extra: str) -> tuple[int, str]:
        return support.run_main(
            assemble_release.main,
            "build", "--root", str(self.root), "--dir", str(self.dist),
            "--tag", "v1.2.3", "--repo", "acme/Lightning", *extra,
        )

    def assert_refused(self, needle: str, *extra: str) -> None:
        code, out = self.build(*extra)
        self.assertEqual(code, 1, out)
        self.assertIn(needle, out)
        # A refused release leaves nothing behind that could be published by mistake.
        self.assertFalse((self.dist / "latest.json").exists())

    def test_a_complete_set_becomes_a_release(self) -> None:
        output = Path(self._tmp.name) / "out.txt"
        code, out = self.build("--github-output", str(output))
        self.assertEqual(code, 0, out)

        manifest = json.loads((self.dist / "latest.json").read_text())
        self.assertEqual(manifest["version"], "1.2.3")
        self.assertRegex(manifest["pub_date"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertIn("First release.", manifest["notes"])
        # Both platforms, under the key each updater version looks up.
        self.assertEqual(
            sorted(manifest["platforms"]),
            ["darwin-aarch64", "darwin-aarch64-app", "windows-x86_64", "windows-x86_64-nsis"],
        )
        signature = (MINISIGN / "sample.v1.2.3.sig").read_text().strip()
        self.assertEqual(
            manifest["platforms"]["windows-x86_64"],
            {"signature": signature, "url": f"https://github.com/acme/Lightning/releases/download/v1.2.3/{EXE}"},
        )
        self.assertEqual(
            manifest["platforms"]["darwin-aarch64"]["url"],
            f"https://github.com/acme/Lightning/releases/download/v1.2.3/{APP}",
        )

        sums = dict(reversed(line.split("  ")) for line in (self.dist / "SHA256SUMS.txt").read_text().splitlines())
        self.assertEqual(sorted(sums), sorted([EXE, EXE + ".sig", APP, APP + ".sig", DMG, "latest.json"]))
        for name, digest in sums.items():
            self.assertEqual(digest, hashlib.sha256((self.dist / name).read_bytes()).hexdigest())
        self.assertEqual(
            output.read_text(),
            f"dmg_name={DMG}\ndmg_sha256={hashlib.sha256(b'not really a disk image').hexdigest()}\n"
            "macos_notarized=false\n",
        )

        notes = (self.dist / "release-notes.md").read_text()
        self.assertIn("First release.", notes)
        self.assertNotIn("Older.", notes)
        self.assertIn("not notarized by Apple", notes)
        self.assertIn("not Authenticode-signed", notes)
        # The per-job descriptions are input, not something to publish.
        self.assertEqual(list(self.dist.glob("build-info-*.json")), [])

    def test_notes_say_signed_only_when_the_builds_were(self) -> None:
        write_json(self.dist / f"build-info-{WINDOWS}.json", {"target": WINDOWS, "signing": "release", "authenticode": True})
        write_json(
            self.dist / f"build-info-{MACOS}.json",
            {"target": MACOS, "signing": "release", "macos_signing": "certificate", "notarized": True},
        )
        output = Path(self._tmp.name) / "out.txt"
        code, out = self.build("--github-output", str(output))
        self.assertEqual(code, 0, out)
        self.assertIn("macos_notarized=true\n", output.read_text())
        notes = (self.dist / "release-notes.md").read_text()
        self.assertIn("notarized by Apple.", notes)
        self.assertIn("carries an Authenticode signature", notes)
        self.assertNotIn("not notarized", notes)

    def test_a_missing_platform_is_refused(self) -> None:
        (self.dist / APP).unlink()
        (self.dist / (APP + ".sig")).unlink()
        self.assert_refused(f"missing: {APP}")

    def test_a_missing_build_job_is_refused(self) -> None:
        (self.dist / f"build-info-{MACOS}.json").unlink()
        self.assert_refused(f"no build-info file from the build of {MACOS}")

    def test_files_nobody_expected_are_refused(self) -> None:
        (self.dist / "Lightning_1.2.2_x64-setup.exe").write_bytes(b"left over from another build")
        self.assert_refused("unexpected: Lightning_1.2.2_x64-setup.exe")

    def test_a_package_changed_after_signing_is_refused(self) -> None:
        with (self.dist / EXE).open("ab") as handle:
            handle.write(b"x")
        self.assert_refused(f"{EXE}: the signature does not match the file")

    def test_a_package_signed_with_another_key_is_refused(self) -> None:
        # The secret in the release job is not the private half of the key the app ships with.
        shutil.copy(MINISIGN / "sample.otherkey.sig", self.dist / (APP + ".sig"))
        self.assert_refused(f"{APP}: signed with key FCEE62342D10EE5F, but the app trusts key 8B273A9F0B1CFD51")

    def test_a_signature_without_a_version_is_refused(self) -> None:
        shutil.copy(MINISIGN / "sample.noversion.sig", self.dist / (EXE + ".sig"))
        self.assert_refused(f"{EXE}: the signature does not record a version")

    def test_a_package_signed_as_another_version_is_refused(self) -> None:
        base = Path(self._tmp.name)
        self.root = make_tree(base / "repo-next", version="1.2.4", pubkey=FIXTURE_PUBKEY)
        for old, new in ((EXE, "Lightning_1.2.4_x64-setup.exe"), (DMG, "Lightning_1.2.4_aarch64.dmg")):
            (self.dist / old).rename(self.dist / new)
        (self.dist / (EXE + ".sig")).rename(self.dist / "Lightning_1.2.4_x64-setup.exe.sig")
        code, out = support.run_main(
            assemble_release.main,
            "build", "--root", str(self.root), "--dir", str(self.dist), "--tag", "v1.2.4", "--repo", "acme/Lightning",
        )
        self.assertEqual(code, 1, out)
        self.assertIn("signed as version 1.2.3, released as 1.2.4", out)

    def test_the_tag_must_be_the_version_in_the_tree(self) -> None:
        code, out = support.run_main(
            assemble_release.main,
            "build", "--root", str(self.root), "--dir", str(self.dist), "--tag", "v2.0.0", "--repo", "acme/Lightning",
        )
        self.assertEqual(code, 1, out)
        self.assertIn("tag v2.0.0 does not match the version in the tree (1.2.3)", out)

    def test_a_throwaway_key_build_cannot_be_published(self) -> None:
        write_json(
            self.dist / f"build-info-{WINDOWS}.json",
            {"target": WINDOWS, "signing": "throwaway", "updater_pubkey": FIXTURE_PUBKEY, "authenticode": False},
        )
        self.assert_refused(f"{WINDOWS} was built with a throwaway updater key")

    def test_a_placeholder_key_cannot_be_published(self) -> None:
        self.root = make_tree(Path(self._tmp.name) / "repo-placeholder")
        self.assert_refused("plugins.updater.pubkey in apps/desktop/src-tauri/tauri.conf.json")

    def test_a_rehearsal_checks_each_job_against_its_own_throwaway_key(self) -> None:
        self.root = make_tree(Path(self._tmp.name) / "repo-placeholder")  # no real key in the tree
        for target in (WINDOWS, MACOS):
            write_json(
                self.dist / f"build-info-{target}.json",
                {"target": target, "signing": "throwaway", "updater_pubkey": FIXTURE_PUBKEY},
            )
        code, out = self.build("--throwaway-keys")
        self.assertEqual(code, 0, out)
        self.assertTrue((self.dist / "latest.json").exists())

        # ...and still notices a job that signed with something else.
        self.dist = make_bundles(Path(self._tmp.name) / "dist-again")
        for target in (WINDOWS, MACOS):
            write_json(
                self.dist / f"build-info-{target}.json",
                {"target": target, "signing": "throwaway", "updater_pubkey": FIXTURE_PUBKEY},
            )
        shutil.copy(MINISIGN / "sample.otherkey.sig", self.dist / (EXE + ".sig"))
        self.assert_refused("signed with key FCEE62342D10EE5F", "--throwaway-keys")

    def test_a_prerelease_is_assembled_too(self) -> None:
        base = Path(self._tmp.name)
        self.root = make_tree(base / "repo-rc", version="1.3.0-rc.1", pubkey=FIXTURE_PUBKEY)
        code, out = support.run_main(
            assemble_release.main,
            "build", "--root", str(self.root), "--dir", str(self.dist), "--tag", "v1.3.0-rc.1", "--repo", "acme/Lightning",
        )
        # The bundles in dist are 1.2.3: the point is that the pre-release version itself is
        # accepted and the mismatch is what gets reported.
        self.assertEqual(code, 1, out)
        self.assertIn("missing: Lightning_1.3.0-rc.1_aarch64.dmg", out)


class VerifyUploadTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        base = Path(self._tmp.name)
        self.dist = base / "dist"
        self.dist.mkdir()
        (self.dist / "a.exe").write_bytes(b"installer")
        (self.dist / "latest.json").write_text("{}")
        (self.dist / "release-notes.md").write_text("notes are the release body, not an asset")
        self.release = base / "release.json"

    def assets(self) -> list[dict]:
        return [
            {
                "name": path.name,
                "state": "uploaded",
                "size": path.stat().st_size,
                "digest": "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest(),
            }
            for path in sorted(self.dist.iterdir())
            if path.name != "release-notes.md"
        ]

    def verify(self, assets: list[dict]) -> tuple[int, str]:
        write_json(self.release, {"draft": True, "assets": assets})
        return support.run_main(
            assemble_release.main, "verify-upload", "--dir", str(self.dist), "--assets-json", str(self.release)
        )

    def test_a_complete_draft_passes(self) -> None:
        code, out = self.verify(self.assets())
        self.assertEqual(code, 0, out)

    def test_a_draft_without_digests_is_compared_by_size(self) -> None:
        assets = self.assets()
        for asset in assets:
            asset["digest"] = None
        self.assertEqual(self.verify(assets)[0], 0)
        assets[0]["size"] += 1
        code, out = self.verify(assets)
        self.assertEqual(code, 1)
        self.assertIn("a.exe: 10 bytes on GitHub, 9 here", out)

    def test_an_asset_that_did_not_arrive_fails(self) -> None:
        code, out = self.verify(self.assets()[:1])
        self.assertEqual(code, 1)
        self.assertIn("not uploaded: latest.json", out)

    def test_an_interrupted_upload_fails(self) -> None:
        assets = self.assets()
        assets[0]["state"] = "starter"
        code, out = self.verify(assets)
        self.assertEqual(code, 1)
        self.assertIn("a.exe: upload state is starter", out)

    def test_different_content_fails(self) -> None:
        assets = self.assets()
        assets[0]["digest"] = "sha256:" + "0" * 64
        code, out = self.verify(assets)
        self.assertEqual(code, 1)
        self.assertIn("a.exe: the content on GitHub differs", out)

    def test_an_asset_from_somewhere_else_fails(self) -> None:
        code, out = self.verify(self.assets() + [{"name": "stale.dmg", "state": "uploaded", "size": 1}])
        self.assertEqual(code, 1)
        self.assertIn("not ours: stale.dmg", out)


if __name__ == "__main__":
    unittest.main()
