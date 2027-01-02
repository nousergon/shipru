//! The whole loop against a fake GitHub and fake agents.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::PathBuf,
    sync::{Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

use shipru::{
    alert::Alerts,
    compare::Choice,
    engine::{
        Agent, Blocked, Change, Delivery, Engine, Failure, Hub, Issue, Next, Offer, Pull, PullState, ReviewBy, Session,
        Settings, Shutdown, Told, Trouble, Visibility, Workshop,
    },
    git::{Remote, Repo},
    ledger::{Ledger, Reader},
    metrics::Metrics,
    switches::{Roster, Switches},
};
use shipru_core::{
    Cancelled, Draft, Event, Fault, Finding, Item, ItemId, MergedBy, Ours, Review, Role, Seconds, Stage, StopReason,
    Verdict, Work,
};
use tempfile::TempDir;

/// Everything outside Shipru. It outlives a crash, as GitHub does.
#[derive(Default)]
struct World {
    state: Mutex<State>,
    stop: Shutdown,
}

#[derive(Default)]
struct State {
    /// Drafts begun, and how many of them may end, if not all.
    drafting: usize,
    drafts_held: Option<usize>,
    /// Where the ledger is, for the cleaning to see whether Shipru has looked around yet.
    ledger: Option<PathBuf>,
    looked_before_cleaning: Option<bool>,
    history: Option<PathBuf>,
    issues: BTreeMap<ItemId, Issue>,
    public: BTreeMap<String, bool>,
    omitted: Option<ItemId>,
    reads: Vec<ItemId>,
    reads_at_first_comment: Option<usize>,
    offer: Option<Offer>,
    offer_id: Option<ItemId>,
    /// What it is by the end of the next review.
    pushed: Option<Offer>,
    branch: BTreeMap<ItemId, String>,
    pulls: BTreeMap<ItemId, Pull>,
    /// Items whose pull request was opened, in order.
    opened: Vec<ItemId>,
    opening_labels: Vec<String>,
    verdicts: HashMap<String, String>,
    merging: BTreeSet<String>,
    comments: Vec<String>,
    /// Every change made on GitHub, in order.
    changes: Vec<String>,
    drafts: u32,
    next_head: Option<String>,
    drafts_of: Vec<(String, bool)>,
    asked: Vec<String>,
    /// Answers for the next checks and reviews. Empty means they pass.
    checks: Vec<Result<(), Failure>>,
    reviews: Vec<Result<Verdict, Failure>>,
    writes: Vec<Failure>,
    wrote_text: bool,
    output: Option<u64>,
    setup_failure: Option<Failure>,
    /// The writer says that there is nothing to change.
    already_done: bool,
    held: Vec<String>,
    hold_failed: bool,
    hold_checks: usize,
    hold_checks_at_review: usize,
    unready: Option<String>,
    /// Whose lines are in the branch.
    wrote: Vec<String>,
    /// Agents whose plan is used up.
    resting: Vec<String>,
    blocked: Vec<Blocked>,
    /// What people asked for, and how much of that each session heard.
    wishes: Vec<String>,
    heard: Vec<usize>,
    /// How many earlier reviews each reviewer was told of.
    earlier: Vec<usize>,
    reviewed_pulls: Vec<Option<u64>>,
    /// A person merges, before GitHub does what it was asked to.
    clicked: bool,
    /// GitHub merges while it is being asked not to.
    faster: bool,
    /// The issue is public and the code isn't.
    leaks: bool,
    /// Someone else pushed to the branch.
    overtaken: bool,
    /// How often GitHub still shows the pull request at the commit before the last one, and that commit.
    late: u32,
    before: Option<String>,
    /// How often a draft finds newer code to take in.
    moved: u32,
    /// What each session was allowed to cost, and how many must have begun before the first one ends.
    budgets: Vec<Option<u64>>,
    together: usize,
    left_at_shutdown: Option<Duration>,
    /// GitHub doesn't answer.
    dark: bool,
    /// The issue can be listed, but its details cannot be read.
    no_issue: bool,
    fail_end_request: bool,
    /// The operator's program: what it got, whether there is one, and whether it fails.
    told: Vec<Told>,
    tells: bool,
    deaf: bool,
    refusal: Option<String>,
    reject_comment: bool,
    /// GitHub refuses to report checks or verdicts.
    mute: bool,
    /// Crash at this call to the outside, before it or after it.
    fuse: Option<(u32, bool)>,
}

struct Crash;

const HOLD_FAILURE: &str = "the sandbox could not start: permission denied";

const REFUSED: Trouble = Trouble {
    what: Ours::Refused,
    detail: String::new(),
};

impl World {
    fn call<T>(&self, act: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.state.lock().unwrap();
        let burnt = match &mut state.fuse {
            Some((0, before)) => Some(*before),
            Some((left, _)) => {
                *left -= 1;
                None
            }
            None => None,
        };
        if burnt == Some(true) {
            drop(state);
            resume_unwind(Box::new(Crash));
        }
        let answer = act(&mut state);
        drop(state);
        if burnt == Some(false) {
            resume_unwind(Box::new(Crash));
        }
        answer
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn waits(&self) -> bool {
        let state = self.state();
        state.budgets.len() < state.together
    }

    fn change(&self, what: String, act: impl FnOnce(&mut State)) -> Result<(), Trouble> {
        self.call(|state| {
            state.changes.push(what);
            act(state);
        });
        Ok(())
    }
}

impl Visibility for &World {
    fn public(&self, repo: &str) -> Result<bool, Trouble> {
        assert!(!repo.starts_with(shipru_core::LINEAR));
        self.state().public.get(repo).copied().ok_or(REFUSED)
    }
}

impl Hub for &World {
    fn places(&self) -> Vec<String> {
        vec!["linear.app/eng".into(), "acme/app".into()]
    }
    fn ready(&self, place: &str) -> Result<Vec<(ItemId, Issue)>, Trouble> {
        if place != "acme/app" {
            return if self.state().dark { Err(REFUSED) } else { Ok(vec![]) };
        }
        Ok(self.call(|s| {
            s.issues
                .clone()
                .into_iter()
                .filter(|(id, i)| i.open && i.label.is_some() && Some(id) != s.omitted.as_ref())
                .collect()
        }))
    }
    fn issue(&self, id: &ItemId) -> Result<Issue, Trouble> {
        self.call(|s| {
            s.reads.push(id.clone());
            if s.no_issue {
                Err(Trouble {
                    what: Ours::Unreachable,
                    detail: "GitHub did not answer".into(),
                })
            } else {
                Ok(s.issues[id].clone())
            }
        })
    }
    fn end_request(&self, id: &ItemId, label: &str) -> Result<(), Trouble> {
        self.call(|s| {
            let issue = s.issues.get_mut(id).unwrap();
            if self.removes_ready(id) && issue.open && issue.label.as_deref() == Some(label) {
                if std::mem::take(&mut s.fail_end_request) {
                    return Err(REFUSED);
                }
                issue.label = None;
                issue.labels.retain(|name| name != "ready");
            }
            Ok(())
        })
    }
    fn offers(&self, place: &str) -> Result<Vec<(ItemId, Offer)>, Trouble> {
        Ok(self.call(|s| {
            let id = s.offer_id.clone().unwrap_or_else(id);
            s.offer
                .clone()
                .filter(|_| id.repo() == place)
                .map(|offer| (id, offer))
                .into_iter()
                .collect()
        }))
    }
    fn offer(&self, offered: &ItemId) -> Result<Option<Offer>, Trouble> {
        Ok(self.call(|s| {
            if s.offer_id.as_ref().unwrap_or(&id()) == offered {
                s.offer.clone()
            } else {
                None
            }
        }))
    }
    fn offer_merged(&self, id: &ItemId) -> Result<bool, Trouble> {
        self.call(|s| {
            s.pulls
                .get(id)
                .map(|pull| matches!(pull.state, PullState::Merged { .. }))
                .ok_or(REFUSED)
        })
    }
    fn pushed(&self, id: &ItemId) -> Result<Option<String>, Trouble> {
        Ok(self.call(|s| s.branch.get(id).cloned()))
    }
    fn push(&self, id: &ItemId, head: &str, _: bool) -> Result<bool, Trouble> {
        if self.state().overtaken {
            return Ok(false);
        }
        self.change(format!("push {head}"), |s| {
            s.branch.insert(id.clone(), head.into());
            if let Some(pull) = s.pulls.get_mut(id) {
                s.before = Some(std::mem::replace(&mut pull.head, head.into()));
            }
        })?;
        Ok(true)
    }
    fn pull(&self, id: &ItemId) -> Result<Option<Pull>, Trouble> {
        Ok(self.call(|s| {
            let mut pull = s.pulls.get(id).cloned();
            if let (Some(pull), Some(before), 1..) = (&mut pull, &s.before, s.late) {
                pull.head.clone_from(before);
                s.late -= 1;
            }
            pull
        }))
    }
    fn open_pull(&self, id: &ItemId, _: &str, _: &str, labels: &[String]) -> Result<u64, Trouble> {
        let number = 9;
        self.change("open pull".into(), |s| {
            s.opened.push(id.clone());
            s.opening_labels = labels.to_vec();
            let head = s.branch[id].clone();
            s.pulls.insert(
                id.clone(),
                Pull {
                    number,
                    head,
                    state: PullState::Open,
                    is_draft: false,
                },
            );
        })?;
        Ok(number)
    }
    fn tells(&self) -> bool {
        self.state().tells
    }
    fn tell(&self, _: &ItemId, told: &Told) -> Result<Delivery, Trouble> {
        self.call(|s| {
            if s.deaf {
                return Err(REFUSED);
            }
            s.told.push(told.clone());
            Ok(s.refusal.clone().map_or(Delivery::Delivered, Delivery::Refused))
        })
    }
    fn has_verdict(&self, _: &ItemId, head: &str) -> Result<bool, Trouble> {
        self.call(|s| {
            if s.mute {
                Err(REFUSED)
            } else {
                Ok(s.verdicts.contains_key(head))
            }
        })
    }
    fn write_verdict(&self, _: &ItemId, head: &str, text: &str, _: &[String]) -> Result<(), Trouble> {
        self.change(format!("verdict {head}"), |s| {
            s.verdicts.insert(head.into(), text.into());
        })
    }
    fn merge_requested(&self, _: &ItemId, head: &str) -> Result<bool, Trouble> {
        Ok(self.call(|s| s.merging.contains(head)))
    }
    fn request_merge(&self, _: &ItemId, Pull { head, .. }: &Pull) -> Result<(), Trouble> {
        self.change(format!("merge {head}"), |s| {
            s.merging.insert(head.clone());
        })
    }
    fn call_off(&self, id: &ItemId) -> Result<(), Trouble> {
        self.call(|s| {
            let asked = !s.merging.is_empty() && s.pulls.get(id).is_some_and(|pull| pull.state == PullState::Open);
            if asked && s.faster {
                s.pulls.get_mut(id).unwrap().state = PullState::Merged {
                    commit: "m".into(),
                    automatic: true,
                };
            } else if asked {
                s.merging.clear();
                s.changes.push("call off".into());
            }
        });
        Ok(())
    }
    fn hand_over(&self, _: &ItemId) -> Result<(), Trouble> {
        Ok(())
    }
    fn blocked(&self, _: &ItemId, _: &str) -> Result<Option<Blocked>, Trouble> {
        self.call(|s| {
            if s.mute {
                return Err(Trouble {
                    detail: "private response".into(),
                    ..REFUSED
                });
            }
            let blocked = s.blocked.pop();
            if let Some(Blocked::Draft(Draft::ChangesAsked, wish)) = &blocked {
                s.wishes.push(wish.clone());
            }
            Ok(blocked)
        })
    }
    fn wishes(&self, _: &ItemId) -> Result<Vec<String>, Trouble> {
        Ok(self.call(|s| s.wishes.clone()))
    }
    fn leaks(&self, _: &ItemId) -> Result<bool, Trouble> {
        Ok(self.call(|s| s.leaks))
    }
    fn has_comment(&self, _: &ItemId, mark: &str) -> Result<bool, Trouble> {
        let prefix = format!("{mark} ");
        Ok(self.call(|s| s.comments.iter().any(|c| c.starts_with(&prefix))))
    }
    fn comment(&self, _: &ItemId, mark: &str, text: &str) -> Result<(), Trouble> {
        if self.state().reject_comment {
            return Err(REFUSED);
        }
        self.change("comment".into(), |s| {
            s.reads_at_first_comment.get_or_insert(s.reads.len());
            s.comments.push(format!("{mark} {text}"));
        })
    }
}

impl Workshop for &World {
    fn clean(&self) {
        let mut state = self.state();
        if let Some(ledger) = &state.ledger {
            let looked = Reader::seen(ledger).unwrap().unwrap().as_secs() < 5;
            state.looked_before_cleaning = Some(looked && state.drafting == 0);
        }
    }
    fn ready(&self, agent: &str) -> bool {
        !self.state().resting.iter().any(|name| name == agent)
    }
    fn catch_up(&self, _: &ItemId, head: &str) -> Result<String, Failure> {
        Ok(self.call(|s| {
            let newer = s.moved > 0;
            s.moved = s.moved.saturating_sub(1);
            head.to_owned() + if newer { "+" } else { "" }
        }))
    }
    fn follow_up(&self, id: &ItemId, commit: &str, at: u64, now: u64) -> Result<(bool, bool), Trouble> {
        let dir = self.state().history.clone().unwrap();
        let repo = Repo::open(&dir, id.repo())?;
        repo.fetch(&Remote {
            url: dir.to_string_lossy().into_owned(),
            token: None,
            default_ref: None,
        })?;
        repo.follow_up(commit, at, now)
    }
    fn kept(&self, _: &ItemId, _: &str, _: u64) -> Result<(u32, u32), Trouble> {
        Ok(self.call(|_| (3, 10)))
    }
    fn held(&self, _: &ItemId, _: &Issue, _: &str) -> Result<Vec<String>, Failure> {
        self.call(|s| {
            s.hold_checks += 1;
            if s.hold_failed {
                return Err(Trouble {
                    what: Ours::Sandbox,
                    detail: HOLD_FAILURE.into(),
                }
                .into());
            }
            Ok(s.held.clone())
        })
    }
    fn unready(&self, _: &ItemId, _: &Issue, _: &str) -> Result<Option<String>, Failure> {
        Ok(self.call(|s| s.unready.clone()))
    }
    fn writers(&self, _: &ItemId) -> Result<Vec<String>, Trouble> {
        Ok(self.call(|s| s.wrote.clone()))
    }
    fn start_again(&self, _: &ItemId) -> Result<bool, Trouble> {
        self.call(|s| s.wrote.clear());
        Ok(true)
    }
    fn changes_workflows(&self, _: &ItemId, _: &str) -> Result<bool, Failure> {
        Ok(self.call(|s| s.held.iter().any(|file| file.starts_with(".github/workflows"))))
    }
    fn write(
        &self,
        _: &ItemId,
        issue: &Issue,
        writer: &str,
        findings: Option<&str>,
        budget: Option<u64>,
    ) -> Session<Change> {
        self.state().budgets.push(budget);
        self.state().drafting += 1;
        let before = self.state().drafting - 1;
        while self.state().drafts_held.is_some_and(|free| before >= free) {
            std::thread::yield_now();
        }
        let left = self.state().left_at_shutdown;
        if let Some(left) = left {
            self.stop.request();
            std::thread::sleep(left.min(self.stop.remaining()));
            if self.stop.remaining().is_zero() {
                return Session {
                    work: Some(work(writer, Role::Writer)),
                    wrote: false,
                    result: Err(ours(Ours::Interrupted)),
                };
            }
        }
        while self.waits() {
            std::thread::yield_now();
        }
        self.call(|s| {
            if let Some(failed) = s.failed_setup() {
                return failed;
            }
            s.drafts_of.push((issue.body.clone(), issue.issue_changed));
            s.heard.push(issue.wishes.len());
            let anew = issue.given_up.iter().map(|text| format!(" and {text}"));
            let anew: String = anew.collect();
            s.asked.push(format!("{writer} writes, told {findings:?}{anew}"));
            if let Some(mut failure) = s.writes.pop() {
                if failure.fault == Fault::Draft(Draft::Empty)
                    && let Some(before) = findings
                {
                    failure.detail.push_str(&format!("\n\n{before}"));
                }
                return Session {
                    work: Some(Work {
                        tokens: s.output.map(|output| shipru_core::Tokens {
                            input: 10,
                            output,
                            cached: 0,
                        }),
                        ..work(writer, Role::Writer)
                    }),
                    wrote: s.wrote_text,
                    result: Err(failure),
                };
            }
            s.drafts += 1;
            // A claim that nothing has to change leaves no commit, so git names no writer.
            if !s.already_done {
                s.wrote.push(writer.into());
            }
            Session {
                work: Some(work(writer, Role::Writer)),
                wrote: true,
                result: Ok(Change {
                    head: s.next_head.take().unwrap_or_else(|| format!("c{}", s.drafts)),
                    files: u32::from(!s.already_done),
                    added: 1,
                    removed: 0,
                    answers: String::new(),
                }),
            }
        })
    }
    fn check(&self, _: &ItemId, _: &str, _: &str) -> Result<(), Failure> {
        self.call(|s| s.checks.pop().unwrap_or(Ok(())))
    }
    fn review(&self, _: &ItemId, issue: &Issue, head: &str, reviewer: &str, _: Option<u64>) -> Session<Verdict> {
        self.call(|s| {
            if let Some(failed) = s.failed_setup() {
                return failed;
            }
            s.heard.push(issue.wishes.len());
            s.earlier.push(issue.heard.len());
            s.hold_checks_at_review = s.hold_checks;
            s.reviewed_pulls.push(issue.pull);
            s.asked.push(format!("{reviewer} reviews {head}"));
            s.offer = s.pushed.take().or(s.offer.take());
            Session {
                work: Some(work(reviewer, Role::Reviewer)),
                wrote: true,
                result: s.reviews.pop().unwrap_or(Ok(Verdict::Pass)),
            }
        })
    }
}

impl State {
    fn failed_setup<T>(&mut self) -> Option<Session<T>> {
        self.setup_failure.take().map(|failure| Session {
            work: None,
            wrote: false,
            result: Err(failure),
        })
    }
}

fn work(name: &str, role: Role) -> Work {
    Work {
        trace: None,
        ended: None,
        role,
        agent: shipru_core::Agent {
            name: name.into(),
            program: "fake".into(),
            model: "fake".into(),
            family: "fake".into(),
        },
        instructions: String::new(),
        took: Seconds(1),
        tokens: None,
        cost: Some(2),
        findings: None,
        notes: Vec::new(),
    }
}

fn agent(name: &str, family: &str) -> Agent {
    Agent {
        name: name.into(),
        family: family.into(),
        daily_cost: None,
        daily_tokens: None,
        public_only: false,
        not_for: vec![],
    }
}

fn families(agents: &[Agent]) -> BTreeMap<String, String> {
    let family = |agent: &Agent| (agent.name.clone(), agent.family.clone());
    agents.iter().map(family).collect()
}

fn settings() -> Settings {
    let agents = vec![agent("one", "red"), agent("two", "blue"), agent("three", "green")];
    Settings {
        repos: vec!["acme/app".into()],
        priority_labels: vec!["P0".into(), "P1".into()],
        families: families(&agents),
        writers: agents[..2].to_vec(),
        choice: None,
        reviewers: agents,
        review_by: ReviewBy::OtherFamily,
        second_review_one_in: None,
        unreviewed_labels: vec!["small".into()],
        label_command: None,
        unreviewed_writers: None,
        attempts: 2,
        review_rounds: 2,
        life_refusals: 4,
        life_sessions: 40,
        finished_a_day: None,
        pause_file: PathBuf::new(),
        land: vec!["acme/app".into()],
        parallel: 2,
        switches: None,
        reviews: 1,
    }
}

fn id() -> ItemId {
    "acme/app#1".parse().unwrap()
}

/// What a person is told while this runs, however slow the machine is.
fn heard(inbox: &tiny_http::Server, act: impl FnOnce()) -> Vec<String> {
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let read = |mut request: tiny_http::Request| {
                let text = std::io::read_to_string(request.as_reader()).unwrap();
                request.respond(tiny_http::Response::empty(200)).unwrap();
                text
            };
            inbox.incoming_requests().map(read).collect()
        });
        act();
        inbox.unblock();
        reader.join().unwrap()
    })
}

fn ours(what: Ours) -> Failure {
    Failure {
        fault: Fault::Ours(what),
        detail: "down".into(),
    }
}

struct Setup {
    dir: TempDir,
    world: World,
    settings: Settings,
    alerts: Option<String>,
}

impl Setup {
    fn new() -> Self {
        let world = World::default();
        let issue = Issue {
            title: "Fix it".into(),
            body: String::new(),
            labels: vec!["ready".into()],
            open: true,
            blocked: false,
            label: Some("1".into()),
            problem: None,
            offered: false,
            dependabot: false,
            linked: vec![],
            pull: None,
            wishes: vec![],
            given_up: vec![],
            issue_changed: false,
            answers: String::new(),
            heard: vec![],
        };
        world.state().issues.insert(id(), issue);
        Self {
            dir: tempfile::tempdir().unwrap(),
            world,
            settings: settings(),
            alerts: None,
        }
    }

    fn engine(&self) -> Engine<&World, &World> {
        let ledger = Ledger::open(&self.dir.path().join("shipru.db")).unwrap();
        Engine::new(
            ledger,
            &self.world,
            &self.world,
            self.settings.clone(),
            Alerts::new(self.alerts.clone()),
        )
    }

