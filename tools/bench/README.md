# 阶段 0 基准测试脚本

这些脚本用来测量网络路径和 Lightning 的传输速度（背景见 [`docs/network-speed.md`](../../docs/network-speed.md)）：
在你自己的若干节点之间、以及从几个客户端测量点（家庭宽带、手机热点等）到这些节点，测 RTT、丢包、AS 路径、
TCP / UDP 吞吐和 Lightning 本身的传输速度，结果写成 CSV，供比较路线和调整设置使用。

只是脚本：不部署任何服务，不改系统设置，不碰已安装的 Lightning 的数据目录。需要改系统的地方
（BBR、防火墙、iperf3 服务端），`preflight.sh` 和本文只给出命令，由你自己决定是否执行。

| 文件 | 作用 |
|---|---|
| `preflight.sh` | 检查本机是否就绪（内核、拥塞控制、NTP、mtr / iperf3 / Python / lightning），记录到 `host.txt` |
| `matrix.sh` | 一个时段的矩阵测量：mtr（ICMP 和 TCP 443）+ iperf3（单流、4 流、反向、UDP 双向） |
| `lightning-send.sh` | 计时传输的发送端：生成随机文件，用 `lightning send` 分享，打印链接和接收端命令 |
| `lightning-recv.sh` | 计时传输的接收端：`lightning recv`、校验 SHA-256、记一行 `transfer.csv` |
| `bench.py` | 解析 mtr / iperf3 的 JSON、写 CSV、汇总（只用 Python 标准库，3.9+） |
| `peers.example.txt` | 节点列表示例 |
| `tests/` | `python3 -m unittest discover -s tools/bench/tests` |

## 1. 每个节点上的准备

1. 工具：`sudo apt-get install mtr-tiny iperf3 python3`（需要带 `--json` 的 mtr，0.92 及以上；macOS 用
   `brew install mtr iperf3`，mtr 要用 `sudo` 运行）。
2. BBR（只在节点上开，家里的机器不用动）：
   ```bash
   sudo modprobe tcp_bbr
   sudo sysctl -w net.core.default_qdisc=fq net.ipv4.tcp_congestion_control=bbr
   # 重启后仍生效：
   printf 'net.core.default_qdisc=fq\nnet.ipv4.tcp_congestion_control=bbr\n' | sudo tee /etc/sysctl.d/90-bbr.conf
   ```
   内核版本和拥塞控制会被 `preflight.sh` 记下来，解读结果时要用。
3. iperf3 服务端，常驻（systemd 示例，`/etc/systemd/system/iperf3.service`）：
   ```ini
   [Unit]
   Description=iperf3 server for the Lightning benchmark
   After=network-online.target

   [Service]
   ExecStart=/usr/bin/iperf3 -s -p 5201
   Restart=always
   DynamicUser=yes

   [Install]
   WantedBy=multi-user.target
   ```
   `sudo systemctl enable --now iperf3`。防火墙放行 **TCP 和 UDP 5201**，最好只对其他节点和你的测量点的地址放行。
   测完记得关掉：`sudo systemctl disable --now iperf3`。
4. 时钟：`timedatectl` 里 `NTP synchronized: yes`。矩阵按分钟对齐，各节点时钟要在几秒以内。
5. Lightning CLI（做 QUIC 传输测试的节点需要）：在仓库里 `cargo build --release --locked -p lightning-cli`，
   把 `target/release/lightning` 复制到节点上，之后用 `--bin` 或环境变量 `LIGHTNING_BIN` 指过去。
6. 把脚本目录复制到节点上（例如 `rsync -a tools/bench/ node-a:bench/`），连同同一份 `peers.txt`。
7. 运行 `./preflight.sh --name node-a`，把列出的问题处理掉。

## 2. 节点矩阵（N 个节点有 N×(N-1) 个有向节点对）

```bash
./matrix.sh --self node-a --peers peers.txt --out ~/bench-results
```

一次运行就是一个时段，约 17 分钟：

