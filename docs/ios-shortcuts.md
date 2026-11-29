# iOS 快捷指令（Shortcuts）互通配置指南

Lightning 桌面端内置了支持 **HTTPS (自签名 TLS + 指纹固定)** 与 **零信任签名 + E2EE 负载加密** 的局域网 Bridge（默认拒绝在非 TLS 局域网 HTTP 中传输明文 Bearer Token，绝不默认局域网可信）。

---

## 1. 一次性配对

1. 打开桌面端 Lightning → 进入 **「设备与互通（Devices）」** → 点击 **「生成 iOS 配对令牌」**。
2. 你会获得：
   - **Device ID**：设备 UUID
   - **LAN URL**：默认 `https://<电脑名>.local:53318`（若路由器不支持 mDNS 可改用局域网 IP）
   - **TLS 证书指纹（BLAKE3）**：持久化自签名证书指纹
   - **Bearer Token**：仅允许在 **HTTPS (TLS)** 下使用
   - **Device Key（32 字节 Hex）**：用于非 TLS 场景下的 **零信任时间戳签名 + 防重放 Nonce + `XChaCha20-Poly1305` 负载加密**

---

## 2. 安全模式选择

### 方案 A（推荐）：HTTPS TLS + 证书信任
将桌面端生成的自签名证书（位于数据目录 `tls/bridge_cert.der`）导入 iPhone（`设置 → 通用 → VPN 与设备管理` 安装描述文件，并在 `关于本机 → 证书信任设置` 启用完全信任）后，所有 iOS 快捷指令请求全程受 TLS 加密保护，可安全使用 `Authorization: Bearer <Token>`：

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

### 方案 B：零信任签名请求（不信任自签名证书时）
即使在非 TLS HTTP 模式下，Bridge 默认会以 `426 Upgrade Required` 拒绝明文 Bearer Token。客户端需使用配对生成的 `Device Key` 计算请求签名（±60s 时间窗口 + 120s Nonce 防重放）：
- `X-Lightning-Device`: `<device_id>`
- `X-Lightning-Timestamp`: `<unix_seconds>`
- `X-Lightning-Nonce`: `<随机唯一串>`
- `X-Lightning-Signature`: `BLAKE3-KeyedHash(device_key, "{METHOD}\n{PATH}\n{TS}\n{NONCE}\n{BLAKE3(BODY)}")`
- 可选端到端加密载荷：`Content-Type: application/vnd.lightning.e2ee`，请求体使用 `XChaCha20-Poly1305`（`LENC` 分块流格式）加密。

---

## 3. 离开局域网后的外网同步（OpenList WebDAV）

当 iPhone 切到蜂窝网络离开局域网时，可在桌面端开启 **OpenList WebDAV SyncClipboard 兼容模式**（通过 HTTPS 读写 `SyncClipboard.json` + `/file/`），实现公网无缝衔接。
