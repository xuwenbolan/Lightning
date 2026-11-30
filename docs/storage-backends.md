# Lightning v2：通用云存储后端（WebDAV / OpenList / S3）

状态：0.2.0 已实现 W6、W1、W2、W3 和分片并行上传、并行下载（WebDAV、OpenList）；W4（S3）放到下一个版本，W5 的界面只做了设置页的存储表单。§1.3、§3、§5 按实现写，其余各节仍是设计，与实现不同处在文中注明。
来源：本仓库（引用路径相对于仓库根目录）。每条结论都带有标记：
**[源码]** 已在本仓库源码中核实，附 文件:行号；
**[公开]** 公开资料，尚未在本地核实，实现前要再确认；
**[判断]** 作者的判断。

## 摘要

1. 现在的云投递叫 "OpenList"，但传输层其实就是标准 WebDAV（PROPFIND、MKCOL、PUT、GET、DELETE），而且已经抽象成 `StorageBackend` trait。真正依赖 OpenList 的只有一处：`plain_direct` 直链要调 OpenList 的 API 拿服务端签名。
2. 方案：把后端拆成两种能力。**存储**（存取对象，所有后端都有）和**发链接**（生成不需要登录的限时下载 URL，只有部分后端有）。通用 WebDAV 只有存储；OpenList 等于 WebDAV 加上 OpenList 签名；S3 兼容存储两样都原生支持。
3. 修复一个现有问题：`OpenListE2ee` ticket 只带 `remote_path`，接收方要用**自己的账号**去下载，所以加密分享只能在共用同一账号的人之间使用，违背了"每人填自己的后端"。新的 ticket 改成携带限时下载 URL，收件人不需要任何存储账号。
4. 只有存储能力的后端（纯 WebDAV）仍然可以用于**自己的设备之间**，ticket 里写明对象路径和后端指纹，由接收方用本机配置的同一个后端去取。不支持对外分享，界面上直接不提供这个选项。
5. 凭据从 `config.toml` 明文移到系统钥匙串，和 `proxy-and-routes.md` 里代理密码的做法一致。旧的 `[openlist]` 配置在加载时自动迁移。
6. 命名统一改成"云存储"：`ShareMode::OpenListArchive` → `CloudArchive`，`ChannelKind::OpenList` → `Cloud`，以此类推。v2 还没发布过正式版（现有标签都是 Go 版），ticket 和配置格式可以直接改，不做兼容。
7. 删除没接进 service 的 SyncClipboard WebDAV 剪贴板同步，因为它和"剪贴板只在局域网内同步"的规则冲突。
8. 分 6 个工作包实施（W1–W6，§11）。流式加密和分片上传放在 trait 拆分之后做，这样只需要针对新接口实现一次（已实现，见 §1.3）。

---

## 1. 现状与问题

### 1.1 0.1.0 的情况（改动前）

以下行号指 0.1.0（`c6f4485` 之前的第一波代码），保留下来说明为什么要改。

- 配置是单个 `OpenListConfig`：`endpoint_url`、`username`、`password`、`base_dir`、`public_base_url`、`proxy_url`（`crates/lightning-storage/src/webdav.rs:16-31`）。**[源码]**
- 密码明文存在 `config.toml` 里（`crates/lightning-core/src/config.rs:161`，保存时直接 `toml::to_string_pretty`，`config.rs:218-225`），只有诊断导出时才打码（`config.rs:229-238`）。**[源码]**
- `StorageBackend` trait 只有通用对象操作：`test_connection`、`ensure_dir`、`upload_bytes`、`upload_file`、`download_bytes`、`download_to_file`（支持 Range 续传）、`delete`（`crates/lightning-storage/src/backend.rs:39-60`）。实现全部是标准 WebDAV 方法（`webdav.rs:443-637`）。**[源码]**
- OpenList 专有逻辑只有 `direct_link`：用账号登录 `/api/auth/login`，`/api/me` 取 `base_path`，`/api/fs/get` 取服务端算好的 `sign`，拼成 `/d/<全局路径>?sign=`（`webdav.rs:167-229`）。`/d/` 签名的 HMAC 密钥是 OpenList 管理员 token，所以签名必须由服务端签发。**[源码]**
- 两种 ticket（`crates/lightning-proto/src/share.rs:129-143`）：**[源码]**
  - `OpenListE2ee { remote_path, key_b64, file_name, is_zip, total_bytes }`
  - `OpenListDirect { download_url, file_name, total_bytes }`
