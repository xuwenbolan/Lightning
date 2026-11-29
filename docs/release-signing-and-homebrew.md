# 发布签名、密钥备份与 Homebrew Tap 指南

本文档定义 Lightning v2 的完整发布信任链：**自建 Homebrew Tap + Tauri v2 Updater（固定 Ed25519 私钥）+ macOS 固定代码签名身份**。

---

## 1. 三者职责分工（绝不冲突）

| 组件 | 明确职责 |
| :--- | :--- |
| **自建 Homebrew Tap**（macOS ARM64） | 负责首次安装（`brew install --cask <owner>/tap/lightning`）、卸载与清理（`zap`）、以及命令行更新；Cask 中声明 `auto_updates true` 避免与内置更新器冲突 |
| **Tauri v2 Updater**（Win11 + macOS） | 负责应用内静默检查、后台下载、固定 **Ed25519 签名验证**、自定义镜像/代理、以及**活跃传输保护锁**（有传输任务时不重启） |
| **macOS 固定代码签名身份** | 参考 [NetworkAnalyzer](https://github.com/shamoon-2026/NetworkAnalyzer) 的实践，保持跨构建稳定的应用签名身份，避免 macOS 每次更新后重置局域网（Local Network）授权 |

### Tauri v2 产物格式说明
- **Windows 11 (`x86_64`)**：Tauri v2 NSIS 默认直接生成 **`.exe` + `.exe.sig`**（除非显式开启 `v1Compatible`，不再生成 v1 的 `.nsis.zip.sig`）。
- **macOS Apple Silicon (`aarch64`)**：生成 **`.dmg` + `.app.tar.gz` + `.app.tar.gz.sig`**，以及汇总清单 **`latest.json`**。

---

## 2. 创建 10 年固定自签名代码签名证书（macOS）

参考 `NetworkAnalyzer` 在 macOS 上的实测经验：**Ad-hoc 签名每次重新构建都会改变应用身份**，导致系统无法记住旧版本的局域网权限授权（新版本 macOS 上可能直接拒绝局域网扫描/连接）。

使用一张 **10 年有效期的固定自签名代码签名证书** 并在 CI 中复用同一张证书，可稳定保持应用签名身份：

1. 在 macOS 上打开 **钥匙串访问（Keychain Access）** → 菜单栏 `证书助理 → 创建证书...`。
2. 填写：
   - **名称**：例如 `Lightning Code Signing`（记为 `MACOS_SIGNING_IDENTITY`）
   - **身份类型**：`自签名根证书`
   - **证书类型**：`代码签名（Code Signing）`
   - 勾选 **「让我覆盖默认值」**，将有效期改为 **3650 天（10 年）**。
3. 在「登录」钥匙串中找到该证书和私钥，右键 **导出为 `.p12`**（设置强密码 `MACOS_CERT_PASSWORD`）。
4. 转为 Base64 并写入 GitHub Repository Secrets：
   ```bash
   base64 -i lightning-codesign.p12 | pbcopy
   ```
   配置 3 个 Secrets：
   - `MACOS_CERT_P12`：上述 Base64 字符串
   - `MACOS_CERT_PASSWORD`：`.p12` 导出密码
   - `MACOS_SIGNING_IDENTITY`：例如 `Lightning Code Signing`

> [!CAUTION]
> **必须离线加密备份该 `.p12` 证书！**
> 即使重新生成一张完全同名的自签名证书，其公钥指纹也会彻底改变，导致 macOS 视为全新应用身份并重置所有已授予的局域网权限。

---

## 3. Tauri Updater 固定 Ed25519 私钥与强制备份

生成一次性的更新签名密钥对：

```bash
npx @tauri-apps/cli signer generate -w ~/.tauri/lightning-updater.key
```

1. 将生成的**公钥**填入 `apps/desktop/src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。
2. 将**私钥内容**与密码配置为 GitHub Secrets：
   - `TAURI_SIGNING_PRIVATE_KEY`
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`

> [!CAUTION]
> **强制安全要求：必须独立离线加密备份 `lightning-updater.key`！**
> 除了存放在 GitHub Actions Secrets 中外，务必将该私钥离线加密备份到密码管理器（如 1Password / KeePassXC）或加密 U 盘。**一旦私钥丢失，所有已安装客户端将永久无法验证后续版本更新，只能要求用户手动重新下载安装。**

---

## 4. 配置自建 Homebrew Tap 自动同步

1. 在 GitHub 上新建公开仓库（例如 `xuwenbolan/homebrew-tap`）。
2. 给工作流该仓库的写权限，写入主仓库 `release` 环境的 Secrets：
   - `HOMEBREW_TAP_REPO`：`xuwenbolan/homebrew-tap`
   - `HOMEBREW_TAP_DEPLOY_KEY`：在 tap 仓库添加一个有写权限的 Deploy key，这里填它的私钥（推送走 SSH）；
3. 推送 `v*` 标签触发 `.github/workflows/release.yml` 后，CI 将自动构建、签名、发布 GitHub Releases，并自动计算 `aarch64.dmg` 的 SHA256 推送更新至 `Casks/lightning.rb`。

用户安装方式：
```bash
brew tap xuwenbolan/tap
brew install --cask lightning
```
