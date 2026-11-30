# 网络与传输速度

本文说明 0.2.0 里和传输速度、中继有关的功能、设置项和测量工具，以代码为准。代理和路线选择见 [proxy-and-routes.md](proxy-and-routes.md)，云存储投递见 [storage-backends.md](storage-backends.md)。

## 1. 路线标签

传输记录上的路线标签有三种（`lightning_proto::ChannelKind`，判断在 `crates/lightning-net/src/route.rs`）：

- **局域网**：直连，且对端在本机某块网卡所在的子网里。开着 TUN 模式的代理或 VPN 时，对端地址看起来仍是内网地址，所以判断同时看本机一端的地址。
- **直连**：经互联网的直连（打洞成功）。
- **中转**：数据经中继服务器转发。连接总是先经中继建立，打洞成功后换成直连，打不通就一直走中继。

剪贴板只在"局域网"路线上同步，其余路线一个字节都不发。

## 2. 中继

`config.toml` 的 `[network]` 段：

| 设置 | 默认 | 作用 |
|---|---|---|
| `relays` | 空 | 自定义中继列表，最多 16 个，每项 `url`（`https://relay.example.com`）和可选的令牌；节点探测每个中继，取延迟最低的作为主中继 |
| `default_relays` | `true` | 是否在 `relays` 之外保留 n0 的公共中继；`relays` 为空时公共中继总是使用 |
| `custom_relay_url` | 无 | 0.1.0 的设置，保持原意：只用这一个中继，不用其他任何中继；设置后 `relays` 被忽略 |

- 令牌作为 Bearer 令牌发给对应的中继，用于只接纳自己用户的中继。令牌存在系统钥匙串（`lightning/relay/<主机>:<端口>`），不写入 `config.toml`，也不发给前端；手写在配置文件里的令牌会在下次启动时移入钥匙串。
- 不合法的条目（不是 http(s) 地址、超过 16 个）会被忽略，并在启动时给出提示。
- 中继连接可以经 HTTP CONNECT 代理，见 [proxy-and-routes.md](proxy-and-routes.md)。
- 自建中继计划在以后的版本中。

### 链接里的中继提示

新分享的链接是 `lightning://v3/…` 紧凑链接（`crates/lightning-proto/src/share_link.rs`）：只有节点 ID 和一个可选的"发送方使用的中继"提示，不含 IP。提示只是提示，接收方还会通过局域网发现、中继和地址查询找到发送方。

- n0 的公共中继用地域标签表示（0.1.0 也能读）；`crates/lightning-proto/src/relays.rs` 里登记的中继用一个字节的编号表示；其他中继写完整地址。
- 不认识的编号（来自更新版本的链接）会丢掉提示，链接仍然可用。

## 3. 传输调优

这些设置在 `[network]` 段，不是隐私开关。

| 设置 | 默认 | 生效时间 | 说明 |
|---|---|---|---|
| `quic_windows` | `long_range` | 下次启动 | `long_range`：每条流 16 MiB、整个连接 64 MiB 的接收窗口，适合延迟到约 250 ms 的路径；`standard`：QUIC 库自己的默认值（约 1.25 MB / 10 MB） |
| `congestion_control` | `cubic` | 下次启动 | `cubic` 或 `bbr3`；BBRv3 对随机丢包不敏感，但默认不开，等实测数据支持再说 |
| `parallel_streams` | `4` | 下次下载 | 大文件（32 MiB 及以上）同时用几条流拉取，范围 1 到 16；1 表示每个文件只用一条流 |

QUIC 的流量控制由接收方执行，所以窗口设置主要影响本机作为接收方时的下载速度。并行下载把大文件切成不小于 8 MiB 的若干段，按数据块边界切，各段分别请求、分别校验；小文件仍共用一条流。

## 4. 云存储的并行传输

经 WebDAV / OpenList 投递大文件时（`crates/lightning-storage/src/parts.rs`）：

- 加密后的存档超过 64 MiB 时存成文件夹 `<分享 ID>.lenc/` 里的若干片（每片至少 64 MiB，最多 16 片），最多 4 片同时上传，单片失败单独重试；
- 接收时按顺序拼接，同时最多提前 3 片并行下载。

细节见 [storage-backends.md](storage-backends.md) §1.3。

## 5. 测量工具

`tools/bench/` 是一组只读的测量脚本，不部署任何服务，也不碰已安装的 Lightning 的数据目录，用法见 [tools/bench/README.md](../tools/bench/README.md)。可以测节点之间的 RTT、丢包、AS 路径、TCP / UDP 吞吐，以及 Lightning 本身在不同路线（直连、指定中继、经代理）下的传输速度，结果写成 CSV 并汇总。测试自己的中继或调 `quic_windows`、`congestion_control`、`parallel_streams` 时可以用它做对比。

结果里有公网地址和主机名，只在你自己的机器之间传递，不要提交进仓库，也不要贴到公开的 issue 里。
