import tempfile
import unittest
from pathlib import Path

import support
from support import edit_json, make_tree, replace_in

import check_versions


def run(root: Path, *args: str) -> tuple[int, str]:
    return support.run_main(check_versions.main, "--root", str(root), *args)


class CheckVersionsTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = make_tree(Path(self._tmp.name))

    def assert_fails_naming(self, needle: str, *args: str) -> str:
        code, out = run(self.root, *args)
        self.assertEqual(code, 1, out)
        errors = [line for line in out.splitlines() if line.startswith("::error::")]
        self.assertTrue(any(needle in line for line in errors), f"{needle!r} not in {errors}")
        return out

    def test_a_tree_whose_sources_agree_passes(self) -> None:
        code, out = run(self.root)
        self.assertEqual(code, 0, out)
        self.assertIn("version 1.2.3: all sources agree", out)

    def test_a_bump_of_the_workspace_alone_is_caught_in_every_other_source(self) -> None:
        # The half-done bump: one manifest moved on, everything else still says 1.2.3.
        replace_in(self.root / "Cargo.toml", 'version = "1.2.3"', 'version = "1.3.0"')
        code, out = run(self.root)
        self.assertEqual(code, 1)
        for stale in (
            "apps/desktop/src-tauri/Cargo.toml is",
            "apps/desktop/src-tauri/tauri.conf.json is",
            "apps/desktop/package.json is",
            "apps/desktop/package-lock.json version is",
            'apps/desktop/package-lock.json packages[""] is',
            "Cargo.lock still records lightning-core 1.2.3, lightning-proto 1.2.3",
            "apps/desktop/src-tauri/Cargo.lock still records",
        ):
            self.assertIn(stale, out)

    def test_the_desktop_manifest_is_checked_on_its_own(self) -> None:
        # `grep -q PATTERN a b` passes when either file matches; each file must match.
        replace_in(self.root / "apps/desktop/src-tauri/Cargo.toml", 'version = "1.2.3"', 'version = "1.2.2"')
        self.assert_fails_naming("apps/desktop/src-tauri/Cargo.toml is '1.2.2'")

    def test_tauri_conf_version_is_checked(self) -> None:
        edit_json(self.root / "apps/desktop/src-tauri/tauri.conf.json", lambda conf: conf.update(version="1.2.2"))
        self.assert_fails_naming("apps/desktop/src-tauri/tauri.conf.json is '1.2.2'")

    def test_tauri_conf_may_leave_the_version_to_the_crate(self) -> None:
        edit_json(self.root / "apps/desktop/src-tauri/tauri.conf.json", lambda conf: conf.pop("version"))
        code, out = run(self.root)
        self.assertEqual(code, 0, out)
        self.assertIn("tauri.conf.json has none", out)

    def test_tauri_conf_may_point_at_package_json(self) -> None:
        conf = self.root / "apps/desktop/src-tauri/tauri.conf.json"
        edit_json(conf, lambda value: value.update(version="../package.json"))
        code, out = run(self.root)
        self.assertEqual(code, 0, out)
        edit_json(self.root / "apps/desktop/package.json", lambda value: value.update(version="9.9.9"))
        self.assert_fails_naming("apps/desktop/package.json (via tauri.conf.json) is '9.9.9'")

    def test_package_lock_is_checked(self) -> None:
        edit_json(self.root / "apps/desktop/package-lock.json", lambda lock: lock["packages"][""].update(version="1.0.0"))
        self.assert_fails_naming('apps/desktop/package-lock.json packages[""] is')

    def test_a_crate_with_its_own_version_is_checked(self) -> None:
        replace_in(self.root / "crates/lightning-core/Cargo.toml", "version.workspace = true", 'version = "0.9.0"')
        self.assert_fails_naming("crates/lightning-core/Cargo.toml is '0.9.0'")

    def test_a_hard_coded_user_agent_version_is_caught(self) -> None:
        source = self.root / "crates/lightning-core/src/lib.rs"
        support.write(source, 'const UA: &str = "Lightning-Telemetry/1.2.3";\n')
        code, out = run(self.root)
        self.assertEqual(code, 0, out)  # a literal that still agrees is tolerated, and listed
        self.assertIn("crates/lightning-core/src/lib.rs:1", out)
        support.write(source, 'const UA: &str = "Lightning/1.2.2";\n')
        self.assert_fails_naming("crates/lightning-core/src/lib.rs:1 hard-codes 'Lightning/1.2.2'")

    def test_the_tag_must_be_the_version(self) -> None:
        code, out = run(self.root, "--tag", "v1.2.3")
        self.assertEqual(code, 0, out)
        # The mistake the release guide invited: tagging a new number over unchanged manifests.
        self.assert_fails_naming("tag 'v2.0.0' does not match", "--tag", "v2.0.0")
        self.assert_fails_naming("tag '1.2.3' does not match", "--tag", "1.2.3")

    def test_a_release_needs_its_changelog_section(self) -> None:
        replace_in(self.root / "CHANGELOG.md", "## [1.2.3] - 2026-01-01", "## [1.2.2] - 2026-01-01")
        code, out = run(self.root)
        self.assertEqual(code, 0, out)  # only a release needs it
        self.assert_fails_naming("CHANGELOG.md has no `## [1.2.3]` section", "--tag", "v1.2.3")

    def test_versions_that_are_not_semver_are_refused(self) -> None:
        for bad in ("1.2", "v1.2.3", "1.2.3+build5", "01.2.3"):
            with self.subTest(bad):
                tmp = tempfile.TemporaryDirectory()
                self.addCleanup(tmp.cleanup)
                root = make_tree(Path(tmp.name), version=bad)
                code, out = run(root)
                self.assertEqual(code, 1, out)
                self.assertIn("is not MAJOR.MINOR.PATCH", out)

    def test_outputs_tell_a_prerelease_from_a_release(self) -> None:
        output = self.root / "out.txt"
        code, _ = run(self.root, "--github-output", str(output))
        self.assertEqual(code, 0)
        self.assertEqual(output.read_text(), "version=1.2.3\nprerelease=false\n")

        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = make_tree(Path(tmp.name), version="1.3.0-rc.1")
        output = root / "out.txt"
        code, out = run(root, "--tag", "v1.3.0-rc.1", "--github-output", str(output))
        self.assertEqual(code, 0, out)
        self.assertEqual(output.read_text(), "version=1.3.0-rc.1\nprerelease=true\n")

    def test_nothing_is_written_to_outputs_when_the_check_fails(self) -> None:
        output = self.root / "out.txt"
        code, _ = run(self.root, "--tag", "v9.9.9", "--github-output", str(output))
        self.assertEqual(code, 1)
        self.assertFalse(output.exists())

    def test_the_cask_url_must_follow_the_tag_and_bundle_naming(self) -> None:
        cask = self.root / "packaging/homebrew/Casks/lightning.rb"
        original = cask.read_text()
        for old, new in (
            ("/download/v#{version}/", "/download/#{version}/"),  # tags are v-prefixed
            ("Lightning_#{version}_#{arch}.dmg", "Lightning-#{version}.dmg"),  # not what the bundler writes
            ("acme/Lightning", "someone-else/Lightning"),  # another repository's releases
        ):
            with self.subTest(new):
                support.write(cask, original.replace(old, new))
                self.assert_fails_naming("packaging/homebrew/Casks/lightning.rb: url must be")
        support.write(cask, original.replace('version "__VERSION__"', 'version "1.2.3"'))
        self.assert_fails_naming('must contain `version "__VERSION__"` exactly once')

    def test_the_cask_names_the_apps_minimum_macos_the_way_homebrew_accepts(self) -> None:
        cask = self.root / "packaging/homebrew/Casks/lightning.rb"
        original = cask.read_text()
        for old, new, message in (
            ("depends_on macos: :ventura", 'depends_on macos: ">= :ventura"', "not a string comparison"),
            ("depends_on macos: :ventura\n", "", "needs exactly one `depends_on macos:"),
            ("depends_on macos: :ventura", "depends_on macos: :sonoma", "minimumSystemVersion 13.3 is :ventura"),
        ):
            with self.subTest(new):
                support.write(cask, original.replace(old, new))
                self.assert_fails_naming(message)

    def test_rust_version_must_be_the_pinned_toolchain(self) -> None:
        replace_in(self.root / "apps/desktop/src-tauri/Cargo.toml", 'rust-version = "1.96"', 'rust-version = "1.91"')
        self.assert_fails_naming("apps/desktop/src-tauri/Cargo.toml rust-version is '1.91', expected '1.96'")

    def test_the_toolchain_must_be_an_exact_release(self) -> None:
        replace_in(self.root / "rust-toolchain.toml", '"1.96.0"', '"stable"')
        self.assert_fails_naming("rust-toolchain.toml: channel is 'stable'")

    def test_a_missing_file_is_an_error_not_a_crash(self) -> None:
        (self.root / "apps/desktop/package.json").unlink()
        code, out = run(self.root)
        self.assertEqual(code, 1)
        self.assertIn("::error::apps/desktop/package.json is missing", out)


if __name__ == "__main__":
    unittest.main()