- 接收 `OpenListE2ee` 时，用**接收方自己的** `cfg.openlist` 构造后端去下载 `remote_path`（`crates/lightning-core/src/service.rs:1018-1031`）。**[源码]**
- 撤销和 TTL 清理用的也是**当前的** `cfg.openlist`，而不是创建分享时用的后端（`service.rs:1090-1093`、`service.rs:1106-1113`）。**[源码]**
- 剪贴板方面，`push_sync_clipboard`/`pull_sync_clipboard`（`webdav.rs:401-438`）和 `clipboard.sync_via_openlist`（`config.rs:131`）只出现在配置和测试里，service 里没有调用。**[源码]**

### 1.2 问题（P1–P5 中 P2–P5 已在 0.2.0 解决，P1 只解决了 WebDAV 部分）

| # | 问题 | 后果 |
|---|---|---|
| P1 | 后端绑死 OpenList | 用户只有 Nextcloud、群晖、坚果云或 S3 时，没法使用云投递 |
| P2 | E2EE ticket 依赖接收方持有同一账号 | 每人用自己的后端时，加密分享发不出去；想让朋友收文件，就只能共用一个账号，这是要避免的 |
| P3 | 撤销和清理用的是当前配置 | 用户改了后端配置后，旧分享的删除请求会发到错误的服务器，旧对象永远不会被清理 |
| P4 | 凭据明文落盘 | `config.toml` 一旦被备份或同步工具带走，密码就泄露了 |
| P5 | "OpenList" 这个名字散布在 proto、core、命令、前端各处（i18n 中 38 处） | 加新后端时，命名会产生误导 |

### 1.3 0.2.0 已实现

- 后端（`crates/lightning-storage`）：`WebDavBackend`（`webdav.rs`，只有存储能力）和 `OpenListBackend`（`openlist.rs`，`WebDavBackend` + `OpenListLinkIssuer`，签名仍只由服务端 `/api/fs/get` 签发）。两者都由 `with_net(cfg, timeouts, &NetEnv)` 构造，HTTP 客户端一律来自 `NetEnv::http_client`（带凭据用 `Purpose::OpenList`，无账号的链接下载用 `Purpose::CloudDownload`），每次发出凭据前 `check_credentials` 拒绝经远端代理明文发送（`StorageError::CleartextThroughProxy` → `proxy_cleartext_refused`）。`OpenListConfig` 这个名字没改，它就是两种后端共用的连接参数。
- core 只通过 `service/storage.rs` 的 `build_backend(kind, settings, &NetEnv)` 构造后端，其余代码只看 trait。
- 配置：`[storage]` + `[[storage.backends]]`（`crates/lightning-core/src/config/storage.rs`），密码在 `lightning-secrets` 的 `lightning/storage/<id>`，不进 `config.toml`、不发给前端。0.1.0 的 `[openlist]` 段在启动时迁移一次（`migrate_legacy_storage`）。后端的 `proxy_url`（没有时用旧的 `openlist.proxy_url`）是代理模块里"存储"这一用途的按用途覆盖（`config/proxy.rs` 的 `proxy_settings`）。
- ticket：新分享一律是 `LightningTicket::Cloud`（§5），由 core 的 `cloud_ticket` 从存档结果转换；0.1.0 的 `open_list_e2ee` / `open_list_direct` 照常读。
- `ShareRecord.storage_id`：撤销和清理只在上传时用的后端上执行（P3）。
- 序列化名保持 0.1.0 的写法（`open_list_archive`、`open_list`、`openlist_*` 错误码等），只改了 Rust 名和文案，见 §8。
- 分片：E2EE 密文超过 64 MiB 时存成文件夹 `<share_id>.lenc/`，里面是 `00000`、`00001`……（每片至少 64 MiB，最多 16 片），最多 4 片同时上传，单片失败单独重试。接收时按顺序拼接，但最多提前 3 片（`PARTS_AHEAD`）同时下载到同一目录下的临时文件（`parts.rs` 的 `with_read_ahead`），取消时这些临时文件随 future 一起删除。经链接接收时每片一个服务端签名地址（`CloudSource::Link.parts`）；同一账号接收时用 `list` 列出文件夹。
- 剪贴板的 WebDAV 同步已删除（W6，§9）。

