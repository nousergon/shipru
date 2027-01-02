//! Every number Shipru reports, mostly computed from the ledger.
//! What an agent did not say stays unknown, and is counted as unknown.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write},
};

use serde::Serialize;
use shipru_core::{Action, Draft, Event, Fault, MergedBy, Ours, Role, Stage, StopReason, Tokens, Work};

use crate::{days::Day, github::GithubLimit, ledger::Entry, switches};

/// Raised when a field goes or changes its meaning. A new field doesn't raise it.
const FORMAT: u32 = 2;

#[derive(Debug, Serialize)]
pub struct Metrics {
    pub format: u32,
    pub github_limit: Option<GithubLimit>,
    pub traces: BTreeMap<String, Traces>,
    pub total: Total,
    /// What each model did, as a writer and as a reviewer.
    pub models: Vec<Model>,
    pub rounds: Vec<Round>,
    /// Who works now. From the settings and the switches, not from the ledger.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switches: Option<switches::Report>,
    /// What each day came to, where this computer's clock is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<Day>,
}

#[derive(Debug, Default, Serialize)]
pub struct Traces {
    pub saved: u64,
    pub failed: u64,
}

/// An issue from being labelled to its end. Labelling it again starts another round.
#[derive(Debug, Serialize)]
pub struct Round {
    pub item: String,
    pub labels: Vec<String>,
    /// Milliseconds since 1970, UTC.
    pub taken: u64,
    /// When the first writer began, in milliseconds since 1970, UTC.
    pub began: Option<u64>,
    pub ended: Option<u64>,
    /// It is somebody else's pull request, and only its review was asked for.
    pub offered: bool,
    pub pull: Option<u64>,
    /// The commit on the default branch when Shipru merged the draft.
    pub shipru_merge_commit: Option<String>,
    pub stage: Stage,
    pub waits_for_person: bool,
    pub why: Option<StopReason>,
    pub parent: Option<String>,
    pub inherited_refusals: u32,
    pub inherited_sessions: u32,
    pub lineage_depth: u32,
    pub needs_person: bool,
    pub refusals_ever: u32,
    pub sessions_ever: u32,
    pub used_up: bool,
    /// What keeps it from going on, and how often in a row it did. It is our fault, not the item's.
    pub trouble: Option<Ours>,
    pub tries: u32,
    /// It landed exactly as an agent wrote it, Shipru merged it, and nobody sent it back to work.
    pub unaided: bool,
    /// A person merged something other than a draft of ours.
    pub edited: bool,
    pub followed: Option<Followed>,
    /// Two weeks after it landed: the lines it added, and those still there. `None` before that.
    pub aged: Option<Aged>,
    pub drafts: u32,
    /// Reviews turned the first version down until it was begun anew.
    pub redone: bool,
    /// The size of the last draft.
    pub files: u32,
    pub added: u32,
    pub removed: u32,
    /// Seconds spent in each stage.
    pub seconds: BTreeMap<&'static str, u64>,
    pub faults: Faults,
    /// What failed and in which stage, in order.
    pub failures: Vec<Failed>,
    pub sessions: Vec<Session>,
    /// Every review that ended with a verdict, in order.
    pub reviews: Vec<Reviewed>,
    /// Approved heads and reviewer models, narrowed to the merged head when it lands.
    #[serde(skip)]
    approvals: BTreeSet<(String, String)>,
    /// The reviewer awaiting a verdict.
    #[serde(skip)]
    judge: Option<String>,
    /// Agent whose pass awaits a second verdict on this head.
    #[serde(skip)]
    passed_once: Option<String>,
    /// When its last writer began, in milliseconds since 1970.
    #[serde(skip)]
    draft_began: Option<u64>,
    /// Every version of its drafts, the one that counts last.
    #[serde(skip)]
    versions: Vec<Version>,
    /// When the current stay in the review stage began, in milliseconds since 1970.
    #[serde(skip)]
    reviewing_since: Option<u64>,
    /// Somebody sent it back to work: an earlier round had stopped, or an agent had begun in it.
    #[serde(skip)]
    again: bool,
}

#[derive(Debug, Serialize)]
pub struct Session {
    /// When the session ended, in milliseconds since 1970, UTC.
    pub at: u64,
    #[serde(flatten)]
    pub work: Work,
}

/// One verdict on a draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reviewed {
    /// Milliseconds since 1970, UTC.
    pub at: u64,
    /// The writer's model, or the families named by an offered pull request.
    pub writer: String,
    pub reviewer: String,
    /// Lines added, unknown for an offered pull request.
    pub added: Option<u32>,
    /// The first verdict on this item across all rounds.
    pub first: bool,
    pub second: bool,
    pub missed: Option<bool>,
    pub refused: bool,
    /// What a refusal said.
    pub findings: Option<String>,
    /// When the draft's writer began, in milliseconds since 1970, and what it answered to the rules. Unknown for an
    /// offered pull request.
    pub began: Option<u64>,
    pub answers: Option<String>,
}

