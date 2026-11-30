# Lightning v2：代理支持与路线选择

状态：调研与设计。0.2.0 已实现其中的代理部分：`lightning-netenv` 是唯一的 HTTP 客户端工厂（`NetEnv::http_client`），`network.proxy.*`（auto / system / manual / off、例外列表、按目的地的规则、PAC、TUN 检测、按网络缓存的路线测量）、代理密码存系统钥匙串、中继经 HTTP CONNECT 代理、明文凭据不经远端代理、连接测试和 `NetworkStatus`。系统级代理和 TUN 模式本身（作为代理软件）没有做。以下正文是实现前写的，行号指当时的代码。
来源：本仓库（引用路径相对于仓库根目录），以及本机 cargo registry 中锁定版本的源码（引用使用 crate 目录名）。
每条结论都带有标记：
**[源码]** 已在源码中核实，附 文件:行号 引用；
**[公开]** 公开资料或网络来源，未在此处核实；
**[判断]** 作者的判断。

## 简短中文摘要

1. 现状：只有 OpenList 和更新器各自有一个手填的 `proxy_url`。iroh（中继、pkarr）完全不走代理。workspace 的 reqwest 0.12 关闭了 default features，**不读 macOS/Windows 系统代理**，只认环境变量。
2. iroh 1.5 本身支持 HTTP/HTTPS CONNECT 代理（`Builder::proxy_url`），覆盖中继 WebSocket、HTTPS 测速探测和 pkarr。**不支持 SOCKS**，也不读系统代理。QUIC 直连（UDP）从不走代理。
3. 方案：新建 `lightning-netcfg` 模块，统一检测系统代理：macOS 用 SystemConfiguration（含 SOCKS、例外列表、PAC），Windows 用 WinINET 注册表和 WinHTTP（含 PAC/WPAD），Linux 用环境变量和 GNOME/KDE 设置。检测结果生成唯一的 `ProxyPlan`，所有 reqwest 客户端和 iroh Endpoint 都从它构建。
4. TUN/虚拟网卡（Clash Meta/mihomo、sing-box、Surge 增强模式）：通过默认路由网卡名、198.18.0.0/15 地址和 DNS 返回假 IP 来识别。TUN 下一般不需要"再设代理"，但必须保证局域网和打洞正常：局域网段直连，mDNS 不受影响；对公网 UDP 打洞，只做"尝试 + 测量"，不依赖。
5. "智能"指按目的地选择路线：直连 / 系统代理 / 用户指定代理。并行做小探测（happy-eyeballs 风格），按吞吐和成功率打分，按网络指纹（网卡 + 网关 + 出口）缓存，失败立即回退。局域网和桥接服务永远直连。
6. P2P 是否走代理：QUIC 直连无法走 HTTP 代理，只有中继连接可以走。在中国大陆，到境外中继的 TCP/TLS 直连常被限速或干扰，此时让中继连接走用户代理通常更快。由测量决定，不写死。
7. 安全：凭据（OpenList 密码、Basic Auth、token）只允许在 TLS 内经过代理。明文 http 的 OpenList 加上非本机代理时拒绝发送。代理密码存系统钥匙串，不写进 config.toml，日志里打码。
8. 配置：新增 `network.proxy.*`（mode = auto/system/manual/off、按用途覆盖、no_proxy、per-route 策略）。保留旧的 `openlist.proxy_url` 和 `updater.proxy_url` 作为按用途覆盖并兼容迁移。
9. UI：设置页显示"当前路线：系统代理 (127.0.0.1:7890) / TUN 检测到 / 直连"；每次传输显示所用路线和原因（如"经代理中继，直连 UDP 不通"）。
10. 分 6 个工作包实施：P1 统一客户端工厂 → P2 系统代理检测 → P3 iroh 接入代理 → P4 TUN 检测 → P5 智能选路与缓存 → P6 UI 与诊断。P1 到 P3 可以先上，风险低、收益大。
11. 本地锁定版本做不到的事：iroh 走 SOCKS、iroh 读系统代理、按连接指定中继、PAC 解析（reqwest 无 PAC）。这些在文末逐条列出并附引用。

---

## 1. 路线模型

*路线*（route）指字节在本设备与某个目的地之间的传输方式。Lightning 的每个网络操作同一时间只使用一条路线，
所选路线会记录在传输记录上，供 UI 和诊断使用。

| 编号 | 路线 | 承载方式 | 用途 | 能否走代理？ |
|----|-------|---------|----------|------------------|
| R0 | **局域网直连** | 本地子网上的 QUIC/UDP（iroh IP transport），或到桥接服务的 HTTP | 同一网络内已配对的桌面设备，iOS/Android 桥接网页 | 永不（规则） |
| R1 | **P2P 直连（公网）** | 打洞后的 QUIC/UDP | 任意 iroh 对端 | 否：UDP 从不经过 HTTP 代理。在 TUN 下可能被 TUN 隐式承载，见 §4 |
| R2 | **P2P 经中继，直连** | QUIC 数据报封装在 WebSocket 中，经 TLS/TCP 到 iroh 中继 | R1 失败或尚未建立时 | 不适用 |
| R3 | **P2P 经中继，经代理** | 同 R2，但到中继的 TCP 段是经代理的 HTTP CONNECT 隧道 | 到中继的直连 TCP/TLS 段被阻断或很慢时 | 可以，仅限 HTTP(S) CONNECT **[源码]** `iroh-relay-1.5.0/src/client/tls.rs:118-222` |
| R4 | **云端投递直连** | 到 OpenList/WebDAV 的 HTTPS | `open_list_archive` 模式，剪贴板 WebDAV | 不适用 |
| R5 | **云端投递经代理** | 同 R4，经 HTTP/HTTPS/SOCKS5 代理 | R4 很慢或被阻断时 | 可以（reqwest 在启用 `socks` feature 时支持 http/https/socks5，workspace 已启用 **[源码]** `Cargo.toml:51`） |
| R6 | **暂存投递**（暂缓，未实现） | 上传到靠近发送方的暂存节点，后台复制，再从靠近接收方的节点下载 | 异步投递 | 首段和末段各自独立选择 R4/R5 式的路线 |