## 2. 目标与非目标

目标：

- 支持三类后端：通用 WebDAV、OpenList、S3 兼容存储（AWS S3、Cloudflare R2、MinIO、Backblaze B2 等）。
- 对外分享不需要收件人有任何存储账号。
- 客户端里不出现共享密钥。每个用户用自己的后端和自己的凭据。
- 撤销和 TTL 清理一定作用在创建分享时用的那个后端上。

非目标：

- 浏览器端 E2EE 解密页。浏览器收件人目前只能收 `plain`，以后再单独设计。
- 由 Lightning 官方托管的公共存储。
- 多人共用一个账号。如果以后要给朋友用自己的 OpenList，就给每人一个受限账号。
- 通过云存储同步剪贴板（见 §9）。

## 3. 核心模型：存储能力 + 发链接能力

| 后端 | 存取对象 | 发限时免登录链接 | 原生分块上传 | 服务端自动过期 |
|---|---|---|---|---|
| 通用 WebDAV | ✅ | ❌ 标准里没有 | ❌ | ❌ |
| OpenList | ✅（WebDAV） | ✅ 服务端签名 `/d/…?sign=` | ❌ | ❌（由服务端 `link_expiration` 控制签名有效期） |
| S3 兼容 | ✅ | ✅ presigned GET | ✅ multipart | ✅ 生命周期规则 |

实现的接口（`crates/lightning-storage/src/backend.rs`，`pub use` 到 crate 根）：

```rust
#[async_trait]
pub trait StorageBackend: Send + Sync {
    fn kind(&self) -> StorageKind;                 // Webdav | Openlist
    fn origin_id(&self) -> String;                 // blake3(endpoint\nbase_dir\nusername) 截断，即 §5 的 backend_fp
    fn uses_cleartext_http(&self) -> bool;
    fn via_proxy(&self) -> bool { false }          // 请求是否经代理（传输记录的 via_proxy）
    fn serves(&self, url: &Url) -> bool;           // 链接地址是否在本账号的服务器上（决定能否允许本机地址）
    async fn test_connection(&self) -> Result<(), StorageError>;
    async fn ensure_dir(&self, remote_dir: &str) -> Result<(), StorageError>;
    async fn stat(&self, remote_path: &str) -> Result<Option<RemoteObject>, StorageError>;
    async fn list(&self, remote_dir: &str) -> Result<Vec<RemoteEntry>, StorageError>;   // PROPFIND Depth 1
    async fn put(&self, remote_path: &str, body: ByteStream, len: u64, progress: Option<ProgressFn>)
        -> Result<(), StorageError>;
    async fn get_range(&self, remote_path: &str, from: u64) -> Result<RangedGet, StorageError>;
    async fn delete(&self, remote_path: &str) -> Result<(), StorageError>;
    /// 有发链接能力时返回 Some。调用方据此决定能不能对外分享。
    fn link_issuer(&self) -> Option<&dyn LinkIssuer> { None }
    // 带默认实现：put_bytes、get_bytes、upload_file（上传后用 stat 核对大小）
}

#[async_trait]
pub trait LinkIssuer: Send + Sync {
    /// 账号能不能签发链接（设置页"测试连接"报告这一项）。
    async fn check(&self) -> Result<(), StorageError>;
    /// 为已上传的对象签发一个免登录、可带 Range 的 GET 链接。
    async fn issue_get_link(&self, remote_path: &str, ttl: Option<Duration>) -> Result<IssuedLink, StorageError>;
    /// 后端能签发的最长有效期；None 表示没有上限（OpenList 由服务端的 link_expiration 决定）。
    fn max_ttl(&self) -> Option<Duration>;
}

pub struct IssuedLink {
    pub url: String,
    pub expires_at: Option<DateTime<Utc>>,
}
```

