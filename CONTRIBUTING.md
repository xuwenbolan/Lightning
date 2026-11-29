# Contributing to Lightning

Thanks for helping. This file covers the checks a change has to pass and how a release is
made. Architecture notes and the rules that keep the security model intact are in
`CLAUDE.md`; security reports go through `SECURITY.md`, never through a public issue.

## Setting up

- **Rust**: `rust-toolchain.toml` pins the compiler (with rustfmt and clippy); rustup installs
  it on the first `cargo` call in the checkout (or run `rustup toolchain install`).
- **Node**: the version in `.node-version` (any version manager that reads it).
- **Linux**: the desktop app links against WebKitGTK:
  `sudo apt-get install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev`.
- Or open the repository in the dev container (`.devcontainer/`), which has all of the above.

Install JavaScript dependencies with `npm ci` (not `npm install`), so you get what
`package-lock.json` says.

## The checks

CI (`.github/workflows/ci.yml`) runs these on Linux, Windows and macOS. Run them before you
push:

```bash
# Rust workspace (core, CLI)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# Desktop app: apps/desktop/src-tauri is its own Cargo workspace, so the commands above
# never compile it. Build the frontend first; the Tauri macros embed ../dist.
cd apps/desktop
npm ci
npm run typecheck && npm run build && npm test
cd src-tauri
cargo fmt -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cd .. && npm run tauri -- build --debug --no-bundle -- --locked

# Release tooling and repository rules (Python 3.11+, no packages needed)
python3 packaging/scripts/check_versions.py
python3 -m unittest discover -s packaging/scripts/tests
```

Warnings are errors. Do not silence a lint with `#[allow(...)]` to get a change through; fix
what it points at.

A few rules that reviews check (details in `CLAUDE.md`):

- Lower crates never depend on upper ones (`proto` < `crypto` < `storage` < `net` / `bridge`
  < `core` < CLI and desktop).
- A raw share link on the data protocol without a lease must keep failing. Changes to
  sharing or transfers keep the test for this green.
- Telemetry events are a closed list without personal data. Names, node ids, file names, URLs,
  clipboard text and secrets stay out of telemetry and out of info-level logs.
- `apps/desktop/src/lib/tauri.ts` mirrors the Rust types the frontend sees by hand. A change
  to those types or to a command signature updates it, and `generate_handler!`, in the same
  change.
- Settings files, databases, links and control messages written by an earlier release must
  keep loading: new fields get serde defaults, and the frozen fixture tests are not edited.

### Dependencies

Dependabot proposes updates weekly. The Advisories workflow checks both Cargo lock files and
npm every day and on every change to a manifest or lock file. If it fails, upgrade the
dependency. If that is not possible and the vulnerable code cannot be reached from Lightning,
add the advisory to `.cargo/audit.toml` with the reason and what will remove the entry; the
tests in `packaging/scripts/tests/test_repo_policy.py` hold the code to that reason.

The Tauri crates and the `@tauri-apps/*` npm packages must stay on the same minor version
(the Tauri CLI refuses to build otherwise), so their minor updates are made by hand, all
together.

GitHub Actions are pinned to commit SHAs. To change one, look the SHA up
(`git ls-remote https://github.com/<owner>/<action> refs/tags/<version>`; for an annotated
tag use the `^{}` line) and keep the version in the comment after it.

## Releasing

Releases are built, signed and published by `.github/workflows/release.yml` when a tag
`v<version>` is pushed. `<version>` is the app version, the same in every manifest (currently
`0.1.0`, so the first release is `v0.1.0`). The legacy Go tags `v0.0.1` and `v0.0.2` sort below
it. A tag with a pre-release part (`v0.2.0-rc.1`) is published as a pre-release: the in-app
updater and the Homebrew tap only follow stable releases.

### Each release

1. Set the new version in every place that has a copy. The check lists them and says which
   one is off:
   - `Cargo.toml` (`[workspace.package] version`) and `apps/desktop/src-tauri/Cargo.toml`
   - `apps/desktop/src-tauri/tauri.conf.json` (unless it reads `../package.json`)
   - `apps/desktop/package.json` and `package-lock.json`
     (`npm version <version> --no-git-tag-version` in `apps/desktop` updates both)
   - both `Cargo.lock` files: `cargo update --workspace` in the root and in
     `apps/desktop/src-tauri`
2. Rename `## [Unreleased]` in `CHANGELOG.md` to `## [<version>] - <date>` and start a new
   empty `## [Unreleased]` above it. That section is the release text and what the in-app
   updater shows.
3. `python3 packaging/scripts/check_versions.py --tag v<version>` must pass. Merge the change.
4. Optional but cheap: run the release workflow by hand (*Actions > Release > Run workflow*,
   branch `main`, signing `release-keys`) once the change is merged. It does everything
   except publish, so a wrong or missing secret shows up now rather than after the tag.
5. Tag the merged commit and push the tag: `git tag v<version> && git push origin v<version>`.

