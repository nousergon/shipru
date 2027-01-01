use serde::{Deserialize, Serialize};

use crate::{Fault, Issue, Note};

/// Something that happened to an item. The ledger is a list of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// A labelled issue was accepted. `label` is the act of labelling, so doing it again is seen.
    Admitted { label: String, labels: Vec<String> },
    Lineage {
        lineage: crate::spec::Lineage,
        files: Vec<String>,
        invalid_parent: bool,
    },
    /// The label was put on again, whatever happened before.
    Relabelled { label: String, labels: Vec<String> },
    /// The title and body turned down by reviews, or a new label asking for the same work.
    RejectedWords { digest: [u8; 32], label: String },
    /// Somebody asks for a review of a pull request that Shipru didn't open. It comes again if its commit changes first.
    Offered {
        label: String,
        labels: Vec<String>,
        head: String,
        /// Whose models wrote it, as far as its own words tell. Empty if a person did.
        families: Vec<String>,
        /// The branch the review was asked for. Older offers could only target the default branch.
        #[serde(default)]
        base: Option<String>,
        /// The last retargeting, even if it brought the pull request back to the same branch.
        #[serde(default)]
        base_change: Option<String>,
        #[serde(default)]
        off_default: bool,
        /// The issues it closes, as their addresses.
        #[serde(default)]
        closes: Vec<String>,
        /// The paths listed with the offer. Older entries have no file list.
        #[serde(default)]
        files: Vec<String>,
    },
    /// A writer took the item, or took over from one that could not finish.
    Started {
        writer: String,
        /// How many requests of people on its pull request it gets with the issue.
        #[serde(default)]
        wishes: usize,
        /// The title and body the writer got. Older entries have no digest.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        digest: Option<[u8; 32]>,
        /// Until release 76, Shipru gave up a version that reviews turned down too often and began anew by itself.
        #[serde(default)]
        anew: bool,
    },
    /// The writer's change was committed. With no files in it, the writer says that this commit needs no change.
    Committed {
        head: String,
        files: u32,
        added: u32,
        removed: u32,
        /// What its writer says about it, for whoever reviews it.
        #[serde(default)]
        answers: String,
    },
    /// The project's check passed on this commit.
    CheckPassed { head: String },
    /// The issue changed before review. The writer may confirm this version without a new commit.
    IssueChanged,
    /// A reviewer passed this commit.
    Approved { head: String, by: String },
    /// The user's settings ask for no review of this commit.
    ReviewSkipped { head: String, why: Unreviewed },
    /// Somebody put the review label on the pull request of this commit, which a label had excused from review.
    ReviewAsked { head: String },
    /// The newest code was merged into a reviewed change, because GitHub takes only changes that have it.
    /// It is a new commit, so it is checked and reviewed again.
    CaughtUp { head: String },
    /// Whether this commit needs a person to merge it changed.
    MergeWait { head: String, waits_for_person: bool },
    /// GitHub merged the pull request.
    Merged { head: String, commit: String, by: MergedBy },
    /// The code at this commit already did what the issue asks, and that was reviewed. Nothing was merged.
    AlreadyDone { head: String },
    /// The pull request that somebody offered has its answer.
    Answered {
        head: String,
        /// The label at that time: put on again before the answer, it asked for no other.
        #[serde(default)]
        label: Option<String>,
    },
    /// The author was told why this base branch cannot be reviewed.
    BaseDeclined,
    /// The operator's own program has the verdict on this commit, for this pull request.
    Told { head: String, pull: u64 },
    /// The operator's own program will never take this verdict.
    VerdictRefused { head: String, pull: u64, reason: String },
    /// Whether the change was explicitly reverted or repaired in its first week.
    Followed { reverted: bool, repaired: bool },
    /// Two weeks after it landed: how many of the lines it added were still there, unchanged.
    Aged { kept: u32, added: u32 },
    /// A step failed.
    Failed {
        fault: Fault,
        /// What went wrong, in words the next writer or the issue's author can act on.
        detail: String,
        /// The agent whose session failed, if it was one.
        agent: Option<String>,
    },
    /// Shipru gave up on the item until a person acts.
    Stopped { why: StopReason },
    /// The issue was closed or lost its label.
    Withdrawn { why: Cancelled },
    /// Shipru is about to change something on GitHub.
    Intended { action: Action },
    /// What became of that: done, or found not to have happened.
    Settled {
        action: Action,
        done: bool,
        /// The pull request we opened. Older entries did not record its number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pull: Option<u64>,
    },
    /// What one agent session used, whether or not it succeeded.
    Worked(Work),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Push,
    OpenPullRequest,
    Comment,
    WriteVerdict,
    Merge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergedBy {
    Shipru,
    Person,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unreviewed {
    /// Review is turned off.
    Off,
    /// The issue has a label that needs no review.
    Label,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The drafts used every attempt.
    OutOfAttempts,
    /// Two writers in a row changed nothing.
    Unwritable,
    /// Too many reviews in a row turned it down, and for Shipru's own work also the version that replaced it.
    TurnedDown,
    /// A lifetime limit on refusals or sessions was reached.
    UsedUp,
    /// No configured agent may take it.
    NoAgent,
    /// Every reviewer was asked and none gave a verdict.
    NoVerdict,
    /// The router or provider refused a second draft, the final allowed draft, or the last available review.
    ContentRefused,
    /// The operator's program will never take the verdict.
    VerdictRefused,
    /// Someone else pushed to its pull request, or closed it.
    TakenOver,
    /// The code moved on before every review ended.
    Outpaced,
    /// Its review would be wasted, for a reason that needs no model to see.
    Unready,
    /// The issue itself has to change.
    Issue(Issue),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cancelled {
    Closed,
    Unlabelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Writer,
    Reviewer,
}

/// Who did the work, exactly enough to compare models later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    /// The name in the user's config.
    pub name: String,
    /// The agent program and its version.
    pub program: String,
    pub model: String,
    /// Whoever trained the base model.
    pub family: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trace {
    pub id: String,
    pub date: String,
    pub saved: bool,
}

/// One agent session. `None` means the agent did not say, which is never zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<Trace>,
    /// Whether the session ended by itself. Older ledgers only have the following failure to tell us.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<bool>,
    pub role: Role,
    pub agent: Agent,
    /// A hash of the instructions it was given.
    pub instructions: String,
    pub took: Seconds,
    pub tokens: Option<Tokens>,
    /// In millionths of a US dollar.
    pub cost: Option<u64>,
    /// Defects a reviewer named. `None` for a writer.
    pub findings: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seconds(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    /// The part of `input` that was read from a cache.
    pub cached: u64,
}
