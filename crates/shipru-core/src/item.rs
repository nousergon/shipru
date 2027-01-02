use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
};

use serde::{Deserialize, Serialize};

use crate::{Action, Draft, Event, Fault, MergedBy, Ours, Unreviewed};

/// What the tracker of an issue in Linear starts with. The key of its team follows. No GitHub account has a dot in its name.
pub const LINEAR: &str = "linear.app/";

/// One issue, written `owner/name#12`. If it asks for a change in another
/// repository than its own, that one follows: `owner/name#12:owner/other`. `ENG-12` in
/// Linear is `linear.app/eng#12:owner/name`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId {
    tracker: String,
    number: u64,
    repo: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{0:?} is not an issue. Write it as owner/name#12")]
pub struct NotAnItemId(String);

impl ItemId {
    /// The repository that changes.
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// The repository that holds the issue.
    pub fn tracker(&self) -> &str {
        &self.tracker
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    /// The issue in the words of its tracker, which makes them a link: `owner/name#12`, or `ENG-12` in Linear.
    pub fn issue(&self) -> String {
        match self.tracker.strip_prefix(LINEAR) {
            Some(team) => format!("{}-{}", team.to_uppercase(), self.number),
            None => format!("{}#{}", self.tracker, self.number),
        }
    }

    /// A short name for branches and folders, never the same for two issues that change one repository.
    pub fn key(&self) -> String {
        if self.tracker == self.repo {
            return self.number.to_string();
        }
        format!("{}/{}", self.tracker, self.number)
    }
}

impl FromStr for ItemId {
    type Err = NotAnItemId;

