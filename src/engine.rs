//! The loop: look at an item, do the next thing, record what happened.
//!
//! The outside world is behind two traits, so the whole loop runs in a test
//! with a fake GitHub and fake agents.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use shipru_core::{
    Action, Cancelled, Draft, Event, Fault, Item, ItemId, LINEAR, MergedBy, Ours, Review, Stage, StopReason,
    TurnedDown, Unreviewed, Verdict, Work, spec,
};
use tracing::{error, field::debug, info, warn};

use crate::{
    alert::{Alerts, LABEL_FAILED},
    compare::Choice,
    git::WEEK,
    ledger::{self, Ledger, Rival, Waiting},
    log,
    switches::{Roster, Switches},
};

/// How often one change is brought up to date and reviewed again. Few ever need three.
const CATCH_UPS: u32 = 10;

/// How long an agent that failed us rests at first, how soon an item that has to wait is looked at again, and how often
/// GitHub is asked for new ones.
const REST: Duration = Duration::from_secs(60);
/// The longest time until a waiting item is looked at again. Each look asks GitHub, which answers only so often in an hour.
const LATER: Duration = Duration::from_secs(8 * 60);

const HOUR: Duration = Duration::from_secs(60 * 60);

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long GitHub may take to merge what it was asked to, with all its checks.
const UNMERGED: Duration = Duration::from_secs(6 * 60 * 60);

/// Something that went wrong, and what to say about it.
#[derive(Debug, Clone)]
pub struct Failure {
    pub fault: Fault,
    pub detail: String,
}

/// Trouble outside the item: GitHub did not answer, or refused our sign-in.
#[derive(Debug, Clone)]
pub struct Trouble {
    pub what: Ours,
    pub detail: String,
}

impl From<Trouble> for Failure {
    fn from(trouble: Trouble) -> Self {
        Self {
            fault: Fault::Ours(trouble.what),
            detail: trouble.detail,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Issue {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub open: bool,
    /// The latest act of putting the ready label on. `None` if the label is off.
    pub label: Option<String>,
    /// It waits for another open issue.
    pub blocked: bool,
    /// Why it can't be worked on as it is.
    pub problem: Option<shipru_core::Issue>,
    /// It is a pull request that somebody else offers for review.
    pub offered: bool,
    /// GitHub identifies Dependabot as the pull request author.
    pub dependabot: bool,
    /// Issue bodies kept apart from the pull request author's description.
    pub linked: Vec<String>,
    pub pull: Option<u64>,
    /// What people who may change the repository asked for on its pull request, oldest first.
    pub wishes: Vec<String>,
    /// What reviews found in an earlier version, which was given up.
    pub given_up: Vec<String>,
    /// The writer is reconsidering a draft after an edit to the issue.
    pub issue_changed: bool,
    /// What the writer of the change says about it.
    pub answers: String,
    /// The reviews that turned this version down before, oldest first.
    pub heard: Vec<TurnedDown>,
}

/// A pull request that waits for a review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The item Shipru named the branch for, distinct from the pull request.
    pub origin: Option<ItemId>,
    /// What it says it does, and the issues it closes.
    pub issue: Issue,
    pub head: String,
    pub base: String,
    /// The last retargeting, even if it brought the pull request back to its original base.
    pub base_change: Option<String>,
    pub off_default: bool,
    /// New commits get a new review by themselves. Not in a draft, nor from a fork, where anyone may push.
    pub follow: bool,
    /// Whose models wrote it, as far as its own words tell.
    pub families: Vec<String>,
    /// The addresses of the issues it closes.
    pub closes: Vec<String>,
    /// The paths it changes, as listed with the offer.
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    pub number: u64,
    pub head: String,
    pub state: PullState,
    pub is_draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullState {
    Open,
    Closed,
    Merged {
        commit: String,
        /// By us or by GitHub's queue, and not by a person's click.
        automatic: bool,
    },
}

/// What a review found, and between which families of models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Told {
    pub pull: u64,
    pub head: String,
    pub passed: bool,
    pub text: String,
    pub reviewer: String,
    /// Empty if a person wrote it.
    pub writers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    Refused(String),
}

/// Local files give no evidence that a repository is public.
pub trait Visibility {
    fn public(&self, _repo: &str) -> Result<bool, Trouble> {
        Ok(false)
    }
}

pub(crate) const RELABEL: &str = "add the ready label again once it has come off";

/// GitHub. Every change has a question that tells whether it was already made,
/// so a crash in the middle never makes it twice.
pub trait Hub: Sync + Visibility {
    /// Where issues and offers come from: each repository, and each team in Linear.
    fn places(&self) -> Vec<String>;
    /// Those of them that may have any now. Most have none, and GitHub answers only so many questions an hour.
    fn busy(&self) -> Vec<String> {
        self.places()
    }
    /// Every open issue with the ready label in one of them.
    fn ready(&self, place: &str) -> Result<Vec<(ItemId, Issue)>, Trouble>;
    /// Only admission can stop a request with an unrecognized `Repo:` line.
    fn ready_for_work(&self, place: &str, _fault: &dyn Fn(Ours)) -> Result<Vec<(ItemId, Issue)>, Trouble> {
        self.ready(place)
    }
    fn issue(&self, id: &ItemId) -> Result<Issue, Trouble>;
    fn removes_ready(&self, id: &ItemId) -> bool {
        !id.tracker().starts_with(LINEAR)
    }
    /// Take the ready label off an open issue only if the same labelling still stands.
    fn end_request(&self, id: &ItemId, label: &str) -> Result<(), Trouble>;

    /// Every open pull request with the review label in one of them. Shipru answers these, and changes and merges nothing
    /// in them.
    fn offers(&self, place: &str) -> Result<Vec<(ItemId, Offer)>, Trouble>;
    /// One of those, if it still is.
    fn offer(&self, id: &ItemId) -> Result<Option<Offer>, Trouble>;
    /// Whether an offer was merged, even if it is no longer listed.
    fn offer_merged(&self, id: &ItemId) -> Result<bool, Trouble>;

    fn pushed(&self, id: &ItemId) -> Result<Option<String>, Trouble>;
    /// `false` if someone else's commits are there. They are never overwritten. GitHub wants to know beforehand whether
    /// workflow files change.
    fn push(&self, id: &ItemId, head: &str, workflows: bool) -> Result<bool, Trouble>;

    fn pull(&self, id: &ItemId) -> Result<Option<Pull>, Trouble>;
    fn open_pull(&self, id: &ItemId, title: &str, text: &str, labels: &[String]) -> Result<u64, Trouble>;

    /// Whether the operator has a program that wants each verdict.
    fn tells(&self) -> bool;
    /// Hands it what a review found. It may be told twice if Shipru stops before recording the answer.
    fn tell(&self, id: &ItemId, told: &Told) -> Result<Delivery, Trouble>;
    fn has_verdict(&self, id: &ItemId, head: &str) -> Result<bool, Trouble>;
    /// Also puts those of the issue's labels on the pull request that the operator wants there.
    fn write_verdict(&self, id: &ItemId, head: &str, text: &str, labels: &[String]) -> Result<(), Trouble>;

    fn merge_requested(&self, id: &ItemId, head: &str) -> Result<bool, Trouble>;
    /// For this pull request at this commit, and never for one that took its place.
    fn request_merge(&self, id: &ItemId, pull: &Pull) -> Result<(), Trouble>;

    /// Takes back our request to merge, if GitHub still has one. Without it, whatever is pushed next could merge.
    fn call_off(&self, id: &ItemId) -> Result<(), Trouble>;

    /// Marks the pull request as waiting for a person, if the settings have a label for that.
    fn hand_over(&self, id: &ItemId) -> Result<(), Trouble>;
    /// What keeps this commit from merging, if anything does. A person who asks for changes is such a thing.
    fn blocked(&self, id: &ItemId, head: &str) -> Result<Option<Blocked>, Trouble>;
    /// What people who may change the repository asked for on the pull request, oldest first, until they take it back.
    fn wishes(&self, id: &ItemId) -> Result<Vec<String>, Trouble>;

    /// Whether people who can't see the code may read the issue. Then no comment on it tells what is in the code.
    fn leaks(&self, id: &ItemId) -> Result<bool, Trouble>;
    /// `mark` is hidden in the comment and finds it again.
    fn has_comment(&self, id: &ItemId, mark: &str) -> Result<bool, Trouble>;
    fn comment(&self, id: &ItemId, mark: &str, text: &str) -> Result<(), Trouble>;
}

/// What an agent session gave back, with what it used even if it failed.
pub struct Session<T> {
    pub work: Option<Work>,
    pub wrote: bool,
    pub result: Result<T, Failure>,
}

pub struct Change {
    pub head: String,
    /// 0 if the writer says that the code already does what the issue asks. Then `head` is that code.
    pub files: u32,
    pub added: u32,
    pub removed: u32,
    pub answers: String,
}

/// The agents, the sandbox and the local copies of the code.
pub trait Workshop: Sync {
    /// Whether an agent may begin something now.
    fn ready(&self, agent: &str) -> bool;
    /// Frees the disk of what earlier runs left. Only for before the work begins.
    fn clean(&self) {}
    /// `budget` is what the session may cost, in millionths of a US dollar.
    fn write(
        &self,
        id: &ItemId,
        issue: &Issue,
        writer: &str,
        findings: Option<&str>,
        budget: Option<u64>,
    ) -> Session<Change>;
    fn check(&self, id: &ItemId, head: &str, body: &str) -> Result<(), Failure>;
    fn review(&self, id: &ItemId, issue: &Issue, head: &str, reviewer: &str, budget: Option<u64>) -> Session<Verdict>;
    /// The same change with the newest code merged into it.
    fn catch_up(&self, id: &ItemId, head: &str) -> Result<String, Failure>;
    /// Reverted and repaired in the first week. Both times are milliseconds since 1970.
    fn follow_up(&self, id: &ItemId, commit: &str, at: u64, now: u64) -> Result<(bool, bool), Trouble>;
    /// How many lines a landed change added, and how many were still there at `then`, in seconds since 1970.
    fn kept(&self, id: &ItemId, commit: &str, then: u64) -> Result<(u32, u32), Trouble>;
    /// What only a person may merge: files in the change, and what a program finds in it or in its issue.
    fn held(&self, id: &ItemId, issue: &Issue, head: &str) -> Result<Vec<String>, Failure>;
    /// Every agent that wrote into the branch of this item. A new draft builds on the last one.
    fn writers(&self, id: &ItemId) -> Result<Vec<String>, Trouble>;
    /// Lets the next draft begin from the default branch, with nothing of the last one. `false` if that would drop what a
    /// person wrote.
    fn start_again(&self, id: &ItemId) -> Result<bool, Trouble>;
    /// What a change lacks to be worth a review, if anything, and what to do about it.
    fn unready(&self, id: &ItemId, issue: &Issue, head: &str) -> Result<Option<String>, Failure>;
    /// Whether it changes workflow files. GitHub runs those with the repository's secrets as soon as they are pushed, so
    /// nothing may leave this machine before a review has passed it.
    fn changes_workflows(&self, id: &ItemId, head: &str) -> Result<bool, Failure>;
}

#[derive(Debug, Clone)]
pub struct Agent {
    pub name: String,
    pub family: String,
    pub public_only: bool,
    /// It stops once it says that it used this much in 24 hours: millionths of a dollar, and tokens.
    pub daily_cost: Option<u64>,
    pub daily_tokens: Option<u64>,
    /// Labels of issues that it may not write.
    pub not_for: Vec<String>,
}

impl Agent {
    pub(crate) fn may_see(&self, id: &ItemId, origin: &impl Visibility) -> bool {
        if !self.public_only {
            return true;
        }
        let public = |repo| origin.public(repo).unwrap_or(false);
        if !id.tracker().starts_with(LINEAR) && public(id.repo()) && (id.tracker() == id.repo() || public(id.tracker()))
        {
            return true;
        }
        info!(item = %id, agent = self.name, "skipped because the code and issue are not both known to be public");
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewBy {
    OtherFamily,
    Any,
    Off,
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// The repositories to change. An item of any other waits until its repository is back.
    pub repos: Vec<String>,
    /// The most urgent first.
    pub priority_labels: Vec<String>,
    /// Of every agent, also of one that has no role any more, because changes that it wrote may still be open.
    pub families: BTreeMap<String, String>,
    /// Tried in order.
    pub writers: Vec<Agent>,
    /// Puts them in another order for each issue.
    pub choice: Option<Choice>,
    pub reviewers: Vec<Agent>,
    pub review_by: ReviewBy,
    pub second_review_one_in: Option<std::num::NonZeroU64>,
    pub unreviewed_labels: Vec<String>,
    pub label_command: Option<Vec<String>>,
    pub unreviewed_writers: Option<Vec<String>>,
    /// Failed drafts before the item stops.
    pub attempts: u32,
    /// Reviews in a row that may turn one version down.
    pub review_rounds: usize,
    pub life_refusals: u32,
    pub life_sessions: u32,
    /// Tells a person if fewer were finished in 24 hours while others waited all that time.
    pub finished_a_day: Option<u32>,
    /// While this file is there, no new issue is begun.
    pub pause_file: PathBuf,
    /// The repositories where Shipru asks GitHub to merge. In any other a person does.
    pub land: Vec<String>,
    /// Items worked on at the same time.
    pub parallel: usize,
    /// What may be changed while it runs.
    pub switches: Option<Switches>,
    /// Places beside those that only review what others offer: whoever waits for that shouldn't wait for a draft to end.
    pub reviews: usize,
}

/// Why GitHub will not merge a change yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// GitHub has yet to show this commit or finish its checks.
    Pending,
    Draft(Draft, String),
    /// It lacks the newest code, and the repository's rules ask for that.
    Behind,
    /// Someone else told GitHub not to merge it.
    TakenOver,
}

/// What to do with an item after a step.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Again,
    Later,
    Finished,
}

struct FailedAgent {
    name: String,
    answered: bool,
}

enum Interrupted {
    Failed(Failure, Option<FailedAgent>),
    SampleFailed(Failure, Option<FailedAgent>, Box<Event>),
    Ledger(ledger::Error),
}

impl From<ledger::Error> for Interrupted {
    fn from(error: ledger::Error) -> Self {
        Self::Ledger(error)
    }
}

impl From<Trouble> for Interrupted {
    fn from(trouble: Trouble) -> Self {
        Self::Failed(trouble.into(), None)
    }
}

/// A stop closes admission at once. Running sessions share one deadline, even while the engine is asking GitHub.
#[derive(Default)]
pub struct Shutdown {
    pub requested: Arc<AtomicBool>,
    drain: Duration,
    since: OnceLock<Instant>,
    failed: AtomicBool,
    ended: Mutex<(usize, usize)>,
}

impl Shutdown {
    pub fn new(drain: Duration) -> Self {
        Self {
            drain,
            ..Self::default()
        }
    }

    pub fn request(&self) {
        self.requested.store(true, Ordering::Relaxed);
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::Relaxed);
        self.request();
    }

    fn since(&self) -> Option<&Instant> {
        self.requested
            .load(Ordering::Relaxed)
            .then(|| self.since.get_or_init(Instant::now))
    }

    pub fn stopping(&self) -> bool {
        self.since().is_some()
    }

    /// Time a running session may still use. A broken ledger never gets a grace period.
    pub fn remaining(&self) -> Duration {
        if self.failed.load(Ordering::Relaxed) {
            return Duration::ZERO;
        }
        self.since()
            .map_or(Duration::MAX, |at| self.drain.saturating_sub(at.elapsed()))
    }

    pub fn log_summary(&self) {
        let (finished, cut_off) = *lock(&self.ended);
        info!(finished, cut_off, "stopped");
    }

    pub(crate) fn ended(&self, interrupted: bool) {
        if self.stopping() {
            let mut ended = lock(&self.ended);
            if interrupted {
                ended.1 += 1;
            } else {
                ended.0 += 1;
            }
        }
    }
}

enum BeforePush {
    Workflow,
    Held,
}

struct Hold {
    head: String,
    issue: Issue,
    answer: Result<Vec<String>, Failure>,
}

impl Hold {
    fn matches(&self, head: &str, issue: &Issue) -> bool {
        self.head == head
            && self.issue.title == issue.title
            && self.issue.body == issue.body
            && self.issue.labels == issue.labels
    }
}

type Counted = HashMap<(ItemId, [u8; 32]), Arc<OnceLock<Option<Vec<String>>>>>;

pub struct Engine<H, W> {
    ledger: Mutex<Ledger>,
    hub: H,
    workshop: W,
    settings: Settings,
    alerts: Alerts,
    /// Agents that failed us, and items that something of ours kept from going on.
    resting: Mutex<Resting>,
    /// The sessions now running with a budget: how many each agent has, and what they may still cost together.
    held: Mutex<HashMap<String, (usize, u64)>>,
    /// Keep the hold through pending checks and review until the first landing check.
    holds: Mutex<HashMap<ItemId, Hold>>,
    /// The labels of all that waits, by place, each from the last look that worked: a new priority counts at once.
    labels: Mutex<Labels>,
    counted: Mutex<Counted>,
    /// What the switches said last, so that only a change is told.
    switched: Mutex<String>,
}

#[derive(Default)]
struct Labels {
    /// Keep the last priorities even when one place can't be reached.
    by_place: HashMap<String, HashMap<ItemId, Vec<String>>>,
    complete: bool,
    /// Still open and labelled when asked about one by one since the last list.
    confirmed: HashMap<ItemId, Vec<String>>,
}

enum Skip {
    Ledger(ledger::Error),
    Unavailable,
    Visibility,
}

/// A session's part of what its agent may spend. No other session can have it until this one's cost is in the ledger.
struct Allowance<'a> {
    held: &'a Mutex<HashMap<String, (usize, u64)>>,
    agent: &'a str,
    /// `None` if the agent has no limit.
    budget: Option<u64>,
}