- 前约 4 分钟：同时对所有对端跑 mtr（`--json -z -b -c 100`，先 ICMP，再 `-T -P 443`），流量很小，可以并行。
- 之后 6 轮，每轮 2 分钟：第 r 轮里第 i 个节点测第 i+r 个节点。这样每个节点同一时间最多只当一个测试的客户端、
  一个测试的服务端，吞吐数字互不干扰。每轮依次跑 `tcp1`（单条 TCP，15 s）、`tcp4`（`-P 4`）、
  `tcp1_rev`（`-R`，反方向）、`udp50`（`-u -b 50M -l 1200`）、`udp50_rev`。UDP 用 1200 字节的报文，
  不会在路上分片，和 QUIC 的报文大小一致。

**所有节点必须在同一分钟启动**（cron 就是这样），脚本按这个分钟排出每一轮的开始时间。手动跑时
可以用 `--start <秒级时间戳>` 让各节点对齐，也可以用 `--only node-b` 只测一个对端、`--skip-mtr` /
`--skip-iperf` 只跑一半。

### 时间表（cron）

建议的时段是北京时间 10:00、15:00、20:30-22:30（高峰，跑三次）和 02:00，持续 7 天，包含一个周末（时段标签 `slot_bjt` 用北京时间；在别处测量时按需要改 `bench.py` 里的时段表）。
北京时间是 UTC+8 且没有夏令时。cron 按服务器的本地时区解释时间，下面按 UTC 写（`crontab -e`）：

```cron
# 北京 10:00 15:00 20:30 21:30 22:30 02:00 = UTC 02:00 07:00 12:30 13:30 14:30 18:00
0  2  * * * cd $HOME/bench && ./matrix.sh --self node-a --peers peers.txt --out $HOME/bench-results >> $HOME/bench-results/cron.log 2>&1
0  7  * * * cd $HOME/bench && ./matrix.sh --self node-a --peers peers.txt --out $HOME/bench-results >> $HOME/bench-results/cron.log 2>&1
30 12 * * * cd $HOME/bench && ./matrix.sh --self node-a --peers peers.txt --out $HOME/bench-results >> $HOME/bench-results/cron.log 2>&1
30 13 * * * cd $HOME/bench && ./matrix.sh --self node-a --peers peers.txt --out $HOME/bench-results >> $HOME/bench-results/cron.log 2>&1
30 14 * * * cd $HOME/bench && ./matrix.sh --self node-a --peers peers.txt --out $HOME/bench-results >> $HOME/bench-results/cron.log 2>&1
0  18 * * * cd $HOME/bench && ./matrix.sh --self node-a --peers peers.txt --out $HOME/bench-results >> $HOME/bench-results/cron.log 2>&1
```

前提是服务器时钟本身是 UTC（`timedatectl` 里 `Time zone: Etc/UTC`）；不是的话按本地时区换算，或者用
systemd timer 的 `OnCalendar=*-*-* 20:30:00 Asia/Shanghai`。每个节点只把 `--self` 换成自己的名字。
7 天后删掉这几行。

## 3. 客户端测量点（最重要）

在家庭宽带、5G 手机热点等你关心的网络上，用一台 Linux 或 macOS 机器（Windows 用
WSL2，注意 WSL2 的 NAT 会多一跳）：

```bash
./matrix.sh --client client-a --peers peers.txt --out ~/bench-results
```

客户端模式不参与轮次，逐个测每个节点；某个节点的 iperf3 正在被矩阵占用时会等 20 s 重试，最多 10 次。
避开矩阵运行的那 17 分钟（例如在整点后 20 分钟开始）结果更干净。测量点的名字自己起，但要固定，
汇总时按名字分组，例如 `home-isp1`、`home-isp2`、`mobile-5g`。

## 4. Lightning 本身的传输（QUIC）

两端各一个终端。发送端：

```bash
./lightning-send.sh --name node-b --size 1G --bin ./lightning
```

它在 `--out` 下建一个临时数据目录（不会碰桌面端的数据），生成 1 GiB 随机文件并分享，然后打印链接、
SHA-256 和接收端要执行的命令。默认分享 1 小时，Ctrl+C 提前结束；结束时撤销链接，删掉临时目录和随机文件。

接收端，照着打印出来的命令执行，把 `--route` 换成这次测的是什么：

```bash
./lightning-recv.sh --name client-a --from node-b --route direct --repeat 3 \
  --sha256 <发送端打印的值> --link '<发送端打印的链接>' --bin ./lightning
```

