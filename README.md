<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/logo/logo-dark.svg">
    <img src="docs/logo/logo.svg" alt="Lightning" width="96">
  </picture>
</p>

<h1 align="center">Lightning</h1>

<p align="center">
  在自己的电脑、手机和别人的电脑之间传文件、同步剪贴板。<br>
  点对点直连，不经过任何人的服务器。
</p>

<p align="center">
  Windows 11（x64）· macOS 13+（Apple Silicon）· 手机浏览器 · iOS 快捷指令
</p>

<!-- 截图：主窗口 / 快速发送 / 托盘剪贴板 -->

## 能做什么

- **分享链接**：选好文件或文件夹，生成一条 `lightning://` 链接发给任何人，对方用 Lightning 打开就能下载。
  可以设置密码、有效期和下载次数（包括阅后即焚），也可以随时撤销；撤销或过期后，正在进行的下载也会被切断。
  断线后自动重试，并从断点续传。
- **发给自己的设备**：用一次性邀请链接把自己的几台电脑配对起来，之后直接选设备发送。对方离线时，
  发送会排队等待，对方上线后自动送达；可以设成自动保存，也可以每次先问一下。
- **发给联系人**：别人的电脑用同样的邀请方式加为联系人。对方发来的东西默认作为请求出现，接受了才下载；
  也可以对信任的人设成总是接收。陌生人发来的东西不会打扰你。
- **剪贴板同步**：自己的电脑之间同步复制的文字，历史可以搜索、置顶。**只在同一局域网内直连时同步**，
  不经过中继或公网。密码管理器复制的内容不会被记录或同步。
- **手机**：在电脑上显示二维码，手机扫码配对后就能用浏览器收发文件和剪贴板（Android 和 iPhone 都行，
  上传可断点续传），iPhone 也可以用快捷指令。手机和电脑需要在同一局域网。
- **云投递**：对方不在线时，可以把文件上传到你自己的 OpenList / WebDAV 服务器，
  选择端到端加密的存档或普通的浏览器直链；分享停止或过期后会自动删除远端文件。
- **顺手的入口**：托盘里的剪贴板弹窗、快速发送窗口、全局快捷键；Windows 资源管理器右键「用 Lightning 发送」，
  macOS 上把文件拖到 Dock 图标上即可发送。
- **命令行**：`lightning` 命令可以发送、接收、管理分享和设备，或者作为后台服务运行。

界面有简体中文和英文。

## 安装

**macOS**（Homebrew）：

```bash
brew install --cask xuwenbolan/tap/lightning
```

**Windows**：从 [Releases](https://github.com/xuwenbolan/Lightning/releases/latest) 下载
`Lightning_<版本>_x64-setup.exe` 运行即可，不需要管理员权限。安装包暂未做 Authenticode 签名，
SmartScreen 提示时选「更多信息 → 仍要运行」。

macOS 也可以下载 DMG 手动安装。应用内会自动检查更新。完整步骤、校验方法和卸载说明见
[安装与更新指南](docs/install.md)。

## 隐私与安全

- **分享规则在数据层执行**：密码、有效期、下载次数和撤销不只是界面上的限制。拿着链接绕过授权、
  直接连接下载会被拒绝，自己配对的设备也一样要先授权。
- **接收不会覆盖任何文件**：收到的文件先写进临时文件，再以不重名的名字保存，不会跟随符号链接，
  对方给的文件名都会先清洗。
- **你的数据只有你能读**：密钥、设置、数据库和日志所在的文件夹只对当前用户开放（Windows 上也不向管理员组开放）。
- **默认不发送遥测**：匿名遥测需要你主动开启，设计上不包含任何个人信息，并且尊重 `DO_NOT_TRACK=1`。
  需要反馈问题时，可以导出一份脱敏的诊断包。

发现安全问题请按 [SECURITY.md](SECURITY.md) 私下报告，不要开公开 issue。

## 文档

- [安装与更新](docs/install.md)
- [手机配对](docs/phone-pairing.md)、[iOS 快捷指令](docs/ios-shortcuts.md)
- [发布签名与 Homebrew Tap](docs/release-signing-and-homebrew.md)
- 设计草案（尚未实现）：[通用云存储后端](docs/storage-backends.md)、[代理与路线](docs/proxy-and-routes.md)、
  [中继与投递速度](docs/relay-and-speed.md)
- [更新日志](CHANGELOG.md)

## 参与开发

Lightning 用 Rust、[Tauri 2](https://tauri.app) 和 [iroh](https://iroh.computer) 写成。核心逻辑都在
`crates/` 下的 Rust crate 里，桌面端（`apps/desktop`）和命令行（`crates/lightning-cli`）只是它的前端。

CI 在 Linux、Windows、macOS 上都要通过：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

桌面端：

```bash
cd apps/desktop
npm ci
npm test
npm run tauri -- build --debug --no-bundle
```

注意 `apps/desktop/src-tauri` 不在 Cargo workspace 里，需要在该目录下单独运行 `cargo clippy` 和 `cargo test`。
检查项、发布流程见 [CONTRIBUTING.md](CONTRIBUTING.md)，架构说明和必须保持的安全约定见 [CLAUDE.md](CLAUDE.md)。

## 其他

早期的 Go 版本保留在分支 `legacy-go` 和标签 `v0.0.2-go-legacy`，不再维护。

以 [MIT 许可证](LICENSE) 发布。
