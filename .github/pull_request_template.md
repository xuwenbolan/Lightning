## What and why

<!-- What changes for the user, and why. Link the issue if there is one. -->

## Checks

<!-- CI runs all of these; see CONTRIBUTING.md for the commands. -->

- [ ] Tests cover the change (a regression test for a fix, where it can be tested).
- [ ] Rust types or commands the frontend sees changed: `src/lib/tauri.ts` and `generate_handler!` updated.
- [ ] Settings, database rows, links or control messages changed: older data still loads (serde defaults, fixtures untouched).
- [ ] Nothing new in telemetry or info-level logs names files, devices, URLs, clipboard text, node ids or secrets.
- [ ] User-visible change: a line under `## [Unreleased]` in `CHANGELOG.md`.