附属流量遵循同一模型：更新检查和下载（更新器）、pkarr/DNS 地址查询、遥测（默认关闭），以及 OpenList API 调用
（`/api/auth/login`、`/api/fs/get`）。

对所有路线都成立的规则：
- 只要 R0 可用就始终优先使用，并且永不发往代理，即使系统代理另有设置
  （私有地址、链路本地地址和 `.local` 目的地硬编码为不走代理）。**[判断]**
- 路线选择从不改变安全模型：P2P 数据仍然只在控制通道授权和 `DataAccessAuthorizer` 租约之后才流动
  （CLAUDE.md，`crates/lightning-net/src/download.rs:536-575`），中继或代理只能看到 TLS/QUIC 密文。**[源码]**

## 2. 锁定版本的代码目前的行为

### 2.1 Lightning
- `NetworkConfig` 只有 `custom_relay_url` 和 `lan_discovery`（`crates/lightning-core/src/config/mod.rs:65-83`）。**[源码]**
- OpenList：设置了 `OpenListConfig.proxy_url` 时 → `reqwest::Proxy::all`（`crates/lightning-storage/src/webdav.rs:90-96`）。
  未设置时使用 reqwest 的自动代理，在这里意味着只读环境变量（见 2.3）。**[源码]**
- 更新器：`updater.proxy_url` → `UpdaterBuilder::proxy`（`apps/desktop/src-tauri/src/updater.rs:33-37`）。
  插件把它传给 `reqwest::Proxy::all`（`tauri-plugin-updater-2.14.1/src/updater.rs:599-600, 855-856`）。**[源码]**
- 遥测构建的是一个不做任何代理处理的普通客户端（`crates/lightning-core/src/telemetry.rs:54-58`）。**[源码]**
- iroh endpoint 用 `presets::N0` 加上可选的 `RelayMode::Custom(single url)` 构建。它从不调用
  `proxy_url` 或 `proxy_from_env`（`crates/lightning-net/src/node.rs:143-155`）。**[源码]**
  因此中继流量、HTTPS 中继探测和 pkarr 发布始终直连。
- P2P 链接只携带一个中继提示（`crates/lightning-net/src/seed.rs:75`，`crates/lightning-proto/src/share_link.rs:28-30`）。**[源码]**

### 2.2 iroh 1.5.0 / iroh-relay 1.5.0
- `Builder::proxy_url(Url)` 和 `Builder::proxy_from_env()`（`iroh-1.5.0/src/endpoint.rs:698-712`）。**[源码]**
  `proxy_from_env` 依次读取 `HTTP_PROXY`、`http_proxy`、`HTTPS_PROXY`、`https_proxy`。它**不**读取
  `ALL_PROXY` 或 `NO_PROXY`，并且在 CGI 环境中忽略环境变量代理（`endpoint.rs:1879-1915, 2063-2068`）。**[源码]**
- 代理 URL 会传给中继 actor（`iroh-1.5.0/src/socket/transports/relay/actor.rs:304-320, 1401`）、
  net-report 的 HTTPS 探测和强制门户检测（`iroh-1.5.0/src/net_report/reportgen.rs:604-610, 836-843`），
  以及 pkarr（`iroh-1.5.0/src/address_lookup/pkarr.rs:235-263`）。**[源码]**
  未设置代理时，这些客户端会显式调用 `.no_proxy()`，因此环境变量/系统代理都被忽略
  （`reportgen.rs:841-843`）。**[源码]**
- 中继客户端如何经代理拨号（`iroh-relay-1.5.0/src/client/tls.rs:128-222`）**[源码]**：
  - 先建立到代理的 TCP 连接。
  - 如果代理 URL 的 scheme 是 `http`，到代理的流是明文。其他任何 scheme（实际上就是 `https`）
    都会与代理建立 TLS。
  - 然后发送 `CONNECT host:port`，并用 URL 中的 userinfo 构造 `Proxy-Authorization: Basic`。
  - **不支持 SOCKS**：`socks5://` 会被当作 TLS 代理处理，从而失败。
- QUIC 地址发现（QAD）走 UDP，只在存在 IP transport 时启用
  （`iroh-1.5.0/src/socket.rs:1040-1054`）。它从不使用代理。**[源码]**
- `DnsAddressLookup` 直接使用 DNS，不走代理。**[源码，据缺失推断：只有 pkarr 接受 `proxy_url`]**

### 2.3 reqwest
- 锁定了两个版本：0.12.28（workspace）和 0.13.5（iroh、tauri-plugin-updater）。**[源码]** `Cargo.lock`
- Workspace：`reqwest = { version = "0.12", default-features = false, features = ["rustls-tls","stream","json","socks"] }`（`Cargo.toml:51`）。**[源码]**
  - `system-proxy` feature 属于 *default* feature（`reqwest-0.12.28/Cargo.toml:101-105, 133, 180`），因此
    workspace 的客户端**不读取 macOS 或 Windows 的系统代理设置**。
  - 自动代理（`auto_sys_proxy: true`，`reqwest-0.12.28/src/async_impl/client.rs:309, 419`）于是退化为
    只读环境变量：`ALL_PROXY`、`HTTP_PROXY`、`HTTPS_PROXY`、`NO_PROXY`（`hyper-util-0.1.21/src/client/proxy/matcher.rs:228-236`）。**[源码]**
