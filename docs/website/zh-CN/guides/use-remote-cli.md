---
title: 通过 CLI 连接远程 Holon
summary: 从另一台电脑连接正在运行的 Holon 服务器，向 Agent 提问，断线后继续查询回复。
order: 158
---

# 通过 CLI 连接远程 Holon

在另一台电脑上[安装 Holon CLI](../getting-started/first-agent.md#step-1-install-holon)，就能联系服务器上的 Agent，无需在本机启动守护进程。如果还无法访问服务器，先看[网络和服务器配置](./connect-remote-runtime.md)。

## 连接服务器

运行 `holon profile list`。如果已有这台服务器的连接配置，直接[验证连接](#验证连接)。否则，从下面选一种方式。示例用 `lab` 给这条连接命名。

**配对链接**：向服务器管理员索取一次性配对链接。运行以下命令，等终端提示输入时再粘贴。输入内容不会显示。不要把链接写进命令行或发到聊天里。

```bash
holon profile pair lab
```

**组织账号登录（OIDC）**：把示例地址换成服务器的 HTTPS 地址，不带路径。按提示在浏览器里登录：

```bash
holon profile add lab https://holon.example.com
holon --profile lab login
```

如果服务器支持设备码登录，也可以用 `holon --profile lab login --device`。如果已有保存在本机的 Bearer Token，参见[静态凭据配置](./connect-remote-runtime.md)。

## 验证连接

```bash
holon profile show lab
holon profile check lab
holon --profile lab whoami
holon --profile lab agent list
```

核对服务器地址、检查结果和登录账号，在列表中找到目标 Agent 的 ID。有任何一项不符，先不要发送消息。`holon profile …` 管理本机的连接配置；要操作远程服务器，把 `--profile lab` 放在**子命令之前**。

## 提问并查询回复

把 `worker` 换成远程 Agent 的 ID。不能用本机的默认 Agent 或 `self` 代替。

```bash
holon --profile lab agent invoke --agent worker \
  "上次构建在哪一步失败了？请附上日志出处，不要修改文件。" --json
```

保存回执里的 `invocation_id`。把它填到下面的 `INVOCATION_ID` 中，最多等十秒：

```bash
INVOCATION_ID='替换为回执中的调用 ID'
holon --profile lab agent invocation "$INVOCATION_ID" --wait-ms 10000 --json
```

| `status` | 接下来怎么做 |
| --- | --- |
| `pending` | 用同一连接配置和账号**只重复查询命令**。关闭终端不会取消调用。 |
| `replied` | 查看 `reply`，确认是否给出了失败步骤和日志出处。“我去看看”只说明 Agent 已回应。 |
| `failed` | 保留调用 ID，查明原因后再决定是否重试。 |

如果还没拿到 ID 就断线，消息可能已经送达。有权限时，用 `holon --profile lab transcript --agent worker --limit 20` 核对最近的记录。无法确定是否送达时，不要重复发送。

## 不需要回复时

- 只通知对方：`holon --profile lab agent send worker "第 42 次构建已结束。"`。返回的 `delivery_id` 说明服务器已接受消息，不能用它查回复。
- 以操作员身份下达指令：`holon --profile lab prompt --agent worker "检查第 42 次构建。"`。用 `holon --profile lab tail --agent worker --limit 10 --include-progress` 查看进度。

以上命令使用远程登录身份。加上 `--from` 就是指定服务器上的某个 Agent 作为发送方，查询结果的方式也会改变。详见 [Agent 命令参考](../reference/cli-agents.md)或[从其他 Agent 调用 Holon](./call-holon-from-agents.md)。

配对或 OIDC 登录后，可用 `holon --profile lab logout` 退出登录。`holon profile remove lab` 删除本机的连接配置，不会删除共享的静态令牌。
