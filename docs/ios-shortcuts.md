# iOS 快捷指令（Shortcuts）互通配置指南

Lightning 桌面端内置了局域网 Bridge，支持 **HTTPS** 与 **签名 + 加密通道** 两种模式（默认拒绝在非 TLS 局域网 HTTP 中传输明文 Bearer Token，绝不默认局域网可信）。局域网服务只在至少配对了一台手机、正在显示配对二维码或正在进行 iPhone 设置向导时才会监听端口，并且只接受从本机局域网地址进来的连接。

手机网页（Android / iPhone 浏览器）用一次性二维码配对，见 [phone-pairing.md](phone-pairing.md)。本文只讲快捷指令。

快捷指令的「获取 URL 内容」遇到不受信任的证书会直接失败（不能像浏览器那样点「继续访问」），所以 iPhone 必须先信任桌面端的证书。推荐用桌面端的设置向导（第 1 节）一路扫码完成；手动方式见第 2 节。

---

## 1. 推荐：桌面端「添加 iOS 快捷指令」向导

在桌面端「设备与联系人」→「添加」→「添加设备…」（⇧⌘N / Ctrl+Shift+N）→「手机」→ 手机类型选 iPhone →「添加 iOS 快捷指令」→「开始」。向导会占满添加设备的窗口，「关闭向导」回到手机配对，完成后选中新的 iPhone。iPhone 和电脑要连同一个 Wi-Fi，整个过程只扫码，不需要在电脑和手机之间拷文件。

### 第 1 步：安装描述文件

向导显示一个二维码，指向一次性下载地址 `https://<电脑名>.local:53318/api/v1/setup/<一次性令牌>`（只用 `.local` 名字：根证书只为它担保，之后的图标和快捷指令也都用它；手机解析不了 `.local` 时在这一步就能发现）。用 iPhone 相机扫码，在 Safari 中打开：

- 第一次会提示「此连接非私人连接」（此时 iPhone 还不信任桌面端），轻点「显示详细信息」→「访问此网站」，再允许下载描述文件。
- 令牌是 256 位随机数，10 分钟内有效、只能用一次；桌面端只在内存里保存它的哈希。过期或用过后在向导里点「新的二维码」。
- 下载接口只在向导打开时存在（否则和任何未知路径一样返回 404），只接受 GET（HEAD 返回 405，不会消耗令牌），必须走 HTTPS，未知令牌按地址和总数限流（与配对相同：同一地址每分钟 5 次，所有地址合计 20 次）。向导最多让局域网服务多开 30 分钟，关闭向导后如果没有已配对的手机就停止监听。

描述文件（未签名，iOS 会显示「未验证」）包含两项：

| 内容 | 说明 |
|---|---|
| `com.apple.security.root` | 这台桌面自己的**根证书**（见第 3 节「证书与信任」）。 |
| `com.apple.webClip.managed` | 主屏幕上的「Lightning」图标，打开 `https://<电脑名>.local:53318/`（手机网页），图标用的是应用图标。 |

描述文件名为 `Lightning (AB:CD:EF:01)`，括号里是根证书 SHA-256 的前 4 个字节；向导同时显示完整的 SHA-256。描述文件的标识符按桌面固定，重新安装会替换旧的，不会多出第二个图标。

### 第 2 步：安装并信任根证书

