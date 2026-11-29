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
- CLI：`cargo run -p lightning-cli -- --help`（子命令：`send`、`archive`、`recv`、`revoke`、`shares`、`devices`、`history`、`add-device`（用邀请链接配对）、`send-to`、`pair-phone`（别名 `pair-ios`）、`daemon`、`status`）。只读命令（`status`/`shares`/`devices`/`history`）经 `LocalView` 读取数据目录，可与桌面端并存；其余命令用 `start_configured` 启动服务，数据目录被占用时以 `already_running` 失败

桌面端（`apps/desktop`）：

```bash
cd apps/desktop
npm ci
npm run build        # tsc --noEmit && vite build
npm test             # node --test 的前端测试（需要 Node 22.18+，CI 用 .node-version 的 24）
npm run typecheck
npm run dev          # 只启动 Vite，端口 1420
npm run tauri -- build --debug --no-bundle   # 完整的桌面端构建（CSP 违规只在真实构建里出现）
```

`apps/desktop/src-tauri` **不在** Cargo workspace 内：它声明了自己的空 `[workspace]`，并构建到自己的 `target/`。因此 `cargo clippy --workspace` 和 `cargo test --workspace` 不会编译它，需要单独检查：`cd apps/desktop/src-tauri && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked`；macOS 专用代码在 Linux 上用 `mac-check.sh` 做类型检查。CI 在三个系统上都构建桌面端。

发布与仓库检查：`python3 -m unittest discover -s packaging/scripts/tests`、`python3 packaging/scripts/check_versions.py`（各处版本号、rust-version、cask）。推送 `v*` 标签即发布（`.github/workflows/release.yml`，不用 tauri-action；`workflow_dispatch` 是演练模式），流程见 CONTRIBUTING.md。

## 架构

crate 依赖层次（下层 crate 不得依赖上层）：

```
lightning-proto      纯类型：SharePolicy/ShareRecord、LightningTicket（URI 编解码；share_link.rs：
                     不含 IP 的 lightning://v3/ 紧凑链接 + find_in_text 从整段文字里找链接）、
                     ControlMessage + CONTROL_ALPN、ClipboardItem、TrustedDevice、TelemetryEvent
lightning-crypto     BLAKE3、XChaCha20-Poly1305 分块流式加密（E2EE 存档）、Argon2/Token
lightning-storage    SQLite 状态库（rusqlite，Arc<Mutex<Connection>>，db/mod.rs 管连接和迁移，
                     每张表一个文件 db/*.rs）、
                     防 Zip Slip 的流式打包、OpenList WebDAV 后端、
                     safe_path.rs（对端给的文件名：清洗、不重名的落盘名、临时文件名）
lightning-net        iroh P2pNode：iroh-blobs + 自定义控制协议（lightning/ctrl/1）。
                     node.rs（启动、blob store 的打开/挪开重建、node.key、访问器、控制消息）、
                     seed.rs（seed_share + 分享内容的标签）、manifest.rs（空目录、可执行位）、
                     download.rs（download_share_from / fetch_share：先取清单与每个文件的末块得到真实总量，
                     断线按 RetryPolicy 重试并从已有数据续传，暂存目录 + 不覆盖地落盘、超时、丢弃 future 即取消）、
                     progress.rs（ProgressSink：下层随时写最新进度，上层按自己的节奏取样）、
                     lan.rs（mDNS 局域网发现，写入节点的地址提示 MemoryLookup）、authorizer.rs（DataAccessAuthorizer +
                     provider 事件闸门）、control.rs（控制协议）、error.rs（NetError）
lightning-bridge     Axum 局域网 HTTP 服务 + mDNS + 供 iOS 快捷指令使用的内置网页
lightning-core       LightningService：编排以上所有模块
lightning-cli / apps/desktop/src-tauri   基于 LightningService 的薄前端
```

### 委托反转
`lightning-net` 和 `lightning-bridge` 不知道数据库和配置的存在，它们通过 trait 回调应用层：`ControlDelegate`（net/control.rs：分享授权、剪贴板推送）和 `BridgeDelegate`（bridge/delegate.rs：校验 token、剪贴板、上传与下载的 `TransferSession`）。`lightning-core/src/delegates/` 实现了这两个 trait（`CoreControlDelegate` 和 `CoreBridgeDelegate`），并在 `LightningService::start_with_options`（`service/mod.rs`）中完成装配。委托在服务存在之前就要交给 `P2pNode`，所以它们不能回调服务：两边共享一个 `Arc<CoreState>`（`state.rs`），委托只做分发，逻辑写成 `impl CoreState`，放在 `service/` 下对应功能的文件里。`NoopControlDelegate` 是供测试和独立 CLI 使用的放行桩实现。

