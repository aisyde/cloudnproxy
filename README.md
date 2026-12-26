# CloudNProxy

**CloudNProxy v0.3.0** 是一个**单进程 SOCKS5 代理 + Web 管理控制台**：把 **T5 云代理节点**转换成标准本地 SOCKS5 代理，并通过浏览器完成节点解析、测速、选优、链路配置与运行监控。

从 v0.3.0 起，产品只有一种可执行程序形态 —— 无桌面守护进程 **`t5d`**：

| 平台 | 可执行文件 | 链接方式 |
|---|---|---|
| Windows x64 | **`t5d.exe`** | 纯后端可执行文件，**保留 Windows 后端**，不依赖 WebView |
| Linux x64（glibc） | **`t5d`** | 动态链接 glibc，内嵌完整 Web 控制台 |
| Linux x64（musl） | **`t5d-musl`** | 静态链接 musl，零动态依赖，适合 Alpine / BusyBox / 老发行版 |

- **纯 Web 产品**：前端是零运行时依赖的原生 JavaScript + **ES Modules**（`web/`），不引用 Tauri 全局对象、不含演示 mock。默认由 `t5d` 编译期内嵌并托管，**单二进制开箱即用**，无需 Node 或前端构建步骤；也可以关闭静态托管，由 nginx / CDN 独立托管前端，实现真正的前后端分离部署。
- **桌面形态已移除**：不再提供 Tauri 应用、系统托盘、WebView 窗口，也不再提供 NSIS / AppImage / deb GUI 安装包或桌面版 `cloudnproxy`（`cloudnproxy.exe`）。旧桌面程序中的开机自启开关、托盘行为等能力由操作系统服务管理（systemd / Windows 任务计划程序）与配置项 `auto_start` 取代。
- **API 版本化**：所有控制接口走 **`/api/v1`** REST/动作接口，认证使用 **Bearer JWT**，实时推送走 **`GET /api/v1/events`**（SSE）。旧版 HTTP RPC 通道与旧事件端点已彻底删除，不提供兼容层。

权威文档：

- **HTTP / SSE API 说明与运维指南**：[`docs/API.md`](./docs/API.md)
- **机器可读唯一 API 契约（OpenAPI 3.0.3）**：[`docs/openapi.yaml`](./docs/openapi.yaml)
- **实施基线（正文 v1.0）**：[`重构文档v0.1.md`](./重构文档v0.1.md)
- **性能压测工具说明**：[`scripts/bench/README.md`](./scripts/bench/README.md)

> 本项目的前身是一套 9 个文件的 PowerShell 脚本，其协议原理、完整交互时序与历史测速数据保留在本文档「协议原理」与「节点选型参考」中。

---

## 快速上手

### 1. 启动 `t5d`（新配置默认开启 Web）

配置文件不存在时，`t5d` 会自动生成默认配置：

- `auto_start = true`：进程启动时自动启动 SOCKS5 代理引擎（默认 `127.0.0.1:10801`）；
- `[web] enabled = true`、`listen = "127.0.0.1:10110"`、`serve_static = true`：Web 控制台默认开启，仅监听本机回环地址，前端资源内嵌于二进制中。

```bash
# Linux（x86_64）
chmod +x ./t5d            # musl 环境使用 ./t5d-musl
./t5d -f ./config.toml -log info

# Windows PowerShell（使用 t5d.exe）
.\t5d.exe -f .\config.toml -log info
```

**获取首次随机密码**：首次启动且 `password_hash` 为空时，服务端生成随机初始密码，并**仅向进程标准错误流（stderr）打印这一次**（形如 `CloudNProxy Web 初始密码：k7Rm-2pQx-9tBv-nZ4w 用户名：admin`）。它**不会**进入内存日志缓冲、Web 日志页或 SSE 事件流：

- 前台运行：直接在终端 stderr 输出中查看；
- systemd 服务：用 `journalctl -u cloudnproxy -b` 查看（stderr 由 journald 收集；每行包含 `初始密码：...` 与 `用户名：...`）。

浏览器打开 **`http://127.0.0.1:10110/`**，用 `admin` 与初始密码登录后会**强制跳转改密页**（新密码 8–128 个字符，不能是纯 ASCII 数字），完成改密后才能进入控制台。

### 2. 在 Web 控制台中使用

1. **节点库**页点「解析域名」，从默认域名解析 T5 节点；
2. 点「全部测速」实测各节点 HTTPS 带宽与延迟（可选是否自动选优）；
3. 在节点行点「设为当前」（热切换节点不重启引擎）；
4. **连接**页确认 `fake_host` / `t5_auth`（改凭证需重输新值，响应永不回传明文）；
5. **概览**页确认引擎已启动；需要局域网设备连接时谨慎开启 `allow_lan`（SOCKS5 无入站认证）。

命令行验证代理链路：

```bash
curl --socks5-hostname 127.0.0.1:10801 http://ip-api.com/json/
```

---

## 协议原理

T5 节点（如 `163.177.17.189:443`）本质是 HTTP 正向代理，但有两个私有约定：

1. `CONNECT` 请求里的 `Host` 头必须写成伪主机头（默认 `cloudnproxy.baidu.com`，由 `fake_host` 配置），不能是真实目标域名；
2. 必须携带 `X-T5-Auth: <凭证>`（由 `t5_auth` 配置）。

因此浏览器、`curl` 等标准客户端**无法直接使用**。本程序在本地做协议翻译：

```
本地应用 ──SOCKS5──► t5d（CloudNProxy）──改写后的 CONNECT──► T5 节点 ──► 目标站点
                     127.0.0.1:10801     Host / X-T5-Auth
                            │
                            └─（可选）一级 HTTP 代理 Chain
```

### 一次连接的完整时序

```text
1. SOCKS5 握手
   客户端 → 05 <nmethods> <methods…>
   服务端 ← 05 00                          无条件「无需认证」

2. 请求解析（仅 CONNECT，cmd=0x01）
   VER CMD RSV ATYP | 地址 | 端口(2 字节大端)
   · ATYP=1  IPv4，4 字节
   · ATYP=3  1 字节长度 + 域名
   · ATYP=4  IPv6，16 字节
   · CMD≠1    → rep=7（命令不支持）
   · ATYP 非法 → rep=8（地址类型不支持）

3. 建立到上游的 TCP 连接
   · 启用 Chain 时：连 Chain → 发 CONNECT <上游节点> → 要求响应含「 200 」
   · 否则直连上游节点

4. 发送改写后的 CONNECT（关键一步）
   CONNECT <真实目标>:<端口> HTTP/1.1
   Host: cloudnproxy.baidu.com        ← 伪 Host（fake_host），不是真实域名
   X-T5-Auth: <凭证>                  ← t5_auth
   Proxy-Connection: Keep-Alive

5. 读取上游响应头
   · 含「 200 」→ 向客户端回 05 00 00 01 0.0.0.0:0（成功）
   · 否则       → 回 rep=5（连接被拒），日志记录 DENIED 与首行原因

6. 双向转发
   两个方向各由独立任务搬运；任一端断开即关闭两侧。
```

### 几个设计取舍

| 取舍 | 原因 |
|---|---|
| 每条 SOCKS 连接对应一条独立的上游 TCP | 隔离性最好，单条连接异常不会波及其它连接 |
| 握手阶段超时可控（默认 10 秒），转发阶段不超时 | 防止半开连接吊住任务；CONNECT 建立后，长连接与大文件下载不应被误断 |
| 按 `\r\n\r\n` 界定读响应头 | 隧道响应没有可靠的 `Content-Length`，不能按长度读 |
| `TCP_NODELAY`（`tcp_nodelay = true`） | 关闭 Nagle，降低交互式流量的延迟 |

---

## 功能

| 模块 | 说明 |
|---|---|
| **代理引擎** | 本地 SOCKS5 入站，仅支持 CONNECT；逐连接建立上游隧道，双向转发 |
| **断线重连** | `auto_reconnect = true` 时，上游建立失败按 300ms/600ms 退避重试，最多 3 次 |
| **自动切换** | `auto_switch = true` 时，上游连续失败 3 次后自动改选节点库中评分最高的可用节点；只改运行时 `effective_node` 不改磁盘配置，重启后恢复 `configured_node` |
| **隧道池** | `tunnel_pool = true` 时对同一目标预建一条备用隧道，下次同目标连接直接复用。只缓存**未传数据**的干净隧道 |
| **节点库** | 从 `resolve_domain`（默认 `cloudnproxy.baidu.com`）解析节点：多源 DoH **+ 多地域 ECS 查询**取并集并过滤保留地址；唯一键为 `ip + port` |
| **测速** | 经隧道 **HTTPS 真实下载**实测带宽，同时给出 CONNECT 延迟、出口 IP 与归属地、运营商、ASN；单节点同步、批量异步任务（互斥执行） |
| **测速链接可配置** | Web「节点库」页提供候选链接切换与自定义添加/删除，持久化在 `speed_url` / `speed_urls` |
| **日志** | 分级（trace/debug/info/warn/error）；内存环形缓冲 + SSE 实时推送 + 可选文件落盘；标准输出始终可用 |
| **出站网卡绑定** | Web 概览页可指定出站物理网卡，**内建绕过 TUN**，无需修改代理软件设置（Linux 权限要求见下文） |
| **出站路径提示** | 显示到上游节点的实际出站网卡，并提示流量是否被 TUN 模式代理软件接管 |
| **Web 控制台** | 纯 Web 浏览器管理，JWT 登录 + SSE 实时同步，首次登录强制改密；新配置默认开启于回环地址 `127.0.0.1:10110`，可切纯 headless |
| **进程自启代理** | `auto_start` 控制 `t5d` 进程启动时是否自动启动代理引擎；与操作系统开机自启分开 |
| **持久化** | 配置、业务版本号 `config_revision` 与测速结果原子写入 `config.toml`（Unix 权限 `0600`） |
| **节点热切换** | 手动切换节点走 `PUT /api/v1/nodes/current`，不重启引擎、不断开已有连接 |

### 节点解析：为什么需要多地域查询

`cloudnproxy.baidu.com` 是 **GeoDNS 域名**：权威 DNS 按**查询来源**返回就近节点，因此**任何一个解析视角最多只能看到 1~3 个 IP**（用本地默认 DNS 通常只得到 3 个）。

要拿全各地节点，标准手段是 **EDNS Client Subnet（ECS）** —— 在查询里声明「我来自北京电信 / 上海联通 / 广州移动……」，权威 DNS 就会返回对应地域的节点。因此解析分两步：

1. **常规多源**：阿里、腾讯、Google 的公共 DoH 与系统解析并发，取并集；
2. **ECS 多地域**：用代表性省网段逐个查询（北京 / 上海 / 广州 / 成都 × 电信 / 联通 / 移动）。

全程免费，不需要任何付费 API。日志会打印每个来源贡献了多少个新 IP：

```
解析 cloudnproxy.baidu.com → 12 个节点（来源 阿里 DoH:3 腾讯 DoH:2 ECS 北京电信:1 …）
```

> 若解析结果中出现 `198.18.x.x` / `198.19.x.x`，说明本地网络存在 **DNS 劫持或代理软件接管解析**（该网段是 RFC 2544 保留的基准测试段，并非公网地址）。程序会自动过滤掉这类地址，不参与测速。
>
> 解析成功但**零记录**时不修改磁盘、不清空已有节点库（`ResolveResult` 返回当前 nodes）。非空解析合并会递增全局配置 `revision` 并持久化。

### 节点选型参考（历史实测）

下表是对全量节点做过一次完整测速的结果，可作为「优先测哪几个」的先验：

| 节点 IP | 节点归属 | 出口 IP | 出口归属 | 出口 ASN | 速度 |
|---|---|---|---|---|---|
| 14.215.182.75 | 广州 · 电信 | 14.215.185.36 | 广州 · 电信 | AS4134 | 127.76 Mbps |
| 183.240.98.84 | 广州 · 移动 | 14.215.185.62 | 广州 · 电信 | AS4134 | 113.41 Mbps |
| 163.177.17.189 | 广州 · 联通 | 14.215.185.28 | 广州 · 电信 | AS4134 | 71.67 Mbps |
| 110.242.70.68 | 承德 · 联通 | 157.0.147.149 | 苏州 · 联通 | AS140717 | 54.28 Mbps |
| 110.242.70.69 | 承德 · 联通 | 180.101.52.199 | 南京 · 电信 | AS134756 | 54.18 Mbps |
| 220.181.33.174 | 北京 · CNISP | 157.0.147.147 | 苏州 · 联通 | AS140717 | 40.94 Mbps |
| 163.177.17.6 | 广州 · 联通 | 14.215.185.34 | 广州 · 电信 | AS4134 | 31.69 Mbps |
| 180.101.50.208 | 南京 · 电信 | 157.0.147.174 | 苏州 · 联通 | AS140717 | 1.00 Mbps |
| 157.0.146.158 | 苏州 · 联通 | 157.0.147.145 | 苏州 · 联通 | AS140717 | 0.26 Mbps |

不可用（握手或连接失败）：`36.155.169.188`、`220.181.7.1`、`153.3.237.117`、`220.181.111.189`、`180.101.50.249`。

由此得到三点规律：

1. **入口运营商与出口运营商常常不一致** —— 移动/联通的入口经常由电信段出口；
2. 最快的几个都收敛到 **`AS4134`（广州电信）出口**，说明瓶颈在出口段而非入口；
3. `AS140717`、`AS134756` 出口普遍很慢，选型时应优先排除。