1. 「设置」→「通用」→「VPN与设备管理」→ 轻点「Lightning (AB:CD:EF:01)」→「安装」。
2. **安装前**轻点「更多详细信息」→ 证书，核对 SHA-256 与向导显示的完全一致，不一致就不要安装。描述文件是通过还不受信任的连接下载的，同一 Wi-Fi 里的攻击者可以换成他自己的描述文件（名字也可以照抄），核对完整指纹是唯一能确认它没被替换的办法。
3. 「设置」→「通用」→「关于本机」→「证书信任设置」→ 打开「Lightning Local CA ……」的开关（[Apple：信任手动安装的证书描述文件](https://support.apple.com/102390)）。

### 第 3 步：检查连接

轻点主屏幕上新出现的 Lightning 图标。直接打开、没有「非私人连接」的提示，说明信任已生效；如果仍有提示，回到第 2 步打开开关。图标打开的是 `.local` 地址，网页的配对按地址分开保存：如果图标里的页面显示「未配对」，在向导这一步点「配对这个页面」，用 iPhone 相机扫出现的二维码，在 Safari 中打开即可（主屏幕图标不是全屏 App，和 Safari 共用存储，之后从图标打开也是已配对的）。这一步用的是普通的新手机配对码（一次性、10 分钟、只存哈希），网页会作为一台单独的手机（默认名「iPhone 网页」）出现在设备列表里，与快捷指令的设备互不影响；没有复用快捷指令设备的「重新连接」，因为重新连接会换掉 token，快捷指令就连不上了。之前在 IP 地址上配对过的网页会提示「改用 <电脑名>.local 打开」，点一下即可把同一台设备搬过来（见 [phone-pairing.md](phone-pairing.md) 第 5 节）。

### 第 4 步：添加快捷指令

向导为三个预制快捷指令各显示一个二维码：

| 快捷指令 | 做什么 |
|---|---|
| 发送剪贴板 | `获取剪贴板` → `POST /api/v1/clipboard`（`text/plain; charset=utf-8`）。适合绑定到「轻点背面」或操作按钮。 |
| 拉取剪贴板 | `GET /api/v1/clipboard?format=raw` → `拷贝至剪贴板`。 |
| 发送文件 | 在分享菜单中显示，接受多个文件；对每个文件发一次 `POST /api/v1/files`（表单字段 `file`）。 |

二维码优先指向作者在 iCloud 上分享的链接（扫码后在「快捷指令」中轻点「添加快捷指令」）；没有填 iCloud 链接时，指向桌面端提供的一次性下载（应用内置的已签名 `.shortcut` 文件，下载后在「文件」→「下载」中轻点即可添加）；两者都没有的那一项，向导会注明并提示用本文第 2 节的方式手动创建。快捷指令的源文件和签名、发布方法见 [packaging/ios-shortcuts/README.md](../packaging/ios-shortcuts/README.md)。

### 第 5 步：连接快捷指令

点「生成连接二维码」：桌面端创建一台 iPhone 设备（`LightningService::create_shortcut_credentials`），并显示一个只在向导里出现的二维码，内容是一小段 JSON：

```json
{"v":1,"url":"https://<电脑名>.local:53318","token":"<Bearer token>","device":"<设备 UUID>","desktop":"<桌面 id>"}
```

第一次运行任一快捷指令时，它会请你扫这个二维码，先核对内容（`v` 必须是 1，`url` 必须是 `https://<名字>.local:<端口>` 的形式，否则拒绝，以免别人的二维码把令牌引到别处），再把内容存成 iCloud 云盘「快捷指令」文件夹里的 `Lightning.json`（没开 iCloud 云盘时在「我的 iPhone」→「快捷指令」），之后三个快捷指令都直接读取（读取后同样核对一遍），不再询问。快捷指令第一次带着令牌连上桌面端时（Bearer 令牌只能走 HTTPS，说明证书信任已生效），向导显示「已连接」（`AppEvent::PhoneFirstSeen`）。

关于令牌存放的位置：

- `Lightning.json` 是普通文件。开了 iCloud 云盘时它会同步到 iCloud 和同一 Apple ID 的其他设备；除非开启了 iCloud 的「高级数据保护」，iCloud 云盘不是端到端加密的。
- 令牌只在局域网内、经 HTTPS 连到这台桌面时有用；桌面端只保存它的哈希。泄露或不用了，在桌面端设备列表中移除这台 iPhone，令牌立即失效。
- 要重新连接：删除 `Lightning.json`，在向导第 5 步生成新的二维码，再运行快捷指令扫码。
- 没有用「导入问题」（Import Questions）：那需要在添加快捷指令时手动输入令牌，令牌会写进快捷指令本身，分享快捷指令时也更容易连令牌一起分享出去。
- 桌面改名后 `.local` 名字随之改变，快捷指令会连不上：删除 `Lightning.json` 重新扫码即可。

---

## 2. 手动方式

### 生成快捷指令凭据

在桌面端「设备」里添加手机时选择 iPhone →「改用 iPhone 快捷指令」→「生成快捷指令信息」（对应 `LightningService::create_shortcut_credentials`；CLI：`lightning pair-ios "<名字>"`）。这一步会立刻创建设备，并且只显示一次：

- **Device ID**：设备 UUID
- **LAN URL**：第一条是 `https://<电脑名>.local:53318`，之后每个局域网地址一条（`https://<IP>:53318`，只在手机解析不了 `.local` 时用）
- **TLS 公钥指纹（SHA-256）**：证书公钥的 SHA-256，冒号分隔的十六进制。证书会随电脑的局域网地址重新签发，但密钥不变，所以这个指纹一直不变
- **Bearer Token**：仅允许在 **HTTPS (TLS)** 下使用
- **Device Key（32 字节 Hex）**：用于签名通道（时间戳签名 + 防重放 Nonce + `XChaCha20-Poly1305` 负载加密）

凭据丢了或泄露了，在设备列表里删除这台设备再重新生成即可。

### 方案 A（推荐）：HTTPS TLS + 根证书信任

把桌面端的根证书（数据目录下 `tls/bridge_ca_cert.der`）导入 iPhone，并且只用 `https://<电脑名>.local:53318` 访问（按 IP 访问时服务器给的是自签名证书，根证书不为它担保）（`设置 → 通用 → VPN与设备管理` 安装描述文件，并在 `关于本机 → 证书信任设置` 启用完全信任）。安装前请核对证书的 SHA-256 与桌面端显示的一致。向导第 1 步做的就是这件事，只是不用手动传文件。之后所有请求全程受 TLS 保护，可安全使用 `Authorization: Bearer <Token>`。

快捷指令按下面的方式自己搭（地址用 `https://<电脑名>.local:53318`，它随电脑换网络也不变）：

1. **发送剪贴板 → 电脑（推荐绑定「轻点背面 / 操作按钮」）**：
   - `获取剪贴板` → `POST https://<地址>:53318/api/v1/clipboard`
   - Header：`Authorization: Bearer <Token>`、`Content-Type: text/plain; charset=utf-8`
   - Body：`剪贴板`
2. **拉取电脑剪贴板 → iPhone**：
   - `GET https://<地址>:53318/api/v1/clipboard?format=raw`
   - Header：`Authorization: Bearer <Token>`
   - `拷贝至剪贴板`
3. **分享菜单发送照片 / 文件 → 电脑**：
   - 开启「在共享表单中显示」→ `POST https://<地址>:53318/api/v1/files`
   - Header：`Authorization: Bearer <Token>`
   - Body：`表单（Form）`，字段 `file` = `快捷指令输入`（多个文件时用「重复每一项」逐个发送）

### 方案 B：签名 + 加密通道（不信任证书时）

非 TLS HTTP 模式下，Bridge 会以 `426 Upgrade Required` 拒绝明文 Bearer Token，网页也无法使用。客户端需用配对得到的 `Device Key` 走签名通道（协议 v2，参考实现是 `crates/lightning-bridge/src/signed.rs` 里的 `Signer`）：

- 从 Device Key 派生四把互不相同的密钥：`blake3::derive_key("lightning-bridge v2 request mac" | "… request body" | "… response mac" | "… response body", device_key)`。
- 先 `GET /api/v1/health` 取 `epoch`。它每次启动都会变，所以重启前录下的请求在重启后无法重放；签名不对时 401 响应会在 `X-Lightning-Epoch` 里给出当前值。
- 请求头：`X-Lightning-Device`、`X-Lightning-Timestamp`（Unix 秒，与电脑相差不超过 60 秒）、`X-Lightning-Nonce`（不重复）、有请求体时还有 `X-Lightning-Body-Hash`，以及 `X-Lightning-Signature` = 请求 MAC 密钥对下列各行（以 `\n` 连接）的 keyed BLAKE3：`lightning-bridge-request-v2`、epoch、方法、路径、查询串（不含 `?`）、时间戳、nonce、`Content-Type`、`X-Lightning-Inner-Type`、请求体哈希。
- 请求体一律加密：`Content-Type: application/vnd.lightning.e2ee`，真实类型放在 `X-Lightning-Inner-Type`，内容用请求体密钥按 `LENC` 分块流格式（XChaCha20-Poly1305）加密；`X-Lightning-Body-Hash` 是加密后字节的 BLAKE3。上传文件时，全部内容核对无误后文件才会出现在下载目录。
- 响应同样加密（密钥 = 响应体密钥对本次请求签名的 keyed BLAKE3），并在 `X-Lightning-Signature` 中对本次请求签名、状态码和关键响应头签名，所以响应不能被篡改，也不能挪给另一个请求。

iOS 快捷指令本身没有 BLAKE3 / XChaCha20 动作，这个通道面向脚本和原生客户端；快捷指令请使用方案 A。

---

## 3. 证书与信任

- Bridge 只有一把 TLS 密钥（`tls/bridge_key.der`），在这把密钥上有两张证书，每次握手按客户端是否发送服务器名（SNI）挑选：
  - **按名字连接**（发送 SNI：`https://<电脑名>.local:53318`，也就是向导、主屏幕图标和快捷指令用的地址）：只写 `<label>.local` 和 `localhost` 的证书，由这台桌面自己的**根证书**签发，握手时一并送出根证书。文件 `tls/bridge_local_cert.der`。
  - **按 IP 地址连接**（客户端不发送 SNI：从配对二维码打开的手机网页、脚本）：和 0.1.x 一样的自签名证书，写着本机局域网地址、`localhost` 和 `<label>.local`。文件 `tls/bridge_cert.der`。
  两张证书的密钥相同，所以配对二维码里的 `fp`、原生客户端固定的公钥都不变；升级到 0.2.0 时按 IP 地址访问的证书原样保留，打开过手机网页的浏览器不会再看到证书警告。服务器证书有效期 397 天，随地址或电脑名变化重新签发，不需要重启服务。
- 根证书（`tls/bridge_ca_key.der` / `tls/bridge_ca_cert.der` / `tls/bridge_ca.json`，私钥和 Bridge 密钥一样仅所有者可读）有效期 10 年，带有标记为 critical 的 X.509 Name Constraints，**只允许**：
  - DNS：这台电脑自己的 `<label>.local` 和 `localhost`（环回流量不会离开手机本身）；
  - IP：`0.0.0.0/32` 和 `::/128`，即不允许任何真实地址。IP 约束不能省略：按 RFC 5280，没有 IP 约束就等于不限制 IP。
  所以即使有人偷走了根证书的私钥（或者你装了另一台电脑的描述文件），它也只能冒充这台电脑的 `.local` 名字，不能为路由器管理页、NAS、其他 `.local` 名字、任何 IP 地址或网站担保。
- 电脑改名后 `.local` 名字变了，根证书要按新名字重新签发（同一把密钥），iPhone 需要重新安装描述文件，快捷指令也要重新扫码（删除 `Lightning.json`）。如果之前发出过描述文件，Lightning 会在改名后立即提示，之后每次启动也会提示，直到带新根证书的描述文件被下载（改名前打开的向导里的旧描述文件不算）。根证书的私钥损坏被换掉时也一样。
- 根证书剩下不到 2 年时会用同一把密钥、同样的主题重新签发。因为密钥和主题相同，新签发的服务器证书在旧根证书到期前仍能链到已安装的旧根证书，所以这时不重新安装也能继续用到旧根证书过期；Lightning 同样会提示重新安装。
- 注意：收紧约束不会撤销已安装的旧根证书的信任。一台 iPhone 上若装过某个更早的开发版本的描述文件（那时根证书允许所有私有地址和所有 `*.local`，从未正式发布），那张旧根证书在被删除前仍按它自己的宽松约束受信任；请在「VPN与设备管理」里删除旧的描述文件再安装新的。
- iOS 的信任是按证书记的。以前的自签名证书每次重新签发都会失去信任；现在 iPhone 信任的是根证书，按名字连接时的服务器证书都由它签发，所以重新签发后不用重新安装（按 iOS 的信任规则应当如此，重新签发后的情况还没在真机上试过）。
- **已在真机上验证**：在 iPhone 上用两个完全信任的测试根证书（带 critical 名称约束）测试，Safari 接受约束范围内的服务器证书，拒绝约束范围外的服务器证书（IP 地址和 `.local` 名字两种情况都试过）。也就是说 iOS 会执行用户安装的根证书上的名称约束。Apple 没有在文档中承诺这一点（佐证：Apple 开源的 Security 框架测试 `NameConstraintsTests.m` 中有 `testUserAnchorWithNameConstraintsFail`），以后的 iOS 大版本发布后值得再试一次。
- 服务器证书满足 Apple 对 TLS 服务器证书的要求（[Apple 103769](https://support.apple.com/103769)）：名字都在 SAN 中、扩展密钥用途含 `serverAuth`、ECDSA P-256 + SHA-256、有效期不超过 825 天（实际 397 天；[398 天的限制](https://support.apple.com/102028)不适用于用户安装的根证书签发的证书，这里仍按它来，方便浏览器）。

---

## 4. 离开局域网之后

剪贴板只在同一局域网内同步。iPhone 离开局域网（例如切到蜂窝网络）后，快捷指令连不上电脑，剪贴板也不会经云存储或中继同步。早期设计里的 OpenList WebDAV（SyncClipboard 兼容）剪贴板同步从未接入，已经删除；旧配置里的 `clipboard.sync_via_openlist` 会被忽略。
