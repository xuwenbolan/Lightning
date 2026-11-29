# Changelog

Notable changes to Lightning, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow
[Semantic Versioning](https://semver.org/). The section of a release is its release text on
GitHub and what the in-app updater shows, so write it for the people who use the app.

When releasing, rename `## [Unreleased]` to `## [<version>] - <YYYY-MM-DD>` and add a new
empty `## [Unreleased]` above it (see CONTRIBUTING.md, Releasing).

## [Unreleased]

## [0.1.0] - 2026-11-29

Lightning v2, a rewrite of the earlier Go version in Rust, Tauri 2 and iroh.

### Added

- Desktop app for Windows 11 (x64) and macOS 13+ (Apple silicon) in Simplified Chinese and
  English, with light/dark themes, native window translucency, a tray clipboard popup, a Quick
  Send window, global shortcuts, launch at login, an optional Windows File Explorer "Send with
  Lightning" menu item (added from Quick Send), arrival notifications, and reveal or open in Finder and File Explorer.
- Peer-to-peer file and folder sharing over iroh QUIC: compact `lightning://v2/` links (without
  IP addresses), local-network mDNS discovery, direct hole punching and relay fallback (or a
  custom relay), optional password, expiry, download limit or burn-after-read, live progress,
  cancellation, automatic retry and resume on dropped connections, and shares restored on start.
- Paired desktops: mutual pairing with a one-time 10-minute invite (`lightning://invite/v1/`),
  direct sends that queue while a device is offline and save automatically or ask first, and
  text clipboard sync (up to 1 MiB) with searchable, pinnable history. The clipboard syncs only
  between desktops on the same local network, never through a relay or over the internet.
- People: add someone else's computer as a contact with the same kind of invite. What a
  contact sends arrives as a request to accept or ignore, unless you choose to always accept
  from them.
- Phones on the local network: on-demand HTTPS service with one-time QR pairing codes (and QR
  reconnect when the computer's address changes), a bilingual web page for Android and iPhone
  (resumable uploads, queued downloads with folders zipped, one-tap clipboard send and copy),
  and dedicated credentials for iOS Shortcuts. Transfers with a phone can be stopped from the
  computer; the phone page then shows that the computer cancelled it.
- Cloud drop on an OpenList / WebDAV server: upload files or folders for offline pickup as
  end-to-end encrypted (`XChaCha20-Poly1305`) archives or plain browser links, with automatic
  remote deletion when a share is stopped or expires.
- Command-line tool (`lightning`) sharing the desktop data folder: send, receive, archive,
  manage shares and devices, pair phones or run a background daemon; read-only commands
  (`status`, `shares`, `devices`, `history`) work while the desktop app is open.
- Signed in-app updates (with optional GitHub mirror and HTTP/SOCKS5 proxy, waiting for active
  transfers before restarting), a macOS Homebrew cask, redacted diagnostics export, automatic
  retention cleanup of old history and logs, and opt-in anonymous telemetry (off by default,
  requires a configured server, respects `DO_NOT_TRACK=1`).

### Security

- Share rules (password with attempt throttling, expiry, download count, revocation) are
  enforced at the `iroh-blobs` data layer via short-lived per-device leases, including for
  paired desktops; stopping or expiring a share cuts transfers in flight.
- Received files and extracted archives stage to temporary paths, sanitise names and never
  overwrite existing files or follow symlinks; one-click open only launches document and media
  types; password-manager copies and Lightning's own copied links or tokens are never recorded
  or synced.
- Local keys, state database and logs use owner-only permissions on Unix; desktop windows run
  under a strict CSP and per-window command allowlists without exposing stored passwords to the
  webview; the LAN bridge enforces HTTPS for Bearer tokens, Host/Origin checks and pairing rate
  limits.
- A pasted invite is shown before it is used: who made it, whether it adds a trusted device or
  a contact, and until when it works. Nothing is added until you accept.
