---
title: 从其他 Agent 调用 Holon
summary: 给外部 Agent 安装 holon 技能，验证访问权限，再委派一次本地或远程的只读构建检查。
order: 159
---

# 从其他 Agent 调用 Holon

你可以让编程助手向 Holon Agent 查询构建失败的原因，不必把项目再复制给助手。`holon` 技能告诉助手该用哪些 CLI 命令，以及如何核实结果。

## 在助手运行的环境中安装技能

1. 在助手使用的终端里[安装 Holon CLI](../getting-started/first-agent.md#step-1-install-holon)，运行 `holon --version` 确认能找到命令。如果助手在容器里运行，它可能用不到笔记本上安装的 CLI。
2. 用助手自带的技能安装工具，从 `holon-run/holon` 仓库导入 [skills/holon](https://github.com/holon-run/holon/tree/main/skills/holon)。如果安装工具要求选择本地目录，先用 Git 获取文件，再选择 `holon-skills/skills/holon`：

   ```bash
   git clone --depth 1 --filter=blob:none --sparse https://github.com/holon-run/holon.git holon-skills
   git -C holon-skills sparse-checkout set skills/holon
   ```

3. 保留 `SKILL.md` 和完整的 `references/` 目录。让助手重新加载技能，确认它能打开 `references/tasks.md`。

安装技能不会授予访问权限。如果要访问远程服务器，请用运行助手的账号[配置 CLI 连接](./use-remote-cli.md)，亲自完成配对或登录。不要把令牌或配对链接粘贴到助手的对话框里。

## 先让助手做只读检查

远程连接可以这样测试，把 `lab` 换成你的连接配置名：

> 使用 holon 技能，检查 lab 的连接和登录身份，列出这台服务器上的 Agent。不要发消息，也不要改设置。

助手应该运行 `holon profile check lab`、`holon --profile lab whoami` 和 `holon --profile lab agent list`。核对服务器和目标 Agent ID。检查失败就先停下来。如果要委派给本机 Agent，改让助手运行 `holon daemon status` 和 `holon agent list`。

## 委派一次构建检查

下面两种方式选一种即可。假设已有一个能查看构建日志的 Agent，ID 是 `worker`。

### 远程服务器

> 请问 lab 上的 worker：第 42 次构建在哪一步失败了？请附上日志出处，不要修改文件。等十秒，即使还没有答案，也要告诉我调用 ID 和当前状态。

助手只需提交一次：

```bash
holon --profile lab agent invoke --agent worker \
  "第 42 次构建在哪一步失败了？请附上日志出处，不要修改文件。" --json
```

然后用返回的 `invocation_id` 和同一登录账号查询回复：

```bash
INVOCATION_ID='替换为回执中的调用 ID'
holon --profile lab agent invocation "$INVOCATION_ID" --wait-ms 10000 --json
```

如果状态是 `pending`，把 ID 交给助手，让它继续查这次调用，不要重新提交。如果回执丢失，先让助手查远程对话记录，再决定是否重试。

### 本机守护进程

如果外部助手以操作员身份运行 CLI，可以让它把同样的指令交给本机的 `worker`，再查看进度：

```bash
holon prompt --agent worker \
  "第 42 次构建在哪一步失败了？请给出失败步骤和日志出处，不要修改文件。"
holon tail --agent worker --limit 10 --include-progress
holon work-item list --agent worker
```

`prompt` 不返回远程调用 ID。要核对输出是否对应第 42 次构建。不要为了拿到回复，就随意指定一个 Agent 作为 `--from` 发送方。

## 核对助手的报告

确认助手说清楚了用的是哪条远程连接还是本机、联系了哪个 Agent，以及拿到了什么回执和答案。如果 `worker` 只说“我去看看”，检查还没完成。你要找的是失败的步骤和能佐证结论的日志。
