# 参与 Lightning 开发

感谢参与。本文说明一个改动要通过哪些检查，以及如何发布。架构说明和维持安全模型的规则在 `CLAUDE.md`；
安全问题请按 `SECURITY.md` 报告，不要开公开 issue。

## 环境准备

- **Rust**：`rust-toolchain.toml` 固定了编译器版本（含 rustfmt 和 clippy）；在仓库里第一次运行 `cargo` 时
  rustup 会自动安装（或者手动 `rustup toolchain install`）。
- **Node**：`.node-version` 中的版本（任何能读这个文件的版本管理器都可以）。它自带的 npm 是 11.19 或更高，
  能读下面说的安装脚本策略；npm 12 也可以。
- **Linux**：桌面端链接 WebKitGTK：
  `sudo apt-get install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev`。
- 或者直接在 dev container（`.devcontainer/`）里打开仓库，以上都已装好。

### npm 依赖与安装脚本

用 `npm ci` 安装 JavaScript 依赖（不要用 `npm install`），装出来的就是 `package-lock.json` 记录的版本。

npm 12 默认不运行依赖的安装脚本（`preinstall` / `install` / `postinstall`），只运行 `package.json` 的
`allowScripts` 允许的那些。`apps/desktop` 里的设置是：

- `package.json` 的 `allowScripts`：目前没有任何依赖需要运行安装脚本（Vite 8 用 Rolldown 打包，esbuild 已不在依赖树里）。
  只拒绝了 `fsevents`：2.3.3 的包里已经带了编译好的 `fsevents.node`，没有安装脚本，但锁文件里它带着安装脚本的标记，
  不表态的话 macOS 上的 `npm ci` 会失败。条目只写包名、不写版本，Dependabot 升级时不需要跟着改。
- `.npmrc` 的 `strict-allow-scripts=true`：任何**没有表态**的安装脚本都让 `npm ci` 直接失败，而不是在 npm 12 下被悄悄跳过、
  在 npm 11 下被悄悄执行。这样本地（npm 12）和 CI（Node 24 自带的 npm 11.19）的结果完全一致。

新增或升级的依赖带来了新的安装脚本时，`npm ci` 会报 `ESTRICTALLOWSCRIPTS` 并列出包名。先看清楚那个脚本做什么，
再在 `allowScripts` 里写 `"<包名>": true`（需要执行）或 `false`（不需要），不要用 `--dangerously-allow-all-scripts`
或 `--ignore-scripts` 绕过（`npm install-scripts ls` 可以列出还没表态的包）。`test_repo_policy.py` 会检查
`allowScripts` 正好覆盖锁文件里所有带安装脚本的包，也会拒绝工作流里绕过策略的参数。

## 检查

CI（`.github/workflows/ci.yml`）在 Linux、Windows 和 macOS 上运行这些检查。推送前请先在本地跑一遍：

```bash
# Rust workspace（核心库、CLI）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# 桌面端：apps/desktop/src-tauri 是独立的 Cargo workspace，上面的命令不会编译它。
# 先构建前端：Tauri 的宏在编译时嵌入 ../dist。
cd apps/desktop
npm ci
npm run typecheck && npm run build && npm test
cd src-tauri
cargo fmt -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cd .. && npm run tauri -- build --debug --no-bundle -- --locked

# 发布工具和仓库规则（Python 3.11+，不需要额外的包）
python3 packaging/scripts/check_versions.py
python3 -m unittest discover -s packaging/scripts/tests

# 基准测试脚本（只在改了 tools/bench 时需要）
python3 -m unittest discover -s tools/bench/tests
```

警告即错误。不要为了让改动通过而用 `#[allow(...)]` 压掉 lint，修它指出的问题。

评审会检查的几条规则（详见 `CLAUDE.md`）：

- 下层 crate 不依赖上层（`proto` < `crypto` < `storage` < `net` / `bridge` < `core` < CLI 和桌面端）。
- 在数据协议上，没有租约的原始分享链接必须一直下载失败，对已配对设备也一样。改分享或传输时保持这条测试为绿。
- 遥测事件是封闭的列表，不含个人数据。名字、节点 ID、文件名、URL、剪贴板内容和密钥不进遥测，也不进 info 级日志。
- `apps/desktop/src/lib/tauri/` 手工镜像了前端用到的 Rust 类型。改这些类型或命令签名时，在同一个改动里同步
  更新它和 `generate_handler!`。
