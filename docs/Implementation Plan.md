# Lightning v2（Rust + Tauri 2.0）重构架构与实施规划

## Goal Description

将 **Lightning** 从早期的 Go 单向 WebRTC 命令行工具，彻底重构并重新定位为一款基于 **Rust + Tauri 2.0** 的**跨生态高速传输与互联桌面工具**。

本设计融合三个参考项目的核心精髓，并保持清晰的职责边界：
- 借鉴 **LocalSend**：局域网零配置发现、设备指纹互信、极简收发心智、无客户端临时局域网 Web 收发页。
- 借鉴 **SyncClipboard**：剪贴板内容与同步后端彻底解耦（支持文本/图片/文件 + 哈希防回环）、WebDAV 后端兼容、**iOS 快捷指令**零门槛互通。
- 借鉴 **diced/zipline**：对外分享的精细化策略管控（过期时间、最大下载次数/阅后即焚、访问密码、数据源抽象与分片传输）。

**核心目标平台**：
- **Windows 11 (`x86_64`)** 桌面端（NSIS 安装版）
- **macOS Apple Silicon (`aarch64`)** 桌面端（不含 Intel `x86_64`）
- **iOS**：第一阶段通过「桌面内置局域网 HTTP Bridge / 外网 OpenList WebDAV + 官方 iOS 快捷指令」实现零 App Store 门槛秒通；远期复用 Rust Core 演进至 Tauri 2.0 iOS App。

---

## User Review Required

> [!IMPORTANT]
> **关键边界与非目标清单（Non-Goals）确认**：
> - **客户端为主，暂不自建服务端**：桌面端自带 `iroh` P2P 节点与局域网 HTTP Bridge；离线存档与跨网浏览器直下直接复用用户已有的 **OpenList (WebDAV)**（利用 OpenList 原生直链/提取页）。
> - **明确不做**：不做多端文件夹双向实时同步（Syncthing 领域）；不做完整网盘文件管理/在线文档预览（OpenList/Nextcloud 领域）；不做多用户账号体系与团队聊天；不支持 Winget；不支持 macOS Intel；初期暂不接入 Scoop（预留便携目录兼容性，后续成熟时再通过 CI 推送 manifest 至 `xuwenbolan/scoop-tools-bucket`）。

> [!WARNING]
> **隐私友好型匿名遥测（默认开启 Opt-out）边界**：
> - 首次启动引导（Onboarding）将明确告知遥测内容并提供一键开关，设置页随时可关闭，同时尊重系统环境变量 `DO_NOT_TRACK=1`。
> - 遥测采用**严格白名单**机制，仅采集匿名随机安装 UUID、OS/版本、语言、通道分布（`LAN`/`Direct`/`Relay`/`OpenList`）、文件体积分桶区间、标准化错误码与脱敏崩溃栈。
> - **绝对禁止采集**：IP 地址、设备名、用户名、文件名/路径、剪贴板任何内容、OpenList 地址与凭据、NodeID、分享密码与 Ticket。

> [!NOTE]
> **仓库迁移破坏性变更**：
> - 执行 Phase 0 时，将先为现有 Go 代码创建归档分支 `legacy-go` 与标签 `v0.0.2-go-legacy`，随后在 `main` 分支替换为新的 Rust Cargo Workspace + Tauri 2.0 目录结构。

---

## Architecture & Product Specification

### 1. 双信任圈权限隔离模型

| 维度 | 信任设备圈（Trusted Mesh） | 外部访客圈（Guest Shares） |
| :--- | :--- | :--- |
| **典型对象** | 用户自己的 Win11、macOS、iPhone | 临时接收文件的朋友、同事、陌生设备 |
| **认证方式** | 首次二维码/PIN 配对后绑定 Ed25519 NodeID（P2P）或独立 Bearer Token（iOS Bridge） | 一次性 `iroh` Ticket（含访问策略校验）或 OpenList 提取码/链接 |
| **剪贴板访问** | **允许**（Win11 ↔ macOS P2P 实时同步；iOS 快捷指令秒级推拉） | **严格禁止**（物理/路由级隔离） |
| **文件接收策略** | 可配置「自动静默接收至默认目录」 | 仅能单向拉取明确分享的文件/文件夹集合 |
| **分享管控策略** | 默认无限制或轻量确认 | 支持 **TTL 过期自动失效**、**最大下载次数/阅后即焚**、**提取密码**、随时一键撤销 |

