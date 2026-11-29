import base64
import shutil
import tempfile
import unittest
from pathlib import Path

import support
from support import FIXTURE_PUBKEY, MINISIGN

import minisign


def signature(name: str) -> minisign.Signature:
    return minisign.parse_signature((MINISIGN / name).read_text())


class MinisignTest(unittest.TestCase):
    """The fixtures were written by the real `tauri signer`, so these tests pin this code to
    the format the CLI produces and the updater consumes, not to its own idea of it."""

    def setUp(self) -> None:
        self.key = minisign.parse_public_key(FIXTURE_PUBKEY)

    def test_a_signature_from_the_tauri_cli_verifies(self) -> None:
        sig = signature("sample.v1.2.3.sig")
        minisign.verify_file(MINISIGN / "sample.bin", sig, self.key)
        self.assertEqual(sig.trusted_field("version"), "1.2.3")
        self.assertEqual(sig.trusted_field("file"), "sample.bin")
        self.assertEqual(self.key.key_id_hex, "8B273A9F0B1CFD51")  # as printed in the .pub comment

    def test_a_signature_without_a_version_still_verifies_and_reports_none(self) -> None:
        sig = signature("sample.noversion.sig")
        minisign.verify_file(MINISIGN / "sample.bin", sig, self.key)
        self.assertIsNone(sig.trusted_field("version"))

    def test_changed_bytes_are_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            changed = Path(tmp) / "sample.bin"
            shutil.copy(MINISIGN / "sample.bin", changed)
            with changed.open("ab") as handle:
                handle.write(b"x")
            with self.assertRaisesRegex(minisign.MinisignError, "does not match the file"):
                minisign.verify_file(changed, signature("sample.v1.2.3.sig"), self.key)

    def test_another_key_is_rejected_by_name(self) -> None:
        with self.assertRaisesRegex(minisign.MinisignError, "the app trusts key 8B273A9F0B1CFD51"):
            minisign.verify_file(MINISIGN / "sample.bin", signature("sample.otherkey.sig"), self.key)

    def test_a_rewritten_trusted_comment_is_rejected(self) -> None:
        # The signed version lives in the trusted comment; editing it must not go unnoticed.
        text = base64.b64decode((MINISIGN / "sample.v1.2.3.sig").read_text()).decode()
        forged = base64.b64encode(text.replace("version:1.2.3", "version:9.9.9").encode()).decode()
        sig = minisign.parse_signature(forged)
        self.assertEqual(sig.trusted_field("version"), "9.9.9")
        with self.assertRaisesRegex(minisign.MinisignError, "trusted comment was changed"):
            minisign.verify_file(MINISIGN / "sample.bin", sig, self.key)

    def test_things_that_are_not_keys_or_signatures_are_refused(self) -> None:
        for not_a_key in ("REPLACE_WITH_TAURI_ED25519_PUBLIC_KEY", "", "aGVsbG8=", (MINISIGN / "sample.v1.2.3.sig").read_text()):
            with self.subTest(not_a_key[:20]), self.assertRaises(minisign.MinisignError):
                minisign.parse_public_key(not_a_key)
        for not_a_signature in ("", "aGVsbG8=", FIXTURE_PUBKEY):
            with self.subTest(not_a_signature[:20]), self.assertRaises(minisign.MinisignError):
                minisign.parse_signature(not_a_signature)

    def test_ed25519_against_rfc_8032_vectors(self) -> None:
        vectors = (  # public key, message, signature (RFC 8032, section 7.1, tests 1 to 3)
            (
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
                "",
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
                "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
            ),
            (
                "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
                "72",
                "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da"
                "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
            ),
            (
                "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
                "af82",
                "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac"
                "18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
            ),
        )
        for public, message, sig in vectors:
            public, message, sig = bytes.fromhex(public), bytes.fromhex(message), bytes.fromhex(sig)
            self.assertTrue(minisign._ed25519_verify(public, message, sig))
            self.assertFalse(minisign._ed25519_verify(public, message + b"\x00", sig))
            flipped = bytes([sig[0] ^ 1]) + sig[1:]
            self.assertFalse(minisign._ed25519_verify(public, message, flipped))


if __name__ == "__main__":
    unittest.main()
