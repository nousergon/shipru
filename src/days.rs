//! What each day came to, for a database that keeps the days after the ledger's rounds are out of its reach.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeZone};
use serde::Serialize;
use serde_json::Value;
use shipru_core::{Role, Stage};

use crate::metrics::{Reviewed, Round, Session};

const HOUR: u64 = 3_600_000;
const LEVELS: std::ops::RangeInclusive<u8> = 1..=5;

fn labelled_level(labels: &[String]) -> Option<u8> {
    let mut levels = labels.iter().filter_map(|label| label.strip_prefix("level:"));
    let first = levels.next()?;
    if first.len() != 1 || levels.any(|level| level != first) {
        return None;
    }
    first.parse().ok().filter(|level| LEVELS.contains(level))
}

/// How large issues are, from 1 to 5, as another program rated them.
#[derive(Debug, Default)]
pub struct Levels(BTreeMap<String, u8>);

impl Levels {
    /// Reads `{"rows": [{"repo": "owner/name", "number": 12, "level": 3}]}`. A row in another form rates nothing, and a
    /// file in another form is `None`: an error of the reader could quote the file.
    pub fn parse(text: &str) -> Option<Self> {
        let file: Value = serde_json::from_str(text).ok()?;
        let rated = file.get("rows")?.as_array()?.iter().filter_map(|row| {
            let (repo, number) = (row.get("repo")?.as_str()?, row.get("number")?.as_u64()?);
            let level = u8::try_from(row.get("level")?.as_u64()?)
                .ok()
                .filter(|level| LEVELS.contains(level))?;
            Some((format!("{repo}#{number}").to_ascii_lowercase(), level))
        });
        Some(Self(rated.collect()))
    }
}