### 2. 系统总体分层架构

```mermaid
flowchart TD
    subgraph UI["桌面端与交互层 (apps/desktop - Tauri 2.0)"]
        MainWin["完整主管理窗 (5大导航 + 原生 Mica/Vibrancy)"]
        QuickWin["托盘快捷浮窗 & 右键快发卡片"]
        Onboarding["首次引导 (语言 / 全局快捷键 / 遥测告知)"]
        CLI["lightning-cli (调试 / 无头模式 / 单实例参数)"]
        iOS["iOS 快捷指令 & 极简局域网 Web 页"]
    end

    subgraph Core["核心业务编排层 (lightning-core)"]
        TaskEngine["传输与分享引擎 (即时 P2P / 后台挂起 / OpenList 存档)"]
        ClipEngine["剪贴板引擎 (多类型支持 / BLAKE3 防回环 / 历史库)"]
        PolicyMgr["双信任圈与分享策略管理器 (TTL / MaxViews / Password)"]
        Telemetry["可观测性与遥测子系统 (本地诊断 + 白名单匿名遥测)"]
        Updater["更新协调器 (静默下载 / 活跃任务防打断 / 镜像与代理)"]
    end

    subgraph Infra["网络 / 桥接 / 存储底座"]
        Net["lightning-net (iroh + iroh-blobs / QUIC / LAN+NAT+Relay)"]
        Bridge["lightning-bridge (Axum 局域网 HTTP + mDNS 广播)"]
        Storage["lightning-storage (SQLite 状态库 / 流式 ZIP / OpenList WebDAV)"]
    end

    subgraph Base["协议与安全基座"]
        Proto["lightning-proto (控制信令 / 策略头 / 剪贴板模型)"]
        Crypto["lightning-crypto (XChaCha20-Poly1305 / BLAKE3 / Token)"]
    end

    MainWin --> TaskEngine
    MainWin --> ClipEngine
    QuickWin --> TaskEngine
    QuickWin --> ClipEngine
    Onboarding --> Telemetry
    CLI --> TaskEngine
    iOS --> Bridge

    TaskEngine --> PolicyMgr
    TaskEngine --> Net
    TaskEngine --> Storage
    ClipEngine --> Net
    ClipEngine --> Bridge
    ClipEngine --> Storage
    Bridge --> PolicyMgr
    Bridge --> TaskEngine
    Bridge --> ClipEngine

    Net --> Proto
    Net --> Crypto
    Storage --> Proto
    Storage --> Crypto
    Bridge --> Crypto
```

### 3. 双模式投递与自适应通道路由

```mermaid
flowchart LR
    Input["拖放 / 右键文件或文件夹"] --> Choose{"用户选择投递模式"}

    Choose -->|"模式 A: 即时 P2P / 后台等待接收"| Seed["注册到后台 ShareRegistry (iroh-blobs Collection)"]
    Seed --> PolicyA["附加策略: TTL / MaxViews / Password"]
    PolicyA --> Peer["对方凭 Ticket 或信任设备直连"]
    Peer --> Path{"iroh 自适应通道优选"}
    Path -->|"同局域网"| LAN["LAN QUIC 直连"]
    Path -->|"跨公网打洞"| Direct["公网 P2P QUIC 直连"]
    Path -->|"对称 NAT 兜底"| Relay["Relay 中继转发"]

    Choose -->|"模式 B: 存档到 OpenList 等对方下载"| ModeB{"选择归档安全级别"}
    ModeB -->|"E2EE 零知识加密"| Enc["XChaCha20-Poly1305 流式加密 PUT 到 OpenList"]
    ModeB -->|"浏览器免装客户端直下"| Plain["原文件或流式 ZIP PUT 到 OpenList"]
    Enc --> ShareEnc["生成提取码 (含临时解密密钥)"]
    Plain --> ShareWeb["返回 OpenList 直链 / 提取页链接"]
```