impl Drop for Allowance<'_> {
    fn drop(&mut self) {
        if let (Some(budget), Some((sessions, sum))) = (self.budget, lock(self.held).get_mut(self.agent)) {
            *sessions -= 1;
            *sum -= budget;
        }
    }
}

impl<H: Hub, W: Workshop> Engine<H, W> {
    pub fn new(ledger: Ledger, hub: H, workshop: W, settings: Settings, alerts: Alerts) -> Self {
        Self {
            ledger: Mutex::new(ledger),
            hub,
            workshop,
            settings,
            alerts,
            resting: Mutex::default(),
            held: Mutex::default(),
            holds: Mutex::default(),
            labels: Mutex::default(),
            counted: Mutex::default(),
            switched: Mutex::default(),
        }
    }

    /// Works until `stop` is set. A ledger that can't be trusted ends it at once.
    pub fn run(&self, stop: &Shutdown) -> Result<(), ledger::Error> {
        let newer = self.ledger().newer().clone();
        if !newer.is_empty() {
            let newer: Vec<_> = newer.iter().map(ToString::to_string).collect();
            error!(items = ?newer, "a newer release wrote about them what this one can't read, so they are left alone");
        }
        // First, because whoever starts Shipru waits for this look, and the cleaning can take half a minute.
        if !stop.stopping() {
            self.admit()?;
        }
        let mut looked = Some(Instant::now());
        if !stop.stopping() {
            self.workshop.clean();
        }
        let queue = Queue::default();
        std::thread::scope(|scope| {
            let most = self
                .settings
                .switches
                .as_ref()
                .map_or(0, |switches| switches.allowed.parallel);
            let workers: Vec<_> = (0..self.settings.reviews + self.settings.parallel.max(most).max(1))
                .map(|place| {
                    let queue = &queue;
                    log::spawn(scope, move || {
                        self.work(queue, place < self.settings.reviews, stop)
                            .inspect_err(|_| stop.fail())
                    })
                })
                .collect();
            let mut result = Ok(());
            let mut looked_back: Option<Instant> = None;
            while !stop.stopping() {
                if looked.is_none_or(|at| at.elapsed() >= REST) {
                    looked = Some(Instant::now());
                    result = self.admit();
                }
                if result.is_ok() && looked_back.is_none_or(|at| at.elapsed() >= HOUR) {
                    looked_back = Some(Instant::now());
                    result = self
                        .look_back(SystemTime::now())
                        .and_then(|()| self.keeps_up(SystemTime::now()));
                }
                // A worker only ends early if the ledger failed or it panicked. Then nothing may go on.
                if result.is_err()
                    || (workers.iter().any(std::thread::ScopedJoinHandle::is_finished) && !stop.stopping())
                {
                    stop.fail();
                }
                queue.wait(stop, Duration::from_secs(1));
            }
            queue.wake();
            for worker in workers {
                match worker.join() {
                    Ok(done) => result = result.and(done),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            stop.log_summary();
            result
        })
    }

    fn work(&self, queue: &Queue, only_offers: bool, stop: &Shutdown) -> Result<(), ledger::Error> {
        while !stop.stopping() {
            let unfinished = self.ledger().unfinished()?;
            let waiting = self.in_order(unfinished, only_offers);
            let places = (!only_offers).then(|| self.roster().0.parallel.max(1));
            let Some((id, missing)) = queue.take(waiting, places, Instant::now()) else {
                queue.wait(stop, Duration::from_secs(1));
                continue;
            };
            if stop.stopping() {
                break;
            }
            let next = self.step_for(&id, missing);
            queue.give_back(&id, matches!(next, Ok(Next::Later)), Instant::now());
            next?;
        }
        Ok(())
    }

    /// First check what disappeared, even with a worker kept for reviews. Then what is closest to its end,
    /// then the most urgent, then what was begun, then the oldest.
    fn in_order(&self, items: Vec<Waiting>, only_offers: bool) -> Vec<(ItemId, bool)> {
        let paused = self.settings.pause_file.exists();
        let urgent = &self.settings.priority_labels;
        let newest = lock(&self.labels);
        let mut ordered = Vec::new();
        for item in items {
            let known = self.settings.repos.iter().any(|repo| repo == item.id.repo());
            let rests = lock(&self.resting).has(&item.id.to_string(), Instant::now());
            let seen = newest
                .by_place
                .values()
                .find_map(|place| place.get(&item.id))
                .or_else(|| newest.confirmed.get(&item.id));
            let missing =
                newest.complete && seen.is_none() && item.stage == Stage::Ready && !item.begun && !item.offered;
            if !known || rests || (paused && !item.begun && !missing) {
                continue;
            }
            if only_offers && !item.offered && !missing {
                continue;
            }
            let labels = seen.unwrap_or(&item.labels);
            let place = urgent.iter().position(|label| labels.contains(label));
            let left = match item.stage {
                Stage::Landing => 0,
                Stage::Reviewing => 1,
                Stage::Checking => 2,
                _ => 3,
            };
            let key = (!missing, left, place.unwrap_or(urgent.len()), !item.begun);
            ordered.push((key, (item.id, missing)));
        }
        ordered.sort_by_key(|(key, _)| *key);
        ordered.into_iter().map(|(_, item)| item).collect()
    }

    /// Takes in every issue that was labelled since the last look, and shows that it could look everywhere. A place that
    /// can't be reached keeps no other waiting.
    pub fn admit(&self) -> Result<(), ledger::Error> {
        let mut unseen = BTreeMap::new();
        lock(&self.labels).complete = false;
        let busy = self.hub.busy();
        lock(&self.labels).by_place.retain(|place, _| busy.contains(place));
        for place in busy {
            let listed = self.hub.ready_for_work(&place, &|what| self.alerts.fault(what, &place));
            match listed.and_then(|ready| Ok((ready, self.hub.offers(&place)?))) {
                Ok((ready, offers)) => {
                    let issues = ready.iter().map(|(id, issue)| (id, issue));
                    let seen = issues.chain(offers.iter().map(|(id, offer)| (id, &offer.issue)));
                    let labels = seen.map(|(id, issue)| (id.clone(), issue.labels.clone())).collect();
                    lock(&self.labels).by_place.insert(place, labels);
                    self.take_in(ready, offers)?;
                }
                Err(trouble) => {
                    warn!(place, fault = ?trouble.what, detail = trouble.detail, "can't list issues");
                    let who = if place.starts_with(LINEAR) { "Linear" } else { "GitHub" };
                    unseen.insert(who, trouble.what);
                }
            }
        }
        for (who, what) in &unseen {
            self.alerts.fault(*what, who);
        }
        // A Shipru that can't see its issues is as good as dead.
        if unseen.is_empty() {
            self.ledger().alive()?;
            let mut labels = lock(&self.labels);
            labels.confirmed.clear();
            labels.complete = true;
        }
        Ok(())
    }

    fn take_in(&self, mut ready: Vec<(ItemId, Issue)>, mut offers: Vec<(ItemId, Offer)>) -> Result<(), ledger::Error> {
        let newer = self.ledger().newer().clone();
        ready.retain(|(id, _)| !newer.contains(id));
        offers.retain(|(id, _)| !newer.contains(id));
        for (id, issue) in ready {
            if issue.blocked {
                continue;
            }
            let Some(label) = issue.label else { continue };
            let (label, labels) = (label, issue.labels);
            let event = match self.item(&id)? {
                None => Event::Admitted { label, labels },
                Some(item) if wants_round(&item, &label) => {
                    if self.same_words(&item, &issue.title, &issue.body) && !self.used_up(&item) {
                        match self.decline_label(&id, &item, label, &issue.title, &issue.body) {
                            Ok(()) => {}
                            Err(Interrupted::Ledger(error)) => return Err(error),
                            Err(Interrupted::Failed(failure, _) | Interrupted::SampleFailed(failure, _, _)) => {
                                if let Fault::Ours(what) = failure.fault {
                                    self.alerts.fault(what, id.repo());
                                }
                            }
                        }
                        continue;
                    }
                    Event::Relabelled { label, labels }
                }
                Some(item) => {
                    // Only after the stop is on record. If it fails, the issue is still listed next time.
                    if item.offered.is_none()
                        && item.stage == Stage::Stopped
                        && item.label == label
                        && let Err(trouble) = self.hub.end_request(&id, &label)
                    {
                        warn!(item = %id, fault = ?trouble.what, "can't take off the ready label");
                        self.alerts.fault(trouble.what, id.repo());
                    }
                    continue;
                }
            };
            self.record(&id, &event)?;
        }
        for (id, offer) in offers {
            if let Some(origin) = &offer.origin
                && self.finished_origin(origin)?.is_none()
            {
                continue;
            }
            let label = offer.issue.label.as_deref();
            let new = match self.item(&id)? {
                None => label.is_some(),
                Some(item) => {
                    let pushed = !offer.off_default
                        && offer.follow
                        && !self.is_turned_down(&item)
                        && item.head.as_ref() != Some(&offer.head);
                    item.offered.is_some()
                        && !item.used_up
                        && !item.stage.unfinished()
                        && label.is_some_and(|label| base_changed(&offer, &item) || pushed || label != item.label)
                }
            };
            if new {
                self.record(&id, &offered(offer))?;
            }
        }
        Ok(())
    }

    /// Check the first week for reverts and repairs, and count surviving lines after two.
    pub fn look_back(&self, now: SystemTime) -> Result<(), ledger::Error> {
        let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let now = u64::try_from(now).unwrap_or(u64::MAX);
        for (kind, age) in [("followed", WEEK), ("aged", 2 * WEEK)] {
            let Some(until) = now.checked_sub(age) else { continue };
            let landed = self.ledger().unaged(until, kind)?;
            for (id, commit, at) in landed {
                if !self.settings.repos.iter().any(|repo| repo == id.repo()) {
                    continue;
                }
                let look = if kind == "followed" {
                    self.workshop
                        .follow_up(&id, &commit, at, now)
                        .map(|(reverted, repaired)| Event::Followed { reverted, repaired })
                } else {
                    self.workshop
                        .kept(&id, &commit, (at + age) / 1000)
                        .map(|(kept, added)| Event::Aged { kept, added })
                };
                match look {
                    Ok(event) => {
                        // Another look or a new label may have arrived while Git was working.
                        let mut ledger = self.ledger();
                        if ledger
                            .pending(until, kind, Some(&id))?
                            .contains(&(id.clone(), commit, at))
                        {
                            log(&id, &event, &ledger.record(&id, &event)?);
                        }
                    }
                    Err(trouble) => {
                        warn!(item = %id, kind, fault = ?trouble.what, "can't look at it again");
                        self.alerts.look_failed(id.repo());
                    }
                }
            }
        }
        Ok(())
    }

    /// Tells a person if GitHub leaves a change unmerged, or if too little was finished in the last day although there
    /// was work all along. An empty queue is fine, and so is a change that waits for a person to merge it.
    pub fn keeps_up(&self, now: SystemTime) -> Result<(), ledger::Error> {
        let before = |time| {
            let then = now.duration_since(UNIX_EPOCH).unwrap_or_default().saturating_sub(time);
            u64::try_from(then.as_millis()).unwrap_or(u64::MAX)
        };
        let mut waiting = self.ledger().unfinished()?;
        let mut unmerged = vec![];
        for item in &waiting {
            if item.stage == Stage::Landing
                && self.lands(&item.id)
                && item.last <= before(UNMERGED)
                && self.item(&item.id)?.is_some_and(|item| item.asked)
            {
                unmerged.push(item.id.to_string());
            }
        }
        self.alerts.unmerged(&unmerged);
        let Some(wanted) = self.settings.finished_a_day else {
            return Ok(());
        };
        let day_ago = before(DAY);
        let finished = self.ledger().finished(day_ago)?;
        waiting.retain(|item| item.since <= day_ago && (item.stage != Stage::Landing || self.lands(&item.id)));
        if finished < wanted && !waiting.is_empty() && !self.settings.pause_file.exists() {
            let waiting: Vec<_> = waiting.iter().map(|item| item.id.to_string()).collect();
            self.alerts.slow(finished, wanted, &waiting);
        }
        Ok(())
    }

    /// Does the next thing for one item, and records it.
    pub fn step(&self, id: &ItemId) -> Result<Next, ledger::Error> {
        self.step_for(id, false)
    }

    fn step_for(&self, id: &ItemId, missing: bool) -> Result<Next, ledger::Error> {
        let Some(item) = self.item(id)? else {
            return Ok(Next::Finished);
        };
        if !item.stage.unfinished() {
            return Ok(Next::Finished);
        }
        let result = match self.advance(id, &item, missing) {
            Err(Interrupted::Failed(
                Failure {
                    fault: Fault::Issue(why),
                    ..
                },
                _,
            )) => self.stop(id, &item, StopReason::Issue(why)),
            result => result,
        };
        let (failure, agent, approval) = match result {
            Ok(next) => {
                if next == Next::Finished {
                    lock(&self.holds).remove(id);
                }
                lock(&self.resting).0.remove(&id.to_string());
                return Ok(next);
            }
            Err(Interrupted::Ledger(error)) => return Err(error),
            Err(Interrupted::Failed(failure, agent)) => (failure, agent, None),
            Err(Interrupted::SampleFailed(failure, agent, approval)) => (failure, agent, Some(approval)),
        };
        // No other agent has more room.
        let agent = agent.filter(|_| failure.fault != Fault::Ours(Ours::Disk));
        let rests = match failure.fault {
            Fault::Ours(what) => !matches!(what, Ours::NoVerdict | Ours::ContentRefused | Ours::Interrupted),
            _ => false,
        };
        if rests {
            let who = match (&agent, failure.fault) {
                // What stops it may be this project's set-up, and then it can still work for others.
                (Some(FailedAgent { name, answered: true }), Fault::Ours(Ours::AgentStopped))
                | (Some(FailedAgent { name, .. }), Fault::Ours(Ours::OutOfTime)) => only_for(id.repo(), name),
                (Some(agent), _) => agent.name.clone(),
                (None, _) => id.to_string(),
            };
            lock(&self.resting).again(who, Instant::now(), HOUR);
        } else {
            lock(&self.resting).0.remove(&id.to_string());
        }
        let agent = agent.map(|agent| agent.name);
        if let Fault::Ours(what) = failure.fault {
            self.alerts.fault(what, agent.as_deref().unwrap_or(id.repo()));
        }
        // If only the item rests, there is no other agent to try now.
        let next = if rests && agent.is_none() {
            Next::Later
        } else {
            Next::Again
        };
        let failed = Event::Failed {
            fault: failure.fault,
            detail: failure.detail,
            agent,
        };
        if let Some(approval) = approval {
            self.skip_sample(id, &approval, Some(&failed))?;
        } else {
            self.record(id, &failed)?;
        }
        Ok(next)
    }

    /// Whether all that is left is for someone to merge it.
    pub fn waits_to_land(&self, id: &ItemId) -> Result<bool, ledger::Error> {
        Ok(self.item(id)?.is_some_and(|item| item.stage == Stage::Landing))
    }

    fn finished_origin(&self, origin: &ItemId) -> Result<Option<Item>, ledger::Error> {
        let ledger = self.ledger();
        if ledger.newer().contains(origin) {
            return Ok(None);
        }
        Ok(ledger.item(origin)?.filter(|item| {
            item.offered.is_none() && matches!(item.stage, Stage::Stopped | Stage::Withdrawn | Stage::AlreadyDone)
        }))
    }

    /// Reviews an offered pull request, and says what came out of it.
    fn answer(&self, id: &ItemId, item: &Item) -> Result<Next, Interrupted> {
        let Some(offer) = self.hub.offer(id)? else {
            let why = Cancelled::Unlabelled;
            self.record(id, &Event::Withdrawn { why })?;
            return Ok(Next::Finished);
        };
        if let Some(origin) = &offer.origin {
            let Some(finished) = self.finished_origin(origin)? else {
                return Ok(Next::Later);
            };
            // The issue may be wanted again before admission records that it is.
            let issue = self.hub.issue(origin).map_err(|error| Trouble {
                what: error.what,
                detail: "Could not read the origin issue in Engine::answer".into(),
            })?;
            if issue.open && !issue.blocked && issue.label.is_some_and(|label| wants_round(&finished, &label)) {
                return Ok(Next::Later);
            }
        }
        let head = item.head.as_deref().unwrap_or_default();
        // A review of another commit, author or base does not answer the current request.
        let changed = if offer.off_default {
            offer.issue.label.as_deref() != Some(item.label.as_str())
        } else {
            offer.head != head || Some(&offer.families) != item.offered.as_ref()
        };
        if changed || base_changed(&offer, item) {
            self.record(id, &offered(offer))?;
            return Ok(Next::Again);
        }
        if item.off_default {
            let mark = format!("off-default-{}", item.label);
            let text = "Shipru only reviews pull requests targeting the default branch. Change the base to the default \
                        branch to get a review; there is no need to add the label again.";
            self.comment_once(id, &mark, text)?;
            self.record(id, &Event::BaseDeclined)?;
            return Ok(Next::Finished);
        }
        if let Some(why) = offer.issue.problem {
            return self.stop(id, item, StopReason::Issue(why));
        }
        if item.stage == Stage::Reviewing {
            if self.rivals_turned_down(id, VERSIONS)? {
                return self.stop_with_advice(id, item, StopReason::TurnedDown, Some(RETHINK));
            }
            // Asked again about the same commit, another reviewer judges whether the findings are right.
            if !self.can_review(item, head) {
                return self.stop(id, item, StopReason::TurnedDown);
            }
            return self.review(id, item, &offer.issue, head, None);
        }
        let mark = match (&item.base, &item.base_change) {
            (Some(base), Some(change)) => format!("review-{}-{head}-{base}-{change}", item.label),
            _ => format!("review-{}-{head}", item.label),
        };
        let (word, text) = match &item.findings {
            Some(findings) if self.is_turned_down(item) => {
                ("FAIL", format!("{findings}\n\n{}", self.instead(id, item)?))
            }
            Some(findings) => ("FAIL", findings.clone()),
            None => ("PASS", self.reviewed(item, &[])),
        };
        let comment = format!("**{word} at head {head}**\n\n{text}");
        match self.tell(id, item, id.number(), head, offer.families, text)? {
            Some(Delivery::Delivered) => {}
            Some(Delivery::Refused(reason)) => {
                let reason = refused(&reason);
                let text = format!("{comment}\n\nThe verdict could not be passed on. {reason}");
                self.comment_once(id, &mark, &text)?;
            }
            None => self.comment_once(id, &mark, &comment)?,
        }
        let answered = Event::Answered {
            head: head.to_owned(),
            label: offer.issue.label,
        };
        self.record(id, &answered)?;
        Ok(Next::Finished)
    }

    fn lineage(&self, id: &ItemId, body: &str) -> Result<Item, ledger::Error> {
        let files: Vec<_> = spec::files(body).into_iter().map(String::from).collect();
        let explicit = spec::parent(body);
        let mut parent = match explicit {
            Some(text) => text.parse::<ItemId>().ok().filter(|other| other.issue() != id.issue()),
            None => self.ledger().predecessor(id, &files)?,
        };
        // A shared tracker records the target after the issue number.
        if let (Some(text), Some(parsed)) = (explicit, &parent)
            && parsed.repo() != id.repo()
            && self.item(parsed)?.is_none()
        {
            parent = format!("{text}:{}", id.repo()).parse().ok();
        }
        let mut lineage = spec::Lineage::default();
        if let Some(parent) = parent
            && let Some(item) = self.item(&parent)?.filter(|item| item.offered.is_none())
        {
            lineage = spec::Lineage {
                parent: Some(parent.to_string()),
                inherited_refusals: item.refusals_ever,
                inherited_sessions: item.sessions_ever,
                lineage_depth: item.lineage.map_or(1, |old| old.lineage_depth + 1),
                parent_used_up: item.used_up,
            };
        }
        let invalid_parent = explicit.is_some() && lineage.parent.is_none();
        let event = Event::Lineage {
            lineage,
            files,
            invalid_parent,
        };
        self.record(id, &event)
    }

    fn used_up(&self, item: &Item) -> bool {
        if let Some(lineage) = &item.lineage
            && lineage.parent_used_up
        {
            return item.used_up
                || lineage.needs_person()
                || item.refusals_ever - lineage.inherited_refusals >= 2
                || item.sessions_ever - lineage.inherited_sessions >= self.settings.life_sessions;
        }
        item.used_up
            || item.refusals_ever >= self.settings.life_refusals
            || item.sessions_ever >= self.settings.life_sessions
    }

    fn same_words(&self, item: &Item, title: &str, body: &str) -> bool {
        // Older ledgers have no digest. Remember the first request we see before allowing another.
        self.is_turned_down(item) && item.rejected_words.is_none_or(|known| known == digest(title, body))
    }

    fn retry(&self, id: &ItemId, item: &Item) -> &'static str {
        if item.offered.is_none() && self.hub.removes_ready(id) {
            RELABEL
        } else {
            "remove the label and add it again"
        }
    }

    fn decline_label(
        &self,
        id: &ItemId,
        item: &Item,
        label: String,
        title: &str,
        body: &str,
    ) -> Result<(), Interrupted> {
        let mark = format!("unchanged-{label}");
        let retry = self.retry(id, item);
        let text = format!(
            "Reviews turned this design down. A new label alone starts no work. Change the issue title or text \
             first, then {retry}."
        );
        self.comment_once(id, &mark, &text)?;
        let words = Event::RejectedWords {
            digest: digest(title, body),
            label,
        };
        if item.stage.unfinished() {
            let why = StopReason::TurnedDown;
            self.record_both(id, &words, &Event::Stopped { why })?;
            self.alerts.stopped(&id.to_string(), why);
        } else {
            self.record(id, &words)?;
        }
        Ok(())
    }

    /// Keep the answer, including a failure, but always apply it to the latest labels.
    fn count_labels(&self, id: &ItemId, issue: &mut Issue) -> bool {
        let Some(command) = &self.settings.label_command else {
            return true;
        };
        let words = digest(&issue.title, &issue.body);
        let answer = lock(&self.counted).entry((id.clone(), words)).or_default().clone();
        let counted = answer.get_or_init(|| {
            let labels = crate::workshop::count_labels(command, issue);
            if labels.is_none() {
                warn!(item = %id, kind = LABEL_FAILED, "label_command failed");
            }
            labels
        });
        let Some(labels) = counted else {
            self.alerts.label_failed(&id.to_string(), &words);
            issue
                .labels
                .retain(|label| !self.settings.unreviewed_labels.contains(label));
            return false;
        };
        let names: HashSet<_> = labels
            .iter()
            .filter_map(|label| label.split_once(':').map(|(name, _)| name))
            .collect();
        issue
            .labels
            .retain(|old| old.split_once(':').is_none_or(|(name, _)| !names.contains(name)));
        issue.labels.extend_from_slice(labels);
        true
    }

    fn advance(&self, id: &ItemId, item: &Item, missing: bool) -> Result<Next, Interrupted> {
        if missing && (item.stage != Stage::Ready || item.offered.is_some()) {
            return Ok(Next::Again);
        }
        if item.offered.is_some() {
            if self.used_up(item) {
                return self.stop(id, item, StopReason::UsedUp);
            }
            return self.answer(id, item);
        }
        let mut issue = self.hub.issue(id)?;
        if missing && issue.open && issue.label.is_some() {
            // Labelled just after the list. Let it take its usual turn.
            lock(&self.labels).confirmed.insert(id.clone(), issue.labels);
            return Ok(Next::Again);
        }
        let pull = self.hub.pull(id)?;
        // Recover an opening before another action can clear its intent, even if it already merged.
        let recovered;
        let item = if item.pending == Some(Action::OpenPullRequest)
            && let Some(found) = &pull
        {
            recovered = self.settle(id, Action::OpenPullRequest, true, Some(found.number))?;
            &recovered
        } else {
            item
        };
        issue.pull = pull.as_ref().map(|pull| pull.number);
        let offered = pull.is_some();
        if let Some(Pull {
            head,
            state: PullState::Merged { commit, automatic },
            ..
        }) = pull
        {
            // The queue also takes what a person put there, so our own request has to be on record.
            let asked = item.asked || item.pending == Some(Action::Merge);
            let ours = automatic && asked && item.stage == Stage::Landing && item.head.as_ref() == Some(&head);
            let by = if ours { MergedBy::Shipru } else { MergedBy::Person };
            self.record(id, &Event::Merged { head, commit, by })?;
            return Ok(Next::Finished);
        }
        // A crash hid whether GitHub got our request to merge. That decides later who merged it.
        let settled;
        let item = if item.pending == Some(Action::Merge) {
            let done = self.hub.merge_requested(id, item.head.as_deref().unwrap_or_default())?;
            settled = self.settle(id, Action::Merge, done, None)?;
            &settled
        } else {
            item
        };
        if self.used_up(item) {
            return self.stop(id, item, StopReason::UsedUp);
        }
        if !issue.open || issue.label.as_ref() != Some(&item.label) {
            let why = if issue.open {
                Cancelled::Unlabelled
            } else {
                Cancelled::Closed
            };
            if !self.let_go(id, item)? {
                return Ok(Next::Again);
            }
            // Its author was faster than the stop that gives this version up.
            if self.is_turned_down(item) {
                self.workshop.start_again(id)?;
            }
            let withdrawn = Event::Withdrawn { why };
            let Some(label) = issue.label.filter(|_| issue.open) else {
                self.record(id, &withdrawn)?;
                return Ok(Next::Finished);
            };
            if self.same_words(item, &issue.title, &issue.body) {
                self.decline_label(id, item, label, &issue.title, &issue.body)?;
                return Ok(Next::Finished);
            }
            // Keep the item in our work. A person may merge at any moment, closing the issue so no listing brings it back.
            let labels = issue.labels;
            self.record_both(id, &withdrawn, &Event::Relabelled { label, labels })?;
            return Ok(Next::Again);
        }

        if pull
            .as_ref()
            .is_some_and(|pull| pull.state == PullState::Open && pull.is_draft)
        {
            return Ok(Next::Later);
        }

        // Once the change is reviewed, new words in the issue only matter for who merges it.
        if let Some(why) = issue.problem.filter(|_| item.stage != Stage::Landing) {
            let fault = Fault::Issue(why);
            return Err(Interrupted::Failed(
                Failure {
                    fault,
                    detail: String::new(),
                },
                None,
            ));
        }

        let resolved;
        let item = if item.stage == Stage::Ready
            && !issue.blocked
            && item.lineage.is_none()
            && !id.tracker().starts_with(LINEAR)
        {
            resolved = self.lineage(id, &issue.body)?;
            if self.used_up(&resolved) {
                return self.stop(id, &resolved, StopReason::UsedUp);
            }
            &resolved
        } else {
            item
        };

        // GitHub keeps them, so no restart, new label or later draft loses one.
        if offered && matches!(item.stage, Stage::Ready | Stage::Drafting | Stage::Reviewing) {
            issue.wishes = self.hub.wishes(id)?;
        }

        let labels_known = self.count_labels(id, &mut issue);
        issue.given_up.clone_from(&item.given_up);
        issue.issue_changed = item.issue_changed;
        issue.answers.clone_from(&item.answers);
        let head = item.head.as_deref().unwrap_or_default();
        match item.stage {
            Stage::Ready if issue.blocked => Ok(Next::Later),
            Stage::Ready | Stage::Drafting => self.draft(id, item, &issue, labels_known),
            Stage::Checking => {
                if let Err(failure) = self.workshop.check(id, head, &issue.body) {
                    let code = matches!(failure.fault, Fault::Draft(_) | Fault::Ours(Ours::BrokenBase));
                    // The newest code may have mended what failed. Then the draft is no worse than before.
                    if code
                        && item.caught_up < CATCH_UPS
                        && let Ok(newer) = self.workshop.catch_up(id, head)
                        && newer != head
                    {
                        self.record(id, &Event::CaughtUp { head: newer })?;
                        return Ok(Next::Again);
                    }
                    return Err(Interrupted::Failed(failure, None));
                }
                self.record(id, &Event::CheckPassed { head: head.to_owned() })?;
                Ok(Next::Again)
            }
            Stage::Reviewing if item.no_change => self.review(id, item, &issue, head, None),
            Stage::Reviewing => {
                if pull.is_some_and(|pull| pull.state == PullState::Closed) {
                    return self.stop(id, item, StopReason::TakenOver);
                }
                let workflows = self.changes_workflows(id, head)?;
                let hold = (self.skips_review(&issue) == Some(Unreviewed::Label)).then(|| self.hold(id, &issue, head));
                let before = match &hold {
                    _ if workflows => Some(BeforePush::Workflow),
                    None => None,
                    Some(Ok(reasons)) if reasons.is_empty() => None,
                    // An unsuccessful lookup cannot excuse a review either.
                    Some(_) => Some(BeforePush::Held),
                };
                let mut pending = false;
                if before.is_none() {
                    issue.pull = self.publish(id, &issue, head, false)?;
                    if issue.pull.is_none() {
                        return self.stop(id, item, StopReason::TakenOver);
                    }
                    match self.blocked(id, head)? {
                        Some(Blocked::Draft(what, detail)) => {
                            let fault = Fault::Draft(what);
                            return Err(Interrupted::Failed(Failure { fault, detail }, None));
                        }
                        Some(Blocked::Behind) => return self.catch_up(id, item, head),
                        Some(Blocked::Pending) => pending = true,
                        Some(Blocked::TakenOver) | None => {}
                    }
                }
                let next = if pending {
                    Next::Later
                } else {
                    self.review(id, item, &issue, head, before)?
                };
                if next != Next::Finished
                    && let Some(answer) = hold
                {
                    let hold = Hold {
                        head: head.to_owned(),
                        issue,
                        answer,
                    };
                    lock(&self.holds).insert(id.clone(), hold);
                }
                Ok(next)
            }
            Stage::Landing if item.no_change => self.already_done(id, item, head),
            Stage::Landing => {
                let land = self.lands(id);
                let closed = pull.as_ref().is_some_and(|pull| pull.state == PullState::Closed);
                let shown = pull.as_ref().map(|pull| pull.head.clone());
                let Some(pull) = pull.filter(|pull| !closed && pull.head == head) else {
                    // For minutes after a push, GitHub may show the commit before it, or no pull request yet.
                    let ours = match &shown {
                        Some(shown) => self.ledger().has_head(id, shown)?,
                        None => true,
                    };
                    let workflows = !closed && self.changes_workflows(id, head)?;
                    let held = item.waits_for_person && matches!(item.review, Some(Review::By(_)));
                    if !closed && (workflows || ours && held) {
                        if self.publish(id, &issue, head, workflows)?.is_none() {
                            return self.stop(id, item, StopReason::TakenOver);
                        }
                        return Ok(Next::Later);
                    }
                    if ours && !closed {
                        if !self.let_go(id, item)? {
                            return Ok(Next::Again);
                        }
                        let detail = "GitHub doesn't show the pull request at its last commit yet.".into();
                        return Err(Trouble {
                            what: Ours::Unreachable,
                            detail,
                        }
                        .into());
                    }
                    return self.stop(id, item, StopReason::TakenOver);
                };
                let held = self.hold(id, &issue, head).map(|mut held| {
                    // A stranger may have taken out what asked for a person.
                    use shipru_core::Issue::{ChangedAfterLabel, LabelledByStranger};
                    let stranger = issue
                        .problem
                        .filter(|why| matches!(why, ChangedAfterLabel | LabelledByStranger));
                    held.extend(stranger.map(|why| why.words().to_owned()));
                    held
                });
                // The settings may have changed since we asked. What may merge without a person is decided every time,
                // before anything else that can fail.
                let wait = if land {
                    held.as_ref().ok().map(|reasons| !reasons.is_empty())
                } else {
                    Some(true)
                };
                // A failed lookup calls off a merge but tells us nothing new about a hold.
                if wait != Some(false) && !self.let_go(id, item)? {
                    return Ok(Next::Again);
                }
                if let Some(waits_for_person) = wait
                    && waits_for_person != item.waits_for_person
                {
                    self.record(
                        id,
                        &Event::MergeWait {
                            head: head.to_owned(),
                            waits_for_person,
                        },
                    )?;
                }
                let reviewed = matches!(item.review, Some(Review::By(_)));
                if let Some(reason) = item.refusal(head, pull.number) {
                    return self.stop_with_refusal(id, item, head, pull.number, reason);
                }
                if reviewed && item.told != Some(pull.number) && self.hub.tells() {
                    // Whoever waits for that program's word must not see a merge before it.
                    if !self.let_go(id, item)? {
                        return Ok(Next::Again);
                    }
                    let writers = self.writers(id, item)?;
                    let text = self.reviewed(item, &writers);
                    let family = |name: &String| self.family(name).map_or("unknown", String::as_str).to_owned();
                    if let Some(Delivery::Refused(reason)) =
                        self.tell(id, item, pull.number, head, writers.iter().map(family).collect(), text)?
                    {
                        return self.stop_with_refusal(id, item, head, pull.number, &reason);
                    }
                }
                self.once(
                    id,
                    Action::WriteVerdict,
                    || self.hub.has_verdict(id, head),
                    || {
                        let text = self.reviewed(item, &self.writers(id, item)?);
                        self.hub.write_verdict(id, head, &text, &issue.labels).map(|()| true)
                    },
                )?;
                let held = held.map_err(|failure| Interrupted::Failed(failure, None))?;
                let blocked = self.blocked(id, head)?.filter(|why| *why != Blocked::Pending);
                // What comes next is another commit, and GitHub would merge that one before anyone reviewed it.
                if blocked.is_some() && !self.let_go(id, item)? {
                    return Ok(Next::Again);
                }
                match blocked {
                    Some(Blocked::Draft(what, detail)) => {
                        let fault = Fault::Draft(what);
                        return Err(Interrupted::Failed(Failure { fault, detail }, None));
                    }
                    Some(Blocked::Behind) if land && held.is_empty() => {
                        return self.catch_up(id, item, head);
                    }
                    Some(Blocked::TakenOver) if land && held.is_empty() => {
                        return self.stop(id, item, StopReason::TakenOver);
                    }
                    _ => {}
                }
                if !held.is_empty() {
                    let mark = format!("held-{head}");
                    let because = if self.hub.leaks(id)? {
                        ". The pull request shows what it changes.".to_owned()
                    } else {
                        format!(", because of this:\n\n- `{}`", held.join("`\n- `"))
                    };
                    let status = if reviewed {
                        "This is reviewed and ready"
                    } else {
                        "Shipru skipped review"
                    };
                    let text = format!("{status}, but only a person may merge it{because}");
                    let told = || self.hub.has_comment(id, &mark);
                    self.once(id, Action::Comment, told, || {
                        self.hub.hand_over(id)?;
                        self.hub.comment(id, &mark, &text).map(|()| true)
                    })?;
                } else if land {
                    self.once(
                        id,
                        Action::Merge,
                        || self.hub.merge_requested(id, head),
                        || self.hub.request_merge(id, &pull).map(|()| true),
                    )?;
                }
                Ok(Next::Later)
            }
            Stage::Landed | Stage::AlreadyDone | Stage::Reviewed | Stage::Stopped | Stage::Withdrawn => {
                Ok(Next::Finished)
            }
        }
    }

    fn blocked(&self, id: &ItemId, head: &str) -> Result<Option<Blocked>, Trouble> {
        self.hub.blocked(id, head).map_err(|error| Trouble {
            what: error.what,
            detail: "Could not check the pull request in Engine::blocked".into(),
        })
    }

    fn catch_up(&self, id: &ItemId, item: &Item, head: &str) -> Result<Next, Interrupted> {
        if item.caught_up == CATCH_UPS {
            return self.stop(id, item, StopReason::Outpaced);
        }
        let newer = self.workshop.catch_up(id, head);
        let newer = newer.map_err(|failure| Interrupted::Failed(failure, None))?;
        if newer == head {
            return Ok(Next::Later);
        }
        self.record(id, &Event::CaughtUp { head: newer })?;
        Ok(Next::Again)
    }

    fn draft(&self, id: &ItemId, item: &Item, issue: &Issue, labels_known: bool) -> Result<Next, Interrupted> {
        if item.empty_drafts >= 2 {
            return self.stop(id, item, StopReason::Unwritable);
        }
        // A version that needs another repair has the wrong design, and an agent that begins anew from the same words mostly
        // fails again. So whoever wrote the issue thinks it through first. The next round builds on this version only if a
        // person wrote into it.
        if self.is_turned_down(item) {
            self.workshop.start_again(id)?;
            return self.stop(id, item, StopReason::TurnedDown);
        }
        let out_of_attempts = item.failed_drafts >= self.settings.attempts;
        if item.refused_drafts >= 2 || (out_of_attempts && item.content_refused.is_some()) {
            return self.stop(id, item, StopReason::ContentRefused);
        }
        if out_of_attempts {
            return self.stop(id, item, StopReason::OutOfAttempts);
        }
        // A draft that nobody may review can't land, so it isn't written. It builds on what others wrote before it.
        let wrote = self.workshop.writers(id)?;
        let before = self.barred(&wrote);
        let skips = self.goes_unreviewed(item, issue);
        let (roster, names_writers) = self.roster();
        let fits = |writer: &Agent| !writer.not_for.iter().any(|label| issue.labels.contains(label));
        let usable = |roster: &Roster, writer: &Agent| {
            (labels_known || writer.not_for.is_empty())
                && fits(writer)
                && (skips == Some(Unreviewed::Off)
                    || skips == Some(Unreviewed::Label) && self.excused(&wrote, Some(&writer.name))
                    || before.as_ref().is_some_and(|before| {
                        let all = [&before[..], std::slice::from_ref(&writer.family)].concat();
                        self.reviewers(roster, &all).next().is_some()
                    }))
        };
        // The families that wrote the draft may no longer write this issue, and no other may repair it now. That could last
        // for ever, so a new draft takes its place once its writer and somebody to review it are free.
        let begin_anew = || -> Result<Option<Next>, Interrupted> {
            let Some(families) = before.as_ref().filter(|families| labels_known && !families.is_empty()) else {
                return Ok(None);
            };
            let switched = self.allowed().into_iter().flat_map(|all| &all.write);
            let mut everyone = self.settings.writers.iter().chain(switched);
            if everyone.any(|writer| fits(writer) && families.contains(&writer.family)) {
                return Ok(None);
            }
            // What a label excuses may still be held for a review, so a label doesn't count here.
            let successor = |roster: &Roster, can: &dyn Fn(&Agent) -> bool| {
                roster.write.iter().any(|writer| {
                    let mut reviewers = self.reviewers(roster, std::slice::from_ref(&writer.family));
                    fits(writer) && can(writer) && reviewers.any(can)
                })
            };
            if !successor(&roster, &|agent| self.allow(agent, id).is_ok()) {
                // Whoever rests now, or is not switched on, may be free later.
                let later =
                    successor(&roster, &|_| true) || self.allowed().is_some_and(|all| successor(all, &|_| true));
                return Ok(later.then_some(Next::Later));
            }
            // It keeps what a person wrote.
            if !self.workshop.start_again(id)? {
                return Ok(None);
            }
            info!(item = %id, "a new draft takes the place of one whose writers may no longer write this issue");
            Ok(Some(Next::Again))
        };
        let mut writers: Vec<_> = roster.write.iter().filter(|writer| usable(&roster, writer)).collect();
        if writers.is_empty() {
            if let Some(next) = begin_anew()? {
                return Ok(next);
            }
            // Whoever is not switched on now may be later.
            if self
                .allowed()
                .is_some_and(|all| all.write.iter().any(|writer| usable(all, writer)))
            {
                return Ok(Next::Later);
            }
            return self.stop(id, item, StopReason::NoAgent);
        }
        // An order that a person chose stays.
        if let Some(choice) = self.settings.choice.as_ref().filter(|_| !names_writers)
            && let Err(error) = choice.sort(&mut writers, &issue.labels)
        {
            warn!(%error, "the results of shipru compare can't be read");
        }
        let turn = item.failed_drafts as usize % writers.len();
        writers.rotate_left(turn);
        // A repair stays with a family that wrote in the version. Each further family is one less to review it.
        let wrote_in_it = |writer: &&Agent| wrote.iter().any(|name| self.family(name) == Some(&writer.family));
        writers.sort_by_key(|writer| !wrote_in_it(writer));
        // A family that is new to the change repairs it only while somebody else could begin to review the result. What a
        // label excuses may still be held for a review, so a label doesn't count here. Waiting doesn't help a change whose
        // writers nobody knows: it goes on, and stops with the reason if it needs a review.
        let readable = |writer: &&Agent| {
            before.as_ref().is_none_or(|before| {
                let all = [&before[..], std::slice::from_ref(&writer.family)].concat();
                let mut reviewers = self.reviewers(&roster, &all);
                reviewers.any(|reviewer| self.allow(reviewer, id).is_ok())
            })
        };
        let as_before = |writer: &&Agent| wrote.is_empty() || wrote_in_it(writer) || skips == Some(Unreviewed::Off);
        let allowed = writers
            .into_iter()
            .filter(|writer| as_before(writer) || readable(writer))
            .find_map(|agent| Some((agent, self.allow(agent, id).ok()?)));
        let Some((writer, allowance)) = allowed else {
            return Ok(begin_anew()?.unwrap_or(Next::Later));
        };

        self.record(
            id,
            &Event::Started {
                writer: writer.name.clone(),
                wishes: issue.wishes.len(),
                digest: Some(digest(&issue.title, &issue.body)),
                anew: false,
            },
        )?;
        let session = self
            .workshop
            .write(id, issue, &writer.name, item.findings.as_deref(), allowance.budget);
        let mut change = self.finish(id, &writer.name, session);
        drop(allowance);
        // There was room when it began, and there is again now. Asked the same way, it would do the same for the same money.
        if let Err(Interrupted::Failed(failure, Some(_))) = &mut change
            && failure.fault == Fault::Ours(Ours::Disk)
        {
            failure.fault = Fault::Draft(Draft::CheckFailed);
            let why = &failure.detail;
            failure.detail = format!("{}{why}. Build less.", Fault::DISK_INTERRUPTION);
        }
        let Change {
            head,
            files,
            added,
            removed,
            answers,
        } = change?;
        self.record(
            id,
            &Event::Committed {
                head,
                files,
                added,
                removed,
                answers,
            },
        )?;
        Ok(Next::Again)
    }

    fn review(
        &self,
        id: &ItemId,
        item: &Item,
        issue: &Issue,
        head: &str,
        before: Option<BeforePush>,
    ) -> Result<Next, Interrupted> {
        if item.offered.is_none()
            && item
                .drafted_words
                .is_some_and(|known| known != digest(&issue.title, &issue.body))
        {
            self.record(id, &Event::IssueChanged)?;
            return Ok(Next::Again);
        }
        if item.refused_by.len() >= 2 {
            return self.stop(id, item, StopReason::ContentRefused);
        }
        let mut skips = self.goes_unreviewed(item, issue).filter(|_| before.is_none());
        let mut writers = None;
        if skips == Some(Unreviewed::Label) && !issue.offered && self.settings.unreviewed_writers.is_some() {
            let wrote = self.workshop.writers(id)?;
            // The last agent may have confirmed the draft without making a commit.
            if wrote.is_empty() || !self.excused(&wrote, None) {
                skips = None;
            }
            writers = Some(Self::with_last(wrote, item));
        }
        let unready = match skips {
            Some(Unreviewed::Label) if issue.offered => {
                Some("A change with this label needs no review. To ask for one, give it another complexity.".into())
            }
            // The check says nothing about a claim that no change is needed. So a label alone doesn't excuse it.
            Some(why) if !item.no_change || why == Unreviewed::Off => {
                self.record(
                    id,
                    &Event::ReviewSkipped {
                        head: head.to_owned(),
                        why,
                    },
                )?;
                return Ok(Next::Again);
            }
            _ => self
                .workshop
                .unready(id, issue, head)
                .map_err(|failure| Interrupted::Failed(failure, None))?,
        };
        if let Some(lacks) = unready {
            let why = StopReason::Unready;
            let mark = format!("unready-{}-{head}", item.label);
            let text = explain(self.retry(id, item), why, &format!(" {lacks}"));
            return self.say_stop(id, item, why, &mark, &text);
        }
        let families = match (&item.offered, writers) {
            (Some(families), _) => Some(families.clone()),
            (None, Some(wrote)) => self.barred(&wrote),
            (None, None) => self.barred(&self.writers(id, item)?),
        };
        let first = item.passed_once.as_deref();
        let approved = |by: &str| Event::Approved {
            head: head.to_owned(),
            by: by.to_owned(),
        };
        let skip_sample = |by: &str| {
            self.skip_sample(id, &approved(by), None)?;
            Ok(Next::Again)
        };
        let Some(families) = families else {
            if let Some(by) = first {
                return skip_sample(by);
            }
            return self.stop(id, item, StopReason::NoAgent);
        };
        // Whoever found the fault would find it again.
        let judged = |agent: &Agent| {
            let same = item.turned_down.iter().filter(|one| one.head == head);
            same.filter_map(|one| one.by.as_ref()).any(|by| *by == agent.name)
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let since = |at| now.saturating_sub(Duration::from_millis(at));
        let mut waiting = false;
        let mut ruled_out = false;
        let mut needs_public = false;
        let (roster, _) = self.roster();
        let mut left = self.reviewers(&roster, &families).filter(|agent| !judged(agent));
        let available = left.find_map(|agent| {
            if first.is_some_and(|by| self.family(by).is_none_or(|family| *family == agent.family)) {
                return None;
            }
            let failure = item.no_verdict.get(&agent.name);
            if failure.is_some_and(|&(_, count)| count >= 2) {
                ruled_out = true;
                return None;
            }
            waiting = true;
            if failure.is_some_and(|&(at, _)| since(at) < HOUR * 4) {
                return None;
            }
            match self.allow(agent, id) {
                Ok(allowance) => Some(Ok((agent, allowance))),
                Err(Skip::Ledger(error)) => Some(Err(error)),
                Err(Skip::Visibility) => {
                    needs_public = true;
                    None
                }
                Err(Skip::Unavailable) => None,
            }
        });
        let Some((reviewer, allowance)) = available.transpose()? else {
            if let Some(by) = first {
                return skip_sample(by);
            }
            // Limits alone never stop a review. Once a reviewer is ruled out, give the others a day to begin.
            if waiting && (needs_public || !ruled_out || item.last_review.is_none_or(|at| since(at) < DAY)) {
                return Ok(Next::Later);
            }
            // Whoever is not switched on now may be later.
            let fit = |agent: &Agent| {
                let on = roster.review.iter().any(|other| other.name == agent.name);
                !on && !judged(agent) && item.no_verdict.get(&agent.name).is_none_or(|&(_, count)| count < 2)
            };
            if self
                .allowed()
                .is_some_and(|all| self.reviewers(all, &families).any(fit))
            {
                return Ok(Next::Later);
            }
            let why = if item.content_refused.is_some() {
                StopReason::ContentRefused
            } else if !waiting && item.turned_down.iter().any(|one| one.head == head) {
                StopReason::TurnedDown
            } else if item.no_verdict.is_empty() {
                StopReason::NoAgent
            } else {
                StopReason::NoVerdict
            };
            return self.stop(id, item, why);
        };

        info!(item = %id, agent = reviewer.name, "a review begins");
        let mut issue = issue.clone();
        issue.heard.extend_from_slice(&item.turned_down);
        let session = self.workshop.review(id, &issue, head, &reviewer.name, allowance.budget);
        let verdict = self.finish(id, &reviewer.name, session);
        drop(allowance);
        // Check before applying the result: even a failure might stop the old request.
        if item.offered.is_some()
            && !matches!(&verdict, Err(Interrupted::Ledger(_)))
            && let Some(offer) = self.hub.offer(id)?
            && base_changed(&offer, item)
        {
            self.record(id, &offered(offer))?;
            return Ok(Next::Again);
        }
        let failed = |fault, detail| {
            Interrupted::Failed(
                Failure { fault, detail },
                Some(FailedAgent {
                    name: reviewer.name.clone(),
                    answered: true,
                }),
            )
        };
        let verdict = match verdict {
            Ok(Verdict::Fail { findings }) if findings.is_empty() => Err(failed(
                Fault::Ours(Ours::NoVerdict),
                "The review failed the change without naming a defect.".into(),
            )),
            other => other,
        };
        let verdict = match (first, verdict) {
            (Some(by), Err(Interrupted::Failed(failure, agent))) if matches!(failure.fault, Fault::Ours(why) if why != Ours::Interrupted) =>
            {
                return Err(Interrupted::SampleFailed(failure, agent, Box::new(approved(by))));
            }
            (_, verdict) => verdict?,
        };
        match verdict {
            Verdict::Pass => {
                if first.is_none() && before.is_none() && !item.no_change && self.sample(head) {
                    self.record(
                        id,
                        &Event::PassedOnce {
                            head: head.to_owned(),
                            by: reviewer.name.clone(),
                        },
                    )?;
                    return Ok(Next::Again);
                }
                let approved = approved(&reviewer.name);
                if let Some(BeforePush::Held) = before {
                    // A restart between approval and the push must still publish this change.
                    let wait = Event::MergeWait {
                        head: head.to_owned(),
                        waits_for_person: true,
                    };
                    self.record_both(id, &approved, &wait)?;
                } else {
                    self.record(id, &approved)?;
                }
                Ok(Next::Again)
            }
            Verdict::Fail { findings } => {
                let list = findings.iter().map(|f| format!("{}:{}: {}", f.file, f.line, f.problem));
                let detail = list.collect::<Vec<_>>().join("\n");
                let fault = Fault::Draft(Draft::ReviewFindings);
                if item.offered.is_some() || item.turned_down.len() + 1 < self.settings.review_rounds {
                    return Err(failed(fault, detail));
                }
                // Remember the words the reviewer saw even if the label changes before the next step.
                let refusal = Event::Failed {
                    fault,
                    detail,
                    agent: Some(reviewer.name.clone()),
                };
                let words = Event::RejectedWords {
                    digest: digest(&issue.title, &issue.body),
                    label: item.label.clone(),
                };
                self.record_both(id, &refusal, &words)?;
                Ok(Next::Again)
            }
        }
    }

    fn skip_sample(&self, id: &ItemId, approval: &Event, failed: Option<&Event>) -> Result<(), ledger::Error> {
        if let Some(failed) = failed {
            self.record_both(id, failed, approval)?;
        } else {
            self.record(id, approval)?;
        }
        info!(item = %id, "second review sample skipped");
        Ok(())
    }

    fn sample(&self, head: &str) -> bool {
        let Some(n) = self.settings.second_review_one_in else {
            return false;
        };
        head.bytes().all(|b| b.is_ascii_hexdigit())
            && head
                .get(..12)
                .and_then(|digits| u64::from_str_radix(digits, 16).ok())
                .is_some_and(|value| value.is_multiple_of(n.get()))
    }

    /// Whether this version has had all its reviews.
    fn is_turned_down(&self, item: &Item) -> bool {
        item.turned_down.len() >= self.settings.review_rounds
    }

    fn can_review(&self, item: &Item, head: &str) -> bool {
        let same = item.turned_down.iter().filter(|one| one.head == head).count();
        if !self.is_turned_down(item) {
            return same < 2;
        }
        same == 1
            && item.turned_down.len() == self.settings.review_rounds
            && item.turned_down.last().is_some_and(|one| one.head == head)
    }

    /// Whether enough other versions have had all their reviews.
    fn rivals_turned_down(&self, id: &ItemId, mut needed: usize) -> Result<bool, Interrupted> {
        let rivals = self.ledger().rivals(id)?;
        for rival in rivals {
            let (id, files_only) = match rival {
                Rival::SameIssue(id) => (id, false),
                Rival::SameFiles(id) => (id, true),
            };
            let turned_down = match self.item(&id) {
                // Nobody here can tell, and one review too many is paid for.
                Err(ledger::Error::Newer(_)) => true,
                rival => rival?.is_some_and(|rival| self.is_turned_down(&rival)),
            };
            if turned_down && (!files_only || !self.hub.offer_merged(&id)?) {
                needed -= 1;
                if needed == 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// What the author of a pull request is to do instead of another repair.
    fn instead(&self, id: &ItemId, item: &Item) -> Result<&'static str, Interrupted> {
        let needed = VERSIONS - usize::from(self.is_turned_down(item));
        let exhausted = self.rivals_turned_down(id, needed)?;
        Ok(if exhausted {
            RETHINK
        } else if self.can_review(item, item.head.as_deref().unwrap_or_default()) {
            ANEW
        } else {
            "Split the work or try a different design in a new pull request."
        })
    }

    fn changes_workflows(&self, id: &ItemId, head: &str) -> Result<bool, Interrupted> {
        let known = self.workshop.changes_workflows(id, head);
        known.map_err(|failure| Interrupted::Failed(failure, None))
    }

    /// Pushes a change and returns its pull request number. `None` if someone else's commits are there.
    fn publish(&self, id: &ItemId, issue: &Issue, head: &str, workflows: bool) -> Result<Option<u64>, Interrupted> {
        let pushed = self.once(
            id,
            Action::Push,
            || Ok(self.hub.pushed(id)?.as_deref() == Some(head)),
            || self.hub.push(id, head, workflows),
        )?;
        if !pushed {
            return Ok(None);
        }
        let number = if let Some(pull) = self.hub.pull(id)? {
            pull.number
        } else {
            let action = Action::OpenPullRequest;
            self.record(id, &Event::Intended { action })?;
            let number = self.hub.open_pull(id, &issue.title, &introduce(id), &issue.labels)?;
            self.settle(id, action, true, Some(number))?;
            number
        };
        Ok(Some(number))
    }

    /// Record the outcome with the cost, even if a base change makes the verdict obsolete.
    fn finish<T>(&self, id: &ItemId, agent: &str, session: Session<T>) -> Result<T, Interrupted> {
        let failed_agent = session.work.as_ref().map(|work| FailedAgent {
            name: agent.to_owned(),
            answered: session.wrote || work.tokens.is_some_and(|tokens| tokens.output > 0),
        });
        if let Some(mut work) = session.work {
            work.ended
                .get_or_insert_with(|| !session.result.as_ref().is_err_and(|failure| failure.fault.cut_short()));
            let failed = work.trace.as_ref().is_some_and(|trace| !trace.saved);
            self.record(id, &Event::Worked(work))?;
            if failed {
                self.alerts.trace_failed();
            }
        }
        if session.result.is_ok() {
            lock(&self.resting).succeeded(id.repo(), agent);
        }
        // If no session ran, the agent had no part in the failure.
        session
            .result
            .map_err(|failure| Interrupted::Failed(failure, failed_agent))
    }

    fn hold(&self, id: &ItemId, issue: &Issue, head: &str) -> Result<Vec<String>, Failure> {
        let hold = lock(&self.holds).remove(id);
        match hold {
            Some(hold) if hold.matches(head, issue) => hold.answer,
            _ => self.workshop.held(id, issue, head),
        }
    }

    fn skips_review(&self, issue: &Issue) -> Option<Unreviewed> {
        if self.settings.review_by == ReviewBy::Off {
            return Some(Unreviewed::Off);
        }
        // Somebody else wrote it, so the exception for some of our writers isn't for it.
        if issue.offered && self.settings.unreviewed_writers.is_some() {
            return None;
        }
        let excused = issue
            .labels
            .iter()
            .any(|label| self.settings.unreviewed_labels.contains(label));
        excused.then_some(Unreviewed::Label)
    }

    /// A proposed writer counts alongside everyone who already wrote into the branch.
    fn excused(&self, wrote: &[String], next: Option<&String>) -> bool {
        self.settings
            .unreviewed_writers
            .as_ref()
            .is_none_or(|allowed| wrote.iter().chain(next).all(|name| allowed.contains(name)))
    }

    /// A rewritten issue of ours may count as smaller, but reviews have found faults in this work. So no label excuses it.
    fn goes_unreviewed(&self, item: &Item, issue: &Issue) -> Option<Unreviewed> {
        let refused = item.refusals_ever > 0 && !issue.offered;
        self.skips_review(issue)
            .filter(|why| *why == Unreviewed::Off || !refused)
    }

    /// Who works at this moment, and whether a person chose who writes. A choice that is wrong counts as none.
    fn roster(&self) -> (Roster, bool) {
        let settings = Roster {
            write: self.settings.writers.clone(),
            review: self.settings.reviewers.clone(),
            parallel: self.settings.parallel,
        };
        let Some(switches) = &self.settings.switches else {
            return (settings, false);
        };
        let choice = switches.choose(&settings, SystemTime::now());
        let said = match &choice {
            Ok(Some(chosen)) => format!("{:?}", chosen.roster.names()),
            Ok(None) => String::new(),
            Err(why) => (*why).to_owned(),
        };
        let mut told = lock(&self.switched);
        if *told != said {
            match &choice {
                Ok(Some(chosen)) => info!(roster = ?chosen.roster.names(), "the switches changed who works"),
                Ok(None) => info!("no switch is set, so the settings decide who works"),
                Err(why) => warn!(
                    why,
                    "the file with the switches is wrong, so the settings decide who works"
                ),
            }
            *told = said;
        }
        match choice {
            Ok(Some(chosen)) => (chosen.roster, chosen.names_writers),
            _ => (settings, false),
        }
    }

    /// Everyone who could be switched on.
    fn allowed(&self) -> Option<&Roster> {
        self.settings.switches.as_ref().map(|switches| &switches.allowed)
    }

    /// Who may review what models of these families wrote.
    fn reviewers<'a>(&'a self, roster: &'a Roster, families: &'a [String]) -> impl Iterator<Item = &'a Agent> {
        let any = self.settings.review_by == ReviewBy::Any;
        roster
            .review
            .iter()
            .filter(move |agent| any || !families.contains(&agent.family))
    }

    /// Everyone who wrote what is under review. Who says that nothing has to change has no commit.
    fn writers(&self, id: &ItemId, item: &Item) -> Result<Vec<String>, Trouble> {
        Ok(Self::with_last(self.workshop.writers(id)?, item))
    }

    fn with_last(mut writers: Vec<String>, item: &Item) -> Vec<String> {
        writers.extend(item.writer.clone().filter(|last| !writers.contains(last)));
        writers
    }

    /// The families that may not review what these agents wrote. `None` if nobody can say.
    fn barred(&self, writers: &[String]) -> Option<Vec<String>> {
        match self.settings.review_by {
            ReviewBy::OtherFamily => self.families(writers),
            ReviewBy::Any | ReviewBy::Off => Some(vec![]),
        }
    }

    /// The families of these agents. `None` if the settings no longer know one.
    fn families(&self, names: &[String]) -> Option<Vec<String>> {
        names.iter().map(|name| self.family(name).cloned()).collect()
    }

    fn family(&self, name: &str) -> Option<&String> {
        self.settings.families.get(name)
    }

    /// Hands the verdict to the operator's own program, unless its answer is already in the ledger.
    fn tell(
        &self,
        id: &ItemId,
        item: &Item,
        pull: u64,
        head: &str,
        mut writers: Vec<String>,
        text: String,
    ) -> Result<Option<Delivery>, Interrupted> {
        if let Some(reason) = item.refusal(head, pull) {
            return Ok(Some(Delivery::Refused(reason.to_owned())));
        }
        if item.told == Some(pull) {
            return Ok(Some(Delivery::Delivered));
        }
        let Some(Review::By(reviewer)) = &item.review else {
            return Ok(None);
        };
        if !self.hub.tells() {
            return Ok(None);
        }
        writers.sort();
        writers.dedup();
        let delivery = self.hub.tell(
            id,
            &Told {
                pull,
                head: head.to_owned(),
                passed: item.findings.is_none() || item.offered.is_none(),
                text,
                reviewer: self.family(reviewer).map_or("unknown", String::as_str).to_owned(),
                writers,
            },
        )?;
        let head = head.to_owned();
        let event = match &delivery {
            Delivery::Delivered => Event::Told { head, pull },
            Delivery::Refused(reason) => Event::VerdictRefused {
                head,
                pull,
                reason: reason.clone(),
            },
        };
        self.record(id, &event)?;
        Ok(Some(delivery))
    }

    /// The verdict in words. It says so if the review was not independent.
    fn reviewed(&self, item: &Item, writers: &[String]) -> String {
        match &item.review {
            Some(Review::By(reviewer)) if let Some(families) = &item.offered => {
                let by = self
                    .family(reviewer)
                    .map_or_else(|| "an unknown family", String::as_str);
                let of = match families.as_slice() {
                    [] => "It names no model that wrote it.".into(),
                    families if self.family(reviewer).is_some_and(|own| families.contains(own)) => {
                        "Models of the same family wrote it.".into()
                    }
                    families => format!("Models of {} wrote it.", families.join(" and ")),
                };
                format!("Reviewed and passed by {reviewer}, a model of {by}. {of}")
            }
            Some(Review::By(reviewer)) => {
                let kin = match (self.families(writers), self.family(reviewer)) {
                    (Some(wrote), Some(other)) if !wrote.contains(other) => "another family of models",
                    (Some(_), Some(_)) => "the same family of models, in a new session",
                    // The settings changed since.
                    _ => "a family of models that is no longer known",
                };
                let did = if item.no_change { "Found" } else { "Written" };
                let writers = writers.join(" and ");
                format!("{did} by {writers}. Reviewed and passed by {reviewer}, from {kin}.")
            }
            Some(Review::Skipped(Unreviewed::Label)) => "Not reviewed. The issue's label says it needs none.".into(),
            Some(Review::Skipped(Unreviewed::Off)) => "Not reviewed. The settings turn review off.".into(),
            None => "Not reviewed.".into(),
        }
    }

    /// Gives an agent a part of what is left of its day, unless it rests or has used that.
    fn allow<'a>(&'a self, agent: &'a Agent, id: &ItemId) -> Result<Allowance<'a>, Skip> {
        if lock(&self.resting).has_agent(id.repo(), &agent.name, Instant::now()) {
            return Err(Skip::Unavailable);
        }
        if !self.workshop.ready(&agent.name) {
            return Err(Skip::Unavailable);
        }
        if !agent.may_see(id, &self.hub) {
            return Err(Skip::Visibility);
        }
        // One session at a time asks, so no two get the same money.
        let mut held = lock(&self.held);
        // If the ledger can't say what was used, nothing more may be.
        let used = self.ledger().used(&agent.name, DAY).map_err(Skip::Ledger)?;
        if agent.daily_tokens.is_some_and(|limit| used.tokens >= limit) {
            return Err(Skip::Unavailable);
        }
        let budget = match agent.daily_cost {
            None => None,
            Some(limit) => {
                let (sessions, sum) = held.entry(agent.name.clone()).or_default();
                let left = limit.saturating_sub(used.cost).saturating_sub(*sum);
                // With less than its dearest session cost, the next one would likely be ended halfway.
                if left == 0 || left < used.dearest {
                    return Err(Skip::Unavailable);
                }
                let others = self.roster().0.parallel.saturating_sub(*sessions).max(1);
                let budget = (left / others as u64).max(used.dearest).max(1);
                *sessions += 1;
                *sum += budget;
                Some(budget)
            }
        };
        Ok(Allowance {
            held: &self.held,
            agent: &agent.name,
            budget,
        })
    }

    /// Takes back our request to merge. One that a person made stays. `false` if GitHub has merged it already: then the
    /// item landed, whatever else was about to happen to it.
    fn let_go(&self, id: &ItemId, item: &Item) -> Result<bool, Trouble> {
        if !item.asked && item.pending != Some(Action::Merge) {
            return Ok(true);
        }
        self.hub.call_off(id)?;
        let pull = self.hub.pull(id)?;
        Ok(!pull.is_some_and(|pull| matches!(pull.state, PullState::Merged { .. })))
    }

    fn stop_with_refusal(
        &self,
        id: &ItemId,
        item: &Item,
        head: &str,
        pull: u64,
        reason: &str,
    ) -> Result<Next, Interrupted> {
        let why = StopReason::VerdictRefused;
        let text = explain(self.retry(id, item), why, &format!("\n\n{}", refused(reason)));
        let mark = format!("verdict-refused-{head}-{pull}");
        self.say_stop(id, item, why, &mark, &text)
    }

    /// Tells the issue's author why, then stops. In that order, so a crash can't leave them untold.
    fn stop(&self, id: &ItemId, item: &Item, why: StopReason) -> Result<Next, Interrupted> {
        self.stop_with_advice(id, item, why, None)
    }

    fn stop_with_advice(
        &self,
        id: &ItemId,
        item: &Item,
        why: StopReason,
        advice: Option<&str>,
    ) -> Result<Next, Interrupted> {
        if !self.let_go(id, item)? {
            return Ok(Next::Again);
        }
        if why == StopReason::UsedUp {
            let counts = format!(
                "{} refused reviews and {} sessions",
                item.refusals_ever, item.sessions_ever
            );
            return self.say_stop(id, item, why, "used-up", &explain(self.retry(id, item), why, &counts));
        }
        let findings = if why == StopReason::ContentRefused {
            item.content_refused
                .as_ref()
                // Older ledgers kept the whole diagnostic here, including stderr.
                .filter(|words| !words.starts_with("the agent failed: "))
                .map(|words| words.chars().take(200).collect())
        } else if why == StopReason::TurnedDown {
            let all = item.turned_down.iter().map(|one| one.findings.as_str());
            Some(all.collect::<Vec<_>>().join("\n")).filter(|text| !text.is_empty())
        } else {
            item.findings.clone()
        };
        let last = match findings {
            Some(_) if self.hub.leaks(id)? => {
                "\n\nNot everyone who reads this may see the code, so the last problem is only in what `shipru log` shows."
                    .to_owned()
            }
            Some(text) if why == StopReason::ContentRefused => format!("\n\n> {}", text.replace('\n', "\n> ")),
            Some(text) => format!("\n\nThe last problem:\n\n{text}"),
            None => String::new(),
        };
        let text = if item.offered.is_some() && why == StopReason::TurnedDown {
            let instead = match advice {
                Some(advice) => advice,
                None => self.instead(id, item)?,
            };
            format!("This version gets no further review.{last}\n\n{instead}")
        } else {
            explain(self.retry(id, item), why, &last)
        };
        self.say_stop(id, item, why, &format!("stopped-{}", item.label), &text)
    }

    fn say_stop(&self, id: &ItemId, item: &Item, why: StopReason, mark: &str, text: &str) -> Result<Next, Interrupted> {
        self.comment_once(id, mark, text)?;
        self.record(id, &Event::Stopped { why })?;
        // Its author is told on the pull request, and nobody else has to act.
        if item.offered.is_none() || !matches!(why, StopReason::TurnedDown | StopReason::Unready) {
            self.alerts.stopped(&id.to_string(), why);
        }
        Ok(Next::Finished)
    }

    fn lands(&self, id: &ItemId) -> bool {
        self.settings.land.iter().any(|repo| repo == id.repo())
    }

    /// Says on the issue that there was nothing to do. A person closes it: nothing on GitHub keeps the code as it is
    /// until an issue is closed, as a merge does.
    fn already_done(&self, id: &ItemId, item: &Item, head: &str) -> Result<Next, Interrupted> {
        let mark = format!("already-done-{}-{head}", item.label);
        let text = format!(
            "The code already does what this issue asks, as of {head}, so nothing was changed. {}\n\n\
             If that is right, close the issue. If not, say what is missing, and remove the label and add it again.",
            self.reviewed(item, &self.writers(id, item)?)
        );
        let told = || self.hub.has_comment(id, &mark);
        self.once(id, Action::Comment, told, || {
            self.hub.comment(id, &mark, &text).map(|()| true)
        })?;
        self.record(id, &Event::AlreadyDone { head: head.to_owned() })?;
        Ok(Next::Finished)
    }

    fn comment_once(&self, id: &ItemId, mark: &str, text: &str) -> Result<(), Interrupted> {
        self.once(
            id,
            Action::Comment,
            || self.hub.has_comment(id, mark),
            || self.hub.comment(id, mark, text).map(|()| true),
        )?;
        Ok(())
    }

    /// Changes GitHub at most once. It asks first, and writes down what it is
    /// about to do before doing it. Returns whether it is done now.
    fn once(
        &self,
        id: &ItemId,
        action: Action,
        done: impl Fn() -> Result<bool, Trouble>,
        act: impl Fn() -> Result<bool, Trouble>,
    ) -> Result<bool, Interrupted> {
        let already = done()?;
        if let Some(pending) = self.item(id)?.and_then(|item| item.pending) {
            self.settle(id, pending, pending == action && already, None)?;
        }
        if already {
            return Ok(true);
        }
        self.record(id, &Event::Intended { action })?;
        let done = act()?;
        self.settle(id, action, done, None)?;
        Ok(done)
    }

    fn settle(&self, id: &ItemId, action: Action, done: bool, pull: Option<u64>) -> Result<Item, ledger::Error> {
        self.record(id, &Event::Settled { action, done, pull })
    }

    fn item(&self, id: &ItemId) -> Result<Option<Item>, ledger::Error> {
        self.ledger().item(id)
    }

    fn record(&self, id: &ItemId, event: &Event) -> Result<Item, ledger::Error> {
        let item = self.ledger().record(id, event)?;
        log(id, event, &item);
        Ok(item)
    }

    fn record_both(&self, id: &ItemId, first: &Event, second: &Event) -> Result<(), ledger::Error> {
        let [one, two] = self.ledger().record_both(id, [first, second])?;
        log(id, first, &one);
        log(id, second, &two);
        Ok(())
    }

    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        lock(&self.ledger)
    }
}

fn log(id: &ItemId, event: &Event, item: &Item) {
    // What agents and other services said stays in the ledger. Logs get copied to more places. Why the sandbox
    // can't start is this machine's own word, and its owner needs it. So is the first line on a check that can't pass.
    let kind = serde_json::to_value(event).unwrap_or_default();
    if let Event::Lineage {
        invalid_parent: true, ..
    } = event
    {
        warn!(item = %id, kind = "invalid_parent", "unknown or invalid parent");
        return;
    }
    let (fault, why) = match event {
        Event::Failed { fault, detail, .. } => {
            let why = match fault {
                Fault::Ours(Ours::Sandbox) => Some(detail.as_str()),
                Fault::Ours(Ours::BrokenBase) => detail.lines().next(),
                _ => None,
            };
            (Some(debug(fault)), why)
        }
        _ => (None, None),
    };
    info!(item = %id, stage = item.stage.name(), kind = kind["kind"].as_str(), fault, why, "recorded");
}

fn refused(reason: &str) -> &str {
    if reason.is_empty() {
        "The program gave no reason."
    } else {
        reason
    }
}

fn digest(title: &str, body: &str) -> [u8; 32] {
    Sha256::digest(shipru_core::spec::words(title, body)).into()
}

fn wants_round(item: &Item, label: &str) -> bool {
    // One that was closed, or named another repository for a while, is wanted again as soon as it is listed.
    !item.used_up && !item.stage.unfinished() && (item.stage == Stage::Withdrawn || item.label != label)
}

fn base_changed(offer: &Offer, item: &Item) -> bool {
    item.base_changed(Some(&offer.base), offer.base_change.as_deref(), offer.off_default)
}

fn offered(offer: Offer) -> Event {
    Event::Offered {
        label: offer.issue.label.unwrap_or_default(),
        labels: offer.issue.labels,
        head: offer.head,
        families: offer.families,
        base: Some(offer.base),
        base_change: offer.base_change,
        off_default: offer.off_default,
        closes: offer.closes,
        files: offer.files,
    }
}

/// What a pull request says about itself.
fn introduce(id: &ItemId) -> String {
    format!(
        "Closes {}\n\nWritten through Shipru. Each commit says who wrote it, and the review is on the last one.",
        id.issue()
    )
}

/// How many versions of a change may be turned down before the issue itself is the problem.
const VERSIONS: usize = 2;

const RETHINK: &str = "Reviews turned down more than one version of this work, so no other version is reviewed. \
                       Adding the review label again won't help on its own. If this is different work, name the issue \
                       it closes in the pull request description (`Closes #12`) and add the review label again. \
                       Otherwise, split the work into smaller pull requests that change other files, or have a person merge it.";

/// What the author of a pull request reads once its reviews are used up.
const ANEW: &str = "Reviews turned this version down as often as they may, so another repair is not reviewed. First find what \
                    led to these faults. Then split the work, or start again in a new pull request with a simpler design in \
                    which they can't happen. If you \
                    think that a finding is wrong, push nothing, remove the label and add it again: then a reviewer who has \
                    not judged this commit does.";

fn explain(retry: &str, why: StopReason, last: &str) -> String {
    let issue;
    let (what, next) = match why {
        StopReason::UsedUp => {
            return format!(
                "Shipru stopped after {last}. Adding the label again won't help. Split the work, take another \
                 approach in a new issue, or close it."
            );
        }
        StopReason::OutOfAttempts => ("every draft failed", "Make the issue clearer or smaller"),
        StopReason::Unwritable => (
            "two writers in a row changed nothing and said why",
            "Answer them in the issue, or take out what can't be done without a person",
        ),
        StopReason::TurnedDown => {
            return format!(
                "Shipru stopped because reviews turned this design down.{last}\n\nSplit the work or change the issue title \
                 or text, then {retry}."
            );
        }
        StopReason::NoAgent => (
            "no agent in the settings may write it and have it reviewed",
            "Change the settings",
        ),
        StopReason::NoVerdict => ("no reviewer gave a usable answer", "Review the pull request yourself"),
        StopReason::ContentRefused => {
            return format!(
                "Shipru stopped because the router or provider refused the text.{last}\n\n\
                 Change the text or correct the rule that refused it, then {retry}."
            );
        }
        StopReason::VerdictRefused => (
            "the verdict could not be passed on by the operator's program",
            "Finish it by hand",
        ),
        StopReason::TakenOver => (
            "someone else changed, closed or held back its pull request",
            "Finish it by hand",
        ),
        StopReason::Outpaced => (
            "the code kept changing faster than this draft could catch up",
            "Turn on GitHub's merge queue, which needs no such race",
        ),
        StopReason::Unready => ("a review of this change would be wasted", "Correct that"),
        StopReason::Issue(why) => {
            issue = why.diagnostic();
            (issue.as_str(), "Correct that")
        }
    };
    format!("Shipru stopped because {what}.{last}\n\n{next}, or {retry} to retry.")
}

/// A panic elsewhere never leaves half an entry: the ledger writes in one transaction.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An agent that rests in one repository only.
fn only_for(repo: &str, agent: &str) -> String {
    format!("{agent} in {repo}")
}

/// How often in a row each failed, and when to try it again.
#[derive(Default)]
struct Resting(HashMap<String, (u32, Instant)>);

impl Resting {
    /// Twice as long each time, up to this long.
    fn again(&mut self, who: String, now: Instant, most: Duration) {
        let (times, until) = self.0.entry(who).or_insert((0, now));
        *until = now + most.min(REST * 2_u32.pow((*times).min(6)));
        *times += 1;
    }