- 如果启用 `system-proxy`，它会额外提供什么（`hyper-util-0.1.21/src/client/proxy/matcher.rs`）**[源码]**：
  - macOS（`:572-655`）：只读 `SCDynamicStore` 中的 HTTP 和 HTTPS 代理。不读 SOCKS、例外列表，也不支持 PAC/WPAD。
  - Windows（`:657-722`）：`HKCU\...\Internet Settings` 下的 `ProxyEnable`/`ProxyServer`/`ProxyOverride`。
    不读 `AutoConfigURL`（PAC），不支持 WPAD。按协议区分的 `ProxyServer` 值（如 `http=h:p;https=h:p`）会被
    原样当作一个字符串传递。**[判断]**：这样的值无法解析为单个代理 URL，因此实际上不受支持。
  - Linux：只读环境变量。
- reqwest 完全**不做 PAC 解析**。**[源码，据 proxy.rs/matcher.rs 中不存在推断]**
- `Proxy::custom(Fn(&Url) -> Option<Url>)` 允许按 URL 决策（`reqwest-0.12.28/src/proxy.rs:255`）。**[源码]**
  这是按主机智能选路的挂钩点，也可用于预先求值并缓存的 PAC 结果。
  它是同步的，因此只能读取预先计算好的表，无法内联执行 PAC 脚本。
- iroh 和更新器中的 reqwest 0.13.5 构建时未启用 `socks`（`iroh-1.5.0/Cargo.toml:320-326`，
  `tauri-plugin-updater-2.14.1/Cargo.toml:106-112`）。**[源码]**
  除非 feature 合并从其他 crate 启用了 `socks`，否则 `updater.proxy_url` 中的 `socks5://` 值会失败。
  用 `cargo tree -e features -i reqwest@0.13.5` 检查。**[判断]**

### 2.4 本地可用的系统代理与网卡相关 crate
- `system-configuration` 0.7.0 / 0.8.0 已存在（`Cargo.lock`），已经通过 hyper-util/netwatch 进入依赖树。
  它提供 `SCDynamicStore::get_proxies()`，返回完整的代理字典。该字典包括
  `SOCKSEnable`、`ExceptionsList`、`ProxyAutoConfigEnable`、`ProxyAutoConfigURLString` 和 `ProxyAutoDiscoveryEnable`。
  hyper-util 只读取 HTTP/HTTPS 相关的键。**[crate 是否存在为源码；字典键名见 Apple 文档，[公开]]**
- `windows-registry` 0.6.1 已存在。**[源码]**
- `netwatch` 0.20.2 提供 `interfaces::State { interfaces, default_route_interface, ... }` 和
  `default_route_interface()`（`netwatch-0.20.2/src/interfaces.rs:245-267, 374-391`），足以用于 TUN 检测。
  `default_route_interface` "is not yet populated on all OSes"（尚未在所有操作系统上填充，`:263-265`）。**[源码]**
- lock 文件中没有 `sysproxy`、`proxy-cfg` 或 PAC crate（`boa`、`pacparser`）。**[源码]**
- **[公开，维护状态未核实]**：
  - `sysproxy`（MIT）被 Clash Verge 用来*设置*系统代理。它主要是写入工具，而不是解析器。
  - `proxy_cfg` 读取操作系统配置，但规模小、更新少。
  - 解析 PAC 最可靠的方式是交给操作系统本身：Windows 的 `WinHttpGetProxyForUrl`/`WinHttpGetIEProxyConfigForCurrentUser`，
    以及 macOS 的 `CFNetworkCopyProxiesForURL` 加 `CFNetworkExecuteProxyAutoConfigurationURL`。
- 建议 **[判断]**：通过现有的 `windows` 和 `core-foundation`/`system-configuration` 依赖直接调用操作系统 API，
  而不是引入一个很薄的第三方 crate。

## 3. 各操作系统的系统代理检测

新建模块 `lightning-core::netcfg`，或在 `lightning-core` 之下新建一个只依赖操作系统 crate 的小 crate
`lightning-netcfg`，生成一个不可变快照：

```rust
pub struct SystemProxySnapshot {
    pub source: ProxySource,           // MacScDynamicStore | WinInet | WinHttp | Env | Gnome | Kde | None
    pub http: Option<ProxyEndpoint>,   // host, port, scheme http|https
    pub https: Option<ProxyEndpoint>,
    pub socks: Option<ProxyEndpoint>,  // socks5h
    pub pac: Option<PacSource>,        // Url(..) | Wpad
    pub bypass: Vec<BypassRule>,       // parsed exceptions; "<local>" expanded
    pub fingerprint: u64,              // hash of the above + network fingerprint (see §5.4)
}
```

**macOS** **[API 名称为公开；做法为判断]**
- 读取 `SCDynamicStoreCopyProxies`：`HTTPEnable`/`HTTPProxy`/`HTTPPort`、`HTTPSEnable`...、`SOCKSEnable`...、
  `ExceptionsList`、`ExcludeSimpleHostnames`、`ProxyAutoConfigEnable` + `ProxyAutoConfigURLString`，以及 `ProxyAutoDiscoveryEnable`。
- 用 `CFNetworkCopyProxiesForURL` 按目的主机解析 PAC，执行脚本需要通过
  `CFNetworkExecuteProxyAutoConfigurationURL` 使用 run loop。在专用线程上运行，超时 2 s，并按主机缓存结果，
  TTL 见 §5.4。
- 通过 `SCDynamicStore` 对 `State:/Network/Global/Proxies` 的通知订阅变化（变化时重新生成快照），
  同时也订阅 netwatch 的网络变化事件。