### 4. UI/UX 与交互设计规范

- **前端技术栈**：`React` + `TypeScript` + `Vite` + `Tailwind CSS` + `shadcn/ui` + `react-i18next`（内置 `zh-CN` / `en-US`，默认自动跟随系统语言）。
- **原生系统融合风**：
  - **Windows 11**：使用 `window-vibrancy` 启用 Mica / Acrylic 材质，遵循 Fluent Design 间距、圆角与控件层次；使用自定义无边框标题栏并保留原生 Snap 布局体验。
  - **macOS (Apple Silicon)**：启用原生 `NSVisualEffectView` Vibrancy 毛玻璃，遵循 macOS 交通灯标题栏与菜单栏规范。
  - 亮色/暗色主题自动跟随操作系统，并支持手动覆盖。
- **双形态窗口设计**：
  1. **完整主管理窗**（5 大左侧导航）：
     - **投递（Send）**：大面积拖放区、顶部「我的信任设备」快选卡片、投递模式切换（`P2P 即时/后台等待` vs `OpenList 存档`）、分享策略抽屉（有效期、最大次数/阅后即焚、密码、E2EE 开关）。
     - **任务与分享（Activity & Shares）**：双标签页——「进行中与历史传输」（速率曲线、通道徽章 `LAN`/`P2P`/`Relay`/`OpenList`、断点续传/暂停）与「我的活跃分享」（管理后台挂起 P2P 任务和 OpenList 存档，展示剩余时间/已下载次数、一键复制链接与二维码、随时销毁）。
     - **剪贴板（Clipboard）**：时间轴展示文本/图片缩略图/文件、全文搜索、置顶收藏、一键复制或定向推送至设备、当前同步引擎状态。
     - **设备与互通（Devices）**：信任设备列表（在线状态/RTT/通道质量）+ **iOS 快捷指令 & 局域网 Web 页专区**（配对二维码、设备 mDNS 地址、一键重置 Token、快捷指令导入与使用指南）。
     - **设置（Settings）**：常规（语言、开机自启、全局快捷键、Win11 右键菜单一键注册）、网络与通道（NodeID、自定义 Relay）、OpenList WebDAV 配置与连通测试、隐私与遥测开关、更新源/代理与本地诊断包导出。
  2. **轻量快捷浮窗 & 右键快发弹窗**：
     - 单击托盘/菜单栏图标 → 弹出紧凑浮窗（最近 5 条剪贴板点击即拷、迷你拖放投递区、后台活跃任务计数）。
     - 资源管理器右键文件 → 通过 `tauri-plugin-single-instance` 将路径转发至常驻进程，直接弹出**紧凑快发卡片**（选设备或投递模式+策略，一键发起后即收起，后台静默执行）。
- **首次启动引导（Onboarding）**：
  - Step 1：确认界面语言（自动检测中/英）与设备显示名称。
  - Step 2：**自定义全局快捷键**（默认提供推荐值如「唤起剪贴板浮窗」「唤起快速投递」，支持用户当场录入自定义组合键或跳过）。
  - Step 3：隐私与匿名遥测透明说明（展示明确采集白名单，默认开启，提供醒目的一键关闭开关）。

### 5. 遥测数据与可观测性设计

- **本地诊断层（100% 不离机）**：
  - `tracing` + `tracing-appender` 滚动文件日志（保留 7 天 / 上限 50MB），自定义脱敏 Layer 过滤一切敏感字段。
  - 内存环形缓冲区记录最近 60 秒实时吞吐与 RTT 供前端折线图渲染。
  - 设置页提供「导出脱敏诊断包（`.zip`）」，包含系统环境、配置结构（去凭据）、最近错误日志与网络探测快照。