    /// Runs until the item needs something from outside, and then lets GitHub merge what it was asked to.
    fn drive(&self) {
        self.drive_item(&id());
    }

    fn until_reviewed(&self) {
        let engine = self.engine();
        engine.admit().unwrap();
        while !engine.waits_to_land(&id()).unwrap() {
            assert_eq!(engine.step(&id()).unwrap(), Next::Again);
        }
    }

    fn until_drafted(&self) {
        let engine = self.engine();
        engine.admit().unwrap();
        // The draft and its check.
        for _ in 0..2 {
            assert_eq!(engine.step(&id()).unwrap(), Next::Again);
        }
    }

    fn drive_item(&self, id: &ItemId) {
        let engine = self.engine();
        engine.admit().unwrap();
        for _ in 0..50 {
            match engine.step(id).unwrap() {
                Next::Again => {}
                Next::Finished => return,
                Next::Later => {
                    let mut state = self.world.state();
                    let head = state.pulls.get(id).map(|pull| pull.head.clone());
                    if !head.is_some_and(|head| state.merging.contains(&head)) {
                        return;
                    }
                    state.pulls.get_mut(id).unwrap().state = PullState::Merged {
                        commit: "m".into(),
                        automatic: !state.clicked,
                    };
                }
            }
        }
        panic!("it never settles");
    }

    fn old_work(&self) {
        let db = rusqlite::Connection::open(self.dir.path().join("shipru.db")).unwrap();
        db.execute_batch(
            "DROP TRIGGER entry_is_never_changed;
             UPDATE entry SET event = json_remove(event, '$.ended') WHERE kind = 'worked';",
        )
        .unwrap();
    }

    fn age(&self, id: &ItemId, hours: i64) {
        let db = rusqlite::Connection::open(self.dir.path().join("shipru.db")).unwrap();
        db.execute_batch("DROP TRIGGER IF EXISTS entry_is_never_changed")
            .unwrap();
        db.execute(
            "UPDATE entry SET at = at - ?1 WHERE item = ?2",
            (hours * 3_600_000, id.to_string()),
        )
        .unwrap();
    }

    fn item(&self) -> Item {
        self.item_at(&id())
    }

    fn item_at(&self, id: &ItemId) -> Item {
        Ledger::open(&self.dir.path().join("shipru.db"))
            .unwrap()
            .item(id)
            .unwrap()
            .unwrap()
    }

    fn merged_by(&self) -> MergedBy {
        let reader = Reader::open(&self.dir.path().join("shipru.db")).unwrap();
        let mut merges = reader
            .entries()
            .unwrap()
            .into_iter()
            .filter_map(|entry| match entry.event {
                Event::Merged { by, .. } => Some(by),
                _ => None,
            });
        merges.next().unwrap()
    }

    fn changes(&self) -> Vec<String> {
        self.world.state().changes.clone()
    }
}

#[test]
fn an_issue_names_a_pull_request_too_soon_or_loses_it_after_opening() {
    let setup = Setup::new();
    setup.drive();
    let number = setup.world.state().pulls[&id()].number;
    assert_eq!(setup.world.state().reviewed_pulls, [Some(number)]);
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let entries = reader.entries().unwrap();
    let opened = entries
        .iter()
        .position(|entry| matches!(entry.event, Event::Settled { pull: Some(_), .. }))
        .unwrap();
    for end in 1..=opened + 1 {
        let json = serde_json::to_value(Metrics::of(&entries[..end], 0, 0)).unwrap();
        let expected = (end > opened).then_some(number);
        assert_eq!(json["rounds"][0].get("pull"), Some(&serde_json::json!(expected)));
    }
}

#[test]
fn an_old_ledger_loses_the_pull_request_named_by_the_verdict_or_invents_one() {
    for tells in [false, true] {
        let setup = Setup::new();
        setup.world.state().tells = tells;
        setup.drive();
        let path = setup.dir.path().join("shipru.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "DROP TRIGGER entry_is_never_changed;
             UPDATE entry SET event = json_remove(event, '$.pull') WHERE kind = 'settled';",
        )
        .unwrap();
        drop(db);
        assert_eq!(setup.item().stage, Stage::Landed);
        let entries = Reader::open(&path).unwrap().entries().unwrap();
        assert_eq!(Metrics::of(&entries, 0, 0).rounds[0].pull, tells.then_some(9));
    }
}

#[test]
fn a_crash_does_something_twice_or_never() {
    let all = ["push c1", "open pull", "verdict c1", "merge c1"];
    for before in [true, false] {
        for calls in 0.. {
            let setup = Setup::new();
            setup.world.state().fuse = Some((calls, before));
            let crashed = catch_unwind(AssertUnwindSafe(|| setup.drive())).is_err();
            setup.world.state().fuse = None;
            setup.drive();

            assert_eq!(setup.item().stage, Stage::Landed, "crash at call {calls}");
            assert_eq!(setup.merged_by(), MergedBy::Shipru, "crash at call {calls}");
            let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
            let metrics = Metrics::of(&reader.entries().unwrap(), 0, 0);
            assert_eq!(
                metrics.rounds[0].pull,
                Some(9),
                "crash at call {calls}, before it: {before}"
            );
            let changes: Vec<_> = setup.changes().iter().map(|c| c.replace("c2", "c1")).collect();
            assert_eq!(changes, all, "crash at call {calls}, before it: {before}");
            if !crashed {
                assert!(calls > 15, "the fuse never burnt");
                break;
            }
        }
    }
}

fn offer(head: &str, label: &str) -> Offer {
    Offer {
        origin: None,
        issue: Issue {
            label: Some(label.into()),
            offered: true,
            ..Issue::default()
        },
        head: head.into(),
        base: "main".into(),
        base_change: None,
        off_default: false,
        follow: false,
        families: vec!["red".into(), "blue".into()],
        closes: vec!["issue 7".into()],
        files: vec![],
    }
}

#[test]
fn drafts_waiting_for_review_are_missing_or_mixed_with_offered_pull_requests() {
    let setup = Setup::new();
    let path = setup.dir.path().join("shipru.db");
    let mut ledger = Ledger::open(&path).unwrap();
    ledger
        .record(
            &"acme/app#2".parse().unwrap(),
            &Event::Offered {
                label: "1".into(),
                labels: vec![],
                head: "p1".into(),
                families: vec![],
                base: None,
                base_change: None,
                off_default: false,
                closes: vec![],
                files: vec![],
            },
        )
        .unwrap();
    drop(ledger);

    setup.world.state().resting = vec!["two".into(), "three".into()];
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Reviewing);
    let reader = Reader::open(&path).unwrap();
    let snapshot = || {
        let mut entries = reader.entries().unwrap();
        // Put a second between events: the offer is older, and publishing follows the check.
        for (second, entry) in (0..).zip(&mut entries) {
            entry.at = second * 1000;
        }
        let now = entries.last().unwrap().at + 60_000;
        (entries, now)
    };
    let (entries, now) = snapshot();
    let checked = entries
        .iter()
        .find(|entry| matches!(entry.event, Event::CheckPassed { .. }))
        .unwrap();
    let json = serde_json::to_value(shipru::metrics::Metrics::of(&entries, 0, now)).unwrap();
    assert_eq!(json["total"]["awaiting_review"], 1);
    assert_eq!(json["total"]["longest_review_wait_seconds"], (now - checked.at) / 1000);

    setup.world.state().resting.clear();
    setup.drive();
    let (entries, now) = snapshot();
    let json = serde_json::to_value(shipru::metrics::Metrics::of(&entries, 0, now)).unwrap();
    assert_eq!(json["total"]["awaiting_review"], 0);
    assert_eq!(json["total"]["longest_review_wait_seconds"], serde_json::Value::Null);
}

#[test]
fn a_pull_request_of_others_is_judged_by_its_own_kind_or_twice_or_changed() {
    for before in [true, false] {
        for calls in 0.. {
            let setup = Setup::new();
            setup.world.state().issues.clear();
            setup.world.state().offer = Some(offer("p1", "1"));
            setup.engine().admit().unwrap();
            // Its author pushed before anyone looked.
            setup.world.state().offer = Some(offer("p2", "1"));
            setup.world.state().fuse = Some((calls, before));
            let crashed = catch_unwind(AssertUnwindSafe(|| setup.drive())).is_err();
            setup.world.state().fuse = None;
            setup.drive();
            assert_eq!(setup.item().stage, Stage::Reviewed);
            let state = setup.world.state();
            assert_eq!(state.changes, ["comment"], "crash at call {calls}, before it: {before}");
            assert!(state.comments[0].contains("PASS at head p2"), "{:?}", state.comments);
            assert!(
                state.asked.iter().all(|asked| asked == "three reviews p2"),
                "{:?}",
                state.asked
            );
            if !crashed {
                break;
            }
        }
    }

    let setup = Setup::new();
    setup.world.state().issues.clear();
    setup.world.state().offer = Some(offer("p1", "1"));
    setup.world.state().reviews = vec![Ok(Verdict::Fail {
        findings: vec![Finding {
            file: "a".into(),
            line: 3,
            problem: "wrong".into(),
        }],
    })];
    setup.drive();
    // The label is still on, and in a draft or a fork only putting it on again asks for more.
    setup.world.state().offer = Some(offer("p2", "1"));
    setup.drive();
    assert_eq!(setup.world.state().comments.len(), 1);
    assert!(setup.world.state().comments[0].contains("FAIL at head p1**\n\na:3: wrong"));
    setup.world.state().offer = Some(offer("p2", "2"));
    // Its author pushes while the review runs, and in the next one says that the reviewer's family wrote it.
    setup.world.state().pushed = Some(offer("p3", "2"));
    setup.drive();
    assert_eq!(setup.world.state().comments.len(), 2);
    assert!(setup.world.state().comments[1].contains("PASS at head p3"));
    let mut fixed = offer("p3", "2");
    fixed.follow = true;
    for (head, comments) in [("p3", 2), ("p3b", 3)] {
        fixed.head = head.into();
        setup.world.state().offer = Some(fixed.clone());
        // Its author puts the label on again while the review runs, which asks for no second one.
        fixed.issue.label = Some(format!("{head} again"));
        setup.world.state().pushed = (head == "p3b").then(|| fixed.clone());
        setup.drive();
        setup.drive();
        assert_eq!(
            setup.world.state().comments.len(),
            comments,
            "new commits wait for nobody"
        );
    }
    let mut own = offer("p4", "3");
    setup.world.state().offer = Some(own.clone());
    own.families.push("green".into());
    setup.world.state().pushed = Some(own);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped, "nobody else may review it");
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let total = shipru::metrics::Metrics::of(&reader.entries().unwrap(), 0, 0).total;
    assert_eq!((total.reviewed, total.taken, total.faults.draft), (3, 0, 0));
}

#[test]
fn a_verdict_that_the_operators_program_never_gets_or_that_names_the_wrong_reviewer() {
    let told = |pull: u64, head: &str, passed, writers: &[&str]| {
        let writers: Vec<_> = writers.iter().map(ToString::to_string).collect();
        (pull, head.to_owned(), passed, "green".to_owned(), writers)
    };
    let got = |setup: &Setup| {
        let state = setup.world.state();
        let all = state.told.iter().cloned();
        all.map(|t| (t.pull, t.head, t.passed, t.reviewer, t.writers))
            .collect::<Vec<_>>()
    };
    let setup = Setup::new();
    setup.world.state().tells = true;
    setup.world.state().deaf = true;
    setup.drive();
    assert_eq!(
        setup.changes(),
        ["push c1", "open pull"],
        "nothing merges before it knows"
    );
    setup.world.state().deaf = false;
    // Its own check is there already, from before the operator had such a program.
    setup.world.state().verdicts.insert("c1".into(), String::new());
    setup.drive();
    assert_eq!(setup.changes(), ["push c1", "open pull", "merge c1"]);
    let mut own = told(9, "c1", true, &["red"]);
    own.3 = "blue".into();
    assert_eq!(got(&setup), [own]);

    // A person opens another pull request for the same commit.
    let mut setup = Setup::new();
    setup.world.state().tells = true;
    setup.settings.land = vec![];
    setup.drive();
    setup.world.state().pulls.get_mut(&id()).unwrap().number = 2;
    setup.settings.land = vec!["acme/app".into()];
    setup.drive();
    let pulls: Vec<_> = setup.world.state().told.iter().map(|told| told.pull).collect();
    assert_eq!(pulls, [9, 2]);

    // GitHub was asked to merge before the operator had such a program.
    let setup = Setup::new();
    let step = || assert_ne!(setup.engine().step(&id()).unwrap(), Next::Finished);
    setup.engine().admit().unwrap();
    while !setup.world.state().merging.contains("c1") {
        step();
    }
    setup.world.state().tells = true;
    setup.world.state().deaf = true;
    step();
    assert_eq!(setup.changes().last().unwrap(), "call off");
    setup.world.state().deaf = false;
    setup.drive();
    assert_eq!(setup.changes().last().unwrap(), "merge c1");
    assert_eq!(setup.item().stage, Stage::Landed);

    let mut setup = Setup::new();
    setup.world.state().tells = true;
    setup.settings.review_by = ReviewBy::Off;
    setup.drive();
    assert_eq!(setup.changes(), ["push c1", "open pull", "verdict c1", "merge c1"]);
    assert!(setup.world.state().told.is_empty(), "nobody reviewed it");

    let setup = Setup::new();
    setup.world.state().tells = true;
    setup.world.state().issues.clear();
    setup.world.state().offer = Some(Offer {
        issue: Issue {
            label: Some("1".into()),
            offered: true,
            ..Issue::default()
        },
        closes: vec![],
        ..offer("p1", "1")
    });
    setup.world.state().reviews = vec![Ok(Verdict::Fail {
        findings: vec![Finding {
            file: "a".into(),
            line: 3,
            problem: "wrong".into(),
        }],
    })];
    setup.drive();
    assert_eq!(got(&setup), [told(1, "p1", false, &["blue", "red"])]);
    assert_eq!(setup.world.state().told[0].text, "a:3: wrong");
    assert_eq!(
        setup.changes(),
        Vec::<String>::new(),
        "it takes the place of the comment"
    );
}

#[test]
fn a_verdict_refused_for_good_runs_the_program_once() {
    for (reason, shown) in [("No such check", "No such check"), ("", "The program gave no reason.")] {
        let setup = Setup::new();
        {
            let mut state = setup.world.state();
            state.issues.clear();
            state.offer = Some(offer("p1", "1"));
            state.tells = true;
            state.refusal = Some(reason.into());
            state.reject_comment = true;
        }
        setup.drive();
        let item = setup.item();
        assert_eq!(item.refusal("p1", 1), Some(reason));
        assert_eq!(item.pending, Some(shipru_core::Action::Comment));
        assert!(setup.world.state().comments.is_empty());
        setup.world.state().reject_comment = false;
        setup.drive();
        setup.drive();
        let state = setup.world.state();
        assert_eq!(state.told.len(), 1);
        assert_eq!(state.comments.len(), 1);
        for text in ["PASS at head p1", "could not be passed on", shown] {
            assert!(state.comments[0].contains(text));
        }
        assert_eq!(setup.item().stage, Stage::Reviewed);
    }
}

#[test]
fn a_new_review_of_the_same_commit_does_not_reuse_a_refusal() {
    let setup = Setup::new();
    {
        let mut state = setup.world.state();
        state.issues.clear();
        state.offer = Some(offer("p1", "1"));
        state.tells = true;
        state.refusal = Some("No such check".into());
    }
    setup.drive();
    assert!(setup.world.state().comments[0].contains("No such check"));

    setup.world.state().refusal = None;
    setup.world.state().offer = Some(offer("p1", "2"));
    setup.until_reviewed();
    setup.drive();
    assert_eq!(setup.item().told, Some(1));
    let state = setup.world.state();
    assert_eq!(state.told.len(), 2);
    assert_eq!(state.comments.len(), 1);
}

#[test]
fn a_refused_draft_of_our_own_stops_with_the_reason() {
    let setup = Setup::new();
    {
        let mut state = setup.world.state();
        state.tells = true;
        state.refusal = Some("No such check".into());
        state.leaks = true;
    }
    setup.drive();
    assert_eq!(setup.changes(), ["push c1", "open pull", "comment"]);
    assert!(setup.world.state().comments[0].contains("No such check"));
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        reader.entries().unwrap().last().unwrap().event,
        Event::Stopped {
            why: StopReason::VerdictRefused
        }
    ));
}

#[test]
fn retargeting_a_pull_request_charges_an_interrupted_review_to_the_item() {
    let setup = Setup::new();
    {
        let mut state = setup.world.state();
        state.issues.clear();
        state.offer = Some(offer("p1", "1"));
        let mut changed = offer("p1", "1");
        changed.base_change = Some("again".into());
        state.pushed = Some(changed);
        state.reviews.push(Err(ours(Ours::Interrupted)));
    }
    setup.drive();
    assert_eq!(setup.world.state().asked.len(), 2);
    assert_eq!(setup.item().sessions_ever, 1);
}

#[test]
fn a_corrected_base_branch_gets_its_review() {
    let setup = Setup::new();
    let mut wrong = offer("p1", "1");
    wrong.base = "release".into();
    wrong.off_default = true;
    setup.world.state().issues.clear();
    setup.world.state().offer = Some(wrong.clone());
    setup.drive();
    wrong.head = "another-head".into();
    wrong.follow = true;
    setup.world.state().offer = Some(wrong);
    setup.drive();
    assert_eq!(setup.item().base.as_deref(), Some("release"));
    assert!(setup.world.state().asked.is_empty());
    assert_eq!(setup.changes(), ["comment"]);
    assert!(setup.world.state().comments[0].contains("default branch"));

    let mut fixed = offer("p1", "1");
    fixed.base_change = Some("B1".into());
    setup.world.state().offer = Some(fixed.clone());
    // It changes away and back during the review; only the latest retargeting id is different.
    fixed.base_change = Some("B3".into());
    {
        let mut state = setup.world.state();
        state.pushed = Some(fixed);
        state.tells = true;
        state.refusal = Some("No such check".into());
        state.reviews = vec![Ok(Verdict::Fail {
            findings: vec![Finding {
                file: "a".into(),
                line: 3,
                problem: "stale finding".into(),
            }],
        })];
    }
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked, ["three reviews p1", "three reviews p1"]);
    assert_eq!(state.comments.len(), 2);
    assert!(state.comments[1].contains("PASS at head p1"));
    assert_eq!(setup.item().base_change.as_deref(), Some("B3"));
    drop(state);

    // A new review gets its own comment, even though the program still refuses this head.
    let mut again = offer("p1", "1");
    again.base_change = Some("B5".into());
    setup.world.state().offer = Some(again);
    setup.world.state().refusal = Some("Unknown writer".into());
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.told.len(), 2);
    assert_eq!(state.comments.len(), 3);
    assert!(state.comments[2].contains("Unknown writer"));
}

#[test]
fn a_crash_while_stopping_tells_the_author_twice_or_never() {
    for calls in 0.. {
        let mut setup = Setup::new();
        setup.settings.reviewers.clear();
        setup.world.state().fuse = Some((calls, false));
        let crashed = catch_unwind(AssertUnwindSafe(|| setup.drive())).is_err();
        setup.world.state().fuse = None;
        setup.drive();
        assert_eq!(setup.changes(), ["comment"], "crash at call {calls}");
        assert_eq!((setup.item().stage, setup.world.state().drafts), (Stage::Stopped, 0));
        if !crashed {
            break;
        }
    }
}

#[test]
fn an_issue_that_was_solved_already_is_drafted_until_it_stops() {
    for calls in 0.. {
        let setup = Setup::new();
        setup.world.state().already_done = true;
        // This label excuses a change that the project's check covers. No check covers this.
        let labels = vec!["small".into()];
        setup.world.state().issues.get_mut(&id()).unwrap().labels = labels;
        setup.world.state().fuse = Some((calls, false));
        let crashed = catch_unwind(AssertUnwindSafe(|| setup.drive())).is_err();
        setup.world.state().fuse = None;
        setup.drive();
        assert_eq!(setup.changes(), ["comment"], "crash at call {calls}");
        assert_eq!(setup.item().stage, Stage::AlreadyDone, "crash at call {calls}");
        let said = setup.world.state().comments[0].clone();
        assert!(said.contains("Reviewed and passed by"), "{said}");
        if !crashed {
            break;
        }
    }
}