没有发链接能力的后端被要求生成 plain 链接时返回 `StorageError::LinksUnsupported`（core 映射为 `invalid_input`）。

打包、加密、解密、解压都和后端无关，在 `archive.rs` 的自由函数里：`archive_paths(&dyn StorageBackend, …)`（`archive_paths_with` 带 `UploadTuning`）、`download_e2ee_archive(&dyn StorageBackend, remote_path, &E2eeDownload)`；无账号的链接下载在 `fetch.rs`：`fetch_e2ee_archive`（单个地址）和 `fetch_e2ee_archive_parts`（分片地址），二者都接收 `FetchAccess { policy, net: NetEnv, .. }`。

后端的构造：

```rust
// lightning-storage
WebDavBackend::with_net(&OpenListConfig, OpenListTimeouts, &NetEnv) -> Result<WebDavBackend, StorageError>
OpenListBackend::with_net(&OpenListConfig, OpenListTimeouts, &NetEnv) -> Result<OpenListBackend, StorageError>
// lightning-core service/storage.rs（core 只经它构造）
fn build_backend(kind: StorageKind, settings: &OpenListConfig, net: &NetEnv)
    -> Result<Arc<dyn StorageBackend>, StorageError>;
```

`NetEnv` 就是 `proxy-and-routes.md` P1 里的统一客户端工厂（`lightning-netenv`），各后端不再自己读 `proxy_url`。

## 4. 各后端

### 4.1 通用 WebDAV

- 就是现有实现去掉 OpenList API 部分：Basic Auth，`PROPFIND` 测试连接，`MKCOL` 逐级建目录，`PUT`/`GET`（Range）/`DELETE`。**[源码]**
- `link_issuer()` 返回 `None`。
- 适用场景：自己的设备之间做异步投递，比如 Mac 发出、第二天在公司 Windows 上收。
- 以后可以按服务器类型加发链接能力，比如 Nextcloud 的 OCS 分享 API 支持带过期时间和密码的公开链接 **[公开]**。本设计不包括这部分，列在 §12。

### 4.2 OpenList

- 等于 §4.1 加上 `OpenListLinkIssuer`，也就是现有的 `direct_link` 逻辑原样搬过去。
- **不变量：签名必须由服务端签发**。客户端绝不持有管理员 token，也不在本地计算 `/d/` 签名。
- 签名有效期由服务端的 `link_expiration` 控制，客户端无法给单个链接指定 TTL。`max_ttl()` 返回 `None`，`issue_get_link` 返回的 `expires_at` 也是 `None`。所以 OpenList 分享的 TTL 只能靠到期删除对象来实现，和现状一样。**[判断]**
- 服务器管理员需要知道：开启 `sign_all`，并给每个用户一个限定 `base_path` 的非管理员账号。

### 4.3 S3 兼容存储

- presigned GET URL：用用户自己的 Access Key 在本地做 SigV4 签名。URL 里只有签名，没有密钥本身，所以可以交给收件人。presigned URL 支持 Range 请求，续传照常可用。**[公开]**
- SigV4 presigned URL 的有效期最长是 7 天 **[公开]**，所以 `max_ttl() = 7 天`。分享 TTL 超过 7 天或者不设 TTL 时，链接 7 天后就会失效。界面要明确提示这一点，S3 分享的默认 TTL 建议设为 7 天。**[判断]**
- 配置项：`endpoint`（R2、MinIO 等必填，AWS 可选）、`region`、`bucket`、`prefix`（默认 `lightning-drop/`）、`path_style`（MinIO 一般需要开启）、`access_key_id`；`secret_access_key` 存钥匙串。
- 大文件用原生 multipart upload 分块并行上传，这样就不需要给 S3 另做 WebDAV 那种"分片对象"方案（WebDAV 的做法见 §1.3）。S3 上最终只有一个对象，对应一个链接。
- 服务端过期：建议在文档里引导用户给 `prefix` 配一条生命周期规则，比如 N 天后自动删除。这样即使桌面端长期离线、本地 TTL 清理没有执行，对象也会被删掉。这是 S3 相对 WebDAV 的明显优势。**[判断]**
- 最小权限：引导用户创建只能访问该 bucket/prefix 的 key（`PutObject`、`GetObject`、`DeleteObject`、`ListBucket`，加上 multipart 相关权限）。bucket 必须是私有的；客户端无法可靠检测 bucket 是否公开，所以只在文档里说明。
- 库的选择（待核实，本地 registry 里还没有这些 crate）：
  - 推荐 `rusty-s3`：只负责签名，HTTP 请求由我们自己的 reqwest 客户端发出，能直接接入统一客户端工厂和代理选路。**[公开]**
  - 备选 `object_store`（带 `aws` feature）：功能完整，但自带 HTTP 栈，要确认它的 reqwest 版本，以及能否注入代理配置。**[公开]**
  - 不建议用 `aws-sdk-s3`：依赖太重，而且对 R2/MinIO 等兼容实现的支持不如前两者直接。**[判断]**