- **匿名遥测层（默认开启，可随时关闭）**：
  - 抽象 `TelemetrySink` Trait：内存有界队列异步聚合、每小时或退出时批量上报、超时 3 秒静默丢弃（绝不影响主流程性能）。
  - 严格类型化白名单事件结构体（编译期杜绝任意字段注入）：
    - `AppStart { install_id, os, arch, version, locale }`
    - `TransferFinished { mode, channel_type, size_bucket, duration_ms, success, error_code }`
    - `CrashReport { install_id, version, os, sanitized_backtrace }`

### 6. 软件更新与分发策略

- **更新框架**：`tauri-plugin-updater`（内置 Ed25519 公钥验签，私钥托管于 GitHub Actions Secrets）。
- **单一正式通道**：不区分 Stable/Beta，统一由 GitHub Releases 的 `latest.json` 驱动。
- **静默检查 + 后台下载 + 活跃任务保护**：
  - 应用启动后延迟 15 秒及每 6 小时静默检查一次更新；发现新版本后自动在后台低优先级下载并验签。
  - **保护锁**：下载就绪后，检查 `TaskEngine::has_active_transfers()`：
    - 若存在正在传输的任务，不打断用户，在托盘与设置页显示「新版本就绪，空闲/重启后生效」提示，支持用户手动点击立即重启。
    - 挂起等待接收的 P2P 分享元数据已落盘 SQLite，应用更新重启后自动重新注册监听。
- **自定义更新源 / 镜像前缀 / 代理**：
  - 设置页支持配置：`更新源 URL 覆盖`、`GitHub 镜像前缀`（自动重写 `latest.json` 及下载地址前缀）、以及 `HTTP/HTTPS/SOCKS5 代理`（同时可复用于更新检查与 OpenList 请求）。
- **产物与签名**：
  - **Windows 11 (`x86_64`)**：NSIS 安装包 (`.exe`) + 更新签名包。
  - **macOS (`aarch64`)**：`.dmg` + `.app.tar.gz`；CI 初期使用 `ad-hoc` 签名并预留 `APPLE_CERTIFICATE` / `APPLE_ID` 公证 Secret 钩子，README 提供首次放行命令（`xattr -cr`）。

---

## Proposed Changes

以下按 **Workspace 依赖顺序** 与 **实施阶段** 列出将要创建与变更的模块。

### Phase 0：Git 归档与 Rust Workspace 底座

#### [MODIFY] Git 仓库历史与根目录
- 创建分支 `legacy-go` 与标签 `v0.0.2-go-legacy` 归档现有 Go 代码（`cmd/`, `web/`, `compression/`, `logger/`, `types/`, `transfer/`, `go.mod`, `go.sum`）。
- 清理 `main` 分支旧 Go 源码，保留并重构 `README.md`、`.gitignore` 与 `.github/workflows/`。

#### [NEW] Cargo.toml（Workspace 根配置）
- 定义成员：`crates/lightning-proto`, `crates/lightning-crypto`, `crates/lightning-storage`, `crates/lightning-net`, `crates/lightning-bridge`, `crates/lightning-core`, `crates/lightning-cli`, `apps/desktop/src-tauri`。
- 统一管理 workspace dependencies（`tokio`, `iroh`, `iroh-blobs`, `axum`, `reqwest`, `serde`, `blake3`, `chacha20poly1305`, `sqlx` 或 `rusqlite`, `tracing`, `thiserror`, `arboard`, `mdns-sd`）。

---

### Phase 1：核心协议、加密、存储与 `iroh` P2P 引擎（CLI 闭环）

#### [NEW] crates/lightning-proto/
- `src/share.rs`：定义 `SharePolicy { expires_at, max_downloads, password_hash, burn_after_read }`、`ShareMode`（`P2pInstant` / `P2pSeeding` / `OpenListArchive`）、`ShareTicket` 编解码（紧凑 Base32/Base64 字符串与 `lightning://` URI）。
- `src/clipboard.rs`：定义统一 `ClipboardPayload { id, kind, content_hash, text_preview, file_meta, source_device, created_at }`（兼容 SyncClipboard 语义）。
- `src/control.rs`：定义 P2P 控制信道消息（密码握手、下载计数扣减、通道探测回显、剪贴板推送事件）。

