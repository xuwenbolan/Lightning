# 手机配对与原生客户端接入（局域网 Bridge）

本文描述手机（浏览器网页、将来的 Android 原生 App、脚本）如何与桌面端配对，以及配对之后如何在地址变化时重新找到同一台桌面。快捷指令的接法见 [ios-shortcuts.md](ios-shortcuts.md)。

## 1. 一次性配对码

桌面端「添加手机」时显示的二维码里只有一个**一次性配对码**，没有长期凭据：

- 配对码 10 分钟内有效，只能用一次；在手机领取之前，桌面端不会创建设备，也不会生成 token。没人扫的二维码过期后什么都不留下。
- 同一时间只有一个「新手机」配对码有效，再点一次「添加手机」会让上一个失效。
- 手机领取成功后，桌面端发出 `AppEvent::PhonePairing`（`outcome.state = "paired"`，带设备和领取请求的来源 IP），界面据此显示「已配对」。过期、取消、被替换也各有一个事件。
- 对已配对的手机「重新显示二维码」时，配对码绑定到这台手机：领取后同一台设备换上新的 token 和密钥，id、待取文件和设置都保留。旧凭据在新码被领取的那一刻失效。手机在设备列表中被删除后，绑定它的配对码不再有效。

### 二维码内容

```
https://<IP>:<端口>/#pair=<配对码>&id=<桌面 id>&fp=<公钥指纹>[&relink=1]
```

| 参数 | 含义 |
|---|---|
| `pair` | 一次性配对码（256 位随机数，base64url）。桌面端只保存它的哈希。 |
| `id` | 桌面 id：由配置里的 `device_id` 派生的 16 位十六进制串，稳定不变，但不暴露 `device_id` 本身。 |
| `fp` | 仅 HTTPS：桌面证书公钥（SubjectPublicKeyInfo）SHA-256 的 base64url（无填充，43 字符）。证书重新签发时密钥不变，所以它一直不变。 |
| `relink` | 这是给某台已配对手机的重新连接码。 |

`#` 之后的部分只留在浏览器里，不会发给服务器；网页在使用配对码之前就会把它从地址栏（也就是历史记录）里清掉。第一条链接是 `https://<电脑名>.local:<端口>`，桌面端默认显示它：网页的配对按来源保存，iPhone 主屏幕图标（设置向导的描述文件）和快捷指令用的都是这个来源，装了根证书后也没有证书警告。之后每个局域网地址各有一条链接，只用于手机解析不了 `.local` 名字的网络（能否解析取决于手机系统和网络）；按 IP 地址连接时服务器给的是自签名证书，每次都会有证书警告。

## 2. 接口

除 `GET /api/v1/health` 和下面的 `POST /api/v1/pair` 以外，所有接口都需要认证（见 [ios-shortcuts.md](ios-shortcuts.md) 和 `crates/lightning-bridge/src/auth.rs`）。

### `POST /api/v1/pair`（无需认证）

只在桌面端正在显示配对码时存在，否则与任何未知路径一样返回 404。

请求（JSON，最多 4 KiB，必须同源或不带 `Origin`）：

```json
{ "code": "<配对码>", "device_name": "可选，手机自称的名字", "platform": "android | ios，可选" }
```

桌面端给手机起的名字和选的平台优先；只有桌面端留空时才采用手机自报的值。

成功（200，`Cache-Control: no-store`，只返回这一次）：

```json
{
  "device_id": "uuid",
  "device_name": "Realme Neo8",
  "token": "<Bearer token，仅 HTTPS>",
  "device_key": "<64 位十六进制，签名通道的设备密钥>",
  "desktop_id": "<与二维码里的 id 相同>",
  "desktop_name": "书房电脑",
  "relinked": false
}
```

失败：`{"error": "<code>"}`

