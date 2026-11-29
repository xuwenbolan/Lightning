import re
import tempfile
import unittest
from pathlib import Path

import support
from support import make_tree

import render_cask
import repo

SHA = "ab" * 32


class RenderCaskTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = make_tree(Path(self._tmp.name))

    def run_script(self, *args: str) -> tuple[int, str]:
        return support.run_main(render_cask.main, "--root", str(self.root), *args)

    def test_version_and_checksum_are_filled_in(self) -> None:
        code, cask = self.run_script("--version", "1.2.3", "--sha256", SHA)
        self.assertEqual(code, 0, cask)
        self.assertIn('version "1.2.3"', cask)
        self.assertIn(f'sha256 "{SHA}"', cask)
        self.assertNotIn("__", cask)
        self.assertNotIn("not-notarized:", cask)  # the markers never reach the tap

    def test_the_gatekeeper_caveat_follows_the_build(self) -> None:
        _, plain = self.run_script("--version", "1.2.3", "--sha256", SHA)
        self.assertIn("Not notarized", plain)
        self.assertIn("Uninstalling keeps your settings.", plain)
        _, notarized = self.run_script("--version", "1.2.3", "--sha256", SHA, "--notarized")
        self.assertNotIn("Not notarized", notarized)
        self.assertIn("Uninstalling keeps your settings.", notarized)
        self.assertIn("caveats <<~EOS\n    Uninstalling", notarized)

    def test_a_prerelease_never_reaches_the_tap(self) -> None:
        code, out = self.run_script("--version", "1.3.0-rc.1", "--sha256", SHA)
        self.assertEqual(code, 1)
        self.assertIn("pre-release", out)

    def test_a_checksum_that_is_not_one_is_refused(self) -> None:
        for bad in ("", "abc", SHA.upper(), SHA + "0"):
            with self.subTest(bad):
                code, _ = self.run_script("--version", "1.2.3", "--sha256", bad)
                self.assertNotEqual(code, 0)

    def test_the_download_url_is_what_homebrew_will_build(self) -> None:
        code, out = self.run_script("--version", "1.2.3", "--print-url")
        self.assertEqual(code, 0, out)
        self.assertEqual(
            out.strip(),
            "https://github.com/acme/Lightning/releases/download/v1.2.3/Lightning_1.2.3_aarch64.dmg",
        )

    def test_a_template_without_placeholders_is_refused(self) -> None:
        cask = self.root / "packaging/homebrew/Casks/lightning.rb"
        support.write(cask, cask.read_text().replace("__SHA256__", SHA))
        code, out = self.run_script("--version", "1.2.3", "--sha256", SHA)
        self.assertEqual(code, 1)
        self.assertIn("__SHA256__ exactly once", out)


class CaskTemplateTest(unittest.TestCase):
    """The cask this repository ships. These pin the uninstall behaviour: what `zap` removes,
    and what an upgrade must leave alone."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.template = repo.read_text(repo.ROOT, repo.CASK_TEMPLATE)
        cls.rendered = render_cask.render(cls.template, "1.2.3", SHA)

    def stanza(self, name: str) -> str:
        match = re.search(rf"^  {name} (.*?)(?=^  \S|^end)", self.rendered, flags=re.S | re.M)
        self.assertIsNotNone(match, f"no {name} stanza")
        return match.group(1)

    def test_it_renders(self) -> None:
        self.assertIn('version "1.2.3"', self.rendered)
        self.assertEqual(
            render_cask.download_url(self.template, "1.2.3").rsplit("/", 1)[-1], "Lightning_1.2.3_aarch64.dmg"
        )

    def test_the_app_is_asked_to_quit_before_uninstall(self) -> None:
        self.assertEqual(self.stanza("uninstall").split("\n")[0].strip(), 'quit: "dev.lightning.desktop"')

    def test_uninstall_does_not_touch_the_login_item(self) -> None:
        # `uninstall` also runs on `brew upgrade` and `reinstall`; removing the LaunchAgent
        # there would switch "Launch at login" off behind the user's back.
        uninstall = self.stanza("uninstall")
        self.assertNotIn("launchctl", uninstall)
        self.assertNotIn("LaunchAgents", uninstall)
        self.assertNotIn("delete", uninstall)

    def test_zap_removes_the_login_item_and_the_web_data(self) -> None:
        zap = self.stanza("zap")
        for path in (
            "~/Library/LaunchAgents/Lightning.plist",
            "~/Library/WebKit/dev.lightning.desktop",
            "~/Library/Caches/dev.lightning.desktop",
            "~/Library/HTTPStorages/dev.lightning.desktop",
            "~/Library/Saved Application State/dev.lightning.desktop.savedState",
            "~/Library/Preferences/dev.lightning.desktop.plist",
            "~/Library/Application Support/dev.lightning.Lightning",
        ):
            self.assertIn(f'"{path}"', zap)
        # Received files are the user's, wherever the cask is in its life.
        self.assertNotIn("Downloads", zap)

    def test_no_redundant_verified_parameter(self) -> None:
        # The download and the homepage are on the same host; brew audit rejects `verified:` then.
        self.assertNotIn("verified:", self.rendered)

    def test_the_caveat_does_not_strip_every_attribute(self) -> None:
        caveats = self.stanza("caveats")
        self.assertNotIn("xattr -cr", caveats)
        self.assertIn("xattr -dr com.apple.quarantine /Applications/Lightning.app", caveats)
        self.assertIn("not notarized", caveats)
        self.assertIn("brew uninstall --zap lightning", caveats)

    def test_a_notarized_release_carries_no_gatekeeper_workaround(self) -> None:
        notarized = render_cask.render(self.template, "1.2.3", SHA, notarized=True)
        self.assertNotIn("xattr", notarized)
        self.assertNotIn("notarized", notarized)
        self.assertIn("brew uninstall --zap lightning", notarized)


if __name__ == "__main__":
    unittest.main()