### lightning-core 的模块划分
```
service/mod.rs       LightningService 的装配、关闭、配置和小型访问器
service/shares.rs    创建 / 恢复 P2P 分享，撤销 / 过期清理 / 列出分享
service/authorize.rs 下载授权（CoreState::authorize_share）与数据层租约的发放
service/openlist.rs  OpenList：归档上传、接收、撤销时删除远端文件、连接测试
service/transfers.rs 接收 ticket（分派 + P2P 接收；OpenList 的接收函数在 openlist.rs），
                     ActiveTransfer（活动计数 + Activity 行 + run：节流进度、按 task id 取消）
service/peers.rs     记住信任桌面上次的地址，启动时交给节点
service/devices.rs   信任桌面、在线状态
service/offers.rs    直接发送给设备 / 联系人（发送队列与重试）、收到的请求（接受 / 忽略 / 限额）
service/bridge.rs    局域网 bridge 何时监听、BridgeStatus、经 bridge 的传输会话
service/pairing.rs   手机配对、bridge token 登录
service/ios_setup.rs iPhone 设置向导：描述文件（bridge 根证书 + Web Clip）、预制快捷指令的一次性下载
service/outbox.rs    发给手机的待取队列
service/clipboard_sync.rs  剪贴板监听、历史、收发同步
service/background.rs      周期任务（spawn_periodic）
service/tests/       驱动完整服务的集成测试，每个功能一个文件
config/              配置类型（mod.rs）与 config.toml 的读写和修复（file.rs）
error.rs             ErrorCode / AppError：给前端的机器可读错误码
events.rs            AppEvent、StartupNotice
```

几条贯穿各模块的约定：
- 写入 SQLite 的结构体（`ShareRecord`、`TrustedDevice`、`ClipboardItem`、`OutboxItem`、`TransferProgressEvent`）和 `AppConfig` 新增字段必须带 serde 默认值；`lightning-proto/tests/fixtures/baseline/` 是 0.1.0 写出的冻结样本，不要修改。数据库结构变更追加到 `db/mod.rs` 的 `MIGRATIONS` 末尾。
- 修改已有的设备 / outbox / 分享行用 `StateDb::update_*`（读改写在一个事务里，绝不插入），不要"先读后整行写回"：否则会把刚被删除的设备写回来。记录"设备刚刚有动静"统一用 `CoreState::mark_device_seen`：返回 `None` 表示设备已被移除（不再信任），写不进时间戳不算移除。
- 只有 `LightningService::start`（及 `start_configured` 且 `system_clipboard: true`）接真实的系统剪贴板（`SystemClipboard::attached()` + 监听线程）；`start_with_options`（所有测试）拿到的是 `SystemClipboard::detached()`。收到其他设备的文本一律走 `state.clipboard.system.set_text`，测试不得读写真实剪贴板；监听逻辑用 `clipboard/watch.rs` 的 `Watcher` 配合假的 `ClipboardSource` 测试。
- 接收绝不覆盖：所有接收路径（P2P、OpenList、zip 解压、手机上传）都先写进目标目录里的临时名/暂存目录，再以不重名的最终名（`name (2).ext`）落盘，不跟随最终路径上的符号链接；对端给的名字一律经 `lightning_storage::safe_path` 按本机平台的规则清洗：相对路径用 `sanitize_relative_path`，只代表一个文件的名字（上传、链接里的文件名，可能带着对方的路径）用 `sanitize_leaf_name`；一次放很多条目（分享、zip）时用 `NamePicker` 取名，开销有上限；临时名由 `temp_sibling` 生成、`is_temp_name` / `is_temp_sibling` 识别。不要再写第二个清洗函数。
- blob store 开着 GC：内容只靠标签保留。每个分享一个标签 `share-<id>`（`P2pNode::seed_share`），分享结束时由 `service/shares.rs` 的 `release_share_content` / `release_ended_share_content` 释放；下载只在导出完成前持有临时标签；启动时 `reclaim_blob_store` 只保留活动分享的标签。绝不按哈希删内容（两个分享可能是同一份内容）。
- 日志里不写完整的 node id、分享 id 或根哈希（三者合起来就是一张可用的 ticket）：用 `fmt_short()` / 短 id。
- 数据目录只给当前用户（`lightning-core/src/private_files.rs`，每次启动都检查并修复旧安装）：Unix 上目录 0700、私密文件 0600；Windows 上数据目录有一份受保护（不继承上级）的 DACL，只有当前用户（进程令牌的 SID）和 SYSTEM 完全控制，带 OI|CI，目录里新建的一切自动继承（`windows_acl.rs`），不含 Administrators。在数据目录里新建文件不需要额外代码，但不要从别处把文件挪进来（挪动保留原 ACL）；失败只记 warning，并写进诊断包的 `data_dir_protection`。收到的文件（下载目录）不改权限。
- 传输用 `ActiveTransfer::begin`（发送前的准备用 `begin_preparing`，成功后 `prepared` 删掉该行），以 `complete` / `fail` 结束；提前返回、取消、panic 都会在 Drop 里收尾。耗时的工作放进 `transfer.run(progress, work)`：进度约每秒 5 次推给前端（只在状态 / 阶段变化时写库），`LightningService::cancel_transfer(task_id)` 让它以 `cancelled` 结束。被取消的工作就是被丢弃的 future，所以下层每一步都必须在 Drop 时清理干净。已完成的工作不会因同时到来的取消被丢弃；工作在 `TransferProgress::committing` 置位后（接收在给文件起最终名字）不再可取消，会跑完。
- 新分享的链接是 `SeededContent::link`（v3，只有节点 id + relay 提示，不含 IP）；发给信任设备的 offer 用 `device_offer_uri`（v2，带地址，0.1.0 也能读）。读链接一律 `LightningTicket::find_in_text` / `ShareSource::from_ticket`，两种版本都要支持。
- 用户会遇到的失败要带错误码：`AppError::new(code, ..)` 或 `.with_code(code)`；下层 crate 的类型化错误由 `ErrorCode::of` 自动归类。