- Surge、ClashX 和 Clash Verge 在"系统代理"模式下设置的正是这些键，通常是 `127.0.0.1:7890`（HTTP+SOCKS
  混合端口），有时还会在 localhost 上提供一个 PAC URL。**[公开]**

**Windows** **[API 为公开]**
- 先读取 WinINET 的用户级设置：注册表值 `ProxyEnable`、`ProxyServer` 和 `ProxyOverride`，
  以及 `AutoConfigURL` 和 `AutoDetect`，或通过 `WinHttpGetIEProxyConfigForCurrentUser` 读取同样的数据。
- 解析 `ProxyServer` 的两种形式：
  - `host:port`，适用于所有 scheme；
  - `http=h:p;https=h:p;socks=h:p`。这种形式下的 `socks=` 条目在 WinINET 语义中是 SOCKS4；只有探测成功时
    才把它当作 SOCKS5。**[判断]**
- 把 `ProxyOverride` 中的 `<local>` 展开为"不含点的主机名加上所有私有地址段"。**[判断，与 WinINET 语义一致]**
- 对 PAC/WPAD，按主机调用 `WinHttpGetProxyForUrl`，使用 `WINHTTP_AUTOPROXY_CONFIG_URL` 或 `_AUTO_DETECT`
  （异步，上限 2 s），并缓存结果。
- 同时读取机器级的 WinHTTP 代理（`netsh winhttp`）作为后备来源。在桌面系统上很少见。
- 变化通知：对 `Internet Settings` 键调用 `RegNotifyChangeKeyValue`，加上 netwatch 事件。

**Linux**（不是发布目标，但 CI 在上面运行，CLI 也在上面使用）
- 读取环境变量 `ALL_PROXY`、`HTTPS_PROXY`、`HTTP_PROXY` 和 `NO_PROXY`（大小写两种形式）。
- 可选读取 GNOME 的 `org.gnome.system.proxy`（gsettings）和 KDE 的 `kioslaverc`。**[判断：P2 可选项]**
- Linux 上的 PAC 不在范围内；改为记录一条提示日志。

**优先级**，从高到低：
1. Lightning 的显式设置（`network.proxy.mode = manual`）。
2. 按用途覆盖（`openlist.proxy_url`、`updater.proxy_url`）。
3. 操作系统设置。
4. 环境变量。
5. 直连。

在 Linux 上环境变量仍然优先于操作系统设置；在 macOS/Windows 上只有从终端启动时才如此。
CLI 保持环境变量优先的语义。**[判断]**

## 4. TUN / 虚拟网卡代理

### 4.1 TUN 下会发生什么 **[公开；注明处为判断]**
Clash Meta/mihomo、sing-box、Surge 增强模式以及 Shadowrocket 类客户端会建立一个 TUN 接口：
- macOS 上是 `utun*`；
- Windows 上是名为 `Meta`、`Mihomo`、`sing-box` 或 `Clash` 等的 Wintun 适配器；
- Linux 上是 `tun*`/`Meta`。

它们通过该接口安装默认路由（通常是 `0.0.0.0/1` + `128.0.0.0/1`，或策略路由），并劫持 DNS。在
fake-IP 模式下，DNS 应答来自 198.18.0.0/15（常见为 `198.18.0.1/16`），TUN 再把这些地址映射回域名用于规则匹配。
协议栈有以下几种：
- **system**：由操作系统协议栈终结连接。
- **gvisor**：用户态协议栈。
- **mixed**（常见默认值）：TCP 用 gvisor，UDP 用 system。

对 Lightning 的影响：
- **TCP/HTTPS（reqwest、中继 WebSocket）** 透明可用。应用看不到系统代理（TUN 用户通常不开系统代理），
  以"直连"方式连接；TUN 按其规则为连接选路。**[公开]**
- **局域网**：已连接子网的路由（如 `192.168.1.0/24`）比 TUN 的 `/1` 路由更具体，因此局域网流量
  （包括 `224.0.0.251` 上的 mDNS）通常仍走物理网卡。
  - 例外：`strict-route`/`strict_route`，或"包括局域网在内全部路由"之类的选项，可能会把它捕获。
    `route-exclude-address` 和默认的 `bypass LAN` 规则可以解决。**[公开]**
  - Lightning 必须实际测试，而不是假设（§4.3）。
- **到公网的 UDP（QUIC 打洞、QAD）** 会进入 TUN。
  - 如果规则是 DIRECT，TUN 会从物理网卡重新发起 UDP。NAT 映射是否保持 endpoint-independent 取决于
    协议栈：sing-box 文档称非 gvisor 协议栈是 endpoint-independent 的，gvisor 需要 `endpoint_independent_nat`；
    mihomo 提供 `endpoint-independent-nat`（默认 false）。**[公开]**
  - 如果规则是代理，只有当协议支持 UDP（Hysteria2/TUIC/VLESS/Trojan/SS-UDP）时，UDP 才会被送到代理服务器。
    此时对端看到的是代理的出口 IP，打洞可能失败，也可能出人意料地通过全锥形（full-cone）出口成功。
  - 两种情况下，QAD 报告的都是 TUN 或代理视角下的公网地址，可能与直接向对端发送 UDP 时实际使用的地址不同。**[判断]**
  - 当中继的 DNS 名称被 fake-IP 解析、而 UDP 流按 IP 匹配时，fake-IP 还可能破坏类 STUN 的地址发现。
    **[公开，v2ex 报告]**
- **iroh 的 DNS 解析器** 查询系统配置的 DNS 服务器。在 DNS 劫持下它同样拿到假 IP，
  因此中继主机名解析为 198.18.x.x，到中继的 TCP 连接由 TUN 规则选路。**[判断]**

