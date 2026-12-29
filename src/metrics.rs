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
    /// A merge can supersede an earlier end without changing the legacy `ended` field.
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

    pub fn with_days(ledger: &Reader, since: u64, now: u64) -> Result<JsonMetrics, ledger::Error> {
        let entries = ledger.entries()?;
        let mut days = Days {
            ledger,
            rows: BTreeMap::new(),
        };
        let rounds = rounds(&entries, now);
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
        } else if self.ended.is_none() || before != self.stage || matches!(entry.event, Event::Merged { .. }) {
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
            if let Some((at, model)) = &round.end {
                let row = self.row(*at, model.as_deref(), Role::Writer, &round.labels, &round.repository)?;
                row.ended(round, *at);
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
    ) -> Result<&mut DayCounts, ledger::Error> {
        let label = |prefix: &str| labels.iter().find_map(|label| label.strip_prefix(prefix)).map(str::to_owned);
        Ok(self
            .rows
            .entry(DayKey {
                date: self.ledger.local_date(at)?,
                model: model.filter(|model| !model.is_empty()).map(str::to_owned),
                role: role_name(role),
                complexity: label("complexity:"),
                kind: label("kind:"),
                repository: repository.to_owned(),
            })
            .or_default())
    }

    fn sessions(&mut self, entries: &[Entry]) -> Result<(), ledger::Error> {
        let mut labels: &[String] = &[];
        let mut review: Option<(u64, &Work)> = None;
        for entry in entries {
            let repo = entry.id.repo();
            match &entry.event {
                Event::Admitted { labels: new, .. }
                | Event::Relabelled { labels: new, .. }
                | Event::Offered { labels: new, .. } => {
                    labels = new;
                    review = None;
                }
                Event::Worked(work) => {
                    self.row(entry.at, Some(&work.agent.model), work.role, labels, repo)?.worked(work);
                    review = (work.role == Role::Reviewer).then_some((entry.at, work));
                }
                event => {
                    // Only the session immediately before the verdict produced it.
                    let last = review.take();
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
                    let model = work.map(|work| work.agent.model.as_str());
                    let row = self.row(at, model, Role::Reviewer, labels, repo)?;
                    if passed {
                        row.verdicts_pass += 1;
                    } else {
                        row.verdicts_fail += 1;
                        row.findings.add(work.and_then(|work| work.findings).map(u64::from));
                    }
                }
            }
        }
        Ok(())
    }
}