### P2P 分享安全模型（重要）
下载分享分两步（`P2pNode::download_share`）：
1. 接收方连接 `CONTROL_ALPN` 发送授权请求，发送方的 `ControlDelegate` 按 `SharePolicy` 校验（密码、TTL、最大下载次数、是否已撤销）。
2. 校验通过后，发送方为 `(remote_node_id, root_hash, share_id)` 授予限时租约（`DataAccessAuthorizer::grant_lease`），接收方再通过 `iroh_blobs::ALPN` 拉取数据。

`DataAccessAuthorizer` 在 iroh-blobs 的 provider 事件上强制执行这一规则：没有租约的节点拿着原始 ticket 直接连 blobs ALPN 必须失败，**信任设备也不例外**（数据层没有信任节点的旁路，设备和访客一样先授权、拿租约）。事件闸门是 `lightning-net/src/authorizer.rs` 的 `spawn_provider_gate`，同一文件中有测试专门验证这种绕过会被拒绝。修改分享和传输相关代码时必须保持这个不变量。

授权与分享结束（`lightning-core/src/service/authorize.rs`）：
- 所有"数据库状态变化 + 租约变化"都在 `SharesState` 的同一把闸门内完成：授权（复查 + 计数 + 发租约）和分享结束（撤销、过期、用尽、源文件丢失都走 `CoreState::end_share`：改状态 + 删 grant + 撤租约 + 切断正在进行的传输）。Argon2 在闸门外的 `spawn_blocking` 中运行，数据库出错一律拒绝。不要绕过 `end_share` 直接改分享状态。
- 下载次数按节点计，在授权时计一次并持久化在 `share_grants`（`StateDb::update_share_and_grant`）：同一节点重复授权不再计数、不延长租约截止时间，因此一次性链接中断后可由同一节点重试 / 续传，重启后也一样。
- 租约最长不超过分享的过期时间；接收方把全部内容收完（以 close code 0 关闭 blobs 连接，见 `lightning-net/src/serve.rs`）后租约立即结束。租约表有上限（4096），满了时由持有租约最多的分享让出最旧的租约，而不是拒绝所有人。发送方会切断停滞的下载（2 分钟没有进展，或发完后 30 分钟仍未确认）。
- 密码错误按节点和按分享限流（`service/password_throttle.rs`），被限流的尝试以 `too_many_attempts` 拒绝且不做校验。
- 发送方每个远端下载有一条 Activity 记录（`service/serving.rs`，数据来自 `lightning_net::ServeObserver`），只有接收方确认收完才算完成。
- 控制通道（`lightning-net/src/control.rs`）把每个连接都当作不可信：读消息前按对方身份定大小上限（非信任设备 64 KiB），读、处理、回复都有超时，按节点和陌生人总数限制并发连接，拒绝日志限频且不记录对方发来的内容。外发请求有连接和应答超时，错误类型为 `ControlError`。新消息类型必须能被旧版本解码为 `ControlMessage::Unknown`，新字段一律带 serde 默认值。