### 4.2 检测（开销都很小，启动时及每次 netwatch 变化时运行）**[判断]**
当以下信号中至少有两个一致时，认为存在 TUN：
1. 默认路由接口是隧道接口。信号：名称匹配 `^(utun|tun|tap|wg|Meta|Mihomo|Clash|sing-?box|Wintun|Surge)`，
   不区分大小写；或在 Windows 上适配器的 `IfType` 为 `IF_TYPE_PROP_VIRTUAL`，或其描述包含 `Wintun`/`TAP`。
   来源：netwatch 的 `default_route_interface`，netwatch 未填充时回退到操作系统的路由查询。
2. 某个接口地址位于 198.18.0.0/15 内（`State.interfaces[*].addrs()`，`netwatch-0.20.2/src/interfaces.rs:222`）。
3. fake-IP 探针：用系统解析器解析一个公共中继主机名，返回 198.18.0.0/15 内的地址。
   或者，同一个知名域名在系统 DNS 和"经 TLS 访问固定 IP 的 DoH"下返回两个不同的地址。
4. 系统 DNS 服务器位于 198.18.0.0/15 内，或就是 TUN 接口地址。

结果为 `TunState { detected, interface, fake_ip, lan_bypassed: Option<bool>, udp_direct_ok: Option<bool> }`，
在诊断信息和 UI 中展示。

### 4.3 在 TUN 下保持局域网和打洞正常 **[判断]**
- **局域网**
  - 实际验证，而不是假设。检测到 TUN 时运行局域网自检：向操作系统查询到默认网关以及到已配对对端最近一次
    局域网地址的路由，检查出口接口是否为物理网卡。
  - 如果不是，显示一条可操作的提示："你的代理 TUN 捕获了本地流量；请开启 'bypass LAN' / 把
    192.168.0.0/16 加入 route-exclude-address"。提示链接到各客户端的配置片段。
  - mDNS（`crates/lightning-net/src/lan.rs`）目前已经会静默回退。当检测到 TUN 且 mDNS 什么也发现不了时，
    显示上述提示，而不是静默降级。
- **把 P2P UDP 绑定到物理接口**：可选，实验性。iroh 允许应用选择绑定地址
  （`Builder::bind_addr`/`bind_addr_with_opts`，`iroh-1.5.0/src/endpoint.rs:368-503`）。**[源码]**
  - 在 macOS 上，没有 `IP_BOUND_IF` 时，仅把 UDP socket 绑定到物理网卡 IP 并不足以绕开 `utun` 默认路由，
    而 iroh 没有暴露该选项。**[判断]**
  - 在 Windows 上，路由决策同样遵循路由表而不是源地址，除非 TUN 使用了带源地址排除的严格路由。**[公开/判断]**
  - 因此绑定并不能可靠地起作用。不要基于它构建。
- **推荐处理方式**
  - 把 TUN 当作普通网络，由测量决定。
  - 提供一个可选的"Lightning 流量直连"助手，向用户展示需要添加的规则
    （mihomo 用 `PROCESS-NAME,Lightning,DIRECT`；sing-box 用 `process_name` 规则；Surge 中设 "Lightning → DIRECT"）。
    永远不要自动修改用户的代理配置。
  - 在 DIRECT 加 endpoint-independent NAT 的情况下，打洞表现与正常网络相同。
- **永远不要把 198.18.0.0/15 当作对端地址。**
  - 通过 iroh 的 `Builder::addr_filter`（`endpoint.rs:626-632`）**[源码]** 将其从对外公布的直连地址中过滤掉。
    注意它作用于*公布出去的*地址。
  - 将其从 `P2pNode::remember_address`（`crates/lightning-net/src/node.rs:243-260`）记住的地址中过滤掉。
  - 将其从桥接服务公布的局域网 URL 和二维码中排除。
- **TUN 下的中继**：到中继的 TCP 段由 TUN 按其规则代理。对境外中继来说这通常正是用户想要的，
  效果与 R3 相同。此时 Lightning *不能*再额外把显式 `proxy_url` 设为本地混合端口，否则会两次经过代理形成回环。
  规则：检测到 TUN 且未设置系统代理时，iroh 不设显式代理。

## 5. 按目的地智能选择

### 5.1 目的地
*目的地类别*为以下之一：
- `openlist:<host>`（API + WebDAV）；
- `relay:<url>`（中继表中的每个中继）；
- `updater:<host>`；
- `pkarr`；
- `peer:<node_id>`，用于 P2P 路线选择。对端的中继设置见 `network-speed.md`。
- `telemetry`（默认关闭）。

### 5.2 候选项
对每个 HTTP 类目的地，候选集合为：
- `direct`；
- `system`（按主机解析：PAC 结果，或静态的 HTTP/HTTPS/SOCKS 条目）；
- `manual`（Lightning 自己的设置，如果有）。

该集合会经过 `bypass` 和硬性不走代理规则过滤：私有地址、链路本地地址、回环地址、CGNAT 100.64/10（仅当
直连可达，on-link 时）、`.local`、桥接服务本身，以及 198.18.0.0/15（永不*显式*代理）。在 TUN 下，`direct`
的含义是"经过 TUN"。

对 iroh 中继，候选项为 `direct` 和 `http(s)-proxy`。在 iroh 1.5 中，只有 SOCKS 的系统代理无法承载中继流量
（§2.2）。大多数本地代理客户端提供 HTTP+SOCKS 混合端口，因此会尝试同一 host:port 的 HTTP 形式。**[判断]**

