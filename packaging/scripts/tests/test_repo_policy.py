"""Rules about this repository's own pipeline files, checked on every change.

Unlike the other tests these read the real checkout. Each rule exists because breaking it
once was an audit finding; the test keeps a later edit from quietly bringing it back.
"""

import re
import unittest
from pathlib import Path

import support  # noqa: F401  (puts the scripts on sys.path)

import repo

WORKFLOWS = sorted((repo.ROOT / ".github" / "workflows").glob("*.yml"))
USES = re.compile(r"^\s*(?:-\s+)?uses:\s*(\S+)(.*)$")


def workflow_lines():
    for path in WORKFLOWS:
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
            yield f"{path.name}:{number}", line


def code_lines():
    """Workflow lines without comments, so a rule about commands is not tripped by prose."""
    for where, line in workflow_lines():
        if not line.lstrip().startswith("#"):
            yield where, line


def strip_comments(text: str) -> str:
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def jobs_of(relative: str) -> dict[str, str]:
    """The text of each job in a workflow, keyed by job id (two-space indented keys of jobs:)."""
    text = (repo.ROOT / relative).read_text(encoding="utf-8")
    body = text[text.index("\njobs:\n") + len("\njobs:\n") :]
    parts = re.split(r"(?m)^  ([\w-]+):\n", body)
    return {parts[index]: parts[index + 1] for index in range(1, len(parts) - 1, 2)}


