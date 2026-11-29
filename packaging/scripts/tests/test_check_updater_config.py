import base64
import tempfile
import unittest
from pathlib import Path

import support
from support import FIXTURE_PUBKEY, edit_json, make_tree

import check_updater_config


def real_looking_key() -> str:
    """A well-formed minisign public key that is not the fixture key."""
    body = base64.b64encode(b"Ed" + bytes(range(8)) + bytes(32)).decode()
    return base64.b64encode(f"untrusted comment: minisign public key: 0706050403020100\n{body}\n".encode()).decode()


def run(root: Path, *args: str) -> tuple[int, str]:
    return support.run_main(check_updater_config.main, "--root", str(root), *args)


class CheckUpdaterConfigTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = make_tree(Path(self._tmp.name))
        self.conf = self.root / "apps/desktop/src-tauri/tauri.conf.json"

    def set_key(self, key: str) -> None:
        edit_json(self.conf, lambda conf: conf["plugins"]["updater"].update(pubkey=key))

    def test_the_placeholder_blocks_a_release_and_says_what_the_owner_must_do(self) -> None:
        code, out = run(self.root)
        self.assertEqual(code, 1)
        self.assertIn("::error::plugins.updater.pubkey", out)
        for step in ("signer generate", "TAURI_SIGNING_PRIVATE_KEY", "Back up", "Never commit the private key"):
            self.assertIn(step, out)

    def test_the_placeholder_does_not_fail_ordinary_ci(self) -> None:
        output = self.root / "out.txt"
        code, out = run(self.root, "--allow-placeholder", "--github-output", str(output))
        self.assertEqual(code, 0, out)
        self.assertNotIn("::error::", out)
        self.assertNotIn("::warning::", out)  # no annotation on every pull request
        self.assertIn("releases are blocked", out)
        self.assertEqual(output.read_text(), "key_configured=false\n")

    def test_a_real_key_passes(self) -> None:
        self.set_key(real_looking_key())
        output = self.root / "out.txt"
        code, out = run(self.root, "--github-output", str(output))
        self.assertEqual(code, 0, out)
        self.assertIn("minisign key 0706050403020100", out)
        self.assertEqual(output.read_text(), "key_configured=true\n")

    def test_the_test_fixture_key_is_not_a_real_key(self) -> None:
        self.set_key(FIXTURE_PUBKEY)
        code, out = run(self.root)
        self.assertEqual(code, 1)
        self.assertIn("test fixture key", out)

    def test_the_endpoint_must_be_the_publishing_repository(self) -> None:
        self.set_key(real_looking_key())
        code, out = run(self.root, "--repo", "acme/lightning")  # GitHub names ignore case
        self.assertEqual(code, 0, out)
        code, out = run(self.root, "--repo", "fork/Lightning")
        self.assertEqual(code, 1)
        self.assertIn("no update endpoint is https://github.com/fork/Lightning/releases/latest/download/latest.json", out)

    def test_other_settings_fail_even_when_the_placeholder_is_allowed(self) -> None:
        edit_json(self.conf, lambda conf: conf["bundle"].update(createUpdaterArtifacts=False))
        code, out = run(self.root, "--allow-placeholder")
        self.assertEqual(code, 1)
        self.assertIn("createUpdaterArtifacts must be true", out)

        edit_json(self.conf, lambda conf: conf["bundle"].update(createUpdaterArtifacts=True))
        edit_json(self.conf, lambda conf: conf["plugins"]["updater"].update(endpoints=["http://example.com/latest.json"]))
        code, out = run(self.root, "--allow-placeholder")
        self.assertEqual(code, 1)
        self.assertIn("is not https", out)

    def test_a_missing_updater_section_is_reported(self) -> None:
        edit_json(self.conf, lambda conf: conf.pop("plugins"))
        code, out = run(self.root, "--allow-placeholder")
        self.assertEqual(code, 1)
        self.assertIn("no plugins.updater section", out)


if __name__ == "__main__":
    unittest.main()