> 这是历史数据，节点状态会随时间变化。实际使用请以 Web 控制台当前测速结果为准。

### 测速：为什么走 HTTPS

`speed.cloudflare.com` 已拒绝对 `/__down` 的**明文 HTTP** 访问（返回 `403 Forbidden`），因此默认测速链接为：

```text
https://speed.cloudflare.com/__down?bytes=1000000
```

隧道本身只做裸 TCP，为了完成 TLS，程序会临时在 `127.0.0.1` 的随机端口起一个**只服务被测节点**的轻量 SOCKS5，再让 `reqwest`（rustls）通过它请求 —— 测速结束即关闭，不占用固定端口。

**测速链接可自定义**：在 Web「节点库」页下拉切换，或填入任意 `http://` / `https://` 链接添加，会持久化进配置列表供下次选择。默认 1 MB 样本，想要更稳定结果可切 10 MB / 99 MB（30 秒硬上限，超时按已下载量计算速度）。

> 注意 Cloudflare 的 `/__down` 对 `bytes` 参数有 **99 MB 上限**，写 `100000000` 会被拒绝（旧值会在迁移时自动改为 `99000000`）。

**测速任务与限制**：

- 单节点（`POST /api/v1/nodes/benchmark`）与批量（`POST /api/v1/benchmark-runs`）共享同一互斥锁，同一时刻只允许一个测速操作；运行中发起新测速返回 `409 benchmark_running`，其他业务配置写入、节点解析、手动选节点、测速链接修改和系统重置同样返回 `409 benchmark_running`。
- 单节点请求同步等待结果，但**即使返回 HTTP 200 也可能是 `BenchResult.status = "failed"`**（节点不可达、CONNECT 失败等属于已执行的测速结论，`error` 字段带原因）；批量任务返回 `202` + `BenchmarkRun`（带 `Location`），通过 SSE 或轮询 `/benchmark-runs/latest` 获取进度。
- **不支持取消测速**：关闭标签页、刷新页面或中断 HTTP 请求**不会**取消服务端正在执行的测速任务。
- **任务历史只在进程内存**：只保留当前或最近一次任务记录（无记录或进程重启后查询返回 `404 benchmark_not_found`）。已完成的单节点测速结果会持久化到 `config.toml` 的 `nodes` 中，进程重启不会丢失节点测速分数。

### TUN 模式下的流量走向与绕过

如果本机同时运行 v2rayN / Clash 等软件并开启 **TUN 模式**，它们会改写系统路由表，把全部出站流量导入虚拟网卡 —— 而绕过规则通常只覆盖**它自己进程**与**它自己的服务器 IP**，**`t5d` 不在其中**。默认情况下：

| 后果 | 说明 |
|---|---|
| 多一跳 | `t5d` → TUN → 代理软件节点 → T5 节点 |
| 源 IP 改变 | T5 节点看到的是代理软件的出口 IP，可能触发异地鉴权/限流 |
| **测速失真** | 测出来的是「绕一圈后」的速度，不是节点真实速度 |

程序会查询到节点的实际出站网卡并在 Web「概览」页显示（`✓ 直连（Ethernet）` 或 `⚠ 走 TUN（Wintun）`），同时在启动日志与 `StatusPayload.egress`（`target` / `interface` / `via_tun`）中提供同样信息。

#### 内建绕过：直接绑定物理网卡

Web「概览」页的**出站网卡**下拉对应配置项 `egress_interface`：

| 配置值 | 界面含义 | 说明 |
|---|---|---|
| `""`（空字符串） | 自动（物理网卡） | 默认。自动挑一张已启用的物理网卡绑定，绕过 TUN |
| `"system"` | 跟随系统路由 | 不绑定网卡，完全按系统路由表（**可能走 TUN**） |
| 具体网卡名 | 指定网卡 | 强制绑定该网卡，如 `WLAN`、`eth0` |

两种平台的实现机制：

| 平台 | 机制 | 权限要求 |
|---|---|---|
| Windows | `IP_UNICAST_IF`（按接口索引，网络字节序） | 一般无需管理员 |
| Linux | `SO_BINDTODEVICE`（按设备名；`""` 自动选物理网卡同样走绑定） | 需 root / `CAP_NET_RAW` |

> **Linux 权限要点**：只要 `egress_interface` 不是 `"system"`，底层就会调用 `SO_BINDTODEVICE`。无特权服务账户没有 root / `CAP_NET_RAW` 时绑定会报权限错误。无特权部署应把 `egress_interface` 设为 **`"system"`**（或给服务授予 `CAP_NET_RAW`），并接受此时流量**可能经过 TUN/VPN 网卡**的事实。

> 只用 `bind()` 绑定源 IP 是**无效的**：路由查找仍按目标地址进行，包照样被送往 TUN，只是源地址与出接口不匹配而被丢弃（实测表现为连接超时）。

#### 如何自动识别 TUN 网卡

程序不靠网卡名字猜测，而是读取**接口类型**：

| 平台 | 判据 | 含义 |
|---|---|---|
| Windows | `NdisMedium == 19`（`NdisMediumIP`） | 纯 IP 层、无以太网封装 —— **TUN 的确切特征** |
| Windows | `Virtual == True` 且 `PhysicalMediaType == Unspecified` | 虚拟网卡（含 TAP 型 VPN 适配器） |
| Linux | `/sys/class/net/<if>/type == 65534`（`ARPHRD_NONE`） | TUN（三层）设备的类型 |
| Linux | 存在 `/sys/devices/virtual/net/<if>` | 虚拟网卡 |

名称与驱动描述里的关键词（`wintun`、`clash`、`tun`…）只作兜底 —— 名字可以被用户改，类型不会。因此无论换成 sing-box、Nekoray、WireGuard 还是自建 TUN，都能被正确识别。

实测（本机 Windows）：

| 网卡 | NdisMedium | MediaType | Virtual | 判定 |
|---|---|---|---|---|
| WLAN | 16 | Native 802.11 | False | 物理 ✓ |
| xray_tun | 19 | IP | True | TUN ✗ |
| 本地连接（VPN 适配器） | 0 | 802.3 | True | 虚拟 ✗ |
| 以太网 | 0 | 802.3 | False | 物理，但未连接 ✗ |

#### ⚠️ 绑定之后必须能出网

绑定物理网卡后，流量走该网卡所在网络。**若那个网络本身不能直连外网**（典型场景：企业网必须经 HTTP 代理），就必须同时启用 Chain，否则所有连接都会超时：

```toml
egress_interface = ""             # 绑定物理网卡（绕过 TUN）
chain_enabled = true              # 同时启用一级代理
chain_addr = "10.0.0.200:80"
```

绑定物理网卡但未启用 Chain 时，程序会在日志里给出警告。实测可用的链路：

```
t5d ──WLAN──> 10.0.0.200:80 ──CONNECT──> T5 节点 ──CONNECT──> 目标
```

---

## 配置文件

### 位置与读写安全

配置目录名沿用 **`dev.cloudnproxy.app`**（与旧桌面版一致，不另起路径）：

- Windows：`%APPDATA%\dev.cloudnproxy.app\config.toml`（例如 `C:\Users\<你>\AppData\Roaming\dev.cloudnproxy.app\config.toml`）；
- Linux：优先 `$XDG_CONFIG_HOME/dev.cloudnproxy.app/config.toml`，否则 `$HOME/.config/dev.cloudnproxy.app/config.toml`；
- 推荐显式用 `t5d -f /path/to/config.toml`（或 `--file`）指定，尤其是 systemd / Windows 任务计划以专用账户或 `SYSTEM` 运行时，其 `HOME` / `APPDATA` 与交互用户不同。

文件含 `t5_auth`、`password_hash`、`jwt_secret` 等敏感信息。程序使用「同目录临时文件 + `fsync` + 原子替换」写盘，Unix 上权限固定为 **`0600`**；请勿手工破坏权限或把配置文件提交进公开仓库。

### 完整配置示例（与 `Config` 字段一致）

> TOML 语法注意：根级字段必须写在所有 `[表]` 之前。下面把 `[[nodes]]` 与 `[web]` 放在末尾，且 `[web]` 保持为文件最后一个表段；`[web]` 在文件中只能出现一次。

```toml
# ---- 全局配置版本（业务乐观锁版本号，API 中称为 revision）----
config_revision = 1

# ---- 入站 ----
listen_host = "127.0.0.1"
listen_port = 10801
allow_lan = false                # true 时监听 0.0.0.0（SOCKS5 无认证，谨慎开启）

# ---- 上游 T5 ----
resolve_domain = "cloudnproxy.baidu.com"
upstream = "163.177.17.189:443"  # 兼容/回退上游地址
current_node = "163.177.17.189:443"  # 配置节点（configured_node）；留空则回退用 upstream
fake_host = "cloudnproxy.baidu.com"
t5_auth = "1050504963"           # 请替换为你自己的凭证；API 永不回传此值
max_conns = 512                  # 0 表示不限

# ---- Chain 一级代理（默认直连）----
chain_enabled = false
chain_addr = ""                  # chain_enabled=true 时必须是有效 host:port（1-65535）

# ---- 转发行为 ----
egress_interface = ""            # "" = 自动物理网卡（绕过 TUN）；"system" = 跟随系统路由；或具体网卡名
connect_timeout_ms = 10000
tcp_nodelay = true
tunnel_pool = true
auto_reconnect = true
auto_switch = false

# ---- 测速 ----
speed_url = "https://speed.cloudflare.com/__down?bytes=1000000"
speed_urls = [
  "https://speed.cloudflare.com/__down?bytes=1000000",   # 1 MB
  "https://speed.cloudflare.com/__down?bytes=10000000",  # 10 MB
  "https://speed.cloudflare.com/__down?bytes=99000000",  # 99 MB（Cloudflare 上限）
]

# ---- 日志 ----
log_level = "info"               # trace / debug / info / warn / error
log_file = ""                    # 留空 = 不写文件

# ---- 进程启动行为（替代旧 autostart_connect）----
auto_start = true                # t5d 进程启动时自动启动代理引擎；默认 true

# ---- 节点库（由「解析域名」+「测速」自动维护，也可用 API 查询）----
[[nodes]]
ip = "14.215.182.75"
port = 443
region = ""
entry_isp = ""
exit_ip = "14.215.185.36"
exit_region = ""
exit_isp = ""
exit_asn = ""
latency_ms = 28
speed_mbps = 127.8
# measured_at = 1760000000       # Unix 秒时间戳，未测速可省略

# ---- Web 控制台（仅通过编辑文件管理，不走 /api/v1/config）----
[web]
enabled = true                   # 新配置默认 true；false 为纯 headless（无 HTTP/SSE 控制面）
listen = "127.0.0.1:10110"       # 新配置默认回环；非法地址直接报错，绝不回退 0.0.0.0
username = "admin"               # 只能改文件修改，重启生效
password_hash = ""               # argon2id PHC 散列；留空则首次启动生成随机初始密码并强制改密
must_change_password = false     # 由认证流程维护；生成初始密码时自动置 true
jwt_secret = ""                  # 留空首次启动随机生成；改密时自动轮换（立即使旧 token 全部失效）
token_ttl_hours = 24             # 新签发 JWT 的有效期小时数（重启生效；不影响已签发令牌）
cors_origins = []                # 跨源精确 Origin 白名单，如 ["https://console.example.com"]，禁止 "*"
serve_static = true              # true = 托管前端静态资源；false = API/SSE-only（严格分离）
static_dir = ""                  # serve_static=true 时生效："" = 内嵌 web/，非空 = 外部静态目录
trusted_proxies = ["127.0.0.1/32", "::1/128"]  # 只有直连对端匹配才采信 XFF / X-Real-IP（支持 CIDR 或单 IP）
```

### 关键语义说明

- **`[web]` 只能通过编辑配置文件管理**：`GET /api/v1/config` 不返回 `web` 段，`PUT/PATCH /api/v1/config` 也不接受 `web` 字段。除 `must_change_password` / `password_hash` / `jwt_secret` 由认证流程原子维护外，修改 `[web]` 的 `enabled`、`listen`、`username`、`cors_origins`、`serve_static`、`static_dir`、`trusted_proxies` 均需**重启 `t5d`** 生效（`token_ttl_hours` 只影响新登录令牌）。
- **节点三个名字的区别**：
  - `configured_node`（来自 `current_node`，为空回退 `upstream`）：用户持久化选择的节点，重启后使用；
  - `effective_node`：引擎当前实际使用的节点，引擎停止时为 `null`；
  - 手动切节点用 `PUT /api/v1/nodes/current`（持久化并热切换）；`auto_switch` 触发的自动故障切换只改 `effective_node`、不写配置、不递增 `revision`（发布 `status-changed` 事件），重启后恢复 `configured_node`。
- **`ConfigView` 与秘密字段**：API 返回的脱敏业务配置固定包含 **17 个可写普通字段 + 3 个只读字段**（`t5_auth_configured`、`revision`、`configured_node`），共 20 个字段。**响应永不包含** `t5_auth` 明文、`password_hash`、`jwt_secret`、`web`、`config_path` 等服务端路径。`t5_auth` 只写：PATCH 中缺省表示不变、非空字符串表示替换、`null` 表示清除（也是唯一允许 `null` 的字段）。
- **字段生效方式**（详见 [`docs/API.md`](./docs/API.md) 第 5 节）：`log_level` / `log_file` 立即生效不重启引擎；`resolve_domain` 保存后下次解析使用不重启引擎；`auto_start` 下次进程启动生效；其余入站、上游协议、Chain、网卡、转发类字段更新后重启引擎应用（引擎重启失败会回滚配置与旧引擎状态）。