| 状态 | `error` | 含义 |
|---|---|---|
| 403 | `pairing_invalid` | 配对码不存在、过期、已用过、被取消，或它要重新连接的手机已被删除。故意不区分。 |
| 429 | `too_many_attempts` | 一分钟内错误太多：同一地址 5 次，或所有地址合计 20 次。带 `Retry-After`。 |
| 426 | `tls_required` | Bridge 运行在明文 HTTP 且未允许明文 Bearer：响应里的 token 会被同网络的人看到，所以拒绝。 |
| 400 / 413 / 408 | `bad_request` / `too_large` / `timeout` | 请求本身有问题。格式错误也计入错误次数。 |
| 500 | `internal` | 配对码已经消耗，但设备没能保存。请在桌面端重新显示二维码。 |

响应丢失（比如网络在中途断开）时配对码同样已经用掉，只能重新显示二维码。

### `GET /api/v1/session`（需认证）

```json
{ "desktop_name": "...", "desktop_id": "...", "device_id": "...", "device_name": "...", "sync_clipboard": true, "local_host": "<label>.local" }
```

原生客户端可以用它确认自己连上的是配对时那台桌面（`desktop_id` 一致）。`local_host` 是桌面当前的 `.local` 名字。

### `POST /api/v1/session/relink`（需认证，仅 HTTPS 或明确允许明文 Bearer 时）

已配对的网页从 IP 地址的来源换到 `.local` 来源用：桌面端为**发起请求的这台设备自己**发一个一次性重新连接码（和桌面端「重新显示二维码」同一套：只存哈希、10 分钟、只能用一次，并替换这台手机之前的码），不读请求体，每台设备每分钟最多 5 次（超过回答 429 `too_many_attempts`）。响应：

```json
{ "url": "https://<label>.local:<端口>/#pair=<码>&id=<桌面 id>&fp=<公钥指纹>&relink=1" }
```

网页随即打开这个链接，`.local` 来源上的页面照常用 `POST /api/v1/pair` 领取：同一台设备在一次 `update_device` 中换 token 和密钥，id、待取队列和设置都保留。链接里只有一次性码，没有长期 token。领取后 IP 地址来源上的旧 token 失效，那个页面显示「未配对」。下载链接（`?t=`）不能调用它。

### mDNS

服务类型 `_lightning._tcp.local.`，实例名和主机名是由桌面名得出的 `<label>`（`<label>.local`），TXT 记录：

| 键 | 值 |
|---|---|
| `proto` | `lightning-bridge/1` |
| `id` | 桌面 id，与二维码中相同 |
| `fp` | 仅 HTTPS：公钥指纹，与二维码中相同 |

不包含用户写的设备名和版本号。`id` 和 `fp` 对同一网络里的所有人可见；它们只够认出「还是那台桌面」，连上端口也能得到同样的信息。

桌面在运行中改名时，局域网服务立即改用新的 `<label>` 广播（撤下旧名字），同时按新名字重新签发证书，此后 `<旧 label>.local` 不再有应答。

## 3. 证书与指纹

- 桌面端只有一把 TLS 密钥（数据目录 `tls/bridge_key.der`，仅所有者可读），一直沿用。按 IP 地址连接（不发送 SNI）时服务器给的是用这把密钥自签名的证书；按 `<label>.local` 连接（发送 SNI）时给的是同一把密钥、由桌面端自己的根证书签发、只写 `<label>.local` 和 `localhost` 的证书（见 [ios-shortcuts.md](ios-shortcuts.md) 第 3 节；iPhone 可以通过设置向导安装并信任根证书）。自签名证书的 SAN 是 `localhost`、`127.0.0.1`、`::1`、`<label>.local` 和本机局域网地址（加上最近用过的地址，最多 16 个），有效期 397 天，到期前 30 天、有连接从证书里没有的本机地址进来、或者桌面改名时自动重新签发，不需要重启服务。
- 桌面端有两个指纹，都是冒号分隔的十六进制 SHA-256：
  - 公钥指纹（`tls_fingerprint`）：证书公钥的 SHA-256，桌面版 Chrome 的证书查看器里叫「公钥」指纹。它不随重新签发变化，是这台桌面的身份，也就是二维码 `fp` 的另一种写法。
  - 证书指纹（配对时的 `tls_certificate_sha256`）：当前证书本身的 SHA-256，Android 和 iOS 的证书查看器显示的就是它。证书每次重新签发它都会变，所以以配对窗口里显示的为准。
  这两个值只能让人工对照，浏览器不会替你核对。