### 5.3 探测与测量 **[判断]**
探测开销小且错开进行（happy-eyeballs 风格，间隔 250 ms）：
- HTTP 类目的地：
  - 延迟：TLS 握手 + `HEAD`/小的 `GET`（OpenList 的 `/ping` 或 `/api/public/settings`；中继的 `/ping`，
    也就是 iroh 自己的 HTTPS 探测所用的路径（`RELAY_PROBE_RELATIVE_PATH`，`reportgen.rs:825`）；更新清单的 HEAD）。
  - 吞吐：只在即将进行大传输时测量。对一个已知对象发起 1-4 MiB 的 Range GET（对 OpenList，使用 Lightning
    为每个后端上传一次的探测文件），或者直接在延迟最优的候选上跑真实传输的前几秒，同时让一个备选保持预热（§5.5）。
- iroh 中继：要改变 `proxy_url` 必须重建 endpoint（它只是一个 builder 选项，`endpoint.rs:699`）。**[源码]**
  - 在 iroh 之外用 Lightning 自己的客户端探测中继：分别直连和经代理与中继主机建立 TLS，然后
    `GET /ping`。
  - 在绑定之前选定中继路线。只有当决策翻转且没有传输在进行时才重新绑定 endpoint。
  - 重新绑定会保留 node id（同一私钥），已存储的 blobs 不受影响。
- 为每个候选打分：
  `score = success_rate^2 × min(throughput, link_cap) / (1 + p50_latency/200 ms)`。
  分数基于最近 N=8 次观测计算，真实传输的权重是探测的 4 倍。
  最近 60 s 内探测失败过的候选会被排除。

### 5.4 缓存
- 键：`(目的地类别, 网络指纹)`。
  - 网络指纹 = 默认路由接口名、网关 MAC/IP（netwatch `HomeRouter`，
    `interfaces.rs:396-414`）、Wi-Fi SSID（如可获取）、TUN 状态以及系统代理快照指纹的哈希。
- TTL：可用的选择为 6 h，否定条目为 10 min。netwatch 发生重大变化时失效
  （`State::is_major_change`，`interfaces.rs:320`）。
- 存入 SQLite（`lightning-storage`，新表 `route_cache`），这样在家和办公室之间移动的笔记本
  一启动就有正确的选择。
- 对端主机名和任何 IP 都不进入遥测。遥测只能统计 `route_kind` 分桶（见 CLAUDE.md
  遥测规则）。

### 5.5 回退
- 请求在传输层是幂等的（带 Range 的 GET、整对象的 WebDAV PUT、iroh-blobs 已校验的区间）。
  连接失败或停滞（`stall` 秒内无进展，`download.rs` 已在跟踪）时，立即在下一个候选上重试，
  并降低失败候选的优先级。
- 大的 OpenList 上传：分块上传实现后（已实现，见 `network-speed.md` §4），切换路线最多损失一个分块。
- 永远不要从 TLS 回退到明文；对于用户标记为"仅代理"的目的地，永远不要从代理回退到直连。
  这就是 `network.proxy.rules[].mode = "proxy_only"` 的情形，用于直连会泄露用户在意的元数据的场景。

### 5.6 UI
- 设置 → 网络 显示：
  - 检测到的状态（"系统代理：127.0.0.1:7890（macOS 设置）"、"检测到 TUN：utun4，fake-IP"、"直连"）；
  - 模式选择器（自动 / 跟随系统 / 手动 / 关闭）；
  - "测试路线"按钮，运行探测并显示一个小表格（目的地、所选路线、延迟、
    最近吞吐）。
- 每条传输记录以标签（chip）显示路线："局域网"、"直连"、"中继 HK"、"经代理中继"、"云端（代理）"。
  提示框给出原因，例如"直连 UDP 在 3 s 内未连通；经系统代理的中继比直连
  快 4 倍"。
- 中文文案放在 `src/lib/i18n.ts`。每个报告路线的 `AppEvent` 都使用 snake_case 的 `RouteKind` 枚举，
  并按 CLAUDE.md 的要求在 `src/lib/tauri.ts` 中镜像。

## 6. 必须遵循该方案的代码路径

必须只有一个工厂 `netcfg::http_client(purpose: Purpose) -> reqwest::Client`，下面列出的每个客户端都从它构建。
用一个测试 grep 工厂和测试之外零散出现的 `reqwest::Client::new()`/`Client::builder()`。

| 路径 | 现状 | 要求 |
|------|-------|----------|
| OpenList WebDAV + API（`crates/lightning-storage/src/webdav.rs:90-96`） | 自己的 `proxy_url`，否则读环境变量 | factory(`OpenList`)，配一个读取缓存决策的 `Proxy::custom` 闭包 |
| 接收方的 E2EE / 明文直链下载 | 与后端相同的客户端 | factory(`CloudDownload`)，以下载主机为键；可能与上传方的路线不同 |
| 更新器（`apps/desktop/src-tauri/src/updater.rs:33-37`） | 自己的 `proxy_url` | 经 netcfg 解析，然后 `UpdaterBuilder::proxy(url)` 或 `.no_proxy()`（`tauri-plugin-updater-2.14.1/src/updater.rs:337-345`）。除非 reqwest 0.13 获得 `socks`，否则不能用 SOCKS |
| 遥测（`crates/lightning-core/src/telemetry.rs:54`） | 无代理逻辑 | factory(`Telemetry`)；若将来启用，永不在没有 TLS 的情况下经未知/不可信代理发送 |
| iroh 中继 + net_report HTTPS 探测 + pkarr（`crates/lightning-net/src/node.rs:143`） | 始终直连 | 当中继决策为"经代理"且代理支持 HTTP CONNECT 时调用 `builder.proxy_url(url)`；TUN 下不设显式代理 |
| iroh DNS 查询 | 直接 DNS | 不变；写入文档 |
| 局域网桥接服务端/客户端（`crates/lightning-bridge`） | 不适用 | **永不**走代理；桥接侧的 reqwest（目前仅测试使用）使用 `.no_proxy()` |
| 设备在线 ping、control ALPN、blobs ALPN | iroh | 跟随 endpoint；无需单独处理 |

