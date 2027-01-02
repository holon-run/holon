---
title: 重启后让常驻助手自己回来：systemd / launchd
summary: 在 Linux 上用 systemd 用户单元、在 macOS 上用 launchd LaunchAgent 守护 holon serve；保持同一个 HOLON_HOME 与 Token 文件，并在真实重启后验证三件事：守护状态、手机配对、未收尾的 WorkItem。
order: 66
---

# 重启后让常驻助手自己回来：systemd / launchd

先在本机[跑通常驻助手](./run-always-on-local-assistant.md)。在 Linux 上启用 lingering 后，systemd 可以在开机时启动 `holon serve`，无需登录。在 macOS 上，launchd 的 LaunchAgent 要等你登录桌面后才会启动。两种配置都能在服务崩溃后重启服务。

如果已连接[远程客户端](./connect-remote-runtime.md)，请沿用原来的监听地址、端口、`HOLON_HOME` 和令牌文件。多人共用服务器时，另行[配置团队登录](./share-with-your-team.md)。

## 先确定服务管理器该守哪个进程

`holon serve` 是持有运行时的前台进程。它创建 `$HOLON_HOME/run/holon.sock`
的 unix 控制套接字，并监听 HTTP，默认是 `127.0.0.1:7878`。
`holon daemon start` 是一个便利命令：它把 `holon serve` 作为子进程拉起，等待
就绪，记录进程元数据，把输出重定向到 `$HOLON_HOME/run/daemon.log`，然后返回。

这个区别决定了单元该写什么：**直接守护 `holon serve`**。如果单元里运行的是
`holon daemon start`，被守护的主进程在拉起子进程后立刻正常退出，systemd 或
launchd 会认为服务已经结束，要么标记为停止，要么陷入反复重启。

一个 `HOLON_HOME` 只配一个守护者。启用单元之前，先用 `holon daemon stop`
停掉手动启动的运行时；单元处于活动状态时，不要再对同一个 home 运行
`holon daemon start`。

`holon serve` 仍会读取先前 `holon daemon start` 或 `holon daemon restart`
留在 `$HOLON_HOME/daemon/serve_profile.json` 里的服务选项。单元里的命令行参数
优先于保存的配置，但迁到 systemd 后如果端口或访问模式不符合预期，通常就是
这个文件在起作用。启动日志会说明每个选项的来源，但不会打印凭据内容。

## Linux：systemd 用户单元

先找到 `holon` 二进制的绝对路径：

```bash
command -v holon
```

创建 `~/.config/systemd/user/holon.service`。如果 `command -v holon` 输出的
路径不是 `%h/.local/bin/holon`，替换 `ExecStart` 里的这一部分。