### `auto_start`、headless 与系统开机自启的区别

`auto_start` 表示**本进程启动时是否自动启动 SOCKS5 代理引擎**（默认 `true`），不是操作系统的“开机登录自启”。`[web] enabled` 控制是否启动 HTTP/SSE 控制面，两者相互独立：

| `[web] enabled` | `auto_start` | 进程启动后的状态 | 适用场景 |
|---|---|---|---|
| `true` | `true` | Web 控制面 + SOCKS5 代理都自动启动（默认） | 常规使用，开箱即用 |
| `true` | `false` | **只运行 Web 控制面**，代理保持停止，由用户在 Web/API 手动 `POST /api/v1/proxy/start` | 先启动管理面手动选节点再开代理；此状态下 `/readyz` 仍为 `200` |
| `false` | `true` | **纯 headless**：只运行 SOCKS5 代理，无 HTTP/SSE 控制面，配置靠文件管理 | 不需要 Web 管理的服务器 / 容器 |
| `false` | `false` | 既不自动启动代理引擎，也不开启 HTTP 控制面（仅进程驻留等待信号） | 特殊编排脚本；想“只运行控制面”请用上一行反组合（`enabled=true, auto_start=false`） |

- 想让 `t5d` **随操作系统开机自动运行**，请用 **Linux systemd** 或 **Windows 任务计划程序**（见下文「部署与运行」），`t5d` 自身不再写注册表 Run 项或 XDG autostart 桌面文件。

### 废弃桌面字段迁移

迁移写回新格式配置后，以下废弃字段不再写入 `config.toml`，也不再出现在任何 API 中：

| 旧字段 | 原含义 | v0.3.0 去向 |
|---|---|---|
| `autostart_connect` | 启动后自动连接/启动代理 | 迁移为业务字段 **`auto_start`**。优先级：显式 `auto_start` > `autostart_connect`（保留 `false` 原值）> 默认 `true` |
| `autostart` | 操作系统开机/登录自启开关 | 字段废弃；改用 **systemd** 或 **Windows 任务计划程序**实现系统开机自启（不要误把 `autostart` 当成 `auto_start`） |
| `start_minimized` | 启动最小化到托盘 | 删除（无桌面窗口） |
| `close_to_tray` | 关闭窗口最小化到托盘 | 删除（无托盘） |
| `floating` | 桌面悬浮窗偏好 | 删除（无桌面窗口） |
| `theme` | 界面主题偏好 | 改由浏览器 `localStorage` 本地保存 |

---

## 升级、迁移与回滚（v0.2.x → v0.3.0）

### 用户迁移对照表

| 你的旧版本情况 | 迁移后自动行为 | 你需要做的操作 |
|---|---|---|
| 旧桌面 GUI 用户（无 `[web]` 或从未用过 Web） | 自动备份并迁移；缺 `[web]` 时置 `enabled = false`、`listen = "127.0.0.1:10110"`；`auto_start` 继承旧 `autostart_connect` | 手工编辑 `[web]` **同时**设置 `enabled = true` 与 `listen = "127.0.0.1:10110"`；下载运行 `t5d` / `t5d.exe`；用日志中的随机初始密码登录改密；系统自启改用 systemd / 任务计划 |
| 旧 `t5d` Web 版，配置里完全没有 `[web]` 段 | `enabled` 安全迁移为 **`false`**（绝不自动套用新配置的 `true` 打开管理面），`listen = "127.0.0.1:10110"` | 若要继续用 Web：在已有 `[web]` 段中同时设 `enabled = true` 和 `listen = "127.0.0.1:10110"`，重启 |
| 旧 `t5d` Web 版，已有 `[web]` 但 `enabled = false` 且 `listen = "0.0.0.0:10110"` | 完整保留原有 `[web]` 显式值（`enabled=false` 与 `0.0.0.0` 原样保留，不会被静默改成公开监听或改写为关闭） | 想启用 Web 时，**不能只改 `enabled = true`**（否则旧 `0.0.0.0` 会把无 TLS 管理面直接暴露到网络）！必须同时把 `listen` 改为 `"127.0.0.1:10110"`（或明确的内网地址） |
| 旧 `t5d` Web 版，已开启 `[web] enabled = true` | 保留原 `enabled` 与 `listen`（若原来是 `0.0.0.0:10110` 也会保留），补齐缺失认证默认字段 | 检查 `listen` 是否应收敛回 `127.0.0.1` 并改用 nginx HTTPS 反代；前端改用 `/api/v1`（内嵌新版已自动适配） |
| 想只要 SOCKS5 不要任何 HTTP 服务 | 保留/设置 `enabled = false` | 这是合法 headless 模式，代理按 `auto_start` 运行 |

### 自动迁移规则与安全保证

`t5d` 在启动认证器、引擎/节点持久化和**任何后台任务之前**执行迁移，先解析原始 `toml::Value` 判断键是否原本存在（避免 serde 默认值提前覆盖旧语义）：

1. **备份先行**：首次以新格式写回 `config.toml` 前，先把原始文件备份为同目录下的 **`config.toml.v0.2.bak`**。备份已存在时**绝不覆盖**（始终保留最早那份 v0.2 原貌）。
2. **原子写回、失败即退出**：迁移写回使用同目录临时文件 + 原子替换；备份或写回失败时进程**非零退出**，绝不带着半迁移状态启动认证或引擎。
3. **`config_revision` 初始化**：文件已有合法 `config_revision`（≥1）则保留，否则初始化为 `1`；后续业务写入在文件锁内递增，重启不复用旧值。
4. **非法值不静默兜底**：损坏 TOML、非法 `listen`（含空 host、非法端口、未加方括号的 IPv6）、非法 `listen_port` 均直接报错退出，禁止悄悄回退到公开默认地址。
5. **字段清理**：写回时删除 `autostart_connect` 等废弃桌面字段，保留节点、测速结果、`t5_auth`、入站与业务监听等数据。

### 安全升级步骤

1. **备份原配置与旧二进制**：手工复制一份 `config.toml` 到安全位置（程序还会自动写 `config.toml.v0.2.bak`，双保险）；保留旧版可执行文件以便回滚。
2. **下载对应平台的纯后端程序**：
   - Windows：**`t5d.exe`**（不要再运行旧桌面 `cloudnproxy.exe`）；
   - Linux x64 glibc：**`t5d`**；Alpine / musl：**`t5d-musl`**。
3. **检查并显式启用 `[web]`**（针对未启用 Web 的旧配置）：
   - 先让程序完成一次迁移（或直接编辑文件），在文件中**已有的那一个 `[web]` 段**上修改，**切勿重复添加第二个 `[web]` 段**（TOML 重复表会解析失败导致启动退出）；
   - 必须**同时**设置 `enabled` 与 `listen`：

     ```toml
     [web]
     enabled = true
     listen = "127.0.0.1:10110"
     ```

   - **警告**：不要只改 `enabled = true` 而留下旧默认 `listen = "0.0.0.0:10110"`。管理面本身没有内建 TLS，直接绑 `0.0.0.0` 会把密码与 Bearer 令牌暴露给局域网/公网。
4. **启动 `t5d` 并完成首次改密**：从控制台启动输出（stderr；systemd 下用 `journalctl -u cloudnproxy -b`）取得只显示一次的随机初始密码，登录后立即改密。
5. **浏览器访问**：`http://127.0.0.1:10110/`（或按部署章节配置好的 HTTPS 反代域名）。
6. **配置系统开机自启**：使用 systemd（Linux）或任务计划程序（Windows）；「进程启动时自动运行代理」交给配置项 `auto_start`（Web 设置页也可修改，下次进程启动生效）。

### 回滚步骤（v0.3.0 → v0.2.x）

1. 先停止新版 `t5d`（避免运行中继续原子改写 `config.toml` 或递增 `config_revision`）。
2. **同时恢复旧二进制与配置备份**：把 `config.toml.v0.2.bak` 复制回 `config.toml`（或恢复你升级前手工备份的配置）。**不能只回滚二进制而保留新 `config.toml`**：新版已删除 `autostart` 等桌面字段并移除 `autostart_connect`，旧版直接读会丢失自启/连接偏好。
3. 被删除的桌面字段只能从上一步恢复的备份里找回。
4. v1 API 不向旧前端提供兼容承诺：**不要混用旧桌面 UI 与 v0.3.0 后端**。

### 旧命令到 v1 HTTP 接口迁移对照

旧版前端调用命令已按下表映射为 `/api/v1` 资源/动作接口（完整请求体与响应字段见 [`docs/API.md`](./docs/API.md) 与 [`docs/openapi.yaml`](./docs/openapi.yaml)）：

| 旧命令名 | 新接口 |
|---|---|
| `get_status` | `GET /api/v1/status` |
| `get_config`、`apply_config` | `GET` / `PUT` / `PATCH /api/v1/config`（脱敏返回；写必须带 `base_revision`；节点与测速链接走专用接口） |
| `start_proxy`、`stop_proxy` | `POST /api/v1/proxy/start`、`POST /api/v1/proxy/stop`（无请求体、幂等） |
| `get_logs`、`clear_logs` | `GET` / `DELETE /api/v1/logs`（`DELETE` 返回 `204` 空体，不删磁盘日志文件） |
| `resolve_nodes` | `POST /api/v1/nodes/resolve`（`domain` 可省略；零结果不清空节点库） |
| `benchmark_all` | `POST /api/v1/benchmark-runs`（异步 `202`，显式传 `only_missing` / `auto_pick` 布尔值） |
| `benchmark_one` | `POST /api/v1/nodes/benchmark`（同步等待，HTTP 200 也可能是 `status="failed"`） |
| `set_current_node` | `PUT /api/v1/nodes/current`（body `{ "ip": "...", "port": 443 }`） |
| `set_speed_url`、`remove_speed_url` | `PUT /api/v1/speed-urls/current`、`DELETE /api/v1/speed-urls?url=...`（URL 百分号编码） |
| `list_interfaces` | `GET /api/v1/interfaces` |
| `set_egress_interface` | `PATCH /api/v1/config`（`{"base_revision":N,"config":{"egress_interface":"..."}}`） |
| `reset_data` | `POST /api/v1/system/reset`（body `{"confirmation":"RESET"}`；完整保留 `[web]`，重置后引擎保持停止） |
| `check_update` | `GET /api/v1/update`（只查询 GitHub Release，不自动下载安装） |
| `open_url` | 前端用普通安全链接 `<a target="_blank" rel="noopener noreferrer">` 或用户手势内 `window.open` |
| `set_autostart`、`is_autostart_enabled`、`open_config_dir` | **已删除，无 Web 替代接口**（开机自启交给 OS 服务管理器；配置目录绝对路径不在 API 暴露） |

---

## Web 控制台、认证与 API

### Web 托管与访问方式

| 模式 | 关键配置 | 访问方式 |
|---|---|---|
| 默认同源内嵌（推荐起步） | `web.enabled=true`、`serve_static=true`、`static_dir=""` | 直接访问 `http://127.0.0.1:10110/`；`web/` 全部 ES Module 源文件编译期嵌入二进制，无构建工具，开箱即用 |
| 外部静态目录（后端托管但读磁盘目录） | `serve_static=true`、`static_dir="/srv/cloudnproxy/web"` | 后端从该目录读静态文件（防路径穿越、禁止目录列表）；改前端文件不必重编二进制 |
| 同源 HTTPS 反代 | `listen="127.0.0.1:10110"`，nginx 终结 TLS 后转发到后端（`serve_static` 可 true 也可配合外部静态目录 false） | 访问 `https://console.example.com/`，同源无需 CORS |
| 严格分离（API-only + 独立前端） | `serve_static=false`、`cors_origins=["https://console.example.com"]` | 前端独立静态包由 nginx / CDN 托管，修改其 `runtime-config.js` 的 `api_base_url` 指向 API 源 |
| 纯 headless | `web.enabled=false` | 不提供任何 HTTP/SSE 接口与静态页面，只跑 SOCKS5 代理 |

### 认证与安全机制

| 项 | 实现 |
|---|---|
| 口令存储 | **argon2id** 散列（PHC 字符串）存 `web.password_hash`，不存明文 |
| 登录令牌 | **HS256 JWT**（Bearer），默认 24 小时（`token_ttl_hours` 可调，仅影响新签发令牌），`jwt_secret` 持久化到配置，重启后未过期且未改密的令牌仍有效 |
| 首次强制改密 | 初始密码登录所得令牌带 `pwd=true`；除 `PUT /api/v1/auth/password` 外的**所有受保护端点（含 SSE `/events`）一律返回 `403 password_change_required`** |
| 改密规则与轮换 | 请求体仅 `{"new_password":"..."}`（8–128 字符，非纯数字），不要求旧密码字段（凭有效 JWT 调用）；先原子落盘新散列 + **新随机 `jwt_secret`**，再更新内存缓存并签发新令牌 |
| 暴力破解限速 | 按来源 IP 计数，连续 5 次失败触发指数退避锁定（60 秒起倍增，上限 15 分钟）；锁定期返回 **HTTP 429**（`code="rate_limited"`）并**必带 `Retry-After` 响应头**（秒），不是 401 |
| 受信代理与来源 IP | 仅当 TCP 直连对端落在 `web.trusted_proxies`（默认 `127.0.0.1/32`、`::1/128`）内才采信 `X-Forwarded-For` / `X-Real-IP`；**私网 IP 不再自动信任**；XFF 链从右向左剔除受信代理取首个非受信 IP |
| 前端令牌与存储 | 令牌存于 `localStorage`（键 `cloudnproxy.token`），不使用 Cookie，故不启用 Cookie 凭据模式；所有动态文本用 `textContent` / 转义渲染，配合严格 CSP `script-src 'self'` |
| 请求体与严格校验 | 请求体上限 **1 MiB**（超限 `413 payload_too_large`）；所有请求 DTO **拒绝未知字段**（`additionalProperties: false`），未知字段或非法 `null` 返回 `400 validation_failed` |
| 探针 | `GET /healthz` 与 `GET /readyz` 位于**源根路径**（不在 `/api/v1` 下）且公开；引擎被用户停止不影响 `/readyz` 返回 200 |