信任圈互不重叠：信任设备（用户自己的设备：免确认接收、剪贴板同步；信任只是 `trusted_devices` 中的一行，控制通道据此放宽单条消息大小上限）、联系人（People，`contacts` 表，其他人：没有剪贴板、数据层不信任、不满足任何"是不是信任设备"的判断）和外部访客分享（严格按单个分享的策略限制）。同一个节点 ID 最多是一台设备，且不会同时是联系人：两张表的节点 ID 列各有 UNIQUE 索引，触发器禁止为设备节点写联系人行，配对为设备时删除其联系人行（迁移 3）。

直接发送（`service/offers.rs`，`send_to_device` 和 `send_to_contact` 共用一套引擎）：发送方先 ping（对方已删除本设备则在导入前就失败），再建一个只给对方节点的分享（`ShareRecord.audience_node_id`，`origin = direct_send`，不出现在 `list_shares`、不发 `ShareUpdated`；其他任何节点授权时得到与"分享不存在"完全相同的回答），并记一条 `outgoing_offers`，以带 `offer_id` / `summary` 的 `OfferShare`（10 s 超时）发出：`accepted` / `waiting`（对方在问用户）/ `refused`（撤销分享）/ 不可达或 `busy` 时 `queued`，按 30 s、2 min、5 min、之后每 10 min、设备上线时（含启动时的在线检测）以及每次启动后 10 s 重试，直到 24 h 过期。`delivered` 只由本方 provider 看到对方收完决定（`OfferResult` 只是提示）。接收方 `CoreState::receive_offer` 按发送者分类：自动接收的设备 / 设置了"总是接收"的联系人在限额内（`receive.auto_accept_max_bytes`、剩余空间、同时打开的自动下载数）立即接收，否则一律成为请求（`incoming_offers`，`OffersUpdated` 事件），陌生人、被拉黑者、策略不允许的建议联系人统一得到 `not_allowed`，什么都不存、不通知。请求有每人和总数上限（为设备和已接受联系人保留 5 个位置）、每分钟 6 个、建议联系人每天 3 个、连续忽略 3 次静音 7 天。接受后走普通接收路径（授权 + 租约 + blobs），下载前用 provider 证明的大小核对 `summary`（`lightning_net::ContentLimits`），不符则什么都不写：用户接受的请求必须与 `summary` 完全一致（声称 0 个文件就必须为空），没有 `summary` 的请求直接拒绝。只请求每个文件最后一个 chunk 的 GET（大小核对）不计入发送方进度（`serve.rs::asks_for_file_bytes`）。删除或拉黑对方时，删除其未处理的请求，并取消发给对方的所有发送（分享撤销，对方不能再取）。

配对设备和添加联系人都用邀请（`service/invites.rs`，`lightning://invite/v1/…`，`kind` 为 `device` 或 `person`）：邀请方在内存里保存一个 128 位一次性密钥，10 分钟有效，最多 5 个，常量时间比较；邀请码里带邀请 ID，`PairRequest` 同时发回 ID 和密钥，错误密钥只记在它所指的那个邀请上，5 次作废该邀请（只知道节点 ID 的人无法耗尽别的邀请）；加入方确认后拨号邀请方并发 `PairRequest`，双方各自以连接认证的节点 ID 保存对方，一次粘贴即双向。0.1.0 的设备代码（`DeviceCode`）只用于给出"请改用邀请"的错误（`old_device_code`），不再据此建立信任。

