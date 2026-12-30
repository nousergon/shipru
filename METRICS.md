# Shipru metrics

1. Does it finish work? Compare `landed` and `already_done` with `taken`.
2. How fast? Check `median_seconds_to_land` and `longest_review_wait_seconds`.
3. How good? Compare `standing` with `aged`, then check `unaided` and `redone`.
4. At what cost? Read `cost` alongside `unknown_cost`.
5. What stops it? Look at `stopped`, `why`, `faults` and `trouble`.

`shipru metrics --json` groups ledger entries into rounds. Labelling an issue again starts another round.
Timestamps use milliseconds since 1970 UTC. A null means unavailable or inapplicable.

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
- `ended` records when it finished.
- `offered` flags outside review requests.
- `stage` names the latest step. `why` explains a stop.
- `trouble` names the latest unresolved fault of ours.
- `tries` counts consecutive failures of ours without progress.
- `unaided` and `redone` flag the outcomes defined above.
- `edited` flags a merge matching no recorded draft.
- `aged` records the two-week check. `added` counts lines introduced by the merge. `kept` counts those still present.
- `drafts` counts drafts committed.
- `files` counts files changed in the selected draft.
- `added` counts lines inserted in that draft.
- `removed` counts lines deleted in it.
- `seconds` measures seconds in each active stage.
- `faults` counts failures as above.
- `failures` records each failure’s time (`at`), `stage`, responsibility (`whose`), cause (`what`) and `agent`. `said` holds the words of a writer that changed nothing.
- `sessions` lists each `role`, `agent` (`name`, `program`, `model`, `family`), `instructions` hash and reported `tokens` and `cost` as above. `took` measures session duration in seconds. `findings` counts defects. Optional `notes` give `file`, `line` number, `problem` and `rule`.
- `reviews` lists verdict times (`at`), `writer` or outside families, `reviewer` and the verdict. `added` counts lines inserted in the reviewed draft (unknown for outside requests). `first` flags the item’s first verdict across rounds. `refused` flags rejection, and `findings` then holds what the review said: one line each, with file, line and problem. `began` is when the draft's writer began, and `answers` its sanitized handover, including any rule answers, both unknown for outside requests.

## Writer handover rollout

Record the UTC time the new writer starts serving work as `activation` in epoch milliseconds.
Keep the rollout record private. Save one `shipru metrics --json` snapshot as `metrics.json`.
From that snapshot record a real post-activation draft's `answers`, `began`, writer, reviewer and first
verdict. Use the same snapshot for the counts below. Format 2 puts ownership on the round as
`offered`. Where review rows carry `whose`, retain it so thread authors stay separate.

```sh
jq -e --argjson activation "$activation" '
  def timestamp: type == "number" and . >= 0 and . == floor;
  def named: type == "string" and test("\\S");
  def counts: {passes: map(select(.refused == false)) | length, total: length};
  if ($activation | timestamp | not) then error("Invalid activation time") else . end
  | [.rounds[] as $round | $round.reviews[]
     | if (.first | type) != "boolean" then error("Missing first verdict flag") else select(.first) end
     | if has("whose") then .
       elif ($round.offered | type) == "boolean" then .whose = (if $round.offered then "thread" else "shipru" end)
       else error("Missing review ownership") end
     | if (.whose | named) and (.reviewer | named)
          and ((.writer | named) or (.whose == "thread" and .writer == ""))
          and (.refused | type == "boolean") and (.began == null or (.began | timestamp))
       then . else error("Invalid first verdict") end]
  | group_by(.whose, .writer, .reviewer)[]
  | .[0] as $row
  | {whose: $row.whose, writer: $row.writer, reviewer: $row.reviewer} +
    (if $row.whose == "shipru" then
       {before: (map(select(.began != null and .began < $activation)) | counts),
        after: (map(select(.began != null and .began >= $activation)) | counts),
        unknown: (map(select(.began == null)) | counts)}
     else counts end)
' metrics.json
```