#### 退出登录与改密的边界（重要）

- **本地退出登录只清理当前浏览器**：前端退出时会通过 `AbortController.abort()` 真正中断 SSE `fetch` 流、删除 `localStorage` 中的令牌并清空内存快照，回到登录页。**服务端不维护 JWT 黑名单、不撤销已签发令牌**：若令牌在退出前已被他人复制，在剩余 TTL 内仍可使用，直到自然过期或改密。怀疑令牌泄露时应立即改密。
- **改密轮换 `jwt_secret` 使全部旧令牌立即失效**：改密成功后，本次请求携带的旧令牌、其他标签页或其他设备持有的所有未过期旧令牌都会收到 **`401 unauthorized`**。浏览器必须用改密响应 `LoginResult.token` 中的新令牌替换 `localStorage` 并重建 SSE。改密保存失败时返回 `500` 且运行中的旧密码/旧密钥保持不变（不会把用户锁在门外），改密不递增业务配置 `revision`。
- **`POST /api/v1/system/reset` 完整保留 `[web]`**：包括密码散列、JWT 密钥、监听、CORS、静态托管和当前登录状态，只把业务字段恢复默认、清空节点与内存日志并停止引擎。

### API 约定与文档

- **Base URL**：默认同源 `http://127.0.0.1:10110/api/v1`（跨源部署时由 `web/runtime-config.js` 的 `api_base_url` 指定，如 `https://api.example.com/api/v1`）。
- **鉴权**：除 `GET /auth/state`、`POST /auth/login` 与根路径 `/healthz`、`/readyz` 外，均要求请求头 `Authorization: Bearer <JWT>`。令牌无效/过期返回 `401 unauthorized`。
- **数据格式**：请求 `Content-Type: application/json`；字段一律 `snake_case`；绝对时间为 RFC 3339 UTC 字符串（未发生为 `null`）；可空响应字段始终出现并显式为 `null`；客户端**必须忽略响应中新增的未知字段**；`DELETE /logs` 成功返回 `204` 空体（不要调用 `response.json()`）。
- **错误格式**：RFC 9457 `application/problem+json`，附带稳定机器码 `code`（下划线命名，如 `config_conflict`、`benchmark_running`、`rate_limited`）。程序逻辑只判断 `status` 与 `code`，不要解析 `type` URN 或 `title`/`detail` 文案。`detail` 中绝不包含 `password_hash`、`jwt_secret`、`t5_auth` 或认证请求头。
- **契约文档**：
  - 完整端点参数、Schema、SSE 帧结构、CORS 与部署示例见 [`docs/API.md`](./docs/API.md)；
  - 字段类型、`required`、`nullable` 与路由的唯一机器可读定义见 [`docs/openapi.yaml`](./docs/openapi.yaml)；
  - 产品架构决策与迁移验收基线见根目录 [`重构文档v0.1.md`](./重构文档v0.1.md)。

#### 核心端点速查（均相对 `/api/v1`，探针除外）

| 方法与路径 | 鉴权 | 说明 |
|---|---|---|
| `GET /auth/state` | 公开 | 登录页公开状态（`username` / `version` / `api_version`） |
| `POST /auth/login` | 公开 | 登录，返回 `{token, username, must_change_password, expires_in}`；限速返回 429 |
| `PUT /auth/password` | Bearer（兼容待改密） | 修改密码并轮换 `jwt_secret`，返回新 `LoginResult` |
| `GET /status` | Bearer | 聚合状态快照（`version`、`api_version`、`engine`、`stats`、`node_count`、`resolve_domain`、`egress`、`active_benchmark_id`） |
| `GET` / `PUT` / `PATCH /config` | Bearer | 读取脱敏配置 / 全量替换（17 普通字段全必填，`t5_auth` 可省）/ 部分更新；写均需 `base_revision` |
| `POST /proxy/start`、`POST /proxy/stop` | Bearer | 幂等启停代理引擎（无请求体） |
| `GET /nodes`、`POST /nodes/resolve`、`PUT /nodes/current` | Bearer | 节点库快照 / 解析合并 / 手动选定当前节点 |
| `POST /nodes/benchmark`、`POST /benchmark-runs` | Bearer | 单节点同步测速 / 批量异步测速（`202` + `Location`） |
| `GET /benchmark-runs/latest`、`GET /benchmark-runs/{run_id}` | Bearer | 查询当前或最近一次测速任务（无记录返回 404 `benchmark_not_found`） |
| `GET /speed-urls`、`PUT /speed-urls/current`、`DELETE /speed-urls?url=...` | Bearer | 测速链接查询 / 选择或添加 / 删除 |
| `GET /interfaces` | Bearer | 重新枚举本机网卡 `{items: [...]}` |
| `GET /logs?limit=&level=&q=`、`DELETE /logs` | Bearer | 内存日志查询（包装 `{items:[...]}`）/ 清空（`204` 空体） |
| `GET /update`、`POST /system/reset` | Bearer | 查询 Release 更新 / 系统重置（需 `confirmation: "RESET"`） |
| `GET /events` | Bearer | SSE 实时事件流（`text/event-stream`） |
| `GET /healthz`、`GET /readyz`（源根） | 公开 | 进程存活探针 / 配置与认证就绪探针 |

#### 全局 `revision` 与 409 冲突

`ConfigView.revision`、`NodeList.revision`、`SpeedUrlList.revision` 是同一个全局业务配置版本，持久化为配置文件顶层的 `config_revision`。所有写同一个 `config.toml` 的路径（包括认证改密持久化）共享同一文件锁，但改密不递增业务 `revision`。

- 写配置请求体形如 `{"base_revision": 7, "config": { ... }}`。`base_revision` 与服务端当前 `revision` 不一致时返回 **`409 config_conflict`**，绝不互相覆盖。
- 客户端处理 409 `config_conflict`：保留用户当前未提交的表单输入（dirty 字段），重新 `GET /config` 对比合并后，用最新 `revision` 重新提交，不要盲目用旧快照覆盖。
- 测速期间写入业务配置返回的是 **`409 benchmark_running`**，与 `config_conflict` 不同：等待测速结束后再操作即可。
- 配置应用按「校验候选 → 备份 → 需要时停旧引擎 → 原子写文件 → 应用日志变更并启动候选引擎」执行，中途失败会回滚旧配置与旧引擎并返回 `500 apply_config_failed` / `config_save_failed`；连回滚都失败时返回 `500 rollback_failed`（可从 `/status` 的 `engine.last_error` 查看）。

### curl 调用示例

以下示例使用 bash 语法（Windows PowerShell 可换用 `curl.exe` 并将行尾 `\` 改为反引号）：

```bash
ORIGIN="http://127.0.0.1:10110"
BASE="$ORIGIN/api/v1"

# 1. 公开探针（在源根，不在 /api/v1 下）
curl -s "$ORIGIN/healthz"    # {"status":"ok"}
curl -s "$ORIGIN/readyz"     # {"status":"ready"}

# 2. 登录
curl -s -X POST "$BASE/auth/login" \
  -H "Content-Type: application/json" \
  -d '{"username":"admin","password":"<初始或当前密码>"}'
# 返回：{"token":"<JWT>","username":"admin","must_change_password":true,"expires_in":86400}

TOKEN="<上一步返回的 JWT>"

# 3. 首次强制改密（改密后旧 TOKEN 立即失效，必须换成返回的新 token）
curl -s -X PUT "$BASE/auth/password" \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"new_password":"NewPassw0rd!2026"}'
TOKEN="<改密响应里新的 token>"
AUTH=(-H "Authorization: Bearer $TOKEN")

# 4. 查询状态
curl -s "$BASE/status" "${AUTH[@]}"

# 5. 读取脱敏业务配置（不含 t5_auth 明文、password_hash、jwt_secret 或 web 段）
curl -s "$BASE/config" "${AUTH[@]}"

# 6. 部分更新配置（必须携带当前 revision 作为 base_revision）
curl -s -X PATCH "$BASE/config" \
  "${AUTH[@]}" \
  -H "Content-Type: application/json" \
  -d '{"base_revision":1,"config":{"log_level":"debug","egress_interface":"system"}}'

# 7. 手动启动代理（若启动时 auto_start=false 或手动停过）
curl -s -X POST "$BASE/proxy/start" "${AUTH[@]}"