/// One day, model, role, size and repository. Every count is there, also a zero one, so a row can replace an older one.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Day {
    #[serde(flatten)]
    about: About,
    #[serde(flatten)]
    counts: Counts,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct About {
    /// Where this computer's clock is.
    date: String,
    /// Unknown for a pull request of others that named no writer.
    model: Option<String>,
    role: &'static str,
    /// The level, or `none`.
    complexity: String,
    repository: String,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Counts {
    sessions: u64,
    seconds: u64,
    findings: u64,
    tokens_in: u64,
    tokens_cached: u64,
    tokens_out: u64,
    cost_microusd: u64,
    unknown_cost_sessions: u64,
    unknown_token_sessions: u64,
    verdicts_pass: u64,
    verdicts_fail: u64,
    first_review_passed: u64,
    first_review_failed: u64,
    attempts: u64,
    merged: u64,
    stopped: u64,
    withdrawn: u64,
    redone: u64,
    retries_ours: u64,
    repaired_7d: u64,
    merged_unreviewed: u64,
    repaired_7d_unreviewed: u64,
    lines_added: u64,
    lines_removed: u64,
    aged_count: u64,
    aged_kept_lines: u64,
    aged_added_lines: u64,
    seconds_count: u64,
    landed_under_1h: u64,
    landed_1_4h: u64,
    landed_4_24h: u64,
    landed_over_24h: u64,
}

impl Counts {
    fn session(&mut self, Session { work, .. }: &Session) {
        self.sessions += 1;
        self.seconds += u64::from(work.took.0);
        self.findings += u64::from(work.findings.unwrap_or(0));
        self.cost_microusd += work.cost.unwrap_or(0);
        self.unknown_cost_sessions += u64::from(work.cost.is_none());
        self.unknown_token_sessions += u64::from(work.tokens.is_none());
        let tokens = work.tokens.unwrap_or_default();
        self.tokens_in += tokens.input;
        self.tokens_cached += tokens.cached;
        self.tokens_out += tokens.output;
    }

    fn verdict(&mut self, &Reviewed { first, refused, .. }: &Reviewed) {
        self.verdicts_pass += u64::from(!refused);
        self.verdicts_fail += u64::from(refused);
        self.first_review_passed += u64::from(first && !refused);
        self.first_review_failed += u64::from(first && refused);
    }

    fn end(&mut self, round: &Round, ended: u64) {
        let unreviewed = round.reviews.iter().all(|review| review.refused);
        let repaired = round.followed.is_some_and(|followed| followed.repaired);
        self.attempts += 1;
        self.stopped += u64::from(round.stage == Stage::Stopped);
        self.withdrawn += u64::from(round.stage == Stage::Withdrawn);
        self.redone += u64::from(round.redone);
        self.retries_ours += u64::from(round.faults.ours);
        self.repaired_7d += u64::from(repaired);
        self.repaired_7d_unreviewed += u64::from(repaired && unreviewed);
        if round.stage != Stage::Landed {
            return;
        }
        self.merged += 1;
        self.merged_unreviewed += u64::from(unreviewed);
        self.lines_added += u64::from(round.added);
        self.lines_removed += u64::from(round.removed);
        if let Some(aged) = round.aged {
            self.aged_count += 1;
            self.aged_kept_lines += u64::from(aged.kept);
            self.aged_added_lines += u64::from(aged.added);
        }
        if let Some(took) = ended.checked_sub(round.taken) {
            self.seconds_count += 1;
            *match took / HOUR {
                0 => &mut self.landed_under_1h,
                1..4 => &mut self.landed_1_4h,
                4..24 => &mut self.landed_4_24h,
                _ => &mut self.landed_over_24h,
            } += 1;
        }
    }
}

/// A session counts on the day it ended, a verdict on the day it was given, and an issue on the day it ended.
pub fn days<Zone: TimeZone>(rounds: &[Round], levels: &Levels, zone: &Zone) -> Vec<Day>
where
    Zone::Offset: std::fmt::Display,
{
    let mut days = BTreeMap::<About, Counts>::new();
    for round in rounds {
        let (issue, code) = round.item.split_once(':').unwrap_or((&round.item, ""));
        let tracker = issue.split('#').next().unwrap_or(issue);
        let level = labelled_level(&round.labels).or_else(|| levels.0.get(&issue.to_ascii_lowercase()).copied());
        let mut count = |at: u64, role, model: Option<&str>, add: &dyn Fn(&mut Counts)| {
            let Some(time) = i64::try_from(at).ok().and_then(DateTime::from_timestamp_millis) else {
                return;
            };
            let about = About {
                date: time.with_timezone(zone).format("%F").to_string(),
                model: model.filter(|model| !model.trim().is_empty()).map(str::to_owned),
                role,
                complexity: level.map_or_else(|| "none".to_owned(), |level| level.to_string()),
                repository: if code.is_empty() { tracker } else { code }.to_owned(),
            };
            add(days.entry(about).or_default());
        };
        for session in &round.sessions {
            let role = match session.work.role {
                Role::Writer => "writer",
                Role::Reviewer => "reviewer",
            };
            count(session.at, role, Some(&session.work.agent.model), &|day| {
                day.session(session);
            });
        }
        for review in &round.reviews {
            count(review.at, "reviewer", Some(&review.reviewer), &|day| {
                day.verdict(review)
            });
            // Others say only which families wrote theirs, not which model.
            if !round.offered {
                count(review.at, "writer", Some(&review.writer), &|day| day.verdict(review));
            }
        }
        let writer = round.sessions.iter().rfind(|session| session.work.role == Role::Writer);
        if let (Some(ended), Some(writer), false) = (round.ended, writer, round.offered) {
            count(ended, "writer", Some(&writer.work.agent.model), &|day| {
                day.end(round, ended);
            });
        }
    }
    let day = |(about, counts)| Day { about, counts };
    days.into_iter().map(day).collect()
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use serde_json::json;
    use shipru_core::{Agent, Event, Item, ItemId, MergedBy, Seconds, StopReason, Tokens, Work};

    use super::*;
    use crate::{ledger::Entry, metrics::Metrics};

    fn worked(role: Role, model: &str) -> Event {
        Event::Worked(Work {
            trace: None,
            ended: Some(true),
            role,
            agent: Agent {
                name: "a".into(),
                program: "p".into(),
                model: model.into(),
                family: "f".into(),
            },
            instructions: String::new(),
            took: Seconds(60),
            tokens: (role == Role::Writer).then_some(Tokens {
                input: 10,
                output: 3,
                cached: 4,
            }),
            cost: (role == Role::Writer).then_some(5),
            findings: (role == Role::Reviewer).then_some(2),
            notes: vec![],
        })
    }

    fn rounds(events: Vec<(u64, Event)>) -> Vec<Round> {
        let id: ItemId = "Ada/plans#7:ada/code".parse().unwrap();
        let mut before = None;
        let mut entries = vec![];
        for (at, event) in events {
            let after = Item::after(before.as_ref(), &event, at).unwrap();
            before = Some(after.clone());
            entries.push(Entry {
                id: id.clone(),
                at,
                event,
                after,
            });
        }
        Metrics::of(&entries, 0, u64::MAX).rounds
    }

    #[test]
    fn a_stopped_round_loses_its_level_when_the_file_changes() {
        let file = Levels::parse(r#"{"rows": [{"repo": "ada/plans", "number": 7, "level": 4}]}"#).unwrap();
        let empty = Levels::default();
        for (labels, levels, expected) in [
            (vec!["bug", "level:3"], &empty, "3"),
            (vec!["level:2"], &file, "2"),
            (vec!["level:5", "level:5"], &file, "5"),
            (vec!["level:1", "level:2"], &file, "4"),
            (vec!["level:9"], &file, "4"),
            (vec!["level:x"], &file, "4"),
            (vec!["level:02"], &empty, "none"),
        ] {
            let rounds = rounds(vec![
                (
                    1,
                    Event::Admitted {
                        label: "1".into(),
                        labels: labels.into_iter().map(String::from).collect(),
                    },
                ),
                (
                    2,
                    Event::Started {
                        writer: "a".into(),
                        wishes: 0,
                        digest: None,
                        anew: false,
                    },
                ),
                (3, worked(Role::Writer, "one")),
                (
                    4,
                    Event::Stopped {
                        why: StopReason::OutOfAttempts,
                    },
                ),
            ]);
            let rows = days(&rounds, levels, &chrono::Utc);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].counts.stopped, 1);
            assert_eq!(rows[0].about.complexity, expected);
        }
    }

    /// Taken a minute before midnight, reviewed a minute after it, and merged two hours after it was taken.
    #[test]
    fn a_day_counts_what_belongs_to_another_day_model_or_size() {
        let midnight = 1_798_790_400_000; // 2027-01-01T08:00:00Z, which is midnight at eight hours behind UTC
        let head = || "a".to_owned();
        let events = vec![
            (
                midnight - 60_000,
                Event::Admitted {
                    label: "1".into(),
                    labels: vec![],
                },
            ),
            (
                midnight - 50_000,
                Event::Started {
                    writer: "a".into(),
                    wishes: 0,
                    digest: None,
                    anew: false,
                },
            ),
            (midnight - 1000, worked(Role::Writer, "one")),
            (
                midnight,
                Event::Committed {
                    head: head(),
                    files: 1,
                    added: 20,
                    removed: 3,
                    answers: String::new(),
                },
            ),
            (midnight, Event::CheckPassed { head: head() }),
            (midnight + 60_000, worked(Role::Reviewer, "two")),
            (
                midnight + 60_000,
                Event::Approved {
                    head: head(),
                    by: "b".into(),
                },
            ),
            (
                midnight + 2 * HOUR,
                Event::Merged {
                    by: MergedBy::Shipru,
                    head: head(),
                    commit: "b".into(),
                },
            ),
        ];
        let levels = r#"{"rows": [{"repo": "ada/Plans", "number": 7, "level": 4}, {"repo": "ada/plans", "number": 7, "level": 9}, ["ada/plans", 7, 3], 3]}"#;
        let zone = FixedOffset::west_opt(8 * 3600).unwrap();
        let days = days(&rounds(events), &Levels::parse(levels).unwrap(), &zone);
        let some: Vec<_> = days
            .iter()
            .map(|day| {
                let mut day = serde_json::to_value(day).unwrap();
                day.as_object_mut().unwrap().retain(|_, value| *value != json!(0));
                day
            })
            .collect();
        let about = |date, model, role| json!({"date": date, "model": model, "role": role, "complexity": "4", "repository": "ada/code"});
        let with = |mut about: Value, counts: Value| {
            about
                .as_object_mut()
                .unwrap()
                .extend(counts.as_object().unwrap().clone());
            about
        };
        assert_eq!(
            some,
            [
                with(
                    about("2026-12-31", "one", "writer"),
                    json!({"sessions": 1, "seconds": 60, "tokens_in": 10, "tokens_cached": 4, "tokens_out": 3, "cost_microusd": 5}),
                ),
                with(
                    about("2027-01-01", "one", "writer"),
                    json!({"verdicts_pass": 1, "first_review_passed": 1, "attempts": 1, "merged": 1, "lines_added": 20,
                        "lines_removed": 3, "seconds_count": 1, "landed_1_4h": 1}),
                ),
                with(
                    about("2027-01-01", "two", "reviewer"),
                    json!({"sessions": 1, "seconds": 60, "findings": 2, "unknown_cost_sessions": 1,
                        "unknown_token_sessions": 1, "verdicts_pass": 1, "first_review_passed": 1}),
                ),
            ]
        );
    }
}