每次运行都用一个全新的空数据目录（新的节点、空的 blob 存储），重复下载不会被上一次的缓存加速。
计时包含启动节点和建立连接（一两秒），所以用 1 GiB 的文件。结果追加到 `transfer.csv`。

要测的路线和做法：

| `--route` | 做法 |
|---|---|
| `direct` | 两端什么都不加。连接先经中转建立，打洞成功后换成直连，打不通就一直走中转。目前 CLI 不报告实际走了哪条路，所以如果怀疑直连没成功，看 `-v` 日志或者用下一行的方法单独测中转。 |
| `relay-<名字>` | 两端都加 `--relay https://<测试用的中继>`，并且在接收端临时屏蔽到公网的 UDP，让直连无法建立（中转走 TCP 443，不受影响）：`sudo iptables -I OUTPUT -p udp ! --dport 53 -j DROP` 和 `sudo ip6tables -I OUTPUT -p udp ! --dport 53 -j DROP`；测完用同样的参数把 `-I` 换成 `-D` 删除。macOS 上用 pf 做同样的事。 |
| `tun-proxy` | 接收端开着 TUN 模式的代理软件（Clash Meta / mihomo、sing-box 等）。这一版 CLI 的 P2P 连接还不读系统代理或手动代理，TUN 是目前唯一能让它经代理的方式；对应 [proxy-and-routes.md](../../docs/proxy-and-routes.md) 里的 TUN 路线。 |

## 5. 收集和汇总

每个节点和测量点把结果写在 `<out>/<名字>/` 下：

| 文件 | 每行是 |
|---|---|
| `mtr.csv` | 一次 mtr：`proto`（`icmp` / `tcp443`）、最后一跳的丢包和 RTT（avg / best / worst / stdev）、跳数、AS 路径 |
| `iperf.csv` | 一次 iperf3：`test`、方向、流数、接收方看到的 Mbit/s、重传（TCP）、抖动和丢包（UDP）、拥塞控制算法；失败时 `error` 写原因 |
| `transfer.csv` | 一次 Lightning 传输：路线标签、字节数、秒数、Mbit/s、SHA-256 是否一致、退出码、CLI 版本 |
| `raw/<run id>/` | 每次运行的原始 JSON，事后可以重新解析 |
| `host.txt` | `preflight.sh` 记录的环境 |

所有时间都是 UTC（`ts_utc`），另有一列 `slot_bjt` 是北京时间（HH:MM）。汇总按时段分组：一行归入在它之前
不到 60 分钟开始的那个时段（02:00、10:00、15:00、20:30、21:30、22:30），所以 cron 晚启动一分钟的矩阵运行、
以及同一小时内手动计时的传输，都和这个时段的矩阵结果放在一起比较；不在任何时段内的时间原样保留。

把所有人的目录拷到一处（例如 `rsync -a node-a:bench-results/ all/`），然后：

```bash
python3 bench.py summary all --out summary.csv
```

`summary.csv` 每个有向节点对、每个时段一行：mtr 丢包和 RTT、各项 iperf3 吞吐和 UDP 丢包、Lightning 吞吐的中位数，
出现过的 AS 路径，以及按下面的解读规则打的标记：

| 标记 | 含义 |
|---|---|
| `bad_at_peak` | 高峰时段（20:30、21:30、22:30）ICMP 丢包 > 2 % 或单流 TCP < 20 Mbit/s：这是"差的一段" |
| `parallel_helps` | 4 流吞吐 ≥ 单流的 2 倍：并行流 / 范围请求有收益 |
| `udp_qos_suspected` | 50 Mbit/s UDP 的丢包比 ICMP 高 5 个百分点以上：可能有 UDP QoS，这类运营商优先用中转段（TCP） |
| `quic_below_tcp` | Lightning 吞吐不到单流 TCP 的一半 |

失败的测量（`error` 不为空、SHA-256 不一致、退出码非 0）不计入中位数，也不会被当成 0。

AS 路径可以对比不同线路（例如精品网与普通线路），线路在一周里换了也能从 `mtr.csv` 里看出来。

## 6. 隐私

结果里有节点和测量点的公网地址、AS 路径和主机名（mtr 的 `-b`），只在你自己的机器之间传递，不要提交进仓库，
也不要贴到公开的 issue 里。这些数据和应用的遥测无关：应用不会做这些测量，也不会上报它们。