# 8. SSE 实时事件流（curl -N 禁用输出缓冲，必须带 Bearer 头）
curl -N -H "Accept: text/event-stream" -H "Authorization: Bearer $TOKEN" "$BASE/events"
```

**`GET /api/v1/status` 响应示例**（符合 OpenAPI `StatusPayload`）：

```json
{
  "version": "0.3.0",
  "api_version": "v1",
  "engine": {
    "running": true,
    "listen_addr": "127.0.0.1:10801",
    "configured_node": "163.177.17.189:443",
    "effective_node": "163.177.17.189:443",
    "chain_addr": "",
    "tunnel_pool_size": 1,
    "last_error": null
  },
  "stats": { "up_bytes": 10240, "down_bytes": 58320, "conns": 3, "sessions": 12 },
  "node_count": 12,
  "resolve_domain": "cloudnproxy.baidu.com",
  "egress": { "target": "163.177.17.189", "interface": "Ethernet", "via_tun": false },
  "active_benchmark_id": null
}
```

**`GET /api/v1/config` 响应示例**（`ConfigView`，固定 20 个字段；注意只有 `t5_auth_configured` 布尔值，**没有任何 secret 字段**）：

```json
{
  "listen_host": "127.0.0.1",
  "listen_port": 10801,
  "allow_lan": false,
  "resolve_domain": "cloudnproxy.baidu.com",
  "auto_start": true,
  "fake_host": "cloudnproxy.baidu.com",
  "t5_auth_configured": true,
  "max_conns": 512,
  "chain_enabled": false,
  "chain_addr": "",
  "egress_interface": "",
  "connect_timeout_ms": 10000,
  "tcp_nodelay": true,
  "tunnel_pool": true,
  "auto_reconnect": true,
  "auto_switch": false,
  "log_level": "info",
  "log_file": "",
  "revision": 1,
  "configured_node": "163.177.17.189:443"
}
```

### SSE 实时事件（`GET /api/v1/events`）

- **连接方式**：请求头 `Authorization: Bearer <token>`、`Accept: text/event-stream`。浏览器端**必须用 `fetch` + `response.body.getReader()`（`ReadableStream`）**，不能用原生 `EventSource`（它无法自定义 `Authorization` 头）。**严禁把令牌放进 URL 查询参数**。
- **建流前错误**：若令牌无效、过期或处于待改密状态，服务端在建立流之前返回 `401` / `403` 的 `application/problem+json`，因此前端读流前必须先检查 `response.status` 与 `Content-Type` 是否为 `text/event-stream`。
- **帧格式**：只使用 `data:` 行（事件名在 JSON 的 `type` 字段内，不发 SSE `event:`/`id:`），每 **15 秒**发送注释行 `: keepalive` 保活：

  ```text
  data: {"type":"config-changed","payload":{"revision":9,"changed_fields":["log_level"]}}

  ```

- **事件类型**：`stats`（速率字段为 `up_bytes_per_second` / `down_bytes_per_second`）、`log`、`benchmark-started`、`benchmark-node-started`、`benchmark-progress`、`benchmark-done`、`nodes-changed`（`{items, revision}`）、`node-updated`（`{node, revision}`，按 `ip+port` 精确更新）、`status-changed`、`config-changed`（`{revision, changed_fields}`）、`resync-required`（`{reason: "lagged"}`）。不存在 `tray-*` 事件。
- **断线与恢复**：服务端有界广播队列溢出（Lagged）时先发 `resync-required`；服务端不做事件持久化或 `Last-Event-ID` 重放。前端在每次连接或重连后执行快照对齐（拉取 `status`、`config`、`nodes`、`speed-urls`、`logs?limit=200`、`benchmark-runs/latest`；任务 404 视为无记录），用单调变更序号避免旧快照覆盖请求途中到达的新事件；普通断线按 1→2→4→8→15→30 秒封顶加抖动退避重连，401 清令牌回登录页，退出登录/卸载页面时 `abort()` 连接。

---

## 部署与运行

### 命令行参数与日志

```bash
t5d -f /etc/cloudnproxy/config.toml -log info
```

| 参数 | 说明 |
|---|---|
| `-f, --file <路径>` | 配置文件路径（兼容别名 `-c` / `--config`）。省略时按平台标准 `dev.cloudnproxy.app` 目录查找；文件不存在时自动生成默认配置 |
| `-log, --log <级别>` | **标准输出**日志级别：`trace` / `debug` / `info` / `warn` / `error`，覆盖配置里的 `log_level`（不指定时用配置的 `log_level`） |
| `-h, --help` | 打印帮助并退出 |
| `-v, --version` | 打印版本并退出 |

- **日志去向互相独立**：标准输出始终输出（级别由 `-log` 或 `log_level` 决定）；文件落盘由 `log_file` 控制（留空则不写文件）。Web/API 动态修改 `log_level` / `log_file` 立即生效，无需重启引擎。文件与标准输出时间戳为 UTC。
- **优雅退出**：收到 `SIGTERM` / `SIGINT`（Windows 下 `Ctrl+C` 或 `Ctrl+Break`）时，停止接收新 HTTP 连接 → 主动结束 SSE → 停止代理引擎 → 结束后台任务退出。
- **启动失败即非零退出**：以下情况进程直接报错退出，绝不留下“代理在跑但 Web 管理面悄悄没了”的孤儿状态：TOML 损坏或 `listen`/`listen_port` 非法、默认配置写入失败、迁移备份/写回失败、认证初始化失败（如 `cors_origins` 含 `*`、`trusted_proxies` 非法 CIDR）、以及 `[web] enabled = true` 时 HTTP 端口绑定或 Web 服务启动失败。

### 部署模式

#### A. 默认同源内嵌（开箱即用）

`t5d` 默认 `web.serve_static = true`、`web.static_dir = ""`、`web.listen = "127.0.0.1:10110"`，前端 `web/runtime-config.js` 默认 `api_base_url: "/api/v1"`。浏览器与 API 同源，**不需要 CORS**，单二进制即可完成部署。

#### B. 同源 nginx HTTPS 反代（公网生产推荐）

公网只开放 nginx 的 443 端口，`t5d` 保持 `listen = "127.0.0.1:10110"`（`serve_static = true` 由 nginx 反代全部请求，或 `serve_static = false` 由 nginx 托管独立 `web` 静态包并反代 `/api/` 与探针）。TLS 在 nginx 终结，前端 `api_base_url` 保持 `"/api/v1"`，同源无 CORS。

#### C. 严格分离（API-only 后端 + 独立前端）

1. 后端配置：

   ```toml
   [web]
   enabled = true
   listen = "127.0.0.1:10110"
   serve_static = false
   static_dir = ""
   cors_origins = ["https://console.example.com"]   # 精确 Origin：协议 + 域名 + 端口完全一致，禁止 "*"
   trusted_proxies = ["127.0.0.1/32", "::1/128"]       # 若前端与后端不在同机且反代到内网，填入反代出口 IP/CIDR
   ```

   修改 `[web]` 后重启 `t5d` 生效。

2. 前端静态包使用发布产物 **`web-dist.zip`**（zip 顶层是统一的 `web/` 目录，含 `index.html`、`runtime-config.js`、`css/`、`js/` 等；也可直接打包仓库 `web/` 目录）。把它解压到静态服务器目录（例如 `unzip web-dist.zip -d /srv/cloudnproxy-web-dist/` 后，站点根指向其中的 `web/` 子目录），由外部 nginx / 静态服务器 / CDN 托管。修改解压后 `web/runtime-config.js`：

   ```js
   window.__CLOUDNPROXY_CONFIG__ = {
     api_base_url: "https://api.example.com/api/v1"
   };
   ```

   - `api_base_url` 只接受合法的 `http:` / `https:` 绝对 URL，或以单个 `/` 开头（禁止 `//` 协议相对地址）的同源相对路径前缀；末尾多余 `/` 会被规范化去掉。登录、改密、业务请求和 SSE 全部复用该基地址。
   - **`runtime-config.js` 只放 API 基地址，绝不放任何密码、JWT 或密钥。**
   - **CORS 规则**：`cors_origins` 必须与浏览器 `Origin` 的 scheme、host、port **精确匹配**（`http://console.example.com` 与 `https://console.example.com` 不相等，端口不同也不匹配；严禁配置 `*`）。允许的请求头为 `Authorization, Content-Type, Accept`，允许方法为 `GET, POST, PUT, PATCH, DELETE, OPTIONS`。`OPTIONS` 预检无需 Bearer，但也应用同一白名单（允许返回 `204`，拒绝可返回 `403`）。白名单内 Origin 的正常响应和错误响应（含 4xx/5xx）都带一致的 CORS 头与 `Vary: Origin`。
   - **CSP 与缓存**：前端站点的 Content-Security-Policy `connect-src` 必须包含 API Origin（例如 `connect-src 'self' https://api.example.com`），否则浏览器会拦截跨源请求。`index.html` 和 `runtime-config.js` 建议返回 `Cache-Control: no-store`，未带内容哈希的 JS/CSS 返回 `Cache-Control: no-cache`。
   - **CORS 不是安全措施替代品**：它只约束浏览器跨源读取，仍必须配合 Bearer 认证、HTTPS 与防火墙使用。

#### D. 显式 Headless

`[web] enabled = false`：不监听任何 Web 端口，`auto_start = true` 时纯跑 SOCKS5 代理；所有配置通过编辑 `config.toml` 维护。若希望只运行控制面稍后手动开代理，用 `enabled = true, auto_start = false`。

### ⚠️ 网络安全底线：明文 HTTP 不暴露公网与混合内容

- **`t5d` 内建 Web 服务没有 TLS**。非回环监听（如 `0.0.0.0`）直接使用**明文 HTTP**，登录密码与 Bearer 令牌在传输中不加密。公网或跨不可信网络部署时：
  1. 首选 `listen` 保持 `127.0.0.1:10110` + **nginx HTTPS 反向代理**（或 SSH 本地端口转发 `ssh -L 10110:127.0.0.1:10110 user@host` 纯本机访问）；
  2. 如确需直接绑定非回环地址，至少用防火墙 / 安全组限制来源 IP。
- **HTTPS 混合内容（Mixed Content）**：通过 `https://` 打开的页面**禁止调用 `http://` API**，浏览器会直接拦截而不发出请求。跨源部署时，`runtime-config.js` 的 `api_base_url` 必须使用 `https://`（或同源相对路径），nginx 也必须配置 HTTPS，不能只在页面 HTTPS 而后端填 `http://`。

### 反向代理（nginx）配置要点

1. **受信代理与 XFF（登录限速按真实客户端 IP 计数）**：
   - 后端只采信来自 `web.trusted_proxies` 中直连对端的 `X-Forwarded-For` / `X-Real-IP`。默认只含 `127.0.0.1` 与 `::1`；同机 nginx 默认即受信。若 nginx 在另一台机器，需要把它的出口 IP/CIDR 加进 `trusted_proxies`（重启生效）。
   - **单层 nginx 直连公网客户端（推荐最防伪造）**：直接**覆盖**客户端自带的转发头：

     ```nginx
     proxy_set_header X-Real-IP $remote_addr;
     proxy_set_header X-Forwarded-For $remote_addr;   # 覆盖，而不是追加客户端伪造的 XFF 前缀
     ```

   - **nginx 前面还有可信 CDN / 前置代理**：才使用追加形式 `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`（它会保留客户端原始 XFF 并在右侧追加 `$remote_addr`），同时必须把链路中**每一跳受信代理的 IP/CIDR 都加入 `trusted_proxies`**。后端解析 XFF 时**从右向左剔除受信代理**，因此只要中间每一跳都在白名单内，左侧伪造的 XFF 前缀就不会被采信；切勿把未受信中间代理留在链路上又使用追加模式。
   - 若不配置或覆写错误，所有请求的后端来源 IP 都可能变成 `127.0.0.1`，导致一人触发登录限速影响所有用户，或伪造头绕过限速。

2. **SSE 必须 HTTP/1.1、关闭缓冲、清空 `Connection` 并留足读取超时**：
   - 后端每 15 秒发一次 `: keepalive` 注释行；`proxy_read_timeout` 必须明显大于 15 秒（示例 3600s）。
   - 单节点同步测速（`POST /api/v1/nodes/benchmark`，最长可达约 30s 下载上限加握手）与域名解析耗时较长，普通 `/api/` location 的 `proxy_read_timeout` 建议设 `300s` 而非默认 60s。
   - 请求体上限后端为 1 MiB；nginx `client_max_body_size` 建议设 `2m`（让超限请求到达后端并拿到标准 JSON Problem 413，而不是 nginx HTML 413 页）。

**完整示例（同源 HTTPS：nginx 托管外部 `web` 静态包 + 反代 API/SSE）**：

将 `t5d` 的 `[web]` 设为 `listen = "127.0.0.1:10110"`、`serve_static = false`（或保持 `true` 仅让 nginx 把静态请求也反代给后端，见示例末尾说明）。把 `web-dist.zip` 直接解压到 `/srv/cloudnproxy/`：`unzip -o web-dist.zip -d /srv/cloudnproxy/`（压缩包顶层就是 `web/` 目录，解压后路径恰为 `/srv/cloudnproxy/web/index.html`）。

```nginx
server {
    listen 80;
    listen [::]:80;
    server_name console.example.com;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl http2;
    listen [::]:443 ssl http2;
    server_name console.example.com;

    ssl_certificate     /etc/nginx/ssl/console.example.com.crt;
    ssl_certificate_key /etc/nginx/ssl/console.example.com.key;
    ssl_protocols       TLSv1.2 TLSv1.3;

    root /srv/cloudnproxy/web;
    index index.html;
    autoindex off;
    client_max_body_size 2m;

    add_header X-Content-Type-Options "nosniff" always;
    add_header X-Frame-Options "DENY" always;
    add_header Referrer-Policy "no-referrer" always;
    add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self'" always;

    # SSE 专用 location：放在 /api/ 之前（更长前缀优先匹配）
    location /api/v1/events {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header Authorization $http_authorization;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;   # 单层 nginx 直接覆盖；多跳可信链路才用 $proxy_add_x_forwarded_for 并配 trusted_proxies
        proxy_set_header X-Forwarded-Proto $scheme;

        proxy_buffering off;                             # SSE 必须关闭缓冲
        proxy_cache off;
        gzip off;                                        # 避免 gzip 缓冲流帧
        proxy_read_timeout 3600s;                        # 必须大于 15s keepalive
        proxy_send_timeout 3600s;
        chunked_transfer_encoding on;
        proxy_intercept_errors off;                      # 透传后端 401/403 Problem JSON
    }

    location /api/ {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header Authorization $http_authorization;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;

        proxy_buffering off;                             # 普通接口也可关闭缓冲，保持实时
        proxy_read_timeout 300s;                         # 兼容单节点同步测速与域名解析耗时
        proxy_send_timeout 300s;
        proxy_intercept_errors off;
    }

    location = /healthz {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
    }

    location = /readyz {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
    }

    location = /index.html {
        add_header Cache-Control "no-store" always;
        add_header X-Content-Type-Options "nosniff" always;
        add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self'" always;
    }

    location = /runtime-config.js {
        add_header Cache-Control "no-store" always;
        add_header X-Content-Type-Options "nosniff" always;
    }

    location / {
        try_files $uri $uri/ /index.html;
        add_header Cache-Control "no-cache" always;
        add_header X-Content-Type-Options "nosniff" always;
        add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self'" always;
    }

    location ~ /\. {
        deny all;
    }
}
```

> **想由 `t5d` 直接托管内嵌页面（`serve_static = true`）**：去掉 `root` 和下面的静态 `location = /...`、`location /` 静态规则，改为 `location / { proxy_pass http://127.0.0.1:10110; proxy_http_version 1.1; proxy_set_header Connection ""; proxy_set_header Host $host; proxy_set_header X-Forwarded-For $remote_addr; }` 即可（`location /api/v1/events` 保持原样）。
>
> **严格跨源分离时的 nginx 差异**：后端机 nginx 只保留 `/api/`、`/api/v1/events` 和探针的 `proxy_pass` 规则；前端机 nginx 托管 `web/` 静态文件，并在 CSP 中把 `connect-src 'self'` 改为 `connect-src 'self' https://api.example.com`，同时在 `runtime-config.js` 写入完整 `https://api.example.com/api/v1`。跨源完整配置范例见 [`docs/API.md`](./docs/API.md) 第 11.3 节。

### Linux systemd 部署示例与权限

安装二进制并准备配置（以 `/usr/local/bin/t5d` 为例，Alpine 用 `t5d-musl` 重命名或软链为 `t5d`）：

```bash
sudo install -m 0755 ./t5d /usr/local/bin/t5d
sudo mkdir -p /etc/cloudnproxy
sudo chmod 700 /etc/cloudnproxy
# 若目录由非 root 服务账户 cloudnproxy 读写：sudo chown cloudnproxy:cloudnproxy /etc/cloudnproxy
# 先手动运行一次生成默认配置并记录初始密码（或预先写好 config.toml），再把文件权限设为 0600：
sudo chmod 600 /etc/cloudnproxy/config.toml
```

`/etc/systemd/system/cloudnproxy.service`：