#[test]
fn a_writer_that_says_there_is_nothing_to_do_is_believed() {
    let setup = Setup::new();
    setup.world.state().already_done = true;
    let missing = Finding {
        file: "a.rs".into(),
        line: 3,
        problem: "nothing retries".into(),
    };
    setup.world.state().reviews = vec![Ok(Verdict::Fail {
        findings: vec![missing],
    })];
    setup.drive();
    assert_eq!(
        setup.world.state().asked[1..3],
        ["two reviews c1", r#"two writes, told Some("a.rs:3: nothing retries")"#]
    );
}

#[test]
fn a_reviewer_judges_a_draft_by_words_its_writer_never_saw() {
    let setup = Setup::new();
    let point = "Keep the old files too.";
    for edit in 0..2 {
        let engine = setup.engine();
        engine.admit().unwrap();
        assert_eq!(engine.step(&id()).unwrap(), Next::Again);
        {
            let mut state = setup.world.state();
            let issue = state.issues.get_mut(&id()).unwrap();
            if edit == 0 {
                issue.body = point.into();
            } else {
                issue.title.push(' ');
            }
        }
        assert_eq!(engine.step(&id()).unwrap(), Next::Again);
        assert_eq!(engine.step(&id()).unwrap(), Next::Again);
        drop(engine);
        let item = setup.item();
        assert_eq!(item.stage, Stage::Ready);
        assert_eq!(
            (item.refusals_ever, item.turned_down.len(), item.failed_drafts),
            (0, 0, 0)
        );
    }
    setup.drive();
    let item = setup.item();
    assert_eq!((item.stage, item.sessions_ever), (Stage::Landed, 4));
    let state = setup.world.state();
    let again = "one writes, told Some(\"The issue's text changed while this was written. Go through all of it again \
                 and change what the draft still lacks.\")";
    assert_eq!(
        state.drafts_of,
        [(String::new(), false), (point.into(), true), (point.into(), true)]
    );
    assert_eq!(state.asked, ["one writes, told None", again, again, "two reviews c3"]);
}

#[test]
fn a_missed_attempt_forgets_that_the_issue_changed() {
    let setup = Setup::new();
    {
        let engine = setup.engine();
        engine.admit().unwrap();
        assert_eq!(engine.step(&id()).unwrap(), Next::Again);
        setup.world.state().issues.get_mut(&id()).unwrap().title.push(' ');
        setup.world.state().writes.push(Failure {
            fault: Fault::Draft(Draft::CheckFailed),
            detail: "missing answer".into(),
        });
    }
    setup.drive();
    assert!(!setup.item().issue_changed);
    assert_eq!(
        setup.world.state().drafts_of,
        [(String::new(), false), (String::new(), true), (String::new(), true)]
    );
}

#[test]
fn a_draft_from_before_the_digest_is_written_again() {
    let setup = Setup::new();
    {
        let engine = setup.engine();
        engine.admit().unwrap();
        assert_eq!(engine.step(&id()).unwrap(), Next::Again);
    }
    let db = rusqlite::Connection::open(setup.dir.path().join("shipru.db")).unwrap();
    db.execute_batch(
        "DROP TRIGGER entry_is_never_changed;
         UPDATE entry SET event = json_remove(event, '$.digest') WHERE kind = 'started';",
    )
    .unwrap();
    drop(db);
    setup.world.state().issues.get_mut(&id()).unwrap().title.push(' ');
    setup.drive();
    assert_eq!(setup.world.state().asked, ["one writes, told None", "two reviews c1"]);
}

#[test]
fn a_retry_opens_a_second_pull_request_or_forgets_the_findings() {
    let setup = Setup::new();
    let finding = Finding {
        file: "a.rs".into(),
        line: 3,
        problem: "off by one".into(),
    };
    setup.world.state().reviews = vec![Ok(Verdict::Fail {
        findings: vec![finding],
    })];
    setup.drive();
    assert_eq!(
        setup.changes(),
        ["push c1", "open pull", "push c2", "verdict c2", "merge c2"]
    );
    assert_eq!(
        setup.world.state().asked,
        [
            "one writes, told None",
            "two reviews c1",
            r#"one writes, told Some("a.rs:3: off by one")"#,
            "two reviews c2"
        ]
    );
}

#[test]
fn a_repair_by_another_family_leaves_nobody_to_review_it() {
    for (rests, writer) in [(None, "four"), (Some("four"), "one")] {
        let mut setup = Setup::new();
        setup.settings.writers = vec![agent("one", "red"), agent("two", "blue"), agent("four", "red")];
        setup.world.state().reviews = vec![fail("wrong")];
        setup.world.state().resting = rests.into_iter().map(Into::into).collect();
        setup.drive();
        let asked = setup.world.state().asked[2].clone();
        assert!(asked.starts_with(&format!("{writer} writes")), "{asked}");
    }
}

#[test]
fn a_repair_waits_for_ever_for_a_family_that_may_no_longer_write_it() {
    for excluded in [true, false] {
        let mut setup = Setup::new();
        setup.world.state().reviews = vec![fail("wrong")];
        setup.until_drafted();
        if excluded {
            setup.settings.writers[0].not_for = vec!["ready".into()];
        } else {
            setup.settings.writers.remove(0);
            setup.settings.reviewers.truncate(2);
        }
        assert_eq!(setup.engine().step(&id()).unwrap(), Next::Again);
        // Nobody could begin a new draft, so the old one stays.
        setup.world.state().resting = vec!["two".into(), "three".into()];
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Ready);
        assert_eq!(setup.world.state().wrote, ["one"]);

        setup.world.state().resting.remove(0);
        // Shipru stops just after it set the draft aside.
        assert_eq!(setup.engine().step(&id()).unwrap(), Next::Again);
        assert!(setup.world.state().wrote.is_empty());
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Landed);
        let state = setup.world.state();
        assert_eq!(state.wrote, ["two"]);
        assert_eq!(
            state.asked[2..],
            [r#"two writes, told Some("a:3: wrong")"#, "one reviews c2"]
        );
    }
}

#[test]
fn a_draft_is_lost_though_a_label_excuses_only_some_changes_from_the_review() {
    let mut setup = small_issue(&["two"]);
    setup.world.state().reviews = vec![fail("wrong")];
    setup.until_drafted();
    assert_eq!(setup.engine().step(&id()).unwrap(), Next::Again);
    setup.settings.writers[0].not_for = vec!["small".into()];
    setup.world.state().resting = vec!["one".into(), "three".into()];
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Ready);
    assert_eq!(setup.world.state().wrote, ["one"]);
}

#[test]
fn a_switch_for_an_hour_stops_an_issue_that_could_begin_anew_afterwards() {
    let mut setup = switched("{}");
    setup.world.state().reviews = vec![fail("wrong")];
    setup.until_drafted();
    assert_eq!(setup.engine().step(&id()).unwrap(), Next::Again);
    let switches = setup.settings.switches.as_mut().unwrap();
    for agents in [
        &mut setup.settings.writers,
        &mut setup.settings.reviewers,
        &mut switches.allowed.write,
        &mut switches.allowed.review,
    ] {
        agents.truncate(2);
        agents[0].not_for = vec!["ready".into()];
    }
    std::fs::write(&switches.file, r#"{"write": ["two"], "review": ["two"]}"#).unwrap();
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Ready);

    std::fs::write(setup.dir.path().join("switches.json"), "{}").unwrap();
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
    assert_eq!(setup.world.state().wrote, ["two"]);
}

#[test]
fn a_draft_is_lost_though_nobody_could_review_a_new_one() {
    let mut setup = Setup::new();
    setup.world.state().reviews = vec![fail("wrong")];
    setup.until_drafted();
    setup.settings.writers.remove(0);
    setup.settings.reviewers = setup.settings.writers.clone();
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped);
    assert_eq!(setup.world.state().wrote, ["one"]);
}

#[test]
fn another_family_repairs_what_nobody_can_read_then() {
    for spent in [false, true] {
        let mut setup = Setup::new();
        setup.world.state().reviews = vec![fail("wrong")];
        setup.until_drafted();
        setup.world.state().resting = vec!["one".into()];
        if spent {
            setup.settings.reviewers[2].daily_tokens = Some(0);
        } else {
            setup.world.state().resting.push("three".into());
        }
        setup.drive();
        assert_eq!(setup.world.state().wrote, ["one"]);
        assert_eq!(setup.item().stage, Stage::Ready);

        setup.settings.reviewers[2].daily_tokens = None;
        setup.world.state().resting.truncate(1);
        setup.drive();
        let state = setup.world.state();
        assert_eq!(state.wrote, ["one", "two"]);
        assert!(state.asked[3].starts_with("three reviews"), "{:?}", state.asked);
    }
}

#[test]
fn another_family_repairs_a_small_held_change_that_nobody_can_read_then() {
    let setup = small_issue(&["one", "two"]);
    setup.world.state().held = vec!["src/secret.rs".into()];
    setup.world.state().reviews = vec![fail("wrong")];
    setup.until_drafted();
    setup.world.state().resting = vec!["one".into(), "three".into()];
    setup.drive();
    assert_eq!(setup.world.state().wrote, ["one"]);
}

#[test]
fn a_held_change_whose_writer_nobody_knows_waits_for_ever_without_a_word() {
    let setup = Setup::new();
    {
        let mut state = setup.world.state();
        state.issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
        state.held = vec!["src/secret.rs".into()];
        state.wrote = vec!["gone".into()];
    }
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped);
    assert_eq!(setup.world.state().comments.len(), 1);
}

fn fail(problem: &str) -> Result<Verdict, Failure> {
    Ok(Verdict::Fail {
        findings: vec![Finding {
            file: "a".into(),
            line: 3,
            problem: problem.into(),
        }],
    })
}

#[test]
fn a_small_offer_is_refused_without_any_unreviewed_labels() {
    let mut setup = Setup::new();
    setup.settings.unreviewed_labels.clear();
    setup.world.state().issues.clear();
    let mut small = offer("p1", "1");
    small.issue.labels = vec!["small".into()];
    setup.world.state().offer = Some(small);
    setup.drive();
    assert_eq!(setup.world.state().asked.len(), 1);
}

#[test]
fn a_small_offer_gets_no_review_though_only_chosen_writers_are_excused() {
    let mut setup = Setup::new();
    setup.settings.unreviewed_writers = Some(vec!["one".into()]);
    setup.world.state().issues.clear();
    let mut small = offer("p1", "1");
    small.issue.labels = vec!["small".into()];
    setup.world.state().offer = Some(small);
    setup.drive();
    assert_eq!(setup.world.state().asked.len(), 1);
}

const HEAD: &str = "f7e65a46d5567b29098e11d1a3d2354f43985fb5";

fn sampled() -> Setup {
    let mut setup = Setup::new();
    setup.settings.second_review_one_in = std::num::NonZeroU64::new(1);
    setup.world.state().next_head = Some(HEAD.into());
    setup
}

#[test]
fn sampling_changes_unconfigured_reviews() {
    for (head, divisor, count) in [
        (HEAD, None, 1),
        (HEAD, Some(10), 1),
        (HEAD, Some(1), 2),
        ("abcdef", Some(1), 1),
        ("00000000000g", Some(1), 1),
        ("00000000000aff", Some(10), 2),
    ] {
        let mut setup = Setup::new();
        setup.settings.second_review_one_in = divisor.and_then(std::num::NonZeroU64::new);
        setup.world.state().next_head = Some(head.into());
        setup.drive();
        assert_eq!(setup.world.state().reviewed_pulls.len(), count);
    }
}

#[test]
fn a_sampled_change_lands_after_one_pass() {
    for refuses in [false, true] {
        let mut setup = sampled();
        setup.settings.reviewers.insert(2, agent("sibling", "blue"));
        if refuses {
            setup.world.state().reviews = vec![fail("wrong result"), Ok(Verdict::Pass)];
        }
        setup.drive();
        let state = setup.world.state();
        assert_eq!(
            state.asked[1..3],
            [format!("two reviews {HEAD}"), format!("three reviews {HEAD}")]
        );
        assert_eq!(state.earlier[..2], [0, 0]);
        if refuses {
            assert!(state.asked[3].contains("a:3: wrong result"));
            assert_eq!(setup.item().refusals_ever, 1);
        } else {
            assert_eq!(state.asked.len(), 3);
            assert_eq!(setup.item().review, Some(Review::By("three".into())));
        }
        assert_eq!(setup.item().stage, Stage::Landed);
    }
}

#[test]
fn an_unavailable_sample_stalls_a_pass() {
    for result in [
        None,
        Some(Err(ours(Ours::NoVerdict))),
        Some(Ok(Verdict::Fail { findings: vec![] })),
    ] {
        let setup = sampled();
        let ran = result.is_some();
        if let Some(result) = result {
            setup.world.state().reviews = vec![result, Ok(Verdict::Pass)];
        } else {
            setup.world.state().resting.push("three".into());
        }
        setup.drive();
        let item = setup.item();
        assert_eq!(item.stage, Stage::Landed);
        assert_eq!(item.review, Some(Review::By("two".into())));
        assert_eq!(item.passed_once, None);
        let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
        assert_eq!(
            reader.entries().unwrap().iter().any(|entry| matches!(
                &entry.event,
                Event::Failed { fault: Fault::Ours(Ours::NoVerdict), agent: Some(name), .. } if name == "three"
            )),
            ran
        );
    }

    let setup = sampled();
    setup.world.state().already_done = true;
    setup.drive();
    assert_eq!(setup.item().stage, Stage::AlreadyDone);
    assert_eq!(setup.world.state().reviewed_pulls.len(), 1);

    for held in [None, Some("held"), Some(".github/workflows/ci.yml")] {
        let setup = sampled();
        setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
        setup.world.state().held = held.into_iter().map(String::from).collect();
        setup.until_reviewed();
        assert_eq!(setup.world.state().reviewed_pulls.len(), usize::from(held.is_some()));
        let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
        let entries = reader.entries().unwrap();
        assert!(!entries.iter().any(|e| matches!(e.event, Event::PassedOnce { .. })));
    }
}

fn assert_sample_failure(setup: &Setup, what: Ours, who: Option<&str>) {
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let entries = reader.entries().unwrap();
    let mut last = entries.iter().rev().map(|entry| &entry.event);
    assert!(matches!(last.next(), Some(Event::Approved { by, .. }) if by == "two"));
    assert!(matches!(
        last.next(),
        Some(Event::Failed { fault, agent, .. }) if *fault == Fault::Ours(what) && agent.as_deref() == who
    ));
}

#[test]
fn a_failed_second_reviewer_is_called_again_on_the_next_sample() {
    let setup = sampled();
    setup.until_drafted();
    let engine = setup.engine();
    setup.world.state().reviews = vec![Err(ours(Ours::Credential)), Ok(Verdict::Pass)];
    for _ in 0..2 {
        assert_eq!(engine.step(&id()).unwrap(), Next::Again);
    }
    assert_sample_failure(&setup, Ours::Credential, Some("three"));

    let other = copy_issue(&setup, "acme/app#2", "another change");
    setup.world.state().next_head = Some("abcdef123456".into());
    engine.admit().unwrap();
    for _ in 0..4 {
        assert_eq!(engine.step(&other).unwrap(), Next::Again);
    }
    assert!(engine.waits_to_land(&other).unwrap());
    assert_eq!(setup.world.state().reviewed_pulls.len(), 3);
}

#[test]
fn a_failed_second_review_setup_does_not_rest_the_item() {
    let setup = sampled();
    setup.until_drafted();
    let engine = setup.engine();
    assert_eq!(engine.step(&id()).unwrap(), Next::Again);
    setup.world.state().setup_failure = Some(ours(Ours::Disk));
    assert_eq!(engine.step(&id()).unwrap(), Next::Later);
    assert_sample_failure(&setup, Ours::Disk, None);
}

#[test]
fn a_replayed_pass_is_reused_for_the_wrong_head() {
    for changed in [false, true] {
        let setup = sampled();
        setup.until_drafted();
        let old = setup.item();
        assert_eq!(old.passed_once, None);
        for (head, by) in [("other", "two"), (HEAD, " ")] {
            let wrong = Event::PassedOnce {
                head: head.into(),
                by: by.into(),
            };
            assert!(Item::after(Some(&old), &wrong, 0).is_err());
        }
        assert_eq!(setup.engine().step(&id()).unwrap(), Next::Again);
        assert_eq!(setup.item().passed_once.as_deref(), Some("two"));
        if changed {
            setup.world.state().blocked.push(Blocked::Behind);
            setup.world.state().moved = 1;
        }
        setup.drive();
        let next = if changed {
            format!("two reviews {HEAD}+")
        } else {
            format!("three reviews {HEAD}")
        };
        assert_eq!(setup.world.state().asked[1..], [format!("two reviews {HEAD}"), next]);
        assert_eq!(setup.item().stage, Stage::Landed);
    }
}

#[test]
fn a_ledger_error_counts_as_a_missing_second_verdict() {
    for kind in ["worked", "approved"] {
        let setup = sampled();
        setup.until_drafted();
        assert_eq!(setup.engine().step(&id()).unwrap(), Next::Again);
        let db = rusqlite::Connection::open(setup.dir.path().join("shipru.db")).unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER refuse_entry BEFORE INSERT ON entry WHEN NEW.kind = '{kind}'
             BEGIN SELECT raise(ABORT, 'write failed'); END;"
        ))
        .unwrap();
        setup.world.state().reviews = vec![Err(ours(Ours::NoVerdict))];
        assert!(setup.engine().step(&id()).is_err());
        let item = setup.item();
        assert_eq!(item.passed_once.as_deref(), Some("two"));
        assert!(item.no_verdict.is_empty());
    }
}

#[test]
fn an_interrupted_second_review_approves_the_change() {
    let setup = sampled();
    setup.until_drafted();
    setup.world.state().reviews = vec![Err(ours(Ours::Interrupted)), Ok(Verdict::Pass)];
    for _ in 0..2 {
        assert_eq!(setup.engine().step(&id()).unwrap(), Next::Again);
    }
    let item = setup.item();
    assert_eq!(item.stage, Stage::Reviewing);
    assert_eq!(item.passed_once.as_deref(), Some("two"));
    assert_eq!(item.sessions_ever, 2);
    setup.drive();
    assert_eq!(setup.item().review, Some(Review::By("three".into())));
}

fn sampled_offer() -> Setup {
    let setup = sampled();
    setup.world.state().issues.clear();
    let mut change = offer(HEAD, "1");
    change.families = vec!["red".into()];
    setup.world.state().offer = Some(change);
    setup
}

#[test]
fn an_invalid_package_in_a_linked_issue_gets_a_pass() {
    let setup = sampled_offer();
    setup.engine().admit().unwrap();
    assert_eq!(setup.engine().step(&id()).unwrap(), Next::Again);
    assert_eq!(setup.item().passed_once.as_deref(), Some("two"));
    setup.world.state().setup_failure = Some(Failure {
        fault: Fault::Issue(shipru_core::Issue::InvalidPackage(1)),
        detail: String::new(),
    });
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped);
}

#[test]
fn an_offer_gets_both_verdicts() {
    let setup = sampled_offer();
    setup.world.state().reviews = vec![fail("wrong result"), Ok(Verdict::Pass)];
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked.len(), 2);
    assert_eq!(state.comments.len(), 1);
    assert!(state.comments[0].contains("a:3: wrong result"));
}

#[test]
fn an_offer_needing_no_review_costs_one_or_cannot_be_asked_again() {
    let mut setup = Setup::new();
    setup.settings.label_command = Some(vec!["false".into()]);
    setup.world.state().issues.clear();
    let mut small = offer("p1", "1");
    small.issue.labels = vec!["small".into()];
    setup.world.state().offer = Some(small);
    setup.drive();
    setup.drive();
    {
        let state = setup.world.state();
        assert!(state.asked.is_empty());
        assert_eq!(state.comments.len(), 1);
        assert!(state.comments[0].contains("needs no review"));
        assert!(state.comments[0].contains("another complexity"));
    }

    let mut larger = offer("p1", "2");
    larger.issue.labels = vec!["large".into()];
    setup.world.state().offer = Some(larger);
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked.len(), 1);
    assert!(state.comments[1].contains("PASS at head p1"));
}

#[test]
fn a_change_that_can_not_pass_costs_a_review_or_nobody_hears_why() {
    for offered in [false, true] {
        let setup = Setup::new();
        if offered {
            setup.world.state().issues.clear();
            setup.world.state().offer = Some(offer("p1", "1"));
        }
        setup.world.state().unready = Some("It adds 301 lines.".into());
        setup.drive();
        let state = setup.world.state();
        assert!(
            !state.asked.iter().any(|asked| asked.contains("reviews")),
            "{:?}",
            state.asked
        );
        assert!(state.comments[0].contains("It adds 301 lines."), "{:?}", state.comments);
        assert_eq!(state.comments[0].contains("remove the label and add it again"), offered);
    }
}

#[test]
fn a_draft_that_reviews_turned_down_twice_is_paid_for_again_before_anyone_thought_it_through() {
    for calls in 0.. {
        let mut setup = Setup::new();
        setup.settings.attempts = 3;
        setup.world.state().reviews = vec![fail("c"), fail("b")];
        setup.world.state().fuse = Some((calls, true));
        let crashed = catch_unwind(AssertUnwindSafe(|| setup.drive())).is_err();
        setup.world.state().fuse = None;
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Stopped, "crash at call {calls}");
        if crashed {
            continue;
        }
        assert_eq!(setup.world.state().asked.len(), 4);
        assert!(setup.world.state().comments[0].contains("a:3: b\na:3: c"));

        // The next version hears of both, builds on nothing of theirs, and so everyone else may review it.
        setup.world.state().issues.get_mut(&id()).unwrap().title = "A simpler design".into();
        setup.world.state().issues.get_mut(&id()).unwrap().label = Some("2".into());
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Landed);
        assert_eq!(
            setup.world.state().asked[4..],
            ["one writes, told None and a:3: b and a:3: c", "two reviews c3"]
        );
        break;
    }
}

#[test]
fn a_new_round_builds_on_the_rejected_draft_because_its_author_was_faster_than_the_stop() {
    let faster = (0..60).filter(|&calls| {
        let mut setup = Setup::new();
        setup.settings.attempts = 3;
        setup.world.state().reviews = vec![fail("c"), fail("b")];
        setup.world.state().fuse = Some((calls, true));
        let crashed = catch_unwind(AssertUnwindSafe(|| setup.drive())).is_err();
        setup.world.state().fuse = None;
        // Both reviews were had, and it isn't stopped.
        if !crashed || setup.world.state().asked.len() < 4 || setup.item().stage != Stage::Ready {
            return false;
        }
        setup.world.state().issues.get_mut(&id()).unwrap().title = "A simpler design".into();
        setup.world.state().issues.get_mut(&id()).unwrap().label = Some("2".into());
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Landed);
        assert_eq!(setup.world.state().wrote, ["one"], "crash at call {calls}");
        true
    });
    assert!(faster.count() > 0);
}