    fn succeeded(&mut self, repo: &str, agent: &str) {
        self.0.remove(agent);
        self.0.remove(&only_for(repo, agent));
    }

    fn has_agent(&self, repo: &str, agent: &str, now: Instant) -> bool {
        self.has(agent, now) || self.has(&only_for(repo, agent), now)
    }

    fn has(&self, who: &str, now: Instant) -> bool {
        self.0.get(who).is_some_and(|(_, until)| *until > now)
    }
}

/// Which items a worker holds, each with whether it takes one of the `parallel` places, and which wait for something outside.
#[derive(Default)]
struct Queue {
    state: Mutex<(HashMap<ItemId, bool>, Resting)>,
    changed: Condvar,
}

impl Queue {
    /// With `places`, nothing while so many are taken. The number can change while workers run, and what runs counts.
    fn take(&self, unfinished: Vec<(ItemId, bool)>, places: Option<usize>, now: Instant) -> Option<(ItemId, bool)> {
        let (held, later) = &mut *lock(&self.state);
        if places.is_some_and(|places| held.values().filter(|takes| **takes).count() >= places) {
            return None;
        }
        let (id, missing) = unfinished
            .into_iter()
            .find(|(id, missing)| !held.contains_key(id) && (*missing || !later.has(&id.to_string(), now)))?;
        held.insert(id.clone(), places.is_some());
        Some((id, missing))
    }