## 5. Ticket 格式

0.2.0 的实现与下面的设计有三处不同：

- `CloudSource::Link` 多了可选的 `remote_path`：签名地址过期后，与发送方同一账号的设备还能用默认后端取回（与 0.1.0 的 ticket 行为一致）。`parts` 可以有多个（分片，§1.3）。
- 0.1.0 已经发布，旧 ticket 必须照常读，不能"解码报错"。
- 新的云链接写成 `lightning://v3/` + base32（格式字节 `2` + ticket 的 JSON），不再是 v2 的 base64 JSON（`crates/lightning-proto/src/share_link.rs` 的 `FORMAT_CLOUD`）。0.1.0 只认格式 `1`，对别的格式字节报"链接由更新版本的 Lightning 生成"（`unsupported_ticket`），而 v2 JSON 里不认识的 `kind` 会被它说成"链接已损坏"。夹具：`crates/lightning-proto/tests/fixtures/cloud/v3_e2ee_link.txt`。开发版写出的 v2 JSON 云 ticket 仍然能读。所有分片地址放进一个链接后超过 `MAX_LINK_CHARS`（16 KiB）时，ticket 退回 `OwnBackend`（只有同一账号能收）。

设计时的写法：旧的 `OpenListE2ee`/`OpenListDirect` 合并成一个变体：

```rust
pub enum LightningTicket {
    P2p { /* 不变 */ },
    Cloud {
        share_id: Uuid,
        file_name: String,
        is_zip: bool,
        total_bytes: u64,
        source: CloudSource,
        /// E2EE 时为 Some（base64 密钥），plain 时为 None。密钥只在 ticket 里，不上传服务器。
        key_b64: Option<String>,
    },
}

pub enum CloudSource {
    /// 免登录限时链接，任何人凭 ticket 都能下载。
    /// `parts` 目前恒为 1 个；WebDAV 分片上传实现后才会有多个。
    Link { parts: Vec<String>, expires_at: Option<DateTime<Utc>> },
    /// 只给自己的设备用：接收方在本机已配置的后端里找指纹相同的那个，用自己的凭据下载。
    OwnBackend { backend_fp: String, remote_path: String },
}
```

发送方的选择规则：

| 后端有发链接能力？ | 收件人 | `source` | 加密 |
|---|---|---|---|
| 有 | 任何人（访客、朋友、自己） | `Link` | 用户选 E2EE 或 plain |
| 没有 | 只有自己的设备 | `OwnBackend` | 默认 E2EE |
| 没有 | 访客或朋友 | —— 不提供，界面上置灰并说明原因 | —— |

- 收件人是浏览器时，只有 `Link` + plain 能用。这种情况下分享文案里直接给 URL，和现在的 `OpenListDirect` 一样（`service.rs:874`）。**[源码]**
- `backend_fp`：对规范化后的 `kind + endpoint + bucket/base_dir + 用户名` 取 BLAKE3 并截断。接收方对自己配置的每个后端算同样的指纹，再做匹配。指纹不可逆，但熵很低，知道候选端点的人可以猜出来。由于 `OwnBackend` ticket 只在自己的设备之间流转，可以接受。**[判断]**
- ~~以前的旧 ticket 解码会报 JSON 错误，不做兼容。~~ 0.1.0 已发布，旧 ticket 照常读（见本节开头）。
- ticket 里有 E2EE 密钥或 bearer 链接，所以整个 ticket 都按机密处理：不写日志，不进遥测，诊断导出时打码。这一点和现在相同。