class WorkflowPolicyTest(unittest.TestCase):
    def test_there_are_workflows_to_check(self) -> None:
        self.assertEqual({path.name for path in WORKFLOWS}, {"ci.yml", "advisories.yml", "release.yml"})

    def test_every_action_is_pinned_to_a_commit(self) -> None:
        # A tag or branch can be moved to other code after review; a commit id cannot. The
        # release job hands signing keys to whatever these references resolve to.
        seen = 0
        for where, line in code_lines():
            match = USES.match(line)
            if not match:
                continue
            reference, rest = match.groups()
            if reference.startswith("./"):
                continue  # a file of this repository, at the commit being built
            seen += 1
            self.assertRegex(reference, r"^[\w.-]+/[\w./-]+@[0-9a-f]{40}$", f"{where}: {reference} is not pinned to a full commit SHA")
            # The version the SHA stands for, for people and for Dependabot.
            self.assertRegex(rest, r"^\s+# v\d+\.\d+\.\d+$", f"{where}: say which version the SHA is")
        self.assertGreater(seen, 10)

    def test_only_the_expected_third_party_actions_are_used(self) -> None:
        # Every action added here runs with whatever its job can reach. Adding one is a
        # decision to make on purpose, by editing this list.
        allowed = {
            "actions/checkout",
            "actions/setup-node",
            "actions/upload-artifact",
            "actions/download-artifact",
            "Swatinem/rust-cache",
        }
        used = {
            match.group(1).split("@")[0]
            for _, line in code_lines()
            if (match := USES.match(line)) and not match.group(1).startswith("./")
        }
        self.assertLessEqual(used, allowed)

    def test_the_release_jobs_use_no_cache_and_no_foreign_action(self) -> None:
        release = (repo.ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        code = "\n".join(line for line in release.splitlines() if not line.lstrip().startswith("#"))
        # A cache is written by other runs; a release is built from the lock files alone.
        self.assertNotIn("rust-cache", code)
        self.assertNotRegex(code, r"^\s*cache:", "setup-node must not cache in the release job")
        self.assertIn("package-manager-cache: false", code)
        self.assertNotIn("tauri-action", code)

    def test_workflows_default_to_read_only_tokens(self) -> None:
        for path in WORKFLOWS:
            text = path.read_text(encoding="utf-8")
            self.assertRegex(text, r"(?m)^permissions:\n  contents: read\n", f"{path.name}: top-level permissions")
        writers = [where for where, line in code_lines() if re.search(r":\s*write\b", line)]
        # Exactly one job may write: the one that publishes the release.
        self.assertEqual(len(writers), 1, writers)
        self.assertTrue(writers[0].startswith("release.yml:"), writers)

    def test_checkouts_do_not_leave_the_token_in_the_git_config(self) -> None:
        for path in WORKFLOWS:
            lines = path.read_text(encoding="utf-8").splitlines()
            for index, line in enumerate(lines):
                if "uses: actions/checkout@" not in line:
                    continue
                block = "\n".join(lines[index : index + 8]).split("\n      - ")[0]
                if "repository:" in block:
                    continue  # the tap checkout, which pushes with its own token
                self.assertIn("persist-credentials: false", block, f"{path.name}:{index + 1}")

    def test_installs_come_from_the_lock_files(self) -> None:
        for where, line in code_lines():
            self.assertNotRegex(line, r"\bnpm (install|i)\b", f"{where}: use npm ci")
            if re.search(r"\bcargo (clippy|test|build|check)\b", line):
                self.assertIn("--locked", line, f"{where}: cargo must not rewrite the lock file")
            if re.search(r"\btauri -- build\b", line):
                self.assertRegex(line, r"-- --locked\s*$", f"{where}: pass --locked through to cargo")

    def test_secrets_only_reach_steps_never_whole_jobs(self) -> None:
        # At job level only "is this secret set" may appear; a secret's value belongs to the
        # one step that uses it.
        for path in WORKFLOWS:
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
                if "secrets." not in line or line.lstrip().startswith("#"):
                    continue
                indent = len(line) - len(line.lstrip())
                if indent <= 6:  # a key of a job, not of a step
                    self.assertRegex(line, r"secrets\.\w+ != ''", f"{path.name}:{number}")

    def test_the_release_can_be_rehearsed_and_publishes_only_as_a_checked_draft(self) -> None:
        release = (repo.ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("workflow_dispatch:", release)
        # Draft first, compare with what was built, then publish.
        draft = release.index("gh release create")
        verify = release.index("verify-upload")
        publish = release.index("-F draft=false")
        self.assertLess(draft, verify)
        self.assertLess(verify, publish)
        self.assertIn("--draft", release[draft : draft + 400] + release[draft - 400 : draft])
        # Publishing needs every platform, CI and the advisory check.
        self.assertIn("needs: [preflight, assemble, checks, advisories]", release)
        self.assertIn("needs: [preflight, build]", release)
        # The tap is updated from the published release, never before it.
        self.assertIn("needs: [preflight, assemble, publish]", release)

    def test_self_hosted_runners_only_build_releases(self) -> None:
        # The owner's own machines take release builds while packaging/runner/release-runner.*
        # runs. ci.yml also runs for pull requests from forks: it must never be able to reach
        # them, and neither may any release job other than the build.
        runner_refs = re.compile(r"\b(MACOS|WINDOWS)_RUNNER\b|self-hosted|lightning-release-(mac|win)")
        for name in ("ci.yml", "advisories.yml"):
            text = (repo.ROOT / ".github/workflows" / name).read_text(encoding="utf-8")
            self.assertNotRegex(text, runner_refs, f"{name} must only run on GitHub's runners")
        release_jobs = jobs_of(".github/workflows/release.yml")
        self.assertIn("build", release_jobs)
        users = {job for job, body in release_jobs.items() if re.search(r"vars\.\w*RUNNER", strip_comments(body))}
        self.assertEqual(users, {"build"})
        build = strip_comments(release_jobs["build"])
        self.assertIn("os: ${{ vars.WINDOWS_RUNNER || 'windows-latest' }}", build)
        self.assertIn("os: ${{ vars.MACOS_RUNNER || 'macos-latest' }}", build)
        self.assertIn("runs-on: ${{ matrix.os }}", build)
        for job, body in release_jobs.items():
            self.assertNotIn("self-hosted", strip_comments(body), job)
        # The scripts set exactly the variables and labels the workflow reads.
        for script, variable, label in (
            ("release-runner.sh", "MACOS_RUNNER", "lightning-release-mac"),
            ("release-runner.ps1", "WINDOWS_RUNNER", "lightning-release-win"),
        ):
            text = (repo.ROOT / "packaging/runner" / script).read_text(encoding="utf-8-sig")
            self.assertRegex(text, rf"(?mi)^\$?variable ?= ?'?{variable}'?$", script)
            self.assertRegex(text, rf"(?mi)^\$?label ?= ?'?{label}'?$", script)
            for flag in ("--ephemeral", "--unattended", "--disableupdate", "--no-default-labels"):
                self.assertIn(flag, text, script)
        # Windows PowerShell 5.1 reads a file without a BOM as ANSI and garbles the messages.
        self.assertTrue((repo.ROOT / "packaging/runner/release-runner.ps1").read_bytes().startswith(b"\xef\xbb\xbf"))

    def test_the_owners_mac_keeps_no_signing_state(self) -> None:
        build = jobs_of(".github/workflows/release.yml")["build"]
        cleanup = build[build.index("- name: Delete the signing keychain") :].split("\n      - ")[0]
        self.assertIn("always()", cleanup)
        self.assertIn("macos_signing_keychain_cleanup.sh", cleanup)
        script = (repo.ROOT / "packaging/scripts/macos_signing_keychain.sh").read_text(encoding="utf-8")
        # The admin domain (System.keychain) is only ever touched on GitHub's own runners.
        self.assertIn('[ "${RUNNER_ENVIRONMENT:-}" = github-hosted ]', script)
        self.assertLess(script.index('elif [ "$self_hosted" = true ]'), script.index("/Library/Keychains/System.keychain"))

    def test_ci_is_skipped_only_when_it_passed_and_publish_still_requires_it(self) -> None:
        jobs = jobs_of(".github/workflows/release.yml")
        preflight = jobs["preflight"]
        self.assertIn("actions: read", preflight)
        self.assertIn("workflows/ci.yml/runs?head_sha=$SHA&status=success&event=push&branch=main", preflight)
        self.assertIn("ci_passed: ${{ steps.ci.outputs.passed }}", preflight)
        for job, body in jobs.items():
            if job != "preflight":
                self.assertNotIn("actions: read", body, job)
        self.assertIn("&& needs.preflight.outputs.ci_passed != 'true'", jobs["checks"])
        # New advisories appear every day: they are never skipped.
        self.assertNotIn("ci_passed", jobs["advisories"])
        publish = jobs["publish"]
        condition = publish[publish.index("    if: >-") : publish.index("    runs-on:")]
        for required in (
            "!cancelled()",
            "needs.preflight.result == 'success'",
            "needs.preflight.outputs.mode == 'publish'",
            "needs.assemble.result == 'success'",
            "needs.advisories.result == 'success'",
            "(needs.checks.result == 'success'",
            "|| (needs.checks.result == 'skipped' && needs.preflight.outputs.ci_passed == 'true'))",
        ):
            self.assertIn(required, condition)
        self.assertNotIn("always()", condition)
        # The skip is the only alternative: no other `||` in the condition.
        self.assertEqual(condition.count("||"), 1)
        self.assertIn("needs.publish.result == 'success'", jobs["tap"])

    def test_ci_builds_the_desktop_shell_on_every_platform(self) -> None:
        ci = (repo.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        desktop = ci[ci.index("\n  desktop:") : ci.index("\n  frontend:")]
        self.assertIn("os: [ubuntu-latest, windows-latest, macos-latest]", desktop)
        for command in (
            "cargo fmt -- --check",
            "cargo clippy --all-targets --locked -- -D warnings",
            "cargo test --locked",
            "npm run tauri -- build --debug --no-bundle -- --locked",
            "libwebkit2gtk-4.1-dev",
        ):
            self.assertIn(command, desktop)
        self.assertEqual(desktop.count("working-directory: apps/desktop/src-tauri"), 3)
        for command in ("npm ci", "npm run typecheck", "npm run build", "npm test"):
            self.assertIn(f"- run: {command}\n", ci)


class NpmInstallScriptsTest(unittest.TestCase):
    """npm 12 blocks dependency install scripts that package.json does not allow (npm 11.19,
    which Node 24 ships, runs them with a notice). With strict-allow-scripts both refuse an
    unreviewed one, so `npm ci` does the same thing everywhere; these tests keep the allowed
    list equal to what the lock file actually needs."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.package = repo.read_json(repo.ROOT, f"{repo.DESKTOP_DIR}/package.json")
        cls.lock = repo.read_json(repo.ROOT, f"{repo.DESKTOP_DIR}/package-lock.json")

    def scripted_packages(self) -> set[str]:
        names = set()
        for path, entry in self.lock.get("packages", {}).items():
            if path and entry.get("hasInstallScript"):
                names.add(path.rsplit("node_modules/", 1)[-1])
        return names

    def test_exactly_the_packages_that_need_an_install_script_are_allowed(self) -> None:
        policy = self.package.get("allowScripts")
        self.assertIsInstance(policy, dict, "package.json needs an allowScripts field")
        self.assertTrue(all(isinstance(value, bool) for value in policy.values()), policy)
        # Name-only entries: the lock file pins the version, and an entry pinned to a version
        # would stop matching (and fail every install) after a Dependabot bump.
        for name in policy:
            self.assertNotIn("@", name.lstrip("@"), f"{name}: use the bare package name")
        # Every package the lock file marks as having an install script is decided, one way
        # or the other, on every platform (fsevents only installs on macOS, where an
        # undecided entry fails `npm ci`); nothing else is listed.
        self.assertEqual(set(policy), self.scripted_packages())
        allowed = {name for name, value in policy.items() if value}
        # Since Vite 8 (Rolldown) no dependency needs its script: esbuild, whose postinstall
        # put the native binary in place, is no longer in the tree. fsevents 2.3.3 ships its
        # prebuilt fsevents.node and no install script, but its lock entry still carries the
        # flag (and npm acts on it), so it is denied: nothing is built.
        self.assertEqual(allowed, set())
        self.assertIs(policy.get("fsevents"), False)

    def test_an_unreviewed_install_script_fails_the_install(self) -> None:
        npmrc = repo.read_text(repo.ROOT, f"{repo.DESKTOP_DIR}/.npmrc")
        settings = [line.strip() for line in npmrc.splitlines() if line.strip() and not line.lstrip().startswith("#")]
        self.assertIn("strict-allow-scripts=true", settings)
        for setting in settings:
            self.assertNotRegex(setting, r"^(ignore-scripts|dangerously-allow-all-scripts|allow-scripts)\s*=")

    def test_workflows_do_not_bypass_the_policy(self) -> None:
        for where, line in code_lines():
            self.assertNotRegex(line, r"--(ignore-scripts|dangerously-allow-all-scripts|allow-scripts)\b", where)

    def test_the_node_version_ships_an_npm_that_knows_the_policy(self) -> None:
        # Node 24's bundled npm reads allowScripts from 24.18 on (npm 11.16; checked with npm
        # 11.17, 11.19.0, 11.19.1 and 12.2.3). setup-node resolves `24` to the newest 24.x
        # unless the runner's tool cache already holds an older one, whose npm (before 11.16)
        # ignores the policy and runs every script, as npm always did.
        node = (repo.ROOT / ".node-version").read_text(encoding="utf-8").strip()
        self.assertGreaterEqual(int(node.split(".")[0]), 24)



class AdvisoryIgnoreListTest(unittest.TestCase):
    """.cargo/audit.toml accepts some advisories because the vulnerable API is not used here.
    That is a statement about the code, so it is checked against the code: while an advisory
    is on the list, the code must not start using what the advisory is about."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.config = repo.read_text(repo.ROOT, ".cargo/audit.toml")
        cls.ignored = set(repo.read_toml(repo.ROOT, ".cargo/audit.toml")["advisories"]["ignore"])
        cls.sources = [
            path
            for directory in ("crates", "apps/desktop/src-tauri/src")
            for path in sorted((repo.ROOT / directory).rglob("*.rs"))
            if "target" not in path.relative_to(repo.ROOT).parts
        ]

    def sources_using(self, pattern: str) -> list[str]:
        found = []
        for path in self.sources:
            text = path.read_text(encoding="utf-8", errors="replace")
            if "zip::" in text and re.search(pattern, text):
                found.append(path.relative_to(repo.ROOT).as_posix())
        return found

    def test_every_entry_has_its_reason_next_to_it(self) -> None:
        entries = re.findall(r'^\s*"(RUSTSEC-\d{4}-\d{4})"', self.config, flags=re.M)
        self.assertEqual(set(entries), self.ignored)
        self.assertEqual(len(entries), len(self.ignored), "an advisory is listed twice")
        self.assertIn("Reviewed 20", self.config)

    def test_entries_name_a_version_that_is_still_locked(self) -> None:
        # Each group of entries starts with `# --- <crate> <version>`. Once neither lock file
        # has that version any more, the entries accept nothing and only hide a reviewed
        # decision that no longer applies: delete them in the change that moves the crate.
        groups = re.findall(r"^\s*# --- ([\w-]+) (\d+\.\d+\.\d+)", self.config, flags=re.M)
        self.assertTrue(groups or not self.ignored, "ignored advisories without a `# --- crate version` heading")
        locked = {
            (package.get("name"), package.get("version"))
            for lock in (repo.WORKSPACE_LOCK, repo.DESKTOP_LOCK)
            for package in repo.read_toml(repo.ROOT, lock).get("package", [])
        }
        for crate, version in groups:
            self.assertTrue(
                (crate, version) in locked,
                f".cargo/audit.toml ignores advisories against {crate} {version}, which no lock "
                f"file contains any more: remove that group of entries",
            )

    def test_zip_extractors_are_not_used(self) -> None:
        extract_flaws = {"RUSTSEC-2026-0367", "RUSTSEC-2026-0368", "RUSTSEC-2026-0369", "RUSTSEC-2026-0429"}
        if not extract_flaws & self.ignored:
            self.skipTest("the zip extractor advisories are no longer ignored")
        self.assertEqual(
            self.sources_using(r"\.extract\(|\.extract_unwrapped_root_dir\(|ZipStreamReader"),
            [],
            "these files call the zip crate's own extractor; the advisories about it are ignored "
            "in .cargo/audit.toml on the grounds that nothing does",
        )

    def test_zip_stream_reader_is_not_used(self) -> None:
        if "RUSTSEC-2026-0548" not in self.ignored:
            self.skipTest("no longer ignored")
        self.assertEqual(self.sources_using(r"ZipStreamReader|read_zipfile_from_stream"), [])

    def test_zip_aes_is_not_enabled(self) -> None:
        if "RUSTSEC-2026-0545" not in self.ignored:
            self.skipTest("no longer ignored")
        dependency = repo.read_toml(repo.ROOT, repo.WORKSPACE_MANIFEST)["workspace"]["dependencies"]["zip"]
        self.assertIs(dependency.get("default-features"), False)
        self.assertNotIn("aes-crypto", dependency.get("features", []))
        self.assertEqual(self.sources_using(r"_decrypt\("), [])
        for member in repo.workspace_members(repo.ROOT):
            declared = repo.read_toml(repo.ROOT, f"{member}/Cargo.toml").get("dependencies", {}).get("zip")
            if isinstance(declared, dict):
                self.assertNotIn("aes-crypto", declared.get("features", []), member)


class ToolchainPinTest(unittest.TestCase):
    def test_node_version_is_pinned_and_shared_with_the_devcontainer(self) -> None:
        node = (repo.ROOT / ".node-version").read_text(encoding="utf-8").strip()
        self.assertRegex(node, r"^\d+(\.\d+){0,2}$")
        devcontainer = (repo.ROOT / ".devcontainer/devcontainer.json").read_text(encoding="utf-8")
        self.assertIn(f'"version": "{node}"', devcontainer)
        for path in WORKFLOWS:
            text = path.read_text(encoding="utf-8")
            self.assertNotRegex(text, r"(?m)^\s*node-version:", f"{path.name}: read .node-version instead")

    def test_workflows_install_the_toolchain_the_repository_names(self) -> None:
        for where, line in code_lines():
            self.assertNotIn("dtolnay/rust-toolchain", line, where)
            self.assertNotRegex(line, r"rustup (default|update)|toolchain install \S*stable", where)


if __name__ == "__main__":
    unittest.main()
