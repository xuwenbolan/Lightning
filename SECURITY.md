# Security policy

Lightning moves files and clipboard contents between your own devices and, when you share a
link, to other people. A flaw in it can expose exactly the data people use it for, so reports
are welcome and taken seriously.

## Reporting a vulnerability

Please report privately. Do not open a public issue, pull request or discussion for a
vulnerability.

- **GitHub private vulnerability reporting**: on the repository page, open the *Security* tab
  and choose *Report a vulnerability*. This creates a private advisory that only the
  maintainers can see.
- **Email**: `<OWNER: add a security contact address here, or delete this line>`

Please include the version (Settings > About, or `lightning --version`), the operating system,
what an attacker needs (same network, a link, a paired device, local access) and steps or a
proof of concept. A diagnostics export (Settings) can help; look through it before you send it,
because its logs can name files and devices. It must never contain keys, tokens, passwords or
clipboard text: if it does, that is a vulnerability worth reporting in its own right.

What to expect: an acknowledgement within a week, an assessment and a planned fix date once the
report is understood, and credit in the release notes and the advisory unless you prefer
otherwise. Please give us a reasonable time to ship a fix (90 days by default) before
publishing details.

## Supported versions

Lightning is pre-1.0. Security fixes go into the latest release only; the in-app updater
offers it to every installed copy. Pre-releases (`-rc`, `-beta` tags) and the legacy Go version
(branch `legacy-go`, tag `v0.0.2-go-legacy`) are not supported.

## What Lightning is meant to protect

These are the properties a report can show to be broken. A summary, not a specification.

**Shares and links (P2P).** A share link alone is not enough to fetch the data: the receiver
first asks the sender for permission over Lightning's control protocol, the sender checks that
share's rules (password, expiry, maximum downloads, revoked), and only then grants that one
device a short lease to download that one item. Connecting straight to the data protocol with
a link and no lease must fail, for paired devices as well. Revoking or expiring a share stops
new downloads and ends transfers in flight. Data travels over iroh's
QUIC connections, which are encrypted and authenticated end to end by node key, also when they
go through a relay.

**Paired devices.** Two desktops trust each other only after each side has added the other's
device code. Only trusted devices can send to you without a confirmation and take part in
clipboard sync, and each of those is a separate switch per device. Received files never
overwrite an existing file and are written under sanitised names inside the receive folder.

**Phones (LAN bridge).** The bridge is an HTTPS server on the local network for the iOS
Shortcuts and the phone web page. A phone gets access only by claiming a one-time pairing code
shown on the desktop, and every request after that needs the token it received. The bridge
certificate is self-signed, so a browser shows a warning; the pairing QR code carries the
certificate's key fingerprint so that a native client can pin it.

**Archives on OpenList / WebDAV.** In `e2ee` mode files are encrypted on your device
(XChaCha20-Poly1305 in authenticated chunks) before upload; the server only stores ciphertext,
and the key travels in the link, never to the server. `plain_direct` mode is not encrypted and
says so.

**Updates.** Every update package is signed, and an installed copy only installs a package
signed by the project's update key that is built into the app, for the version the update
claims to be. Release builds are made by the workflow in `.github/workflows/release.yml` from a
tagged commit, with every third-party action pinned to a commit.

**Telemetry.** Off unless switched on, and `DO_NOT_TRACK=1` is respected. The event format is a
closed list that cannot carry IP addresses, device or file names, clipboard text, URLs, node ids,
credentials or passwords; sizes and durations are bucketed.

## Out of scope

- Anyone who controls your user account or your unlocked device: they can read Lightning's data
  folder, its keys and your files directly.
- A device you paired as trusted behaving maliciously within what trust allows (sending you
  files, reading the clipboard you chose to sync with it). Unpair it to withdraw that trust.
- Someone who has a share link and its password (if any) downloading within that share's
  limits. That is what a link is for; revoke the share to stop it.
- An OpenList / WebDAV server reading `plain_direct` archives, or seeing the size and timing of
  `e2ee` ones.
- Operating system trust prompts on first install while a build is not notarized (macOS) or
  not Authenticode-signed (Windows). The release notes state how each build is signed; the
  SHA-256 of every file is published with the release.
- Denial of service by someone on the same local network, and anything that needs a
  vulnerability in the operating system, the system webview or Rust's standard library.
- Reports from automated scanners without a way to exploit the finding here. Known advisories
  in dependencies are tracked by the Advisories workflow; `.cargo/audit.toml` lists the ones
  accepted and why.
