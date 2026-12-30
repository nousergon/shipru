# Run Shipru on GitHub

## Start with a label

[Sign in and start Shipru](../README.md#run-it-on-github). If GitHub shows that another issue blocks yours, Shipru waits until that issue closes.

To ask for changes, leave a review on the latest commit of the pull request. Shipru follows your request if you have write access and the issue has a try left. Until you dismiss the review, every later draft and review gets your instructions. They take priority over the issue.

## Let bots start work

To let a GitHub App start work by labelling issues, add `trusted = ["name[bot]"]` to each `[[repo]]` where you trust it. Use `github.trusted` to trust it in every repository.

If an issue in a shared tracker names another repository, Shipru uses that repository's list.

## Review other pull requests

Set `review_label` and put that label on someone else's pull request to ask for one review. This works for drafts and pull requests from forks, too.

Shipru does not follow new pushes on drafts, pull requests from forks, or pull requests targeting a branch other than the default. It also stops following pushes when the review rounds run out. Remove and reapply the label to ask for another review.

If the pull request has a label in `unreviewed_labels`, Shipru says once that it needs no review. To ask for one, change the complexity, then remove and reapply the review label.

Shipru posts the review as a comment or sends it to your program through `verdict_command`. After a fix, the reviewer sees earlier findings and what changed since. Use `rules_file` to limit what later reviews cover.

Notes for later fixes stay in the local ledger. Find them with the session in `shipru metrics --json`. Shipru sends them neither to GitHub nor to later agents.

## Let Shipru merge

1. Run `shipru app` to create your own GitHub App. Its key stays on your machine.
2. Copy the two lines it prints into `shipru.toml`. Choose the repositories and set `level = "land"`. Each repository can have its own level.
3. For branches without a merge queue, run `shipru doctor`. Have an administrator run the command it prints. This adds a rule that requires Shipru's review before GitHub can merge a change from Shipru. The rule leaves everyone else's changes alone.

GitHub can't require the review on branches with a merge queue. Shipru puts only changes that passed into the queue.

Once set up, Shipru asks GitHub to merge changes that passed.

## Linear

Shipru can also work on issues from Linear. See `[linear]` in [shipru.example.toml](../shipru.example.toml).

## When Shipru stops

Shipru stops with `content_refused` if a router or provider refuses any of the following:

- Two drafts
- The last allowed draft
- The last available review

If readers can see the code, the comment quotes up to 200 characters of the reason. Change the text or correct the rule. Then remove the label and add it again.