#[test]
fn the_same_words_buy_another_round_after_two_refusals() {
    for before_stop in [true, false] {
        let setup = Setup::new();
        setup.world.state().reviews = vec![fail("c"), fail("b")];
        if before_stop {
            let engine = setup.engine();
            engine.admit().unwrap();
            while setup.world.state().asked.len() < 4 {
                assert_eq!(engine.step(&id()).unwrap(), Next::Again);
            }
        } else {
            setup.drive();
        }
        setup.world.state().issues.get_mut(&id()).unwrap().label = Some("2".into());
        setup.drive();
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Stopped);
        let state = setup.world.state();
        assert_eq!(state.asked.len(), 4);
        assert_eq!(state.comments.len(), if before_stop { 1 } else { 2 });
        assert!(state.comments.last().unwrap().contains("title or text"));
        assert!(state.comments.iter().all(|text| text.contains("once it has come off")));
    }
}

#[test]
fn a_third_design_starts_after_four_refusals() {
    let setup = Setup::new();
    for label in ["1", "2", "3"] {
        {
            let mut state = setup.world.state();
            let issue = state.issues.get_mut(&id()).unwrap();
            issue.label = Some(label.into());
            issue.body.push_str(label);
            state.reviews = vec![fail("c"), fail("b")];
        }
        setup.drive();
    }
    assert!(setup.item().used_up);
    let state = setup.world.state();
    assert_eq!(state.asked.len(), 8);
    assert_eq!(state.comments.len(), 2);
    assert!(state.comments[1].contains("4 refused reviews and 8 sessions"));
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let entries = reader.entries().unwrap();
    let metrics = shipru::metrics::Metrics::of(&entries, 0, entries.last().unwrap().at);
    let rounds = metrics.rounds;
    assert_eq!(rounds.len(), 2);
    assert_eq!(
        (rounds[0].refusals_ever, rounds[0].sessions_ever, rounds[0].used_up),
        (2, 4, false)
    );
    assert_eq!(
        (rounds[1].refusals_ever, rounds[1].sessions_ever, rounds[1].used_up),
        (4, 8, true)
    );
    assert_eq!(rounds[1].why, Some(StopReason::UsedUp));
}

fn copy_issue(setup: &Setup, name: &str, body: &str) -> ItemId {
    let mut state = setup.world.state();
    let mut issue = state.issues[&id()].clone();
    issue.body = body.into();
    issue.label = Some("new".into());
    let copy: ItemId = name.parse().unwrap();
    state.issues.insert(copy.clone(), issue);
    copy
}

#[test]
fn relabelling_a_copy_or_copying_it_again_buys_more_than_two_refusals() {
    let mut setup = Setup::new();
    setup.settings.life_refusals = 2;
    setup.world.state().reviews = vec![fail("b"), fail("c")];
    setup.drive();
    assert!(setup.item().used_up);

    setup.settings.review_rounds = 1;
    let child = copy_issue(&setup, "acme/issues#2:acme/app", "Parent: ACME/app#1");
    setup.world.state().reviews = vec![fail("d")];
    setup.drive_item(&child);
    assert!(!setup.item_at(&child).used_up);
    {
        let mut state = setup.world.state();
        let issue = state.issues.get_mut(&child).unwrap();
        issue.body = "Changed design".into();
        issue.label = Some("again".into());
        state.reviews = vec![fail("e")];
    }
    setup.drive_item(&child);
    assert!(setup.item_at(&child).used_up);
    let next = copy_issue(&setup, "acme/app#3", "Parent: acme/issues#2");
    setup.drive_item(&next);
    assert_eq!(setup.world.state().asked.len(), 8);

    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let entries = reader.entries().unwrap();
    let metrics = Metrics::of(&entries, 0, entries.last().unwrap().at);
    let latest = |id: &ItemId| metrics.rounds.iter().rev().find(|r| r.item == id.to_string()).unwrap();
    let round = latest(&child);
    assert_eq!(round.parent.as_deref(), Some("acme/app#1"));
    assert_eq!(
        (round.inherited_refusals, round.inherited_sessions, round.lineage_depth),
        (2, 4, 1)
    );
    assert_eq!((round.refusals_ever, round.sessions_ever), (4, 8));
    let json = serde_json::to_value(latest(&next)).unwrap();
    assert_eq!(json["why"], "used_up");
    assert_eq!(json["needs_person"], true);
    assert_eq!(json["lineage_depth"], 2);
    assert!(json["began"].is_null());
}

#[test]
fn a_copy_escapes_the_latest_used_up_stop_or_inherits_an_unrelated_one() {
    let mut setup = Setup::new();
    setup.settings.life_sessions = 1;
    setup.world.state().issues.get_mut(&id()).unwrap().body = "## Files\n`a`".into();
    setup.drive();
    setup.age(&id(), 24);
    let newer = copy_issue(&setup, "acme/app#2", "## Files\n`b`");
    setup.drive_item(&newer);
    let files = "~~~\nParent: invalid\n~~~\n## Files\n`a`\n`b:2`\n`a`";
    let copy = copy_issue(&setup, "acme/app#3", files);
    setup.drive_item(&copy);
    let item = setup.item_at(&copy);
    assert_eq!(item.lineage.unwrap().parent, Some(newer.to_string()));
    assert_eq!(item.sessions_ever, 2);
    for (name, body) in [
        ("acme/app#4", ""),
        ("acme/other#5", files),
        ("acme/app#6", "## Files\n`a`\n`x`\n`y`"),
        ("acme/app#7", "Parent: acme/app#99\n## Files\n`b`"),
        ("acme/app#8", "Parent: acme/app#8\n## Files\n`b`"),
    ] {
        let other = copy_issue(&setup, name, body);
        setup.drive_item(&other);
        assert_eq!(setup.item_at(&other).lineage.unwrap().parent, None, "{name}");
        setup.age(&other, 15 * 24);
    }
    for old in [id(), newer, copy] {
        setup.age(&old, 15 * 24);
    }
    let late = copy_issue(&setup, "acme/app#9", files);
    setup.drive_item(&late);
    assert_eq!(setup.item_at(&late).lineage.unwrap().parent, None);
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let entries = reader.entries().unwrap();
    let invalid = entries
        .iter()
        .filter(|e| matches!(e.event, Event::Lineage { invalid_parent, .. } if invalid_parent));
    assert_eq!(invalid.count(), 2);
}

#[test]
fn five_restarts_use_up_the_session_limit() {
    let mut setup = Setup::new();
    setup.settings.life_sessions = 1;
    for _ in 0..5 {
        setup.world.state().writes.push(ours(Ours::Interrupted));
        let engine = setup.engine();
        engine.admit().unwrap();
        engine.step(&id()).unwrap();
    }
    setup.old_work();
    let item = setup.item();
    assert_eq!((item.refusals_ever, item.sessions_ever), (0, 0));
    setup.drive();
    assert!(setup.item().used_up);
    assert_eq!(setup.world.state().asked.len(), 6);
}

#[test]
fn a_higher_round_limit_buys_a_third_opinion_on_the_same_commit() {
    let mut setup = Setup::new();
    setup.settings.review_rounds = 3;
    setup.world.state().issues.clear();
    for label in ["1", "2", "3"] {
        let mut request = offer("p1", label);
        request.families = vec!["other".into()];
        setup.world.state().offer = Some(request);
        setup.world.state().reviews = vec![fail("wrong")];
        setup.drive();
    }
    assert_eq!(setup.world.state().asked, ["one reviews p1", "two reviews p1"]);
    assert_eq!(setup.item().stage, Stage::Stopped);
}

#[test]
fn a_pull_request_that_was_turned_down_twice_is_reviewed_for_ever_or_a_wrong_finding_stands() {
    let mut setup = Setup::new();
    setup.settings.reviewers.push(agent("four", "yellow"));
    setup.world.state().issues.clear();
    let ask = |head: &str, label: &str, reviews: Vec<Result<Verdict, Failure>>| {
        let mut offer = offer(head, label);
        (offer.follow, offer.families) = (true, vec!["red".into()]);
        let before = {
            let mut state = setup.world.state();
            (state.offer, state.reviews) = (Some(offer), reviews);
            (state.asked.len(), state.comments.len())
        };
        setup.drive();
        let state = setup.world.state();
        (state.asked[before.0..].join(" "), state.comments[before.1..].join("\n"))
    };
    ask("p1", "1", vec![fail("b")]);
    let (_, told) = ask("p2", "1", vec![fail("c")]);
    assert!(told.contains("FAIL at head p2") && told.contains("First find what led to these faults"));
    // Another repair gets no answer, unless somebody asks for one.
    assert_eq!(ask("p3", "1", vec![]), (String::new(), String::new()));
    let (asked, told) = ask("p3", "2", vec![]);
    assert!(asked.is_empty() && told.contains("a:3: b\na:3: c"), "{asked} {told}");

    // Who doubts a finding asks again about the same commit, and somebody else judges.
    let (asked, _) = ask("p2", "3", vec![fail("c")]);
    assert_eq!(asked, "three reviews p2");
    let (asked, told) = ask("p2", "4", vec![]);
    assert!(
        asked.is_empty() && told.contains("no further review"),
        "a third reviewer was available"
    );
    setup.world.state().offer.as_mut().unwrap().base_change = Some("retargeted".into());
    setup.drive();
    assert_eq!(setup.world.state().asked.len(), 3);
    assert_eq!(setup.item().refusals_ever, 3);

    let setup = Setup::new();
    setup.world.state().issues.clear();
    for (head, label, review, asked) in [
        ("p1", "1", fail("b"), "two reviews p1"),
        ("p2", "1", fail("c"), "two reviews p2"),
        ("p2", "2", Ok(Verdict::Pass), "three reviews p2"),
        ("p3", "2", fail("d"), "two reviews p3"),
    ] {
        let mut offer = offer(head, label);
        (offer.follow, offer.families) = (true, vec!["red".into()]);
        setup.world.state().offer = Some(offer);
        setup.world.state().reviews = vec![review];
        setup.drive();
        assert_eq!(setup.world.state().asked.last().unwrap(), asked);
    }
    // Replay a ledger from before Worked said how the session ended.
    setup.old_work();
    let item = setup.item();
    assert_eq!(item.turned_down.len(), 1);
    assert_eq!((item.refusals_ever, item.sessions_ever), (3, 4));
}

#[test]
fn an_issue_whose_versions_all_fail_gets_one_new_pull_request_after_the_other() {
    let setup = Setup::new();
    setup.world.state().issues.clear();
    let give_up = |number: u32| {
        let mut ledger = Ledger::open(&setup.dir.path().join("shipru.db")).unwrap();
        for _ in 0..2 {
            let offered = Event::Offered {
                label: "1".into(),
                labels: vec![],
                head: "o1".into(),
                families: vec![],
                base: None,
                base_change: None,
                off_default: false,
                closes: vec!["issue 7".into()],
                files: vec![],
            };
            let failed = Event::Failed {
                fault: Fault::Draft(Draft::ReviewFindings),
                detail: "wrong".into(),
                agent: Some("two".into()),
            };
            let answered = Event::Answered {
                head: "o1".into(),
                label: None,
            };
            for event in [offered, failed, answered] {
                ledger
                    .record(&format!("acme/app#{number}").parse().unwrap(), &event)
                    .unwrap();
            }
        }
    };
    give_up(100);
    for (head, words) in [("p1", "a:3: b"), ("p2", "Reviews turned down more than one version")] {
        let mut offer = offer(head, head);
        offer.families = vec!["red".into()];
        setup.world.state().offer = Some(offer);
        setup.world.state().reviews = vec![fail("b")];
        setup.drive();
        assert!(setup.world.state().comments.last().unwrap().contains(words));
    }

    // The third one isn't even read.
    let asked = setup.world.state().asked.len();
    give_up(101);
    setup.world.state().offer = Some(offer("p3", "p3"));
    setup.drive();
    let state = setup.world.state();
    assert_eq!((setup.item().stage, state.asked.len()), (Stage::Stopped, asked));
}

fn offer_files(setup: &Setup, number: u64, head: &str, files: &[&str], families: &[&str]) -> ItemId {
    let id = format!("acme/app#{number}").parse::<ItemId>().unwrap();
    let mut offer = offer(head, head);
    offer.closes.clear();
    offer.files = files.iter().map(|file| (*file).into()).collect();
    offer.families = families.iter().map(|family| (*family).into()).collect();
    let mut state = setup.world.state();
    state.offer_id = Some(id.clone());
    state.offer = Some(offer);
    state.pulls.insert(
        id.clone(),
        Pull {
            number,
            head: head.into(),
            state: PullState::Open,
            is_draft: false,
        },
    );
    id
}

fn taken_over(setup: &Setup) -> ItemId {
    let pull = offer_files(setup, 9, "p1", &[], &["red"]);
    setup.world.state().offer.as_mut().unwrap().origin = Some(id());
    pull
}

#[test]
fn a_taken_over_pull_request_waits_forever_or_gets_two_answers() {
    for stage in [Stage::Stopped, Stage::Withdrawn, Stage::AlreadyDone] {
        let mut setup = Setup::new();
        setup.engine().admit().unwrap();
        match stage {
            Stage::Stopped => setup.settings.reviewers.clear(),
            Stage::Withdrawn => setup.world.state().issues.get_mut(&id()).unwrap().open = false,
            Stage::AlreadyDone => setup.world.state().already_done = true,
            _ => unreachable!(),
        }
        setup.drive();
        assert_eq!(setup.item().stage, stage);
        setup.settings.reviewers = settings().reviewers;
        let asked = setup.world.state().asked.len();
        let pull = taken_over(&setup);
        setup.drive_item(&pull);
        setup.drive_item(&pull);
        assert_eq!(setup.item().stage, stage);
        assert_eq!(setup.item_at(&pull).stage, Stage::Reviewed);
        let state = setup.world.state();
        assert_eq!(state.asked[asked..], ["two reviews p1"]);
        assert_eq!(
            state.comments.iter().filter(|c| c.contains("PASS at head p1")).count(),
            1
        );
    }
}

#[test]
fn an_unfinished_item_is_mistaken_for_a_taken_over_pull_request() {
    let setup = Setup::new();
    let pull = taken_over(&setup);
    setup.drive_item(&pull);
    setup.drive();
    setup.drive_item(&pull);
    assert_eq!(setup.item().stage, Stage::Landed);
    assert_eq!(setup.world.state().asked[1..], ["two reviews c1"]);
    let ledger = Ledger::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(ledger.item(&pull).unwrap().is_none());
}

#[test]
fn a_taken_over_offer_overwrites_the_issue_when_it_reopens() {
    let setup = Setup::new();
    setup.engine().admit().unwrap();
    setup.world.state().issues.get_mut(&id()).unwrap().open = false;
    setup.drive();
    let pull = taken_over(&setup);
    setup.engine().admit().unwrap();
    assert_eq!(setup.item_at(&pull).stage, Stage::Reviewing);
    assert_eq!(setup.item().stage, Stage::Withdrawn);

    setup.world.state().issues.get_mut(&id()).unwrap().open = true;
    assert_eq!(setup.engine().step(&pull).unwrap(), Next::Later);
    assert_eq!(setup.item().stage, Stage::Withdrawn);
    setup.engine().admit().unwrap();
    assert_eq!(setup.item().stage, Stage::Ready);
    assert_eq!(setup.item_at(&pull).stage, Stage::Reviewing);
    assert!(setup.world.state().asked.is_empty());
}

#[test]
fn a_relabelled_issue_gets_an_offer_review_before_admission() {
    let setup = Setup::new();
    setup.world.state().already_done = true;
    setup.drive();
    assert_eq!(setup.item().stage, Stage::AlreadyDone);
    let pull = taken_over(&setup);
    let engine = setup.engine();
    engine.admit().unwrap();
    let asked = {
        let mut state = setup.world.state();
        state.issues.get_mut(&id()).unwrap().label = Some("2".into());
        state.asked.len()
    };
    assert_eq!(engine.step(&pull).unwrap(), Next::Later);
    assert_eq!(setup.world.state().asked.len(), asked);
}

#[test]
fn an_unreadable_origin_is_mistaken_for_a_taken_over_pull_request() {
    let setup = Setup::new();
    setup.engine().admit().unwrap();
    setup.world.state().issues.get_mut(&id()).unwrap().open = false;
    setup.drive();
    let pull = taken_over(&setup);
    let engine = setup.engine();
    engine.admit().unwrap();
    setup.world.state().no_issue = true;

    assert_eq!(engine.step(&pull).unwrap(), Next::Later);
    assert!(setup.world.state().asked.is_empty());
}

fn two_rejected_offers() -> Setup {
    let setup = Setup::new();
    setup.world.state().issues.clear();
    for (number, head) in [(100, "a"), (101, "b")] {
        for round in 1..=2 {
            let id = offer_files(
                &setup,
                number,
                &format!("{head}{round}"),
                &["src/a.rs", "src/b.rs"],
                &["red"],
            );
            setup.world.state().reviews = vec![fail("wrong")];
            setup.drive_item(&id);
            assert_eq!(setup.item_at(&id).turned_down.len(), round);
            assert_eq!(setup.world.state().earlier.last(), Some(&(round - 1)));
        }
    }
    setup
}

#[test]
fn work_on_another_issue_is_taken_for_one_more_version_because_both_change_the_readme() {
    for (closes, verdicts) in [(vec!["issue 9".to_owned()], 1), (vec![], 0)] {
        let setup = Setup::new();
        setup.world.state().issues.clear();
        for (number, issue) in [(100, "issue 7"), (101, "issue 8")] {
            for round in 1..=2 {
                let id = offer_files(&setup, number, &format!("{number}-{round}"), &["README.md"], &["red"]);
                setup.world.state().offer.as_mut().unwrap().closes = vec![issue.into()];
                setup.world.state().reviews = vec![fail("wrong")];
                setup.drive_item(&id);
            }
        }
        let asked = setup.world.state().asked.len();
        let id = offer_files(&setup, 102, "c1", &["README.md", "src/a.rs"], &["red"]);
        setup.world.state().offer.as_mut().unwrap().closes = closes;
        setup.world.state().reviews = vec![Ok(Verdict::Pass)];
        setup.drive_item(&id);
        assert_eq!(setup.world.state().asked.len() - asked, verdicts);
        if verdicts == 1 {
            // At a new head with no closing issue, file matching applies again.
            offer_files(&setup, 102, "c2", &["README.md", "src/a.rs"], &["red"]);
            setup.world.state().reviews = vec![Ok(Verdict::Pass)];
            setup.drive_item(&id);
            assert_eq!(setup.item_at(&id).stage, Stage::Stopped);
            assert_eq!(setup.world.state().asked.len() - asked, verdicts);
        }
    }
}

#[test]
fn rejections_without_an_issue_use_up_the_versions_of_a_named_issue() {
    let setup = two_rejected_offers();
    let offer_version = |number, head: &str| {
        let id = offer_files(&setup, number, head, &["src/a.rs", "src/b.rs"], &["red"]);
        setup.world.state().offer.as_mut().unwrap().closes = vec!["issue 9".into()];
        setup.world.state().reviews = vec![fail("wrong")];
        setup.drive_item(&id);
        setup.item_at(&id)
    };
    for number in [102, 103] {
        for round in 1..=2 {
            let item = offer_version(number, &format!("{number}-{round}"));
            assert_eq!(item.turned_down.len(), round);
        }
    }
    let asked = setup.world.state().asked.len();
    assert_eq!(offer_version(104, "e1").stage, Stage::Stopped);
    assert_eq!(setup.world.state().asked.len(), asked);
}

#[test]
fn a_stopped_offer_stays_stopped_after_naming_an_issue_and_adding_the_label_again() {
    let setup = two_rejected_offers();
    let id = offer_files(&setup, 102, "c1", &["src/a.rs", "src/b.rs"], &["green"]);
    setup.drive_item(&id);
    assert_eq!(setup.item_at(&id).stage, Stage::Stopped);
    let asked = setup.world.state().asked.len();
    assert!(setup.world.state().comments.last().unwrap().contains("Closes #12"));
    setup.world.state().offer.as_mut().unwrap().closes = vec!["issue 12".into()];
    setup.world.state().offer.as_mut().unwrap().issue.label = Some("again".into());
    setup.world.state().reviews = vec![Ok(Verdict::Pass)];
    setup.drive_item(&id);
    assert_eq!(setup.item_at(&id).stage, Stage::Reviewed);
    assert_eq!(setup.world.state().asked.len(), asked + 1);
}

#[test]
fn the_same_files_without_a_closing_issue_get_fresh_rounds_in_every_pull_request() {
    let setup = two_rejected_offers();
    let asked = setup.world.state().asked.len();
    assert_eq!(asked, 4);
    let id = offer_files(&setup, 102, "c1", &["src/a.rs", "src/b.rs"], &["green"]);
    setup.drive_item(&id);
    assert_eq!(setup.item_at(&id).stage, Stage::Stopped);
    setup.world.state().offer.as_mut().unwrap().issue.label = Some("again".into());
    setup.drive_item(&id);
    setup.drive_item(&id);
    assert_eq!(setup.item_at(&id).stage, Stage::Stopped);
    let state = setup.world.state();
    assert_eq!(state.asked.len(), asked);
    for mark in ["stopped-c1", "stopped-again"] {
        let mut comments = state.comments.iter().filter(|text| text.starts_with(mark));
        let comment = comments.next().unwrap();
        assert!(comments.next().is_none());
        assert!(comment.contains("Reviews turned down more than one version"));
        assert!(comment.contains("Adding the review label again won't help"));
        assert!(comment.contains("smaller pull requests that change other files, or have a person merge it"));
    }
}