```ini
[Unit]
Description=CloudNProxy t5d daemon (SOCKS5 + Web console)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=cloudnproxy
Group=cloudnproxy
ExecStart=/usr/local/bin/t5d -f /etc/cloudnproxy/config.toml -log info
ExecStop=/bin/kill -TERM $MAINPID
KillSignal=SIGTERM
TimeoutStopSec=30s
Restart=on-failure
RestartSec=3s

# 若出站需要绑定物理网卡（SO_BINDTODEVICE），无特权账户需要 root 或 CAP_NET_RAW：
# 方式一：授予 CAP_NET_RAW（取消下面两行注释）
# AmbientCapabilities=CAP_NET_RAW
# CapabilityBoundingSet=CAP_NET_RAW
# 方式二：User=root（或不用非特权账户时默认 root）

[Install]
WantedBy=multi-user.target
```

启动与开机自启：

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now cloudnproxy
sudo journalctl -u cloudnproxy -b -f   # 首次启动在这里看 stderr 打印的“初始密码：...”
```

**Linux 出站网卡权限取舍**：

- `SO_BINDTODEVICE` 需要 **root 或 `CAP_NET_RAW`**。服务以普通用户（如上面的 `cloudnproxy`）运行且未授予能力时，`egress_interface = ""`（自动选物理网卡）或具体网卡名都会因无权限而绑定失败。
- 无特权部署请把 `egress_interface` 设为 **`"system"`**（在配置文件修改，或登录后通过 `PATCH /api/v1/config` 修改）：此时不调用 `SO_BINDTODEVICE`，跟随系统路由表，但**流量可能经过本机 TUN / VPN 接口**，概览页与日志会提示 `via_tun`，测速结果也可能因此失真。

### Windows 部署（保留 `t5d.exe` 后端）

Windows 原生支持 `t5d.exe`，不需要 WebView2、不需要安装图形库。

**自动配置（cmd）**：Windows 一体包根目录提供 `auto-config.cmd`。把 `t5d.exe`、`web/` 和 `auto-config.cmd` 放在同一目录，双击或在 cmd 中运行：

```cmd
auto-config.cmd
```

首次运行会在脚本同目录生成最小 `config.toml`（`config_revision = 1`、`auto_start = true`、`[web] enabled = true` / `listen = "127.0.0.1:10110"`），然后前台启动 `t5d.exe`；已有 `config.toml` 不会被覆盖。`auto-config.cmd --no-start` 只生成配置、不启动，`auto-config.cmd <config.toml 路径>` 可指定配置文件位置。

在 `auto-config.cmd` 前台运行时按 Ctrl+C，cmd.exe 会显示 `Terminate batch job (Y/N)?`。这是 Windows 对批处理的固有提示：`t5d.exe` 已收到控制事件并正常退出，不会残留进程；选 `N` 可让脚本打印退出码，选 `Y` 会由 cmd 强制结束批处理（退出码 255）。非交互场景请直接用 `t5d.exe -f config.toml -log info` 前台运行，或改用 PowerShell 直接启动。

**手动前台运行**（PowerShell）：

```powershell
New-Item -ItemType Directory -Force -Path C:\cloudnproxy | Out-Null
Copy-Item .\t5d.exe C:\cloudnproxy\t5d.exe
& C:\cloudnproxy\t5d.exe -f C:\cloudnproxy\config.toml -log info
# 首次启动在控制台 stderr 打印初始密码，用 Ctrl+C 优雅停止
```

**Windows 任务计划程序实现开机自启**：

1. 先按上面手动运行一次，生成 `C:\cloudnproxy\config.toml` 并记下初始密码（也可随后改密）；
2. 以管理员身份在 **PowerShell** 中创建开机任务（显式指定 `-f`，避免 `SYSTEM` 账户把配置写到自己的 systemprofile 目录）：

```powershell
schtasks /Create /TN "CloudNProxy-t5d" /SC ONSTART /RU SYSTEM /RL HIGHEST /F `
  /TR '"C:\cloudnproxy\t5d.exe" -f "C:\cloudnproxy\config.toml"'

# 立即启动任务 / 查询状态 / 删除任务：
schtasks /Run /TN "CloudNProxy-t5d"
schtasks /Query /TN "CloudNProxy-t5d" /V /FO LIST
# schtasks /Delete /TN "CloudNProxy-t5d" /F
```

也可以在图形界面「任务计划程序」中新建任务：触发器选「启动时」，操作选「启动程序」填 `C:\cloudnproxy\t5d.exe`、参数填 `-f C:\cloudnproxy\config.toml`，并把「起始于」设为 `C:\cloudnproxy`。注意把配置目录 ACL 限制为仅 Administrators / SYSTEM 可读（内含 `jwt_secret` 与 `password_hash`）。进程内是否自动开启 SOCKS5 由 `auto_start` 控制，与任务计划是否随系统启动相互独立。

---

## 获取可执行文件与发行版文件说明

### 发布产物与 CI 流水线

GitHub Actions 工作流（`.github/workflows/build.yml`）中，验证与冒烟在每次 main 推送、PR、`v*` tag 或手动触发时执行；打包在 `v*` tag 或手动触发时执行；**只有打 `v*` tag（如 `v0.3.0`）才会自动创建 Release 并上传全部 6 个资产**。这 6 个发行文件为：

| 发行文件 | 平台 / 形态 | 内容与压缩包结构 |
|---|---|---|
| `t5d.exe` | Windows x64 裸二进制 | 纯 Rust 后端可执行文件，内嵌 Web 控制台，**不依赖 WebView / Tauri** |
| `t5d` | Linux x64（glibc）裸二进制 | 在 `ubuntu-22.04` 构建的动态链接二进制，内嵌 Web 控制台 |
| `t5d-musl` | Linux x64（musl）裸二进制 | 静态链接 musl（static-pie）二进制，零动态依赖 |
| `web-dist.zip` | 跨平台纯静态前端包 | **zip 顶层是 `web/` 目录**（含 `index.html`、`runtime-config.js`、`css/`、`js/`），用于严格分离模式由外部 nginx / CDN 托管 |
| `t5d-windows-x64.zip` | Windows 一体包（zip） | zip 根目录下为 `t5d.exe` + 旁边的 `web/` 目录；适合需要外部 `static_dir` 或备查前端源码的一体分发 |
| `t5d-linux-x64.zip` | Linux 一体包（zip） | zip 根目录下为 `t5d` + 旁边的 `web/` 目录（用法同上；纯内嵌托管不需要解压 `web/`） |

v0.3.0 **不再产出** NSIS 安装包（`*-setup.exe`）、`.AppImage`、`.deb` GUI 包，也**不再产出或提供**桌面程序 `cloudnproxy` / `cloudnproxy.exe`。去掉了 WebKit / GTK 运行时打包后，发行物从几十 MB 的图形包缩减为约几 MB 的单一后端二进制（纯 Web 前端只有几十 KB 文本源码，内嵌后几乎不增加体积负担）。

> 获取渠道：到仓库 GitHub Releases 下载对应 tag 的资产；也可在 Actions 构建记录中下载对应 artifact：`daemon-windows-x64`（`t5d.exe`）、`daemon-linux-x64`（`t5d`）、`t5d-musl`、`web-dist`（`web-dist.zip`）、`t5d-windows-x64-bundle` 与 `t5d-linux-x64-bundle`（一体 zip）。

### 怎么选

| 你的场景 | 选它 | 原因 |
|---|---|---|
| Windows 本机或 Windows 服务器 | **`t5d.exe`**（或一体包 `t5d-windows-x64.zip`） | 原生 Windows 后端，命令行 + 浏览器控制台，可配任务计划开机自启；默认内嵌托管无需解压 `web/` |
| Debian / Ubuntu / Fedora 等 glibc 较新的 Linux | **`t5d`**（或一体包 `t5d-linux-x64.zip`） | 直接使用系统 glibc 与 NSS；CI 构建基于 `ubuntu-22.04`（glibc 2.35），过老的 glibc 请改用 musl 版 |
| Alpine / BusyBox / 容器 / 老发行版（glibc 低于构建要求） | **`t5d-musl`** | 一个文件拷过去就能跑，不依赖目标机 glibc 版本 |
| 只想用 API、前端单独部署在另一台机器或 CDN | `t5d` / `t5d.exe`（或 `t5d-musl`）+ **`web-dist.zip`** | 后端设 `serve_static = false`，前端解压独立托管并用 `runtime-config.js` 指向后端 |
| 完全不需要 Web 管理界面 | 任一 `t5d` 二进制 | 配置 `web.enabled = false` 进入 headless 模式 |

### `t5d` 与 `t5d-musl` 的区别

两者是**同一个程序的两种编译方式**，功能、命令行参数、配置文件、Web 界面和 API 完全一致，区别只在链接方式：

| 对比项 | `t5d`（动态链接 gnu/glibc） | `t5d-musl`（静态链接 musl） |
|---|---|---|
| `ldd` / 依赖检查 | 依赖 `libc.so.6` 等系统动态库（`ldd` 列出） | 零 `NEEDED` 动态依赖，`file` / `ldd` 显示静态链接（static-pie） |
| 能否跑在 Alpine / BusyBox | ✗（musl 与 glibc ABI 不兼容） | ✓（CI 会在真实 Alpine 容器中启动实测） |
| 能否跑在很老的 glibc 发行版 | 可能报 `GLIBC_2.xx not found`（取决于构建机 glibc 版本） | ✓ 可运行 |
| DNS 行为 | 走 glibc NSS，完整支持系统查找链（nsswitch.conf） | musl 自带 resolver，只读 `/etc/resolv.conf` 等基础配置（本项目节点解析以多源 DoH + ECS 为主，影响很小） |

---

## 自行编译与开发

### 编译环境依赖

| 平台 / 目标 | 依赖 |
|---|---|
| Windows（`t5d.exe`） | Rust stable（MSVC toolchain）+ Visual Studio 2022 Build Tools（C++ 构建工具）；**不需要 WebView2 / Tauri / npm 全局 CLI** |
| Linux（`t5d`） | `build-essential`（gcc 等 C 编译工具，供 `ring`/`argon2` 构建脚本使用）+ Rust stable；TLS 使用 rustls，**不依赖系统 OpenSSL 开发包，也不需要 WebKit/GTK** |
| Linux 静态 musl（`t5d-musl`） | Rust target `x86_64-unknown-linux-musl` + `musl-tools` `cmake` `nasm` `perl`（`ring` 汇编/C 代码交叉编译需要） |

### 构建命令

```bash
# 常规 release 构建（Windows 产出 target/release/t5d.exe，Linux 产出 target/release/t5d）
cargo build --release -p t5-daemon
./target/release/t5d -h

# 静态 musl 版本（Linux）
rustup target add x86_64-unknown-linux-musl
# Ubuntu / Debian 若尚未装 musl 工具链（需本机已配置 apt 权限时自行准备）：
# sudo apt install musl-tools cmake nasm perl
cargo build --release --target x86_64-unknown-linux-musl -p t5-daemon
# 产物位于 target/x86_64-unknown-linux-musl/release/t5d，发布时重命名为 t5d-musl
cp target/x86_64-unknown-linux-musl/release/t5d t5d-musl
```

修改了 `web/` 源码后要让内嵌版本生效，需要**重新执行 `cargo build --release -p t5-daemon`**（内嵌静态资源通过 Rust `include_str!` 编译进二进制）。

### 前端开发与调试（不要直接用 `file://` 打开）

`web/` 是纯静态 ES Modules 源码，发布文件就是源文件本身，无打包器。但浏览器对 `file://` 页面加载 `type="module"` 脚本和跨源 `fetch` 有严格安全限制，**不要用 `file://` 直接双击打开 `index.html`**。正确做法：

1. **启动 `t5d` 后端**（例如 `cargo run -p t5-daemon -- -f /tmp/cnp-dev.toml -log debug`）。
2. **开发方式一（跨源开发，推荐体验真实 CORS）**：用任意静态 HTTP 服务器托管 `web/` 目录，例如：
   - Python：`python3 -m http.server 8080 --directory web`
   - Node：用本机已有的任意静态服务器把 `web` 目录暴露到 `http://127.0.0.1:8080`
3. 编辑 `web/runtime-config.js`（或静态服务器副本中的同名文件）指向后端 API：

   ```js
   window.__CLOUDNPROXY_CONFIG__ = {
     api_base_url: "http://127.0.0.1:10110/api/v1"
   };
   ```

4. 在后端配置文件 `[web]` 中精确放行开发前端源并**重启 `t5d`**：

   ```toml
   [web]
   enabled = true
   listen = "127.0.0.1:10110"
   cors_origins = ["http://127.0.0.1:8080"]   # 必须和浏览器地址栏里的源（含端口）完全一致
   ```

   注意跨源时页面地址若用 `http://localhost:8080` 而白名单写 `http://127.0.0.1:8080` 也是不匹配的。

5. **开发方式二（不折腾 CORS，也免每次重编二进制）**：让 `t5d` 从磁盘读静态文件 —— 配置 `serve_static = true`、`static_dir = "E:/code/sdise/cloudnproxy/web"`（填你本机 `web/` 的绝对路径）并重启一次 `t5d`，保持默认 `runtime-config.js` 的 `api_base_url = "/api/v1"` 同源访问 `http://127.0.0.1:10110/`。之后修改 `web/js/*` 刷新页面即可生效（`index.html` 与 `runtime-config.js` 为 `no-store`，其它 JS/CSS 为 `no-cache`，刷新会重新验证）。

### 测试命令

本地验证覆盖后端单元/路由集成测试、前端单元测试与全部 ES Module 语法检查：