- 浏览器**无法**固定证书：没有安装根证书时，第一次打开一定会警告「连接不是私密连接」，用户点继续之后就信任了当时看到的证书（首次使用即信任）。如果此刻有人在同一 Wi-Fi 里做中间人攻击，他可以转发配对请求并拿走响应里的 token。只有读取二维码里 `fp` 并在连接前核对的客户端（原生 App）能堵上这个缺口。
- 密钥文件损坏或丢失时会生成新密钥，`BridgeStatus.running.tls_certificate_replaced = true`，指纹随之改变；已经固定旧指纹的客户端需要重新配对。

## 4. 原生客户端（Android App）怎么做

1. 扫码，解析出地址、`pair`、`id`、`fp`。
2. 用固定 `fp` 的 TLS 校验连接：只比较服务器证书 SubjectPublicKeyInfo 的 SHA-256 是否等于 `fp`，不看名字和签发者（两张证书都用这把密钥，名字会随地址变化）。在共享的 Rust 核心里可以用 rustls 的自定义 `ServerCertVerifier` 实现（参考 `crates/lightning-bridge/src/tests.rs` 里的 `PinnedKey`）；OkHttp 的 `CertificatePinner` 接受 `sha256/<base64>`，把 `fp` 从 base64url 转成标准 base64 并补 `=` 即可。
3. `POST /api/v1/pair`，把 `device_id`、`token`、`device_key`、`desktop_id`、`fp` 和最后可用的地址一起存进 Android Keystore 保护的存储（例如 EncryptedSharedPreferences），不要写进普通文件或日志。
4. 地址变了：持 MulticastLock 浏览 `_lightning._tcp`，找 TXT `id` 等于保存的 `desktop_id` 的记录，连接时照样校验 `fp`，再用 `GET /api/v1/session` 确认 `desktop_id`。这样换网络、换 DHCP 地址都不需要重新配对。只有桌面端的密钥被替换时才需要重新扫码。
5. Bearer token 只能走 HTTPS。桌面端关闭 HTTPS（且没有允许明文 Bearer）时，桌面端不会显示配对二维码（`bridge_tls_required`），`/api/v1/pair` 也回答 426；这时只能用快捷指令凭据的方式创建设备，并走签名通道（`device_key`，协议见 `crates/lightning-bridge/src/signed.rs`）。

## 5. 网页（浏览器）

网页把 token 存在 `localStorage` 里，而 `localStorage` 按「协议 + 地址 + 端口」隔离：桌面端换了地址，旧书签打开的就是另一个来源，没有 token。处理办法是在桌面端对这台手机「重新显示二维码」，扫一次就回到同一台设备。

地址没变、只是网页关掉了或书签找不到了：桌面端可以显示一个不含任何秘密的网页地址二维码（`LightningService::phone_page_links`，`.local` 在前），扫开就是原来的来源，手机里的 token 还在。

按 IP 地址打开并已配对的网页，如果桌面有 `.local` 名字（`GET /api/v1/session` 的 `local_host`）且当前是 HTTPS，会显示「改用 <label>.local 打开」：点一下经 `POST /api/v1/session/relink` 取一次性重新连接码并跳到 `.local` 来源完成重新连接（同一台设备）。此时不再提示把 IP 地址的页面添加到主屏幕。

