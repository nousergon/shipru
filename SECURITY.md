# Security

Shipru runs programs written by a model, on issues that anyone may have worded, with your code and your sign-ins nearby. This is what it does about that, and what it can't do.

## Reporting a weakness

Please [report it privately](https://github.com/nousergon/shipru/security/advisories/new), not in a public issue. Only the newest release gets fixes.

## What it protects

| Danger | What Shipru does |
| --- | --- |
| A stranger's issue starts work | Only an issue, or a pull request to review, that somebody with write access labelled is taken. In Linear, which knows nothing of that access, it is the people you name in the settings. If anybody else changes its words after that, it has to be labelled again. A commit pushed to such a pull request is reviewed at its own name, and merges nothing |
| An agent reads your files or keys | It sees one fresh copy of the code, its own throwaway home and its tools. The rest of your home is closed to it |
| An agent sends something out | It reaches its model's address and nothing else. Checks reach nothing, and on Linux have a network of their own |
| A key gets into a change or a review | A draft or a finding that holds a value the agent was given never gets to GitHub: its sign-in, its keys, and each value in your `env` of 16 characters or more. What a failed check printed shows those as `***`. The commands that a model runs in Claude Code, Codex or Pi start without the agent's own keys, so `env` doesn't show it those. The key of `[router]` never enters the sandbox of Pi, or of an agent whose variables say `{router_key}` in its place: it gets a made-up one that works only through Shipru, only for the router and only until the session ends. Shipru puts the real one in on the way, in the field `Authorization` and in `key_headers`, so use a router that doesn't repeat those in its answers. For a sign-in or any other key, and for that key written out in a variable, this only stops accidents: a model that looks for it on purpose can still find it. A repository's `env` stays, because its tests need it, so put no key there that the model's provider may not see |
| Code in the change runs outside the sandbox | Git hooks and settings from a draft are never used. What installs packages runs on your default branch, before the draft is there |
| A draft changes your CI | GitHub runs a changed workflow with your secrets as soon as it is pushed, so a draft that touches one is refused. If you set `workflows = true`, it is pushed only after a review, and nothing else stands before that run. A person merges it, unless you name `.github/workflows` in `only_hold_command` |
| A draft changes what is installed | Its check runs with the packages of your default branch, and a person has to merge it, unless you name the file in `only_hold_command`. GitHub's own checks install what it asks for, as they run its tests: give them no secrets |
| A draft changes who may merge | Everything in `.github`, `CODEOWNERS`, `shipru.toml` and whatever you name in `hold` waits for a person, except the workflows if you left them to `hold_command`. That program also sees the issue, so it can hold what an issue asks a person to merge |
| Something unreviewed is merged | The check, the review and the merge each name one commit, and it must be the last one. The App writes the verdict, so nobody else's counts. Where a branch has a merge queue GitHub can't ask for that verdict, and only Shipru's own steps stand behind it |
| A runaway bill | Each agent can have a limit for 24 hours. A crash loop can't spend past it |

## What it does not

- **A reviewer can be wrong,** or be talked into something by words in the code. Start with `level = "propose"`, where you merge.
- **The sandbox is the operating system's own.** A hole in the kernel is a hole in it. Shipru is no virtual machine.
- With `public_only = true`, an agent writes or reviews only when GitHub confirms both repositories are public before each session, so it skips Linear issues and `shipru try`.
- **An agent can repeat what it can read** to its own model. Don't keep secrets in the code.
- **On Ubuntu and on a Mac,** checks can't have a network of their own until you allow it. With `local_servers = true` they reach every server on the machine.
- **On Linux before 6.12,** a check can also reach a server that listens on a socket file outside `/run`, if you may.
- **Whoever can write to its folder or settings** controls it, as with any program of yours.
