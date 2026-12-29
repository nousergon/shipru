//! Every number Shipru reports, computed from the ledger and nothing else.
//! What an agent did not say stays unknown, and is counted as unknown.

use std::{
    collections::BTreeMap,
    fmt::{self, Write},
};

use serde::Serialize;
use shipru_core::{Draft, Event, Fault, MergedBy, Ours, Role, Stage, StopReason, Tokens, Work};

use crate::ledger::{self, Entry, Reader};

/// Raised when a field goes or changes its meaning. A new field doesn't raise it.
const FORMAT: u32 = 2;

#[derive(Debug, Serialize)]
pub struct Metrics {
    pub format: u32,
    pub total: Total,
    /// What each model did, as a writer and as a reviewer.
    pub models: Vec<Model>,
    pub rounds: Vec<Round>,
}

#[derive(Debug, Serialize)]
pub struct JsonMetrics {
    #[serde(flatten)]
    metrics: Metrics,
    /// Additive totals over the whole ledger, independent of the round filter.
    days: Vec<Day>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct DayKey {
    date: String,
    model: Option<String>,
    role: &'static str,
    complexity: Option<String>,
    kind: Option<String>,
    repository: String,
}

#[derive(Debug, Serialize)]
struct Day {
    #[serde(flatten)]
    key: DayKey,
    #[serde(flatten)]
    counts: DayCounts,
}

#[derive(Debug, Default, Serialize)]
struct DayCounts {
    attempts: u64,
    merged: u64,
    withdrawn: u64,
    stopped: u64,
    first_review_passed: u64,
    redone: u64,
    retries_ours: u64,
    seconds: u64,
    seconds_count: u64,
    landed_under_1h: u64,
    landed_1_4h: u64,
    landed_4_24h: u64,
    landed_over_24h: u64,
    lines_added: Sum,
    lines_removed: Sum,
    aged_count: u64,
    aged_kept_lines: u64,
    aged_added_lines: u64,
    repaired_7d: Option<u64>,
    verdicts_pass: u64,
    verdicts_fail: u64,
    findings: Sum,
    sessions: u64,
    unknown_cost_sessions: u64,
    tokens_in: Sum,
    tokens_cached: Sum,
    tokens_out: Sum,
    cost_microusd: u64,
}

/// An empty sum is zero; a sum with an unknown term is unknown.
#[derive(Debug, Serialize)]
#[serde(transparent)]
struct Sum(Option<u64>);

impl Default for Sum {
    fn default() -> Self {
        Self(Some(0))
    }
}

impl Sum {
    fn add(&mut self, term: Option<u64>) {
        self.0 = self.0.zip(term).map(|(total, term)| total + term);
    }
}

/// An issue from being labelled to its end. Labelling it again starts another round.
#[derive(Debug, Serialize)]
pub struct Round {
    pub item: String,
    pub labels: Vec<String>,
    /// Milliseconds since 1970, UTC.
    pub taken: u64,
    pub ended: Option<u64>,
    /// It is somebody else's pull request, and only its review was asked for.
    pub offered: bool,
    pub stage: &'static str,
    pub why: Option<StopReason>,
    /// What keeps it from going on, and how often in a row it did. It is our fault, not the item's.
    pub trouble: Option<Ours>,
    pub tries: u32,
    /// It landed exactly as an agent wrote it, Shipru merged it, and nobody sent it back to work.
    pub unaided: bool,
    /// A person merged something other than a draft of ours.
    pub edited: bool,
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
    pub sessions: Vec<Work>,
    /// Every version of its drafts, the one that counts last.
    #[serde(skip)]
    versions: Vec<Version>,
    /// Somebody sent it back to work: an earlier round had stopped, or an agent had begun in it.
    #[serde(skip)]
    again: bool,
    #[serde(skip)]
    repository: String,
    /// When and by which writer the item last ended, including a merge that supersedes an earlier end.
    #[serde(skip)]
    end: Option<(u64, Option<String>)>,
}

#[derive(Debug, Clone)]
struct Version {
    head: String,
    model: String,
    files: u32,
    added: u32,
    removed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Failed {
    pub stage: &'static str,
    #[serde(flatten)]
    pub fault: Fault,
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
    /// Landed rounds that were looked at again two weeks later, and those of which most was still there.
    pub aged: u32,
    pub standing: u32,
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
        Self::since(rounds(entries, now), since)
    }

