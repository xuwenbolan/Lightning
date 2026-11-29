import os
import subprocess
import tempfile
import unittest
from pathlib import Path

import support

SCRIPT = support.SCRIPTS / "signing_plan.sh"
CERTIFICATE = ("MACOS_CERT_P12", "MACOS_CERT_PASSWORD", "MACOS_SIGNING_IDENTITY")
NOTARY = ("APPLE_ID", "APPLE_PASSWORD", "APPLE_TEAM_ID")
UPDATER = ("TAURI_SIGNING_PRIVATE_KEY",)


def plan(signing: str, runner_os: str, *secrets: str, output: Path | None = None) -> tuple[int, str]:
    env = {"PATH": os.environ["PATH"], "SIGNING": signing, "RUNNER_OS": runner_os}
    env.update({f"HAS_{name}": "true" for name in secrets})
    if output is not None:
        env["GITHUB_OUTPUT"] = str(output)
    done = subprocess.run(["bash", str(SCRIPT)], env=env, capture_output=True, text=True, check=False)
    return done.returncode, done.stdout + done.stderr


class SigningPlanTest(unittest.TestCase):
    def assert_plan(self, result: tuple[int, str], macos_signing: str, notarize: str) -> str:
        code, out = result
        self.assertEqual(code, 0, out)
        self.assertIn(f"macos_signing={macos_signing}\n", out)
        self.assertIn(f"notarize={notarize}\n", out)
        return out

    def assert_refused(self, result: tuple[int, str], *needles: str) -> None:
        code, out = result
        self.assertEqual(code, 1, out)
        self.assertIn("::error::", out)
        for needle in needles:
            self.assertIn(needle, out)
        self.assertNotIn("macos_signing=", out)  # no plan is handed to the build

    def test_a_release_without_the_updater_key_is_refused_on_every_platform(self) -> None:
        for runner_os in ("Windows", "macOS"):
            with self.subTest(runner_os):
                self.assert_refused(plan("release", runner_os), "TAURI_SIGNING_PRIVATE_KEY is not set")

    def test_windows_needs_only_the_updater_key(self) -> None:
        self.assert_plan(plan("release", "Windows", *UPDATER), "none", "false")

    def test_no_apple_secrets_means_an_adhoc_build_not_a_failure(self) -> None:
        # The case the old workflow broke: every unset secret arrived as an empty string and
        # Tauri tried to sign with identity "" and to notarize with empty credentials.
        out = self.assert_plan(plan("release", "macOS", *UPDATER), "adhoc", "false")
        self.assertIn("::warning::No macOS signing certificate", out)

    def test_a_certificate_without_notarization(self) -> None:
        out = self.assert_plan(plan("release", "macOS", *UPDATER, *CERTIFICATE), "certificate", "false")
        self.assertIn("::warning::The macOS build is signed but not notarized", out)

    def test_a_certificate_with_notarization(self) -> None:
        out = self.assert_plan(plan("release", "macOS", *UPDATER, *CERTIFICATE, *NOTARY), "certificate", "true")
        self.assertNotIn("::warning::", out)

    def test_a_half_configured_certificate_is_refused_and_names_what_is_missing(self) -> None:
        for present in (CERTIFICATE[:1], CERTIFICATE[:2], CERTIFICATE[1:], CERTIFICATE[2:]):
            missing = [name for name in CERTIFICATE if name not in present]
            with self.subTest(present=present):
                self.assert_refused(
                    plan("release", "macOS", *UPDATER, *present),
                    "macOS code signing is half configured",
                    f"missing: {', '.join(missing)}",
                )

    def test_half_configured_notarization_is_refused(self) -> None:
        for present in (NOTARY[:1], NOTARY[:2], NOTARY[1:]):
            missing = [name for name in NOTARY if name not in present]
            with self.subTest(present=present):
                self.assert_refused(
                    plan("release", "macOS", *UPDATER, *CERTIFICATE, *present),
                    "Notarization is half configured",
                    f"missing: {', '.join(missing)}",
                )

    def test_notarization_without_a_certificate_is_refused(self) -> None:
        self.assert_refused(
            plan("release", "macOS", *UPDATER, *NOTARY), "Notarization credentials are set but there is no signing certificate"
        )

    def test_every_problem_is_reported_at_once(self) -> None:
        code, out = plan("release", "macOS", "MACOS_CERT_P12", "APPLE_ID")
        self.assertEqual(code, 1)
        self.assertEqual(out.count("::error::"), 3, out)

    def test_a_rehearsal_with_a_throwaway_key_ignores_release_secrets(self) -> None:
        self.assert_plan(plan("throwaway", "macOS"), "adhoc", "false")
        self.assert_plan(plan("throwaway", "macOS", *UPDATER, *CERTIFICATE, *NOTARY), "adhoc", "false")
        self.assert_plan(plan("throwaway", "Windows"), "none", "false")
        # ...including half-configured ones, which must not stop a rehearsal.
        self.assert_plan(plan("throwaway", "macOS", "MACOS_CERT_P12"), "adhoc", "false")

    def test_the_plan_is_written_to_the_step_outputs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "out.txt"
            self.assert_plan(plan("release", "macOS", *UPDATER, *CERTIFICATE, output=output), "certificate", "false")
            self.assertEqual(output.read_text(), "macos_signing=certificate\nnotarize=false\n")
            # A refused plan writes nothing a later step could act on.
            output.unlink()
            self.assert_refused(plan("release", "macOS", output=output))
            self.assertFalse(output.exists())

    def test_an_unknown_mode_is_refused(self) -> None:
        self.assert_refused(plan("yes-please", "macOS", *UPDATER), "SIGNING must be release or throwaway")


if __name__ == "__main__":
    unittest.main()
