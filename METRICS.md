# Shipru metrics

1. Does it finish work? Compare `landed` and `already_done` with `taken`.
2. How fast? Check `median_seconds_to_land` and `longest_review_wait_seconds`.
3. How good? Compare `standing` with `aged`, then check `unaided` and `redone`.
4. At what cost? Read `cost` alongside `unknown_cost`.
5. What stops it? Look at `stopped`, `why`, `faults` and `trouble`.

`shipru metrics --json` groups ledger entries into rounds. Labelling an issue again starts another round.
Timestamps use milliseconds since 1970 UTC. A null means unavailable or inapplicable.

## `github_limit`

GitHub's hourly `core` request allowance (`limit`), requests left (`remaining`), when it resets
(`resets_at`) and when the worker saw the answer (`read_at`). Across installations the smallest
fraction left counts until its reset. The worker saves readings from GitHub answers at most once
a minute in `github-limit.json` beside the ledger. Metrics reads only that file for this field.
It reports null if the file is missing, unreadable, invalid or past the reset.

## `traces`

For each UTC start date, `saved` and `failed` count trace saves from agent sessions recorded in the period. Sessions without a configured store are excluded.

## `switches`

Who works now, from the settings and the file that `[switches]` names. Missing without `[switches]`.

- `allowed` lists everyone the file may choose to `write` and to `review`, and the highest `parallel`.
- `settings` and `now` show the same three, as the settings have them and as they hold at this moment.
- `chosen` is true while a choice from the file counts.
- `best_first` is true while the results of `shipru compare` order the writers instead of the lists. A choice that names writers ends that.
- `wrong` says why the file doesn't count, or is null.

## `total`

Counts cover issue rounds. Outside pull requests contribute only to `reviewed`, `faults.ours` and `used`.

- `taken` counts rounds started.
- `landed` counts rounds merged.
- `unaided` counts rounds Shipru merged without anyone sending the work back or requesting changes.
- `redone` counts rounds where repeated review refusals made the writer start over.
- `already_done` counts rounds where a reviewer agreed nothing needed changing.
- `reviewed` counts outside pull request rounds that reached a verdict.
- `stopped` counts rounds Shipru gave up on.
- `withdrawn` counts rounds cancelled by closing or unlabelling.
- `unfinished` counts rounds still open.
- `ready` counts rounds ready to start or resume.
- `awaiting_review` counts drafts currently in review.
- `longest_review_wait_seconds` measures seconds since the oldest current review wait began.
- `median_seconds_to_land` gives the middle label-to-merge time in seconds (upper middle for even counts).
- `followed` counts merged rounds checked after seven days.
- `reverted` counts those explicitly reverted on the default branch in those seven days.
- `repaired` counts those with a first-parent commit strictly after the merge and through exactly seven elapsed days that edits a line credited to the merge. Its subject must start with `fix(`, `fix:` or `fix!` (ignoring case), or it must be the merge commit of a GitHub pull request that closes an issue labelled exactly `bug`.
- `aged` counts merged rounds checked after two weeks that added lines.
- `standing` counts those retaining at least half their additions. Survival cannot prove correctness.
- `faults` groups failures by cause.
- `used` totals agent work, including failed sessions.

## `models`

- `model` names the model.
- `role` separates writer and reviewer rows.
- `used` totals sessions for this pairing.
- `ended` counts finished rounds where this model wrote the selected draft, excluding `already_done`.
- `landed` counts those merged.
- `aged` counts those included in the two-week comparison.
- `standing` counts those passing it.

These four outcome counts stay zero for reviewers. Shipru selects the merged draft if it recognizes the commit, otherwise the latest draft.

The following counts apply to the selected writer and each reviewer model that approved the merged commit.

- `followed` counts changes checked after seven days.
- `reverted` counts those explicitly reverted as defined in `total`.
- `repaired` counts those repaired under the same rule as in `total`.

## `used`

- `sessions` counts agent runs.
- `seconds` sums session durations in seconds.
- `tokens` sums reported token counts.
- `cost` sums reported charges in millionths of a US dollar.
- `unknown_tokens` counts sessions missing token reports.
- `unknown_cost` counts sessions missing charges.

Missing reports are excluded. Even a zero sum cannot tell you what unreported work cost.

## `tokens`

- `input` counts tokens received.
- `output` counts tokens generated.
- `cached` counts input tokens read from cache.

## `faults`

- `ours` counts failures in Shipru or its environment, including provider outages and timeouts.
- `draft` counts draft failures such as failed checks or review findings.
- `issue` counts problems with the request itself.

## `rounds`