```bash
# Rust 后端测试
cargo test -p t5-core --lib
cargo test -p t5-api
cargo test -p t5-daemon

# 前端测试（Node 内置 test runner，无第三方依赖）
node --test web/tests/*.test.mjs

# 所有前端 JS 模块语法检查（node --check）
# Linux / macOS / Git Bash：
find web -name '*.js' -print0 | xargs -0 -n1 node --check
```

Windows PowerShell 下逐文件执行 `node --check`：

```powershell
Get-ChildItem -Recurse -Path web -Filter *.js | ForEach-Object { node --check $_.FullName; if ($LASTEXITCODE -ne 0) { throw "语法错误: $($_.FullName)" } }
```

### CI 覆盖说明

CI（`.github/workflows/build.yml`，辅助脚本在 `.github/scripts/`）已完全移除 Tauri CLI、WebKit/GTK 依赖与 GUI smoke / GUI 打包，围绕纯 Web 与 `/api/v1` 契约执行以下门禁：

- **触发与依赖关系**：`check`（编译检查、契约与单元测试）、`smoke`（Linux 冒烟）、`smoke-windows`（Windows 冒烟）在 main 推送、PR、`v*` tag 和手动触发时运行；`build`（Windows/Linux 打包）与 `musl` 打包只在 `v*` tag 或手动触发时运行，且须通过 `check` 与冒烟门禁；`release` 只在 `v*` tag 触发。
- **`check` 自动化测试与契约验证**：
  - `cargo test -p t5-core --lib`、`cargo test -p t5-api`、`cargo test -p t5-daemon`（路由级集成测试覆盖登录/强制改密/429、改密轮换 `jwt_secret` 旧令牌失效、受信代理与伪造 XFF 边界、`ConfigView` 脱敏与**敏感字段递归检查**、`base_revision` 409 冲突、并发持久化锁、失败回滚、`system/reset` 保留 `[web]`、旧配置迁移备份与 `auto_start` 规则、CORS 预检、SSE keepalive 与 `resync-required`、测速互斥与任务快照等）；
  - `cargo check --workspace --all-targets`；
  - 对 `web/` 下所有 `.js` 执行 `node --check`，并运行 `node --test web/tests/*.test.mjs`；
  - 运行 `python .github/scripts/verify_openapi.py` 校验 `docs/openapi.yaml` 契约与实现路由的一致性。
  - 说明：[`重构文档v0.1.md`](./重构文档v0.1.md) §11.2 列出的浏览器自动化 E2E（多标签页、跨源 E2E、dirty 表单合并等）属于重构基线规划的扩展门禁，当前工作流主要以后端路由测试、前端 Node 测试与真实进程冒烟为主。
- **真实守护进程端到端冒烟**：
  - Linux（`.github/scripts/smoke-linux.sh`）实际启动 release `t5d`，验证 `/healthz` 与 `/readyz` 公开可访问、静态 `/` 与 `/runtime-config.js` 200、未认证访问 `/api/v1/status` 返回 401 `application/problem+json`、日志初始密码登录后 `must_change_password=true`、未改密访问业务接口返回 403 `password_change_required`、改密后旧 token 401 新 token 200、`/config` 不含敏感键或秘密值、代理幂等 stop/start 不影响 readiness、`PATCH/PUT` 递增 `revision` 且过期版本返回 409 `config_conflict`、本地测速运行中并发测速返回 409 `benchmark_running`、SSE 收到事件帧/keepalive、**Web 端口冲突时第二实例快速非零退出且原实例保持就绪**，最后验证 `SIGTERM` 优雅退出。
  - Windows（`.github/scripts/smoke-windows.ps1`）真实构建并启动 **`t5d.exe`**，验证健康检查与代理端口监听、静态资源可访问、登录/强制改密/旧 token 401 新 token 200、Web 端口占用时第二实例快速非零退出与进程正常停止。
- **musl 静态与 Alpine 容器回归**：musl 构建后同时用 `ldd` 与 `readelf -d` 检查**零 `NEEDED` 动态依赖**，再在真实 **`alpine:latest` 容器**中以 `egress_interface = "system"` 启动静态二进制，实测 `/healthz`、`/api/v1/auth/state` 与内嵌静态首页 `/` 可访问（零图形库、零系统动态库依赖）。
- **发布矩阵**：Release 只上传 `t5d.exe`、`t5d`、`t5d-musl`、`web-dist.zip` 及两个平台一体 zip（`t5d-windows-x64.zip`、`t5d-linux-x64.zip`），绝不打包或推荐下载桌面安装包。

### 项目结构

```text
cloudnproxy/
├── Cargo.toml                       # workspace（version = 0.3.0，release panic="abort"）
├── crates/
│   ├── t5-core/                     # 配置与迁移、引擎、测速、解析、隧道池、事件、Controller；不含 HTTP/UI
│   │   └── src/{config,logbuf,stats,socks5,outbound,engine,resolver,bench,
│   │            tunnel_pool,temp_proxy,netinfo,events,control,...}.rs
│   ├── t5-api/                      # 版本化 HTTP API：DTO、REST、argon2/JWT 认证、CORS、SSE、静态托管（内嵌 web/）
│   │   └── src/{lib,server,routes,routes_core,auth,dto,error,cors,sse,static_files,trusted_proxy,...}.rs
│   └── t5-daemon/                   # t5d：CLI、配置迁移入口、生命周期组装、探针与信号优雅退出
│       └── src/main.rs
├── web/                             # 纯静态前端（ES Modules，源文件即发布文件，同时被内嵌到二进制）
│   ├── index.html
│   ├── runtime-config.js            # 只配置 api_base_url，不含任何密钥
│   ├── css/style.css
│   ├── js/
│   │   ├── api.js                   # 唯一 HTTP 出口（Bearer、Problem Details、超时、错误码）
│   │   ├── events.js                # 唯一 SSE 出口（fetch + ReadableStream、退避重连、AbortController）
│   │   ├── sync.js                  # 快照对齐与失效资源刷新（防旧快照覆盖新事件）
│   │   ├── state.js                 # 页面快照/表单状态（非业务真相来源）
│   │   ├── core.js、util.js、main.js
│   │   └── views/                   # overview / nodes / connection / logs / settings
│   └── tests/                       # node --test 测试（*.test.mjs）
├── docs/
│   ├── openapi.yaml                 # 唯一机器可读 HTTP / SSE Schema 与路由契约
│   └── API.md                       # 认证、部署、nginx、迁移、SSE 与 curl 指南
├── scripts/
│   └── bench/                       # 性能压测工具（假 T5 节点 + 压测客户端 + 双平台采样器）
├── .github/
│   ├── workflows/build.yml          # CI 验证、冒烟、musl 与发布矩阵
│   └── scripts/                     # verify_openapi.py、smoke-linux.sh、smoke-windows.ps1
├── 重构文档v0.1.md                  # 前后端分离实施基线（正文 v1.0）
└── README.md                        # 本文件
```

---

## 性能测试

> 以下为引擎在回环隔离环境下历史实测的压测数据（被测版本为 v0.2.1 的 `t5d`）。v0.3.0 重构只改动控制面、配置生命周期与 Web 前端，**未修改 SOCKS5 数据面、T5 CONNECT、隧道池和转发算法**，因此这些引擎能力与资源模型结论依然适用。测试脚本位于 [`scripts/bench/`](./scripts/bench/README.md)，可自行复测。

### 测试环境

| 项 | 值 |
|---|---|
| CPU | Intel Xeon E5-2680 v4 @ 2.40GHz ×2（**28 逻辑核心**） |
| 内存 | 32 GB |
| 系统 | Windows 11 专业版（10.0.26200） |
| 被测版本 | `t5d` v0.2.1（数据面引擎未变） |

### 测试方法

**用本地假 T5 节点隔离外网**。压测不依赖真实 T5 节点的可用性与带宽 —— 那两者都会成为瓶颈，测出来的就不是引擎本身的开销了。因此本地起一个假节点，它对 `CONNECT` 的响应与真实节点一致（回 `200 Connection Established`），之后按指定速率向引擎灌数据：

```text
压测客户端 ──SOCKS5──► t5d 引擎 ──CONNECT──► 假 T5 节点（127.0.0.1）
   并发连接              被测对象              持续下发数据
```

三个场景各跑 **60 秒**，丢弃前 3 秒预热，**每 500 ms 采样一次**（共 111 个采样点）。CPU 用进程的**累计 CPU 时间差分**计算，比瞬时读数稳定：

```text
cpuPercent = ΔCPU时间 / Δ墙钟时间 / 逻辑核心数 × 100
```

配置上关闭了隧道池与自动重连，避免预建连接干扰测量；日志级别设为 `warn`。

### 三个场景

| 场景 | 并发连接 | 每连接行为 | 实测吞吐 |
|---|---|---|---|
| **A 高并发** | **500** | 建连后空闲，每 5 秒一个字节的心跳 | ≈ 0（仅心跳） |
| **B 大流量** | 8 | 尽力接收下行，不限速 | **12.6 Gbps**（94.5 GB / 60 s） |
| **C 高并发 + 大流量** | **300** | 每连接限速 500 KB/s | **2.3 Gbps**（17.2 GB / 60 s） |

### 内存占用

```mermaid
xychart-beta
    title "内存占用（工作集，MB）"
    x-axis "时间 (秒)" [3, 6, 9, 12, 15, 18, 22, 25, 28, 31, 34, 37, 40, 43, 46, 49, 52, 55, 59]
    y-axis "工作集 (MB)" 0 --> 45
    line [40.8, 40.8, 40.8, 40.8, 40.8, 40.8, 40.8, 40.8, 40.7, 40.7, 40.7, 40.7, 40.7, 40.7, 40.7, 40.7, 40.7, 40.7, 40.7]
    line [8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0]
    line [27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6, 27.6]
```

> 自上而下三条线依次是 **A（500 连接）/ C（300 连接）/ B（8 连接）**。Mermaid 的 `xychart` 不支持图例，三个场景的采样时刻有 ±2 秒浮动，横轴以场景 A 的实际时刻标注。

### CPU 占用

```mermaid
xychart-beta
    title "CPU 占用（占全部 28 逻辑核心的百分比）"
    x-axis "时间 (秒)" [3, 6, 9, 12, 15, 18, 22, 25, 28, 31, 34, 37, 40, 43, 46, 49, 52, 55, 59]
    y-axis "CPU (%)" 0 --> 6
    line [0, 0, 0, 1.4, 0, 0, 0, 0, 0, 0, 0, 0.43, 0, 0, 0, 0, 0, 0, 0]
    line [3.0, 3.06, 2.46, 3.11, 3.06, 2.15, 3.9, 2.52, 3.06, 2.25, 3.17, 4.63, 3.54, 3.43, 3.57, 3.57, 4.77, 3.33, 3.5]
    line [0.86, 2.04, 1.18, 0.75, 0.44, 0.88, 1.42, 0.44, 0.86, 0.32, 2.36, 1.18, 0.32, 0.44, 1.2, 1.42, 1.23, 0.55, 0.66]
```

> 自上而下：**B（大流量）/ C（高并发+大流量）/ A（高并发）**。

### 结果汇总

| 场景 | 并发 | 吞吐 | 工作集 均值 / 峰值 | 私有内存 均值 / 峰值 | CPU 均值 / 峰值 | 线程数 |
|---|---|---|---|---|---|---|
| **A 高并发** | 500 | ≈ 0 | 40.75 / **40.79 MB** | 36.32 / 36.41 MB | 0.04% / 1.40% | 34 |
| **B 大流量** | 8 | 12.6 Gbps | 7.97 / **8.00 MB** | 3.49 / 3.59 MB | 3.28% / 4.77% | 34 |
| **C 高并发+大流量** | 300 | 2.3 Gbps | 27.57 / **27.61 MB** | 23.11 / 23.21 MB | 0.93% / 2.68% | 34 |

### 结论

**① 内存随并发线性增长，每连接约 67 KB。**

| 对比 | 连接差 | 内存差 | 每连接 |
|---|---|---|---|
| A vs B | 500 − 8 = 492 | 40.75 − 7.97 = 32.78 MB | **66.6 KB** |
| C vs B | 300 − 8 = 292 | 27.57 − 7.97 = 19.60 MB | **67.1 KB** |

两种组合独立算出的系数几乎相同，说明这就是稳定的缓冲区开销。按此推算：**1000 连接约 74 MB，5000 连接约 335 MB**。

**② 内存曲线完全平坦，无泄漏迹象。** 三个场景的峰值与均值之差都在 0.1 MB 以内（如 A：40.75 vs 40.79），60 秒内没有任何单调上升趋势。因为测的是稳态 —— 连接建好后一直保持，不存在"涨了又落"的锯齿。

**③ 线程数恒为 34，与并发量无关。** 这是最关键的一条：**500 连接和 8 连接用的线程数完全相同**。证明引擎是异步事件驱动模型，而不是"每连接一个线程"—— 后者在 500 连接下会消耗 500 个线程栈（按默认 1 MB 计约 500 MB）。1000 连接也是 34 个线程。

**④ CPU 开销与吞吐相关，与连接数关系不大。**

| 场景 | 吞吐 | CPU | 折算单核吞吐 |
|---|---|---|---|
| B | 12.6 Gbps | 3.28% × 28 = 0.92 核 | **13.7 Gbps / 核** |
| C | 2.3 Gbps | 0.93% × 28 = 0.26 核 | 8.8 Gbps / 核 |
| A | ≈ 0 | 0.04% × 28 = 0.011 核 | — |