身份（`PeerInfo`，`lightning-proto/src/peer.rs`）是对方自称的显示文字，收到即清洗（去掉控制和格式字符、截到 64 个字符），永远不用来做判断；身份只看连接的节点 ID。`privacy.share_identity` 关闭时任何地方都不发送 `PeerInfo`。链接传输成功后（接收方在 `download_from_peer`，发送方在下载送达时）为对方建立"建议的联系人"（`service/contacts.rs`），信任设备和被拉黑的联系人除外。名字和节点 ID 不进 info 日志和遥测。

剪贴板同步：`LightningService::start` 会额外启动 `spawn_clipboard_watcher`（先看系统的变更计数，变了才读内容；`start_with_options` 不启动，测试不会碰真实剪贴板）。密码管理器标记为隐藏/临时的内容（macOS `org.nspasteboard.*`、Windows `ExcludeClipboardContentFromMonitorProcessing` 等、Linux `x-kde-passwordManagerHint`，见 `clipboard/os/`）不记录、不同步。新的本地复制经 `share_local_clipboard_text` 记入历史，并以 `ClipboardPush` 发给开启了 `sync_clipboard` 的信任桌面。剪贴板只在同一局域网内同步：发送方用 `send_control_to_node_on_lan` 在要承载内容的那条连接上确认走的是到局域网地址的直连（`lightning_net::connection_on_lan`：回环、私有/链路本地 IPv4、IPv6 ULA/链路本地或本机网卡所在子网，不含 100.64.0.0/10），否则一个字节都不发；接收方的 `on_clipboard_push` 拿到同样判断的 `on_lan`，为假就拒绝，信任设备也一样，中继、代理和公网路径都不同步（`DevicePresence::on_lan` 供前端说明原因）。Lightning 自己替用户复制的内容（token、链接、邀请码、密钥）必须走 `LightningService::copy_for_user`，永不记录或同步。桌面和手机发来的条目都走同一个 `CoreState::accept_remote_clipboard`：检查 `clipboard.enabled`、（仅桌面）`sync_with_trusted_devices`、设备级开关、类型和大小，只取文本，其余字段在本地重算。回环由写入时登记的哈希（`SystemClipboard` 的 own writes）、`ClipboardEchoGuard` 和"与最新一条哈希相同则跳过"共同防止。"最新一条"按本机插入顺序（`seq`），不按置顶或对方时钟。目前只同步文本（≤ 1 MiB，`MAX_CLIPBOARD_TEXT_BYTES`）。Android/iOS 上不编译 arboard 和监听线程。

### 局域网 bridge
- 只在已配对手机或正在显示配对码时监听（`start_phone_pairing` 会启动它，起不来就以 `bridge_*` 错误码拒绝；配对码过期 / 取消后没人用就停掉，`stop_bridge_if_unused`）；状态是 `BridgeStatus`，变化时发 `AppEvent::BridgeStatus`。端口被占用不会悄悄换端口。
- 手机配对（`service/pairing.rs`，D5）：二维码里只有一次性配对码（10 分钟、只能用一次、内存里只存哈希）+ 桌面 id + 证书公钥指纹；手机经 `POST /api/v1/pair`（`bridge/src/pair.rs`，有错误次数限制）领取后才创建设备，结果以 `AppEvent::PhonePairing` 通知。`relink_phone` 发绑定到已有设备的码，领取时在一次 `update_device` 里换 token 和密钥，保留 id、队列和设置。快捷指令领不了码，用 `create_shortcut_credentials` 显式创建。不要再把长期 token 放进链接。
- TLS（`bridge/src/tls.rs`）：密钥一直沿用（公钥 SHA-256 是稳定的指纹 / pin），证书随本机地址、设备名和到期时间用同一把密钥重新签发，握手时取当前证书，无需重启。同一把密钥上有两张证书，按 SNI 选择：按 `<label>.local` 连接时是由每台桌面自己的根证书签发、只写 `<label>.local` / `localhost` 的证书（根证书带 critical Name Constraints：DNS 只允许这两个名字，IP 只允许 0.0.0.0/32 与 ::/128，即不允许任何地址；改名要重签根证书并以 `StartupNotice::IosProfileOutdated` 提示），按 IP 连接时是 0.1.x 的自签名证书；iPhone 经设置向导（`/api/v1/setup/{token}`，一次性令牌，只接受 GET，向导打开时才存在）安装并信任根证书。
- 认证只看请求头（`bridge/src/auth.rs` 的 route layer），认证前不读请求体；连接数、握手 / 请求头 / 空闲超时在 `listener.rs`；Host / Origin 校验与安全响应头在 `http.rs`。
- 签名通道是 v2（`signed.rs`，`Signer` 是参考客户端）：请求和响应都加密并签名，覆盖查询串和内容类型，epoch 每次启动都变。
- 手机网页在 `bridge/src/web/`（无构建步骤，CSP 不允许内联脚本和样式；中英文案都在 `app.js` 的 `STRINGS` 里，两种语言的键必须一致，有测试检查）。改页面时用 `cargo run -p lightning-core --example phone_page -- <空目录>` 起一个回环地址上的临时桌面端来试。
- 上传按 D2 写临时文件再改名（`lightning_storage::safe_path`）；网页用可续传上传（`bridge/src/resumable.rs`，`/api/v1/uploads`，按 `Upload-Offset` 分段、断线续传，仅 Bearer）；下载链接可重复使用（滑动过期），支持 Range；经链接的下载要等各次响应送出的字节覆盖整个文件才算完成（探测末尾字节不算），不经链接时只有一次送出整个文件的响应才算。