- `item` identifies the issue or pull request. `labels` lists its starting labels.
- `taken` records when the round began.
- `began` records the first writer start in the round in UTC epoch milliseconds, or `null` if no writer started.
- `waits_for_person` flags a landing commit that needs a person to merge it. It is false without a recorded wait for that commit.
- `ended` records when it finished.
- `offered` flags outside review requests.
- `pull` is the number of the pull request Shipru opened or was asked to review, or `null` if unknown. Older issue rounds use the number recorded when the verdict was delivered.
- `stage` names the latest step. `why` explains a stop.
- `parent` names the issue found in the ledger by declaration or file overlap, or is `null`.
- `lineage_depth` counts parent links, starting at zero.
- `inherited_refusals` counts the parent's lifetime refusals at lookup. Subtract it from `refusals_ever` for this issue's own refusals.
- `inherited_sessions` counts the parent's lifetime sessions included in `sessions_ever`. Both inherited counts are zero for older records.
- `needs_person` is true when the lineage has used up its extra allowance and this successor stopped before work.
- `refusals_ever` counts reviews that turned the item down through this round, including earlier rounds and inherited refusals.
- `sessions_ever` counts writer and reviewer sessions through this round, excluding sessions broken off by Shipru or its infrastructure.
- `used_up` is true when a lifetime limit stopped this round.
- `trouble` names the latest unresolved fault of ours.
- `tries` counts consecutive failures of ours without progress.
- `unaided` and `redone` flag the outcomes defined above.
- `edited` flags a merge matching no recorded draft.
- `followed` is null until the seven-day check, then records `reverted` and `repaired` as independent booleans.
- `aged` records the two-week check. `added` counts lines introduced by the merge. `kept` counts those still present.
- `drafts` counts drafts committed.
- `files` counts files changed in the selected draft.
- `added` counts lines inserted in that draft.
- `removed` counts lines deleted in it.
- `seconds` measures seconds in each active stage.
- `faults` counts failures as above.
- `failures` records each failure’s time (`at`), `stage`, responsibility (`whose`), cause (`what`) and `agent`. `said` holds the words of a writer that changed nothing.
- `sessions` records when each session ended (`at`), the time of its ledger entry in milliseconds since 1970 UTC. It lists each `role`, `agent` (`name`, `program`, `model`, `family`), `instructions` hash and reported `tokens` and `cost` as above. When recorded, the session’s `ended` flag says whether it ended by itself. `took` measures session duration in seconds. `findings` counts defects. Optional `notes` give `file`, `line` number, `problem` and `rule`.
- `reviews` lists verdict times (`at`), `writer` or outside families, `reviewer` and the verdict. `added` counts lines inserted in the reviewed draft (unknown for outside requests). `first` flags the item’s first verdict across rounds. `second` flags a second review after the first reviewer passed the same commit. On the first review of that commit, `missed` is true if the second reviewer found a fault, false if both passed, and null without a second verdict. `refused` flags rejection, and `findings` then holds what the review said: one line each, with file, line and problem. `began` is when the draft's writer began, and `answers` its sanitized handover including any rule answers, both unknown for outside requests.

## `days`

One row for each date, model, role, complexity and repository, for a database that keeps the days. A row holds all of its counts, so it can replace an older one. With `--days`, the first date may be incomplete.

- `date` is the day where this computer's clock is, which `TZ` can set. A session counts on the day it ended, a verdict on the day it was given, and an issue on the day it ended.
- `model` is null if unknown. `role` is `writer` or `reviewer`. `repository` is the one that changes.
- `complexity` comes from the round's `level:1` to `level:5` label. If the level is missing, malformed or conflicting, the file named by `--levels` decides. Without either source, it is `none`.
- `sessions`, `seconds`, `findings`, `tokens_in`, `tokens_cached`, `tokens_out` and `cost_microusd` sum the sessions as in `used`. `unknown_cost_sessions` and `unknown_token_sessions` count those that reported none.
- `verdicts_pass` and `verdicts_fail` count verdicts, for the reviewer who gave them and for the writer who got them. `first_review_passed` and `first_review_failed` count only each item's first. A writer of an outside pull request gets no row.

The rest counts issues for the last writer of each.

- `attempts` counts all that ended. `merged`, `stopped` and `withdrawn` say how, and `redone` is as above.
- `retries_ours` sums failures of ours.
- `repaired_7d` counts those repaired within seven days. `merged_unreviewed` and `repaired_7d_unreviewed` count those that no review passed.
- `lines_added` and `lines_removed` sum the lines of merged drafts.
- `aged_count` counts merged issues after the two-week check. `aged_kept_lines` and `aged_added_lines` sum its `kept` and `added`.
- `seconds_count` counts merged issues with a known duration. `landed_under_1h`, `landed_1_4h`, `landed_4_24h` and `landed_over_24h` split them by it.

## Writer handover rollout

When the new writer starts serving drafts, run `(set -C; date -u +%s%3N > activation)` in a
private directory. Keep that timestamp across restarts. After the first new draft receives a
first verdict, run this there to save its handover and verdict with counts from the same snapshot.
Format 2 has `offered` on the round in place of `whose` on the review.

```sh
record=$(mktemp ./rollout.XXXXXXXX) || exit 1
shipru metrics --json | jq -e --argjson activation "$(cat activation)" '
  def time: type == "number" and . >= 0 and . == floor;
  def counts: {passes: map(select(.refused == false)) | length, total: length};
  if ($activation | time | not) then error("Invalid activation") else . end
  | [.rounds[] as $r | $r.reviews[]
     | if (.first | type) == "boolean" then select(.first) else error("Invalid first flag") end
     | if has("whose") then . elif $r.offered == true then .whose = "thread"
       elif $r.offered == false then .whose = "shipru" else error("Missing ownership") end
     | if (.whose == "shipru" or .whose == "thread") and (.writer | type == "string")
          and (.whose == "thread" or (.writer | test("\\S")))
          and (.reviewer | type == "string" and test("\\S")) and (.refused | type == "boolean")
          and (.began == null or (.began | time)) then . else error("Invalid verdict") end]
  | {activation: $activation,
     sample: (map(select(.whose == "shipru" and .began >= $activation and
                         (.answers | strings | test("(^|\n)Consumers:")))) | min_by(.at)
              // error("No handover with a first verdict yet")),
     pairs: [group_by(.whose, .writer, .reviewer)[] | (.[0] | {whose, writer, reviewer}) +
       (if .[0].whose == "thread" then counts else
          {before: (map(select(.began != null and .began < $activation)) | counts),
           after: (map(select(.began >= $activation)) | counts),
           unknown: (map(select(.began == null)) | counts)} end)]}
' > "$record" && mv "$record" rollout.json
```
