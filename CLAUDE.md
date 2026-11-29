# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## 项目

Lightning v2：跨生态的文件传输与剪贴板同步桌面工具（Windows 11 x64、macOS Apple Silicon，iOS 通过快捷指令接入）。技术栈为 Rust、Tauri 2 和 iroh。旧版 Go 实现保留在分支 `legacy-go` 和标签 `v0.0.2-go-legacy`，不要再引入 Go 代码。

## 命令

CI 在 ubuntu、windows、macos 上运行以下命令，必须全部通过：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings   # 警告视为错误
cargo test --workspace
```

- 单个 crate 的测试：`cargo test -p lightning-net`
- 单个测试：`cargo test -p lightning-core end_to_end_core_p2p_seeding_and_ios_bridge`
- CLI：`cargo run -p lightning-cli -- --help`（子命令：`send`、`archive`、`recv`、`pair-ios`、`daemon`、`status`）

桌面端（`apps/desktop`）：

```bash
cd apps/desktop
npm install
npm run build        # tsc --noEmit && vite build（CI 跑的就是这个）
npm run typecheck
npm run dev          # 只启动 Vite，端口 1420
```

`apps/desktop/src-tauri` **不在** Cargo workspace 内：它声明了自己的空 `[workspace]`，并构建到自己的 `target/`。因此 `cargo clippy --workspace` 和 `cargo test --workspace` 不会编译它，需要单独检查：`cd apps/desktop/src-tauri && cargo check`。推送 `v*` 标签时由 `tauri-action` 构建发布包（见 `.github/workflows/release.yml`）。

## 架构

crate 依赖层次（下层 crate 不得依赖上层）：

```
lightning-proto      纯类型：SharePolicy/ShareRecord、LightningTicket（URI 编解码）、
                     ControlMessage + CONTROL_ALPN、ClipboardItem、TrustedDevice、TelemetryEvent
lightning-crypto     BLAKE3、XChaCha20-Poly1305 分块流式加密（E2EE 存档）、Argon2/Token
lightning-storage    SQLite 状态库（rusqlite，Arc<Mutex<Connection>>，迁移在 db.rs）、
                     防 Zip Slip 的流式打包、OpenList WebDAV 后端
lightning-net        iroh P2pNode：iroh-blobs + 自定义控制协议（lightning/ctrl/1）
lightning-bridge     Axum 局域网 HTTP 服务 + mDNS + 供 iOS 快捷指令使用的内置网页
lightning-core       LightningService：编排以上所有模块
lightning-cli / apps/desktop/src-tauri   基于 LightningService 的薄前端
```

### 委托反转
`lightning-net` 和 `lightning-bridge` 不知道数据库和配置的存在，它们通过 trait 回调应用层：`ControlDelegate`（net/control.rs：分享授权、剪贴板推送）和 `BridgeDelegate`（bridge/server.rs：校验 token、剪贴板、上传）。`lightning-core/src/service.rs` 实现了这两个 trait（`CoreControlDelegate` 和 `CoreBridgeDelegate`），并在 `LightningService::start_with_options` 中完成装配。`NoopControlDelegate` 是供测试和独立 CLI 使用的放行桩实现。

### P2P 分享安全模型（重要）
下载分享分两步（`P2pNode::download_share`）：
1. 接收方连接 `CONTROL_ALPN` 发送授权请求，发送方的 `ControlDelegate` 按 `SharePolicy` 校验（密码、TTL、最大下载次数、是否已撤销）。
2. 校验通过后，发送方为 `(remote_node_id, root_hash)` 授予限时租约（`DataAccessAuthorizer::grant_lease`），接收方再通过 `iroh_blobs::ALPN` 拉取数据。

`DataAccessAuthorizer` 在 iroh-blobs 的 provider 事件上强制执行这一规则：除非对方是信任节点，否则拿着原始 ticket 直接连 blobs ALPN 必须失败。`node.rs` 中有测试专门验证这种绕过会被拒绝。修改分享和传输相关代码时必须保持这个不变量。

有两个信任圈：信任设备（免确认接收、剪贴板同步，通过 `set_trusted_nodes`/`add_trusted_node` 注册）和外部访客分享（严格按单个分享的策略限制）。

信任设备之间的直接发送（`LightningService::send_to_device`）：发送方建分享后发 `ControlMessage::OfferShare`，接收方 `CoreControlDelegate::on_share_offer` 只在对方是信任设备、开启了自动接收、且 ticket 指向发送方自己时才接受，随后仍走上面的授权 + 租约流程下载。桌面设备通过设备代码（`DeviceCode`，`lightning://device/v1/…`）互相添加，信任是双向各自添加的。在线状态由后台定时 ping（`refresh_presence`）得出，以 `AppEvent::DevicePresence` 推给前端。

剪贴板同步：`LightningService::start` 会额外启动 `spawn_clipboard_watcher`（轮询系统剪贴板，`start_with_options` 不启动，测试不会碰真实剪贴板）。新的本地复制经 `share_local_clipboard_text` 记入历史，并以 `ClipboardPush` 发给开启了 `sync_clipboard` 的信任桌面。接收方在 `on_clipboard_push` 中同时检查设备级开关和全局的 `clipboard.enabled`/`sync_with_trusted_devices`。回环由 `ClipboardEchoGuard` 和"与最新一条哈希相同则跳过"共同防止。目前只同步文本（≤ 1 MiB）。

### 投递模式
`ShareMode`：`p2p_instant`、`p2p_seeding`（iroh-blobs），以及 `open_list_archive`（上传到 WebDAV，分 `e2ee` 流式加密和 `plain_direct` 直链两种）。`LightningService::receive_ticket` 根据解码出的 `LightningTicket` 变体分派处理。

### 桌面端
- `src-tauri/src/lib.rs` 启动 `LightningService`，把 `service.subscribe()` 收到的每个 `AppEvent` 以 Tauri 事件 `lightning://event` 转发给前端，并注册 `commands.rs` 中的命令。
- `src/lib/tauri.ts` 中是**手写的** Rust serde 类型的 TypeScript 镜像（`ShareMode`、`ChannelKind` 等 snake_case 枚举，`AppConfig` 等）以及 `invoke` 封装。修改 `lightning-proto`、`lightning-core`（`AppEvent`、`AppConfig`）中的 serde 类型或命令签名时，要同步更新 `tauri.ts` 和 `generate_handler!` 列表。
- 文件缩略图：`src-tauri/src/thumbnail.rs` 注册 `thumb` URI scheme，用系统能力渲染（macOS `QLThumbnailGenerator`，Windows `IShellItemImageFactory`，只要内容预览、不要类型图标），前端用 `FileThumb` + `thumbnailSrc()`。只允许预览出现在传输记录 `local_path` 或分享 `source_paths` 中的路径。`local_path` 只在本机使用，不得发给对端。
- 窗口：`main` 主窗口和 `quick-popup` 浮窗（`/?view=quick-popup`），在 `App.tsx` 中按路由区分。中英文案在 `src/lib/i18n.ts`。

### 遥测
`lightning-proto/src/telemetry.rs` 中的 `TelemetryEvent` 是封闭白名单，设计上无法表示任何 PII。不要添加 IP、设备名、文件名、剪贴板内容、URL、凭据、NodeID 或密码等字段；用粗粒度分桶（如 `SizeBucket`）代替精确值。必须尊重 `DO_NOT_TRACK=1`。
