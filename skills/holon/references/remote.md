# Select a remote runtime

Use the user's named profile. Here `lab` stands for that name. Profile
management runs on the client, without a leading `--profile`.

```bash
holon profile list --json
holon profile show lab --json
holon profile check lab --json
holon --profile lab whoami --json
holon --profile lab agent list --json
```

Compare the origin and authenticated identity with the intended destination.
Check for missing capabilities and verify the target agent ID. Stop on a
mismatch, failed check or denied access. Don't try a different login.
`local` is a built-in profile for the local runtime.

## If the profile doesn't exist

Ask the operator to choose **one** setup method in a trusted terminal under
the account that runs the CLI. Don't collect secrets in chat or read credential
files. Use a trusted HTTPS origin without a path, query or fragment.

- **Pairing link:** run `holon profile pair lab` and paste the link at the
  hidden prompt. Never put the link in a command argument.
- **OIDC:** run `holon profile add lab https://holon.example.com`, then
  `holon --profile lab login`. For device login use
  `holon --profile lab login --device` instead.
- **Existing static credential:** run
  `holon profile add lab https://holon.example.com --credential server-token`.
  `server-token` is the name of a stored credential, not its value.

Repeat the checks above. Processes with access to the same session store can
share a login. Don't weaken storage settings, log out, or remove a profile
without approval.

## Keep the profile explicit

Use `holon --profile lab …` for each remote command. An agent on the client
doesn't become an agent on the server. Use an explicit remote agent ID, never
`self`. Local-only commands such as `daemon start` and `daemon logs` are
rejected with exit code 2. Don't drop the profile to make a command work.
