---
title: Use the remote CLI
summary: Connect to a running Holon server, ask an agent a question and retrieve the reply, even after a disconnect.
order: 158
---

# Use the remote CLI

You can contact a Holon agent from another computer with just the
[CLI](../getting-started/first-agent.md#step-1-install-holon). You don't
need a local daemon. If the server isn't reachable yet, start with
[network access and server setup](./connect-remote-runtime.md).

## Connect to the server

Run `holon profile list`. If you already have a profile for the server,
skip to [Verify the connection](#verify-the-connection). Otherwise, choose
one method below. `lab` is the name you'll use for this connection.

**Pairing link:** Ask the server operator for a one-time pairing link.
Run this command and paste the link at the hidden prompt, not on the command
line or in a chat:

```bash
holon profile pair lab
```

**Organization login (OIDC):** Replace the example address with your
server's HTTPS origin, without a path. Sign in through your browser:

```bash
holon profile add lab https://holon.example.com
holon --profile lab login
```

If the server supports device login, you can use
`holon --profile lab login --device` instead. For a stored bearer token,
follow the [static credential instructions](./connect-remote-runtime.md).

## Verify the connection

```bash
holon profile show lab
holon profile check lab
holon --profile lab whoami
holon --profile lab agent list
```

Check the server address, connection report and signed-in account. Find
the agent ID you want in the list. Stop if any of these don't match.
`holon profile …` manages connections on this computer. Put `--profile lab`
**before the subcommand** to operate on the server.

## Ask for a reply

Replace `worker` with the remote agent ID. A local default or `self` won't
select the agent for you.

```bash
holon --profile lab agent invoke --agent worker \
  "Which check failed in the last build? Reply with a log reference. Don't edit files." --json
```

Keep the `invocation_id` from the receipt. Set `INVOCATION_ID` to that
value and wait up to ten seconds for a reply:

```bash
INVOCATION_ID='replace-with-the-returned-id'
holon --profile lab agent invocation "$INVOCATION_ID" --wait-ms 10000 --json
```

| `status` | What to do |
| --- | --- |
| `pending` | Repeat **only the query** with the same profile and account. Closing the terminal doesn't cancel the request. |
| `replied` | Read `reply`. For this question, look for the failed check and log reference. “I'll check” is only an acknowledgment. |
| `failed` | Keep the ID and investigate the failure before trying again. |

If the connection dropped **before** you received an ID, the request may
already have arrived. Check `holon --profile lab transcript --agent worker --limit 20`
if you have access. Don't send a duplicate if the outcome is unclear.

## When you don't need a reply

- Send a one-way update with `holon --profile lab agent send worker "Build 42 finished."`.
  Its `delivery_id` confirms acceptance; you can't use it to query a reply.
- Give an operator instruction with `holon --profile lab prompt --agent worker "Review build 42."`.
  Check progress with `holon --profile lab tail --agent worker --limit 10 --include-progress`.

These examples use your remote login. `--from` names a sending agent on the
server and changes how you track the result. See the
[agent CLI reference](../reference/cli-agents.md) or
[call Holon from another agent](./call-holon-from-agents.md).

To sign out of a paired or OIDC session, run `holon --profile lab logout`.
`holon profile remove lab` removes the local profile, not a shared static token.