#[test]
fn sharing_fewer_than_half_of_its_files_stops_an_unrelated_offer() {
    for (files, stage) in [
        (&["src/a.rs", "src/c.rs"][..], Stage::Stopped),
        (&["src/a.rs", "src/c.rs", "src/d.rs"][..], Stage::Reviewed),
    ] {
        let setup = two_rejected_offers();
        let id = offer_files(&setup, 102, "c1", files, &["green"]);
        setup.drive_item(&id);
        assert_eq!(setup.item_at(&id).stage, stage);
    }
}

#[test]
fn a_merged_or_old_offer_uses_up_a_version() {
    for merged in [true, false] {
        let setup = two_rejected_offers();
        let rival = "acme/app#100".parse::<ItemId>().unwrap();
        if merged {
            let mut state = setup.world.state();
            let pull = state.pulls.get_mut(&rival).unwrap();
            pull.state = PullState::Merged {
                commit: "merged".into(),
                automatic: false,
            };
        } else {
            setup.age(&rival, 15 * 24);
        }
        let id = offer_files(&setup, 102, "c1", &["src/a.rs", "src/b.rs"], &["green"]);
        setup.drive_item(&id);
        assert_eq!(setup.item_at(&id).stage, Stage::Reviewed, "merged={merged}");
    }
}

#[test]
fn an_unknown_rival_merge_state_still_allows_a_review() {
    let setup = two_rejected_offers();
    let id = offer_files(&setup, 102, "c1", &["src/a.rs", "src/b.rs"], &["green"]);
    let asked = {
        let mut state = setup.world.state();
        state.pulls.remove(&"acme/app#100".parse::<ItemId>().unwrap());
        state.asked.len()
    };
    setup.drive_item(&id);
    assert_eq!(setup.item_at(&id).stage, Stage::Reviewing);
    assert_eq!(setup.world.state().asked.len(), asked);
    let ledger = Ledger::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(ledger.entries().unwrap().iter().any(|entry| {
        entry.id == id
            && matches!(
                &entry.event,
                Event::Failed {
                    fault: Fault::Ours(Ours::Refused),
                    ..
                }
            )
    }));
}

#[test]
fn a_fail_without_a_defect_costs_the_draft_an_attempt() {
    let setup = Setup::new();
    setup.world.state().reviews = vec![Ok(Verdict::Pass), Ok(Verdict::Fail { findings: vec![] })];
    setup.drive();
    assert_eq!(setup.world.state().asked[1..], ["two reviews c1", "three reviews c1"]);
    assert_eq!((setup.item().stage, setup.item().failed_drafts), (Stage::Landed, 0));
}

#[test]
fn a_refused_reviewer_never_gets_another_turn_while_the_other_is_at_its_limit() {
    let setup = Setup::new();
    setup.world.state().resting = vec!["three".into()];
    setup.world.state().reviews = vec![Err(ours(Ours::ContentRefused))];
    setup.drive();
    setup.age(&id(), 3);
    setup.drive();
    assert_eq!(setup.world.state().asked[1..], ["two reviews c1"]);
    assert_eq!(setup.item().stage, Stage::Reviewing);
    setup.age(&id(), 1);
    setup.drive();
    assert_eq!(setup.world.state().asked[1..], ["two reviews c1", "two reviews c1"]);
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_second_refusal_leaves_the_item_waiting_forever_for_the_other_reviewer() {
    let setup = Setup::new();
    setup.world.state().resting = vec!["three".into()];
    setup.world.state().reviews = vec![Err(ours(Ours::ContentRefused)); 2];
    setup.drive();
    setup.age(&id(), 4);
    setup.drive();
    setup.age(&id(), 23);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Reviewing);
    setup.age(&id(), 1);
    setup.drive();
    setup.drive();
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        reader.entries().unwrap().last().unwrap().event,
        Event::Stopped {
            why: StopReason::ContentRefused
        }
    ));
    let state = setup.world.state();
    assert_eq!(state.asked[1..], ["two reviews c1", "two reviews c1"]);
    assert_eq!(state.comments.len(), 1);
    assert!(state.comments[0].contains("router or provider refused the text"));
}

#[test]
fn a_single_refusal_stops_the_item_when_both_reviewers_reach_their_limits() {
    let setup = Setup::new();
    setup.world.state().resting = vec!["three".into()];
    setup.world.state().reviews = vec![Err(ours(Ours::ContentRefused))];
    setup.drive();
    setup.world.state().resting.push("two".into());
    setup.age(&id(), 24);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Reviewing);
    assert!(setup.world.state().comments.is_empty());
}

#[test]
fn a_wait_for_reviewers_at_their_limits_stops_the_item() {
    let setup = Setup::new();
    setup.world.state().resting = vec!["two".into(), "three".into()];
    setup.drive();
    setup.age(&id(), 48);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Reviewing);
    assert!(setup.world.state().comments.is_empty());
}

#[test]
fn the_only_reviewer_is_asked_for_ever_when_it_runs_out_of_time() {
    for what in [Ours::NoVerdict, Ours::OutOfTime] {
        let mut setup = Setup::new();
        setup.settings.reviewers.truncate(2);
        setup.world.state().reviews = vec![Err(ours(what)); 2];
        setup.drive();
        setup.age(&id(), 4);
        setup.drive();
        assert_eq!(
            setup.world.state().asked[1..],
            ["two reviews c1", "two reviews c1"],
            "{what:?}"
        );
        assert_eq!(setup.item().stage, Stage::Stopped);
        let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
        assert!(matches!(
            reader.entries().unwrap().last().unwrap().event,
            Event::Stopped {
                why: StopReason::NoVerdict
            }
        ));
        assert_eq!(setup.world.state().comments.len(), 1);
    }
}

#[test]
fn one_reviewers_own_refusal_ends_the_review() {
    let setup = Setup::new();
    setup.world.state().reviews = vec![Ok(Verdict::Pass), Err(ours(Ours::ContentRefused))];
    setup.drive();
    assert_eq!(setup.world.state().asked[1..], ["two reviews c1", "three reviews c1"]);
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_refused_text_is_offered_to_every_reviewer() {
    let mut setup = Setup::new();
    setup.settings.reviewers.push(agent("four", "yellow"));
    let mut failure = ours(Ours::ContentRefused);
    failure.detail = "private refusal text".into();
    setup.world.state().leaks = true;
    setup.world.state().reviews = vec![Err(failure); 2];
    setup.drive();
    assert_eq!(setup.world.state().asked[1..], ["two reviews c1", "three reviews c1"]);
    assert_eq!(setup.item().stage, Stage::Stopped);
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.comments.len(), 1);
    assert!(state.comments[0].contains("router or provider refused the text"));
    assert!(!state.comments[0].contains("private refusal text"));
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        reader.entries().unwrap().last().unwrap().event,
        Event::Stopped {
            why: StopReason::ContentRefused
        }
    ));
    assert_eq!(
        reader.last_failure(&id()).unwrap().as_deref(),
        Some(Ours::ContentRefused.words())
    );
    assert!(reader.entries().unwrap().iter().any(|entry| matches!(
        &entry.event,
        Event::Failed { fault: Fault::Ours(Ours::ContentRefused), detail, .. } if detail == "private refusal text"
    )));
}

#[test]
fn a_refusal_hides_the_last_reviewers_failure() {
    let setup = Setup::new();
    let failures = vec![Err(ours(Ours::NoVerdict)), Err(ours(Ours::ContentRefused))];
    setup.world.state().reviews = failures.clone();
    setup.drive();
    setup.age(&id(), 4);
    setup.world.state().reviews = failures;
    setup.drive();
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        reader.entries().unwrap().last().unwrap().event,
        Event::Stopped {
            why: StopReason::NoVerdict
        }
    ));
}

#[test]
fn a_reviewer_timeout_leaves_the_next_reviewer_waiting() {
    let setup = Setup::new();
    setup.world.state().reviews = vec![Ok(Verdict::Pass), Err(ours(Ours::OutOfTime))];
    setup.drive();
    assert_eq!(setup.world.state().asked[1..], ["two reviews c1", "three reviews c1"]);
    assert_eq!(setup.item().stage, Stage::Landed);
    assert_eq!(setup.merged_by(), MergedBy::Shipru);
}

#[test]
fn a_model_that_is_down_is_blamed_on_the_item() {
    let setup = Setup::new();
    setup.world.state().writes = vec![ours(Ours::Unreachable)];
    setup.drive();
    assert_eq!(
        setup.world.state().asked[..2],
        ["one writes, told None", "two writes, told None"]
    );
    assert_eq!((setup.item().stage, setup.item().failed_drafts), (Stage::Landed, 0));

    let setup = Setup::new();
    setup.world.state().writes = vec![ours(Ours::Credential), ours(Ours::Credential)];
    setup.drive();
    assert_eq!((setup.item().stage, setup.item().failed_drafts), (Stage::Drafting, 0));
}

#[test]
fn reopening_an_old_ledger_publishes_the_agents_diagnostics() {
    let setup = Setup::new();
    let mut failure = ours(Ours::ContentRefused);
    failure.detail = "the agent failed: 400\nprivate stderr".into();
    setup.world.state().writes = vec![failure; 2];
    {
        let engine = setup.engine();
        engine.admit().unwrap();
        engine.step(&id()).unwrap();
        engine.step(&id()).unwrap();
    }
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked.len(), 2);
    assert!(state.comments[0].contains("refused the text"));
    assert!(!state.comments[0].contains("private stderr"));
}

fn empty(why: &str) -> Failure {
    Failure {
        fault: Fault::Draft(Draft::Empty),
        detail: why.into(),
    }
}

#[test]
fn a_third_writer_starts_after_two_empty_drafts_or_either_answer_is_lost() {
    let mut setup = Setup::new();
    setup.settings.attempts = 4;
    setup.world.state().writes = vec![empty("needs access"), empty("missing package")];
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked.len(), 2);
    assert_eq!(state.comments.len(), 1);
    let comment = &state.comments[0];
    assert!(comment.contains("two writers in a row changed nothing and said why"));
    assert!(comment.contains("missing package") && comment.contains("needs access"));
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        reader.entries().unwrap().last().unwrap().event,
        Event::Stopped {
            why: StopReason::Unwritable
        }
    ));
}

#[test]
fn empty_drafts_separated_by_a_failed_check_stop_the_item() {
    let mut setup = Setup::new();
    setup.settings.attempts = 4;
    setup.world.state().writes.push(empty("needs access"));
    setup.world.state().checks.push(Err(Failure {
        fault: Fault::Draft(Draft::CheckFailed),
        detail: "red".into(),
    }));
    {
        let engine = setup.engine();
        engine.admit().unwrap();
        engine.step(&id()).unwrap();
        engine.step(&id()).unwrap();
    }
    setup.world.state().writes.push(empty("missing package"));
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn empty_drafts_still_count_after_labelling_again() {
    let mut setup = Setup::new();
    setup.settings.attempts = 4;
    setup.world.state().reviews.push(fail("missing test"));
    {
        let engine = setup.engine();
        engine.admit().unwrap();
        engine.step(&id()).unwrap();
    }
    setup.world.state().writes = vec![empty("needs access"); 2];
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped);
    assert_eq!(setup.item().failed_drafts, 3);
    setup.world.state().issues.get_mut(&id()).unwrap().label = Some("2".into());
    setup.world.state().writes.push(empty("missing package"));
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_third_draft_is_started_after_two_refusals_or_the_author_is_not_told_why() {
    let mut setup = Setup::new();
    setup.settings.attempts = 4;
    let mut failure = ours(Ours::ContentRefused);
    let words = "é".repeat(200);
    failure.detail = format!("{words}too long");
    setup.world.state().writes = vec![failure; 3];
    setup.drive();
    setup.drive();
    let item = setup.item();
    assert_eq!((item.stage, item.failed_drafts), (Stage::Stopped, 2));
    let state = setup.world.state();
    assert_eq!(state.asked.len(), 2);
    assert!(state.asked.iter().all(|asked| !asked.contains(&words)));
    assert_eq!(state.comments.len(), 1);
    let comment = &state.comments[0];
    assert!(comment.contains(&words) && !comment.contains("too long"));
    assert!(comment.contains("correct the rule") && comment.contains("once it has come off"));
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        reader.entries().unwrap().last().unwrap().event,
        Event::Stopped {
            why: StopReason::ContentRefused
        }
    ));
}

#[test]
fn the_only_allowed_draft_is_refused_but_the_issue_is_blamed() {
    let mut setup = Setup::new();
    setup.settings.attempts = 1;
    let mut failure = ours(Ours::ContentRefused);
    failure.detail = "the request is too long".into();
    setup.world.state().writes = vec![failure];
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked.len(), 1);
    assert_eq!(state.comments.len(), 1);
    let comment = &state.comments[0];
    assert!(comment.contains("router or provider refused the text"));
    assert!(comment.contains("> the request is too long"));
    assert!(comment.contains("correct the rule") && comment.contains("label"));
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        reader.entries().unwrap().last().unwrap().event,
        Event::Stopped {
            why: StopReason::ContentRefused
        }
    ));
}

#[test]
fn a_failed_package_install_is_charged_to_the_writer_or_lost() {
    let setup = Setup::new();
    setup.world.state().setup_failure = Some(ours(Ours::BrokenBase));
    setup.drive();
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let entries = reader.entries().unwrap();
    let Event::Failed { fault, agent, .. } = &entries.last().unwrap().event else {
        panic!("missing setup failure")
    };
    assert_eq!((*fault, agent.as_ref()), (Fault::Ours(Ours::BrokenBase), None));
    assert!(setup.world.state().asked.is_empty());
    assert_eq!((setup.item().failed_drafts, setup.item().sessions_ever), (0, 0));
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_build_that_fills_the_disk_is_paid_for_again_and_again() {
    let setup = Setup::new();
    setup.world.state().writes = vec![ours(Ours::Disk); 9];
    setup.drive();
    assert_eq!((setup.item().stage, setup.item().failed_drafts), (Stage::Stopped, 2));
    assert_eq!(setup.item().sessions_ever, 0);
    assert!(setup.world.state().asked[1].ends_with("because down. Build less.\")"));
}

#[test]
fn an_empty_account_costs_the_issue_a_try_or_needs_a_person_after_the_top_up() {
    let setup = Setup::new();
    setup.world.state().writes = vec![ours(Ours::Unpaid), ours(Ours::Unpaid)];
    setup.drive();
    assert_eq!((setup.item().stage, setup.item().failed_drafts), (Stage::Drafting, 0));
    assert_eq!(setup.item().sessions_ever, 0);
    // The next look comes by itself, after at most an hour.
    setup.drive();
    assert_eq!((setup.item().stage, setup.item().failed_drafts), (Stage::Landed, 0));
}

#[test]
fn a_model_reviews_its_own_lines_in_somebody_elses_draft() {
    let mut setup = Setup::new();
    // Only these two may review, so a second draft by the other one would leave nobody who wrote none of it.
    setup.settings.reviewers.truncate(2);
    let finding = Finding {
        file: "a.rs".into(),
        line: 3,
        problem: "off by one".into(),
    };
    setup.world.state().reviews = vec![Ok(Verdict::Fail {
        findings: vec![finding],
    })];
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked[2], r#"one writes, told Some("a.rs:3: off by one")"#);
    assert_eq!(state.asked[3], "two reviews c2");
}

#[test]
fn an_issue_stops_for_an_unknown_former_writer_although_anyone_may_review_it() {
    let setup = Setup::new();
    setup.world.state().wrote = vec!["gone".into()];
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped, "nobody can say who may review that");

    let mut setup = Setup::new();
    setup.settings.review_by = ReviewBy::Any;
    setup.world.state().wrote = vec!["gone".into()];
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);

    let setup = Setup::new();
    setup.world.state().wrote = vec!["gone".into()];
    setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
}

fn stopped_issue() -> Setup {
    let mut setup = Setup::new();
    setup.settings.reviewers.clear();
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped);
    setup
}

#[test]
fn taking_the_label_off_a_stopped_issue_counts_as_a_withdrawal() {
    let setup = stopped_issue();
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let counts = || {
        let total = Metrics::of(&reader.entries().unwrap(), 0, 0).total;
        (total.stopped, total.withdrawn)
    };
    assert_eq!(counts(), (1, 0));
    setup.drive();
    assert_eq!(setup.world.state().issues[&id()].label, None);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped);
    assert_eq!(counts(), (1, 0));

    {
        let mut state = setup.world.state();
        let issue = state.issues.get_mut(&id()).unwrap();
        issue.body = "A smaller change".into();
        issue.label = Some("2".into());
        issue.labels.push("ready".into());
    }
    setup.engine().admit().unwrap();
    assert_eq!(setup.item().stage, Stage::Ready);
    assert_eq!(setup.item().label, "2");
}

#[test]
fn a_failed_label_removal_is_forgotten_or_holds_up_the_next_issue() {
    let setup = stopped_issue();
    let other = copy_issue(&setup, "acme/app#2", "Another change");
    setup.world.state().fail_end_request = true;
    setup.engine().admit().unwrap();
    assert_eq!(setup.world.state().issues[&id()].label.as_deref(), Some("1"));
    assert_eq!(setup.item_at(&other).stage, Stage::Ready);
    setup.engine().admit().unwrap();
    assert_eq!(setup.world.state().issues[&id()].label, None);
}

#[test]
fn a_stopped_linear_issue_is_told_to_wait_for_a_label_that_stays_on() {
    let mut setup = Setup::new();
    setup.settings.reviewers.clear();
    let linear = copy_issue(&setup, "linear.app/eng#1:acme/app", "A change");
    setup.drive_item(&linear);
    setup.engine().admit().unwrap();
    let state = setup.world.state();
    assert!(state.issues[&linear].label.is_some());
    assert!(state.comments[0].contains("remove the label and add it again"));
}

#[test]
fn an_item_is_drafted_for_ever() {
    let setup = Setup::new();
    let broken = || {
        Err(Failure {
            fault: Fault::Draft(Draft::CheckFailed),
            detail: "test_add failed".into(),
        })
    };
    setup.world.state().checks = vec![broken(), broken()];
    setup.drive();
    assert_eq!((setup.item().stage, setup.world.state().drafts), (Stage::Stopped, 2));
    assert!(setup.world.state().comments[0].contains("test_add failed"));

    setup.world.state().issues.get_mut(&id()).unwrap().label = Some("2".into());
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed, "labelling it again did nothing");
}

#[test]
fn an_issue_shows_private_code_to_people_who_may_not_see_it() {
    let setup = Setup::new();
    let failure = |fault| Failure {
        fault: Fault::Draft(fault),
        detail: "fn secret".into(),
    };
    setup.world.state().leaks = true;
    setup.world.state().checks = vec![Err(failure(Draft::CheckFailed)), Err(failure(Draft::CheckFailed))];
    setup.drive();
    let said = setup.world.state().comments[0].clone();
    assert!(
        said.contains("every draft failed") && !said.contains("fn secret") && !said.contains("acme/app"),
        "{said}"
    );

    let setup = Setup::new();
    setup.world.state().leaks = true;
    setup.world.state().held = vec!["src/secret.rs".into()];
    setup.drive();
    let said = setup.world.state().comments[0].clone();
    assert!(
        said.contains("only a person may merge it.") && !said.contains("secret"),
        "{said}"
    );
}

