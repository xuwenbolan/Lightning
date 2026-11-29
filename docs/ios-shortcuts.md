# iOS 快捷指令（Shortcuts）互通配置指南

Lightning 桌面端内置了局域网 Bridge，支持 **HTTPS（桌面端自签名证书）** 与 **签名 + 加密通道** 两种模式（默认拒绝在非 TLS 局域网 HTTP 中传输明文 Bearer Token，绝不默认局域网可信）。局域网服务只在至少配对了一台手机（或正在显示配对二维码）时才会监听端口，并且只接受从本机局域网地址进来的连接。

手机网页（Android / iPhone 浏览器）用一次性二维码配对，见 [phone-pairing.md](phone-pairing.md)。本文只讲快捷指令。

---

## 1. 生成快捷指令凭据

快捷指令没法像网页那样用一次性配对码换取凭据，所以桌面端为它单独提供一个明确的操作：

1. 在桌面端「设备」里添加手机时选择 iOS 快捷指令（对应 `LightningService::create_shortcut_credentials`；CLI：`lightning pair-ios "<名字>"`）。
2. 这一步会立刻创建设备，并且只显示一次：
   - **Device ID**：设备 UUID
   - **LAN URL**：每个局域网地址一条（`https://<IP>:53318`），最后一条是 `https://<电脑名>.local:53318`
   - **TLS 公钥指纹（SHA-256）**：证书公钥的 SHA-256，冒号分隔的十六进制。证书会随电脑的局域网地址重新签发，但密钥不变，所以这个指纹一直不变
   - **Bearer Token**：仅允许在 **HTTPS (TLS)** 下使用
   - **Device Key（32 字节 Hex）**：用于签名通道（时间戳签名 + 防重放 Nonce + `XChaCha20-Poly1305` 负载加密）

凭据丢了或泄露了，在设备列表里删除这台设备再重新生成即可。

---

## 2. 安全模式选择

### 方案 A（推荐）：HTTPS TLS + 证书信任
将桌面端的自签名证书（数据目录下 `tls/bridge_cert.der`）导入 iPhone（`设置 → 通用 → VPN 与设备管理` 安装描述文件，并在 `关于本机 → 证书信任设置` 启用完全信任）。安装前请核对描述文件里的公钥 SHA-256 与桌面端显示的指纹一致：证书文件是通过不受保护的途径传到手机上的，核对指纹是唯一能确认它没被替换的办法。之后所有请求全程受 TLS 保护，可安全使用 `Authorization: Bearer <Token>`。

注意：电脑换了网络（新的 IP 地址）或改了名字时，证书会用同一把密钥重新签发，以便证书里的名字跟上新地址。iOS 是否继续信任重新签发的证书取决于系统的校验方式，这一点没有在真机上验证过；如果快捷指令开始报证书错误，请重新导入一次 `bridge_cert.der`。最近用过的地址会保留在证书里，所以在几个常用网络之间来回切换不会每次都重新签发。

1. **发送剪贴板 → 电脑（推荐绑定「轻点背面 / Action Button」）**：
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
   - Body：`表单（Form）`，字段 `file` = `快捷指令输入`

### 方案 B：签名 + 加密通道（不信任自签名证书时）
非 TLS HTTP 模式下，Bridge 会以 `426 Upgrade Required` 拒绝明文 Bearer Token，网页也无法使用。客户端需用配对得到的 `Device Key` 走签名通道（协议 v2，参考实现是 `crates/lightning-bridge/src/signed.rs` 里的 `Signer`）：

- 从 Device Key 派生四把互不相同的密钥：`blake3::derive_key("lightning-bridge v2 request mac" | "… request body" | "… response mac" | "… response body", device_key)`。
- 先 `GET /api/v1/health` 取 `epoch`。它每次启动都会变，所以重启前录下的请求在重启后无法重放；签名不对时 401 响应会在 `X-Lightning-Epoch` 里给出当前值。
- 请求头：`X-Lightning-Device`、`X-Lightning-Timestamp`（Unix 秒，与电脑相差不超过 60 秒）、`X-Lightning-Nonce`（不重复）、有请求体时还有 `X-Lightning-Body-Hash`，以及 `X-Lightning-Signature` = 请求 MAC 密钥对下列各行（以 `\n` 连接）的 keyed BLAKE3：`lightning-bridge-request-v2`、epoch、方法、路径、查询串（不含 `?`）、时间戳、nonce、`Content-Type`、`X-Lightning-Inner-Type`、请求体哈希。
- 请求体一律加密：`Content-Type: application/vnd.lightning.e2ee`，真实类型放在 `X-Lightning-Inner-Type`，内容用请求体密钥按 `LENC` 分块流格式（XChaCha20-Poly1305）加密；`X-Lightning-Body-Hash` 是加密后字节的 BLAKE3。上传文件时，全部内容核对无误后文件才会出现在下载目录。
- 响应同样加密（密钥 = 响应体密钥对本次请求签名的 keyed BLAKE3），并在 `X-Lightning-Signature` 中对本次请求签名、状态码和关键响应头签名，所以响应不能被篡改，也不能挪给另一个请求。

iOS 快捷指令本身没有 BLAKE3 / XChaCha20 动作，这个通道面向脚本和原生客户端；快捷指令请使用方案 A。

---

## 3. 离开局域网后的外网同步（OpenList WebDAV）

当 iPhone 切到蜂窝网络离开局域网时，可在桌面端开启 **OpenList WebDAV SyncClipboard 兼容模式**（通过 HTTPS 读写 `SyncClipboard.json` + `/file/`），实现公网无缝衔接。
