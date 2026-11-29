# Changelog

Notable changes to Lightning, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow
[Semantic Versioning](https://semver.org/). The section of a release is its release text on
GitHub and what the in-app updater shows, so write it for the people who use the app.

When releasing, rename `## [Unreleased]` to `## [<version>] - <YYYY-MM-DD>` and add a new
empty `## [Unreleased]` above it (see CONTRIBUTING.md, Releasing).

## [Unreleased]

## [0.1.2] - 2026-11-29

### 新增

- 「添加 iOS 快捷指令」向导（「设备」→「添加设备」→ iPhone）：全程在电脑上显示二维码、在 iPhone 上扫码，不用拷文件。依次安装描述文件（本机根证书 + 主屏幕上的 Lightning 图标）、在设置里信任根证书、检查连接、添加预制的「发送剪贴板」「拉取剪贴板」「发送文件」快捷指令，最后扫一次连接二维码，快捷指令第一次连上时向导显示「已连接」。
- 剪贴板可以一键「清空历史」：托盘弹窗和「剪贴板」页都有（也可以按 ⇧⌘⌫ / Ctrl+Shift+Backspace），
  确认后删除所有未置顶的记录，置顶的会保留。系统剪贴板里当前的内容不受影响；清空后再复制同样的文字会重新记录。
- 「活动」→「分享中」里已结束的分享可以删除了：每条都有删除按钮（也可以按 Delete 或 ⌘⌫ / Ctrl+Backspace），
  「清除已结束」一次清掉全部。只删除记录，你的文件不会被删除；还在进行或仍有人在下载的分享要先结束。
  下载次数已用完、但最后一次下载可能还在进行的链接，在这里也可以「停止分享」。云端分享在 OpenList 上的副本
  没能删除时（例如 OpenList 已不再配置），列表里会注明：删除记录后副本仍留在云端，需要到 OpenList 上手动删除。

### 变更

- 局域网服务新增一张由每台电脑自己的根证书签发的证书，用于按 `<电脑名>.local` 访问的连接（证书密钥和配对二维码里的指纹不变；按 IP 地址访问时仍是原来的证书，已打开过的手机网页不会再提示证书警告）。根证书只能为这台电脑自己的 `.local` 名字担保，不能为其他设备、其他 `.local` 名字、IP 地址或网站担保（已在 iPhone 上验证 iOS 会执行这一限制）。iPhone 信任它之后，电脑换网络、证书重新签发都不用再次信任；电脑改名后需要重新安装描述文件，Lightning 启动时会提示。
- 「活动」→「分享中」只列出正在进行的分享，标签上的数字也只算这些；已过期、已停止、已用完的分享收进底部默认折叠的「已结束的分享」里（展开状态在本次运行中会被记住）。已过期但还没被自动清理的分享也算已结束。

### 修复

- 局域网服务正在运行时给电脑改名，`<电脑名>.local` 会立即改用新名字（以前要重启 Lightning 才会改用新名字广播，在此之前按新名字连不上）。之前在 iPhone 上安装过描述文件的话，改名后会立即提示重新安装，不用等到下次启动。
- 电脑名去掉中文等字符后以连字符开头时（例如「张三-MacBook」），局域网服务的 `.local` 名字不再以连字符开头。以前这样的名字放不进证书，每次启动都会重新签发证书。

## [0.1.1] - 2026-11-29

### 新增

- macOS：可以把文件和文件夹（一次多个也行）拖到 Dock 上的 Lightning 图标上发送，Lightning
  没在运行时也可以，会打开快速发送窗口。Lightning 不会因此成为任何文件的默认打开方式。
- 托盘的剪贴板弹窗里也能删除剪贴板记录了。
- 「活动」页的传输记录可以手动删除：每条记录都有删除按钮（也可以按 Delete 或 ⌘⌫ / Ctrl+Backspace），
  「清除已完成」一次清掉所有已结束的记录。只删除记录，收到的文件不会被删除；还在进行的传输要先停止。

### 变更

- Windows：资源管理器右键菜单的「用 Lightning 发送」现在默认开启，从 0.1.0 升级也会自动加上；
  在设置里移除后会被记住，不会再自动加回来。卸载 Lightning 时会一并移除这个菜单项。
  在 0.1.0 里移除过这个菜单项的用户，升级后会再看到它一次（0.1.0 没有记下这个选择），在设置里再移除一次即可。
- Windows：右键菜单的「用 Lightning 发送」一次最多可以发送 100 个文件或文件夹（以前超过 15 个菜单就不显示）。
  超过 100 个时资源管理器只会交给 Lightning 其中一个，更多文件请直接拖进快速发送窗口。
- 选择文件的对话框会从你上次选择文件的文件夹打开（那个文件夹不在了就从「下载」打开），第一次从
  「下载」文件夹打开，不再打开 Lightning 的安装目录。

### 安全

- Windows：Lightning 的数据文件夹（密钥、设置、状态数据库、日志和传输缓存）现在只有你自己和系统
  能访问，不再继承用户目录的权限（那样管理员也能读取）。已有的安装会在下次启动时修正；下载文件夹里
  收到的文件不受影响。用 `--data-dir` 指定一个已经放着其他文件的文件夹时，命令行版不会改动它的权限。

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
