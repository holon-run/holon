---
title: 连接到远程 Holon 运行时
summary: 从另一台电脑或手机访问远程运行时，验证连接并查回已有任务结果。
order: 160
---

# 连接到远程 Holon 运行时

用笔记本电脑或手机连接正在运行的 Holon 服务器。先选择访问主机的网络方式，再用 CLI 连接配置验证访问，或用手机扫码配对。

已有服务器地址或连接配置？直接[用 CLI 连接](./use-remote-cli.md)，或[从其他 Agent 调用 Holon](./call-holon-from-agents.md)。

如果希望[关闭客户端后任务继续运行](./run-always-on-local-assistant.md)，或[在开机或登录后自动启动 Holon](./run-at-boot-systemd-launchd.md)，请先配置主机。多人共用服务器时，请[让同事用各自的账号登录](./share-with-your-team.md)，不要共用控制令牌。

## 不开路由器端口，用手机连回家里的 Agent

Holon 不会替你做 NAT 穿透，但你不必在路由器上开放任何入站端口。手机与运行时之间仍需要一条可达的网络路径，按手机的使用场景选择：

| 手机使用场景 | 网络路径 | Holon 配置 | HTTPS |
|---|---|---|---|
| 只在家里 Wi-Fi | 局域网 | `--access lan` | 可选；可再加 Tailscale Serve |
| 任意网络，私有（推荐） | Tailscale tailnet | 默认 `local` 监听 + Tailscale Serve | Serve 自动签发证书 |
| 任意网络，公网 | Cloudflare Named Tunnel | `--access cloudflare` | 使用你的域名提供 HTTPS |

以上路径都不需要在路由器上做入站端口转发。对家里 Mac / Linux 上的个人助手，推荐使用默认本地监听加 Tailscale Serve：手机在蜂窝数据或外部 Wi-Fi 下都能连回，Holon 仍只绑定回环地址，也不需要公网 DNS 记录。

### 配通私有链路