- 旧版本写下的设置文件、数据库、链接和控制消息必须仍能读取：新字段带 serde 默认值，冻结的样本测试不要改。

### 依赖

Dependabot 每周提出更新。Advisories 工作流每天、以及每次改动清单或锁文件时，检查两个 Cargo 锁文件和 npm。
它失败时，升级那个依赖。如果升级不了、而且有漏洞的代码在 Lightning 里根本走不到，就把该公告加进
`.cargo/audit.toml`，写明理由和什么情况下可以删掉这一条；`packaging/scripts/tests/test_repo_policy.py`
里的测试会让代码一直符合这个理由。

Tauri 的 crate 和 `@tauri-apps/*` npm 包必须保持相同的次版本号（否则 Tauri CLI 拒绝构建），所以它们的次版本升级
手工进行，一起升。

GitHub Actions 固定到 commit SHA。要更换一个，先查出 SHA
（`git ls-remote https://github.com/<owner>/<action> refs/tags/<version>`；带注释的 tag 取 `^{}` 那一行），
并在后面的注释里保留版本号。

## 发布（Releasing）

推送 tag `v<version>` 时，由 `.github/workflows/release.yml` 构建、签名并发布。`<version>` 是应用版本，
所有清单里都一样。旧 Go 版本的 tag `v0.0.1` 和 `v0.0.2` 排在 `v0.1.0` 前面。带预发布后缀的 tag（`v0.2.0-rc.1`）
发布为 pre-release：应用内更新和 Homebrew Tap 只跟随正式版。各种签名的背景见
[docs/release-signing-and-homebrew.md](docs/release-signing-and-homebrew.md)。

### 每次发布

1. 在每个有版本号副本的地方改成新版本。检查脚本会列出它们，并指出哪个不对：
   - `Cargo.toml`（`[workspace.package] version`）和 `apps/desktop/src-tauri/Cargo.toml`
   - `apps/desktop/src-tauri/tauri.conf.json`（除非它读取 `../package.json`）
   - `apps/desktop/package.json` 和 `package-lock.json`
     （在 `apps/desktop` 里执行 `npm version <version> --no-git-tag-version` 会同时改这两个）
   - 两个 `Cargo.lock`：分别在根目录和 `apps/desktop/src-tauri` 里执行 `cargo update --workspace`
2. 把 `CHANGELOG.md` 里的 `## [Unreleased]` 改成 `## [<version>] - <日期>`，并在上面新开一个空的 `## [Unreleased]`。
   这一节就是发布说明，也是应用内更新显示的内容。
3. `python3 packaging/scripts/check_versions.py --tag v<version>` 必须通过。合并这个改动。
4. 可选但很便宜：合并后手动运行发布工作流（*Actions › Release › Run workflow*，分支 `main`，signing 选
   `release-keys`）。它除了发布什么都做，所以 Secret 写错或缺失现在就能发现，而不是打了 tag 之后。
5. 给合并后的 commit 打 tag 并推送：`git tag v<version> && git push origin v<version>`。

之后工作流会：用每一个版本来源和更新公钥核对 tag；对这个 commit 跑 CI（如果 `main` 上这次提交的 push 已经跑过 CI
并且通过，就跳过）和依赖安全检查（每次都跑）；构建 Windows x64 和 macOS Apple Silicon；用应用内置的公钥校验每个
更新包；写一份 `latest.json`、`SHA256SUMS.txt` 和发布说明，全部上传到一个**草稿**发布，核对 GitHub 上的每个文件
都没有变，然后才公开。任何一步失败都不会有东西公开。修好原因后重新推送 tag（先删掉：
`git push --delete origin v<version>`），失败的那次留下的草稿会被替换。已经公开的发布永远不会被替换：用新版本号向前修。

### 用自己的 Mac 和 Windows 电脑构建

发布的大部分时间花在排队等 GitHub 的 macOS runner 上。发布期间可以让自己的 Apple 芯片 Mac 和 Windows 11 电脑接手
两路构建：在 Mac 上运行 `packaging/runner/release-runner.sh`，在 Windows 上运行 `packaging/runner/release-runner.ps1`，
等出现「runner 已上线」后再推送 tag。每个脚本注册一个只跑一个任务的临时 runner，只把发布构建派给它（仓库变量
`MACOS_RUNNER` / `WINDOWS_RUNNER`），退出时删除 runner、变量和临时目录。CI 永远不使用这些机器。前置条件、会留下什么
以及安全说明见 [docs/release-signing-and-homebrew.md](docs/release-signing-and-homebrew.md) 第 5 节。