#### [NEW] crates/lightning-crypto/
- `src/stream_cipher.rs`：基于 `XChaCha20-Poly1305` 实现分块流式加解密（`EncryptingReader` / `DecryptingReader`，每块 `64 KiB` 独立 Nonce 递增防截断/重排），供 OpenList E2EE 存档复用。
- `src/hash.rs`：基于 `blake3` 的流式哈希与剪贴板内容指纹计算。
- `src/auth.rs`：基于 `argon2` 的分享密码校验与随机高熵配对 Token 生成/恒定时间比对。

#### [NEW] crates/lightning-storage/
- `src/db.rs`：本地 SQLite 数据库（`rusqlite` + migration），持久化：信任设备表、活跃/历史分享表（用于重启自动恢复后台 P2P 挂起任务）、传输任务记录表、剪贴板历史表。
- `src/zip_stream.rs`：按需异步流式 ZIP 打包器（用于浏览器/OpenList 兼容直链多文件打包）。
- `src/backend.rs`：定义异步存储抽象 Trait（供 Phase 3 OpenList 实现）：
  ```rust
  #[async_trait::async_trait]
  pub trait StorageBackend: Send + Sync {
      async fn test_connection(&self) -> Result<(), StorageError>;
      async fn upload_stream(
          &self,
          remote_path: &str,
          stream: BoxAsyncRead,
          content_length: Option<u64>,
          on_progress: ProgressCallback,
      ) -> Result<UploadReceipt, StorageError>;
      async fn download_stream(
          &self,
          remote_path: &str,
          range_start: u64,
      ) -> Result<BoxAsyncRead, StorageError>;
      async fn delete(&self, remote_path: &str) -> Result<(), StorageError>;
  }
  ```

#### [NEW] crates/lightning-net/
- `src/node.rs`：封装 `iroh::Endpoint` 与 `iroh-blobs::store::fs::Store`，启用本地局域网发现 + 公网打洞 + 可配 Relay。
- `src/transfer.rs`：
  - 发送/挂起：将文件或整个目录导入 `iroh-blobs` Collection（按引用外部文件模式避免拷贝大文件占用双倍磁盘），返回 `Hash` 与 `ShareTicket`。
  - 接收：利用 `iroh-blobs` 原生 **BLAKE3 Bao 流式校验 + 断点续传** 下载并导出至目标目录，实时回调进度与当前连接路径类型（`LAN` / `Direct` / `Relay` + `RTT`）。
- `src/control_alpn.rs`：自定义 ALPN（`lightning/ctrl/1`）承载访客策略握手（密码/次数/有效期拦截）与信任设备间实时剪贴板消息推送。

#### [NEW] crates/lightning-core/ & crates/lightning-cli/
- `lightning-core`：统一 `LightningApp` 服务门面，封装事件广播总线（`tokio::sync::broadcast`，供 Tauri IPC 和 CLI 订阅）、配置加载（TOML）、本地滚动日志与白名单遥测 `TelemetrySink`。
- `lightning-cli`：提供 `lightning send`、`lightning seed`、`lightning recv`、`lightning clip` 等子命令，作为核心引擎的集成验证工具与无头运行入口。

---

### Phase 2：iOS 快捷指令桥接 & 跨生态剪贴板引擎

#### [NEW] crates/lightning-bridge/
- `src/server.rs`：基于 `axum` 的局域网轻量 HTTP 服务，与 `mdns-sd` 配合广播 `_lightning._tcp.local.` 服务。
- `src/routes.rs`：
  - `GET /api/v1/health`：设备状态与局域网连通性检测。
  - `GET /api/v1/clipboard` & `POST /api/v1/clipboard`：受信任 Bearer Token 保护的剪贴板读写接口（支持纯文本、图片二进制/Base64、小文件），专为 **iOS 快捷指令** 设计。
  - `POST /api/v1/upload`：支持 `multipart/form-data` 流式落盘，接收来自 iOS 共享菜单的照片与文件，实时推送进度到桌面 UI。
  - `GET /` & `GET /share/:id`：内置极简响应式局域网 Web 收发页（免装 App 扫码即传/即下）。