#[derive(Debug, Clone)]
struct Version {
    head: String,
    model: String,
    began: Option<u64>,
    answers: String,
    files: u32,
    added: u32,
    removed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failed {
    /// Milliseconds since 1970, UTC.
    pub at: u64,
    pub stage: &'static str,
    #[serde(flatten)]
    pub fault: Fault,
    /// Whose session it was, if it failed in one.
    pub agent: Option<String>,
    /// What a writer said that changed nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Followed {
    pub reverted: bool,
    pub repaired: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Aged {
    pub kept: u32,
    pub added: u32,
}

impl Aged {
    /// Whether most of it is still there. A change that only removed lines can't be told.
    fn stands(self) -> Option<bool> {
        (self.added > 0).then(|| u64::from(self.kept) * 2 >= u64::from(self.added))
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Faults {
    pub ours: u32,
    pub draft: u32,
    pub issue: u32,
}

#[derive(Debug, Default, Serialize)]
pub struct Total {
    pub taken: u32,
    pub landed: u32,
    pub unaided: u32,
    /// Issues whose change was begun anew, because reviews had turned its first version down.
    pub redone: u32,
    /// The code already did what the issue asks, and a reviewer agreed.
    pub already_done: u32,
    /// Other people's pull requests that got a review. They are in no other number here but the faults of ours and `used`.
    pub reviewed: u32,
    pub stopped: u32,
    pub withdrawn: u32,
    pub unfinished: u32,
    /// Issues ready to begin or go back to work now.
    pub ready: u32,
    /// Our drafts that are in the review stage now.
    pub awaiting_review: u32,
    /// Seconds in the review stage for the longest current wait, if any.
    pub longest_review_wait_seconds: Option<u64>,
    /// Landed rounds that were looked at again two weeks later, and those of which most was still there.
    pub aged: u32,
    pub standing: u32,
    pub followed: u32,
    pub reverted: u32,
    pub repaired: u32,
    pub faults: Faults,
    /// Failed drafts and reviews are in it too.
    pub used: Used,
    /// The middle one of all landed rounds, from label to landed.
    pub median_seconds_to_land: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Model {
    pub model: String,
    pub role: Role,
    pub used: Used,
    /// Rounds that ended with this model's draft, and how many of those landed. Only for a writer.
    pub ended: u32,
    pub landed: u32,
    /// Of those, how many were looked at again two weeks later, and how many still stood.
    pub aged: u32,
    pub standing: u32,
    pub followed: u32,
    pub reverted: u32,
    pub repaired: u32,
}

#[derive(Debug, Default, Serialize)]
pub struct Used {
    pub sessions: u32,
    pub seconds: u64,
    pub tokens: Tokens,
    /// Millionths of a US dollar.
    pub cost: u64,
    /// Sessions whose agent did not say. The sums above leave them out.
    pub unknown_tokens: u32,
    pub unknown_cost: u32,
}

impl Used {
    fn add(&mut self, work: &Work) {
        self.sessions += 1;
        self.seconds += u64::from(work.took.0);
        match work.tokens {
            Some(tokens) => {
                self.tokens.input += tokens.input;
                self.tokens.output += tokens.output;
                self.tokens.cached += tokens.cached;
            }
            None => self.unknown_tokens += 1,
        }
        match work.cost {
            Some(cost) => self.cost += cost,
            None => self.unknown_cost += 1,
        }
    }
}

impl Faults {
    fn add(&mut self, fault: Fault) {
        match fault {
            Fault::Ours(_) => self.ours += 1,
            Fault::Draft(_) => self.draft += 1,
            Fault::Issue(_) => self.issue += 1,
        }
    }
}

impl Metrics {
    /// `entries` are in order within each item. Only rounds taken at `since` or later count.
    pub fn of(entries: &[Entry], since: u64, now: u64) -> Self {
        let mut traces = BTreeMap::<String, Traces>::new();
        let mut rounds: Vec<Round> = vec![];
        for (n, entry) in entries.iter().enumerate() {
            if entry.at >= since
                && let Event::Worked(work) = &entry.event
                && let Some(trace) = &work.trace
            {
                let day = traces.entry(trace.date.clone()).or_default();
                day.saved += u64::from(trace.saved);
                day.failed += u64::from(!trace.saved);
            }
            if let Event::Admitted { labels, .. } | Event::Relabelled { labels, .. } = &entry.event {
                let mut round = Round::new(entry, labels);
                round.again = rounds.last().is_some_and(|last| {
                    last.item == round.item && (last.again || last.why.is_some() || !last.sessions.is_empty())
                });
                rounds.push(round);
            }
            if let Event::Offered { labels, .. } = &entry.event {
                let id = entry.id.to_string();
                // A newer commit before its review is still the same request.
                if rounds.last().is_none_or(|last| last.item != id || last.ended.is_some()) {
                    rounds.push(Round::new(entry, labels));
                }
            }
            if let Event::Merged { head, .. } = &entry.event {
                land_the_round_of(head, &mut rounds);
            }
            if let Some(round) = rounds.last_mut() {
                let next = entries.get(n + 1).filter(|next| next.id == entry.id);
                round.note(entry, next.map_or(now, |next| next.at));
            }
        }
        let mut seen = BTreeSet::new();
        for round in &mut rounds {
            if let Some(review) = round.reviews.first_mut() {
                review.first = seen.insert(&round.item);
            }
        }
        rounds.retain(|round| round.taken >= since);
        Self {
            github_limit: None,
            switches: None,
            days: vec![],
            format: FORMAT,
            traces,
            total: total(&rounds, now),
            models: models(&rounds),
            rounds,
        }
    }
}

/// A person may merge a draft after the label was put on again, whatever newer rounds did meanwhile. Then the round of that
/// draft landed after all, and what came after it belongs to it.
fn land_the_round_of(head: &str, rounds: &mut Vec<Round>) {
    let Some(item) = rounds.last().map(|round| round.item.clone()) else {
        return;
    };
    let wrote = |round: &Round| round.item == item && round.versions.iter().any(|one| one.head == head);
    // A later writer that only says why the draft is right as it is hands in the same commit again.
    let Some(at) = rounds.iter().position(wrote) else {
        return;
    };
    let later = rounds.split_off(at + 1);
    let Some(landed) = rounds.last_mut().filter(|_| !later.is_empty()) else {
        return;
    };
    (landed.ended, landed.why, landed.again) = (None, None, true);
    for round in later {
        landed.pull = landed.pull.or(round.pull);
        landed.drafts += round.drafts;
        landed.redone |= round.redone;
        landed.sessions.extend(round.sessions);
        landed.reviews.extend(round.reviews);
        landed.approvals.extend(round.approvals);
        for failed in round.failures {
            landed.faults.add(failed.fault);
            landed.failures.push(failed);
        }
        for (stage, seconds) in round.seconds {
            *landed.seconds.entry(stage).or_default() += seconds;
        }
    }
}

impl Round {
    fn new(entry: &Entry, labels: &[String]) -> Self {
        Self {
            item: entry.id.to_string(),
            labels: labels.to_vec(),
            taken: entry.at,
            began: None,
            waits_for_person: false,
            ended: None,
            offered: entry.after.offered.is_some(),
            pull: entry.after.offered.as_ref().map(|_| entry.id.number()),
            shipru_merge_commit: None,
            stage: entry.after.stage,
            why: None,
            parent: None,
            inherited_refusals: 0,
            inherited_sessions: 0,
            lineage_depth: 0,
            needs_person: false,
            refusals_ever: 0,
            sessions_ever: 0,
            used_up: false,
            trouble: None,
            tries: 0,
            unaided: false,
            edited: false,
            followed: None,
            aged: None,
            drafts: 0,
            redone: false,
            files: 0,
            added: 0,
            removed: 0,
            seconds: BTreeMap::new(),
            faults: Faults::default(),
            failures: vec![],
            sessions: vec![],
            reviews: vec![],
            approvals: BTreeSet::new(),
            judge: None,
            passed_once: None,
            draft_began: None,
            versions: vec![],
            reviewing_since: None,
            again: false,
        }
    }

    fn counts(&mut self, version: Version) {
        (self.files, self.added, self.removed) = (version.files, version.added, version.removed);
        self.versions.push(version);
    }

    fn verdict(&mut self, entry: &Entry, findings: Option<&String>) {
        let judge = self.judge.take();
        // A skipped second review leaves the first approval standing.
        if let Event::Approved { head, by } = &entry.event
            && self.passed_once.as_ref() == Some(by)
            && let Some(first) = self.reviews.last()
        {
            self.approvals.insert((head.clone(), first.reviewer.clone()));
            return;
        }
        let Some(reviewer) = judge else {
            return;
        };
        let second = self.passed_once.is_some();
        if second && let Some(first) = self.reviews.last_mut() {
            first.missed = Some(findings.is_some());
        }
        if let Event::Approved { head, .. } = &entry.event {
            self.approvals.insert((head.clone(), reviewer.clone()));
        }
        if let Event::PassedOnce { by, .. } = &entry.event {
            self.passed_once = Some(by.clone());
        }
        let draft = self.versions.last();
        let families = || entry.after.offered.as_ref().map(|families| families.join(", "));
        self.reviews.push(Reviewed {
            at: entry.at,
            writer: draft
                .map(|draft| draft.model.clone())
                .or_else(families)
                .unwrap_or_default(),
            reviewer,
            added: draft.map(|draft| draft.added),
            first: false,
            second,
            missed: None,
            refused: findings.is_some(),
            findings: findings.cloned(),
            began: draft.and_then(|draft| draft.began),
            answers: draft.map(|draft| draft.answers.clone()),
        });
    }

    fn note(&mut self, entry: &Entry, until: u64) {
        self.waits_for_person = entry.after.waits_for_person;
        if let Some(lineage) = &entry.after.lineage {
            self.parent.clone_from(&lineage.parent);
            self.inherited_refusals = lineage.inherited_refusals;
            self.inherited_sessions = lineage.inherited_sessions;
            self.lineage_depth = lineage.lineage_depth;
            self.needs_person = entry.after.used_up && lineage.needs_person();
        }
        self.refusals_ever = entry.after.refusals_ever;
        self.sessions_ever = entry.after.sessions_ever;
        self.used_up = entry.after.used_up;
        let stage = entry.after.stage;
        let before = std::mem::replace(&mut self.stage, stage);
        if stage == Stage::Reviewing {
            self.reviewing_since.get_or_insert(entry.at);
        } else {
            self.reviewing_since = None;
        }
        if stage.unfinished() {
            *self.seconds.entry(stage.name()).or_default() += until.saturating_sub(entry.at) / 1000;
        } else {
            self.ended.get_or_insert(entry.at);
        }
        match &entry.event {
            Event::Failed {
                fault: Fault::Ours(what),
                ..
            } => {
                self.trouble = Some(*what);
                self.tries += 1;
            }
            // None of these is progress.
            Event::Started { .. }
            | Event::Worked(_)
            | Event::Intended { .. }
            | Event::Settled { .. }
            | Event::MergeWait { .. } => {}
            _ => (self.trouble, self.tries) = (None, 0),
        }
        match &entry.event {
            Event::Settled {
                action: Action::OpenPullRequest,
                done: true,
                pull: Some(number),
            } => self.pull = Some(*number),
            Event::Told { pull, .. } if self.pull.is_none() => self.pull = Some(*pull),
            Event::Started { wishes, anew, .. } => {
                self.again |= *wishes > 0;
                self.redone |= *anew;
                self.began.get_or_insert(entry.at);
                self.draft_began = Some(entry.at);
            }
            Event::Committed {
                head,
                files,
                added,
                removed,
                answers,
            } => {
                self.drafts += 1;
                let writer = self.sessions.iter().rfind(|session| session.work.role == Role::Writer);
                self.counts(Version {
                    head: head.clone(),
                    model: writer
                        .map(|session| session.work.agent.model.clone())
                        .unwrap_or_default(),
                    began: self.draft_began,
                    answers: answers.clone(),
                    files: *files,
                    added: *added,
                    removed: *removed,
                });
            }
            Event::Followed { reverted, repaired } => {
                self.followed = Some(Followed {
                    reverted: *reverted,
                    repaired: *repaired,
                });
            }
            Event::Aged { kept, added } => {
                self.aged = Some(Aged {
                    kept: *kept,
                    added: *added,
                });
            }
            Event::Worked(work) => {
                self.judge = (work.role == Role::Reviewer).then(|| work.agent.model.clone());
                self.sessions.push(Session {
                    at: entry.at,
                    work: work.clone(),
                });
            }
            Event::Offered { .. } => self.judge = None,
            Event::PassedOnce { .. } | Event::Approved { .. } => self.verdict(entry, None),
            Event::Failed { fault, detail, agent } => {
                if *fault == Fault::Draft(Draft::ReviewFindings) {
                    self.verdict(entry, Some(detail));
                } else {
                    self.judge = None;
                }
                self.faults.add(*fault);
                self.failures.push(Failed {
                    at: entry.at,
                    stage: before.name(),
                    fault: *fault,
                    agent: agent.clone(),
                    said: (*fault == Fault::Draft(Draft::Empty)).then(|| detail.clone()),
                });
            }
            Event::Stopped { why } => self.why = Some(*why),
            Event::CaughtUp { head } => {
                if let Some(last) = self.versions.last().cloned() {
                    self.counts(Version {
                        head: head.clone(),
                        ..last
                    });
                }
            }
            Event::Merged { by, head, commit } => {
                self.approvals.retain(|(approved, _)| approved == head);
                let shipru = *by == MergedBy::Shipru;
                self.shipru_merge_commit = shipru.then(|| commit.clone());
                self.unaided = shipru && !self.again;
                let ours = self.versions.iter().find(|one| one.head == *head).cloned();
                self.edited = ours.is_none();
                // The newest one may still have been on its way.
                ours.into_iter().for_each(|merged| self.counts(merged));
            }
            _ => {}
        }
        if entry.after.passed_once.is_none() {
            self.passed_once = None;
        }
    }
}

/// For a person. Rates are left to the reader while there are few results.
impl fmt::Display for Metrics {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Total {
            taken,
            landed,
            unaided,
            redone,
            already_done,
            stopped,
            withdrawn,
            unfinished,
            ready,
            awaiting_review,
            ..
        } = self.total;
        writeln!(
            out,
            "{taken} taken: {landed} landed ({unaided} unaided), {already_done} already done, {stopped} stopped, {withdrawn} withdrawn, {unfinished} unfinished. {redone} begun anew"
        )?;
        writeln!(out, "{ready} ready, {awaiting_review} awaiting review")?;
        let Faults { ours, draft, issue } = self.total.faults;
        writeln!(out, "Failures: {ours} ours, {draft} the draft's, {issue} the issue's")?;
        if let Some(seconds) = self.total.median_seconds_to_land {
            writeln!(out, "Half landed within {} minutes", seconds.div_ceil(60))?;
        }
        if self.total.reviewed > 0 {
            writeln!(out, "Reviewed {} pull requests of others", self.total.reviewed)?;
        }
        if self.total.aged > 0 {
            let Total { aged, standing, .. } = self.total;
            writeln!(out, "Two weeks after landing, {standing} of {aged} still stand")?;
        }
        writeln!(
            out,
            "\n{:<24} {:<9} {:>8} {:>8} {:>12} {:>10}  landed",
            "model", "role", "sessions", "minutes", "tokens", "cost"
        )?;
        for Model {
            model,
            role,
            used,
            ended,
            landed,
            ..
        } in &self.models
        {
            let (role, landed) = match role {
                Role::Writer => ("writer", format!("{landed} of {ended}")),
                Role::Reviewer => ("reviewer", String::new()),
            };
            let tokens = known(
                used.unknown_tokens,
                used.sessions,
                (used.tokens.input + used.tokens.output).to_string(),
            );
            let cost = known(
                used.unknown_cost,
                used.sessions,
                format!("${}.{:02}", used.cost / 1_000_000, used.cost % 1_000_000 / 10_000),
            );
            let (sessions, minutes) = (used.sessions, used.seconds.div_ceil(60));
            writeln!(
                out,
                "{model:<24} {role:<9} {sessions:>8} {minutes:>8} {tokens:>12} {cost:>10}  {landed}"
            )?;
        }
        Ok(())
    }
}

impl Metrics {
    /// The same numbers in Prometheus's text format, so other monitors and Grafana can show them. Only grows, if it is
    /// asked for everything since the start.
    pub fn prometheus(&self) -> String {
        let mut out = String::new();
        let mut family = |name: &str, kind: &str, help: &str, rows: Vec<(String, String)>| {
            let _ = writeln!(out, "# HELP shipru_{name} {help}\n# TYPE shipru_{name} {kind}");
            for (labels, value) in rows {
                let _ = writeln!(out, "shipru_{name}{labels} {value}");
            }
        };
        let total = &self.total;
        let ends = [
            ("landed", total.landed),
            ("already_done", total.already_done),
            ("stopped", total.stopped),
            ("withdrawn", total.withdrawn),
        ];
        let by = |name: &str, counts: &[(&str, u32)]| -> Vec<_> {
            let row = |(value, count): &(&str, u32)| (format!("{{{name}=\"{value}\"}}"), count.to_string());
            counts.iter().map(row).collect()
        };
        let one = |count: u32| vec![(String::new(), count.to_string())];
        family(
            "issues_ended_total",
            "counter",
            "Issues that ended, by how.",
            by("end", &ends),
        );
        let help = "Issues that landed without anyone's help.";
        family("issues_unaided_total", "counter", help, one(total.unaided));
        let help = "Issues begun anew, because reviews had turned the first version down.";
        family("issues_redone_total", "counter", help, one(total.redone));
        family(
            "issues_open",
            "gauge",
            "Issues taken and not ended.",
            one(total.unfinished),
        );
        let help = "Pull requests of others that got a review.";
        family("reviews_total", "counter", help, one(total.reviewed));
        let Faults { ours, draft, issue } = total.faults;
        let whose = [("shipru", ours), ("draft", draft), ("issue", issue)];
        family(
            "failures_total",
            "counter",
            "Failed steps, by whose fault.",
            by("fault", &whose),
        );

        let each = |value: fn(&Used) -> String| -> Vec<_> {
            self.models
                .iter()
                .map(|one| (one.labels(""), value(&one.used)))
                .collect()
        };
        let help = "Sessions with a model.";
        family(
            "sessions_total",
            "counter",
            help,
            each(|used| used.sessions.to_string()),
        );
        let help = "How long those took.";
        family(
            "session_seconds_total",
            "counter",
            help,
            each(|used| used.seconds.to_string()),
        );
        let help = "What those cost in US dollars, as far as it is known.";
        let cost = |used: &Used| format!("{}.{:06}", used.cost / 1_000_000, used.cost % 1_000_000);
        family("cost_usd_total", "counter", help, each(cost));
        let help = "Sessions whose cost is not known.";
        family(
            "sessions_unknown_cost_total",
            "counter",
            help,
            each(|used| used.unknown_cost.to_string()),
        );
        let tokens = self.models.iter().flat_map(|one| {
            let Tokens { input, output, cached } = one.used.tokens;
            [("input", input), ("output", output), ("cached", cached)]
                .map(|(kind, count)| (one.labels(&format!(",kind=\"{kind}\"")), count.to_string()))
        });
        let help = "Tokens, as far as they are known. The cached ones are part of the input.";
        family("tokens_total", "counter", help, tokens.collect());
        let writers = || self.models.iter().filter(|one| one.role == Role::Writer);
        let help = "Issues that ended with this model's draft.";
        let ended = writers().map(|one| (one.labels(""), one.ended.to_string())).collect();
        family("drafts_ended_total", "counter", help, ended);
        let landed = writers().map(|one| (one.labels(""), one.landed.to_string())).collect();
        family("drafts_landed_total", "counter", "Those of them that landed.", landed);
        out
    }
}

impl Model {
    fn labels(&self, more: &str) -> String {
        let name = self
            .model
            .replace('\\', r"\\")
            .replace('"', "\\\"")
            .replace('\n', r"\n");
        let role = match self.role {
            Role::Writer => "writer",
            Role::Reviewer => "reviewer",
        };
        format!("{{model=\"{name}\",role=\"{role}\"{more}}}")
    }
}

/// A sum that misses some sessions says so.
fn known(unknown: u32, sessions: u32, sum: String) -> String {
    match unknown {
        0 => sum,
        _ if unknown == sessions => "unknown".into(),
        _ => format!("over {sum}"),
    }
}

fn total(rounds: &[Round], now: u64) -> Total {
    let mut total = Total::default();
    let mut waits = vec![];
    for round in rounds {
        round.sessions.iter().for_each(|session| total.used.add(&session.work));
        total.faults.ours += round.faults.ours;
        if round.offered {
            total.reviewed += u32::from(round.stage == Stage::Reviewed);
            continue;
        }
        match round.stage {
            Stage::Ready => total.ready += 1,
            Stage::Reviewing => {
                total.awaiting_review += 1;
                if let Some(since) = round.reviewing_since {
                    let seconds = now.saturating_sub(since) / 1000;
                    total.longest_review_wait_seconds = total.longest_review_wait_seconds.max(Some(seconds));
                }
            }
            _ => {}
        }
        total.taken += 1;
        total.unaided += u32::from(round.unaided);
        total.redone += u32::from(round.redone);
        let landed = round.stage == Stage::Landed;
        *(match round.stage {
            Stage::Landed => &mut total.landed,
            Stage::AlreadyDone => &mut total.already_done,
            Stage::Stopped => &mut total.stopped,
            Stage::Withdrawn => &mut total.withdrawn,
            _ => &mut total.unfinished,
        }) += 1;
        if let Some(look) = round.followed {
            total.followed += 1;
            total.reverted += u32::from(look.reverted);
            total.repaired += u32::from(look.repaired);
        }
        let stands = round.aged.and_then(Aged::stands);
        total.aged += u32::from(stands.is_some());
        total.standing += u32::from(stands == Some(true));
        waits.extend(
            round
                .ended
                .filter(|_| landed)
                .map(|ended| ended.saturating_sub(round.taken) / 1000),
        );
        total.faults.draft += round.faults.draft;
        total.faults.issue += round.faults.issue;
    }
    waits.sort_unstable();
    total.median_seconds_to_land = waits.get(waits.len() / 2).copied();
    total
}

fn models(rounds: &[Round]) -> Vec<Model> {
    let mut models: BTreeMap<(String, bool), Model> = BTreeMap::new();
    for round in rounds {
        for Session { work, .. } in &round.sessions {
            let model = &work.agent.model;
            if model.is_empty() {
                continue;
            }
            let known = models.entry((model.clone(), work.role == Role::Reviewer));
            let known = known.or_insert_with(|| Model {
                model: model.clone(),
                role: work.role,
                used: Used::default(),
                ended: 0,
                landed: 0,
                aged: 0,
                standing: 0,
                followed: 0,
                reverted: 0,
                repaired: 0,
            });
            known.used.add(work);
        }
        let last = round
            .versions
            .last()
            // Nothing to change says nothing about how well a model writes.
            .filter(|_| round.ended.is_some() && round.stage != Stage::AlreadyDone);
        if let Some(look) = round.followed {
            let writer = last.map(|version| (version.model.clone(), false));
            let reviewers = round.approvals.iter().map(|(_, model)| (model.clone(), true));
            for key in writer.into_iter().chain(reviewers) {
                if let Some(known) = models.get_mut(&key) {
                    known.followed += 1;
                    known.reverted += u32::from(look.reverted);
                    known.repaired += u32::from(look.repaired);
                }
            }
        }
        if let Some(known) = last.and_then(|last| models.get_mut(&(last.model.clone(), false))) {
            known.ended += 1;
            known.landed += u32::from(round.stage == Stage::Landed);
            let stands = round.aged.and_then(Aged::stands);
            known.aged += u32::from(stands.is_some());
            known.standing += u32::from(stands == Some(true));
        }
    }
    models.into_values().collect()
}

#[cfg(test)]
mod tests {
    use shipru_core::{Agent, Cancelled, Item, ItemId, Seconds};

    use super::*;

    fn work(role: Role, model: &str, cost: Option<u64>) -> Event {
        Event::Worked(Work {
            trace: None,
            ended: None,
            role,
            agent: Agent {
                name: "a".into(),
                program: "p".into(),
                model: model.into(),
                family: "f".into(),
            },
            instructions: String::new(),
            took: Seconds(60),
            tokens: None,
            cost,
            findings: None,
            notes: Vec::new(),
        })
    }

    /// One event each second.
    fn entries(id: &str, events: &[Event]) -> Vec<Entry> {
        let id: ItemId = id.parse().unwrap();
        let mut before = None;
        let entry = |(at, event): (u64, &Event)| {
            let at = at * 1000;
            let after = Item::after(before.as_ref(), event, at).unwrap();
            before = Some(after.clone());
            Entry {
                id: id.clone(),
                at,
                event: event.clone(),
                after,
            }
        };
        (0..).zip(events).map(entry).collect()
    }

    fn committed(head: &str) -> Event {
        Event::Committed {
            head: head.into(),
            files: 1,
            added: 2,
            removed: 3,
            answers: String::new(),
        }
    }

    #[test]
    fn the_day_of_a_sessions_cost_cant_be_told() {
        let events = [
            Event::Admitted {
                label: "1".into(),
                labels: vec![],
            },
            Event::Started {
                writer: "a".into(),
                wishes: 0,
                digest: None,
                anew: false,
            },
            work(Role::Writer, "a", Some(5)),
            committed("a"),
            Event::CheckPassed { head: "a".into() },
            work(Role::Reviewer, "b", Some(1)),
        ];
        let json = serde_json::to_value(Metrics::of(&entries("o/r#1", &events), 0, 9000)).unwrap();
        let sessions = &json["rounds"][0]["sessions"];
        assert_eq!(sessions[0]["at"], 2000);
        assert_eq!(sessions[1]["at"], 5000);
    }

    #[test]
    fn a_json_metric_has_no_definition() {
        fn check(section: &str, value: &serde_json::Value) {
            let page = include_str!("../METRICS.md");
            let heading = format!("## `{section}`");
            let (_, rest) = page.split_once(&heading).unwrap_or_else(|| panic!("missing {heading}"));
            let definitions = rest.split("\n## ").next().unwrap();
            for (field, child) in value.as_object().unwrap() {
                let name = format!("- `{field}` ");
                assert!(
                    definitions.lines().any(|line| line.starts_with(&name)),
                    "missing {section}.{field}"
                );
                if child.is_object() {
                    check(field, child);
                }
            }
        }

        let events = [
            Event::Admitted {
                label: "1".into(),
                labels: vec![],
            },
            Event::Started {
                writer: "a".into(),
                wishes: 0,
                digest: None,
                anew: false,
            },
            work(Role::Writer, "a", None),
        ];
        let json = serde_json::to_value(Metrics::of(&entries("o/r#1", &events), 0, 9000)).unwrap();
        check("total", &json["total"]);
        check("models", &json["models"][0]);
    }

    #[test]
    fn drafts_sent_back_from_review_are_missing_from_the_ready_count() {
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec![],
        };
        let in_review = [
            admitted.clone(),
            Event::Started {
                writer: "a".into(),
                wishes: 0,
                digest: None,
                anew: false,
            },
            committed("a"),
            Event::CheckPassed { head: "a".into() },
        ];
        let mut all = entries("o/r#1", &[admitted]);
        all.extend(entries("o/r#2", &in_review));
        let mut sent_back = in_review.to_vec();
        sent_back.push(Event::Failed {
            fault: Fault::Draft(Draft::ReviewFindings),
            detail: String::new(),
            agent: None,
        });
        all.extend(entries("o/r#3", &sent_back));

        let metrics = Metrics::of(&all, 0, 9000);
        let json = serde_json::to_value(&metrics).unwrap();
        assert_eq!(json["total"]["ready"], 2);
        assert_eq!(json["total"]["awaiting_review"], 1);
        assert!(metrics.to_string().contains("2 ready, 1 awaiting review"));
    }

    #[test]
    fn an_empty_ledger_counts_phantom_ready_work() {
        assert_eq!(Metrics::of(&[], 0, 9000).total.ready, 0);
    }

    #[test]
    fn a_monitor_can_not_read_a_name_or_takes_an_unknown_cost_for_none() {
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec![],
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
            digest: None,
            anew: false,
        };
        let paid = work(Role::Writer, "a \"b\"\\c", Some(1_500_000));
        let all = entries("o/r#1", &[admitted, started, paid, work(Role::Writer, "x", None)]);
        let text = Metrics::of(&all, 0, 9000).prometheus();
        for line in [
            "# TYPE shipru_issues_ended_total counter",
            "shipru_issues_open 1",
            r#"shipru_cost_usd_total{model="a \"b\"\\c",role="writer"} 1.500000"#,
            r#"shipru_sessions_unknown_cost_total{model="x",role="writer"} 1"#,
            r#"shipru_tokens_total{model="x",role="writer",kind="input"} 0"#,
        ] {
            assert!(text.lines().any(|one| one == line), "{line} is not in\n{text}");
        }
    }

    #[test]
    fn a_draft_that_landed_after_the_label_was_put_on_again_counts_for_nobody() {
        let withdrawn = Event::Withdrawn {
            why: Cancelled::Unlabelled,
        };
        let again = |label: &str| Event::Relabelled {
            label: label.into(),
            labels: vec![],
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
            digest: None,
            anew: false,
        };
        let first = [
            Event::Admitted {
                label: "1".into(),
                labels: vec![],
            },
            started.clone(),
            work(Role::Writer, "good", Some(5)),
            committed("a"),
        ];
        let merged = Event::Merged {
            head: "a".into(),
            commit: "m".into(),
            by: MergedBy::Person,
        };
        let twice = vec![withdrawn.clone(), again("2"), withdrawn.clone(), again("3")];
        let another = work(Role::Writer, "other", Some(1));
        let next = vec![started, another, committed("b")];
        let relabelled = vec![withdrawn, again("2")];
        let drafted = [&relabelled[..], &next].concat();
        // The pull request still shows the first draft while the next one is checked.
        let failed = Event::Failed {
            fault: Fault::Draft(Draft::ReviewFindings),
            detail: String::new(),
            agent: None,
        };
        let replaced = [&[failed], &next[..], &relabelled].concat();
        let same = [&drafted[..4], &[committed("a")]].concat();
        for (between, drafts) in [(twice, 1), (drafted, 2), (replaced, 2), (same, 2)] {
            let events = [&first[..], &between, std::slice::from_ref(&merged)].concat();
            let metrics = Metrics::of(&entries("o/r#1", &events), 0, 9000);
            assert_eq!((metrics.total.landed, metrics.total.withdrawn), (1, 0));
            assert_eq!((metrics.rounds[0].edited, metrics.rounds[0].drafts), (false, drafts));
            let good = metrics.models.iter().find(|one| one.model == "good").unwrap();
            assert_eq!((good.ended, good.landed), (1, 1));
        }
    }

    #[test]
    fn a_round_exports_the_wrong_shipru_merge_commit() {
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
            digest: None,
            anew: false,
        };
        let mut events = vec![
            Event::Admitted {
                label: "1".into(),
                labels: vec![],
            },
            started.clone(),
            committed("draft"),
        ];
        let mut all = entries("o/r#1", &events);
        let merged = |by| Event::Merged {
            head: "draft".into(),
            commit: "squash".into(),
            by,
        };
        events.push(merged(MergedBy::Person));
        all.extend(entries("o/r#2", &events));
        events.pop();
        // The next writer hands in the same draft, so both rounds fold into the first.
        events.extend([
            Event::Withdrawn {
                why: Cancelled::Unlabelled,
            },
            Event::Relabelled {
                label: "2".into(),
                labels: vec![],
            },
            started,
            committed("draft"),
            Event::CheckPassed { head: "draft".into() },
            Event::Approved {
                head: "draft".into(),
                by: "x".into(),
            },
            merged(MergedBy::Shipru),
        ]);
        all.extend(entries("o/r#3", &events));
        let rounds = serde_json::to_value(Metrics::of(&all, 0, 11000).rounds).unwrap();
        assert_eq!(rounds.as_array().unwrap().len(), 3);
        for index in [0, 1] {
            assert_eq!(rounds[index].get("shipru_merge_commit"), Some(&serde_json::Value::Null));
        }
        assert_eq!(rounds[2]["shipru_merge_commit"], "squash");
    }

    #[test]
    fn help_with_an_issue_is_hidden_in_what_landed_unaided() {
        let labels = Vec::new;
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: labels(),
        };
        let stopped = Event::Stopped {
            why: StopReason::OutOfAttempts,
        };
        let withdrawn = Event::Withdrawn {
            why: Cancelled::Unlabelled,
        };
        let again = Event::Relabelled {
            label: "2".into(),
            labels: labels(),
        };
        let merged = |head: &str| Event::Merged {
            head: head.into(),
            commit: "m".into(),
            by: MergedBy::Shipru,
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
            digest: None,
            anew: false,
        };
        let wrote = work(Role::Writer, "good", None);
        let a_draft = vec![started.clone(), wrote.clone(), committed("a"), withdrawn.clone()];
        // It may have left lines that no draft counts, and the next writer goes on from them.
        let no_draft = vec![started.clone(), wrote, withdrawn.clone()];
        for (first, second, unaided) in [
            (vec![stopped], "b", 0),
            (a_draft.clone(), "b", 0),
            // The next writer hands in the first draft again.
            (a_draft, "a", 0),
            (no_draft, "b", 0),
            // No agent had begun, so nobody helped: it only waited.
            (vec![withdrawn], "b", 1),
        ] {
            let rest = [
                again.clone(),
                started.clone(),
                committed(second),
                Event::CheckPassed { head: second.into() },
                Event::Approved {
                    head: second.into(),
                    by: "x".into(),
                },
                merged(second),
            ];
            let events = [std::slice::from_ref(&admitted), &first[..], &rest].concat();
            let total = Metrics::of(&entries("o/r#1", &events), 0, 9000).total;
            assert_eq!((total.landed, total.unaided), (1, unaided), "{first:?}");
        }
        let asked = Event::Started {
            writer: "a".into(),
            wishes: 1,
            digest: None,
            anew: true,
        };
        let approved = Event::Approved {
            head: "b".into(),
            by: "x".into(),
        };
        let passed = Event::CheckPassed { head: "b".into() };
        let events = [admitted, asked, committed("b"), passed, approved, merged("b")];
        let total = Metrics::of(&entries("o/r#1", &events), 0, 9000).total;
        assert_eq!((total.landed, total.unaided, total.redone), (1, 0, 1));
    }

