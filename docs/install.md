# 安装与更新指南

桌面端安装包发布在 [GitHub Releases](https://github.com/xuwenbolan/Lightning/releases/latest)。每次发布均附带 `SHA256SUMS.txt` 供手动校验（macOS 执行 `shasum -a 256 -c SHA256SUMS.txt`，Windows PowerShell 执行 `Get-FileHash <文件名>`）；其余 `.sig`、`*_aarch64.app.tar.gz`、`latest.json` 文件仅供应用内更新器使用，无需手动下载。

## Windows 11（x64）

1. 从 Releases 下载 `Lightning_<版本>_x64-setup.exe` 并运行（按当前用户安装，无需管理员权限）。
2. **SmartScreen 安全提示**：安装包目前尚未进行 Authenticode 代码签名，首次运行时 Windows Defender SmartScreen 会提示未知发布者。确认文件来自官方 Releases 后，点击 **「更多信息 → 仍要运行」** 即可继续安装。

## macOS（Apple Silicon）

系统要求：Apple Silicon（M 系列芯片），macOS 13.3（Ventura）及以上。界面用到 macOS 13.3 起自带的 WebKit（Safari 16.4）的功能，更早的 13.x 打不开应用，请先在「软件更新」里升级。

### 方式一：Homebrew 安装（推荐）

Tap 仓库为 [`xuwenbolan/homebrew-tap`](https://github.com/xuwenbolan/homebrew-tap)，Cask 名称为 `lightning`：

```bash
brew tap xuwenbolan/tap
brew install --cask lightning
```

也可以一行直接安装：`brew install --cask xuwenbolan/tap/lightning`。

卸载说明：`brew uninstall --cask lightning` 会保留配置、历史记录和已配对设备；如需连同本地配置与开机自启项一并清理，请运行 `brew uninstall --cask --zap lightning`（`~/Downloads/Lightning` 中已接收的文件不会被删除）。

### 方式二：DMG 手动安装

从 Releases 下载 `Lightning_<版本>_aarch64.dmg`，打开后将 `Lightning.app` 拖入「应用程序」（`Applications`）文件夹。

### 首次打开提示（自签名、未公证）

当前 macOS 构建使用项目固定的自签名代码签名证书签名，但**尚未经过 Apple 公证（Notarization）**，首次启动时会被 Gatekeeper 拦截。可通过以下任一方式放行一次：

- 在访达（Finder）的「应用程序」中**右键点击 `Lightning.app` → 选择「打开」**，在弹出框中确认打开；
- 或者先尝试打开一次后，前往 **「系统设置 → 隐私与安全性」**，在底部安全栏点击 **「仍要打开」**。

（Homebrew 安装用户也可按终端提示执行 `xattr -dr com.apple.quarantine /Applications/Lightning.app`。）

## 应用内更新（In-App Updates）

- **自动检查与网络配置**：Windows 与 macOS 桌面端默认在后台自动检查并下载新版本，也可在「设置 → 更新」中手动检查，或按需配置 **GitHub 镜像**与 **HTTP / SOCKS5 代理**。
- **签名与版本校验**：所有更新包均使用项目固定的 **Ed25519 私钥**签名；客户端内置对应公钥，安装前强制校验签名及签名内绑定的版本号，防止篡改或降级。
- **传输保护**：更新下载就绪后不会打断正在进行的收发任务。点击「重启以更新」时，若有活跃传输，应用会等待传输完成后再自动安装重启（也可手动选择「立即重启」）。
- **与 Homebrew 及系统权限协同**：macOS Cask 已声明 `auto_updates true`，日常升级直接走应用内更新即可，不会与 `brew upgrade` 冲突；由于跨版本复用同一张固定代码签名证书，更新后 macOS 会保留已授予的「本地网络」权限，无需每次重新授权。

## 手机连接（Android 与 iPhone）

手机端无需安装独立 App，与电脑连接同一局域网（Wi-Fi）即可使用：

- **手机浏览器网页（Android / iPhone）**：在电脑端「设备 → 添加设备」中选择手机生成一次性配对二维码，用手机扫码在浏览器中打开，即可收发文件（支持断点续传）与同步剪贴板。首次打开会因电脑自签名的 HTTPS 证书出现浏览器安全提示，确认在自己的网络下继续访问即可。详见 [手机配对与网页说明](phone-pairing.md)。
- **iPhone 快捷指令（Shortcuts）**：如需通过系统共享表单、轻点背面或操作按钮收发文件与剪贴板，可在电脑端生成快捷指令专用凭据，并在 iPhone 上导入及信任桌面端证书。详见 [iOS 快捷指令配置指南](ios-shortcuts.md)。