```ini
[Unit]
Description=Holon runtime

[Service]
Type=simple
Environment=HOLON_HOME=%h/.holon
ExecStart=%h/.local/bin/holon serve --host 127.0.0.1 --port 7878 --token-file %h/.holon/remote.token
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

各行含义如下：

- `Type=simple` 告诉 systemd，`ExecStart` 会一直在前台运行。
- `Environment=HOLON_HOME=%h/.holon` 固定数据目录，`%h` 是你的家目录。
- `ExecStart` 启动前台服务。`--token-file` 必须指向一个已经写入控制 Token 的
  文件，创建方法见[连接远程运行时](./connect-remote-runtime.md)。文件缺失或
  为空时启动会失败，不会退回无认证访问。如果这个 `HOLON_HOME` 从未配置过
  Token 认证、且只监听 loopback，可以去掉 `--token-file`。
- `Restart=on-failure` 与 `RestartSec=5` 在非零退出后 5 秒重启进程；正常关闭
  后保持停止。
- `WantedBy=default.target` 让单元随你的用户管理器一起启动。

用户级管理器里没有 `network-online.target`，只监听 loopback 也不需要网络排序。
如果你绑定的是局域网地址，而接口尚未就绪，`Restart=on-failure` 会自动重试直到
绑定成功。

重新加载 systemd，然后启用并启动单元：

```bash
systemctl --user daemon-reload
systemctl --user enable --now holon.service
systemctl --user status holon.service
```

查看最近的日志时读 journal，而不是 `holon daemon logs`：

```bash
journalctl --user -u holon.service -n 50 --no-pager
```

### 没有登录会话时也要让用户管理器继续运行

用户单元属于该用户的 systemd 管理器。默认情况下，用户最后一个会话结束时这个
管理器会停止。没有 lingering 时，服务要等你登录后才会在开机时启动：

```bash
sudo loginctl enable-linger "$USER"
```

只通过 SSH 使用的机器同样如此：只 enable 单元还不够，没人保持会话时它不会在
开机时起来。

对 systemd 管理的运行时执行 `holon daemon stop`，运行时会通过 unix 套接字
优雅关闭，但单元仍保持启用，下次开机还会启动。如果希望重启后也保持停止，需要
禁用单元：

```bash
systemctl --user disable holon.service
```

## macOS：launchd LaunchAgent

launchd 不会在 plist 里展开 `~`，所以所有路径都要写成绝对路径。创建
`~/Library/LaunchAgents/run.holon.serve.plist`，把 `/Users/alice` 换成你的家
目录，把二进制路径换成 `command -v holon` 的输出：

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>run.holon.serve</string>

  <key>ProgramArguments</key>
  <array>
    <string>/Users/alice/.local/bin/holon</string>
    <string>serve</string>
    <string>--host</string>
    <string>127.0.0.1</string>
    <string>--port</string>
    <string>7878</string>
    <string>--token-file</string>
    <string>/Users/alice/.holon/remote.token</string>
  </array>

  <key>EnvironmentVariables</key>
  <dict>
    <key>HOLON_HOME</key>
    <string>/Users/alice/.holon</string>
  </dict>

  <key>RunAtLoad</key>
  <true/>

  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>

  <key>StandardOutPath</key>
  <string>/Users/alice/Library/Logs/holon-serve.log</string>

  <key>StandardErrorPath</key>
  <string>/Users/alice/Library/Logs/holon-serve.log</string>
</dict>
</plist>
```

`RunAtLoad` 让服务在 Agent 加载时启动。`KeepAlive` 配合
`SuccessfulExit=false`，在崩溃或非零退出后重启进程，同时尊重正常关闭。两个
日志路径指向同一个文件，运行时输出集中在一处。

加载 Agent 并查看状态：

```bash
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/run.holon.serve.plist
launchctl print gui/$(id -u)/run.holon.serve
```

修改 plist 后重新加载：

```bash
launchctl bootout gui/$(id -u)/run.holon.serve
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/run.holon.serve.plist
```

`launchctl kickstart -k gui/$(id -u)/run.holon.serve` 可以在不重新加载文件的
情况下重启进程。

LaunchAgent 运行在你的 GUI 登录会话里。如果 Mac 重启后停在登录界面，launchd
不会在有人登录前启动 `run.holon.serve`。真正无人值守的 Mac 需要自动登录或
root LaunchDaemon，这不在本指南范围内。

## 让服务环境与你的 shell 一致

把 `HOLON_HOME` 显式设置为你平时交互使用的同一个目录。配置、凭据、运行时
数据库、控制套接字和配对会话都在那里。换一个 `HOLON_HOME`，启动的就是一个
没有任何 Agent、也没有已配对设备的干净运行时。

服务管理器不会读取 `.zshrc` 或 `.bashrc`。你在 shell 里导出的模型厂商 API Key
或代理变量，在 systemd 与 launchd 下都不存在。把厂商密钥放进 Holon 的凭据库，
或者把需要的变量写进仅属主可读的文件再显式加载：systemd 用
`EnvironmentFile=%h/.holon/env`，plist 用 `EnvironmentVariables`。