## 6. 分享策略与生命周期

- `ShareControlScope::OpenListNative` 改名为 `CloudNative`，语义不变：云投递无法强制限制下载次数，只能强制 TTL（靠删除对象和链接过期），撤销靠删除对象。
- 链接实际有效期 = `min(策略 TTL, 后端 max_ttl)`。两者不一致时，`ShareRecord` 记录实际值，界面显示实际过期时间。
- `ShareRecord` 增加 `storage_id`（见 §7），撤销和 TTL 清理按 `storage_id` 找到**创建时用的那个后端**，修复 P3。如果对应后端已被用户删除，就把分享标记为"无法清理"，并在活动页提示用户手动处理。
- S3 presigned URL 签发后无法单独撤销，只能删除对象。OpenList 签名同理。这一点和现状一致，在撤销界面写明"已删除云端文件"。**[判断]**

## 7. 配置与凭据

新的配置结构：

```toml
[storage]
default = "8c1f…"          # 默认后端的 id；为空表示未配置云投递

[[storage.backends]]
id = "8c1f…"               # 随机 UUID，创建后不变，ShareRecord.storage_id 指向它
kind = "openlist"          # webdav | openlist | s3
label = "我的 OpenList"     # 仅本地显示
endpoint_url = "https://pan.example.com/dav"
username = "lightning"
base_dir = "lightning-drop"
site_url = ""              # openlist 专用，可选，默认是 endpoint 去掉 /dav
# 密码不写在这里，存在系统钥匙串：lightning/storage/<id>

[[storage.backends]]
id = "e02a…"
kind = "s3"
label = "R2"
endpoint_url = "https://<account>.r2.cloudflarestorage.com"
region = "auto"
bucket = "lightning"
prefix = "lightning-drop/"
path_style = false
access_key_id = "…"
# secret_access_key 存在钥匙串：lightning/storage/<id>
```

- 数据模型支持多个后端。第一版界面只编辑默认后端，发送页不让用户选后端，以免增加复杂度。**[判断]**
- 钥匙串：macOS 用钥匙串，Windows 用凭据管理器，键名统一为 `lightning/storage/<id>`，和代理密码 `lightning/proxy/<host>` 的规则一致（`proxy-and-routes.md` §7）。Linux 没有 Secret Service 时，退回到权限为 600 的独立文件，并在设置页提示。**[判断]**
- 迁移：加载配置时如果发现旧的 `[openlist]` 段且 `endpoint_url` 不为空，就生成一个 `kind = "openlist"` 的后端，把密码写进钥匙串，把旧的 `openlist.proxy_url` 交给代理模块的按用途覆盖，然后删掉旧段并保存。迁移只做一次，写成单元测试。
- 迁移前的备份（0.2.0）：第一次把 `[openlist]` 移出 `config.toml` 之前，原文件按字节原样复制为数据目录里的 `config.toml.0.1.bak`（权限与 `config.toml` 相同，只有本人可读；Windows 上继承数据目录的 DACL）。这个文件含有 0.1.0 的明文密码。已经存在同名文件时绝不覆盖，所以它始终是 0.1.0 写的那一份；写不出备份时本次不迁移，照用旧段，下次启动再试。诊断包不包含它。
  - 恢复（例如退回 0.1.0）：先完全退出 Lightning，把 `config.toml.0.1.bak` 复制（或改名）为 `config.toml`，再启动 0.1.0。0.2.0 之后在设置里做的改动不在备份里；密码仍留在钥匙串（`lightning/storage/<id>`）中，不需要时可以在钥匙串 / 凭据管理器里删除。如果用 0.2.0 打开恢复出来的文件，会再迁移一次，但不会覆盖已有的备份，也不会为同一个账号再建一个后端。
  - 数据目录（未用 `--data-dir` 时）：macOS `~/Library/Application Support/dev.lightning.Lightning/`，Windows `%APPDATA%\lightning\Lightning\data`，Linux `~/.local/share/lightning/`。