1. **准备控制 Token。** `--access lan`、`--access tailnet` 与 `--access cloudflare` 在未设置 Token 时会拒绝启动；启用 Tailscale Serve 同样要求有效的控制鉴权。生成随机机密，并确保文件仅当前账户可读：

   ```bash
   mkdir -p ~/.holon
   openssl rand -hex 32 > ~/.holon/remote.token
   chmod 600 ~/.holon/remote.token
   ```

   启动或重启运行时，请使用 `--token-file ~/.holon/remote.token`，不要用明文的 `--token`；详见[提供 Token](#providing-a-token)。macOS 菜单应用可以在你确认后自动准备 Token 并重启其托管的守护进程。

2. **让两台设备加入同一个 tailnet。** 在主机和手机上安装并登录 Tailscale，确认 tailnet ACL 允许手机访问主机。手机切换到蜂窝数据后仍需保持 tailnet 在线。

3. **启用 Tailscale Serve。** 打开主机的 Web GUI（默认 `http://127.0.0.1:7878/`），进入 **Settings** -> **Access & Pairing**，开启 **Tailscale Serve**。如果 Web GUI 要求输入访问 Token，粘贴控制 Token。Serve 会把回环上的运行时以自动签发的 HTTPS 证书发布到你的 tailnet，不需要绑定局域网接口，也不需要反向代理。macOS 菜单应用提供同一个开关。主机没有图形界面时，可以通过 SSH 转发 Web GUI 端口：`ssh -L 7878:127.0.0.1:7878 user@host`。

   `--access tailnet` 是另一种选择：它让手机直接通过 tailnet 访问，但不提供 HTTPS。移动客户端优先使用 HTTPS，在使用未加密 HTTP 前会要求你明确确认。

   配置在宿主机层面的 Serve 路径，只要端口不变就能跨 Holon 重启继续可用；但机器重启后，运行时本身需要有人把它启动起来。systemd 与 launchd 的写法见[重启后让常驻助手自己回来](./run-at-boot-systemd-launchd.md)。

4. **用扫码配对，不要手输地址。** 不要在手机上填写 `localhost`、`127.0.0.1` 或 `192.168.1.10` 这类地址：在真实手机上，`localhost` 指向手机自己，局域网 IP 离开家里 Wi-Fi 后就会失效。在 Web GUI 中打开 **Settings** -> **Device Pairing**（或使用 macOS 状态菜单的 **Pair Device**），然后扫码：
   - [iOS 客户端](./connect-ios-client.md)：在引导页点击 **Scan connection QR code** 扫描。应用会兑换一次性票据，并把会话凭据存入 Keychain。
   - [Android 客户端](./connect-android-client.md)：点击 **Scan QR Code** 扫描。应用会兑换票据，并把凭据存入 Android Keystore。

   配对会优先使用有效的 Tailscale Serve HTTPS 地址。它用短期、一次性的票据换取可吊销的会话凭据，因此长期控制 Token 不需要出现在手机上。

### 验收手机是否真的连到了主机

两款移动应用都会缓存对话历史，并在离线时把提示词排入本地队列。因此，能看到旧历史或消息显示“已排队”，并不代表请求已经到达主机。依赖远程访问前，请做一次真实验收：

1. 关闭手机 Wi-Fi，改用蜂窝数据，确认当前连接指向 Serve 的 HTTPS 地址。
2. 向一个已知 Agent 发送一条无副作用的提示词：`Reply with "Mobile connection verified". Do not change any files.`。等待主机产生一条**新的**完成简报，而不是只看消息离开队列。
3. 在同一 tailnet 的另一台设备上，携带控制 Token 请求 `/api/agents/list`，确认返回 JSON；再不带凭据请求一次，确认返回鉴权错误。完整检查见[验证连接](#验证连接)。

如果不用 Tailscale，而是需要公网 HTTPS，请使用 Cloudflare Named Tunnel，详见[隧道模式（Cloudflare Tunnel）](#tunnel-mode-cloudflare)。Quick Tunnels 不支持 SSE，因此不在支持范围内。

## 前置条件

- 运行时主机已安装 Holon；若使用 TUI 访问，客户端机器上也需安装。
- 具备管理主机网络和重启守护进程的权限。
- 在主机上准备一个仅限运行 Holon 的账户可读的控制 Token 文件。详见[提供 Token](#providing-a-token)。
- 规划客户端可达的网络路径。如果是公网访问，务必配置 HTTPS。

下文中的服务端命令均在运行时主机上执行。管理服务时请在后台守护进程（daemon）或前台 `holon serve` 中二选一，切勿在同一端口同时启动两者。

## 访问模式

`holon daemon start` 与 `holon serve` 均支持 `--access` 参数：

| 模式 | 说明 | 适用场景 |
|---|---|---|
| `local` | 仅回环地址（127.0.0.1） | 默认值，单机开发使用 |
| `lan` | 局域网监听 | 同一局域网内，已知固定 IP |
| `tunnel` | 仅回环绑定，自行配置隧道 | SSH 转发或外部代理 |
| `cloudflare` | 托管预配置的 Named Tunnel | 公网 HTTPS，保留现有 SSE |
| `tailnet` | Tailscale 虚拟网格 | 仅限你名下设备间的私有互联 |

## 启动远程服务

<a id="tunnel-mode-cloudflare"></a>

### 隧道模式（Cloudflare Tunnel）

先安装 `cloudflared`，在 Cloudflare 创建专用的 remotely-managed **Named Tunnel**，
配置公网域名及指向 `http://127.0.0.1:8787` 的 ingress。
将该隧道的 connector token 写入仅当前账户可读的文件（Unix 权限 0600）；
它不是 Cloudflare 账户 API token。使用相同的固定端口启动：

```bash
holon daemon start --access cloudflare --port 8787 \
  --advertise https://holon.example.com \
  --cloudflare-token-file ~/.cloudflared/holon-connector.token \
  --token-file ~/.holon/remote.token
```

或使用前台独立服务启动：

```bash
holon serve --access cloudflare --port 8787 \
  --advertise https://holon.example.com \
  --cloudflare-token-file ~/.cloudflared/holon-connector.token \
  --token-file ~/.holon/remote.token
```

Holon 仅托管 connector 进程，不创建账户、隧道或 DNS。首期不支持 Quick Tunnels，
因为它不支持 SSE。原有 `--access tunnel` 仍仅做回环绑定，不启动 cloudflared。
只使用远端 ingress 配置可信的专用隧道。`cloudflare` 即使绑定回环也强制 Holon Token
鉴权；两个 token 不可混用，不要通过 URL 传递。

`holon daemon status` 中独立的 `tunnel` 字段表示 connector 状态；本地 healthy
不代表公网可达，`connected` 也不等于端到端验收通过。隧道失败不影响本地运行时。
无参数 restart 会恢复已保存的公网隧道意图；使用 `--access local` 明确停止托管，
但不会清除原有鉴权要求。正常关闭会终止并回收子进程；Linux 额外防护父进程死亡，
其他平台不保证 SIGKILL 后无残留。

### Tailnet 模式（Tailscale）

适用于在你的私有设备互联网络中安全访问。请使用主机的 tailnet IP
（`tailscale ip -4` 可查看）：

```bash
holon daemon start --access tailnet --host <tailscale-ip> \
  --token-file ~/.holon/remote.token
# 或在前台运行：
holon serve --access tailnet --host <tailscale-ip> \
  --token-file ~/.holon/remote.token
```

`--access tailnet` 需要配合 `--host` 或 `--advertise`。它只提供 tailnet
连通性，不提供 HTTPS；需要自动证书时请使用 Tailscale Serve。主机必须已安装并登录认证 Tailscale，客户端也必须加入同一 tailnet 才能触达主机。

### 局域网模式（LAN）

在同一局域网中直连已知 IP：

```bash
holon serve --access lan --host 192.168.1.10 --port 8787 \
  --token-file ~/.holon/remote.token
```

### 自定义监听地址与端口

覆盖默认的监听配置：

```bash
holon daemon start --access tunnel --port 9000 --token-file ~/.holon/remote.token
holon serve --access lan --host 0.0.0.0 --port 8787 \
  --token-file ~/.holon/remote.token
```

绑定 `0.0.0.0` 会监听所有 IPv4 网络接口（可能包含公网接口）。单纯绑定接口不提供 TLS 加密；请配合主机防火墙收敛暴露面，并在流量离开可信局域网时一律配置 HTTPS。

## 连接配置文件（Connection Profiles）

命名连接配置文件把远程 daemon 目标保存一次，即可在 CLI 与 TUI 之间共用。
配置文件存放在 `$HOLON_HOME/profiles.toml`，只保存连接元数据，以及可选的
`$HOLON_HOME/credentials.json` 引用——绝不保存原始 Token、配对票据或会话
机密。内置的 `local` 配置文件始终可用，且不能被覆盖或删除。

### 选择认证方式

- **设备配对（本地 Token 模式）：** 用一次性配对链接
  （`<origin>/login#pair=<ticket>`，由 Web 设置或 macOS 菜单生成）为新
  配置文件配对。CLI 以隐藏终端输入读取链接，确认规范化 origin（必要时
  同时确认 LAN HTTP 风险），再通过 `POST /api/auth/pairing/redeem/native`
  兑换：

  ```bash
  holon profile pair lab
  holon profile check lab
  holon --profile lab whoami
  holon --profile lab tui
  ```

- **OIDC 登录（`auth.mode = "oidc"`）：** 为启用了 OIDC 的服务器（需配置
  `redirect_uri`）添加配置文件后登录。默认情况下，
  `holon --profile <NAME> login` 会打开浏览器，并在 `127.0.0.1` 上绑定一个
  临时回环回调。在 SSH 或无头终端上改用 `--device`，走跨设备浏览器授权完成
  登录，不需要打开浏览器，也不绑定本地端口：

  ```bash
  holon profile add cloud https://holon.example.com
  holon --profile cloud login
  # 或在 SSH / 无头终端上：
  holon --profile cloud login --device
  ```

  服务器通过 `GET /api/auth/method` 上的 `native_oidc_loopback` 与
  `device_login` 声明对各种登录方式的支持。

- **静态 Token 凭据：** 把 Bearer Token 存入
  `$HOLON_HOME/credentials.json`，并在配置文件中引用：

  ```bash
  holon config credentials set server-token --kind bearer_token --stdin
  holon profile add server https://server.example.com --credential server-token
  holon profile check server
  holon --profile server whoami
  holon --profile server tui
  ```

### 使用、查看与退出配置文件

把根级 `--profile <NAME>` 标志放在子命令**之前**，CLI 的读取、写入、流式
输出、消息收发或 `tui` 就会被路由到该远程 daemon：

```bash
holon --profile lab agent list
holon --profile lab tail --agent worker --include-progress --follow
holon --profile lab prompt --agent worker "Summarize current status"
holon --profile lab tui
```

### 向远程 daemon 发送提示并联系 Agent

`holon --profile lab prompt --agent worker "..."` 以当前配置文件认证的
operator 主体执行。本地 `HOLON_CALLER_AGENT_ID` 只作为溯源元数据记录，
不用于认证。如果要以认证主体联系已有 Agent，可使用跨节点消息或调用，
然后再查询回复：

```bash
holon --profile lab agent send worker "Record this update"
holon --profile lab agent invoke --agent worker "Reply with the current status"
holon --profile lab agent invocation <INVOCATION_ID> --wait-ms 10000
```

只有绑定主体的 `agent invoke`（不带 `--from`）会返回 `invocation_id`。
超时、断线或 daemon 重启后，以同一认证主体再次查询即可。等待只发生在交互
前台，绝不重发或取消调用。状态为 `replied` 只表示 Agent 作出了回复，并不
代表所请求的工作已经完成。如需显式指定 Agent 间发送方，请传
`--from <ID>`；在远程配置下，`--from self`、`--new-subagent` 与
`--reply-timeout-ms` 不带 `--from` 时都无效。完整远程目标规则见
[CLI 参考](../reference/cli.md#连接配置文件与远程-cli)。

离线管理配置文件，用完后退出登录：

```bash
holon profile list
holon profile show lab
holon --profile lab logout
holon profile remove lab
```

`logout` 分两步执行：先尝试远程吊销会话
（`POST /api/auth/session/logout`），再清除本地会话副本；即使远程吊销失败，
本地副本也会被清除并给出警告。`logout` 不会改动静态 Token；
`profile remove` 只清除该配置文件的本地会话，保留 `credentials.json` 中的
共享凭据。

### 会话存储与安全属性

- **隔离的共享会话：** 配对会话与 OIDC 会话按
  `(HOLON_HOME, profile, canonical origin, instance_id)` 隔离存储：一个配置
  文件绝不会复用另一个的会话；重新创建已删除的配置文件也不会继承旧会话。
  同一用户的 CLI 与 TUI 进程按配置文件共享登录，机密不会复制到环境变量、
  `AgentHome` 或工作区。
- **存储后端：** Holon 默认把会话存入系统安全存储（macOS Keychain 或
  Linux Secret Service），且绝不静默降级为文件存储。要显式选用受限文件
  存储（`$HOLON_HOME/sessions.json`，权限 `0600`），可以在 `profile pair`
  或 `login` 时传 `--session-store file`，在 `profiles.toml` 中设置
  `[session_store] backend = "file"`，或设置 `HOLON_SESSION_STORE=file`。
- **传输与执行边界：** 配置文件 URL 只接受裸 origin
  （`scheme://host[:port]`；不接受路径前缀、内嵌凭据、查询串、fragment、
  `0.0.0.0` 或 `::`）。默认允许 HTTPS 与回环 HTTP；明文 LAN HTTP 需要按
  配置文件、按 origin 交互确认。请求会重新校验并锁定解析到的 IP，拒绝转发
  凭据的 HTTP 重定向，也绝不回退到本地 socket 或本地配置。单 Agent 远程
  命令必须显式指定目标；没有远程等价物的命令会在本地直接以退出码 `2`
  拒绝。详情见
  [CLI 参考](../reference/cli.md#连接配置文件与远程-cli)。

## 发起远程连接

将下述示例中的地址替换为主机实际通告或配置的基准 URL。对外暴露的 HTTPS 端点即使内部监听在其他端口，外部也通常映射在 443 端口。在浏览器中直接打开该 URL 即可访问 Web GUI。

### TUI 终端连接

使用已保存的连接配置文件：

```bash
holon --profile lab tui
```

不带 `--profile` 时，直接用 `--connect` 连接仍然有效（`--profile` 不能与
`--connect`、`--token`、`--token-file` 或 `--token-profile` 组合使用）：

```bash
holon tui --connect https://your-server:8787 --token "your-token"
```

从文件读取 Token：

```bash
holon tui --connect https://your-server:8787 --token-file ~/.holon/remote.token
```

使用已保存的凭据配置文件：

```bash
holon tui --connect https://your-server:8787 --token-profile my-profile
```

### HTTP API 访问

控制平面的 HTTP 请求使用同样的 Token 进行鉴权：

```bash
curl -H "Authorization: Bearer your-token" \
  https://your-server:8787/api/agents/list
```

完整接口定义请参阅 [HTTP 控制平面参考](../reference/http-control-plane.md)。

## Token 管理

<a id="providing-a-token"></a>

### 提供 Token

直接通过命令行启动时，需提供自定义控制 Token。可以通过 `--token`、`--token-file` 或环境变量 `HOLON_CONTROL_TOKEN` 传入：

```bash
# 从文件读取控制 Token
holon daemon start --access tunnel --token-file ~/.holon/remote.token
```

该文件应由高强度随机生成的机密字符构成。严禁将其提交到代码仓库、写入日志或明文外发。
请通过安全通道将 Token 分发给客户端，或者对支持的客户端使用[设备扫码配对](connect-android-client.md#方案-a二维码扫码配对推荐)。优先使用 Token 文件，避免在命令行参数中直接暴露明文机密。

### 凭据配置文件（Token Profiles）

纯客户端机器需要显式使用 `--offline` 将 Token 存为本地命名凭据，方便后续按名称调用。
若本地 daemon 正在管理该存储，请省略 `--offline` 走控制面。CLI 不再自动降级到文件操作。

```bash
holon config credentials --offline set office --kind bearer_token --stdin
holon config credentials --offline set home --kind bearer_token --stdin
```

随后按 profile 名称直接连接：

```bash
holon tui --connect https://office:8787 --token-profile office
holon tui --connect https://home:8787 --token-profile home
```

### 移动端访问

你可以使用原生移动客户端从手机或平板连接到远程运行时。通过二维码扫码配对或输入远程 HTTPS URL 与 Token 开启加密会话：
- [使用 Android 客户端连接](./connect-android-client.md) — 安装 APK 或源码构建
- [使用 iOS 客户端连接](./connect-ios-client.md) — 从 iPhone 或 iPad 连接

## 守护进程管理

在运行时主机上执行以下命令（例如通过安全的 SSH 会话）。这些命令只管理当前主机本机的守护进程，不会作用于之前通过 `holon tui --connect` 连接的远端服务：

```bash
holon daemon status
holon daemon logs
holon daemon restart
holon daemon stop
```

## 验证连接

1. 打开远程 Web GUI 或使用 TUI 建立连接，确认显示预期的 Agent 名册。核对基准 URL，避免误连其他环境。
2. 向某个已知 Agent 发送一条安全的测试消息，等待其返回新的回复。页面正常加载或请求被服务端接收，并不代表 Agent 已最终完成了任务。
3. **查回已有任务：** 在远程客户端中导航至已记录的 WorkItem ID，确认能够正确读取服务器端刚刚生成或先前保存的任务完成简报与产物文件。
4. 携带配置的凭据请求 `/api/agents/list`，检查是否成功返回 JSON 响应。
5. 在不携带凭据的情况下重复该请求：

   ```bash
   curl -i https://your-server:8787/api/agents/list
   ```

   正常情况下应返回鉴权失败错误，而非 Agent 列表数据。如果未经鉴权就返回了受保护数据，必须立即停止对外暴露该端点，排查鉴权配置。

## 故障排查

- **连接被拒绝或超时：** 检查主机上守护进程的运行状态、监听地址、端口开放情况、防火墙规则以及客户端的网络通路。
- **Tailnet 主机不可达：** 检查两端设备是否均已连入 Tailscale，且 ACL 规则允许相互访问。
- **鉴权报错：** 核对客户端凭据与服务端的认证模式。对于 OIDC 部署，应使用组织单点登录，不可误把共享控制 Token 当作用户会话。
- **GUI 能打开但 API 报错：** 确保 Web GUI 与 API 部署在同源根路径下，或检查反向代理与 CORS 配置。
- **隧道 URL 失效：** 检查主机上当前通告的隧道 URL 和运行状态；临时隧道 URL 在服务重启后不会保持不变。

## 安全考量

- **务必启用 Token：** 监听非回环地址，或开启 `--access lan`/`--access tailnet` 时，若未设置 Token，Holon 会直接拒绝启动。在 `--access tunnel` 模式下同样必须设置 Token，因为公网隧道处于完全公开可达状态。
- **优先采用隧道或 Tailnet：** 尽量避免将原生局域网监听直接映射暴露到公网上。必须始终开启 Holon 身份鉴权；网络层隔离不能替代应用鉴权。
- **轮换 Token：** 使用新的 `--token-file` 重启守护进程即可轮换 Token。
- **本地使用保持 `--access local`：** 仅在本地操作时保留默认的 local 模式，这是最安全的选项。
- 控制平面严格遵守信任边界：只读接口（Agent 状态、事件、任务等）在远程访问时同样需要有效 Token。
- **多用户团队部署：** 共享的多用户环境应切换为 OIDC 身份认证（`auth.mode = "oidc"`），以独立的 SSO 登录取代单一的共享控制 Token。详见[配置 OIDC 认证](./configure-oidc-authentication.md)。

远程认证仅用于控制进入运行时的权限，它不会对 Agent 命令实施强沙箱隔离，也不会隔离不同用户的文件系统。在包含敏感文件的主机上暴露服务前，请仔细阅读[安全与执行边界](../concepts/security-and-execution-boundaries.md)。

## 另见

- [在自己的电脑上运行常驻 AI 助手](./run-always-on-local-assistant.md) — 关闭聊天窗口后在持久化 WorkItem 中持续工作
- [重启后让常驻助手自己回来：systemd / launchd](./run-at-boot-systemd-launchd.md) — 开机（systemd）或登录（launchd）自动启动
- [与团队共用 AI 助手](./share-with-your-team.md) — 共享服务器部署与团队登录
- [TUI 参考](../reference/tui.md) — 终端导航、斜杠命令与远程连接
- [HTTP 控制平面](../reference/http-control-plane.md) — 面向程序化调用的完整 API 契约
- [排查 Holon 任务故障](./troubleshooting.md) — 网络连通性问题排查
- [通过 HTTP 自动化执行](./automate-over-http.md) — 使用代码调度与驱动 Holon
- [使用 Android 客户端连接](./connect-android-client.md) — 在移动设备上管理 Agent
- [使用 iOS 客户端连接](./connect-ios-client.md) — 从 iOS 设备查验任务
- [配置 OIDC 认证](./configure-oidc-authentication.md) — 单点登录与审计日志
