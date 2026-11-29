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

---

## 5. 用自己的 Mac / Windows 电脑加速发布

发布时最费时间的是排队等 GitHub 的 macOS arm64 runner。发布期间可以让自己的 Apple 芯片 Mac 和 Windows 11 电脑临时接手 `release.yml` 里的两路构建（`Build (macOS Apple silicon)` 和 `Build (Windows x64)`）。两台可以都用，也可以只用一台，另一路照常在 GitHub 上跑。

另外，如果打标签的提交已经在 `main` 上的 push 中跑过 CI 并且成功，发布工作流不再重跑一遍 CI（Preflight 会查询）；没跑过或没通过的提交仍然跑完整的 CI。依赖安全公告检查（Advisories）每次都跑，因为新公告每天都会出现。所以合并后等 `main` 上这次提交的 CI 变绿再打标签，就能省掉一整轮 CI。

### 工作方式

`packaging/runner/release-runner.sh`（Mac）和 `packaging/runner/release-runner.ps1`（Windows）各自：

1. 检查前置条件，缺什么就打印安装命令；
2. 把最新版 [actions/runner](https://github.com/actions/runner/releases) 下载到一个新建的临时目录，并用该版本发布说明中公布的 SHA-256 校验，不一致就拒绝运行；
3. 以 `--ephemeral`（只跑一个任务，跑完自动注销）、`--unattended`、`--disableupdate` 注册一个 runner，只带一个自定义标签：`lightning-release-mac` 或 `lightning-release-win`；
4. 运行期间把仓库变量 `MACOS_RUNNER` / `WINDOWS_RUNNER` 设为这个标签。`release.yml` 的构建矩阵按 `vars.MACOS_RUNNER || 'macos-latest'`、`vars.WINDOWS_RUNNER || 'windows-latest'` 选择 runner，所以变量存在时构建派到你的电脑，不存在时回到 GitHub；
5. 任务的 `CARGO_HOME` 和 npm 缓存都指向临时目录；
6. 退出时（任务跑完、按 Ctrl+C 或出错）删除仓库变量、注销仍在册的 runner、删除整个临时目录。

只有 `release.yml` 的 `build` 任务会读这两个变量；`ci.yml`（也会为 fork 来的 PR 运行）永远不使用自托管 runner。`packaging/scripts/tests/test_repo_policy.py` 检查这两条。

### 一次性准备

两台机器都需要一个对仓库有**管理员权限**的 GitHub CLI 登录（注册 runner 和设置仓库变量都需要），以及仓库的一份 checkout（脚本从仓库里运行）。

**Mac（Apple 芯片）**

```bash
xcode-select --install                                   # Xcode 命令行工具（含 git、python3）
brew install gh && gh auth login                         # GitHub CLI
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # rustup
```

Rust 工具链不用手动装：工作流按 `rust-toolchain.toml` 安装。Node 由 `actions/setup-node` 下载到临时目录。

**Windows 11 x64**

```powershell
winget install --id Git.Git                 # Git for Windows（含 Git Bash：工作流用 shell: bash）
winget install --id GitHub.cli              # 然后 gh auth login
winget install --id Rustlang.Rustup
winget install --id Microsoft.PowerShell    # PowerShell 7（工作流有一步用 shell: pwsh）
winget install --id Python.Python.3.12
winget install --id Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

装完重新打开终端。脚本会把 Git for Windows 的 `bin` 目录放到任务 PATH 的最前面，保证 `shell: bash` 用的是 Git Bash，而不是 WSL 的 `bash.exe`。

**仓库设置（推荐）**：*Settings > Actions > General > Fork pull request workflows from outside collaborators* 选 **Require approval for all external contributors**。原因见下面的安全说明。

### 每次发布

1. 按 `CONTRIBUTING.md` 的 *Releasing* 准备好版本并合并到 `main`。
2. 在 Mac 上（仓库目录里）：

   ```bash
   bash packaging/runner/release-runner.sh
   ```

   在 Windows 上（仓库目录里）：

   ```powershell
   pwsh -ExecutionPolicy Bypass -File packaging\runner\release-runner.ps1
   ```

   默认仓库是 `xuwenbolan/Lightning`，其他仓库用 `--repo <owner>/<name>`。
3. 等两边都显示「runner 已上线」，再推送标签：`git tag v<version> && git push origin v<version>`。（演练同样可用：脚本运行时在 Actions 里手动 *Run workflow*。）
4. 每台机器跑完自己那一路构建后，脚本自动清理并退出。签名步骤期间请留在 Mac 旁边：如果这台 Mac 还没有信任这张自签名证书，导入时 macOS 可能弹出一次登录密码框，清理时可能再弹一次（见下文）。
5. 不想用了就按 Ctrl+C。如果构建任务已经派给这台机器，它会失败：在 Actions 页面取消那次运行，删除标签后重推（`git push --delete origin v<version>`）。如果脚本在任务派发前退出，任务会一直等待带该标签的 runner：同样取消后重推，这次会回到 GitHub 的 runner。

### 运行结束后本机留下什么

- **rustup 的工具链**（Mac：`~/.rustup`，Windows：`%USERPROFILE%\.rustup`）：`rust-toolchain.toml` 指定的版本和构建目标。这是共享的，下次发布直接复用；它是编译器本身，不是构建缓存。
- **Windows 上 Tauri 下载的 NSIS 工具**（`%LOCALAPPDATA%\tauri`）：这个目录如果是本次运行新建的，结束时一并删除；运行前就存在的保持不动。
- 其他都不会留下：runner 程序、工作目录（源码、`target`、Node、`node_modules`）、`CARGO_HOME`（注册表和源码）、npm 缓存都在临时目录里，退出即删除，所以两次发布之间没有任何缓存，每次都从锁文件全新构建。Mac 上临时签名钥匙串会被删除，钥匙串搜索列表恢复原样，临时添加的证书信任也会移除。仓库侧：变量被删除，runner 被注销。

签名证书的信任（Mac）：自签名证书要被信任后才能用于代码签名。在你自己的 Mac 上，工作流**从不**写入系统（管理员）信任域。如果这张证书在你的 Mac 上已经被信任（例如在钥匙串访问里设为「始终信任」），导入后身份直接有效，不添加任何信任设置；否则在用户信任域里为这次任务添加信任（macOS 会要求输入登录密码），并在 `Delete the signing keychain` 步骤里移除。如果你自己已经为这张证书设置过用户信任、身份却仍无效，脚本不会改动你的设置，而是报错停止。

如果脚本被强制终止（`kill -9`、断电），没能清理，手动收尾：

```bash
gh variable delete MACOS_RUNNER --repo xuwenbolan/Lightning     # Windows：WINDOWS_RUNNER
# 在 Settings > Actions > Runners 里删除残留的 lightning-release-* runner
# 删除临时目录：Mac 是 $TMPDIR/lightning-release.*，Windows 是 %TEMP%\lr-*
```

变量没删之前，脚本会拒绝再次启动，并提示这条命令。

### 安全说明

- **只在发布时运行。** runner 只在脚本运行期间存在，并且是 ephemeral 的：最多跑一个任务就注销。平时仓库里没有自托管 runner，变量也不存在。
- **fork 的 PR。** 公开仓库里，fork 来的 PR 运行的是 PR 自己版本的工作流文件，理论上可以写 `runs-on: lightning-release-mac` 来抢这台 runner。`test_repo_policy.py` 管得住仓库里的工作流，管不住别人 PR 里的。所以推荐开启 **Require approval for all external contributors**，并且在 runner 在线期间不要批准任何外部 PR 的工作流运行。
- **签名密钥会到你的电脑上。** 构建任务的签名步骤会拿到 Tauri 更新签名私钥和 macOS 证书（`.p12` 解码到 runner 的临时目录，导入一个临时钥匙串，步骤结束删除）。任务期间，以你的用户身份运行的其他程序理论上可以读到它们。只在你信任的机器上运行。
- **构建以你的用户身份运行，没有沙箱。** 依赖的构建脚本在你的机器上执行，防线和 GitHub runner 上一样：所有依赖来自锁文件，所有 action 固定到提交。想进一步隔离，可以单独建一个系统用户来跑脚本。
- **日志是公开的。** 公开仓库的任务日志会显示 runner 名称（随机生成）和机器名（主机名）。
- **下载校验。** runner 安装包的 SHA-256 取自 actions/runner 同一版本的发布说明，能挡住下载损坏或传输中被篡改，挡不住 actions/runner 仓库本身被攻破。