    fn give_back(&self, id: &ItemId, later: bool, now: Instant) {
        let mut state = lock(&self.state);
        state.0.remove(id);
        if later {
            state.1.again(id.to_string(), now, LATER);
        } else {
            state.1.0.remove(&id.to_string());
        }
        drop(state);
        self.wake();
    }

    fn wait(&self, stop: &Shutdown, most: Duration) {
        if !stop.stopping() {
            drop(self.changed.wait_timeout(lock(&self.state), most));
        }
    }

    fn wake(&self) {
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_that_is_back_stays_unused() {
        let (mut resting, start) = (Resting::default(), Instant::now());
        resting.again("one".into(), start, HOUR);
        let retry = start + REST;
        assert!(!resting.has_agent("other", "one", retry));
        resting.succeeded("other", "one");
        assert!(!resting.has_agent("first", "one", retry));
        // A later failure starts at one minute again.
        resting.again("one".into(), retry, HOUR);
        assert!(resting.has_agent("other", "one", retry));
        assert!(!resting.has_agent("first", "one", retry + REST));
    }

    #[test]
    fn a_fault_that_lasts_for_days_is_met_again_every_minute() {
        let (mut resting, start) = (Resting::default(), Instant::now());
        let (mut now, mut tries) = (start, 0);
        while now < start + DAY {
            if !resting.has("o/r#7", now) {
                resting.again("o/r#7".into(), now, HOUR);
                tries += 1;
            }
            now += REST;
        }
        assert!((25..35).contains(&tries), "{tries}");
    }

    #[test]
    fn a_worker_that_found_no_place_makes_room_for_another() {
        let (queue, now) = (Queue::default(), Instant::now());
        let [one, two, offer] = ["o/r#1", "o/r#2", "o/r#3"].map(|id| id.parse::<ItemId>().unwrap());
        let take = |id: &ItemId, places| queue.take(vec![(id.clone(), false)], places, now).is_some();
        assert!(take(&one, Some(1)));
        assert!(!take(&two, Some(1)) && !take(&two, Some(1)));
        assert!(take(&offer, None), "a place kept for reviews doesn't count");
        queue.give_back(&one, false, now);
        assert!(take(&two, Some(1)));
    }

    #[test]
    fn many_waiting_items_use_up_what_github_answers_in_an_hour() {
        let (queue, start) = (Queue::default(), Instant::now());
        let id: ItemId = "o/r#7".parse().unwrap();
        let looks = |from: Instant| {
            let minutes = (0..60).map(|minute| from + REST * minute);
            let took = minutes.filter(|&now| {
                let took = queue.take(vec![(id.clone(), false)], None, now);
                took.inspect(|(id, _)| queue.give_back(id, true, now)).is_some()
            });
            took.count()
        };
        let first = looks(start);
        assert!((8..12).contains(&first), "{first}");
        // Once it moved on, its next wait is short again.
        queue.give_back(&id, false, start + HOUR);
        assert_eq!(looks(start + HOUR), first);
    }

    #[test]
    fn a_newly_missing_issue_ignores_the_draft_retry_delay() {
        let (queue, now) = (Queue::default(), Instant::now());
        let id: ItemId = "o/r#7".parse().unwrap();
        queue.give_back(&id, true, now);
        assert!(queue.take(vec![(id.clone(), false)], None, now).is_none());
        assert!(queue.take(vec![(id.clone(), true)], None, now).is_some());
    }
}
