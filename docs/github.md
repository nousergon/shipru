## Retry a stopped issue

When Shipru stops a GitHub issue, it takes the ready label off on its next look. To retry, edit the issue and add the ready label again once it has come off.

## Repairs after a review

Shipru prefers a writer from a family that already worked on the draft. If a repair would leave someone eligible to review it, Shipru keeps the draft even when the writer or reviewer is resting, has used up the daily budget or is switched off.

Shipru checks every writer in `roles.write` or allowed by the switches, applying each writer's `not_for` labels. If no writer from the original families can take the issue and a repair by another family would leave nobody eligible to review it, Shipru sets the draft aside only if a new draft can meet the review rules. The next writer starts from the latest default branch with the last review's findings. The `review_rounds` limit still applies.

Shipru keeps the draft if a person contributed or a writer's family is unknown.

## Follow up a used-up issue

When opening a successor, put `Parent: owner/repo#12` on its own unindented line. Shipru looks it up in the local ledger before the first session. An unknown, invalid or self reference gives a warning and zero inherited counts. Without that line, Shipru uses the most recent issue stopped as `used_up` in the last 14 days in the same target repository if it shares at least half the new issue's distinct paths under `## Files`. An empty list never matches. Ties go to the lowest item identifier.

The decision survives edits, restarts and new labels. A child of a used-up issue gets at most two more refused reviews and its own session limit. Once it too is used up, its successor stops before any session and needs a person.

To trace a successor, find the `lineage` entry in `shipru log owner/repo#13`. Match its parent and inherited counts to the same item's round in `shipru metrics --json`, then check the first session or the `used_up` stop.

## Let bots start work

To let a GitHub App start work by labelling issues, put `trusted = ["name[bot]"]` in each `[[repo]]` where it should count, or use `github.trusted` to trust it in every repository. If an issue in the shared tracker names another repository, the named repository's list applies.

## Reviews of other pull requests

With `review_label` set, that label on anyone else's pull request asks for a review, and new commits for another one, except in a draft or from a fork. If the pull request has a label in `unreviewed_labels` and `unreviewed_writers` isn't set, Shipru says once that it needs no review. To ask for one, change the complexity and remove and reapply the review label. A review comes as a comment, or through a program of yours (`verdict_command`). A review after a repair also gets what earlier ones found and what changed since. Your `rules_file` can say how much a later review looks at.

With `rules_answered` on, Shipru asks for answers in the pull request text before reviewing it. Only pull requests opened by `dependabot[bot]` are exempt. The limit on added lines still applies.
Review notes worth fixing later stay in the local ledger and appear with the session in `shipru metrics --json`, without going to GitHub or later agents.

## Filter text before posting

In `shipru.toml`, set `text_command` to a trusted program and its arguments, as shown beside `verdict_command` in [the example](../shipru.example.toml). It runs outside the sandbox. Shipru sends each pull request body, GitHub or Linear comment and verdict on standard input and uses standard output in its place. This includes `TEXT` for `verdict_command`. Shipru still applies length limits and adds the hidden comment mark afterwards. Omit the setting to leave the text alone.

Write UTF-8 and exit with zero within ten minutes, the same time as for `verdict_command`. If the program fails, times out or returns only whitespace for text with words, Shipru posts nothing and retries the step. It discards standard error and logs the failure without the text. The program may see the same text again after a crash.

## Refused text

If a router or provider refuses two drafts, the final allowed draft, or the last available review, Shipru stops with `content_refused`. The comment quotes up to 200 characters of the reason when readers may see the code. Change the text or correct the rule. For a GitHub issue, add the ready label again once it has come off. For a Linear issue or a pull request offered for review, remove the label and add it again.

## Let it merge

To let it merge too, `shipru app` makes a GitHub App of your own with one click, and keeps its key on your machine. Put the two lines it prints into `shipru.toml`, choose the repositories, and set `level = "land"`. `shipru doctor` then prints one command for an administrator. It adds the rule that GitHub merges nothing of Shipru's without its review, and leaves everyone else's changes alone. A branch with a merge queue needs no such rule, because GitHub can't ask for the review there: Shipru puts only what passed into the queue. From then on Shipru asks GitHub to merge what passed. Each repository can have its own level. An issue that GitHub shows as blocked by another waits until that one is closed.

## Linear

Your issues can be in Linear too: see `[linear]` in [shipru.example.toml](../shipru.example.toml).