impl DayCounts {
    fn ended(&mut self, round: &Round, at: u64) {
        self.attempts += 1;
        self.redone += u64::from(round.drafts.saturating_sub(1));
        self.retries_ours += u64::from(round.faults.ours);
        let elapsed = at.saturating_sub(round.taken);
        self.seconds += elapsed / 1000;
        self.seconds_count += 1;
        self.withdrawn += u64::from(round.stage == Stage::Withdrawn.name());
        self.stopped += u64::from(round.stage == Stage::Stopped.name());
        if round.stage != Stage::Landed.name() {
            return;
        }
        self.merged += 1;
        let turned_down = round.failures.iter().any(|failed| {
            matches!(failed.fault, Fault::Draft(Draft::ReviewFindings | Draft::ChangesAsked))
        });
        self.first_review_passed += u64::from(!turned_down);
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

    fn worked(&mut self, work: &Work) {
        self.sessions += 1;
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
            let landed = if *role == Role::Writer {
                format!("{landed} of {ended}")
            } else {
                String::new()
            };
            let role = role_name(*role);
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
    use shipru_core::{Agent, Cancelled, Item, ItemId, Seconds};

    use super::*;

    fn work(role: Role, model: &str, cost: Option<u64>) -> Event {
        Event::Worked(session(role, model, cost))
    }

    fn session(role: Role, model: &str, cost: Option<u64>) -> Work {
        Work {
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
        }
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

    fn committed(head: &str) -> Event {
        Event::Committed {
            head: head.into(),
            files: 1,
            added: 2,
            removed: 3,
            answers: String::new(),
        }
    }

    fn ledger(entries: &[Entry]) -> (tempfile::TempDir, Reader) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ledger.db");
        drop(crate::ledger::Ledger::open(&path).unwrap());
        let db = rusqlite::Connection::open(&path).unwrap();
        let mut previous = None;
        let mut seq = 0;
        for entry in entries {
            let from = previous.filter(|last: &&Entry| last.id == entry.id);
            seq = if from.is_some() { seq + 1 } else { 1 };
            db.execute(
                "INSERT INTO entry (item, seq, at, from_stage, to_stage, event) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                (
                    entry.id.to_string(),
                    seq,
                    entry.at,
                    from.map(|last| last.after.stage.name()),
                    entry.after.stage.name(),
                    serde_json::to_string(&entry.event).unwrap(),
                ),
            )
            .unwrap();
            previous = Some(entry);
        }
        (folder, Reader::open(&path).unwrap())
    }

    fn admitted(labels: &[&str]) -> Event {
        Event::Admitted {
            label: "1".into(),
            labels: labels.iter().copied().map(str::to_owned).collect(),
        }
    }

    fn started() -> Event {
        Event::Started {
            writer: "a".into(),
            wishes: 0,
            anew: false,
        }
    }

    fn merged(head: &str) -> Event {
        Event::Merged {
            head: head.into(),
            commit: "m".into(),
            by: MergedBy::Person,
        }
    }

    #[test]
    fn a_day_counts_an_attempt_or_its_cost_twice_or_not_at_all() {
        let paid = |cost, input, cached, output| {
            Event::Worked(Work {
                tokens: Some(Tokens { input, cached, output }),
                ..session(Role::Writer, "writer", cost)
            })
        };
        let mut all = entries(
            "o/r#1",
            &[
                admitted(&[]),
                started(),
                paid(Some(10_000), 10, 4, 2),
                committed("a"),
                merged("a"),
            ],
        );
        all.extend(entries(
            "o/r#2",
            &[
                admitted(&[]),
                started(),
                paid(Some(20_000), 20, 5, 3),
                paid(None, 30, 6, 4),
                Event::Withdrawn {
                    why: Cancelled::Unlabelled,
                },
            ],
        ));
        let day = 1_700_000_000_000;
        for entry in &mut all {
            entry.at = day;
        }
        let (_folder, ledger) = ledger(&all);
        let metrics = Metrics::with_days(&ledger, day + 1, day + 1).unwrap();
        assert!(metrics.metrics.rounds.is_empty());
        let [row] = metrics.days.as_slice() else {
            panic!("expected one writer row");
        };
        let counts = &row.counts;
        assert_eq!((counts.attempts, counts.merged, counts.withdrawn), (2, 1, 1));
        assert_eq!(
            (counts.sessions, counts.cost_microusd, counts.unknown_cost_sessions),
            (3, 30_000, 1)
        );
        assert_eq!(
            (counts.tokens_in.0, counts.tokens_cached.0, counts.tokens_out.0),
            (Some(60), Some(15), Some(9))
        );
    }

    #[test]
    fn a_late_fact_lands_on_the_wrong_day() {
        let (_clock_folder, clock) = ledger(&[]);
        // Find a local midnight without assuming the test process runs in UTC.
        let (mut before, mut after) = (1_700_000_000, 1_700_086_400);
        let first = clock.local_date(before * 1000).unwrap();
        while after - before > 1 {
            let middle = (before + after) / 2;
            if clock.local_date(middle * 1000).unwrap() == first {
                before = middle;
            } else {
                after = middle;
            }
        }
        let midnight = after * 1000;
        let mut all = entries(
            "o/r#1",
            &[
                admitted(&[]),
                started(),
                work(Role::Writer, "writer", None),
                committed("a"),
                Event::CheckPassed { head: "a".into() },
                work(Role::Reviewer, "reviewer", Some(42)),
                Event::Approved {
                    head: "a".into(),
                    by: "a".into(),
                },
                merged("a"),
                Event::Aged { kept: 1, added: 3 },
            ],
        );
        let late = midnight + 14 * 86_400_000;
        for (entry, at) in all.iter_mut().zip([
            midnight - 6000,
            midnight - 5000,
            midnight - 4000,
            midnight - 3000,
            midnight - 2000,
            midnight - 1000,
            midnight,
            midnight + 1000,
            late,
        ]) {
            entry.at = at;
        }
        let (_folder, ledger) = ledger(&all);
        let metrics = Metrics::with_days(&ledger, 0, late).unwrap();
        let [review, writing, landing] = metrics.days.as_slice() else {
            panic!("expected two session rows before midnight and one merge row after");
        };
        assert_eq!(review.key.date, first);
        assert_eq!((review.counts.sessions, review.counts.verdicts_pass), (1, 1));
        assert_eq!((writing.counts.attempts, writing.counts.sessions), (0, 1));
        assert_eq!(writing.counts.tokens_in.0, None);
        assert_eq!(landing.key.date, ledger.local_date(midnight).unwrap());
        let counts = &landing.counts;
        assert_eq!((counts.attempts, counts.seconds, counts.seconds_count), (1, 7, 1));
        assert_eq!((counts.aged_count, counts.aged_kept_lines, counts.aged_added_lines), (1, 1, 3));
        assert_eq!(counts.lines_added.0, Some(3));
    }

    #[test]
    fn a_draft_that_was_not_at_fault_counts_as_redone() {
        let failed = |fault| Event::Failed {
            fault,
            detail: String::new(),
            agent: None,
        };
        let sandbox = failed(Fault::Ours(Ours::Sandbox));
        let mut all = entries(
            "o/r#1",
            &[
                admitted(&[]),
                started(),
                sandbox.clone(),
                work(Role::Writer, "first", None),
                committed("a"),
                Event::CheckPassed { head: "a".into() },
                Event::Worked(Work {
                    findings: Some(2),
                    ..session(Role::Reviewer, "reviewer", None)
                }),
                Event::Failed {
                    fault: Fault::Draft(Draft::ReviewFindings),
                    detail: String::new(),
                    agent: Some("a".into()),
                },
                started(),
                sandbox,
                work(Role::Writer, "first", None),
                committed("b"),
                failed(Fault::Draft(Draft::CheckFailed)),
                started(),
                work(Role::Writer, "last", None),
                committed("c"),
                merged("c"),
            ],
        );
        for entry in &mut all {
            entry.at = 1_700_000_000_000;
        }
        let (_folder, ledger) = ledger(&all);
        let metrics = Metrics::with_days(&ledger, 0, all[0].at).unwrap();
        let [first, last, reviewer] = metrics.days.as_slice() else {
            panic!("expected each model's own row");
        };
        assert_eq!((first.counts.attempts, first.counts.sessions), (0, 2));
        let counts = &last.counts;
        assert_eq!(
            (counts.merged, counts.redone, counts.retries_ours, counts.first_review_passed),
            (1, 2, 2, 0)
        );
        assert_eq!((reviewer.counts.verdicts_fail, reviewer.counts.findings.0), (1, Some(2)));
    }

    #[test]
    fn what_is_unknown_is_shown_as_nothing() {
        let (_folder, empty) = ledger(&[]);
        let json = serde_json::to_value(Metrics::with_days(&empty, 0, 0).unwrap()).unwrap();
        assert_eq!(json["days"], serde_json::json!([]));
        let all = entries(
            "o/r#1:x/y",
            &[admitted(&["complexity:medium", "kind:Bug"]), merged("external")],
        );
        let (_folder, ledger) = ledger(&all);
        let json = serde_json::to_value(Metrics::with_days(&ledger, 0, 1000).unwrap()).unwrap();
        assert_eq!(json["format"], 2);
        let row = json["days"][0].as_object().unwrap();
        for key in ["model", "repaired_7d", "lines_added", "lines_removed"] {
            assert!(row[key].is_null());
        }
        assert_eq!(row["complexity"], "medium");
        assert_eq!(row["kind"], "Bug");
        assert_eq!(row["repository"], "x/y");
    }

    #[test]
    fn a_timestamp_sqlite_cannot_date_is_silently_dropped() {
        let mut all = entries("o/r#1", &[admitted(&[]), merged("external")]);
        all[1].at = i64::MAX as u64;
        let (_folder, ledger) = ledger(&all);
        assert!(matches!(Metrics::with_days(&ledger, 0, 0), Err(ledger::Error::LocalDate)));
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
            let (_folder, ledger) = ledger(&entries("o/r#1", &events));
            let report = Metrics::with_days(&ledger, 0, 9000).unwrap();
            let landing = report.days.iter().find(|day| day.counts.merged == 1).unwrap();
            assert_eq!(landing.key.complexity.as_deref(), Some(latest));
            assert_eq!(landing.key.kind.as_deref(), Some(latest));
            let metrics = report.metrics;
            assert_eq!((metrics.total.landed, metrics.total.withdrawn), (1, 0));
            assert_eq!((metrics.rounds[0].edited, metrics.rounds[0].drafts), (false, drafts));
            let good = metrics.models.iter().find(|one| one.model == "good").unwrap();
            assert_eq!((good.ended, good.landed), (1, 1));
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
}