The workflow then checks the tag against every version source and the updater key, runs CI
(skipped when CI already passed for exactly that commit on a push to `main`) and the advisory
check (always) for the tagged commit, builds Windows x64 and macOS Apple silicon,
verifies every update package against the key the app ships with, writes one `latest.json`,
`SHA256SUMS.txt` and the release notes, uploads all of it to a **draft** release, checks that
GitHub holds every file unchanged, and only then publishes. If any step fails nothing is
public. Fix the cause and push the tag again (delete it first: `git push --delete origin
v<version>`); a draft left by the failed run is replaced. A release that was published is
never replaced: fix forward with a new version.

### Building on your own Mac and Windows PC

Most of a release's time is spent queued for GitHub's macOS runners. While you release, your
own Apple-silicon Mac and Windows 11 PC can take the two build legs instead: run
`packaging/runner/release-runner.sh` on the Mac and `packaging/runner/release-runner.ps1` on
Windows, wait for "runner 已上线", then push the tag. Each registers an ephemeral runner for one
job, routes only the release build to it (the `MACOS_RUNNER` / `WINDOWS_RUNNER` repository
variables), and on exit removes the runner, the variable and its temporary directory. CI never
uses these machines. Prerequisites, what stays behind and the security notes are in
[docs/release-signing-and-homebrew.md](docs/release-signing-and-homebrew.md) (section 5).

### Rehearsal

*Run workflow* with signing `throwaway` needs no secrets and works from any branch: it signs
with an updater key made up for that run and leaves the files as an artifact of the run. Those
builds can never update themselves; do not hand them out.

### One-time setup (repository owner)

Secrets can be repository secrets or, better, secrets of an environment named `release`
(*Settings > Environments*). Under *Deployment branches and tags* choose *Selected branches and
tags* and allow the tag pattern `v*` and the branch `main` (the `release-keys` rehearsal runs
from `main`), so that a workflow run from any other branch cannot reach them. A required
reviewer on the environment is optional: every release then waits for one approval per build
leg and one for the tap.

**Updater signing key (required before the first release).** `plugins.updater.pubkey` in
`tauri.conf.json` is a placeholder, and the release workflow refuses to build while it is.
Generate the key pair once, on a trusted machine, outside the repository:

```bash
cd apps/desktop && npm ci
npm run tauri -- signer generate -w ~/.tauri/lightning-updater.key
```

Put the one line in `lightning-updater.key.pub` into `plugins.updater.pubkey` and commit it.
Add the secrets `TAURI_SIGNING_PRIVATE_KEY` (the content of `lightning-updater.key`) and
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Back the private key and its password up offline: if
they are lost, no installed copy can ever be updated again.

**macOS code signing (optional, recommended).** Without it the app is ad-hoc signed:
Gatekeeper blocks the first launch, and macOS treats every update as a new app (it asks for
the Local Network permission again). Set all three or none:
`MACOS_CERT_P12` (the certificate and its key exported as `.p12`, base64-encoded),
`MACOS_CERT_PASSWORD`, `MACOS_SIGNING_IDENTITY` (the certificate's common name). A
self-signed certificate keeps the app's identity stable across updates but does not satisfy
Gatekeeper; only a **Developer ID Application** certificate (Apple Developer Program) does.

**macOS notarization (needs a Developer ID certificate).** Set all three or none: `APPLE_ID`,
`APPLE_PASSWORD` (an app-specific password for that Apple ID), `APPLE_TEAM_ID`. With these the
release is notarized, the cask drops its Gatekeeper caveat and the release notes say so. The
workflow refuses a half configuration rather than building something other than intended.

**Windows code signing (optional).** Not set up yet. Without it SmartScreen warns about an
unknown publisher on first install. It needs an Authenticode certificate (OV/EV) or an Azure
Trusted Signing account; then set `bundle.windows.signCommand` (or `certificateThumbprint`) in
`tauri.conf.json` and pass the credentials to the *Bundle and sign* step of `release.yml`
(the marked place there). The release notes report whether the installer is signed.

**Homebrew tap (optional).** Create a public repository such as `<owner>/homebrew-tap` and give
the workflow write access to it with a deploy key that has write access
(`HOMEBREW_TAP_DEPLOY_KEY`, the private key; the push goes over SSH). Also set `HOMEBREW_TAP_REPO`
(`<owner>/homebrew-tap`). After each stable
release the workflow fills in `packaging/homebrew/Casks/lightning.rb`, checks that its download
URL serves the DMG that was built, and pushes it. Users then run
`brew install --cask <owner>/tap/lightning`.

### Android

Not built by CI yet. Once the Android project exists under
`apps/desktop/src-tauri/gen/android`, it gets a CI job next to `desktop` in `ci.yml` and a
release leg next to `build` in `release.yml` (both places are marked), with its own signing
keystore that only the owner can create. Never commit a keystore or `key.properties`;
`.gitignore` excludes them.