    fn from_str(text: &str) -> Result<Self, NotAnItemId> {
        let bad = || NotAnItemId(text.to_owned());
        let (tracker, rest) = text.split_once('#').ok_or_else(bad)?;
        let (number, repo) = rest.split_once(':').unwrap_or((rest, tracker));
        let canonical =
            number.starts_with(|c: char| matches!(c, '1'..='9')) && number.chars().all(|c| c.is_ascii_digit());
        if !is_repo(tracker) || !is_repo(repo) || !canonical {
            return Err(bad());
        }
        // GitHub ignores case in names, so two spellings must not become two items.
        Ok(Self {
            tracker: tracker.to_ascii_lowercase(),
            number: number.parse().map_err(|_| bad())?,
            repo: repo.to_ascii_lowercase(),
        })
    }
}

/// Whether a text is `owner/name`. The parts become folders, so `..` is no name.
fn is_repo(text: &str) -> bool {
    let plain = |part: &str| {
        part.chars().any(|c| c != '.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    text.split_once('/')
        .is_some_and(|(owner, name)| plain(owner) && plain(name))
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.tracker, self.number)?;
        if self.repo == self.tracker {
            return Ok(());
        }
        write!(f, ":{}", self.repo)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Ready,
    Drafting,
    Checking,
    Reviewing,
    Landing,
    Landed,
    /// The code already did what the issue asks.
    AlreadyDone,
    /// Somebody else's pull request has its review.
    Reviewed,
    Stopped,
    Withdrawn,
}

impl Stage {
    pub const ALL: [Self; 10] = [
        Self::Ready,
        Self::Drafting,
        Self::Checking,
        Self::Reviewing,
        Self::Landing,
        Self::Landed,
        Self::AlreadyDone,
        Self::Reviewed,
        Self::Stopped,
        Self::Withdrawn,
    ];

    /// Shipru still has something to do.
    pub fn unfinished(self) -> bool {
        matches!(
            self,
            Self::Ready | Self::Drafting | Self::Checking | Self::Reviewing | Self::Landing
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Drafting => "drafting",
            Self::Checking => "checking",
            Self::Reviewing => "reviewing",
            Self::Landing => "landing",
            Self::Landed => "landed",
            Self::AlreadyDone => "already_done",
            Self::Reviewed => "reviewed",
            Self::Stopped => "stopped",
            Self::Withdrawn => "withdrawn",
        }
    }
}

/// Where an item is, computed only from its events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub stage: Stage,
    /// The act of labelling that this round of work answers.
    pub label: String,
    /// Set for a pull request that somebody else offered for review: whose models wrote it.
    pub offered: Option<Vec<String>>,
    pub base: Option<String>,
    pub base_change: Option<String>,
    pub off_default: bool,
    pub lineage: Option<crate::spec::Lineage>,
    pub refusals_ever: u32,
    pub sessions_ever: u32,
    pub used_up: bool,
    pub rejected_words: Option<[u8; 32]>,
    pub drafted_words: Option<[u8; 32]>,
    /// Until a writer answers the edited issue, even if the first attempt fails.
    pub issue_changed: bool,
    /// A failure immediately after Worked tells us whether that session was cut short.
    old_work: bool,
    /// Drafts of this version that failed since the issue was last labelled.
    pub failed_drafts: u32,
    /// Drafts in a row that changed nothing without claiming the work was done.
    pub empty_drafts: u32,
    /// What the draft was not at fault for: the code moved on, or a person wants it otherwise. The first of each costs no
    /// attempt.
    pub excused: Vec<Draft>,
    /// The agent that wrote the draft, or is writing it.
    pub writer: Option<String>,
    /// The commit under check, review or landing. A failed draft has none.
    pub head: Option<String>,
    /// The writer says that `head` already does what the issue asks, so there is nothing to merge.
    pub no_change: bool,
    /// What the writer of `head` says about it.
    pub answers: String,
    /// What the next writer should fix.
    pub findings: Option<String>,
    /// The reviews in a row that turned this version down.
    pub turned_down: Vec<TurnedDown>,
    /// What reviews found when the issue was last worked on. The next writer hears it, however that round ended.
    pub given_up: Vec<String>,
    /// For each reviewer without a usable verdict on `head`, the last failure in milliseconds and the count.
    /// The first failure delays a retry. The second rules the reviewer out for this version.
    pub no_verdict: BTreeMap<String, (u64, u32)>,
    /// Reviewers who refused the text on this version.
    pub refused_by: BTreeSet<String>,
    /// When a reviewer last ran on this version, including sessions that failed for other reasons.
    pub last_review: Option<u64>,
    /// Drafts refused since the issue was last labelled.
    pub refused_drafts: u32,
    /// What the provider said if it refused the last draft or review. Never sent to another agent.
    pub content_refused: Option<String>,
    /// Who reviewed `head`, or why nobody did. It passed, unless an offered one has `findings`.
    pub review: Option<Review>,
    /// Who passed this head while it waits for a second opinion.
    pub passed_once: Option<String>,
    /// The current landing commit needs a person to merge it.
    pub waits_for_person: bool,
    /// Shipru asked GitHub to merge `head`.
    pub asked: bool,
    /// The pull request for which the operator's own program has the verdict on `head`.
    pub told: Option<u64>,
    /// The operator's refusals stand until a reviewer gives a new verdict.
    refusals: Vec<(String, u64, String)>,
    /// How often the newest code was merged in after a review.
    pub caught_up: u32,
    /// Something Shipru meant to do on GitHub and hasn't confirmed.
    pub pending: Option<Action>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnedDown {
    pub head: String,
    pub by: Option<String>,
    pub findings: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Review {
    /// This agent.
    By(String),
    Skipped(Unreviewed),
}

/// An event that can't follow what happened before. It is a bug in Shipru, never in the item.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{event} can't happen to an item that is {}", .stage.map_or("not in the ledger", Stage::name))]
pub struct Illegal {
    pub stage: Option<Stage>,
    pub event: String,
}

impl Item {
    /// The reviews that turned a pull request down and whose findings its author got. One that ended after a push didn't.
    fn heard(&self) -> Vec<TurnedDown> {
        let mut all = self.turned_down.clone();
        if self.findings.is_some() && self.stage != Stage::Reviewed {
            all.pop();
        }
        all
    }

    pub fn refusal(&self, head: &str, pull: u64) -> Option<&str> {
        self.refusals
            .iter()
            .find(|(commit, number, _)| commit == head && *number == pull)
            .map(|(_, _, reason)| reason.as_str())
    }

    pub fn base_changed(&self, base: Option<&str>, change: Option<&str>, off_default: bool) -> bool {
        self.off_default != off_default
            || self.base.as_deref().is_some_and(|known| Some(known) != base)
            || self.base_change.as_deref() != change
    }

    /// What an item becomes. `None` is an issue the ledger has never seen.
    pub fn after(before: Option<&Self>, event: &Event, at: u64) -> Result<Self, Illegal> {
        let mut item = Self::advance(before, event, at)?;
        if item.stage != Stage::Reviewing {
            item.passed_once = None;
        }
        item.old_work = matches!(event, Event::Worked(work) if work.ended.is_none());
        match event {
            // Older ledgers started work without recording a parent decision.
            Event::Started { digest, .. } => {
                item.lineage.get_or_insert_default();
                item.drafted_words = *digest;
            }
            Event::Worked(work) if work.ended != Some(false) => item.sessions_ever += 1,
            Event::Failed {
                fault: Fault::Draft(Draft::ReviewFindings),
                ..
            } => item.refusals_ever += 1,
            Event::Failed { fault, detail, .. }
                if before.is_some_and(|item| item.old_work)
                    && (fault.cut_short()
                        || (*fault == Fault::Draft(Draft::CheckFailed)
                            && detail.starts_with(Fault::DISK_INTERRUPTION))) =>
            {
                item.sessions_ever -= 1;
            }
            _ => {}
        }
        Ok(item)
    }

    fn advance(before: Option<&Self>, event: &Event, at: u64) -> Result<Self, Illegal> {
        let illegal = || Illegal {
            stage: before.map(|item| item.stage),
            event: match event {
                Event::VerdictRefused { .. } => "VerdictRefused".into(),
                _ => format!("{event:?}"),
            },
        };
        let new = |stage, label: &String| Self {
            stage,
            label: label.clone(),
            offered: None,
            base: None,
            base_change: None,
            off_default: false,
            lineage: before.and_then(|item| item.lineage.clone()),
            refusals_ever: before.map_or(0, |item| item.refusals_ever),
            sessions_ever: before.map_or(0, |item| item.sessions_ever),
            used_up: before.is_some_and(|item| item.used_up),
            rejected_words: None,
            drafted_words: None,
            issue_changed: false,
            old_work: false,
            failed_drafts: 0,
            empty_drafts: 0,
            refused_drafts: 0,
            excused: vec![],
            writer: None,
            head: None,
            no_change: false,
            answers: String::new(),
            findings: None,
            turned_down: vec![],
            given_up: vec![],
            no_verdict: BTreeMap::new(),
            refused_by: BTreeSet::new(),
            last_review: None,
            content_refused: None,
            review: None,
            passed_once: None,
            waits_for_person: false,
            asked: false,
            told: None,
            refusals: before.map_or_else(Vec::new, |item| item.refusals.clone()),
            caught_up: 0,
            pending: None,
        };
        if let Event::Offered {
            label,
            head,
            families,
            base,
            base_change,
            off_default,
            ..
        } = event
        {
            return match before {
                Some(item) if item.offered.is_none() => Err(illegal()),
                _ => Ok(Self {
                    offered: Some(families.clone()),
                    base: base.clone(),
                    base_change: base_change.clone(),
                    off_default: *off_default,
                    head: Some(head.clone()),
                    pending: before.and_then(|item| item.pending),
                    turned_down: before.map(Self::heard).unwrap_or_default(),
                    ..new(Stage::Reviewing, label)
                }),
            };
        }
        let Some(item) = before else {
            return match event {
                Event::Admitted { label, .. } => Ok(new(Stage::Ready, label)),
                _ => Err(illegal()),
            };
        };
        let to = |stage| Self {
            stage,
            waits_for_person: false,
            ..item.clone()
        };
        let same_head = |head: &String| item.head.as_ref() == Some(head);
        let turned_down = |findings: &String, by: &Option<String>| {
            let last = TurnedDown {
                head: item.head.clone().unwrap_or_default(),
                by: by.clone(),
                findings: findings.clone(),
            };
            item.turned_down.iter().cloned().chain([last]).collect()
        };

        match (item.stage, event) {
            (Stage::Ready, Event::Lineage { lineage, .. }) if item.lineage.is_none() => Ok(Self {
                refusals_ever: lineage.inherited_refusals,
                sessions_ever: lineage.inherited_sessions,
                lineage: Some(lineage.clone()),
                ..item.clone()
            }),
            (Stage::Ready | Stage::Drafting, Event::Started { writer, anew: true, .. }) => Ok(Self {
                writer: Some(writer.clone()),
                findings: None,
                content_refused: None,
                failed_drafts: 0,
                empty_drafts: 0,
                refused_drafts: 0,
                turned_down: vec![],
                given_up: item.turned_down.iter().map(|one| one.findings.clone()).collect(),
                ..to(Stage::Drafting)
            }),
            (Stage::Ready | Stage::Drafting, Event::Started { writer, .. }) => Ok(Self {
                writer: Some(writer.clone()),
                ..to(Stage::Drafting)
            }),
            (
                Stage::Drafting,
                Event::Committed {
                    head, files, answers, ..
                },
            ) => Ok(Self {
                answers: answers.clone(),
                issue_changed: false,
                empty_drafts: 0,
                head: Some(head.clone()),
                no_change: *files == 0,
                no_verdict: BTreeMap::new(),
                refused_by: BTreeSet::new(),
                last_review: None,
                content_refused: None,
                review: None,
                asked: false,
                told: None,
                ..to(Stage::Checking)
            }),
            (Stage::Checking | Stage::Reviewing | Stage::Landing, Event::CaughtUp { head }) => Ok(Self {
                head: Some(head.clone()),
                no_verdict: BTreeMap::new(),
                refused_by: BTreeSet::new(),
                last_review: None,
                content_refused: None,
                review: None,
                asked: false,
                told: None,
                caught_up: item.caught_up + 1,
                ..to(Stage::Checking)
            }),
            (Stage::Checking, Event::CheckPassed { head }) if same_head(head) => Ok(to(Stage::Reviewing)),
            (Stage::Reviewing, Event::IssueChanged) if item.offered.is_none() && item.drafted_words.is_some() => {
                Ok(Self {
                    writer: None,
                    head: None,
                    issue_changed: true,
                    findings: Some(
                        "The issue's text changed while this was written. Go through all of it again and change what \
                         the draft still lacks."
                            .into(),
                    ),
                    ..to(Stage::Ready)
                })
            }
            (Stage::Reviewing, Event::PassedOnce { head, by })
                if same_head(head) && item.passed_once.is_none() && !by.trim().is_empty() =>
            {
                Ok(Self {
                    passed_once: Some(by.clone()),
                    ..item.clone()
                })
            }
            (Stage::Reviewing, Event::Approved { head, by }) if same_head(head) => Ok(Self {
                review: Some(Review::By(by.clone())),
                refusals: vec![],
                turned_down: vec![],
                ..to(Stage::Landing)
            }),
            (Stage::Reviewing, Event::ReviewSkipped { head, why }) if same_head(head) => Ok(Self {
                review: Some(Review::Skipped(*why)),
                ..to(Stage::Landing)
            }),
            (Stage::Landing, Event::AlreadyDone { head }) if same_head(head) && item.no_change => Ok(Self {
                pending: None,
                ..to(Stage::AlreadyDone)
            }),
            (
                Stage::Landing,
                Event::Merged {
                    head,
                    by: MergedBy::Shipru,
                    ..
                },
            ) if same_head(head) => Ok(Self {
                pending: None,
                ..to(Stage::Landed)
            }),
            // A person may merge any commit at any time. It has landed all the same.
            (
                _,
                Event::Merged {
                    head,
                    by: MergedBy::Person,
                    ..
                },
            ) => Ok(Self {
                head: Some(head.clone()),
                pending: None,
                ..to(Stage::Landed)
            }),

            // Its author mends it. All that is left to do here is to say what was found.
            (
                Stage::Reviewing,
                Event::Failed {
                    fault: Fault::Draft(_),
                    detail,
                    agent,
                },
            ) if item.offered.is_some() => Ok(Self {
                findings: Some(detail.clone()),
                turned_down: turned_down(detail, agent),
                review: agent.clone().map(Review::By),
                refusals: vec![],
                ..to(Stage::Landing)
            }),
            (Stage::Reviewing, Event::BaseDeclined) if item.off_default => Ok(to(Stage::Stopped)),
            (Stage::Landing, Event::VerdictRefused { head, pull, reason })
                if same_head(head) && item.refusal(head, *pull).is_none() =>
            {
                let mut refusals = item.refusals.clone();
                refusals.push((head.clone(), *pull, reason.clone()));
                Ok(Self {
                    refusals,
                    ..item.clone()
                })
            }
            (Stage::Landing, Event::MergeWait { head, waits_for_person }) if same_head(head) => Ok(Self {
                waits_for_person: *waits_for_person,
                ..item.clone()
            }),
            (Stage::Landing, Event::Told { head, pull }) if same_head(head) => Ok(Self {
                told: Some(*pull),
                ..item.clone()
            }),
            (Stage::Landing, Event::Answered { head, label }) if same_head(head) && item.offered.is_some() => {
                Ok(Self {
                    label: label.clone().unwrap_or_else(|| item.label.clone()),
                    ..to(Stage::Reviewed)
                })
            }
            (stage, Event::Failed { fault, detail, agent }) if stage.unfinished() => Ok(match (stage, fault) {
                (_, Fault::Ours(Ours::NoVerdict))
                | (Stage::Reviewing, Fault::Ours(Ours::OutOfTime | Ours::ContentRefused)) => {
                    let mut next = item.clone();
                    next.last_review = Some(at);
                    next.content_refused = (*fault == Fault::Ours(Ours::ContentRefused)).then(|| detail.clone());
                    if let Some(name) = agent {
                        let failure = next.no_verdict.entry(name.clone()).or_default();
                        *failure = (at, failure.1 + 1);
                        if next.content_refused.is_some() && !name.trim().is_empty() {
                            next.refused_by.insert(name.clone());
                        }
                    }
                    next
                }
                (Stage::Ready, Fault::Draft(_)) => return Err(illegal()),
                (Stage::Drafting, Fault::Ours(Ours::ContentRefused)) | (_, Fault::Draft(_)) => {
                    let what = match fault {
                        Fault::Draft(what) => Some(*what),
                        _ => None,
                    };
                    let excused = what.filter(|what| {
                        matches!(what, Draft::Conflict | Draft::ChangesAsked) && !item.excused.contains(what)
                    });
                    Self {
                        failed_drafts: item.failed_drafts + u32::from(excused.is_none()),
                        empty_drafts: match what {
                            Some(Draft::Empty) => item.empty_drafts + 1,
                            _ => 0,
                        },
                        excused: item.excused.iter().copied().chain(excused).collect(),
                        writer: None,
                        head: None,
                        turned_down: match what {
                            Some(Draft::ReviewFindings) => turned_down(detail, agent),
                            _ => item.turned_down.clone(),
                        },
                        findings: match what {
                            // The person may take it back, so each writer hears it from where it was said.
                            Some(Draft::ChangesAsked) => None,
                            Some(_) => Some(detail.clone()),
                            // The provider may have repeated job content. Keep only earlier findings here.
                            None => item.findings.clone(),
                        },
                        refused_drafts: item.refused_drafts + u32::from(what.is_none()),
                        content_refused: what.is_none().then(|| detail.clone()),
                        ..to(Stage::Ready)
                    }
                }
                (_, Fault::Ours(_)) => item.clone(),
                (_, Fault::Issue(_)) => to(Stage::Stopped),
            }),
            (stage, Event::Stopped { why }) if stage.unfinished() => Ok(Self {
                used_up: *why == crate::StopReason::UsedUp || item.used_up,
                ..to(Stage::Stopped)
            }),
            (stage, Event::RejectedWords { digest, label })
                if item.offered.is_none() && !item.turned_down.is_empty() =>
            {
                Ok(Self {
                    rejected_words: Some(*digest),
                    label: label.clone(),
                    ..to(if stage == Stage::Withdrawn {
                        Stage::Stopped
                    } else {
                        stage
                    })
                })
            }
            (stage, Event::Withdrawn { .. }) if stage.unfinished() || stage == Stage::Stopped => {
                Ok(to(Stage::Withdrawn))
            }
            (stage, Event::Relabelled { label, .. })
                if !stage.unfinished()
                    && item.offered.is_none()
                    && (*label != item.label || stage == Stage::Withdrawn) =>
            {
                Ok(Self {
                    pending: item.pending,
                    given_up: match item.turned_down.as_slice() {
                        [] => item.given_up.clone(),
                        all => all.iter().map(|one| one.findings.clone()).collect(),
                    },
                    ..new(Stage::Ready, label)
                })
            }

            (_, Event::Intended { action }) if item.pending.is_none() => Ok(Self {
                pending: Some(*action),
                ..item.clone()
            }),
            (_, Event::Settled { action, done, .. }) if item.pending == Some(*action) => Ok(Self {
                pending: None,
                asked: item.asked || (*done && *action == Action::Merge),
                ..item.clone()
            }),
            (Stage::Landed, Event::Followed { .. } | Event::Aged { .. }) => Ok(item.clone()),
            (Stage::Reviewing, Event::Worked(_)) => Ok(Self {
                last_review: Some(at),
                ..item.clone()
            }),
            // Work is recorded even if the item moved on, because it was still paid for.
            (_, Event::Worked(_)) => Ok(item.clone()),

            _ => Err(illegal()),
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{Cancelled, Issue, StopReason};

    fn after(events: &[Event]) -> Result<Item, Illegal> {
        let mut item = None;
        for event in events {
            item = Some(Item::after(item.as_ref(), event, 0)?);
        }
        Ok(item.unwrap())
    }

    fn admitted() -> Event {
        Event::Admitted {
            label: "1".into(),
            labels: vec!["ready".into()],
        }
    }

    fn committed(head: &str) -> Event {
        Event::Committed {
            head: head.into(),
            files: 1,
            added: 1,
            removed: 0,
            answers: String::new(),
        }
    }

    fn started() -> Event {
        Event::Started {
            writer: "one".into(),
            wishes: 0,
            digest: None,
            anew: false,
        }
    }

    fn failed(fault: Fault) -> Event {
        Event::Failed {
            fault,
            detail: "line 3 is wrong".into(),
            agent: Some("two".into()),
        }
    }

    /// Its label came off and on again before Shipru could record that it stopped.
    #[test]
    fn a_new_round_hears_nothing_of_what_was_wrong() {
        let withdrawn = Event::Withdrawn {
            why: Cancelled::Unlabelled,
        };
        let relabelled = |label: &str| Event::Relabelled {
            label: label.into(),
            labels: vec![],
        };
        let turned_down = [until_reviewing(), vec![failed(Fault::Draft(Draft::ReviewFindings))]].concat();
        let again = [turned_down, vec![withdrawn.clone(), relabelled("2")]].concat();
        assert_eq!(after(&again).unwrap().given_up, ["line 3 is wrong"]);
        let once_more = [again, vec![withdrawn, relabelled("3")]].concat();
        assert_eq!(after(&once_more).unwrap().given_up, ["line 3 is wrong"]);
    }

    fn until_reviewing() -> Vec<Event> {
        vec![
            admitted(),
            started(),
            committed("a"),
            Event::CheckPassed { head: "a".into() },
        ]
    }

    fn with(mut events: Vec<Event>, more: impl IntoIterator<Item = Event>) -> Vec<Event> {
        events.extend(more);
        events
    }

    #[test]
    fn a_commit_nobody_reviewed_lands() {
        let approved_another = with(
            until_reviewing(),
            [Event::Approved {
                head: "b".into(),
                by: "two".into(),
            }],
        );
        assert!(after(&approved_another).is_err());

        let merged_another = with(
            until_reviewing(),
            [
                Event::Approved {
                    head: "a".into(),
                    by: "two".into(),
                },
                Event::Merged {
                    head: "b".into(),
                    commit: "m".into(),
                    by: MergedBy::Shipru,
                },
            ],
        );
        assert!(after(&merged_another).is_err());
    }

    #[test]
    fn a_retry_keeps_the_verdict_of_the_draft_before_it() {
        let retried = with(
            until_reviewing(),
            [
                failed(Fault::Draft(Draft::ReviewFindings)),
                started(),
                committed("b"),
                Event::CheckPassed { head: "a".into() },
            ],
        );
        assert!(after(&retried).is_err());
    }

    #[test]
    fn a_finding_that_its_author_never_heard_counts_against_a_pull_request() {
        let offered = |head: &str| Event::Offered {
            label: "1".into(),
            labels: vec![],
            head: head.into(),
            families: vec![],
            base: None,
            base_change: None,
            off_default: false,
            closes: vec![],
            files: vec![],
        };
        let answered = Event::Answered {
            head: "a".into(),
            label: None,
        };
        let turned_down = || failed(Fault::Draft(Draft::ReviewFindings));
        let events = [
            offered("a"),
            turned_down(),
            answered,
            offered("b"),
            turned_down(),
            offered("c"),
        ];
        assert_eq!(after(&events).unwrap().turned_down.len(), 1);
    }

    #[test]
    fn our_own_fault_is_blamed_on_the_item() {
        let item = after(&with(until_reviewing(), [failed(Fault::Ours(Ours::Credential))])).unwrap();
        assert_eq!(
            (item.stage, item.failed_drafts, item.head.as_deref()),
            (Stage::Reviewing, 0, Some("a"))
        );
    }

    #[test]
    fn the_next_writer_is_not_told_what_was_wrong() {
        let rejected = with(until_reviewing(), [failed(Fault::Draft(Draft::ReviewFindings))]);
        // Our own fault in between must not make it forget.
        let again = with(rejected.clone(), [started(), failed(Fault::Ours(Ours::AgentStopped))]);
        assert_eq!(after(&again).unwrap().findings.as_deref(), Some("line 3 is wrong"));
        let item = after(&rejected).unwrap();
        assert_eq!(item.findings.as_deref(), Some("line 3 is wrong"));
        assert_eq!((item.stage, item.writer, item.head), (Stage::Ready, None, None));
    }

    #[test]
    fn a_reviewer_that_names_no_defect_counts_against_the_draft() {
        let item = after(&with(until_reviewing(), [failed(Fault::Ours(Ours::NoVerdict))])).unwrap();
        assert_eq!(
            (item.stage, item.failed_drafts, item.no_verdict.get("two")),
            (Stage::Reviewing, 0, Some(&(0, 1)))
        );
    }

    #[test]
    fn an_unnamed_refusal_or_one_on_an_older_version_counts_as_another_reviewer() {
        let refused = Fault::Ours(Ours::ContentRefused);
        let events = with(
            until_reviewing(),
            [
                failed(refused),
                Event::Failed {
                    fault: refused,
                    detail: String::new(),
                    agent: None,
                },
                failed(Fault::Ours(Ours::NoVerdict)),
            ],
        );
        let item = after(&events).unwrap();
        assert_eq!(item.refused_by, BTreeSet::from(["two".into()]));
        let newer = after(&with(events, [Event::CaughtUp { head: "b".into() }])).unwrap();
        assert!(newer.refused_by.is_empty());
    }

    #[test]
    fn a_writer_timeout_counts_as_a_missing_verdict() {
        let drafting = vec![admitted(), started()];
        let before = after(&drafting).unwrap();
        let after = after(&with(drafting, [failed(Fault::Ours(Ours::OutOfTime))])).unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn labelling_a_finished_issue_again_does_nothing() {
        for finish in [
            Event::Stopped {
                why: StopReason::OutOfAttempts,
            },
            Event::Withdrawn { why: Cancelled::Closed },
            Event::Merged {
                head: "a".into(),
                commit: "m".into(),
                by: MergedBy::Person,
            },
        ] {
            let draft_failed = failed(Fault::Draft(Draft::CheckFailed));
            let again = Event::Relabelled {
                label: "2".into(),
                labels: vec![],
            };
            let item = after(&[admitted(), started(), draft_failed, finish, again]).unwrap();
            assert_eq!((item.stage, item.failed_drafts), (Stage::Ready, 0));
        }
    }

    #[test]
    fn a_crash_forgets_what_shipru_was_about_to_do() {
        let pushing = with(
            until_reviewing(),
            [Event::Intended {
                action: Action::OpenPullRequest,
            }],
        );
        assert_eq!(after(&pushing).unwrap().pending, Some(Action::OpenPullRequest));
        assert!(after(&with(pushing.clone(), [Event::Intended { action: Action::Push }])).is_err());
        let settled = Event::Settled {
            action: Action::OpenPullRequest,
            done: false,
            pull: None,
        };
        assert_eq!(after(&with(pushing, [settled])).unwrap().pending, None);
    }

    #[test]
    fn one_issue_becomes_two_items() {
        let id = |text: &str| text.parse::<ItemId>();
        assert_eq!(id("Acme/App#7").unwrap(), id("acme/app#7").unwrap());
        for bad in [
            "acme/app",
            "app#7",
            "acme/app#07",
            "acme/app#0",
            "acme/app#+7",
            "acme/a/b#7",
            "acme/#7",
            "a b/c#7",
        ] {
            assert!(id(bad).is_err(), "{bad}");
        }
    }

    fn any_event() -> impl Strategy<Value = Event> {
        let head = || prop_oneof![Just("a".to_owned()), Just("b".to_owned())];
        let fault = prop_oneof![
            Just(Fault::Ours(Ours::Unreachable)),
            Just(Fault::Draft(Draft::CheckFailed)),
            Just(Fault::Issue(Issue::NoAcceptance)),
        ];
        let action = || prop_oneof![Just(Action::Push), Just(Action::Merge)];
        prop_oneof![
            1 => Just(admitted()),
            1 => Just(Event::Relabelled { label: "2".into(), labels: vec![] }),
            3 => Just(started()),
            3 => head().prop_map(|h| committed(&h)),
            2 => head().prop_map(|head| Event::CaughtUp { head }),
            3 => head().prop_map(|head| Event::CheckPassed { head }),
            3 => head().prop_map(|head| Event::Approved { head, by: "two".into() }),
            1 => head().prop_map(|head| Event::ReviewSkipped { head, why: Unreviewed::Label }),
            2 => head().prop_map(|head| Event::Merged { head, commit: "m".into(), by: MergedBy::Shipru }),
            1 => fault.prop_map(failed),
            1 => Just(Event::Stopped { why: StopReason::NoAgent }),
            1 => Just(Event::Withdrawn { why: Cancelled::Closed }),
            1 => action().prop_map(|action| Event::Intended { action }),
            1 => action().prop_map(|action| Event::Settled { action, done: true, pull: None }),
        ]
    }

    proptest! {
        /// Whatever order events arrive in, Shipru lands only a commit that was
        /// checked, and reviewed or excused, after it was written.
        #[test]
        fn some_order_of_events_lands_an_unchecked_commit(events in prop::collection::vec(any_event(), 1..60)) {
            let (mut item, mut written, mut checked, mut passed) = (None, None, false, false);
            for event in &events {
                let Ok(next) = Item::after(item.as_ref(), event, 0) else { continue };
                match event {
                    Event::Committed { head, .. } | Event::CaughtUp { head } => (written, checked, passed) = (Some(head.clone()), false, false),
                    Event::CheckPassed { .. } => checked = true,
                    Event::Approved { .. } | Event::ReviewSkipped { .. } => passed = true,
                    Event::Failed { fault: Fault::Draft(_), .. } | Event::Relabelled { .. } => written = None,
                    Event::Merged { head, .. } => prop_assert!(checked && passed && written.as_ref() == Some(head)),
                    _ => {}
                }
                item = Some(next);
            }
        }
    }

    #[test]
    fn two_issues_that_share_a_branch() {
        let id = |text: &str| text.parse::<ItemId>().unwrap();
        let (own, other) = (id("o/r#7"), id("o/tracker#7:O/R"));
        assert_eq!((own.repo(), other.repo()), ("o/r", "o/r"));
        assert_ne!(own.key(), other.key());
        assert_eq!(other.to_string().parse(), Ok(other));
        assert_eq!(id("o/r#7:o/r"), own);
        assert!("o/r#7:../x".parse::<ItemId>().is_err());
    }
}
