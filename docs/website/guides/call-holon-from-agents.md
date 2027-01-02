---
title: Call Holon from another agent
summary: Install the holon skill in an external agent, verify its access and delegate a read-only build review locally or remotely.
order: 159
---

# Call Holon from another agent

You can ask a coding assistant to check a build in a Holon agent's workspace
without giving the assistant a copy of the project. The `holon` skill teaches
it which CLI commands to use and how to check the result.

## Install the skill where the assistant runs

1. [Install the Holon CLI](../getting-started/first-agent.md#step-1-install-holon)
   in the assistant's shell. Check `holon --version` there. If the assistant
   runs in a container, your laptop's installation may not be available to it.
2. Use your assistant's skill installer to import
   [skills/holon](https://github.com/holon-run/holon/tree/main/skills/holon)
   from `holon-run/holon`. If the installer expects a local directory, get
   the skill with Git and select `holon-skills/skills/holon`:

   ```bash
   git clone --depth 1 --filter=blob:none --sparse https://github.com/holon-run/holon.git holon-skills
   git -C holon-skills sparse-checkout set skills/holon
   ```

3. Include `SKILL.md` and the entire `references/` directory. Reload skills
   in the assistant and check that it can open `references/tasks.md`.

The skill doesn't grant access. For remote use, [connect from the CLI](./use-remote-cli.md)
under the account that runs the assistant. Complete pairing or login yourself.
Don't paste a token or pairing link into the assistant's chat.

## Test discovery before delegating

For a remote runtime, try this request, replacing `lab` with your profile:

> Use the holon skill. Check the lab profile and signed-in identity, then list
> the agents on that server. Don't send a message or change any settings.

Expect `holon profile check lab`, `holon --profile lab whoami` and
`holon --profile lab agent list`. Verify the destination and target ID.
If a check fails, stop here. For local work, ask for `holon daemon status`
and `holon agent list` instead.

## Delegate one review

Pick **one** destination. The examples assume an existing agent named `worker`
with access to the build logs.

### Remote server

> Ask worker on the lab profile which step failed in build 42. Request a
> log reference. No edits. Wait ten seconds, then return the invocation ID
> and status even if the answer isn't ready.

The assistant should submit the request once:

```bash
holon --profile lab agent invoke --agent worker \
  "Which step failed in build 42? Reply with a log reference. Don't edit files." --json
```

Then it should use the returned `invocation_id` and the same login to check for a reply:

```bash
INVOCATION_ID='replace-with-the-returned-id'
holon --profile lab agent invocation "$INVOCATION_ID" --wait-ms 10000 --json
```

If the status is `pending`, give the assistant the ID and ask it to check
again without sending another request. If it lost the receipt, have it check
the remote transcript before deciding whether to retry.

### Local daemon

From an external operator shell, ask the assistant to give the local `worker`
the same instruction and check its progress:

```bash
holon prompt --agent worker \
  "Which step failed in build 42? Report the step and log reference. Don't edit files."
holon tail --agent worker --limit 10 --include-progress
holon work-item list --agent worker
```

A prompt doesn't return a remote invocation ID. Match the output to build
42. Don't choose an arbitrary `--from` agent to get a reply.

## Check the report

Look for the profile or local runtime, agent ID, receipt if available, and
the actual answer. If `worker` replied “I'll take a look,” the review is
still open. A useful answer names the failed step and points to the log
that supports it.
