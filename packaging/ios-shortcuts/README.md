# 预制的 iOS 快捷指令

桌面端「添加 iOS 快捷指令」向导（[docs/ios-shortcuts.md](../../docs/ios-shortcuts.md)）第 4 步让 iPhone 扫码添加这三个快捷指令：

| 文件 | 快捷指令 | 做什么 |
|---|---|---|
| `send-clipboard.shortcut` | 发送剪贴板 | `POST /api/v1/clipboard`，正文是剪贴板 |
| `pull-clipboard.shortcut` | 拉取剪贴板 | `GET /api/v1/clipboard?format=raw` → 拷贝至剪贴板 |
| `send-files.shortcut` | 发送文件 | 分享菜单输入（可多选），每个文件一次 `POST /api/v1/files`，表单字段 `file` |

它们由 `build_shortcuts.py` 生成（`WFWorkflowActions` 属性列表），不要手改生成的文件。每个快捷指令第一次运行时先找 iCloud 云盘「快捷指令」文件夹里的 `Lightning.json`；没有就提示扫描向导第 5 步的二维码，用「匹配文本」核对内容（`v` 为 1、`url` 为 `^https://[a-z0-9-]+\.local:[0-9]{1,5}$`，否则拒绝），存成 `Lightning.json`（每次读回时再核对一遍），之后三个快捷指令都不再询问。令牌因此存在 iCloud 云盘里（未开启「高级数据保护」时不是端到端加密），这一点在 docs/ios-shortcuts.md 中向用户说明了。

`packaging/scripts/tests/test_ios_shortcuts.py` 检查生成结果（请求地址、Bearer 头、表单字段、分享菜单输入、控制流配对）。它只能检查结构；动作的参数名是按 Shortcuts 的文件格式写的，**必须在真机上导入并运行一遍**确认。

## 发布步骤（需要一台 Mac）

1. **生成并签名**（macOS 12 及以上，已登录 Apple ID，需要联网）：

   ```bash
   packaging/ios-shortcuts/sign.sh
   ```

   它先运行 `build_shortcuts.py` 生成 `unsigned/*.shortcut`（不进 git），再把每个文件复制到临时目录、改成中文名，执行
   `shortcuts sign --mode anyone --input <临时目录>/发送剪贴板.shortcut --output <临时目录>/out/发送剪贴板.shortcut`，并检查输出以 `AEA1` 开头（签名后的快捷指令是 Apple Encrypted Archive）。通过检查后同一份结果存两处：
   - `signed/send-clipboard.shortcut` 等（文件名保持 ASCII，`lightning-core` 用 `include_bytes!` 引用它们；应用从电脑提供下载时以中文名 `发送剪贴板.shortcut` 发给手机）；
   - `named/发送剪贴板.shortcut`、`named/拉取剪贴板.shortcut`、`named/发送文件.shortcut`（不进 git），用来 AirDrop 或在 Mac 上导入。

   为什么要中文文件名：快捷指令文件里没有名字，「快捷指令」App 导入文件时以文件名作为快捷指令的名字。所以直接导入 `signed/` 里的文件会得到 `send-clipboard` 这样的名字，导入 `named/` 里的就是「发送剪贴板」。iCloud 链接用的是分享时资料库里那个快捷指令的名字，所以分享前要确认名字是中文的（从 `named/` 导入就是）。

   `--mode anyone` 让任何人都能导入；签名里带有签名者 Apple ID 的证书信息，介意的话改用下面第 3 步的 iCloud 链接，不提交签名文件。

2. **试用**：把 `named/` 里的文件 AirDrop 到 iPhone（或在 Mac 上双击导入「快捷指令」），按向导走一遍：扫连接二维码、发送剪贴板、拉取剪贴板、在照片里多选几张用分享菜单「发送文件」。

3. **通过 iCloud 分享**（推荐，向导默认用它）：在 iPhone 或 Mac 的「快捷指令」里导入签名后的文件，对每个快捷指令选「共享」→「拷贝 iCloud 链接」。链接形如 `https://www.icloud.com/shortcuts/<32 位十六进制>`。

4. **把链接填进代码**：`crates/lightning-core/src/service/ios_shortcut_links.rs`：

   ```rust
   pub(crate) const SEND_CLIPBOARD: &str = "https://www.icloud.com/shortcuts/…";
   pub(crate) const PULL_CLIPBOARD: &str = "https://www.icloud.com/shortcuts/…";
   pub(crate) const SEND_FILES: &str = "https://www.icloud.com/shortcuts/…";
   ```

   空字符串表示还没有发布：向导改用应用内置的签名文件（下一步），两者都没有时隐藏那一项并提示手动创建。测试 `icloud_links_are_shortcut_links_or_empty` 检查链接格式。

5. **（可选）内置签名文件，作为离线方式**：提交 `signed/*.shortcut`。`lightning-core` 编译时用 `include_bytes!` 把它们打进应用；没有 iCloud 链接的那一项，向导显示一个一次性下载二维码（`/api/v1/setup/<令牌>`，10 分钟、只能用一次），iPhone 从电脑下载后在「文件」→「下载」里轻点导入。仓库里的空文件表示还没有签名；测试检查这些文件要么为空、要么以 `AEA1` 开头。

两种方式的取舍：iCloud 链接打开的是 Apple 自己的「添加快捷指令」页面，更新快捷指令只需在 iCloud 上重新分享、不用发版，推荐默认使用；内置文件不依赖 iCloud 和外网，适合 iPhone 不能上外网或不想用 iCloud 的情况，但每次修改都要重新签名并发版。

修改快捷指令后：改 `build_shortcuts.py`，重新运行 `sign.sh`，重新分享 iCloud 链接（链接会变，要更新常量），提交签名文件。