## 7. 安全规则

1. **经代理时凭据只能在 TLS 内传输。**
   - OpenList 密码（`/api/auth/login` JSON）、WebDAV Basic auth（`webdav.rs:239-245`）和 bearer token 只有在
     源站为 `https://` 时才可经过代理，因为此时 CONNECT 提供端到端 TLS。
   - 如果源站是 `http://` 且代理不是回环地址，以明确的错误拒绝。
   - 对 `http://` + 直连，保持现有行为，但显示已有的不安全警告。
2. **代理路线上从不放宽 TLS 校验。** 工厂中没有"接受无效证书"。对 TLS 做中间人的代理（企业流量检查）
   会校验失败，UI 会说明原因（"有代理正在拦截 TLS"）。Lightning 不会自动添加自定义根证书。
3. **代理凭据**
   - 代理密码存入操作系统钥匙串（macOS 钥匙串、Windows 凭据管理器），键为
     `lightning/proxy/<host>`。配置文件中保存 `username` 和 `password_ref`。
   - 在 `config` 转储中隐去凭据，与现有对 `proxy_url` 的处理一致（`crates/lightning-core/src/config/mod.rs:318-319`）。
   - 日志中对 userinfo 打码；iroh 已经这样做了（`iroh-relay-1.5.0/src/client/tls.rs:134`）。
   - 从操作系统读取的凭据（WinINET 不保存凭据；macOS 可能为需认证的代理保存钥匙串条目）
     只用于对应的那个代理。
4. **HTTPS 代理与 HTTP 代理。** 经明文 HTTP 代理做 CONNECT 只会暴露目的 host:port，因为
   TLS 在隧道内运行。这是可以接受的。向非回环的明文 HTTP 代理发送 Basic `Proxy-Authorization`
   会以明文暴露代理密码，因此要警告并推荐使用 `https://` 代理 URL。
5. **局域网桥接**：永不走代理。桥接 token 和配对密钥永远不离开局域网路径。
6. **探测中不带凭据。** 探测是对公共端点的无认证 GET。
7. **代理永不削弱 P2P 安全。** 中继和代理只承载由 node id 认证的 QUIC-TLS 密文，
   控制通道授权 + 租约这一不变量不受影响。
8. **隐私**
   - 路线缓存只保存*已配置服务*（OpenList、中继、更新器）的主机名，从不保存对端 IP、
     ticket 内容或文件名。
   - 遥测只能报告 `RouteKind` 和 `SizeBucket`。

## 8. 配置键（`network.proxy.*`，serde 默认值）

```toml
[network.proxy]
mode = "auto"            # auto | system | manual | off      (default "auto")
manual_url = ""          # http://, https:// or socks5h:// ; used when mode = manual
username = ""            # optional; password in OS keychain (password_ref managed by the app)
relay = "auto"           # auto | direct | proxy   (iroh relay leg; proxy needs an HTTP CONNECT proxy)
p2p_direct = true        # attempt direct UDP (hole punching); false = relay-only (endpoint.clear_ip_transports)
no_proxy = []            # extra bypass rules, same syntax as NO_PROXY; private ranges are always bypassed
probe = true             # allow background probes; false = decide on first real transfer only
cache_ttl_secs = 21600

[[network.proxy.rules]]  # optional per-destination overrides (default empty)
match = "openlist"       # openlist | updater | relay:<url> | host:<suffix>
mode = "proxy"           # direct | proxy | proxy_only | auto
```

- 每个结构体都加 `serde(default)`，与现有配置的做法一致（`crates/lightning-core/src/config/mod.rs:65`）。
- 迁移：
  - 保留 `openlist.proxy_url` 和 `updater.proxy_url`，作为按用途的 `manual` 覆盖读取（优先级
    第 2 级）。
  - 设置页 UI 写入新的键。
  - 旧键永不自动删除，因此降级后仍然可用。
- 当实际生效的代理只有 SOCKS 时，`relay = "proxy"` 在校验阶段被拒绝，并给出清晰的提示。
- `p2p_direct = false` 对应 `Builder::clear_ip_transports()`（`iroh-1.5.0/src/endpoint.rs:506-512`）。**[源码]**
  注意：这也会移除局域网直连路径和 QAD。把它作为专家开关保留，并说明此时局域网传输
  会经过中继。
- 归属：`network.*` 键属于负责 `config/**` 的 lane（按 `lanes.md` 为 lane B）。`tauri.ts`
  镜像和 `generate_handler!` 列表必须同步更新（CLAUDE.md）。

## 9. 测试策略

- **单元测试**，针对纯函数：
  - WinINET `ProxyServer`/`ProxyOverride` 的解析器（包括 `<local>`、`*.corp`、`10.*`）；
  - macOS 字典 → 快照；
  - 环境变量优先级；
  - bypass 匹配器（私有地址段、198.18/15、`.local`）；
  - 打分和回退状态机（确定性时钟）；
  - 配置默认值和带 fixture 的迁移，做法与 `crates/lightning-core/src/config/file.rs` 现有的一致。
- **集成测试，进程内，在全部三个 CI 操作系统上运行**：
  - 一个极小的 CONNECT 代理（tokio），可选 Basic auth，并带"黑洞"或"限速"开关；
  - 经该代理访问 OpenList mock（已存在：`webdav.rs:874`）；
  - 经该代理访问 iroh 中继：iroh 测试工具中的进程内中继需要 `test-utils`
    feature，或者把启用 `server` feature 的 `iroh-relay` 作为 dev-dependency 运行。用测试代理中的计数器
    断言 `home_relay_status` 只通过代理连接。
  - 回退测试：直连路径被黑洞，于是路线切换并记录结果。
  - 凭据规则：`http://` 源站加非回环代理时被拒绝。
