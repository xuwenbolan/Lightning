# ⚡ Lightning v2

跨设备的文件传输与剪贴板同步桌面工具，支持 Windows 11（x64）和 macOS（Apple 芯片）；Android 和 iPhone
在同一局域网内通过电脑提供的网页或 iOS 快捷指令接入。基于 Rust、Tauri 2 和 iroh 构建。

> 旧版 Go 实现已归档在分支 `legacy-go` 与标签 `v0.0.2-go-legacy`。

使用说明见 [用户指南](docs/user-guide.md)，安装和更新的细节见 [安装与更新指南](docs/install.md)。

## 安装

从 [GitHub Releases](https://github.com/xuwenbolan/Lightning/releases) 下载：

| 系统 | 文件 |
|---|---|
| Windows 11 x64 | `Lightning_<版本>_x64-setup.exe` |
| macOS（Apple 芯片，macOS 13.3 及以上） | `Lightning_<版本>_aarch64.dmg` |

每个发布都附带 `SHA256SUMS.txt`，可以核对下载的文件：

```bash
# macOS：在下载目录里
grep aarch64.dmg SHA256SUMS.txt | shasum -a 256 -c -
```
```powershell
# Windows：输出的值应与 SHA256SUMS.txt 中对应的一行相同
(Get-FileHash .\Lightning_0.1.0_x64-setup.exe -Algorithm SHA256).Hash.ToLower()
```

macOS 也可以用 Homebrew 安装：

```bash
brew install --cask xuwenbolan/tap/lightning
```

安装之后，应用会自己检查并安装更新；每个更新包都用项目的签名密钥校验，校验不过的不会安装。

### 第一次打开

目前的版本**没有经过 Apple 公证，Windows 安装包也没有代码签名**，所以系统第一次会拦一下：

- **macOS**：双击后提示无法打开时，打开「系统设置 › 隐私与安全性」，在页面下方找到 Lightning，点「仍要打开」，
  再确认一次。只需要做一次。之后 macOS 会询问是否允许 Lightning 查找本地网络上的设备，请选「允许」，
  否则同一局域网内的设备和手机网页都无法直接连接。正式发布用项目固定的证书签名，更新后这项权限会保留。
- **Windows**：安装时 SmartScreen 提示「Windows 已保护你的电脑」，点「更多信息」，再点「仍要运行」。
  Windows 防火墙询问时，允许 Lightning 在专用网络上通信。

## 主要功能

- **点对点发送**：同一局域网内直接连接；不在一起时尽量打洞直连，打不通时经中转。中转只转发加密后的数据。
- **分享链接**：密码、有效期、下载次数、下载一次后失效，随时停止。没有经过授权，拿着链接也下载不了数据。
- **我的设备**：用邀请码配对自己的电脑，互相发送无需确认，剪贴板文字在同一局域网内同步。
- **联系人**：邀请一次，之后选名字发送；对方以请求的形式决定是否接收。
- **手机**：Android 和 iPhone 在同一 Wi-Fi 下打开电脑提供的网页收发文件和文字；iOS 还可以用
  [快捷指令](docs/ios-shortcuts.md)。配对过程见 [手机配对](docs/phone-pairing.md)。
- **云存储（WebDAV / OpenList）**：对方不在线或只有浏览器时，上传到你自己的服务器，可端到端加密，到期自动删除。
- **网络**：自动使用系统代理，兼容 TUN 模式的代理软件；局域网和手机网页从不经过代理。
- **隐私**：匿名统计默认关闭，设计上无法包含个人信息，尊重 `DO_NOT_TRACK=1`。

## 开发

```bash
# Rust workspace（核心库与 CLI）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run -p lightning-cli -- --help

# 桌面端
cd apps/desktop
npm ci                 # 依赖的安装脚本按 package.json 的 allowScripts 执行，见 CONTRIBUTING.md
npm run build && npm test
cd src-tauri && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked
```

完整的检查清单、依赖规则和发布流程见 [CONTRIBUTING.md](CONTRIBUTING.md)，签名与 Homebrew Tap 的背景见
[发布签名与 Homebrew](docs/release-signing-and-homebrew.md)，安全问题请按 [SECURITY.md](SECURITY.md) 报告。