B 的效率高于 C，因为 C 的连接数多 37 倍，每条连接的协议处理与调度成本被摊薄得更少。而 A 说明**空闲连接几乎不消耗 CPU** —— 500 条连接挂着一分钟，CPU 占用 0.04%。

### ⚠️ 如何解读这组数据

**这是引擎自身的能力上限，不是实际使用时的占用。** 回环网络没有带宽限制，所以 B 场景才能压出 12.6 Gbps。而真实 T5 节点的实测速度只有 **~128 Mbps**（见上文节点选型参考）—— 相差约 **100 倍**。

把数据换算到实际带宽下：

| 指标 | 本测试（12.6 Gbps） | 实际使用（128 Mbps） |
|---|---|---|
| CPU | 3.28% | ≈ **0.03%** |
| 内存（500 连接） | 40.75 MB | 40.75 MB（与带宽无关） |

也就是说：**实际使用时 CPU 基本可以忽略，内存才是唯一需要关注的资源**，而它只取决于并发连接数（每连接 67 KB）。

> 测试脚本已收录在 [`scripts/bench/`](./scripts/bench/README.md)，含假 T5 节点、压测客户端与两个平台的采样器，可复现上述数据。

---

## 已知限制

| 项 | 说明 |
|---|---|
| Web 新配置默认开启但仅回环 | **新建**配置默认 `web.enabled=true`、`listen="127.0.0.1:10110"`；本机浏览器直接可用，远程访问需自行改监听（配合防火墙）或配置 HTTPS 反代。**旧配置**缺 `[web]` 时迁移为 `enabled=false`，不会自动开启管理面 |
| 无内建 TLS | `t5d` 自身只提供明文 HTTP；非回环或公网/跨不可信网络访问必须套 HTTPS 反向代理，切勿把明文管理面直接暴露公网 |
| SOCKS5 无入站认证且仅 TCP | SOCKS5 握手不校验凭据，仅支持 `CONNECT`（不支持 `UDP ASSOCIATE`，QUIC/UDP 流量不可代理）。`allow_lan=true` 会开放给局域网所有机器；控制台 JWT 登录**不会**给 SOCKS5 加上认证 |
| 测速取消不支持 | 无取消接口；关闭浏览器标签页、刷新页面或中断客户端 `fetch` **都不会取消服务端测速任务**。单/批量测速共享互斥，运行中冲突操作返回 `409 benchmark_running` |
| 测速任务历史只在进程内存 | 只保留当前或最近一次 `BenchmarkRun`；进程重启（或 `panic="abort"` 异常中止）后任务记录消失，查询返回 `404 benchmark_not_found`。已完成节点的测速分数已持久化到 `config.toml` 不受影响 |
| SSE 无事件重放 | 不支持 `Last-Event-ID` 补帧或事件持久化；丢帧通过 `resync-required` 与重连后的 REST 快照对齐恢复，SSE 断流期间前端不能当作实时状态仍然准确 |
| 本地退出不撤销服务端令牌 | 退出登录只清当前浏览器 `localStorage` 与内存状态；已泄露的令牌在剩余 TTL 内仍有效，除非改密轮换 `jwt_secret` |
| 单用户、无角色权限与多实例 | 只有一个管理账号（`web.username`），不支持多用户、RBAC、集群或外部数据库；`[web]` 不可通过 API 在线修改 |
| 更新检查只查不装 | `GET /api/v1/update` 只查询 GitHub Release 版本信息，不会自动下载或替换二进制；更新链接用安全外链打开 |
| 停止代理与存量隧道 | 停止代理/停止监听会关闭入站监听、拒绝新连接，已建立的隧道按引擎原有生命周期继续或结束；`conns` 在存量连接退出前会保留真实计数 |
| 隧道池粒度 | 仅按「上游节点 + 目标」缓存，且只缓存未传数据的干净隧道，命中率取决于访问目标是否集中 |
| 自动切换依据 | 使用节点库中最近一次测速结果评分（速度优先、其次延迟）；未测速的节点不参与。自动故障切换只改运行时 `effective_node` 不改磁盘 |
| 日志时间戳与容量 | 文件与标准输出时间戳为 **UTC**；Web/API 查询的是内存环形日志缓冲，`DELETE /logs` 只清内存不清磁盘日志文件 |
| 第三方接口依赖 | GeoIP 归属地使用 `ip-api.com`、默认测速用 `speed.cloudflare.com`，不可达时对应列显示「—」 |
| ECS 覆盖面 | 阿里 DoH 支持 `edns_client_subnet`（电信/联通地域匹配较准，移动较弱）；腾讯 `doh.pub` 返回 HTTP 400，不支持该参数 |
| Google DoH 可达性 | 它一次能返回该域名的全部 A 记录（实测 14 个），但国内网络常不可达，此时由阿里 ECS 兜底 |
| 测速精度与链接上限 | 默认 1 MB 样本较小，单次结果受瞬时抖动影响，建议切换 10 MB / 99 MB 或横向比较；Cloudflare `/__down` 的 `bytes` 最大 **99 MB**（`99000000`），更大值会报错 |

---

## 故障排查

| 现象 | 可能原因 | 处理 |
|---|---|---|
| Web 控制台打不开（浏览器拒绝连接） | 旧配置迁移后 `[web] enabled = false`；`listen` 绑在 `127.0.0.1` 而你从另一台机器访问；端口被防火墙拦截 | 确认配置文件里只有一个 `[web]` 且 `enabled = true`；远程访问先确认是否需要开放监听或改用 SSH 隧道 / HTTPS 反代；Linux 用 `ss -ltn \| grep 10110`（或 `ss -ltnp`）确认监听地址，放行防火墙/安全组 |
| `t5d` 启动后直接退出、退出码非零 | `enabled=true` 时 Web 端口被占用、配置 TOML 损坏、`listen` 非法、`cors_origins` 含 `*` 或 `trusted_proxies` 非法、迁移写回失败 | 这是设计上的**快速失败**（避免留下无管理面的孤儿进程）。看 stderr / `journalctl -u cloudnproxy -b` 的具体报错；换 `web.listen` 端口或结束占用进程（Linux `ss -ltnp`）；修正非法配置 |
| 改了 `enabled` 后 Web 绑到了 `0.0.0.0` | 旧配置原有 `listen = "0.0.0.0:10110"`，只把 `enabled` 改成了 `true` | 立即改回 `listen = "127.0.0.1:10110"` 并重启，公网用 nginx HTTPS 反代 + `trusted_proxies` 保护；若曾公网裸奔，建议改一次密码 |
| Web 能打开但提示未启用 / 配置不生效，重启后丢失 | 在旧配置目录与 `-f` 指定文件之间混淆；或文件含重复 `[web]` 段 | 以启动日志里打印的「配置文件: …」路径为准；确保使用 `-f` 显式路径；检查 TOML 只有一个 `[web]` 且根级键都在 `[web]` 上方 |
| 登录后访问接口返回 `403 password_change_required` | 初始密码还没改，令牌带 `pwd=true` | 先在改密页（或 `PUT /api/v1/auth/password`）设置 8–128 位非纯数字新密码，然后用**响应返回的新 token** 替换旧 token |
| 登录提示 429 / 一直稍后再试 | 同一来源 IP 连续登录失败 ≥5 次触发指数退避锁定 | 看响应头 `Retry-After` 的秒数，等倒计时结束再试（锁定期即使密码正确也拒绝）；确认 nginx XFF 与 `trusted_proxies` 配好，避免大家共享 `127.0.0.1` 桶 |
| 改密后其他标签页/脚本全部报 401 | 改密轮换 `jwt_secret`，所有旧令牌立即失效（预期安全行为） | 在其他浏览器重新登录；脚本改用最新密码登录获取新 token |
| 怀疑令牌泄露，点了退出登录还担心可用 | 退出登录只是本地删令牌，服务端不维护黑名单 | **立即修改一次密码**（轮换 `jwt_secret`），旧令牌全部立即 401 |
| 忘了 Web 控制台密码 | 只存 argon2id 散列无法反推 | **先停止 `t5d`**，备份 `config.toml`，在 `[web]` 段中把 `password_hash = ""` 且建议同时把 `jwt_secret = ""`（顺带吊销所有旧 token），`must_change_password` 可保持或删掉；重启后会生成**新的随机初始密码**并只在 stderr 打印一次，首次登录强制改密。不要删除整个 `[web]` 以免丢 CORS/监听设置 |
| 跨源分离部署报 `Failed to fetch` 或 CORS 错误 | `cors_origins` 没写或 scheme/host/port 不精确匹配；含 `*`（这种配置后端直接拒绝启动）；预检被拒绝；CSP `connect-src` 拦截 | 核对浏览器地址栏完整 Origin（如 `https://console.example.com` 无尾斜杠）与 `cors_origins` 完全一致；改完**重启 `t5d`**；预检失败时看是否自定义了非白名单请求头/方法；前端 CSP 的 `connect-src` 加上 API Origin；确认 API 基地址是 `https://` 避免混合内容 |
| 接口报 `409 config_conflict` | 别人/别的标签页已改过配置或测速结果落盘推进了 `revision`，你提交的 `base_revision` 过期 | 保留当前表单未保存输入，重新 `GET /api/v1/config` 查看最新 `revision` 与远端值，对比合并后用新 `base_revision` 重新提交 |
| 接口报 `409 benchmark_running` | 正在跑单节点或批量测速，服务端互斥拒绝并发写/解析/选节点/重置 | 等测速任务进入终态（`benchmark-done` 或轮询 `/benchmark-runs/latest`）后再操作 |
| Web 端日志 / 速率图 / 状态不刷新 | 反向代理缓冲了 SSE、用了 HTTP/1.0、`Connection: close` 或读取超时太短；或 SSE 收到 401/403 未进入流 | nginx 对 `/api/v1/events` 配置 `proxy_http_version 1.1`、`proxy_set_header Connection ""`、`proxy_buffering off`、`gzip off`、`proxy_read_timeout 3600s`；确认令牌未过期且已完成首次改密 |
| 测速返回 200 但节点状态是 `failed` | 节点不可达、CONNECT 被拒或下载失败 —— 这属于测速结论而非接口错误 | 看 `BenchResult.error` 与节点状态列；换节点重试；批量任务看终态 `BenchmarkRun.status`（`completed` 不代表每个节点都成功） |
| 关闭页面后想停止测速，发现还在跑 | 本期不支持测速取消，关页面/断 HTTP 不会取消服务端任务 | 等待当前测速自然结束（单节点最多约 30s 下载上限加握手，批量按节点数累积）；无法强制立即中止 |
| 速度远低于测速结果 / 测速结果明显偏低 | 出站流量被 TUN 模式代理软件接管；目标路径/时段差异；1MB 样本抖动 | 看 Web 概览页出站网卡提示与 `egress.via_tun`；配置物理网卡绑定绕过 TUN（Linux 无权限时考虑给 `CAP_NET_RAW` 或临时接受 TUN）；切换 10MB / 99MB 链接多次采样 |
| 网卡绑定报权限错误 / `egress_interface` 不生效（Linux） | 服务以非 root 运行且无 `CAP_NET_RAW`，`SO_BINDTODEVICE` 被拒 | 给 systemd 服务加 `AmbientCapabilities=CAP_NET_RAW`（或 root 运行）；或者把 `egress_interface` 改为 `"system"` 走系统路由（注意此时**可能走 TUN**，测速可能失真） |
| 绑定物理网卡后全部连接超时 | 该物理网络本身不能直连外网（企业网需经 HTTP 代理） | 同时开启 Chain：`chain_enabled = true` 并填对 `chain_addr = "host:port"` |
| 日志刷 `DENIED (HTTP/1.1 4xx…)` | `t5_auth` 失效，或节点不接受该 `fake_host` | 换有效凭证（API 里 PATCH `t5_auth` 新字符串，不回传明文）；换节点 |
| 所有连接被重置（`forcibly closed`） | 目标端口/地址不被节点 ACL 放行 | 换目标端口 / 换节点 |
| `chain CONNECT failed` | Chain 代理不可达，或不允许连到 T5 节点 | 核对 `chain_addr`（`chain_enabled=true` 时必须是合法 `host:port`）与目标端口 |
| 客户端报 `Could not resolve host` | 客户端用了 `--socks5` 而非 `--socks5-hostname` | 改用后者，让代理端解析域名 |
| 解析不到节点 | DoH 被劫持或网络受限 | 日志提示「解析未获得任何 IP」；检查是否出现 `198.18.x.x` 劫持地址；解析零记录不会清空已有节点库，可手动 `PUT /nodes/current` 临时指定已知可用节点 |
| 开机自启没生效 | 还在找旧 GUI「开机自启」开关；systemd 单元未 `enable`；Windows 任务路径或 `-f` 路径错误 | `auto_start` 只控制「`t5d` 启动后是否自动开代理」，开机拉起进程用 `systemctl enable --now cloudnproxy` 或 Windows `schtasks`（检查任务计划「上次运行结果」与显式 `-f` 路径，SYSTEM 账户默认 `%APPDATA%` 不是你登录用户的目录） |

---

## 合规声明

本项目是网络协议转换与链路测量的技术实现。请仅在自己拥有管理权限、或已获得网络运营方明确授权的网络中使用，并遵守所在国家/地区的法律法规。`t5_auth` 属于个人凭证，`password_hash` 与 `jwt_secret` 属于管理面秘密，请勿提交到公开仓库或分享给他人。