`--token-file` 指向的文件应只允许运行 Holon 的账号读取（`chmod 600`）。Holon
从该文件读取 Token，只保存它的绝对路径，Token 内容不会写入配置。非 loopback
监听必须带控制认证：`--access lan`、`--access tailnet`、`--access cloudflare`
或任何非 loopback 的 `--host`，在没有 `--token`、`--token-file` 或
`HOLON_CONTROL_TOKEN` 时都会拒绝启动。

服务管理器使用的 `PATH` 也很精简。单元或 plist 里保留二进制绝对路径；如果
Agent 任务要调用标准系统目录之外的工具，显式设置 `PATH`。

## 真实重启之后再验收

重启服务并不能验证 Linux 的 lingering，也不能验证 macOS 的登录会话行为。先在
Web GUI 或手机上打开一个你认得出的 WorkItem，然后重启机器：

```bash
sudo reboot
```

机器回来后（macOS 需要先登录），依次做三项检查：

1. **守护状态与运行时健康。** Linux 运行
   `systemctl --user is-active holon.service`，macOS 运行
   `launchctl print gui/$(id -u)/run.holon.serve`，再运行
   `holon daemon status`。status 通过 `$HOLON_HOME/run/holon.sock` 探测，所以
   对被守护的 `holon serve` 同样能报告状态与健康度。它不知道进程由哪个守护者
   启动，所以开机行为仍以 `systemctl` 或 `launchctl` 为准。
2. **手机用蜂窝网络配对。** 配对会用短期、一次性的票据换取可吊销的会话凭据，
   凭据存在 `HOLON_HOME` 下的运行时数据库里，而不是进程内存中，所以重启不会
   让它失效。关掉已配对手机的 Wi-Fi，发一条指令，等待新的简报。Tailscale
   Serve 的路径配置在宿主机层面，只要 Holon 端口没变，重启后依然可用。
3. **未收尾的工作。** 确认重启前打开的 WorkItem 仍能在 Web GUI 或手机上看到。

WorkItem 本身会跨重启存续，但进程停止时正在执行的 shell 命令可能已经随之
退出。不要指望 Holon 从命令执行到一半的地方接着跑。

## 起不来时按三层排查

按顺序检查三个层面。

1. **守护层。** 运行 `systemctl --user status holon.service`，或
   `launchctl print gui/$(id -u)/run.holon.serve`，重点看可执行文件路径写错、
   单元或 plist 格式错误、以及启动即非零退出。Linux 上确认 lingering 已启用；
   macOS 上确认用户已登录 GUI 会话。
2. **运行时层。** 运行 `holon daemon status`，看
   `$HOLON_HOME/run/holon.sock` 是否有响应，然后读守护者的日志：Linux 用
   `journalctl --user -u holon.service -n 50 --no-pager`，macOS 读
   `~/Library/Logs/holon-serve.log`。`holon daemon logs` 读的是
   `$HOLON_HOME/run/daemon.log`，那个文件只由 `holon daemon start` 写入；在
   systemd 或 launchd 下，准确来源是守护者的日志。
3. **环境与认证层。** 确认服务的 `HOLON_HOME` 与交互时用的 home 一致，
   `--token-file` 指向的文件存在且服务账号可读，Tailscale Serve 的目标仍指向
   Holon 端口。运行时健康但手机连不上，可能是配对会话过期或被吊销；从 Web GUI
   重新配对。

## 相关指南

- [在自己的电脑上运行常驻 AI 助手](./run-always-on-local-assistant.md)：初始
  配置，以及常开宿主机的验收方法。
- [连接远程运行时](./connect-remote-runtime.md)：控制 Token、访问模式、
  Tailscale Serve 与手机配对。
- [与团队共用 AI 助手](./share-with-your-team.md)：共享服务器部署与多人
  OIDC 团队登录。
- [故障排查](./troubleshooting.md)：套接字错误、日志查看与常见的运行时恢复
  步骤。