#### [MODIFY] crates/lightning-core/（剪贴板与信任圈同步）
- 新增 `src/clipboard_sync.rs`：基于 `arboard` 实现 Windows 11 / macOS 剪贴板监听（文本与图片），结合 `last_remote_hash` + 冷却窗口实现严格防回环；收到变更时向在线信任设备通过 `lightning/ctrl/1` 实时广播。
- 新增 `docs/ios-shortcuts.md`：提供官方 iOS 快捷指令配置规范（发送剪贴板到电脑、从电脑拉取剪贴板、分享菜单发文件到电脑）。

---

### Phase 3：OpenList (WebDAV) 存档与双模式调度

#### [NEW] crates/lightning-storage/src/webdav.rs
- 实现 `OpenListWebDavBackend`（实现 `StorageBackend` Trait）：
  - 支持标准 WebDAV `PROPFIND` / `MKCOL` / `PUT`（流式分块）/ `GET`（支持 `Range` 断点续传）/ `DELETE`，兼容代理配置。
  - 支持将分享策略的「E2EE 加密存档（`.lenc`）」与「直链/流式 ZIP 存档（利用 OpenList 直链/提取页）」统一封装。
  - 支持可选的 **SyncClipboard WebDAV Profile** 兼容模式（`SyncClipboard.json` + `/file/`），让 iPhone 离开局域网后也能通过 OpenList 同步剪贴板。

#### [MODIFY] crates/lightning-core/（存档任务调度与自动清理）
- 新增后台 TTL 清理定时器：定期扫描已过期的 OpenList 归档任务并自动调用 WebDAV `DELETE` 清理远端文件；同步下线已过期或达到 `max_downloads` 上限的本地 P2P 挂起任务。
- 通道质量提示：当 P2P 处于高延迟 Relay 或长时间未连通时，通过事件总线向 UI 推送「建议一键转存至 OpenList」操作建议。

---

### Phase 4：Tauri 2.0 桌面端（Windows 11 & macOS Apple Silicon）与发布流水线

#### [NEW] apps/desktop/src-tauri/
- 极薄的原生适配壳，直接依赖 `lightning-core` 与 `lightning-bridge`：
  - `src/commands.rs`：暴露类型安全的 Tauri IPC 命令（任务、分享、剪贴板、设备、OpenList 测试、设置、遥测开关、诊断包导出、手动检查更新）。
  - `src/tray.rs`：系统托盘（Win11）与菜单栏（macOS）管理，点击定位并切换**轻量快捷浮窗**。
  - `src/window.rs`：集成 `window-vibrancy`（Win11 Mica/Acrylic + macOS Vibrancy）与双形态窗口管理（主窗口 / 托盘浮窗 / 右键快发弹窗）。
  - `src/integration.rs`：接入 `tauri-plugin-single-instance`（右键传参唤起快发弹窗）、`tauri-plugin-global-shortcut`（绑定用户在引导页自定义的快捷键）、`tauri-plugin-autostart`、Windows 11 注册表经典右键 / SendTo 一键注册与卸载。
  - `src/updater.rs`：接入 `tauri-plugin-updater`，实现「单一正式通道 + 静默检查后台下载 + 活跃传输保护锁 + 自定义镜像前缀与代理」。

#### [NEW] apps/desktop/src/（React + TypeScript + Tailwind + shadcn/ui）
- 目录规划：`src/pages/`（`Send`, `Activity`, `Clipboard`, `Devices`, `Settings`, `QuickPopup`, `QuickSend`, `Onboarding`）、`src/components/`、`src/i18n/`（`zh-CN.json`, `en-US.json`）、`src/stores/`（Zustand 状态管理对接 Tauri Event Stream）。

