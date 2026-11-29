# ⚡ Lightning v2

基于 **Rust + Tauri 2.0 + iroh** 构建的跨生态高速传输与互联桌面工具（Windows 11 `x64` + macOS Apple Silicon `arm64` + iOS 快捷指令）。

> 旧版 Go 实现已归档在分支 `legacy-go` 与标签 `v0.0.2-go-legacy`。

## 核心特性与安全边界

- **双模式投递（明确区分权限边界）**
  - **Lightning 管控分享（即时 P2P / 后台常驻等待接收）**：基于 `iroh` + `iroh-blobs`（QUIC、局域网直连 → 公网打洞 → Relay 兜底、原生 BLAKE3 Bao 校验与断点续传、原生目录树）。密码、过期时间、最大下载次数/阅后即焚与即时撤销均在 **`iroh-blobs` 数据传输层强制执行**（防止绕过控制信道直连下载），并持久化节点私钥、`FsStore` 与分享元数据，重启/更新后自动恢复挂起分享。
  - **OpenList (WebDAV) 异步存档**：对方不在线或需浏览器直下时使用，支持 **E2EE 零知识分块流式加密**（`XChaCha20-Poly1305`，完整 25 字节文件头 + 分块序号 + 末块标记绑定 AAD，防止截断/重排/篡改）与 **OpenList 原生直链**。明确区分边界：OpenList 直链无法由离线客户端强制拦截下载次数；TTL 自动删除在电脑在线期间运行，并在下次开机启动时自动补偿清理关机期间过期的存档。
- **跨生态剪贴板与 iOS 快捷指令（零信任局域网设计）**
  - **Win11 ↔ macOS**：信任设备圈内实时同步剪贴板，内置「来源设备 + 全局事件 ID + 多槽远程哈希」防回环引擎。
  - **iOS ↔ Win11 / macOS**：内置支持 **自签名 TLS（HTTPS + 指纹固定）** 与 **零信任 Keyed-BLAKE3 签名/防重放/应用层 E2EE** 的局域网 Bridge（默认拒绝非 TLS HTTP 明文 Bearer Token），详见 [iOS 快捷指令配置指南](docs/ios-shortcuts.md)。
- **原生系统融合体验**：Windows 11 Mica/Acrylic & macOS Vibrancy、双形态窗口（主管理窗 + 托盘快捷浮窗 + 右键快发弹窗）、中英双语 i18n、首次引导自定义全局快捷键。
- **隐私优先（默认零遥测）**：匿名遥测**默认关闭（Opt-in）**，尊重 `DO_NOT_TRACK=1`，编译期白名单确保零 PII；支持一键导出本地脱敏诊断包。
- **更新与分发体系（Homebrew Tap + Tauri v2 Updater + macOS 固定签名）**：
  - Windows 11 (`x86_64`)：NSIS `.exe` + `.exe.sig`。
  - macOS Apple Silicon (`aarch64`)：自建 **Homebrew Tap**（`auto_updates true` 负责安装/卸载）+ **10 年固定自签名代码签名证书**（保持局域网权限跨更新不失效）+ **Tauri Updater**（固定 Ed25519 私钥验签 + 静默后台下载 + 活跃传输保护锁 + 自定义镜像/代理）。详见 [发布签名与 Homebrew 指南](docs/release-signing-and-homebrew.md)。

## 快速开始（开发与测试）

```bash
# 运行 Rust 核心 Workspace 全量测试与静态检查
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 运行 CLI
cargo run -p lightning-cli -- --help

# 构建桌面端前端
cd apps/desktop && npm install && npm run build
```
