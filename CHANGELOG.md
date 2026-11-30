# 更新日志

Lightning 的重要变更，新版本在前。格式参照 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，
版本号遵循 [语义化版本](https://semver.org/lang/zh-CN/)。每个版本的这一节就是它在 GitHub 上的发布说明，
也是应用内更新显示的内容，所以请写给使用应用的人看。0.1.0 的说明按发布时的原文保留（英文），之后的版本用中文写。

发布时把 `## [Unreleased]` 改成 `## [<版本>] - <YYYY-MM-DD>`，并在上面新开一个空的 `## [Unreleased]`
（见 CONTRIBUTING.md 的「发布」）。

## [Unreleased]

## [0.2.0] - 2026-11-30

### 新增

- 联系人：除了自己的设备，现在可以添加其他人为联系人，直接把文件发给对方，不需要链接。「设备」页改为「设备与联系人」，
  用邀请添加（⌘N 邀请联系人，⇧⌘N 添加设备；Windows 上用 Ctrl）：把邀请码或二维码给对方，对方粘贴或输入后双方
  各自保存对方，邀请 10 分钟内有效。成功传过文件的人会出现在「建议添加」里；联系人可以重命名、屏蔽或移除，
  也可以为单个联系人打开「始终接收」。
- 发给联系人或设备的文件，对方不在线时会排队，对方上线后自动发出，24 小时内有效。「发送」页的磁贴和「正在发送」
  列表会显示等待接收、上线后发送、进度、已送达或未被接收，可以取消，或改为复制链接。快速发送窗口也可以选联系人。
- 收到的请求：别人发来、需要你确认的文件出现在窗口顶部的请求条里（接受、忽略、详情），也列在「活动」页。
  同时会发通知（几秒内的多个请求合成一条），托盘图标显示红点，macOS 的 Dock 图标显示数量，Windows 的任务栏按钮
  显示一个标记。点通知会打开对应的请求或传输记录。
- 「活动」页的进度更清楚：显示速度和剩余时间，连接中断时说明正在重新连接，正在保存时不能取消；每条传输标出经过
  局域网、直连、中转、云存储还是手机，经代理时也会注明。失败的记录说明原因，并给出能做的事（重试、打开相应的设置等）。
- 你的名字：可以设置一个显示给联系人的名字（首次引导里也可以填），也可以在隐私设置里关掉，不显示给任何人。
- 设置重新分类：接收（保存位置、谁可以向你发送请求、无需确认的大小上限）、剪贴板、网络（代理、中转服务器、
  连接测试、在局域网中查找设备）、云存储（可以添加多个，选一个用于云投递）、隐私和更新。
- 云存储不再只限 OpenList：任何 WebDAV 服务器（如 Nextcloud、群晖）都可以用来存放云投递。设置里「测试连接」会说明
  这个账号能不能生成发给别人的链接；不能生成链接的服务器只能在登录了同一账号的自己的设备之间投递。
- 云存储的密码改存在系统钥匙串（macOS 钥匙串、Windows 凭据管理器）里，不再写在配置文件中。升级时自动迁移；
  迁移前会把原来的配置文件原样保存为数据目录里的 `config.toml.0.1.bak`（只有你自己能读，里面有原来的明文密码），
  需要退回 0.1.0 时可以用它恢复，不需要时可以删掉。
- 大文件的云投递更快：超过 64 MiB 的加密存档分成几片存放，同时上传最多 4 片，接收时也同时下载几片。
- 网络代理：自动使用系统代理（含自动代理配置 PAC），也可以手动指定 HTTP、HTTPS 或 SOCKS5 代理，或完全不用代理；
  兼容 TUN 模式的代理软件。本机和局域网的连接永不经过代理。代理密码存在系统钥匙串里。设置里可以测试连接，
  看中转服务器、云存储和更新各走哪条路、要多久。
- 自定义中转服务器可以有多个，每个可带令牌（存在系统钥匙串里），与默认的中转服务器一起按延迟选用。
- 远距离传输更快：更大的 QUIC 窗口，大文件同时用多条流下载；可在配置中选择拥塞控制算法。
- 联系人的在线状态：能看到已接受的联系人现在是否在线。你也可以在隐私设置里关掉，不让联系人看到你是否在线；
  从 0.1.0 升级上来时保持开启，与 0.1.0 的行为相同。
- 复制自己分享的链接（点「复制链接」、创建分享后自动复制，或从别处复制）时，它也会出现在同一局域网内你其他电脑的
  剪贴板上（这些电脑开着剪贴板同步时），方便在那台电脑上粘贴发出。它仍然不进任何一台电脑的剪贴板记录。对方电脑
  也需要 0.2.0 或更新版本，0.1.0 收不到。令牌、邀请码、密钥等其他由 Lightning 复制的内容照旧不同步。
- 「添加 iOS 快捷指令」向导（「设备与联系人」→「添加设备」→「手机」→ iPhone）：全程在电脑上显示二维码、在 iPhone 上扫码，
  不用拷文件。依次安装描述文件（本机根证书 + 主屏幕上的 Lightning 图标）、在设置里信任根证书、检查连接、添加预制的
  「发送剪贴板」「拉取剪贴板」「发送文件」快捷指令，最后扫一次连接二维码，快捷指令第一次连上时向导显示「已连接」。
- 剪贴板可以一键「清空历史」：托盘弹窗和「剪贴板」页都有（也可以按 ⇧⌘⌫ / Ctrl+Shift+Backspace），
  确认后删除所有未置顶的记录，置顶的会保留。系统剪贴板里当前的内容不受影响；清空后再复制同样的文字会重新记录。
- 「活动」→「分享中」里已结束的分享可以删除了：每条都有删除按钮（也可以按 Delete 或 ⌘⌫ / Ctrl+Backspace），
  「清除已结束」一次清掉全部。只删除记录，你的文件不会被删除；还在进行或仍有人在下载的分享要先结束。
  下载次数已用完、但最后一次下载可能还在进行的链接，在这里也可以「停止分享」。云投递的分享在云存储上的副本
  没能删除时（例如那个云存储已不再配置），列表里会注明：删除记录后副本仍留在云存储上，需要手动删除。

### 变更

- **新的加密云链接需要 0.2.0 或更新版本才能接收。** 用 0.1.0 打开时，它会说这个链接由更新版本的 Lightning 生成，
  请对方先更新。0.1.0 生成的链接和保存的数据在新版本里照常可用。
- macOS 最低版本改为 13.3（界面用到了 macOS 13.3 起自带的 WebKit 的功能）。还在 13.0–13.2 的 Mac 请先在
  「软件更新」里升级系统。
- 局域网服务新增一张由每台电脑自己的根证书签发的证书，用于按 `<电脑名>.local` 访问的连接（证书密钥和配对二维码里的
  指纹不变；按 IP 地址访问时仍是原来的证书，已打开过的手机网页不会再提示证书警告）。根证书只能为这台电脑自己的
  `.local` 名字担保，不能为其他设备、其他 `.local` 名字、IP 地址或网站担保（已在 iPhone 上验证 iOS 会执行这一限制）。
  iPhone 信任它之后，电脑换网络、证书重新签发都不用再次信任；电脑改名后需要重新安装描述文件，Lightning 会提示。
- 手机配对二维码默认用 `<电脑名>.local` 地址（IP 地址的二维码仍可在「地址」里选，只在手机打不开 `.local` 名字的网络里用），
  这样在 iPhone 上配对后从主屏幕图标打开也是已配对、没有证书警告。「添加 iOS 快捷指令」向导第 3 步可以直接配对主屏幕
  图标打开的页面；之前按 IP 地址配对过的手机网页会提示「改用 <电脑名>.local 打开」，点一下即可换过去，仍是同一台设备
  （待取文件和设置都保留）。
- 「活动」→「分享中」只列出正在进行的分享，标签上的数字也只算这些；已过期、已停止、已用完的分享收进底部默认折叠的
  「已结束的分享」里（展开状态在本次运行中会被记住）。已过期但还没被自动清理的分享也算已结束。

### 修复

- 局域网服务正在运行时给电脑改名，`<电脑名>.local` 会立即改用新名字（以前要重启 Lightning 才会改用新名字广播，
  在此之前按新名字连不上）。之前在 iPhone 上安装过描述文件的话，改名后会立即提示重新安装，不用等到下次启动。
- 电脑名去掉中文等字符后以连字符开头时（例如「张三-MacBook」），局域网服务的 `.local` 名字不再以连字符开头。
  以前这样的名字放不进证书，每次启动都会重新签发证书。

### 安全

- 密码绝不经其他电脑上的代理以明文发送：使用 `http://` 的存储服务器经远端代理时，Lightning 拒绝发送密码并提示改用
  `https://`。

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