#### [NEW] .github/workflows/ci.yml & .github/workflows/release.yml
- `ci.yml`：PR / Push 时在 Linux/Windows/macOS 运行 `cargo fmt --check`、`cargo clippy --workspace -- -D warnings`、`cargo test --workspace` 与前端 `tsc --noEmit` + `vite build`。
- `release.yml`：推送 `v*` tag 时，矩阵构建：
  - `windows-latest` (`x86_64-pc-windows-msvc`) → NSIS `.exe` + `.nsis.zip.sig`
  - `macos-latest` (`aarch64-apple-darwin`) → `.dmg` + `.app.tar.gz` + `.sig`
  - 自动生成 Tauri Updater 所需的 `latest.json` 并发布到 GitHub Releases（预留 OS 签名 Secret 环境变量钩子）。

---

## Verification Plan

### Automated Tests

每个阶段完成后，均通过以下命令全量验证（所有核心业务逻辑均可在当前 Linux 开发环境直接运行完整测试套件）：

```bash
# 1. 代码格式与静态检查
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# 2. 全量单元测试与集成测试
cargo test --workspace

# 3. 前端类型检查与生产构建（Phase 4 起）
cd apps/desktop && pnpm exec tsc --noEmit && pnpm build
```

**重点自动化测试覆盖**：
- **`lightning-crypto`**：流式 `XChaCha20-Poly1305` 对 0 字节、单块、跨多块、篡改密文、截断流边界用例的加解密验证；密码哈希与 Token 鉴权测试。
- **`lightning-net` 集成测试**：本地启动双 `iroh` 节点，验证单文件、嵌套多级空/非空文件夹传输、人为中断连接后重新拉取断点续传（验证仅补传未完成分片且 BLAKE3 一致）、密码错误与超过 `max_downloads` 被服务端拦截。
- **`lightning-bridge` 契约测试**：使用 `tower::ServiceExt` / 本地端口模拟 iOS 快捷指令请求，验证无 Token 返回 `401`、剪贴板推拉防回环、大文件 multipart 流式上传完整性。
- **`lightning-storage` WebDAV 测试**：本地起轻量 Mock WebDAV Server，验证 OpenList E2EE 流式上传、Range 断点下载解密还原、以及过期 TTL 自动 `DELETE` 清理。
- **遥测隐私单元测试**：对序列化后的遥测 JSON Payload 执行断言，确保不包含文件名、剪贴板文本、IP、凭据等敏感字样；验证 `DO_NOT_TRACK=1` 与关闭开关时 100% 走 `NoopTelemetrySink`。

### Manual Verification

1. **Windows 11 真机验证**（Phase 4 产出 NSIS 安装包后）：
   - 首次启动走完 Onboarding（中英文自动识别、自定义全局快捷键、遥测告知与开关）。
   - 验证 Mica/Acrylic 原生融合视觉、深浅色切换、托盘单击呼出快捷浮窗。
   - 在资源管理器右键单文件与大文件夹 → 弹出快发卡片 → 分别测试「P2P 后台挂起等待接收」与「OpenList 存档（E2EE 与直链）」。
   - 配置自定义镜像前缀与代理，测试静默检查更新与「活跃传输中不强制重启」保护机制。
2. **macOS (Apple Silicon) 真机验证**：
   - 验证 `.dmg` 挂载、Vibrancy 毛玻璃视觉、菜单栏快捷浮窗。
   - 测试与 Windows 11 跨机 `iroh` P2P 互传大文件夹、实时剪贴板文本/图片双向同步（确认无回环死循环）。
3. **iOS 快捷指令真机验证**：
   - 扫描桌面端「设备与互通」页面二维码完成配对，导入快捷指令。
   - 在 iPhone 复制文本/截图 → 轻点背面/触发快捷指令 → 1 秒内出现在 Windows 11 剪贴板并弹通知；反向拉取电脑剪贴板到 iPhone；从相册共享菜单上传视频到电脑。