### 投递模式
`ShareMode`：`p2p_instant`、`p2p_seeding`（iroh-blobs），以及 `open_list_archive`（上传到 WebDAV，分 `e2ee` 流式加密和 `plain_direct` 直链两种）。`LightningService::receive_ticket` 根据解码出的 `LightningTicket` 变体分派处理。

### 桌面端
- 启动是异步的（`src-tauri/src/startup.rs`）：窗口先隐藏着加载，核心起来后才显示该显示的窗口；在此之前调用的命令一直挂起到核心就绪，启动失败时弹原生错误对话框并以 1 退出。三个窗口（`main`、`quick-popup`、`quick-send`）在 `tauri.conf.json` 中是 `"create": false`，由 `window::create_all` 创建；窗口只隐藏不关闭，显示和隐藏都走 `window.rs`（发 `lightning://window-shown` / `window-hidden`）。
- 事件名都在 `src-tauri/src/events.rs`：`lightning://event`（转发 `service.subscribe()` 的每个 `AppEvent`）、`resync`（事件通道溢出后让前端全部重取）、`config-changed`、`window-shown`、`window-hidden`、`quick-send-paths`、`update-status`、`update-ready`、`navigate`。命令在 `commands.rs`，参数在 `validate.rs` 校验；每个窗口能调用的命令和插件权限按窗口分开（capabilities + `build.rs` 的 `COMMANDS`，`acl_tests.rs` 检查），生产页面带 CSP。
- `src/lib/tauri.ts` 中是**手写的** Rust serde 类型的 TypeScript 镜像（`ShareMode`、`ChannelKind` 等 snake_case 枚举，`AppConfig` 等）以及 `invoke` 封装。修改 `lightning-proto`、`lightning-core`（`AppEvent`、`AppConfig`）中的 serde 类型或命令签名时，要同步更新 `tauri.ts` 和 `generate_handler!` 列表。
- 文件缩略图：`src-tauri/src/thumbnail.rs` 注册 `thumb` URI scheme，用系统能力渲染（macOS `QLThumbnailGenerator`，Windows `IShellItemImageFactory`，只要内容预览、不要类型图标），前端用 `FileThumb` + `thumbnailSrc()`。只允许预览出现在传输记录 `local_path` 或分享 `source_paths` 中的路径。`local_path` 只在本机使用，不得发给对端。
- 前端在 `App.tsx` 中按路由区分窗口（如 `/?view=quick-popup`）。中英文案在 `src/lib/i18n.ts`；命令的拒绝统一经 `src/lib/errors.ts` 变成本地化文字。

### 遥测
`lightning-proto/src/telemetry.rs` 中的 `TelemetryEvent` 是封闭白名单，设计上无法表示任何 PII。不要添加 IP、设备名、文件名、剪贴板内容、URL、凭据、NodeID 或密码等字段；用粗粒度分桶（如 `SizeBucket`）代替精确值。必须尊重 `DO_NOT_TRACK=1`。