    #[test]
    fn a_new_commit_inherits_a_wait_for_a_person() {
        let mut events = vec![Event::Admitted {
            label: "1".into(),
            labels: vec![],
        }];
        let json = |events: &[Event]| serde_json::to_value(Metrics::of(&entries("o/r#1", events), 0, 9000)).unwrap();
        assert_eq!(json(&events)["rounds"][0].get("began"), Some(&serde_json::Value::Null));
        let approved = |head: &str| Event::Approved {
            head: head.into(),
            by: "x".into(),
        };
        events.extend([
            Event::Started {
                writer: "a".into(),
                wishes: 0,
                digest: None,
                anew: false,
            },
            committed("a"),
            Event::CheckPassed { head: "a".into() },
            approved("a"),
            Event::MergeWait {
                head: "a".into(),
                waits_for_person: true,
            },
            Event::CaughtUp { head: "b".into() },
            Event::CheckPassed { head: "b".into() },
            approved("b"),
        ]);
        let metrics = json(&events);
        assert_eq!(metrics["rounds"][0]["began"], 1000);
        assert_eq!(metrics["rounds"][0]["waits_for_person"], false);
    }

    fn sampled(rest: &[Event]) -> Vec<Reviewed> {
        let mut events = vec![
            Event::Admitted {
                label: "1".into(),
                labels: vec![],
            },
            Event::Started {
                writer: "a".into(),
                wishes: 0,
                digest: None,
                anew: false,
            },
            work(Role::Writer, "writer", None),
            committed("a"),
            Event::CheckPassed { head: "a".into() },
            work(Role::Reviewer, "one", None),
            Event::PassedOnce {
                head: "a".into(),
                by: "a".into(),
            },
        ];
        events.extend_from_slice(rest);
        Metrics::of(&entries("o/r#1", &events), 0, 9000)
            .rounds
            .remove(0)
            .reviews
    }

