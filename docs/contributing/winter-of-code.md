# Your first Holon contribution in Winter of Code 6.0

Start with an issue, not a local build. You can read the code, discuss a task with a mentor, and edit documentation without installing Holon or buying access to an AI model.

## Find a task and ask for it

Open the [WoC issue list](https://github.com/holon-run/holon/issues?q=is%3Aissue%20is%3Aopen%20label%3Awinter-of-code). We write WoC issues in English and add an English summary to any existing Chinese issue that's directly relevant. If the list is empty, ask your mentor which task is ready; an unrelated open issue isn't necessarily a WoC task.

Read the expected outcome, check the assignees and recent comments, and look for a linked pull request (PR). If the task is free, ask for it **on the issue**. For example:

> I'd like to work on this for WoC. I can reproduce the problem on Linux and add a regression test with the fix. Is macOS in scope too? If that plan fits, could you assign the issue to me?

If a Holon agent will do implementation work for you, include its actual `agent_id` in your request. Wait for a maintainer or authorized coordinator to confirm and assign the issue before starting implementation. If someone else is working on it, ask how you can help rather than opening a competing PR.

## Set up your fork

Fork `holon-run/holon` on GitHub. With Git and Make installed, run the following in a terminal, replacing `YOUR-ACCOUNT` with your GitHub username:

```sh
git clone https://github.com/YOUR-ACCOUNT/holon.git
cd holon
git remote add upstream https://github.com/holon-run/holon.git
git fetch upstream
git switch -c woc/first-contribution upstream/main
make help
```

`make help` lists the repository's build and test commands. For Rust work, use stable Rust with Cargo, `rustfmt`, and Clippy. For example, if your issue concerns the inbox crate, run `make test-crates CRATES=holon-inbox` before editing to see whether its tests pass on your machine. For the Web GUI, use the Node.js version in [`.nvmrc`](../../.nvmrc) (with nvm: `nvm install && nvm use`). The full checks also use Java 21 and Gradle; see the [CI setup](../../.github/workflows/ci.yml) for the toolchain used by your component.

## Work with an AI agent

Holon is built and maintained largely with AI agents. You're welcome to use one, including in the language you're most comfortable with. Give it the issue and the [repository instructions](../../AGENTS.md). A useful first prompt is: “Don't edit yet. Show me where this behavior is implemented, the closest existing test, and one detail the issue leaves open. Give me file paths so I can check.”

Open those files yourself. If an agent translates a Chinese discussion, keep identifiers and error messages in their original form so you can search for them. Compare the translation with the mentor's English summary and ask on the issue if the two suggest different fixes. Keep credentials and private logs out of prompts and GitHub comments. Review every changed file and run the test yourself: you should be able to explain why it would catch the original problem.

## Open your PR and work with your mentor

1. Make one change that addresses the agreed scope. For a bug, show what fails before the fix and passes after it. For docs, follow the edited steps and check the links.
2. Run the required `make ci` and the [checks for your type of change](../../CONTRIBUTING.md#pull-requests). If a check fails or you can't run it, record the command, result, and limitation in the PR.
3. Review `git diff`, stage only the intended files, and commit with a short title such as `docs: clarify the setup step`. Push with `git push -u origin HEAD`. On GitHub, open a PR from your branch to `holon-run/holon:main`. Link the issue, describe what changed for the user, and include your test results.
4. Use English when communicating with your WoC mentor. Ask scope questions on the issue and questions about a specific change on the PR. If you're blocked, include what you expected, the command you ran, and the shortest relevant error with secrets removed. After review, push fixes to the same branch and reply with what you changed or what still needs a decision.

For example, if the issue asks for a default value but doesn't say when to use it, you could ask:

> The existing test expects an error for an empty value. Should the new default apply only when the field is missing? I plan to test both cases and keep the error for an explicitly empty field unless you intended otherwise.