#[test]
fn a_merge_by_a_person_is_lost_when_the_label_is_put_on_again() {
    let mut setup = Setup::new();
    setup.settings.land = vec![];
    let engine = setup.engine();
    engine.admit().unwrap();
    while engine.step(&id()).unwrap() == Next::Again {}
    setup.world.state().issues.get_mut(&id()).unwrap().label = Some("2".into());
    assert_eq!(engine.step(&id()).unwrap(), Next::Again);
    // The merge closes the issue, so no listing has it any more.
    setup.world.state().issues.get_mut(&id()).unwrap().open = false;
    setup.world.state().pulls.get_mut(&id()).unwrap().state = PullState::Merged {
        commit: "m".into(),
        automatic: false,
    };
    assert_eq!(engine.step(&id()).unwrap(), Next::Finished);
    drop(engine);
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_merge_that_was_faster_than_its_end_is_never_recorded() {
    // The label is new, the settings no longer let it merge, or a person asks for changes: each calls the merge off.
    for end in ["label", "settings", "asked"] {
        let mut setup = Setup::new();
        let engine = setup.engine();
        engine.admit().unwrap();
        while engine.step(&id()).unwrap() == Next::Again {}
        drop(engine);
        setup.world.state().faster = true;
        match end {
            "label" => setup.world.state().issues.get_mut(&id()).unwrap().label = Some("2".into()),
            "settings" => setup.settings.land = vec![],
            _ => setup.world.state().blocked = vec![Blocked::Draft(Draft::ChangesAsked, "no".into())],
        }
        setup.drive();
        let item = setup.item();
        assert_eq!(item.stage, Stage::Landed, "{end}");
        assert_eq!(setup.world.state().drafts, 1, "{end}");
    }
}

#[test]
fn a_review_takes_back_what_a_person_asked_for() {
    let mut setup = Setup::new();
    setup.settings.attempts = 3;
    let failure = Verdict::Fail {
        findings: vec![Finding {
            file: "a.rs".into(),
            line: 3,
            problem: "it was right before".into(),
        }],
    };
    setup.world.state().reviews = vec![Ok(failure), Ok(Verdict::Pass)];
    setup.until_reviewed();
    setup.world.state().blocked = vec![Blocked::Draft(Draft::ChangesAsked, "no".into())];
    setup.drive();
    assert_eq!(setup.world.state().heard, [0, 0, 1, 1, 1, 1]);
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_draft_blamed_for_what_the_newest_code_has_mended() {
    let setup = Setup::new();
    setup.world.state().moved = 1;
    setup.world.state().checks = vec![Err(Failure {
        fault: Fault::Draft(Draft::CheckFailed),
        detail: "red".into(),
    })];
    setup.drive();
    let state = setup.world.state();
    assert_eq!((state.drafts, &state.changes[0][..]), (1, "push c1+"));
}

#[test]
fn a_change_someone_else_pushed_lands_unreviewed() {
    let setup = Setup::new();
    let engine = setup.engine();
    engine.admit().unwrap();
    while engine.step(&id()).unwrap() == Next::Again {}
    drop(engine);
    setup.world.state().pulls.get_mut(&id()).unwrap().head = "theirs".into();
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Stopped);
    assert!(setup.world.state().comments[0].contains("someone else"));
}

#[test]
fn work_goes_on_after_the_issue_was_closed() {
    let setup = Setup::new();
    let engine = setup.engine();
    engine.admit().unwrap();
    engine.step(&id()).unwrap();
    drop(engine);
    setup.world.state().issues.get_mut(&id()).unwrap().open = false;
    setup.drive();
    assert_eq!((setup.item().stage, setup.changes().len()), (Stage::Withdrawn, 0));
}

#[test]
fn a_change_that_a_person_wants_written_again_only_waits_to_be_merged() {
    let mut setup = Setup::new();
    setup.settings.land = vec![];
    setup.drive();
    assert_eq!((setup.item().stage, setup.world.state().drafts), (Stage::Landing, 1));
    setup.world.state().issues.get_mut(&id()).unwrap().label = Some("2".into());
    setup.drive();
    setup.drive();
    assert_eq!((setup.item().stage, setup.world.state().drafts), (Stage::Landing, 2));
}

#[test]
fn an_issue_that_was_opened_again_waits_for_ever() {
    let setup = Setup::new();
    let engine = setup.engine();
    let open = |open| setup.world.state().issues.get_mut(&id()).unwrap().open = open;
    engine.admit().unwrap();
    open(false);
    assert_eq!(engine.step(&id()).unwrap(), Next::Finished);
    open(true);
    drop(engine);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn shipru_merges_when_a_person_should() {
    let mut setup = Setup::new();
    setup.settings.land = vec!["acme/other".into()];
    setup.drive();
    assert_eq!(setup.changes(), ["push c1", "open pull", "verdict c1"]);
    assert_eq!(setup.item().stage, Stage::Landing);
    assert!(setup.item().waits_for_person);
}

#[test]
fn a_failed_lookup_clears_a_hold_or_each_poll_records_it_again() {
    let setup = Setup::new();
    setup.until_reviewed();
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let waits = || {
        let entries = reader.entries().unwrap();
        let json = serde_json::to_value(shipru::metrics::Metrics::of(&entries, 0, 0)).unwrap();
        json["rounds"][0]["waits_for_person"].as_bool().unwrap()
    };
    assert!(!waits());
    setup.world.state().held = vec!["So a person merges it.".into()];
    setup.drive();
    setup.drive();
    assert!(waits());
    // A second poll that read the old state tries to append the same transition.
    let entries = reader.entries().unwrap();
    let transition = entries
        .iter()
        .find(|e| matches!(e.event, Event::MergeWait { .. }))
        .unwrap();
    Ledger::open(&setup.dir.path().join("shipru.db"))
        .unwrap()
        .record(&id(), &transition.event)
        .unwrap();
    setup.world.state().held.clear();
    setup.world.state().hold_failed = true;
    setup.drive();
    assert!(waits());
    setup.world.state().hold_failed = false;
    setup.world.state().blocked.push(Blocked::Pending);
    assert_eq!(setup.engine().step(&id()).unwrap(), Next::Later);
    assert!(!waits());
    let transitions: Vec<_> = reader
        .entries()
        .unwrap()
        .into_iter()
        .filter_map(|entry| match entry.event {
            Event::MergeWait { head, waits_for_person } => Some((head, waits_for_person)),
            _ => None,
        })
        .collect();
    assert_eq!(transitions, [("c1".into(), true), ("c1".into(), false)]);
}

#[test]
fn many_items_at_once_get_mixed_up() {
    let setup = Setup::new();
    let issue = setup.world.state().issues[&id()].clone();
    for number in 2..=20 {
        setup
            .world
            .state()
            .issues
            .insert(format!("acme/app#{number}").parse().unwrap(), issue.clone());
    }
    let engine = setup.engine();
    let stop = &setup.world.stop;
    std::thread::scope(|scope| {
        scope.spawn(|| engine.run(stop).unwrap());
        while setup.world.state().merging.len() < 20 {
            std::thread::yield_now();
        }
        stop.request();
    });
    drop(engine);
    let ledger = Ledger::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert_eq!(ledger.verify().unwrap()[&Stage::Landing], 20);
    assert_eq!(setup.changes().len(), 80);
}

#[test]
fn a_change_that_can_never_merge_waits_forever() {
    let setup = Setup::new();
    setup.world.state().blocked = vec![Blocked::Draft(Draft::CheckFailed, "lint failed".into())];
    setup.drive();
    let state = setup.world.state();
    assert!(
        state.asked.contains(&r#"one writes, told Some("lint failed")"#.into()),
        "{:?}",
        state.asked
    );
    assert_eq!(state.merging.iter().next_back().unwrap(), "c2");
}

#[test]
fn a_review_by_a_sibling_looks_like_an_independent_one() {
    for (family, said) in [("red", "the same family"), ("blue", "another family")] {
        let mut setup = Setup::new();
        setup.settings.review_by = ReviewBy::Any;
        setup.settings.reviewers = vec![agent("two", family)];
        setup.settings.writers.truncate(1);
        setup.settings.families.insert("two".into(), family.into());
        setup.drive();
        let state = setup.world.state();
        assert!(state.verdicts["c1"].contains(said), "{:?}", state.verdicts);
    }
}

#[test]
fn what_an_agent_wrote_stops_once_it_has_no_role_any_more() {
    let mut setup = Setup::new();
    setup.until_drafted();
    setup.settings.writers.remove(0);
    setup.settings.reviewers.remove(0);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
    assert!(setup.world.state().asked.contains(&"two reviews c1".into()));
}

#[test]
fn a_person_who_pushed_first_is_overruled_or_waited_for_for_ever() {
    let setup = Setup::new();
    setup.world.state().overtaken = true;
    setup.drive();
    assert_eq!(setup.changes(), ["comment"]);
    assert_eq!(setup.item().stage, Stage::Stopped);
}

#[test]
fn what_someone_else_pushes_or_nobody_wants_merges_because_we_had_asked() {
    for change in ["closed", "pushed", "held", "reworded", "level", "red", "behind"] {
        let mut setup = Setup::new();
        let engine = setup.engine();
        engine.admit().unwrap();
        while engine.step(&id()).unwrap() == Next::Again {}
        drop(engine);
        match change {
            "closed" => setup.world.state().issues.get_mut(&id()).unwrap().open = false,
            "pushed" => setup.world.state().pulls.get_mut(&id()).unwrap().head = "theirs".into(),
            "held" => setup.world.state().held = vec!["migrations/1".into()],
            "reworded" => {
                let mut state = setup.world.state();
                state.issues.get_mut(&id()).unwrap().problem = Some(shipru_core::Issue::ChangedAfterLabel);
            }
            "red" => setup.world.state().blocked = vec![Blocked::Draft(Draft::CheckFailed, "red".into())],
            "behind" => setup.world.state().blocked = vec![Blocked::Behind],
            _ => setup.settings.land.clear(),
        }
        // Nothing that fails on the way may keep the merge we asked for.
        let silent = setup.world.state().blocked.is_empty();
        setup.world.state().mute = silent;
        drop(setup.engine().step(&id()));
        assert_eq!(setup.changes()[4], "call off", "{change}");
        assert!(setup.world.state().merging.is_empty());
    }
}

#[test]
fn a_push_that_github_shows_late_looks_like_someone_elses() {
    let setup = Setup::new();
    let mut state = setup.world.state();
    state.issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
    state.blocked = vec![Blocked::Draft(Draft::Conflict, "it moved".into())];
    // Once while it is published, and once when it should land.
    state.late = 2;
    drop(state);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landing);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
    assert!(setup.world.state().comments.is_empty());
}

#[test]
fn a_person_who_stops_a_merge_is_overruled() {
    let setup = Setup::new();
    setup.until_reviewed();
    setup.world.state().blocked = vec![Blocked::TakenOver];
    setup.drive();
    assert_eq!(setup.changes(), ["push c1", "open pull", "verdict c1", "comment"]);
    assert_eq!(setup.item().stage, Stage::Stopped);
}

#[test]
fn an_agent_that_works_past_its_daily_limit() {
    let mut setup = Setup::new();
    // Each session in these tests costs 2, so after one there is not enough for another.
    setup.settings.writers[0].daily_cost = Some(3);
    setup.settings.writers[1].daily_cost = Some(3);
    setup.settings.attempts = 9;
    setup.world.state().checks = vec![
        Err(Failure {
            fault: Fault::Draft(Draft::CheckFailed),
            detail: "red".into(),
        });
        9
    ];
    setup.drive();
    let asked = setup.world.state().asked.clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(
        asked[0].starts_with("one writes") && asked[1].starts_with("two writes"),
        "{asked:?}"
    );
}

fn shutdown_during_draft(drain: Duration, left: Duration) -> Setup {
    let mut setup = Setup::new();
    setup.settings.parallel = 1;
    setup.world.stop = Shutdown::new(drain);
    let mut state = setup.world.state();
    state.left_at_shutdown = Some(left);
    let issue = state.issues[&id()].clone();
    state.issues.insert("acme/app#2".parse().unwrap(), issue);
    drop(state);
    setup.engine().run(&setup.world.stop).unwrap();
    assert_eq!(setup.world.state().budgets.len(), 1);
    setup
}

#[test]
fn shutdown_loses_a_finished_draft_or_starts_another() {
    let setup = shutdown_during_draft(Duration::from_secs(60), Duration::from_millis(10));
    assert_eq!(setup.item().head.as_deref(), Some("c1"));
    assert_eq!(setup.item().stage, Stage::Checking);
    assert_eq!(setup.item().sessions_ever, 1);
}

fn assert_interrupted(setup: &Setup) {
    assert_eq!(setup.item().sessions_ever, 0);
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let entries = reader.entries().unwrap();
    assert!(entries.iter().any(|entry| matches!(entry.event, Event::Worked(_))));
    assert!(entries.iter().any(|entry| matches!(
        entry.event,
        Event::Failed {
            fault: Fault::Ours(Ours::Interrupted),
            ..
        }
    )));
}

#[test]
fn shutdown_leaves_a_draft_running_past_the_deadline() {
    assert_interrupted(&shutdown_during_draft(
        Duration::from_millis(20),
        Duration::from_secs(1),
    ));
}

#[test]
fn shutdown_waits_even_with_zero_minutes() {
    assert_interrupted(&shutdown_during_draft(Duration::ZERO, Duration::ZERO));
}

#[test]
fn sessions_at_the_same_time_that_are_each_given_all_the_money() {
    let mut setup = Setup::new();
    for writer in &mut setup.settings.writers {
        writer.daily_cost = Some(100);
    }
    let mut state = setup.world.state();
    state.together = 2;
    let issue = state.issues[&id()].clone();
    state.issues.insert("acme/app#2".parse().unwrap(), issue);
    drop(state);
    let engine = setup.engine();
    let stop = &setup.world.stop;
    std::thread::scope(|scope| {
        scope.spawn(|| engine.run(stop).unwrap());
        while setup.world.state().merging.len() < 2 {
            std::thread::yield_now();
        }
        stop.request();
    });
    assert_eq!(setup.world.state().budgets, [Some(50), Some(50)]);
}

#[test]
fn a_shipru_that_cannot_see_its_issues_looks_healthy() {
    let setup = Setup::new();
    let seen = || {
        Reader::seen(&setup.dir.path().join("shipru.db"))
            .unwrap()
            .unwrap()
            .as_secs()
    };
    let engine = setup.engine();
    setup.world.state().dark = true;
    engine.admit().unwrap();
    assert!(seen() > 1000);
    engine.step(&id()).unwrap();
    assert_eq!(setup.world.state().drafts, 1, "what it does see waits for the rest");
    setup.world.state().dark = false;
    engine.admit().unwrap();
    assert!(seen() < 5);
}

#[test]
fn a_shipru_that_cleans_its_disk_first_looks_dead_to_whoever_started_it() {
    let setup = Setup::new();
    setup.world.state().ledger = Some(setup.dir.path().join("shipru.db"));
    let engine = setup.engine();
    let stop = &setup.world.stop;
    let cleaned = || setup.world.state().looked_before_cleaning;
    std::thread::scope(|scope| {
        scope.spawn(|| engine.run(stop).unwrap());
        while cleaned().is_none() {
            std::thread::yield_now();
        }
        stop.request();
    });
    assert_eq!(cleaned(), Some(true));
}

#[test]
fn a_shipru_that_is_told_to_stop_at_its_start_still_looks_around_and_cleans() {
    let setup = Setup::new();
    let ledger = setup.dir.path().join("shipru.db");
    setup.world.state().ledger = Some(ledger.clone());
    let engine = setup.engine();
    setup.world.stop.request();
    engine.run(&setup.world.stop).unwrap();
    assert!(Reader::seen(&ledger).unwrap().unwrap().as_secs() > 1000);
    assert!(Reader::open(&ledger).unwrap().unfinished().unwrap().is_empty());
    assert_eq!(setup.world.state().looked_before_cleaning, None);
}

#[test]
fn a_shipru_that_is_busy_with_a_slow_draft_looks_stuck() {
    let setup = Setup::new();
    // Its writer goes on until there are two.
    setup.world.state().together = 2;
    let engine = setup.engine();
    let stop = &setup.world.stop;
    std::thread::scope(|scope| {
        scope.spawn(|| engine.run(stop).unwrap());
        while setup.world.state().budgets.is_empty() {
            std::thread::yield_now();
        }
        let ledger = setup.dir.path().join("shipru.db");
        let healthy = || Reader::seen(&ledger).unwrap().unwrap().as_secs() < 5;
        let healthy = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            healthy()
        });
        stop.request();
        setup.world.state().together = 0;
        assert!(healthy);
    });
}

#[test]
fn a_review_that_others_asked_for_waits_until_a_draft_ends() {
    let setup = Setup::new();
    let mut state = setup.world.state();
    let issue = state.issues.remove(&id()).unwrap();
    for other in ["acme/app#2", "acme/app#3"] {
        state.issues.insert(other.parse().unwrap(), issue.clone());
    }
    // Both writers go on until there are three.
    state.together = 3;
    drop(state);
    let engine = setup.engine();
    let stop = &setup.world.stop;
    std::thread::scope(|scope| {
        scope.spawn(|| engine.run(stop).unwrap());
        while setup.world.state().budgets.len() < 2 {
            std::thread::yield_now();
        }
        setup.world.state().offer = Some(Offer {
            issue: Issue { offered: true, ..issue },
            families: vec!["red".into()],
            closes: vec![],
            ..offer("p1", "1")
        });
        engine.admit().unwrap();
        let answered = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !setup.world.state().comments.is_empty()
        });
        stop.request();
        setup.world.state().together = 0;
        assert!(answered);
    });
}

#[test]
fn a_draft_with_time_to_spare_goes_before_the_review_that_somebody_waits_for() {
    let mut setup = Setup::new();
    (setup.settings.parallel, setup.settings.reviews) = (1, 0);
    let mut ledger = Ledger::open(&setup.dir.path().join("shipru.db")).unwrap();
    let draft: ItemId = "acme/app#2".parse().unwrap();
    for event in [
        Event::Admitted {
            label: "1".into(),
            labels: vec!["P0".into()],
        },
        Event::Started {
            writer: "one".into(),
            wishes: 0,
            digest: None,
            anew: false,
        },
    ] {
        ledger.record(&draft, &event).unwrap();
    }
    drop(ledger);
    let issue = setup.world.state().issues.remove(&id()).unwrap();
    setup.world.state().offer = Some(offer("p1", "1"));
    setup.world.state().issues.insert(draft, issue);
    let (engine, stop) = (setup.engine(), &setup.world.stop);
    engine.admit().unwrap();
    std::thread::scope(|scope| {
        let run = scope.spawn(|| engine.run(stop));
        while !run.is_finished() && setup.world.state().opened.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.request();
        run.join().unwrap().unwrap();
    });
    assert_eq!(setup.world.state().changes[0], "comment");
}

#[test]
fn a_change_to_the_rules_that_merges_by_itself_or_waits_without_a_word() {
    for lands in [true, false] {
        let mut setup = Setup::new();
        if !lands {
            setup.settings.land.clear();
        }
        setup.world.state().held = vec![".github/ci.yml".into()];
        setup.drive();
        setup.drive();
        let state = setup.world.state();
        assert!(state.merging.is_empty());
        assert_eq!(state.comments.len(), 1, "{:?}", state.comments);
        assert!(state.comments[0].contains(".github/ci.yml"));
    }
}

#[test]
fn a_workflow_that_runs_before_anyone_reviewed_it() {
    let mut setup = Setup::new();
    // Not even a label that excuses other changes.
    setup.settings.unreviewed_labels = vec!["easy".into()];
    setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["easy".into()];
    setup.world.state().held = vec![".github/workflows/ci.yml".into()];
    let finding = Finding {
        file: ".github/workflows/ci.yml".into(),
        line: 1,
        problem: "it prints a secret".into(),
    };
    setup.world.state().reviews = vec![Ok(Verdict::Fail {
        findings: vec![finding],
    })];
    setup.drive();
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked.iter().filter(|asked| asked.contains("reviews")).count(), 2);
    assert_eq!(state.changes, ["push c2", "open pull", "verdict c2", "comment"]);
}

#[test]
fn an_item_of_a_former_repository_is_worked_on() {
    let setup = Setup::new();
    let former: ItemId = "acme/old#1".parse().unwrap();
    let mut ledger = Ledger::open(&setup.dir.path().join("shipru.db")).unwrap();
    let labelled = Event::Admitted {
        label: "1".into(),
        labels: vec![],
    };
    ledger.record(&former, &labelled).unwrap();
    drop(ledger);

    let (engine, stop) = (setup.engine(), &setup.world.stop);
    std::thread::scope(|scope| {
        // The outside world doesn't know the former item and panics if asked.
        let run = scope.spawn(|| engine.run(stop));
        while !run.is_finished() && setup.world.state().merging.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.request();
        run.join().unwrap().unwrap();
    });
}

#[test]
fn a_change_in_conflict_costs_a_review() {
    let setup = Setup::new();
    setup.world.state().blocked = vec![Blocked::Draft(Draft::Conflict, "it moved".into())];
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.asked.len(), 3);
    assert_eq!(state.asked[2], "two reviews c2");
}

#[test]
fn a_change_is_reviewed_before_it_takes_in_the_newest_code() {
    let setup = Setup::new();
    setup.world.state().blocked = vec![Blocked::Behind];
    setup.world.state().moved = 1;
    setup.drive();
    assert_eq!(setup.world.state().asked[1..], ["two reviews c1+"]);
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_failed_check_lookup_puts_githubs_reply_in_the_ledger() {
    let setup = Setup::new();
    setup.world.state().mute = true;
    setup.drive();
    assert_eq!(setup.world.state().asked.len(), 1);
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        &reader.entries().unwrap().last().unwrap().event,
        Event::Failed { fault: Fault::Ours(Ours::Refused), detail, .. }
            if detail.contains("Engine::blocked") && !detail.contains("private response")
    ));
}

#[test]
fn a_pull_already_converted_to_draft_starts_no_stage_work() {
    let setup = Setup::new();
    setup.world.state().blocked = vec![Blocked::Pending];
    setup.drive();
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    for stage in [Stage::Reviewing, Stage::Landing] {
        let item = setup.item();
        assert_eq!(item.stage, stage);
        assert_eq!(item.head.as_deref(), Some("c1"));
        setup.world.state().pulls.get_mut(&id()).unwrap().is_draft = true;
        let entries = reader.entries().unwrap().len();
        let changes = setup.changes();
        let asked = setup.world.state().asked.len();
        for _ in 0..2 {
            assert_eq!(setup.engine().step(&id()).unwrap(), Next::Later);
            assert_eq!(reader.entries().unwrap().len(), entries);
            assert_eq!(setup.changes(), changes);
            assert_eq!(setup.world.state().asked.len(), asked);
        }
        setup.world.state().pulls.get_mut(&id()).unwrap().is_draft = false;
        if stage == Stage::Reviewing {
            setup.until_reviewed();
        }
    }
    setup.drive();
    assert_eq!(setup.changes(), ["push c1", "open pull", "verdict c1", "merge c1"]);
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn unfinished_checks_cost_a_review_or_call_off_a_merge() {
    let setup = Setup::new();
    setup.world.state().blocked = vec![Blocked::Pending];
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Reviewing);
    assert_eq!(setup.world.state().asked.len(), 1);

    setup.until_reviewed();
    setup.world.state().blocked = vec![Blocked::Pending; 2];
    let engine = setup.engine();
    assert_eq!(engine.step(&id()).unwrap(), Next::Later);
    assert_eq!(engine.step(&id()).unwrap(), Next::Later);
    assert_eq!(setup.changes(), ["push c1", "open pull", "verdict c1", "merge c1"]);
}