    /// Every number, with daily totals over the whole ledger regardless of `since`.
    pub fn with_days(ledger: &Reader, since: u64, now: u64) -> Result<JsonMetrics, ledger::Error> {
        let entries = ledger.entries()?;
        let rounds = rounds(&entries, now);
        let mut days = Days {
            ledger,
            rows: BTreeMap::new(),
        };
        days.sessions(&entries)?;
        days.ends(&rounds)?;
        let days = days.rows.into_iter().map(|(key, counts)| Day { key, counts }).collect();
        Ok(JsonMetrics {
            metrics: Self::since(rounds, since),
            days,
        })
    }

    fn since(mut rounds: Vec<Round>, since: u64) -> Self {
        rounds.retain(|round| round.taken >= since);
        Self {
            format: FORMAT,
            total: total(&rounds),
            models: models(&rounds),
            rounds,
        }
    }
}

fn rounds(entries: &[Entry], now: u64) -> Vec<Round> {
    let mut rounds: Vec<Round> = vec![];
    for (n, entry) in entries.iter().enumerate() {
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
    rounds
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
        landed.labels = round.labels;
        landed.drafts += round.drafts;
        landed.redone |= round.redone;
        landed.sessions.extend(round.sessions);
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
            ended: None,
            offered: entry.after.offered.is_some(),
            stage: entry.after.stage.name(),
            why: None,
            trouble: None,
            tries: 0,
            unaided: false,
            edited: false,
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
            versions: vec![],
            again: false,
            repository: entry.id.repo().to_owned(),
            end: None,
        }
    }

    fn last_writer(&self) -> Option<&str> {
        self.sessions
            .iter()
            .rev()
            .find(|work| work.role == Role::Writer)
            .map(|work| work.agent.model.as_str())
    }

    fn counts(&mut self, version: Version) {
        (self.files, self.added, self.removed) = (version.files, version.added, version.removed);
        self.versions.push(version);
    }

