# Shipru

*Šipru* is Akkadian for a task, and for the message sent to report it. Say SHIP-roo.

Shipru runs any coding agent on your GitHub issues. One agent writes the change, another can review it, and your own checks decide what lands.

**Status: new.** We run it on our own repositories, and since December 26, 2026 it merges changes there by itself. Start with `level = "propose"`, where it opens reviewed pull requests and you merge them.

## What makes it different

- **Any model.** Claude Code, Codex, a model behind a router, or one on your own machine.
- **Safe to leave running.** An agent reaches its own copy of the code and its model, and nothing else. A reviewer can't edit what it approves. [What it protects, and what it doesn't](SECURITY.md).
- **Nothing gets lost.** Every step of every issue is one row in one file that only grows, and the rows must add up.

## Try it on your own code

This changes nothing but one new branch, and nothing on GitHub. You need Linux or macOS, and one agent. For Codex, run `npm install -g @agentclientprotocol/codex-acp`. Shipru finds it on its own. For Claude Code, run `npm install -g @agentclientprotocol/claude-agent-acp`, then `claude setup-token`, and put what that prints in the variable `CLAUDE_CODE_OAUTH_TOKEN`.

1. `curl -LsSf https://github.com/nousergon/shipru/releases/latest/download/shipru-installer.sh | sh` puts one file in `~/.local/bin`. With Rust, `cargo install --git https://github.com/nousergon/shipru shipru` does it too.
2. `shipru init` in your repository. It finds your agents, your tests and what they need, and writes `shipru.toml`. [`shipru.example.toml`](shipru.example.toml) explains every setting. For a model that you pay by the token, `shipru init --router openrouter` or `deepinfra` lists them with their prices, and `--model` takes one. Each review comes from another family of models than the one that wrote the change, if you have two.
3. `shipru doctor` and `shipru check` prove that all of it works here, and say how to fix what doesn't.
4. Try the example that `shipru init` writes in `issue.md`, or replace it with your own issue.
5. `shipru try issue.md`

You get a branch that passed your check, with the review printed above it, or the reason there is none.

Shipru sets `SHIPRU_JOB` for each agent to its role and item, such as `writer owner/name#12`, so you can track model costs by job.

## Run it on GitHub

1. Sign in with GitHub's own `gh auth login`, or put a token in `GITHUB_TOKEN`.
2. Label an issue `ready`, and start `shipru run`. It opens a reviewed pull request, and you merge it, or ask for changes there. If you may write to the repository, it writes what you ask of its newest commit, as long as the issue has a try left. Every later draft and review gets your words too, and they count before the issue, until you dismiss that review.

If a writer or reviewer stops without finishing and gave neither words nor output tokens, Shipru lets that agent rest across all repositories. Words alone count as an answer even when the agent reports no token counts. The wait starts at one minute and doubles with each failure up to an hour. A successful session resets it. If the agent answered first or ran out of time, it rests only in that repository.

In a shared GitHub tracker or Linear, put `Repo: owner/name` on its own line, since Shipru comments and removes the ready label if the whole value fails to match a repository in the settings.

To count labels from the issue text in every repository, set `label_command = ["./size.sh"]` under `[roles]`. Shipru runs this trusted program outside the sandbox from its own working directory. Standard input holds the title, a blank line and the body. Print one `name:value` per line, without spaces. For example, `size:large` replaces all `size:` labels for writer selection and review. Include it in `pull_labels` to copy it to Shipru's pull request. The issue on GitHub and pull requests offered by others keep their own labels.

Shipru remembers the result for each issue text until restart. If the program fails, takes over five seconds, prints more than 64 KiB or gives empty or malformed output, Shipru logs the failure and sends one configured alert for that text. No label excuses review and only writers without `not_for` may begin it.

An issue label in `unreviewed_labels` lets Shipru skip review unless `hold_command` or a file rule leaves the merge to a person. For these labels, Shipru runs the configured hold command after checks pass. If the command holds the change or fails to run, Shipru reviews the change before pushing it. Once a review has refused work on an issue, no label excuses it any more, also after a rewrite. With `review_by = "off"`, it skips review even then.