- `sanitized_for_diagnostics` 改为遍历 `storage.backends`：`endpoint_url`、`bucket`、`username`、`access_key_id` 全部打码，只保留 `kind`。
- 需要同步修改 `proxy-and-routes.md` 里关于 `openlist.proxy_url` 的描述（§8 配置那一节）。
- 实现（0.2.0）：S3 的部分没有做；后端的 `proxy_url` 留在 `[[storage.backends]]` 里，作为代理模块里存储用途的按用途覆盖，没有交给代理模块的配置；迁移前保留一份原文件（见下）；Linux 上的退回文件在数据目录里（`secrets.json`，权限 600）。

## 8. 命名与前端改动

| 现在 | 改为 |
|---|---|
| `ShareMode::OpenListArchive`（`open_list_archive`） | `ShareMode::CloudArchive`（序列化名仍是 `open_list_archive`，0.1.0 已发布） |
| `ChannelKind::OpenList` | `ChannelKind::Cloud` |
| `ShareControlScope::OpenListNative` | `ShareControlScope::CloudNative` |
| `LightningService::create_openlist_archive` | `create_cloud_archive` |
| `test_openlist` 命令 | `test_storage(backend)`，同时更新 `generate_handler!` |
| `AppConfig.openlist` | `AppConfig.storage` |
| `OpenListConfig` / `OpenListWebDavBackend` | `StorageBackendConfig` / `WebDavBackend`、`OpenListLinkIssuer`、`S3Backend` |

- `apps/desktop/src/lib/tauri.ts` 里的手写类型要一起改（`OpenListConfig`、`AppConfig.openlist`、`sync_via_openlist`、`suggest_openlist`、`testOpenList`）。
- 设置页的"OpenList"分类改名为"云存储"，第一项是后端类型选择，下面的表单随类型切换。"测试连接"除了测试读写，还要报告"能否生成对外分享链接"。
- 发送页把"OpenList"选项改名为"云投递"。后端没有发链接能力时，加一句说明"当前存储只能发给自己的设备"。
- `i18n.ts` 中英文案同步修改。
- CLI 的 `archive` 子命令说明和 `about` 文案去掉 "OpenList"（`crates/lightning-cli/src/main.rs:12`、`main.rs:43-50`）。
- 遥测里的 `TransferEvent` 已经包含 `ShareMode` 和 `ChannelKind`（`crates/lightning-proto/src/telemetry.rs:48-49`），改名不影响白名单性质。如果要加后端类型，只能加 `StorageKind` 枚举，绝不加端点、bucket 等字段。**[源码]**

## 9. 剪贴板

删除 `push_sync_clipboard`、`pull_sync_clipboard`、`SyncClipboardProfileJson` 和 `clipboard.sync_via_openlist`。理由：

- 剪贴板只在同一局域网内直连时同步，云存储同步违背这条规则。
- 这些代码没有接进 service，删除不影响任何现有功能（§1.1）。

## 10. 安全不变量

1. 客户端里没有任何共享密钥。所有凭据都属于用户自己，存在本机钥匙串中。
2. OpenList 的 `/d/` 签名只由服务端签发，客户端绝不持有管理员 token。
3. S3 presigned URL 由用户自己的 key 在本地签名；URL 里只有签名，没有密钥。
4. E2EE 密钥只放在 ticket 中，不上传到任何服务器，也不写进 `ShareRecord` 以外的地方。
5. ticket 和链接都视为 bearer 凭据：不写日志，不进遥测，诊断导出时打码。
6. 明文 `http://` 后端加上非本机代理时，拒绝发送凭据（沿用 `proxy-and-routes.md` §7）。
7. 撤销和清理只作用于 `storage_id` 指向的后端，不会把删除请求发到别的服务器。

## 11. 实施拆分