### 演练

*Run workflow* 选 signing `throwaway` 时不需要任何 Secret，可以从任何分支运行：它用这次运行临时生成的更新密钥签名，
产物作为这次运行的 artifact 保留。这些构建永远无法自我更新，不要发给别人。

### 一次性设置（仓库所有者）

Secret 可以是仓库 Secret，最好放在名为 `release` 的环境里（*Settings › Environments*）。在 *Deployment branches and
tags* 里选 *Selected branches and tags*，允许 tag 模式 `v*` 和分支 `main`（`release-keys` 演练从 `main` 运行），这样从
其他分支运行的工作流拿不到它们。环境上可以再加一个必需的审核人（可选）：那样每次发布的每条构建线和 Tap 都要等一次批准。
（本仓库的环境 `release` 和下面标为已配置的 Secret 都已设置好。）

**更新签名密钥（已配置）。** `tauri.conf.json` 的 `plugins.updater.pubkey` 是应用内置的更新公钥，发布工作流在它还是
占位符时拒绝构建（`python3 packaging/scripts/check_updater_config.py` 可以检查）。密钥对只在一台可信的机器上、
仓库之外生成一次：

```bash
cd apps/desktop && npm ci
npm run tauri -- signer generate -w ~/.tauri/lightning-updater.key
```

把 `lightning-updater.key.pub` 里的那一行写进 `plugins.updater.pubkey` 并提交，再添加 Secret
`TAURI_SIGNING_PRIVATE_KEY`（`lightning-updater.key` 的内容）和 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。私钥和密码要离线
备份：丢失后任何已安装的副本都无法再更新。

**macOS 代码签名（已配置自签名证书）。** 不配置时应用是 ad-hoc 签名：Gatekeeper 拦截首次打开，而且 macOS 把每次更新
都当成新应用（重新询问「本地网络」权限）。三项要么都设，要么都不设：`MACOS_CERT_P12`（证书连同私钥导出的 `.p12`，
base64 编码）、`MACOS_CERT_PASSWORD`、`MACOS_SIGNING_IDENTITY`（证书的通用名称）。自签名证书让应用身份跨更新保持稳定，
但不能让 Gatekeeper 放行；只有 **Developer ID Application** 证书（Apple Developer Program）可以。

**macOS 公证（需要 Developer ID 证书）。** 三项要么都设，要么都不设：`APPLE_ID`、`APPLE_PASSWORD`（这个 Apple ID 的
App 专用密码）、`APPLE_TEAM_ID`。设了之后发布会经过公证，cask 去掉 Gatekeeper 提示，发布说明也会写明。只配置一半时，
工作流会拒绝，而不是构建出和预期不同的东西。

**Windows 代码签名（可选）。** 尚未配置。不配置时 SmartScreen 在首次安装时提示未知发布者。需要 Authenticode 证书
（OV/EV）或 Azure Trusted Signing 账号；然后在 `tauri.conf.json` 里设置 `bundle.windows.signCommand`
（或 `certificateThumbprint`），并把凭据交给 `release.yml` 中 *Bundle and sign* 这一步（那里有标注）。
发布说明会报告安装包是否已签名。

**Homebrew Tap（已配置）。** 需要一个公开仓库，例如 `<owner>/homebrew-tap`，并用一把允许写入的部署密钥让工作流
推送（`HOMEBREW_TAP_DEPLOY_KEY`，私钥；经 SSH 推送），再设置 `HOMEBREW_TAP_REPO`（`<owner>/homebrew-tap`）。每次正式
发布后，工作流填好 `packaging/homebrew/Casks/lightning.rb`，确认下载 URL 提供的就是这次构建的 DMG，再推送。用户之后
执行 `brew install --cask <owner>/tap/lightning`。

### Android

CI 还不构建 Android。等 Android 工程出现在 `apps/desktop/src-tauri/gen/android` 后，在 `ci.yml` 里 `desktop` 旁边加一个
CI 任务，在 `release.yml` 里 `build` 旁边加一条发布构建线（两处都有标注），并使用只有所有者能创建的签名 keystore。
不要提交 keystore 或 `key.properties`；`.gitignore` 已经排除了它们。