To limit that exception, set `unreviewed_writers = ["codex"]` under `[roles]`. Each name must be in `write`. Every writer of the current change, including repairs, must be on the list. A person's contribution or an unknown writer rules out the exception. An empty list excuses nobody. Omit the setting to keep the label alone sufficient. With this setting, a pull request offered for review is reviewed whatever its label.

After a refusal, the reviewer reads the whole change by default, or with `repeat_reviews = "repair"` checks only earlier findings and edits since the last review unless findings or the last commit are missing, the code is unchanged or the default branch changed a file in the patch.

More: [retries, bots, reviews, merging and Linear](docs/github.md).

To change who works without a restart, name a file under `[switches]` in the settings. Another program, such as a console with its own sign-in, writes there which of the allowed agents write and review, in which order, and how many issues Shipru takes at once, until a time if you want. Nobody reviews that choice, so let only that program write there, and never Shipru or its agents. [shipru.example.toml](shipru.example.toml) shows the form.

## Commands

| Command         | What it does                                                                    |
| --------------- | ------------------------------------------------------------------------------- |
| `shipru init` | Write the first settings and an example issue for the repository you are in |
| `shipru try`    | Work from an issue file without GitHub, or use `--review BRANCH` to review an existing revision against the default branch and add `--earlier REVISION --findings FILE` to replay a repeat review |
| `shipru doctor` | Check that everything is there and safe, and say how to fix what isn't |
| `shipru check` | Run each repository's own check in the sandbox, on its newest code, before any issue depends on it |
| `shipru app` | Make the GitHub App that Shipru works as, with one click in your browser |
| `shipru scan`   | List the labelled issues, and what is wrong with those that can't be worked on  |
| `shipru run`    | Work on labelled issues until stopped                                           |
| `shipru status` | Say what Shipru is doing. It fails if Shipru is down or stuck, and only warns of an agent that keeps failing |
| `shipru log` | Show everything that happened to one issue |
| `shipru pause` | Begin no new issue, but finish those that were begun. `shipru resume` ends it |
| `shipru metrics` | Show [work, quality, cost and queues](METRICS.md). `--json` is for other programs, and `--prometheus` for Prometheus and Grafana |
| `shipru dashboard` | All of that on a page in your browser. Only who has the address it prints can open it |
| `shipru compare` | Let your models solve tasks you solved before, and grade them with your own tests |
| `shipru verify` | Prove that no item was lost, and count the items in each stage                  |

To work on Shipru itself, `make check` runs what CI runs and `make fix` repairs format and simple findings.

## Troubleshooting

Start with `shipru status` before restarting anything.

- `Paused.` means Shipru takes no new issues. It can appear alongside any health result.
- A warning that an agent keeps failing, for example with `AgentStopped`, does not by itself make the command fail. Other agents can keep working.
- With no heartbeat, the command reports `Shipru is not running`. A stale heartbeat means Shipru has stopped listing issues. The command reports `Shipru is stuck`. Both give a nonzero exit status.

For one stopped issue, run `shipru log 'owner/repo#12'`. For a valid issue identifier, `was never taken` means the ledger has no entries for it. If the log shows a stop, see [how to retry a stopped issue](docs/github.md#retry-a-stopped-issue).

For failures across issues, run `shipru metrics --json`. Check [`faults`](METRICS.md#faults) for counts by cause, then look in [`rounds`](METRICS.md#rounds). Compare `what` and `agent` in `failures` across issues. `why` explains a stop.

All three commands read existing records. You can rerun them without changing the queue.

## Prepare a Rust check without a system C compiler

On Linux x86_64, run this from the directory with `Cargo.toml`, `Cargo.lock` and `rust-toolchain.toml`. Use the Python environment where you installed the Shipru wheel. You need Python 3.12 with venv and pip, curl, GNU coreutils, a writable `HOME` and network access for the downloads. Run one preparation at a time per home.

```sh
sh "$(python3.12 -c 'import sysconfig; print(sysconfig.get_path("platlib"))')/tools/install-rust.sh"
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$HOME/cc"
```

The script installs the crate's Rust toolchain, puts Zig in `$HOME/zig`, writes the linker at `$HOME/cc` and fetches the locked Linux dependencies. It respects `CARGO_HOME` and `RUSTUP_HOME`.