    #[test]
    fn a_missed_fault_counts_for_nobody() {
        let reviews = sampled(&[
            work(Role::Reviewer, "two", None),
            Event::Failed {
                fault: Fault::Draft(Draft::ReviewFindings),
                detail: "a.rs:1: wrong".into(),
                agent: Some("b".into()),
            },
        ]);
        assert_eq!(reviews.len(), 2);
        let (one, two) = (&reviews[0], &reviews[1]);
        assert!(one.first && !one.second && !one.refused);
        assert_eq!((one.reviewer.as_str(), one.missed), ("one", Some(true)));
        assert!(!two.first && two.second && two.refused);
        assert_eq!((two.reviewer.as_str(), two.missed), ("two", None));
    }

    #[test]
    fn a_review_that_was_left_out_counts_twice() {
        let reviews = sampled(&[Event::Approved {
            head: "a".into(),
            by: "a".into(),
        }]);
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].missed, None);
    }

    #[test]
    fn a_second_pass_looks_like_no_second_review() {
        let reviews = sampled(&[
            work(Role::Reviewer, "two", None),
            Event::Approved {
                head: "a".into(),
                by: "b".into(),
            },
        ]);
        assert_eq!(reviews[0].missed, Some(false));
        assert!(reviews[1].second);
    }

    #[test]
    fn a_new_head_finishes_the_previous_heads_review() {
        let reviews = sampled(&[
            Event::CaughtUp { head: "b".into() },
            Event::CheckPassed { head: "b".into() },
            work(Role::Reviewer, "two", None),
            Event::Approved {
                head: "b".into(),
                by: "b".into(),
            },
        ]);
        assert_eq!(reviews[0].missed, None);
        assert!(!reviews[1].second);
    }

    #[test]
    fn a_refusal_counts_for_another_pair_or_for_a_review_without_a_verdict() {
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec![],
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
            digest: None,
            anew: false,
        };
        let failed = |fault| Event::Failed {
            fault,
            detail: "a.rs:1: wrong".into(),
            agent: None,
        };
        let events = [
            admitted,
            started.clone(),
            work(Role::Writer, "one", None),
            committed("a"),
            Event::CheckPassed { head: "a".into() },
            work(Role::Reviewer, "silent", None),
            failed(Fault::Ours(Ours::NoVerdict)),
            work(Role::Reviewer, "strict", None),
            failed(Fault::Draft(Draft::ReviewFindings)),
            started,
            work(Role::Writer, "two", None),
            committed("b"),
            Event::CheckPassed { head: "b".into() },
            work(Role::Reviewer, "strict", None),
            Event::Approved {
                head: "b".into(),
                by: "x".into(),
            },
        ];
        let metrics = Metrics::of(&entries("o/r#1", &events), 0, 99_000);
        assert!(
            metrics.rounds[0]
                .reviews
                .iter()
                .all(|one| !one.second && one.missed.is_none())
        );
        let pairs: Vec<_> = metrics.rounds[0]
            .reviews
            .iter()
            .map(|one| (one.writer.as_str(), one.reviewer.as_str(), one.first, one.refused))
            .collect();
        assert_eq!(pairs, [("one", "strict", true, true), ("two", "strict", false, false)]);
        let said: Vec<_> = metrics.rounds[0]
            .reviews
            .iter()
            .map(|one| one.findings.as_deref())
            .collect();
        assert_eq!(said, [Some("a.rs:1: wrong"), None]);
        // Which rules a writer had depends on when it began.
        let began: Vec<_> = metrics.rounds[0].reviews.iter().map(|one| one.began).collect();
        assert_eq!(metrics.rounds[0].began, Some(1000));
        assert_eq!(began, [Some(1000), Some(9000)]);
    }

    #[test]
    fn a_writer_that_says_why_it_changes_nothing_is_only_counted() {
        let events = [
            Event::Admitted {
                label: "1".into(),
                labels: vec![],
            },
            Event::Started {
                writer: "a".into(),
                wishes: 0,
                digest: None,
                anew: false,
            },
            Event::Failed {
                fault: Fault::Draft(Draft::Empty),
                detail: "no access".into(),
                agent: Some("a".into()),
            },
        ];
        let metrics = Metrics::of(&entries("o/r#1", &events), 0, 9000);
        assert_eq!(metrics.rounds[0].failures[0].said.as_deref(), Some("no access"));
    }

    #[test]
    fn an_offered_pull_request_loses_its_writers_or_counts_as_zero_lines() {
        let offer = Event::Offered {
            label: "1".into(),
            labels: vec![],
            head: "a".into(),
            families: vec!["one".into(), "two".into()],
            base: None,
            base_change: None,
            off_default: false,
            closes: vec![],
            files: vec![],
        };
        let approved = Event::Approved {
            head: "a".into(),
            by: "a".into(),
        };
        let events = [offer, work(Role::Reviewer, "strict", None), approved];
        let metrics = Metrics::of(&entries("o/r#1", &events), 0, 9000);
        assert_eq!(metrics.rounds[0].pull, Some(1));
        let review = &metrics.rounds[0].reviews[0];
        assert_eq!((review.writer.as_str(), review.added), ("one, two", None));
    }

    #[test]
    fn a_repair_is_charged_to_the_reviewer_of_an_earlier_version() {
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec![],
        };
        let merged = Event::Merged {
            head: "b".into(),
            commit: "m".into(),
            by: MergedBy::Person,
        };
        let mut all = entries(
            "o/r#1",
            &[
                admitted.clone(),
                Event::Started {
                    writer: "a".into(),
                    wishes: 0,
                    digest: None,
                    anew: false,
                },
                work(Role::Writer, "same", None),
                committed("a"),
                Event::CheckPassed { head: "a".into() },
                work(Role::Reviewer, "early", None),
                Event::Approved {
                    head: "a".into(),
                    by: "x".into(),
                },
                Event::CaughtUp { head: "b".into() },
                Event::CheckPassed { head: "b".into() },
                work(Role::Reviewer, "same", None),
                Event::Approved {
                    head: "b".into(),
                    by: "y".into(),
                },
                merged.clone(),
                Event::Followed {
                    reverted: false,
                    repaired: true,
                },
            ],
        );
        all.extend(entries(
            "o/r#2",
            &[
                admitted.clone(),
                merged.clone(),
                Event::Followed {
                    reverted: true,
                    repaired: false,
                },
            ],
        ));
        all.extend(entries("o/r#3", &[admitted, merged]));
        let metrics = Metrics::of(&all, 0, 20000);
        assert!(metrics.rounds[2].followed.is_none());
        let total = metrics.total;
        assert_eq!((total.followed, total.reverted, total.repaired), (2, 1, 1));
        let rows: Vec<_> = metrics
            .models
            .iter()
            .map(|m| (m.model.as_str(), m.role, m.followed, m.reverted, m.repaired))
            .collect();
        assert_eq!(
            rows,
            [
                ("early", Role::Reviewer, 0, 0, 0),
                ("same", Role::Writer, 1, 0, 1),
                ("same", Role::Reviewer, 1, 0, 1),
            ]
        );
    }

    #[test]
    fn a_model_looks_better_or_cheaper_than_it_was() {
        let (admitted, started) = (
            Event::Admitted {
                label: "1".into(),
                labels: vec!["bug".into()],
            },
            Event::Started {
                writer: "a".into(),
                wishes: 0,
                digest: None,
                anew: false,
            },
        );
        let failed = |fault| Event::Failed {
            fault,
            detail: String::new(),
            agent: Some("a".into()),
        };
        let merged = |head: &str, by| Event::Merged {
            head: head.into(),
            commit: "m".into(),
            by,
        };
        let mut all = entries(
            "o/r#1",
            &[
                admitted.clone(),
                started.clone(),
                work(Role::Writer, "cheap", Some(5)),
                committed("a"),
                failed(Fault::Draft(Draft::CheckFailed)),
                started.clone(),
                failed(Fault::Ours(Ours::AgentStopped)),
                started.clone(),
                work(Role::Writer, "good", None),
                committed("b"),
                Event::CheckPassed { head: "b".into() },
                work(Role::Reviewer, "cheap", Some(1)),
                Event::Approved {
                    head: "b".into(),
                    by: "x".into(),
                },
                Event::CaughtUp { head: "b+".into() },
                Event::CheckPassed { head: "b+".into() },
                Event::Approved {
                    head: "b+".into(),
                    by: "x".into(),
                },
                merged("b+", MergedBy::Shipru),
                Event::Aged { kept: 4, added: 9 },
            ],
        );
        all.extend(entries(
            "o/r#2",
            &[
                admitted.clone(),
                started,
                work(Role::Writer, "good", Some(7)),
                committed("c"),
                merged("other", MergedBy::Person),
            ],
        ));
        all.extend(entries("o/r#3", &[admitted]));

        let Metrics {
            total, models, rounds, ..
        } = Metrics::of(&all, 0, 9000);
        assert_eq!(
            (total.taken, total.landed, total.unaided, total.unfinished),
            (3, 2, 1, 1)
        );
        // One was looked at two weeks later, and less than half of it was left.
        assert_eq!((total.aged, total.standing), (1, 0));
        assert_eq!((total.faults.ours, total.faults.draft), (1, 1));
        // Work that failed is paid for too, and an unknown cost is not a cost of zero.
        assert_eq!(
            (total.used.cost, total.used.unknown_cost, total.used.unknown_tokens),
            (13, 1, 4)
        );
        assert_eq!(total.median_seconds_to_land, Some(16));

        let models: Vec<_> = models
            .iter()
            .map(|m| (m.model.as_str(), m.role, m.ended, m.landed))
            .collect();
        let writer = |model, ended, landed| (model, Role::Writer, ended, landed);
        assert_eq!(
            models,
            [
                writer("cheap", 0, 0),
                ("cheap", Role::Reviewer, 0, 0),
                writer("good", 2, 2)
            ]
        );

        assert_eq!((rounds[0].drafts, rounds[0].edited, rounds[1].edited), (2, false, true));
        assert_eq!(
            serde_json::to_value(&rounds[0].failures).unwrap(),
            serde_json::json!([
                { "at": 4000, "stage": "checking", "whose": "draft", "what": "check_failed", "agent": "a" },
                { "at": 6000, "stage": "drafting", "whose": "ours", "what": "agent_stopped", "agent": "a" },
            ]),
            "a failure is counted against another step, time or agent"
        );
        assert_eq!(rounds[0].seconds.values().sum::<u64>(), 16);
        assert_eq!(rounds[2].seconds["ready"], 9, "the wait until now is missing");
        assert!(Metrics::of(&all, 1, 9000).rounds.is_empty());

        // What still goes wrong shows, and what is over doesn't.
        let stuck = &all[..7];
        let round = &Metrics::of(stuck, 0, 9000).rounds[0];
        assert_eq!((round.trouble, round.tries), (Some(Ours::AgentStopped), 1));
        assert_eq!((rounds[0].trouble, rounds[0].tries), (None, 0));
    }
}