#[test]
fn a_repository_that_wants_the_newest_code_waits_for_ever_or_gets_code_nobody_reviewed() {
    let setup = Setup::new();
    setup.until_reviewed();
    setup.world.state().blocked = vec![Blocked::Behind];
    setup.world.state().moved = 1;
    setup.drive();
    let state = setup.world.state();
    assert_eq!(
        state.changes,
        [
            "push c1",
            "open pull",
            "verdict c1",
            "push c1+",
            "verdict c1+",
            "merge c1+"
        ]
    );
    assert_eq!(state.asked.len(), 3, "{:?}", state.asked);
    drop(state);
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_change_that_never_catches_up_is_reviewed_for_ever() {
    let setup = Setup::new();
    setup.world.state().blocked = vec![Blocked::Behind; 20];
    setup.world.state().moved = 20;
    setup.drive();
    assert_eq!(setup.world.state().asked.len(), 1);
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        reader.entries().unwrap().last().unwrap().event,
        Event::Stopped {
            why: StopReason::Outpaced
        }
    ));
}

#[test]
fn a_merge_by_a_person_counts_as_unaided() {
    let by = |setup: Setup| {
        setup.drive();
        assert!(!setup.item().waits_for_person);
        setup.merged_by()
    };
    assert_eq!(by(Setup::new()), MergedBy::Shipru);

    let clicked = Setup::new();
    clicked.world.state().clicked = true;
    assert_eq!(by(clicked), MergedBy::Person);

    // It was held, and a person put it in GitHub's queue.
    let held = Setup::new();
    held.world.state().held = vec!["a.lock".into()];
    held.drive();
    held.world.state().pulls.get_mut(&id()).unwrap().state = PullState::Merged {
        commit: "m".into(),
        automatic: true,
    };
    assert_eq!(by(held), MergedBy::Person);
}

#[test]
fn a_person_who_is_needed_hears_nothing_or_hears_it_all_the_time() {
    let inbox = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let mut setup = Setup::new();
    setup.alerts = Some(format!("http://{}", inbox.server_addr()));
    let told = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut told = vec![];
            for mut request in inbox.incoming_requests() {
                let alert: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
                told.push(format!("{} {}", alert["kind"], alert["about"]).replace('"', ""));
                // It refuses one alert, which then has to come again.
                let status = if told.len() == 2 { 500 } else { 200 };
                request.respond(tiny_http::Response::empty(status)).unwrap();
            }
            told
        });
        // One session that ends too soon happens. A refused sign-in never passes by itself.
        setup.world.state().writes = vec![ours(Ours::Credential), ours(Ours::AgentStopped)];
        setup.drive();
        let alerts = Alerts::new(setup.alerts.clone());
        for _ in 0..9 {
            alerts.fault(Ours::AgentStopped, "one");
            alerts.stopped("o/r#1", StopReason::NoAgent);
        }
        inbox.unblock();
        reader.join().unwrap()
    });
    assert_eq!(
        told,
        [
            "fault_credential two",
            "stopped_no_agent o/r#1",
            "stopped_no_agent o/r#1",
            "fault_agent_stopped one"
        ]
    );
}

#[test]
fn a_shipru_that_finishes_too_little_says_nothing_or_calls_an_empty_queue_a_fault() {
    let inbox = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let mut setup = Setup::new();
    setup.alerts = Some(format!("http://{}", inbox.server_addr()));
    setup.settings.finished_a_day = Some(1);
    setup.settings.pause_file = setup.dir.path().join("paused");
    let told = |setup: &Setup, days: u32| {
        let now = SystemTime::now() + Duration::from_secs(24 * 60 * 60) * days;
        !heard(&inbox, || setup.engine().keeps_up(now).unwrap()).is_empty()
    };
    assert!(!told(&setup, 2), "the queue is empty");
    setup.engine().admit().unwrap();
    assert!(!told(&setup, 0), "it was labelled just now");
    assert!(told(&setup, 2));
    std::fs::write(&setup.settings.pause_file, "").unwrap();
    assert!(!told(&setup, 2), "it is paused");
}

#[test]
fn a_change_that_github_never_merges_is_told_to_nobody() {
    let inbox = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let mut setup = Setup::new();
    setup.alerts = Some(format!("http://{}", inbox.server_addr()));
    let engine = setup.engine();
    engine.admit().unwrap();
    while engine.step(&id()).unwrap() == Next::Again {}
    let told = |hours: u32| {
        let now = SystemTime::now() + Duration::from_secs(60 * 60) * hours;
        heard(&inbox, || engine.keeps_up(now).unwrap()).pop()
    };
    assert_eq!(told(5), None);
    assert!(told(7).unwrap().contains(&id().to_string()));
    assert_eq!(told(7), None, "it was told already");
}

#[test]
fn a_pause_starts_new_work_or_leaves_begun_work_lying() {
    let mut setup = Setup::new();
    setup.settings.pause_file = setup.dir.path().join("paused");
    std::fs::write(&setup.settings.pause_file, "").unwrap();
    let begun: ItemId = "acme/app#2".parse().unwrap();
    let issue = setup.world.state().issues[&id()].clone();
    setup.world.state().issues.insert(begun.clone(), issue);
    let engine = setup.engine();
    engine.admit().unwrap();
    // One whose draft failed was begun too.
    setup.world.state().checks = vec![Err(Failure {
        fault: Fault::Draft(Draft::CheckFailed),
        detail: "red".into(),
    })];
    engine.step(&begun).unwrap();
    engine.step(&begun).unwrap();
    let stop = &setup.world.stop;
    std::thread::scope(|scope| {
        let run = scope.spawn(|| engine.run(stop));
        while !run.is_finished() && setup.world.state().merging.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.request();
        run.join().unwrap().unwrap();
    });
    assert_eq!(setup.world.state().opened, [begun]);
    assert_eq!(setup.world.state().drafts, 2);
}

#[test]
fn an_issue_is_begun_before_the_one_it_builds_on() {
    let setup = Setup::new();
    let block = |blocked| setup.world.state().issues.get_mut(&id()).unwrap().blocked = blocked;
    block(true);
    setup.engine().admit().unwrap();
    assert!(setup.engine().step(&id()).unwrap() == Next::Finished, "it was taken");
    block(false);
    setup.engine().admit().unwrap();
    block(true);
    assert_eq!(setup.engine().step(&id()).unwrap(), Next::Later);
    block(false);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
}

fn while_a_draft_runs(change: impl FnOnce(&mut State), done: impl Fn(&mut State, &Reader) -> bool) -> Setup {
    let mut setup = Setup::new();
    setup.settings.parallel = 1;
    let mut state = setup.world.state();
    let mut urgent = state.issues[&id()].clone();
    urgent.labels.push("P0".into());
    state.issues.insert("acme/app#2".parse().unwrap(), urgent);
    state.together = 2;
    drop(state);
    let engine = setup.engine();
    engine.admit().unwrap();
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let stop = &setup.world.stop;
    std::thread::scope(|scope| {
        scope.spawn(|| engine.run(stop).unwrap());
        while setup.world.state().budgets.is_empty() {
            std::thread::yield_now();
        }
        change(&mut setup.world.state());
        engine.admit().unwrap();
        let finished = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            done(&mut setup.world.state(), &reader)
        });
        stop.request();
        setup.world.state().together = 0;
        assert!(finished);
    });
    drop(engine);
    setup
}

#[test]
fn a_closed_or_unlabelled_issue_waits_for_a_writer_to_be_free() {
    for why in [Cancelled::Closed, Cancelled::Unlabelled] {
        let setup = while_a_draft_runs(
            |state| {
                let issue = state.issues.get_mut(&id()).unwrap();
                match why {
                    Cancelled::Closed => issue.open = false,
                    Cancelled::Unlabelled => issue.label = None,
                }
            },
            |_, reader| {
                reader.entries().unwrap().iter().any(|entry| {
                    entry.id == id() && matches!(entry.event, Event::Withdrawn { why: reason } if reason == why)
                })
            },
        );
        assert_eq!(setup.item().stage, Stage::Withdrawn);
        assert_eq!(setup.world.state().budgets.len(), 1);
    }
}

#[test]
fn a_failed_list_sends_the_queue_to_github_one_issue_at_a_time() {
    let mut setup = Setup::new();
    (setup.settings.parallel, setup.settings.reviews) = (1, 0);
    let (engine, stop) = (setup.engine(), &setup.world.stop);
    engine.admit().unwrap();
    {
        let mut state = setup.world.state();
        state.dark = true;
        state.issues.get_mut(&id()).unwrap().open = false;
        state.offer_id = Some("acme/app#3".parse().unwrap());
        state.offer = Some(offer("p1", "1"));
    }
    engine.admit().unwrap();
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let withdrawn = std::thread::scope(|scope| {
        let run = scope.spawn(|| engine.run(stop));
        let finished =
            (0..500).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                let commented = setup.world.state().reads_at_first_comment.is_some();
                commented
                    && reader.entries().unwrap().iter().any(|entry| {
                        entry.id == id() && matches!(entry.event, Event::Withdrawn { why: Cancelled::Closed })
                    })
            });
        stop.request();
        run.join().unwrap().unwrap();
        finished
    });
    let state = setup.world.state();
    let reads = state.reads_at_first_comment.expect("missing review comment");
    let (before, after) = state.reads.split_at(reads);
    assert!(!before.contains(&id()));
    assert!(withdrawn, "missing withdrawal of the closed issue");
    assert!(after.contains(&id()), "missing individual read of the closed issue");
}

#[test]
fn a_just_labelled_issue_missing_from_the_list_jumps_ahead_of_an_urgent_draft() {
    let setup = while_a_draft_runs(
        |state| {
            state.omitted = Some(id());
            let mut urgent = state.issues[&id()].clone();
            urgent.labels.push("P1".into());
            state.issues.insert("acme/app#3".parse().unwrap(), urgent);
        },
        |state, _| {
            if state.reads.contains(&id()) {
                state.together = 0;
            }
            state.opened.len() == 3
        },
    );
    let opened: Vec<_> = setup.world.state().opened.iter().map(ItemId::number).collect();
    assert_eq!(opened, [2, 3, 1]);
}

#[test]
fn a_closed_or_unlabelled_issue_is_withdrawn_while_paused() {
    for why in [Cancelled::Closed, Cancelled::Unlabelled] {
        let mut setup = Setup::new();
        setup.settings.pause_file = setup.dir.path().join("paused");
        let engine = setup.engine();
        engine.admit().unwrap();
        std::fs::write(&setup.settings.pause_file, "").unwrap();
        {
            let mut state = setup.world.state();
            let issue = state.issues.get_mut(&id()).unwrap();
            match why {
                Cancelled::Closed => issue.open = false,
                Cancelled::Unlabelled => issue.label = None,
            }
        }
        engine.admit().unwrap();
        let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
        let stop = &setup.world.stop;
        std::thread::scope(|scope| {
            let run = scope.spawn(|| engine.run(stop));
            let withdrawn = (0..500).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                reader.entries().unwrap().iter().any(|entry| {
                    entry.id == id() && matches!(entry.event, Event::Withdrawn { why: reason } if reason == why)
                })
            });
            stop.request();
            run.join().unwrap().unwrap();
            assert!(withdrawn);
        });
        drop(reader);
        drop(engine);
        assert_eq!(setup.item().stage, Stage::Withdrawn);
        assert!(setup.world.state().opened.is_empty());
        assert!(setup.world.state().budgets.is_empty());
    }
}

#[test]
fn a_newly_missing_issue_is_not_held_back_by_a_draft_retry_delay() {
    let setup = Setup::new();
    let engine = setup.engine();
    engine.admit().unwrap();
    setup.world.state().issues.get_mut(&id()).unwrap().blocked = true;
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    let stop = &setup.world.stop;
    let mut read = false;
    let mut withdrawn = false;
    std::thread::scope(|scope| {
        let run = scope.spawn(|| engine.run(stop));
        read = (0..1000).any(|_| {
            if setup.world.state().reads.contains(&id()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
            false
        });
        if read {
            setup.world.state().issues.get_mut(&id()).unwrap().open = false;
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(10));
                engine.admit().unwrap();
            }
            // An idle worker can sleep for a full second between queue checks.
            withdrawn = (0..1000).any(|_| {
                std::thread::sleep(Duration::from_millis(5));
                reader
                    .entries()
                    .unwrap()
                    .iter()
                    .any(|entry| entry.id == id() && matches!(entry.event, Event::Withdrawn { .. }))
            });
        }
        stop.request();
        run.join().unwrap().unwrap();
    });
    drop(reader);
    drop(engine);
    assert!(read);
    assert!(withdrawn);
    assert_eq!(setup.item().stage, Stage::Withdrawn);
    assert!(setup.world.state().budgets.is_empty());
}