| 包 | 内容 | 规模 | 依赖 |
|---|---|---|---|
| W1 | trait 拆分：`StorageBackend` + `LinkIssuer`；`archive.rs` 自由函数；`WebDavBackend` 和 `OpenListLinkIssuer` 从现有代码拆出；行为不变，现有测试全部通过 | M | —— |
| W2 | ticket 改为 `Cloud` + `CloudSource`；`ShareRecord.storage_id`（含 db 迁移）；撤销和清理按 `storage_id` 查找；全部改名（§8 的 Rust 部分） | M | W1 |
| W3 | `[storage]` 配置、钥匙串、旧 `[openlist]` 迁移、诊断打码；`test_storage` 命令 | M | W2；钥匙串封装和代理密码（`proxy-and-routes.md` §7）共用 |
| W4 | `S3Backend` + presigned GET + multipart 上传 | M | W1、W3 |
| W5 | 前端：`tauri.ts`、设置页、发送页、活动页、i18n | M | W2、W3 |
| W6 | 删除剪贴板 WebDAV 同步代码（§9） | S | 无，可以最先做 |

测试要求：

- W1/W2：沿用现有的 axum WebDAV + OpenList API mock（`webdav.rs:672` 起）。新增测试：用户 A 用自己的后端发 E2EE 分享，用户 B **没有配置任何后端**也能收到。这条测试直接对应 P2。
- W2：测试改配置后撤销旧分享，删除请求发到原来的后端（P3）。
- W4：SigV4 签名用 AWS 文档里的官方测试向量做单元测试 **[公开]**；集成测试用 axum mock 校验 presigned URL 的 query 参数、过期时间和 Range 请求。CI 不依赖真实的 S3 或 MinIO。
- W3：迁移测试覆盖"有旧段""空旧段""没有旧段"三种情况。

和速度相关的两项：流式 zip → 加密 → 上传（去掉临时副本）和 WebDAV 分片并行上传，都放在 W1 之后，针对新接口实现（见 §1.3 和 [network-speed.md](network-speed.md)）。S3 用 multipart 达到分片并行上传的目标。

## 12. 待决问题

1. **放在哪个版本做？** 本版的重点是桌面联系人和请求，以及代理。W6 很小，可以随时做；W1–W5 是放进本版还是下一个大版本，需要决定。
2. **S3 库选型**：`rusty-s3` 还是 `object_store`（§4.3）。实现前在 bg 编译机上分别做一个小原型，比较依赖体积和代理注入的难易程度。
3. **Nextcloud 等 WebDAV 服务的分享链接**：要不要按服务器类型加 `LinkIssuer`（Nextcloud OCS、群晖等），还是保持"纯 WebDAV 只给自己的设备用"。
4. **S3 不设 TTL 的分享**：默认 7 天，还是允许用户选更短的值并在到期前提醒。
5. **多后端界面**：第一版只编辑默认后端，以后是否要在发送页选择后端。
6. **Linux 钥匙串退回方案**：600 权限文件是否可以接受，还是要求必须有 Secret Service。

## 13. 决定（2026-11-29，维护者确认）

1. 本版实施 W6、W1、W2、W3、W5；W4（S3）放到下一个版本。原因：v2 还没发布正式版，ticket 和配置格式只有在 0.1.0 之前才能不做兼容地修改。
2. S3 库选 `rusty-s3`（W4 时使用）。
3. 暂不为 Nextcloud、群晖等 WebDAV 服务实现分享链接；纯 WebDAV 后端只用于自己的设备之间。
4. S3 不设 TTL 的分享默认 7 天，允许选更短的值，不做到期提醒。
5. 数据模型支持多个后端，第一版界面只编辑默认后端。
6. Linux 没有 Secret Service 时，退回到权限为 600 的文件，并在设置页提示。

补充（实施安排）：
- 第一波合并后，`OpenListE2ee` 已带服务端签名的 `fetch_url`，`ShareRecord.openlist` 已记录 `origin` 和清理状态，`config.toml` 已改为 0600 权限。§1 的现状描述要按合并后的代码更新，W2 在此基础上推广为 `Cloud` ticket 和 `storage_id`。
- OpenList / WebDAV 的分片并行上传（见 §1.3）在 W1 之后、针对新接口实现。
- 钥匙串封装与代理密码共用同一个通用模块（由代理线实现）。
- 改名（OpenList → 云存储）在前端各线开工之前完成。