用户只输入了 `192.168.x.x:53318`（没有 `https://`）时，浏览器发来的是明文 HTTP。HTTPS 端口会识别出来，对页面请求回答 307 跳到同一地址的 `https://`（浏览器保留 `#` 片段，所以手动输入的配对链接也能用；查询串不带过去），其他请求回答 426 `tls_required`。

网页的行为（`crates/lightning-bridge/src/web/`，无构建步骤，直接由 bridge 内嵌提供）：

- 文案中英两套，跟随浏览器语言，可在「这台手机」里手动切换（存在 `localStorage`）。
- 连接状态只由 `GET /api/v1/session` 决定：连上、连不上（5 秒到 30 秒退避重试，回到前台或网络恢复时立即重试；连续失败 3 次后提示在桌面端「重新显示二维码」）、配对失效（连续两次 401，保留 token 直到重新配对或用户选择「忘记这台电脑」）、未加密（426）。每个请求都有超时。
- 发文件走下面的可续传上传：一次一个文件的队列，逐个文件和总体进度、取消、重试；连接中断后自动从断点继续，桌面端回来后自动接着发。发送期间离开页面会先询问，并申请屏幕常亮（被拒绝时只提示保持页面打开）。
- 剪贴板：「粘贴并发送」一步读取手机剪贴板并发送（被拒绝时退回到输入框）；「复制」一步取回电脑剪贴板并写入手机（Safari 要求在点击内写入，所以用 `ClipboardItem` 承接尚未返回的内容），从不覆盖输入框里没发出的文字。
- 图标、`apple-touch-icon` 和 `manifest.webmanifest` 用的是应用自己的图标（`web/icons/`，由 `apps/desktop/src-tauri/icons/icon.png` 生成）。自签名证书的来源上浏览器多半不会安装成 PWA，也不会注册 Service Worker，所以不依赖离线能力；「添加到主屏幕」的提示只是快捷方式。
- 本地调试：`cargo run -p lightning-core --example phone_page -- <空目录>` 启动一个只监听回环地址的临时桌面端，从标准输入接受 `pair` / `queue <路径>` / `clip <文字>` / `revoke`。

## 6. 可续传上传（`/api/v1/uploads`，需 Bearer）

手机浏览器比电脑更容易断线（锁屏后被系统冻结、Wi-Fi 切换），一个请求传整个文件时断了就得从头再来。这组接口把文件分成若干段发送，断线后从桌面端已经收到的位置继续：

| 请求 | 说明 |
|---|---|
| `POST /api/v1/uploads` `{"name","size"}` | 声明一个文件，返回 201 和状态。每台手机最多 8 个未完成的上传（总共 32 个），超出回答 503 `busy`。 |
| `PUT /api/v1/uploads/{id}`，头 `Upload-Offset: n`，正文是从第 n 字节开始的数据 | 返回状态。`n` 大于已收到的字节数回答 409 `offset_mismatch`；小于时从 `n` 重写（客户端不确定最后一段是否到达时可以重发）。超出声明大小回答 413。新的 `PUT` 会接管仍在进行的旧 `PUT`（旧连接其实已经断了，只是桌面端还没发现），旧请求以 409 `superseded` 结束。出错的回答都带 `Upload-Offset` 头，告诉客户端从哪里继续。 |
| `GET /api/v1/uploads/{id}` | 状态。最后一段的回答丢了也能查到文件已经保存。 |
| `DELETE /api/v1/uploads/{id}` | 取消，桌面端不留任何东西。 |

状态：`{"id","offset","size","complete","saved_name"?}`。数据先写进保存目录里的临时文件，全部到齐并落盘后才得到最终文件名（不会覆盖已有文件，重名时为 `name (2).ext`）。30 分钟没有动静的上传连同临时文件一起丢弃。签名通道不支持这组接口（回答 400 `bearer_only`），脚本请继续用 `POST /api/v1/files`。