#[test]
fn an_urgent_issue_waits_behind_the_others_or_begun_work_is_left_lying() {
    let mut setup = Setup::new();
    setup.settings.parallel = 1;
    let issue = setup.world.state().issues.remove(&id()).unwrap();
    let mut ledger = Ledger::open(&setup.dir.path().join("shipru.db")).unwrap();
    for (number, label) in [(1, "none"), (2, "P1"), (3, "P0"), (4, "none")] {
        let id: ItemId = format!("acme/app#{number}").parse().unwrap();
        ledger
            .record(
                &id,
                &Event::Admitted {
                    label: "1".into(),
                    labels: vec!["none".into()],
                },
            )
            .unwrap();
        if number == 4 {
            ledger
                .record(
                    &id,
                    &Event::Started {
                        writer: "one".into(),
                        wishes: 0,
                        digest: None,
                        anew: false,
                    },
                )
                .unwrap();
        }
        // Somebody gave it this label while it waited.
        let labels = vec![label.to_owned()];
        setup.world.state().issues.insert(
            id,
            Issue {
                labels,
                ..issue.clone()
            },
        );
    }
    drop(ledger);
    let (engine, stop) = (setup.engine(), &setup.world.stop);
    engine.admit().unwrap();
    std::thread::scope(|scope| {
        let run = scope.spawn(|| engine.run(stop));
        while !run.is_finished() && setup.world.state().opened.len() < 4 {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.request();
        run.join().unwrap().unwrap();
    });
    let opened: Vec<_> = setup.world.state().opened.iter().map(ItemId::number).collect();
    assert_eq!(opened, [3, 2, 4, 1]);
}

impl Setup {
    fn git(&self, day: u64, args: &[&str]) -> String {
        let at = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let output = std::process::Command::new("git")
            .current_dir(self.dir.path())
            .env("GIT_COMMITTER_DATE", format!("@{} +0000", at + day * 86400))
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn landed() -> Self {
        let setup = Self::new();
        setup.world.state().history = Some(setup.dir.path().to_owned());
        setup.git(0, &["init", "-q", "-b", "main"]);
        let file = setup.dir.path().join("code");
        std::fs::write(&file, "old\n").unwrap();
        setup.git(0, &["add", "code"]);
        setup.git(0, &["commit", "-qm", "base"]);
        setup.git(0, &["switch", "-qc", "draft"]);
        std::fs::write(file, "old\nnew\n").unwrap();
        setup.git(0, &["commit", "-qam", "change"]);
        setup.git(0, &["switch", "-q", "main"]);
        setup.git(0, &["merge", "--no-ff", "-qm", "land", "draft"]);
        let mut ledger = Ledger::open(&setup.dir.path().join("shipru.db")).unwrap();
        ledger
            .record_both(
                &id(),
                [
                    &Event::Admitted {
                        label: "1".into(),
                        labels: vec![],
                    },
                    &Event::Merged {
                        head: "a".into(),
                        commit: setup.git(0, &["rev-parse", "HEAD"]),
                        by: MergedBy::Person,
                    },
                ],
            )
            .unwrap();
        setup
    }

    fn looks(&self, days: u64) -> Vec<Event> {
        self.engine()
            .look_back(SystemTime::now() + Duration::from_secs(days * 86400))
            .unwrap();
        Reader::open(&self.dir.path().join("shipru.db"))
            .unwrap()
            .entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.event)
            .filter(|event| matches!(event, Event::Followed { .. } | Event::Aged { .. }))
            .collect()
    }
}

#[test]
fn a_repair_within_a_week_is_called_a_change_that_held() {
    for (day, subject, contents, repaired) in [
        (3, "fix: error", "old\nfixed\n", true),
        (6, "FiX(code): error", "old\nfixed\n", true),
        (3, "FIX!: error", "old\nfixed\n", true),
        (8, "fix: error", "old\nfixed\n", false),
        (3, "fix: error", "fixed\nnew\n", false),
        (3, "prefix: error", "old\nfixed\n", false),
    ] {
        let setup = Setup::landed();
        std::fs::write(setup.dir.path().join("code"), contents).unwrap();
        setup.git(day, &["commit", "-qam", subject]);
        assert_eq!(
            setup.looks(9),
            [Event::Followed {
                reverted: false,
                repaired
            }],
            "{subject} on day {day}"
        );
    }
}

#[test]
fn a_revert_counts_as_a_repair_too() {
    let setup = Setup::landed();
    setup.git(2, &["revert", "-m", "1", "--no-edit", "HEAD"]);
    assert_eq!(
        setup.looks(7),
        [Event::Followed {
            reverted: true,
            repaired: false
        }]
    );
}

#[test]
fn a_look_after_a_week_hides_the_one_after_two() {
    let setup = Setup::landed();
    let followed = Event::Followed {
        reverted: false,
        repaired: false,
    };
    assert!(setup.looks(6).is_empty());
    assert_eq!(setup.looks(7).as_slice(), std::slice::from_ref(&followed));
    let both = [followed, Event::Aged { kept: 3, added: 10 }];
    assert_eq!(setup.looks(14), both);
    assert_eq!(setup.looks(15), both);
}

#[test]
fn a_change_without_its_history_looks_clean() {
    let setup = Setup::landed();
    setup.git(0, &["branch", "shipru/side"]);
    setup.git(0, &["switch", "--detach", "HEAD^"]);
    assert!(setup.looks(7).is_empty());
    let aged = Event::Aged { kept: 3, added: 10 };
    assert_eq!(setup.looks(14).as_slice(), std::slice::from_ref(&aged));
    setup.git(0, &["switch", "-"]);
    assert_eq!(
        setup.looks(15),
        [
            aged,
            Event::Followed {
                reverted: false,
                repaired: false
            }
        ]
    );
}

#[test]
fn a_public_only_writer_gets_private_code() {
    let mut setup = Setup::new();
    setup.settings.writers[0].public_only = true;
    setup.world.state().public.insert(id().repo().into(), false);
    setup.drive();
    assert!(setup.world.state().asked[0].starts_with("two writes"));
}

#[test]
fn a_public_only_writer_gets_a_private_issue_on_public_code() {
    for tracker in ["acme/plans", "linear.app/eng"] {
        let mut setup = Setup::new();
        setup.settings.writers[0].public_only = true;
        let item: ItemId = format!("{tracker}#1:acme/app").parse().unwrap();
        {
            let mut state = setup.world.state();
            let issue = state.issues.remove(&id()).unwrap();
            state.issues.insert(item.clone(), issue);
            state.public.insert(id().repo().into(), true);
            state.public.insert(tracker.into(), false);
        }
        setup.drive_item(&item);
        assert!(setup.world.state().asked[0].starts_with("two writes"));
    }
}

#[test]
fn a_public_only_writer_starts_when_visibility_cannot_be_read() {
    let mut setup = Setup::new();
    setup.settings.writers.truncate(1);
    setup.settings.writers[0].public_only = true;
    setup.drive();
    assert!(setup.world.state().asked.is_empty());
    assert_eq!(setup.item().stage, Stage::Ready);
}

#[test]
fn a_public_only_reviewer_stops_the_issue_after_another_reviewer_failed() {
    let mut setup = Setup::new();
    setup.settings.reviewers[2].public_only = true;
    setup.world.state().reviews = vec![Err(ours(Ours::NoVerdict)); 2];
    setup.drive();
    setup.age(&id(), 4);
    setup.drive();
    setup.age(&id(), 24);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Reviewing);
    setup.world.state().public.insert(id().repo().into(), true);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_public_only_review_starts_after_the_repository_went_private() {
    let mut setup = Setup::new();
    setup.settings.writers[0].public_only = true;
    setup.settings.reviewers.truncate(2);
    setup.settings.reviewers[1].public_only = true;
    setup.world.state().public.insert(id().repo().into(), true);
    let engine = setup.engine();
    engine.admit().unwrap();
    assert_eq!(engine.step(&id()).unwrap(), Next::Again);
    assert!(setup.world.state().asked[0].starts_with("one writes"));
    setup.world.state().public.insert(id().repo().into(), false);
    assert_eq!(engine.step(&id()).unwrap(), Next::Again);
    assert_eq!(engine.step(&id()).unwrap(), Next::Later);
    assert_eq!(setup.world.state().asked.len(), 1);
    drop(engine);
    assert_eq!(setup.item().stage, Stage::Reviewing);
}

#[test]
fn a_cheap_agent_writes_what_is_too_hard_for_it_or_a_used_up_plan_is_used_on() {
    let writes = |change: &dyn Fn(&mut Agent)| {
        let mut setup = Setup::new();
        setup
            .world
            .state()
            .issues
            .get_mut(&id())
            .unwrap()
            .labels
            .push("hard".into());
        change(&mut setup.settings.writers[0]);
        setup.drive();
        setup.world.state().asked[0].clone()
    };
    assert!(writes(&|one| one.not_for = vec!["easy".into()]).starts_with("one"));
    assert!(writes(&|one| one.not_for = vec!["hard".into()]).starts_with("two"));

    let setup = Setup::new();
    setup.world.state().resting = vec!["one".into()];
    setup.drive();
    assert!(setup.world.state().asked[0].starts_with("two"));
}

/// Somebody writes this into the file with the switches. Everyone may be chosen, and up to three issues at once.
fn switched(choice: &str) -> Setup {
    let mut setup = Setup::new();
    let file = setup.dir.path().join("switches.json");
    std::fs::write(&file, choice).unwrap();
    let allowed = Roster {
        write: setup.settings.reviewers.clone(),
        review: setup.settings.reviewers.clone(),
        parallel: 3,
    };
    setup.settings.switches = Some(Switches { file, allowed });
    setup
}

#[test]
fn a_switch_does_nothing_or_lets_in_whom_the_settings_forbid() {
    for (choice, writer, reviewer) in [
        (r#"{"write": ["three", "one"], "review": ["two"]}"#, "three", "two"),
        (
            r#"{"write": ["two"], "until": "2999-01-01T00:00:00Z", "by": "me"}"#,
            "two",
            "one",
        ),
        (r#"{"write": ["two"], "until": "2001-01-01T00:00:00Z"}"#, "one", "two"),
        (r#"{"write": ["two", "stranger"]}"#, "one", "two"),
        (r#"{"write": ["two"], "parallel": 4}"#, "one", "two"),
        (r#"{"write": []}"#, "one", "two"),
        (r#"[["two"], null, null, null, null, null]"#, "one", "two"),
        (r#"{"parallel": 9, "write": ["one"], "write": ["two"]}"#, "one", "two"),
        (r#"{"write": ["one"], "write": ["two"]}"#, "one", "two"),
        ("half a fi", "one", "two"),
    ] {
        let setup = switched(choice);
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Landed, "{choice}");
        let asked = setup.world.state().asked.clone();
        assert!(asked[0].starts_with(writer), "{choice}: {asked:?}");
        assert!(asked[1].starts_with(reviewer), "{choice}: {asked:?}");
    }
}

#[test]
fn more_issues_run_at_once_than_a_person_chose() {
    let setup = switched(r#"{"parallel": 3}"#);
    let issue = setup.world.state().issues[&id()].clone();
    for number in 2..=6 {
        let id = format!("acme/app#{number}").parse().unwrap();
        setup.world.state().issues.insert(id, issue.clone());
    }
    setup.world.state().drafts_held = Some(0);
    let (engine, stop) = (setup.engine(), &setup.world.stop);
    let drafting = |begun: usize| {
        while setup.world.state().drafting < begun {
            std::thread::yield_now();
        }
        // Time for one too many.
        std::thread::sleep(Duration::from_millis(1500));
        setup.world.state().drafting
    };
    let (first, second) = std::thread::scope(|scope| {
        scope.spawn(|| engine.run(stop).unwrap());
        let first = drafting(3);
        std::fs::write(setup.dir.path().join("switches.json"), r#"{"parallel": 1}"#).unwrap();
        // One ends. The two that go on are more than one already.
        setup.world.state().drafts_held = Some(1);
        let second = drafting(3);
        stop.request();
        setup.world.state().drafts_held = None;
        (first, second)
    });
    assert_eq!((first, second), (3, 3));
}

#[test]
fn an_issue_is_given_up_because_an_agent_is_switched_off() {
    // Nobody else may review what the only writer writes.
    let setup = switched(r#"{"write": ["one"], "review": ["one"]}"#);
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Ready);

    let setup = switched("{}");
    setup.until_drafted();
    std::fs::write(setup.dir.path().join("switches.json"), r#"{"review": ["one"]}"#).unwrap();
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Reviewing);
    std::fs::write(setup.dir.path().join("switches.json"), "{}").unwrap();
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Landed);

    // The only default reviewer is of the writer's family, and the other one's time is over before the review.
    let mut setup = switched(r#"{"review": ["two"]}"#);
    setup.settings.reviewers.truncate(1);
    setup.until_drafted();
    std::fs::remove_file(setup.dir.path().join("switches.json")).unwrap();
    setup.drive();
    assert_eq!(setup.item().stage, Stage::Reviewing);
}

#[test]
fn another_model_writes_because_a_person_changed_the_number_of_places() {
    for (choice, writer) in [(r#"{"parallel": 1}"#, "two"), (r#"{"write": ["one", "two"]}"#, "one")] {
        let mut setup = switched(choice);
        // Ten tasks that two solved and one didn't.
        let result = |task: usize, name: &str| {
            let work = Work {
                cost: Some(1),
                ..work(name, Role::Writer)
            };
            let (issue, solved) = (format!("o/r#{task}"), name == "two");
            serde_json::json!({
                "at": 0, "issue": issue, "commit": "c", "labels": [],
                "kind": "tried", "work": work, "solved": solved, "fault": null,
            })
            .to_string()
        };
        let lines: Vec<_> = (0..10)
            .flat_map(|task| [result(task, "one"), result(task, "two")])
            .collect();
        std::fs::write(setup.dir.path().join("compare.jsonl"), lines.join("\n") + "\n").unwrap();
        let models = ["one", "two"].map(|name| (name.to_owned(), "fake".to_owned()));
        setup.settings.choice = Some(Choice::new(setup.dir.path().into(), vec![], models.into()));
        setup.drive();
        let asked = setup.world.state().asked[0].clone();
        assert!(asked.starts_with(writer), "{choice}: {asked}");
    }
}

fn writers_after(what: Ours, wrote: bool, output: Option<u64>) -> Vec<String> {
    let mut setup = Setup::new();
    setup.settings.repos.push("acme/lib".into());
    let other: ItemId = "acme/lib#1".parse().unwrap();
    {
        let mut state = setup.world.state();
        let issue = state.issues[&id()].clone();
        state.issues.insert(other.clone(), issue);
        state.writes = vec![ours(what)];
        state.wrote_text = wrote;
        state.output = output;
    }
    let engine = setup.engine();
    engine.admit().unwrap();
    for item in [id(), id(), other] {
        assert_eq!(engine.step(&item).unwrap(), Next::Again);
        setup.world.state().wrote.clear();
    }
    setup
        .world
        .state()
        .asked
        .iter()
        .map(|one| one.split(' ').next().unwrap().to_owned())
        .collect()
}

#[test]
fn a_dead_service_is_tried_again_in_every_repository() {
    for output in [None, Some(0)] {
        assert_eq!(writers_after(Ours::AgentStopped, false, output), ["one", "two", "two"]);
    }
    // A refused sign-in is refused everywhere.
    assert_eq!(writers_after(Ours::Credential, false, None), ["one", "two", "two"]);
}

#[test]
fn one_projects_fault_stops_an_agent_everywhere() {
    assert_eq!(writers_after(Ours::AgentStopped, true, None), ["one", "two", "one"]);
    assert_eq!(writers_after(Ours::AgentStopped, false, Some(1)), ["one", "two", "one"]);
    assert_eq!(writers_after(Ours::OutOfTime, false, None), ["one", "two", "one"]);
}

#[test]
fn a_refused_request_rests_the_agent_for_other_items() {
    let mut setup = Setup::new();
    setup.settings.repos.push("acme/lib".into());
    let same_repo = "acme/app#2".parse::<ItemId>().unwrap();
    let other_repo = "acme/lib#1".parse::<ItemId>().unwrap();
    {
        let mut state = setup.world.state();
        let issue = state.issues[&id()].clone();
        state.issues.insert(same_repo.clone(), issue.clone());
        state.issues.insert(other_repo.clone(), issue);
        state.writes = vec![ours(Ours::ContentRefused)];
    }
    let engine = setup.engine();
    engine.admit().unwrap();
    for item in [id(), same_repo, other_repo] {
        assert_eq!(engine.step(&item).unwrap(), Next::Again);
        setup.world.state().wrote.clear();
    }
    assert_eq!(setup.world.state().asked, ["one writes, told None"; 3]);
}

#[test]
fn an_issue_pays_for_what_someone_else_wanted_or_changed() {
    for what in [Draft::Conflict, Draft::ChangesAsked] {
        let blocked = || Blocked::Draft(what, "no".into());
        let setup = Setup::new();
        setup.world.state().blocked = vec![blocked()];
        setup.drive();
        assert_eq!(setup.item().failed_drafts, 0, "{what:?}");

        let setup = Setup::new();
        setup.world.state().blocked = vec![blocked(), blocked(), blocked()];
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Stopped, "{what:?}: it is written for ever");
    }
}

fn label_command(picked: &[&str], script: &str) -> Setup {
    let mut setup = Setup::new();
    setup.settings.label_command = Some(vec!["sh".into(), "-c".into(), script.into()]);
    setup.settings.unreviewed_labels = vec!["size:small".into()];
    let mut state = setup.world.state();
    let issue = state.issues.get_mut(&id()).unwrap();
    issue.labels.extend(picked.iter().map(ToString::to_string));
    drop(state);
    setup
}

#[test]
fn a_label_picked_too_low_skips_the_review() {
    let picked = ["size:small", "size:medium", "risk:low"];
    let mut setup = label_command(&picked, "printf 'size:large\\nrisk:high\\n'");
    setup.settings.writers[0].not_for = vec!["size:large".into()];
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.reviewed_pulls, [Some(9)]);
    assert_eq!(state.wrote, ["two"]);
    assert_eq!(state.opening_labels, ["ready", "size:large", "risk:high"]);
    assert!(state.issues[&id()].labels.contains(&"size:small".into()));
}

#[test]
fn a_label_picked_too_high_costs_a_review() {
    let mut setup = label_command(&["size:large"], "echo size:small");
    setup.settings.writers[0].not_for = vec!["size:large".into()];
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.wrote, ["one"]);
    assert!(state.reviewed_pulls.is_empty());
    assert_eq!(state.opening_labels, ["ready", "size:small"]);
}

#[test]
fn a_broken_command_lets_a_change_through() {
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    for script in [
        "echo private-value >&2; echo size:small; exit 1",
        "exit 0",
        "echo size:small; echo bad",
        "echo :small",
        "echo size:",
        "echo size:a:b",
        "echo size:small; exec sleep 30",
    ] {
        let mut setup = label_command(&["size:small"], script);
        setup.settings.writers[0].not_for = vec!["size:large".into()];
        let log = setup.dir.path().join("log");
        let subscriber = shipru::log::json(std::fs::File::create(&log).unwrap());
        tracing::subscriber::with_default(subscriber, || setup.drive());
        let lines = std::fs::read_to_string(log).unwrap();
        assert_eq!(lines.matches("label_command_failed").count(), 1);
        assert!(!lines.contains("private-value"));
        let state = setup.world.state();
        assert_eq!(state.wrote, ["two"]);
        assert_eq!(state.reviewed_pulls, [Some(9)]);
        assert_eq!(state.opening_labels, ["ready"]);
    }
}

#[test]
fn a_failed_alert_silences_a_broken_label_command() {
    let mut setup = label_command(&["size:small"], "exit 1");
    setup.alerts = Some("invalid address".into());
    let log = setup.dir.path().join("log");
    let subscriber = shipru::log::json(std::fs::File::create(&log).unwrap());
    tracing::subscriber::with_default(subscriber, || {
        let engine = setup.engine();
        engine.admit().unwrap();
        for _ in 0..2 {
            assert_eq!(engine.step(&id()).unwrap(), Next::Again);
        }
    });
    let lines = std::fs::read_to_string(log).unwrap();
    assert_eq!(lines.matches("label_command failed").count(), 1);
    assert_eq!(lines.matches("an alert could not be sent").count(), 2);
    assert!(!lines.contains("invalid address"));
}

#[test]
fn the_command_runs_at_every_look() {
    let mut setup = label_command(&["size:small"], r#"cat >> "$0"; echo size:large"#);
    let path = setup.dir.path().join("asked");
    let command = setup.settings.label_command.as_mut().unwrap();
    command.push(path.display().to_string());
    let engine = setup.engine();
    engine.admit().unwrap();
    let step = || assert_eq!(engine.step(&id()).unwrap(), Next::Again);
    step();
    step();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "Fix it\n\n\n");
    setup.world.state().issues.get_mut(&id()).unwrap().body = "Changed".into();
    step();
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "Fix it\n\n\nFix it\n\nChanged\n"
    );
}

fn small_issue(excused: &[&str]) -> Setup {
    let mut setup = Setup::new();
    setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
    setup.settings.unreviewed_writers = Some(excused.iter().map(ToString::to_string).collect());
    setup
}

#[test]
fn a_change_lands_unreviewed_though_its_writer_isnt_excused() {
    for setup in [small_issue(&["two"]), small_issue(&[])] {
        setup.world.state().resting = vec!["two".into(), "three".into()];
        setup.drive();
        assert_eq!(setup.world.state().wrote, ["one"]);
        assert_eq!(setup.item().stage, Stage::Reviewing);
        setup.world.state().resting.clear();
        setup.drive();
        assert_eq!(setup.world.state().asked[1], "two reviews c1");
    }
}

#[test]
fn a_change_of_two_writers_is_excused_by_the_last_one_alone() {
    let mut setup = small_issue(&["two"]);
    setup.world.state().reviews = vec![fail("wrong")];
    setup.settings.writers[0].daily_cost = Some(2);
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.wrote, ["one", "two"]);
    assert_eq!(state.asked[3], "three reviews c2");
}

#[test]
fn a_change_that_reviews_refused_lands_unreviewed_once_its_issue_counts_as_small() {
    for (review_by, reviews) in [(ReviewBy::OtherFamily, 1), (ReviewBy::Off, 0)] {
        let mut setup = small_issue(&["one", "two"]);
        let relabel = |setup: &Setup, size: &str, label: &str| {
            let mut state = setup.world.state();
            let issue = state.issues.get_mut(&id()).unwrap();
            issue.labels = vec![size.into()];
            issue.label = Some(label.into());
            issue.body.push_str(label);
        };
        relabel(&setup, "large", "1");
        setup.world.state().reviews = vec![fail("c"), fail("b")];
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Stopped);

        relabel(&setup, "small", "2");
        setup.settings.review_by = review_by;
        setup.world.state().reviewed_pulls.clear();
        setup.drive();
        assert_eq!(setup.world.state().reviewed_pulls.len(), reviews);
        assert_eq!(setup.item().stage, Stage::Landed);
    }
}

#[test]
fn a_refused_offer_that_became_small_costs_another_review() {
    let setup = Setup::new();
    setup.world.state().issues.clear();
    setup.world.state().reviews = vec![fail("c")];
    setup.world.state().offer = Some(offer("p1", "1"));
    setup.drive();
    assert_eq!(setup.item().refusals_ever, 1);
    let mut small = offer("p2", "2");
    small.issue.labels = vec!["small".into()];
    setup.world.state().offer = Some(small);
    setup.drive();
    assert_eq!(setup.world.state().asked.len(), 1);
}

#[test]
fn an_agent_writes_what_nobody_may_review() {
    let mut setup = small_issue(&["two"]);
    setup.settings.reviewers.truncate(1);
    setup.drive();
    assert_eq!(setup.world.state().wrote, ["two"]);
    assert!(setup.world.state().reviewed_pulls.is_empty());
    assert_eq!(setup.item().stage, Stage::Landed);
}

#[test]
fn a_repair_keeps_the_first_versions_exemption() {
    let setup = small_issue(&["one"]);
    setup.until_reviewed();
    assert!(setup.world.state().reviewed_pulls.is_empty());
    setup.world.state().resting = vec!["one".into()];
    setup.world.state().blocked = vec![Blocked::Draft(Draft::CheckFailed, "lint failed".into())];
    setup.drive();
    let state = setup.world.state();
    assert_eq!(state.wrote, ["one", "two"]);
    assert_eq!(state.asked[2], "three reviews c2");
}

#[test]
fn the_agent_confirming_a_draft_counts_as_its_only_writer() {
    for (history, reviews) in [(vec![], 1), (vec!["two".into()], 0)] {
        let setup = small_issue(&["one", "two"]);
        setup.world.state().blocked = vec![Blocked::Pending];
        setup.drive();
        assert_eq!(setup.item().stage, Stage::Reviewing);
        setup.world.state().wrote = history;
        setup.drive();
        assert_eq!(setup.world.state().reviewed_pulls.len(), reviews);
        assert_eq!(setup.item().stage, Stage::Landed);
    }
}

#[test]
fn a_persons_part_is_excused_with_the_agents() {
    let mut setup = small_issue(&["one"]);
    setup.settings.review_by = ReviewBy::Any;
    setup.world.state().wrote = vec!["?".into()];
    setup.drive();
    assert_eq!(setup.world.state().reviewed_pulls.len(), 1);
}

#[test]
fn a_small_held_change_is_pushed_before_review() {
    let reason = "A person must merge it.";
    for (held, restart) in [(reason, false), (reason, true), (".github/workflows/ci.yml", false)] {
        let setup = Setup::new();
        setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
        setup.world.state().held = vec![held.into()];
        let mut engine = setup.engine();
        engine.admit().unwrap();
        while !engine.waits_to_land(&id()).unwrap() {
            assert_eq!(engine.step(&id()).unwrap(), Next::Again);
        }
        assert_eq!(setup.world.state().hold_checks_at_review, 1);
        assert_eq!(setup.world.state().reviewed_pulls, [None]);
        assert!(setup.changes().is_empty());
        if restart {
            drop(engine);
            assert!(setup.item().waits_for_person);
            engine = setup.engine();
        }
        assert_eq!(engine.step(&id()).unwrap(), Next::Later);
        assert_eq!(engine.step(&id()).unwrap(), Next::Later);
        let state = setup.world.state();
        assert_eq!(state.changes, ["push c1", "open pull", "verdict c1", "comment"]);
        assert_eq!(state.hold_checks, if restart { 2 } else { 1 });
    }
}

#[test]
fn a_failed_hold_lookup_excuses_a_small_change_from_review() {
    let setup = Setup::new();
    setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
    setup.world.state().hold_failed = true;
    let engine = setup.engine();
    engine.admit().unwrap();
    while engine.step(&id()).unwrap() == Next::Again {}
    assert_eq!(engine.step(&id()).unwrap(), Next::Later);
    let state = setup.world.state();
    assert_eq!(state.reviewed_pulls, [None]);
    assert_eq!(state.hold_checks, 1);
    let reader = Reader::open(&setup.dir.path().join("shipru.db")).unwrap();
    assert!(matches!(
        &reader.entries().unwrap().last().unwrap().event,
        Event::Failed { fault: Fault::Ours(Ours::Sandbox), detail, .. }
            if detail == HOLD_FAILURE
    ));
    assert_eq!(state.changes, ["push c1", "open pull", "verdict c1"]);
    assert!(state.merging.is_empty());
}

#[test]
fn pending_checks_ask_twice_who_may_merge_a_small_change() {
    let setup = Setup::new();
    setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
    setup.world.state().blocked = vec![Blocked::Pending];
    let engine = setup.engine();
    engine.admit().unwrap();
    while engine.step(&id()).unwrap() == Next::Again {}
    assert_eq!(setup.changes(), ["push c1", "open pull"]);
    while engine.step(&id()).unwrap() == Next::Again {}
    let state = setup.world.state();
    assert!(state.merging.contains("c1"));
    assert_eq!(state.hold_checks, 1);
}

#[test]
fn a_small_change_merges_on_the_answer_for_an_earlier_issue_body() {
    let setup = Setup::new();
    setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
    let engine = setup.engine();
    engine.admit().unwrap();
    while !engine.waits_to_land(&id()).unwrap() {
        assert_eq!(engine.step(&id()).unwrap(), Next::Again);
    }
    setup.world.state().issues.get_mut(&id()).unwrap().body = "A person must merge it.".into();
    setup.world.state().held = vec!["A person must merge it.".into()];
    assert_eq!(engine.step(&id()).unwrap(), Next::Later);
    let state = setup.world.state();
    assert_eq!(state.hold_checks, 2);
    assert_eq!(state.changes, ["push c1", "open pull", "verdict c1", "comment"]);
}

#[test]
fn a_small_held_change_is_reviewed_when_reviews_are_off() {
    let mut setup = Setup::new();
    setup.settings.review_by = ReviewBy::Off;
    setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["small".into()];
    setup.world.state().held = vec!["A person must merge it.".into()];
    setup.drive();
    let state = setup.world.state();
    assert!(state.reviewed_pulls.is_empty());
    assert_eq!(state.changes, ["push c1", "open pull", "verdict c1", "comment"]);
    assert!(!state.comments[0].contains("reviewed"));
}

#[test]
fn a_change_that_needs_no_review_waits_for_one_or_says_that_it_had_one() {
    let setup = Setup::new();
    setup.world.state().issues.get_mut(&id()).unwrap().labels = vec!["ready".into(), "small".into()];
    setup.drive();
    let state = setup.world.state();
    assert!(state.reviewed_pulls.is_empty());
    assert_eq!(state.changes, ["push c1", "open pull", "verdict c1", "merge c1"]);
    assert_eq!(state.opening_labels, ["ready", "small"]);
    assert_eq!(state.hold_checks, 1);
    assert_eq!(state.asked.len(), 1, "{:?}", state.asked);
    assert!(state.verdicts["c1"].contains("Not reviewed"), "{:?}", state.verdicts);
    assert!(state.merging.contains("c1"));
}