    fn note(&mut self, entry: &Entry, until: u64) {
        let stage = entry.after.stage;
        let before = std::mem::replace(&mut self.stage, stage.name());
        if stage.unfinished() {
            *self.seconds.entry(stage.name()).or_default() += until.saturating_sub(entry.at) / 1000;
        } else if self.ended.is_none() || before != self.stage || matches!(&entry.event, Event::Merged { .. }) {
            self.end = Some((entry.at, self.last_writer().map(str::to_owned)));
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
            Event::Started { .. } | Event::Worked(_) | Event::Intended { .. } | Event::Settled { .. } => {}
            _ => (self.trouble, self.tries) = (None, 0),
        }
        match &entry.event {
            Event::Started { wishes, anew, .. } => {
                self.again |= *wishes > 0;
                self.redone |= *anew;
            }
            Event::Committed {
                head,
                files,
                added,
                removed,
                ..
            } => {
                self.drafts += 1;
                self.counts(Version {
                    head: head.clone(),
                    model: self.last_writer().unwrap_or_default().to_owned(),
                    files: *files,
                    added: *added,
                    removed: *removed,
                });
            }
            Event::Aged { kept, added } => {
                self.aged = Some(Aged {
                    kept: *kept,
                    added: *added,
                });
            }
            Event::Worked(work) => self.sessions.push(work.clone()),
            Event::Failed { fault, .. } => {
                self.faults.add(*fault);
                self.failures.push(Failed {
                    stage: before,
                    fault: *fault,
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
            Event::Merged { by, head, .. } => {
                self.aged = None;
                self.unaided = *by == MergedBy::Shipru && !self.again;
                let ours = self.versions.iter().find(|one| one.head == *head).cloned();
                self.edited = ours.is_none();
                // The newest one may still have been on its way.
                ours.into_iter().for_each(|merged| self.counts(merged));
            }
            _ => {}
        }
    }
}

struct Days<'a> {
    ledger: &'a Reader,
    rows: BTreeMap<DayKey, DayCounts>,
}

impl Days<'_> {
    fn ends(&mut self, rounds: &[Round]) -> Result<(), ledger::Error> {
        for round in rounds.iter().filter(|round| !round.offered) {
            let Some((at, writer)) = &round.end else {
                continue;
            };
            // The draft that counts may predate the last writer session.
            let model = round
                .versions
                .last()
                .map(|draft| draft.model.as_str())
                .or(writer.as_deref());
            let elapsed = self
                .ledger
                .local_date(round.taken)?
                .and_then(|_| at.checked_sub(round.taken));
            if let Some(row) = self.row(*at, model, Role::Writer, &round.labels, &round.repository)? {
                row.ended(round, elapsed);
            }
        }
        Ok(())
    }

    fn row(
        &mut self,
        at: u64,
        model: Option<&str>,
        role: Role,
        labels: &[String],
        repository: &str,
    ) -> Result<Option<&mut DayCounts>, ledger::Error> {
        let Some(date) = self.ledger.local_date(at)? else {
            return Ok(None);
        };
        let label = |prefix: &str| labels.iter().find_map(|label| label.strip_prefix(prefix)).map(str::to_owned);
        let key = DayKey {
            date,
            model: model.filter(|model| !model.is_empty()).map(str::to_owned),
            role: role_name(role),
            complexity: label("complexity:"),
            kind: label("kind:"),
            repository: repository.to_owned(),
        };
        Ok(Some(self.rows.entry(key).or_default()))
    }

    fn sessions(&mut self, entries: &[Entry]) -> Result<(), ledger::Error> {
        let mut item_labels: BTreeMap<shipru_core::ItemId, Vec<String>> = BTreeMap::new();
        let mut last_review: BTreeMap<shipru_core::ItemId, (u64, Work)> = BTreeMap::new();
        for entry in entries {
            let repo = entry.id.repo();
            match &entry.event {
                Event::Admitted { labels, .. }
                | Event::Relabelled { labels, .. }
                | Event::Offered { labels, .. } => {
                    item_labels.insert(entry.id.clone(), labels.clone());
                    last_review.remove(&entry.id);
                }
                Event::Worked(work) => {
                    let labels: &[String] = item_labels.get(&entry.id).map_or(&[], |labels| labels.as_slice());
                    if let Some(row) = self.row(entry.at, Some(&work.agent.model), work.role, labels, repo)? {
                        row.worked(work);
                    }
                    if work.role == Role::Reviewer {
                        last_review.insert(entry.id.clone(), (entry.at, work.clone()));
                    } else {
                        last_review.remove(&entry.id);
                    }
                }
                event => {
                    let labels: &[String] = item_labels.get(&entry.id).map_or(&[], |labels| labels.as_slice());
                    let last = last_review.remove(&entry.id);
                    let (passed, by) = match event {
                        Event::Approved { by, .. } => (true, Some(by.as_str())),
                        Event::Failed {
                            fault: Fault::Draft(Draft::ReviewFindings),
                            agent,
                            ..
                        } => (false, agent.as_deref()),
                        _ => continue,
                    };
                    let (at, work) = last
                        .filter(|(_, work)| Some(work.agent.name.as_str()) == by)
                        .map_or((entry.at, None), |(at, work)| (at, Some(work)));
                    let model = work.as_ref().map(|work| work.agent.model.as_str());
                    if let Some(row) = self.row(at, model, Role::Reviewer, labels, repo)? {
                        if passed {
                            row.verdicts_pass += 1;
                        } else {
                            row.verdicts_fail += 1;
                            if work.is_none() {
                                row.findings.add(None);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl DayCounts {
    fn ended(&mut self, round: &Round, elapsed: Option<u64>) {
        self.attempts += 1;
        self.redone += u64::from(round.drafts.saturating_sub(1));
        self.retries_ours += u64::from(round.faults.ours);
        let landed = round.stage == Stage::Landed.name();
        if let Some(elapsed) = elapsed {
            self.seconds += elapsed / 1000;
            self.seconds_count += 1;
            if landed {
                self.landed_in(elapsed);
            }
        }
        self.withdrawn += u64::from(round.stage == Stage::Withdrawn.name());
        self.stopped += u64::from(round.stage == Stage::Stopped.name());
        if !landed {
            return;
        }
        self.merged += 1;
        let turned_down = round
            .failures
            .iter()
            .any(|failed| matches!(failed.fault, Fault::Draft(Draft::ReviewFindings | Draft::ChangesAsked)));
        self.first_review_passed += u64::from(!turned_down);
        let written = (!round.edited).then_some((round.added, round.removed));
        // Aging measures the merge commit itself, even when its head was not one of our drafts.
        let added = round.aged.map(|aged| aged.added).or(written.map(|(added, _)| added));
        self.lines_added.add(added.map(u64::from));
        self.lines_removed.add(written.map(|(_, removed)| u64::from(removed)));
        if let Some(aged) = round.aged {
            self.aged_count += 1;
            self.aged_kept_lines += u64::from(aged.kept);
            self.aged_added_lines += u64::from(aged.added);
        }
    }

    fn landed_in(&mut self, elapsed: u64) {
        const HOUR: u64 = 3_600_000;
        let bucket = if elapsed < HOUR {
            &mut self.landed_under_1h
        } else if elapsed < 4 * HOUR {
            &mut self.landed_1_4h
        } else if elapsed <= 24 * HOUR {
            &mut self.landed_4_24h
        } else {
            &mut self.landed_over_24h
        };
        *bucket += 1;
    }

    fn worked(&mut self, work: &Work) {
        self.sessions += 1;
        if work.role == Role::Reviewer {
            self.findings.add(work.findings.map(u64::from));
        }
        self.unknown_cost_sessions += u64::from(work.cost.is_none());
        self.cost_microusd += work.cost.unwrap_or_default();
        self.tokens_in.add(work.tokens.map(|tokens| tokens.input));
        self.tokens_cached.add(work.tokens.map(|tokens| tokens.cached));
        self.tokens_out.add(work.tokens.map(|tokens| tokens.output));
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
            ..
        } = self.total;
        writeln!(
            out,
            "{taken} taken: {landed} landed ({unaided} unaided), {already_done} already done, {stopped} stopped, {withdrawn} withdrawn, {unfinished} unfinished. {redone} begun anew"
        )?;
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
        let role = role_name(self.role);
        format!("{{model=\"{name}\",role=\"{role}\"{more}}}")
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Writer => "writer",
        Role::Reviewer => "reviewer",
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

fn total(rounds: &[Round]) -> Total {
    let mut total = Total::default();
    let mut waits = vec![];
    for round in rounds {
        round.sessions.iter().for_each(|work| total.used.add(work));
        total.faults.ours += round.faults.ours;
        if round.offered {
            total.reviewed += u32::from(round.stage == Stage::Reviewed.name());
            continue;
        }
        total.taken += 1;
        total.unaided += u32::from(round.unaided);
        total.redone += u32::from(round.redone);
        let landed = round.stage == Stage::Landed.name();
        *(match round.stage {
            _ if landed => &mut total.landed,
            stage if stage == Stage::AlreadyDone.name() => &mut total.already_done,
            stage if stage == Stage::Stopped.name() => &mut total.stopped,
            stage if stage == Stage::Withdrawn.name() => &mut total.withdrawn,
            _ => &mut total.unfinished,
        }) += 1;
        let stands = round.aged.and_then(Aged::stands);
        total.aged += u32::from(stands.is_some());
        total.standing += u32::from(stands == Some(true));
        waits.extend(
            round
                .ended
                .filter(|_| landed)
                .and_then(|ended| ended.checked_sub(round.taken))
                .map(|elapsed| elapsed / 1000),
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
        for work in &round.sessions {
            let model = &work.agent.model;
            let known = models.entry((model.clone(), work.role == Role::Reviewer));
            let known = known.or_insert_with(|| Model {
                model: model.clone(),
                role: work.role,
                used: Used::default(),
                ended: 0,
                landed: 0,
                aged: 0,
                standing: 0,
            });
            known.used.add(work);
        }
        let last = round
            .versions
            .last()
            // Nothing to change says nothing about how well a model writes.
            .filter(|_| round.ended.is_some() && round.stage != Stage::AlreadyDone.name());
        if let Some(known) = last.and_then(|last| models.get_mut(&(last.model.clone(), false))) {
            known.ended += 1;
            known.landed += u32::from(round.stage == Stage::Landed.name());
            let stands = round.aged.and_then(Aged::stands);
            known.aged += u32::from(stands.is_some());
            known.standing += u32::from(stands == Some(true));
        }
    }
    models.into_values().collect()
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use shipru_core::{Agent, Cancelled, Draft, Item, ItemId, Seconds};

    use super::*;

    fn work(role: Role, model: &str, cost: Option<u64>) -> Event {
        Event::Worked(Work {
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
        })
    }

    /// One event each second.
    fn entries(id: &str, events: &[Event]) -> Vec<Entry> {
        let id: ItemId = id.parse().unwrap();
        let mut before = None;
        let entry = |(at, event): (u64, &Event)| {
            let after = Item::after(before.as_ref(), event).unwrap();
            before = Some(after.clone());
            Entry {
                id: id.clone(),
                at: at * 1000,
                event: event.clone(),
                after,
            }
        };
        (0..).zip(events).map(entry).collect()
    }

    fn insert(db: &Connection, entries: &[Entry]) {
        let mut last: BTreeMap<ItemId, (i64, Stage)> = BTreeMap::new();
        for entry in entries {
            let (seq, from) = last
                .get(&entry.id)
                .map_or((1, None), |&(seq, stage)| (seq + 1, Some(stage.name())));
            db.execute(
                "INSERT INTO entry (item, seq, at, from_stage, to_stage, event) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    entry.id.to_string(),
                    seq,
                    entry.at as i64,
                    from,
                    entry.after.stage.name(),
                    serde_json::to_string(&entry.event).unwrap(),
                ],
            )
            .unwrap();
            last.insert(entry.id.clone(), (seq, entry.after.stage));
        }
    }

    fn ledger(entries: &[Entry]) -> (tempfile::TempDir, Reader) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ledger.db");
        drop(ledger::Ledger::open(&path).unwrap());
        let db = Connection::open(&path).unwrap();
        insert(&db, entries);
        drop(db);
        let reader = Reader::open(&path).unwrap();
        (folder, reader)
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
    fn a_monitor_can_not_read_a_name_or_takes_an_unknown_cost_for_none() {
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec![],
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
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
            labels: vec![format!("complexity:{label}"), format!("kind:{label}")],
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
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
        for (between, drafts, latest) in [(twice, 1, "3"), (drafted, 2, "2"), (replaced, 2, "2"), (same, 2, "2")] {
            let events = [&first[..], &between, std::slice::from_ref(&merged)].concat();
            let all = entries("o/r#1", &events);
            let (_folder, reader) = ledger(&all);
            let report = Metrics::with_days(&reader, 0, 9000).unwrap();
            let metrics = &report.metrics;
            assert_eq!((metrics.total.landed, metrics.total.withdrawn), (1, 0));
            assert_eq!((metrics.rounds[0].edited, metrics.rounds[0].drafts), (false, drafts));
            let good = metrics.models.iter().find(|one| one.model == "good").unwrap();
            assert_eq!((good.ended, good.landed), (1, 1));
            let landing = report.days.iter().find(|day| day.counts.merged == 1).unwrap();
            assert_eq!(landing.key.model.as_deref(), Some("good"));
            assert_eq!(landing.key.complexity.as_deref(), Some(latest));
            assert_eq!(landing.key.kind.as_deref(), Some(latest));
        }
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
    fn a_model_looks_better_or_cheaper_than_it_was() {
        let (admitted, started) = (
            Event::Admitted {
                label: "1".into(),
                labels: vec!["bug".into()],
            },
            Event::Started {
                writer: "a".into(),
                wishes: 0,
                anew: false,
            },
        );
        let failed = |fault| Event::Failed {
            fault,
            detail: String::new(),
            agent: None,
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
                { "stage": "checking", "whose": "draft", "what": "check_failed" },
                { "stage": "drafting", "whose": "ours", "what": "agent_stopped" },
            ]),
            "a failure is counted against the step after it"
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

    #[test]
    fn a_day_counts_an_attempt_or_its_cost_twice_or_not_at_all() {
        let day = 1_700_000_000_000;
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec![],
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
            anew: false,
        };
        let paid = |cost, input, cached, output| {
            Event::Worked(Work {
                role: Role::Writer,
                agent: Agent {
                    name: "a".into(),
                    program: "p".into(),
                    model: "writer".into(),
                    family: "f".into(),
                },
                instructions: String::new(),
                took: Seconds(60),
                tokens: Some(Tokens { input, cached, output }),
                cost,
                findings: None,
            })
        };
        let merged = Event::Merged {
            head: "a".into(),
            commit: "m".into(),
            by: MergedBy::Person,
        };
        let mut all = entries(
            "o/r#1",
            &[
                admitted.clone(),
                started.clone(),
                paid(Some(10_000), 10, 4, 2),
                committed("a"),
                merged,
            ],
        );
        all.extend(entries(
            "o/r#2",
            &[
                admitted,
                started,
                paid(Some(20_000), 20, 5, 3),
                paid(None, 30, 6, 4),
                Event::Withdrawn {
                    why: Cancelled::Unlabelled,
                },
            ],
        ));
        for entry in &mut all {
            entry.at = day;
        }
        let (_folder, reader) = ledger(&all);
        let report = Metrics::with_days(&reader, day + 1, day + 1).unwrap();
        assert!(report.metrics.rounds.is_empty());
        let rows: Vec<_> = report.days.iter().filter(|day| day.key.model.as_deref() == Some("writer")).collect();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!((row.key.role, row.key.repository.as_str()), ("writer", "o/r"));
        assert_eq!((row.counts.attempts, row.counts.merged, row.counts.withdrawn), (2, 1, 1));
        assert_eq!(row.counts.sessions, 3);
        assert_eq!(row.counts.cost_microusd, 30_000);
        assert_eq!(row.counts.unknown_cost_sessions, 1);
        assert_eq!(
            (row.counts.tokens_in.0, row.counts.tokens_cached.0, row.counts.tokens_out.0),
            (Some(60), Some(15), Some(9))
        );
    }

    #[test]
    fn a_late_fact_lands_on_the_wrong_day() {
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec![],
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
            anew: false,
        };
        let writer = Event::Worked(Work {
            role: Role::Writer,
            agent: Agent {
                name: "a".into(),
                program: "p".into(),
                model: "writer".into(),
                family: "f".into(),
            },
            instructions: String::new(),
            took: Seconds(1),
            tokens: None,
            cost: Some(5),
            findings: None,
        });
        let reviewer = Event::Worked(Work {
            role: Role::Reviewer,
            agent: Agent {
                name: "a".into(),
                program: "p".into(),
                model: "reviewer".into(),
                family: "f".into(),
            },
            instructions: String::new(),
            took: Seconds(1),
            tokens: None,
            cost: Some(1),
            findings: None,
        });
        let mut all = entries(
            "o/r#1",
            &[
                admitted,
                started,
                writer,
                committed("a"),
                Event::CheckPassed { head: "a".into() },
                reviewer,
                Event::Approved {
                    head: "a".into(),
                    by: "a".into(),
                },
                Event::Merged {
                    head: "a".into(),
                    commit: "m".into(),
                    by: MergedBy::Person,
                },
                Event::Aged { kept: 2, added: 3 },
            ],
        );
        let day = 1_700_000_000u64;
        let (folder, empty) = ledger(&[]);
        let (mut before, mut after) = (day, day + 86_400);
        let first = empty.local_date(before * 1000).unwrap();
        while after - before > 1 {
            let middle = (before + after) / 2;
            if empty.local_date(middle * 1000).unwrap() == first {
                before = middle;
            } else {
                after = middle;
            }
        }
        drop(empty);
        let midnight = after * 1000;
        for (entry, at) in all.iter_mut().zip([
            midnight - 6000,
            midnight - 5000,
            midnight - 4000,
            midnight - 3000,
            midnight - 2000,
            midnight - 1000,
            midnight,
            midnight + 1000,
            midnight + 14 * 86_400_000,
        ]) {
            entry.at = at;
        }
        let db = Connection::open(folder.path().join("ledger.db")).unwrap();
        insert(&db, &all);
        drop(db);
        let reader = Reader::open(&folder.path().join("ledger.db")).unwrap();
        let report = Metrics::with_days(&reader, 0, midnight).unwrap();
        assert_eq!(report.days.len(), 3, "{:?}", report.days);
        let review = &report.days[0];
        assert_eq!((review.key.model.as_deref(), review.key.role), (Some("reviewer"), "reviewer"));
        assert_eq!((review.counts.sessions, review.counts.verdicts_pass), (1, 1));
        let writing = &report.days[1];
        assert_eq!((writing.key.model.as_deref(), writing.key.role), (Some("writer"), "writer"));
        assert_eq!((writing.counts.attempts, writing.counts.sessions), (0, 1));
        assert_eq!(writing.counts.tokens_in.0, None);
        let landing = &report.days[2];
        assert_eq!((landing.key.model.as_deref(), landing.key.role), (Some("writer"), "writer"));
        assert_eq!((landing.counts.attempts, landing.counts.merged), (1, 1));
        assert_eq!((landing.counts.seconds, landing.counts.seconds_count), (7, 1));
        assert_eq!(landing.counts.landed_under_1h, 1);
        assert_eq!((landing.counts.aged_count, landing.counts.lines_added.0), (1, Some(3)));
    }

    #[test]
    fn a_retry_erases_findings_recorded_before_the_verdict() {
        let mut first = work(Role::Reviewer, "first", None);
        if let Event::Worked(work) = &mut first {
            work.findings = Some(3);
        }
        let all = entries(
            "o/r#1",
            &[
                Event::Admitted {
                    label: "1".into(),
                    labels: vec![],
                },
                Event::Started {
                    writer: "a".into(),
                    wishes: 0,
                    anew: false,
                },
                committed("a"),
                Event::CheckPassed { head: "a".into() },
                first,
                work(Role::Reviewer, "next", None),
            ],
        );
        let (_folder, reader) = ledger(&all);
        let report = Metrics::with_days(&reader, 0, 6000).unwrap();
        let first = report
            .days
            .iter()
            .find(|day| day.key.model.as_deref() == Some("first"))
            .unwrap();
        assert_eq!((first.counts.findings.0, first.counts.verdicts_fail), (Some(3), 0));
    }

    #[test]
    fn a_draft_that_was_not_at_fault_counts_as_redone() {
        let day = 1_700_000_000_000;
        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec![],
        };
        let started = Event::Started {
            writer: "a".into(),
            wishes: 0,
            anew: false,
        };
        let writer = |model| {
            Event::Worked(Work {
                role: Role::Writer,
                agent: Agent {
                    name: "a".into(),
                    program: "p".into(),
                    model: model.into(),
                    family: "f".into(),
                },
                instructions: String::new(),
                took: Seconds(1),
                tokens: None,
                cost: Some(1),
                findings: None,
            })
        };
        let reviewer = Event::Worked(Work {
            role: Role::Reviewer,
            agent: Agent {
                name: "a".into(),
                program: "p".into(),
                model: "reviewer".into(),
                family: "f".into(),
            },
            instructions: String::new(),
            took: Seconds(1),
            tokens: None,
            cost: Some(1),
            findings: Some(2),
        });
        let mut all = entries(
            "o/r#1",
            &[
                admitted,
                started.clone(),
                Event::Failed {
                    fault: Fault::Ours(Ours::Sandbox),
                    detail: String::new(),
                    agent: None,
                },
                writer("first"),
                committed("a"),
                Event::CheckPassed { head: "a".into() },
                reviewer,
                Event::Failed {
                    fault: Fault::Draft(Draft::ReviewFindings),
                    detail: String::new(),
                    agent: Some("a".into()),
                },
                started.clone(),
                Event::Failed {
                    fault: Fault::Ours(Ours::Sandbox),
                    detail: String::new(),
                    agent: None,
                },
                writer("first"),
                committed("b"),
                Event::Failed {
                    fault: Fault::Draft(Draft::CheckFailed),
                    detail: String::new(),
                    agent: None,
                },
                started,
                writer("last"),
                committed("c"),
                Event::Merged {
                    head: "c".into(),
                    commit: "m".into(),
                    by: MergedBy::Person,
                },
            ],
        );
        for entry in &mut all {
            entry.at = day;
        }
        let (_folder, reader) = ledger(&all);
        let report = Metrics::with_days(&reader, 0, day + 1).unwrap();
        let rows: Vec<_> = report.days.iter().collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].key.model.as_deref(), Some("first"));
        assert_eq!(rows[0].counts.sessions, 2);
        assert_eq!(rows[1].key.model.as_deref(), Some("last"));
        assert_eq!(
            (
                rows[1].counts.merged,
                rows[1].counts.redone,
                rows[1].counts.retries_ours,
                rows[1].counts.first_review_passed,
            ),
            (1, 2, 2, 0)
        );
        assert_eq!(rows[2].key.model.as_deref(), Some("reviewer"));
        assert_eq!((rows[2].counts.verdicts_fail, rows[2].counts.findings.0), (1, Some(2)));
    }

    #[test]
    fn what_is_unknown_is_shown_as_nothing() {
        let (_empty_folder, empty) = ledger(&[]);
        let report = Metrics::with_days(&empty, 0, 1000).unwrap();
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["format"], 2);
        assert_eq!(json["days"], serde_json::json!([]));

        let admitted = Event::Admitted {
            label: "1".into(),
            labels: vec!["complexity:medium".into(), "kind:Bug".into()],
        };
        let all = entries(
            "o/r#1:x/y",
            &[
                admitted,
                Event::Merged {
                    head: "a".into(),
                    commit: "m".into(),
                    by: MergedBy::Person,
                },
            ],
        );
        let (_folder, reader) = ledger(&all);
        let report = Metrics::with_days(&reader, 0, 1000).unwrap();
        let json = serde_json::to_value(&report).unwrap();
        let row = json["days"][0].as_object().unwrap();
        for unknown in ["model", "repaired_7d", "lines_added", "lines_removed"] {
            assert!(row.get(unknown).is_some_and(serde_json::Value::is_null), "{unknown} in {row:?}");
        }
        assert_eq!(row["complexity"], "medium");
        assert_eq!(row["kind"], "Bug");
        assert_eq!(row["repository"], "x/y");
    }

    #[test]
    fn an_invalid_timestamp_invents_a_day_or_a_zero_second_merge() {
        let mut all = entries(
            "o/r#1",
            &[
                Event::Admitted {
                    label: "1".into(),
                    labels: vec![],
                },
                Event::Merged {
                    head: "a".into(),
                    commit: "m".into(),
                    by: MergedBy::Person,
                },
            ],
        );
        all[1].at = i64::MAX as u64;
        let (_folder, reader) = ledger(&all);
        let report = Metrics::with_days(&reader, 0, 0).unwrap();
        assert_eq!(report.metrics.total.landed, 1);
        assert!(report.days.is_empty());

        all[1].at = 1000;
        for start in [i64::MAX as u64, 2000] {
            all[0].at = start;
            let (_folder, reader) = ledger(&all);
            let report = Metrics::with_days(&reader, 0, 0).unwrap();
            let row = &report.days[0].counts;
            assert_eq!((row.attempts, row.merged), (1, 1));
            assert_eq!((row.seconds_count, row.landed_under_1h), (0, 0));
            assert_eq!(report.metrics.total.median_seconds_to_land, None);
        }
    }
}