- **工厂审计测试**：在 `netcfg` 和 `#[cfg(test)]` 之外 grep `Client::new()` / `Client::builder()`。
- **手工测试矩阵**（发布检查清单）：
  - macOS：ClashX Meta/Clash Verge 系统代理、Surge 增强模式、sing-box TUN fake-IP；
  - Windows：Clash Verge TUN（mixed 协议栈）、v2rayN 系统代理、PAC URL；
  - 每种情况下都测试两台桌面之间的局域网传输、到外部对端的 P2P 以及 OpenList 上传。
  - 记录显示的路线标签。
- **实网测试**：在常见的家庭宽带和移动网络上，经代理 / TUN 与直连各测一次到境外对端的传输；工具见 `tools/bench`，说明见 `network-speed.md`。

## 10. 分阶段计划（工作包）

| 包 | 内容 | 规模 | 依赖 |
|-----|---------|------|---------|
| P1 | `netcfg::http_client(purpose)` 工厂；所有 reqwest 客户端都经由它构建；局域网/桥接的不走代理规则；明文传凭据的防护；事件中加入 `RouteKind` | S（2-3 天） | — |
| P2 | 系统代理快照：macOS SCDynamicStore（HTTP/HTTPS/SOCKS/例外列表）、Windows WinINET（两种 ProxyServer 形式、`<local>`）、环境变量；变化通知；设置页展示 | M（4-5 天） | P1 |
| P3 | iroh endpoint 的 `proxy_url` 接入 + `network.proxy.relay`；变化时重新绑定；`p2p_direct` 开关；从地址中过滤 198.18/15 | S-M（3 天） | P1, P2 |
| P4 | TUN 检测 + 局域网自检 + 用户提示；fake-IP 探针 | S（2-3 天） | P2 |
| P5 | 智能选择：探测、打分、SQLite 缓存、回退、按目的地规则 | M（5-7 天） | P1-P4 |
| P6 | 通过操作系统 API 实现 PAC/WPAD（Windows WinHTTP、macOS CFNetwork），代理凭据存钥匙串，诊断导出，i18n | M（4-6 天） | P2, P5 |

P1-P3 满足常见 Clash/Surge "系统代理"设置下"跟随系统代理"的需求。
P4-P5 实现"智能"和 TUN 部分。

## 11. 锁定版本能做和不能做的事（汇总，附引用）

能做：
- iroh 中继连接、中继 HTTPS 探测、强制门户检测和 pkarr 经 **HTTP 或 HTTPS CONNECT**
  代理（支持 Basic auth）：`iroh-1.5.0/src/endpoint.rs:698-712`、`iroh-relay-1.5.0/src/client/tls.rs:118-222`、
  `iroh-1.5.0/src/net_report/reportgen.rs:604-610, 836-843`、`iroh-1.5.0/src/address_lookup/pkarr.rs:235-263`。
- 仅中继运行（无 UDP/直连）：`Builder::clear_ip_transports`，`iroh-1.5.0/src/endpoint.rs:506-512`。
  此时跳过 QAD：`iroh-1.5.0/src/socket.rs:1040-1054`。
- 包含多个中继且每个中继有各自认证 token 的自定义中继表：`iroh-relay-1.5.0/src/relay_map.rs:30-160, 232-270`。
  中继表可在运行时修改：`iroh-1.5.0/src/endpoint.rs:993-1017`。
- 过滤公布的地址：`iroh-1.5.0/src/endpoint.rs:626-640`。
- reqwest 的 http/https/socks5 代理（workspace 启用了 `socks`）：`Cargo.toml:51`。按 URL 的代理闭包：
  `reqwest-0.12.28/src/proxy.rs:255`。
- 用于 TUN 检测的接口/默认路由检查：`netwatch-0.20.2/src/interfaces.rs:183-267, 374-391`。

（目前）不能做：
- iroh 经 **SOCKS**：只支持 http/https 代理 scheme，`iroh-relay-1.5.0/src/client/tls.rs:144-160`。
- iroh 读取**系统**代理（只读环境变量，且只读 HTTP(S)_PROXY）：`iroh-1.5.0/src/endpoint.rs:1879-1915`。
- 不重建 endpoint 就更改 iroh 的代理（仅为 builder 选项）：`endpoint.rs:699`。
- QUIC 直连路径经任何代理（UDP 从不走代理）。这是设计使然。
- workspace 的 reqwest 读取 macOS/Windows 系统代理：因为 `default-features = false`，`system-proxy` 未启用
  （`Cargo.toml:51`；`reqwest-0.12.28/Cargo.toml:101-105, 180`）。
- 即使启用 `system-proxy`，reqwest/hyper-util 在 macOS 上也不读取 SOCKS、例外列表、PAC 或 WPAD，在 Windows 上
  不读取 PAC/WPAD：`hyper-util-0.1.21/src/client/proxy/matcher.rs:572-722`。
- 依赖树中任何地方的 PAC 解析（`Cargo.lock` 中没有 PAC 引擎）。
- 更新器（未启用 `socks` 的 reqwest 0.13）使用 SOCKS 代理：`tauri-plugin-updater-2.14.1/Cargo.toml:106-112`，
  除非 feature 合并加入了它。

公开资料条目使用的来源：
- [iroh 文档：rate limiting](https://docs.iroh.computer/relays/rate-limiting)
- [iroh 文档：add a relay](https://docs.iroh.computer/add-a-relay)
- [mihomo TUN 教程](https://core-tutorial.argsment.com/mihomo/tun)
- [sing-box TUN inbound](https://sing-box.sagernet.org/configuration/inbound/tun/)
- [V2EX 关于 fake-IP 与打洞的讨论](https://global.v2ex.com/t/1089318)
