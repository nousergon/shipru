//! GitHub: issues in, pull requests, comments and verdicts out.

mod http;
mod linear;
mod register;
mod rules;
mod sign_in;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    fs::File,
    io::{Read, Seek, Write as _},
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use shipru_core::{Draft, ItemId, LINEAR, Ours, spec};
use tracing::warn;

pub(crate) use self::http::web;
pub use self::{
    http::GithubLimit,
    linear::{API as LINEAR_API, Linear},
    register::Registration,
    sign_in::{App, SignIn},
};

/// How long each of the operator's programs may take. It may have to wait for GitHub's own checks.
const TOLD: Duration = Duration::from_secs(600);
/// How many characters of a verdict it gets. Linux takes no variable above 128 KiB.
const TEXT: usize = 30_000;
/// How much of a permanent refusal's reason is kept.
const SAID: usize = 2_000;
/// BSD sysexits.h: the program cannot take this verdict.
const EX_DATAERR: i32 = 65;
/// GitHub's address for programs.
pub const API: &str = "https://api.github.com";
use self::{
    http::{Http, trouble},
    sign_in::Purpose,
};
use crate::{
    engine::{Blocked, Delivery, Hub, Issue, Offer, Pull, PullState, RELABEL, Told, Trouble, Visibility},
    git::{self, Remote, Repo},
    workshop::{Source, tail},
};

/// The name of our verdict on a commit. GitHub's rules can require it.
pub const VERDICT: &str = "Shipru review";

/// Who merges what is in a merge queue.
const QUEUE_BOT: &str = "github-merge-queue";

const BOT_SUFFIX: &str = "[bot]";

/// The kind of an account in Linear, next to GitHub's `User` and `Bot`.
const LINEAR_USER: &str = "Linear";

/// How long an answer about someone's access is believed.
const BELIEVED: Duration = Duration::from_secs(600);

/// How much of a failed check's log the next writer sees.
const LOG: usize = 6_000;

/// How much of what people want otherwise the next writer sees.
const ASKED: usize = 20_000;

const ISSUE: &str = "
fragment issue on Issue {
  number title body state
  issueDependenciesSummary { blockedBy }
  labels(first: 100) { nodes { name } }
  userContentEdits(first: 50) { nodes { editedAt editor { login __typename } } }
  timelineItems(last: 100, itemTypes: [LABELED_EVENT, RENAMED_TITLE_EVENT]) { nodes {
    __typename
    ... on LabeledEvent { id createdAt label { name } actor { login __typename } }
    ... on RenamedTitleEvent { createdAt actor { login __typename } }
  } }
}";

// GitHub counts a question by what it could return, and an app has a number of points an hour. So these ask for small
// pages, one point each.
const READY: &str = "
query($owner: String!, $name: String!, $label: String!, $after: String) {
  repository(owner: $owner, name: $name) {
    issues(labels: [$label], states: OPEN, first: 10, after: $after) {
      nodes { ...issue }
      pageInfo { hasNextPage endCursor }
    }
  }
}";

const OFFERS: &str = "
query($owner: String!, $name: String!, $label: String!, $after: String) {
  repository(owner: $owner, name: $name) {
    defaultBranchRef { name }
    offers: pullRequests(labels: [$label], states: OPEN, first: 5, after: $after) { pageInfo { hasNextPage endCursor } nodes {
      number title body headRefName headRefOid baseRefName isDraft isCrossRepository
      author { login __typename }
      baseChanges: timelineItems(last: 1, itemTypes: [BASE_REF_CHANGED_EVENT]) { nodes {
        ... on BaseRefChangedEvent { id }
      } }
      labels(first: 100) { nodes { name } }
      userContentEdits(first: 50) { nodes { editedAt editor { login __typename } } }
      timelineItems(last: 100, itemTypes: [LABELED_EVENT, RENAMED_TITLE_EVENT]) { nodes {
        __typename
        ... on LabeledEvent { id createdAt label { name } actor { login __typename } }
        ... on RenamedTitleEvent { createdAt actor { login __typename } }
      } }
      commits(last: 100) { nodes { commit { message } } }
      files(first: 100) { nodes { path } }
      closingIssuesReferences(first: 5) { nodes { url
        title body
        userContentEdits(first: 50) { nodes { editedAt editor { login __typename } } }
        timelineItems(last: 50, itemTypes: [RENAMED_TITLE_EVENT]) { nodes {
          __typename
          ... on RenamedTitleEvent { createdAt actor { login __typename } }
        } }
      } }
    } }
  }
}";

const ITEM: &str = "
query($owner: String!, $name: String!, $trackerOwner: String!, $tracker: String!, $number: Int!, $here: Boolean!, $branch: String!, $ref: String!) {
  viewer { login }
  tracker: repository(owner: $trackerOwner, name: $tracker) @include(if: $here) { issue(number: $number) { ...issue } }
  repository(owner: $owner, name: $name) {
    squashMergeAllowed mergeCommitAllowed
    defaultBranchRef { name }
    ref(qualifiedName: $ref) { target { oid } }
    pullRequests(headRefName: $branch, last: 20) { nodes {
      id number state headRefOid closedAt isDraft isCrossRepository
      mergeCommit { oid } mergedBy { login } autoMergeRequest { enabledAt } mergeQueueEntry { id }
    } }
  }
}";

/// A request that its author dismissed is not among them.
const WISHES: &str = "
query($pull: ID!) {
  node(id: $pull) { ... on PullRequest { reviews(last: 50, states: [CHANGES_REQUESTED]) { nodes {
    authorCanPushToRepository body author { login } comments(first: 50) { nodes { path line body } }
  } } } }
}";

const CHECKS: &str = "
query($pull: ID!, $after: String) {
  viewer { login }
  node(id: $pull) { ... on PullRequest {
    mergeable mergeStateStatus baseRefOid
    latestOpinionatedReviews(first: 50, writersOnly: true) { nodes {
      state body commit { oid } author { login } comments(first: 50) { nodes { path line body } }
    } }
    timelineItems(last: 1, itemTypes: [
      PULL_REQUEST_COMMIT, AUTO_MERGE_ENABLED_EVENT, AUTO_MERGE_DISABLED_EVENT,
      ADDED_TO_MERGE_QUEUE_EVENT, REMOVED_FROM_MERGE_QUEUE_EVENT
    ]) { nodes {
      __typename
      ... on AutoMergeDisabledEvent { actor { login } }
      ... on RemovedFromMergeQueueEvent { actor { login } reason }
    } }
    commits(last: 1) { nodes { commit { oid statusCheckRollup { contexts(first: 100, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes {
        ... on CheckRun { name conclusion databaseId required: isRequired(pullRequestId: $pull) }
        ... on StatusContext { name: context conclusion: state required: isRequired(pullRequestId: $pull) }
      }
    } } } } }
  } }
}";

const VISIBLE: &str = "
query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { visibility } }";

/// How the checks went without the change: on the code that it was tried with, and on the newest.
const BASE: &str = "
query($owner: String!, $name: String!, $base: GitObjectID!, $after: String, $more: Boolean = false) {
  repository(owner: $owner, name: $name) {
    then: object(oid: $base) { ...checks }
    now: defaultBranchRef @skip(if: $more) { target { ...checks } }
  }
}
fragment checks on Commit { oid statusCheckRollup { contexts(first: 100, after: $after) {
  pageInfo { hasNextPage endCursor }
  nodes {
    ... on CheckRun { name conclusion }
    ... on StatusContext { name: context conclusion: state }
  }
} } }";

const ASSOCIATED: &str = "
query($owner: String!, $name: String!, $sha: GitObjectID!, $after: String) {
  repository(owner: $owner, name: $name) { object(oid: $sha) { ... on Commit {
    associatedPullRequests(first: 100, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes { id merged mergeCommit { oid } }
    }
  } } }
}";

const CLOSING: &str = "
query($id: ID!, $after: String) {
  node(id: $id) { ... on PullRequest { closingIssuesReferences(first: 100, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes { id }
  } } }
}";

const LABELS: &str = "
query($id: ID!, $after: String) {
  node(id: $id) { ... on Issue { labels(first: 100, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes { name }
  } } }
}";

const MERGE: &str = "
mutation($pull: ID!, $head: GitObjectID!, $method: PullRequestMergeMethod) {
  enablePullRequestAutoMerge(input: { pullRequestId: $pull, expectedHeadOid: $head, mergeMethod: $method }) {
    clientMutationId
  }
}";

const DO_NOT_MERGE: &str = "
mutation($pull: ID!) { disablePullRequestAutoMerge(input: { pullRequestId: $pull }) { clientMutationId } }";

const LEAVE_QUEUE: &str = "
mutation($pull: ID!) { dequeuePullRequest(input: { id: $pull }) { clientMutationId } }";

pub struct Labels {
    /// On an issue to work on.
    pub ready: String,
    /// For a pull request that only a person may merge.
    pub held: Option<String>,
    /// These go from an issue to its pull request.
    pub copied: Vec<String>,
    /// On somebody else's pull request, for a review.
    pub review: Option<String>,
    /// What tells whose models wrote such a pull request, and their family.
    pub written_by: BTreeMap<String, String>,
}

pub struct Github {
    http: Http,
    sign_in: SignIn,
    /// Each repository and all accounts whose label counts there without GitHub access.
    repos: Vec<(String, Vec<String>)>,
    /// A repository whose issues may ask for a change in any of `repos`.
    tracker: Option<String>,
    labels: Labels,
    sections: BTreeMap<String, String>,
    linear: Option<Linear>,
    /// The same for people in Linear, by the address of their account.
    people: Vec<String>,
    /// Where our copies of the code are.
    folder: PathBuf,
    verdict_command: Vec<String>,
    text_command: Vec<String>,
    access: Mutex<HashMap<(String, String), (bool, Instant)>>,
}

impl Github {
    /// `api` is `https://api.github.com`, except in a test.
    pub fn new(
        api: &str,
        sign_in: SignIn,
        mut repos: Vec<(String, Vec<String>)>,
        tracker: Option<&str>,
        labels: Labels,
        trusted: &[String],
        folder: PathBuf,
    ) -> Self {
        for (repo, accounts) in &mut repos {
            repo.make_ascii_lowercase();
            accounts.extend_from_slice(trusted);
        }
        Self {
            http: Http::new("GitHub", api),
            sign_in,
            repos,
            tracker: tracker.map(str::to_lowercase),
            labels,
            sections: BTreeMap::new(),
            linear: None,
            people: vec![],
            folder,
            verdict_command: vec![],
            text_command: vec![],
            access: Mutex::default(),
        }
    }

    /// Only the worker keeps GitHub's hourly limits beside the ledger.
    pub fn record_limits(&mut self) {
        self.http.record_limits(&self.folder);
    }

    fn repos(&self) -> impl Iterator<Item = &str> {
        self.repos.iter().map(|(name, _)| name.as_str())
    }

    /// Takes issues from there too. The label of these people counts, by the address of their account.
    pub fn listen_to(&mut self, linear: Linear, people: Vec<String>) {
        self.linear = Some(linear);
        self.people = people;
    }

    pub(crate) fn require_sections(&mut self, sections: BTreeMap<String, String>) {
        self.sections = sections;
    }

    /// A program of the operator's gets every verdict too.
    pub fn tell_verdicts_to(&mut self, command: Vec<String>) {
        self.verdict_command = command;
    }

    /// A program of the operator's rewrites each text before it goes out.
    pub fn filter_text_with(&mut self, command: Vec<String>) {
        self.text_command = command;
    }

    fn filtered(&self, text: &str) -> Result<String, Trouble> {
        let Some((program, args)) = self.text_command.split_first() else {
            return Ok(text.to_owned());
        };
        let failed = |step: &str| {
            warn!("text_command: {step}");
            trouble(Ours::Refused, format!("text_command: {step}"))
        };
        let mut input = tempfile::tempfile().map_err(|_| failed("could not open stdin"))?;
        input
            .write_all(text.as_bytes())
            .and_then(|()| input.rewind())
            .map_err(|_| failed("could not write stdin"))?;
        let (status, mut said) = run(Command::new(program).args(args).stdin(input)).map_err(failed)?;
        if !status.success() {
            return Err(failed(&status.to_string()));
        }
        let mut output = String::new();
        said.rewind()
            .and_then(|()| said.read_to_string(&mut output))
            .map_err(|_| failed(&format!("{status}, unreadable output")))?;
        if output.trim().is_empty() && !text.trim().is_empty() {
            return Err(failed(&format!("{status}, empty output")));
        }
        Ok(output)
    }

    /// Linear, if the issue is there.
    fn linear(&self, id: &ItemId) -> Result<Option<&Linear>, Trouble> {
        if !id.tracker().starts_with(LINEAR) {
            return Ok(None);
        }
        let missing = || {
            trouble(
                Ours::Refused,
                format!("{id} is in Linear, which the settings don't have"),
            )
        };
        self.linear.as_ref().ok_or_else(missing).map(Some)
    }

    /// What `shipru doctor` says about Linear, if the settings have it.
    pub fn linear_problems(&self) -> Option<Result<Vec<String>, Trouble>> {
        self.linear.as_ref().map(Linear::unknown_teams)
    }

    fn token(&self, repo: &str, purpose: Purpose) -> Result<String, Trouble> {
        self.sign_in.token(&self.http, repo, purpose)
    }

    /// Everything about an item, in one question.
    fn look(&self, id: &ItemId) -> Result<Repository, Trouble> {
        let (owner, name) = id.repo().split_once('/').unwrap_or_default();
        let (tracker_owner, tracker) = id.tracker().split_once('/').unwrap_or_default();
        let branch = git::branch(&id.key());
        let linear = self.linear(id)?;
        let variables = json!({
            "owner": owner, "name": name, "trackerOwner": tracker_owner, "tracker": tracker,
            "number": id.number(), "here": linear.is_none(), "ref": format!("refs/heads/{branch}"), "branch": branch,
        });
        let mut at = self.ask(id.repo(), &format!("{ITEM}{ISSUE}"), &variables)?;
        if let Some(linear) = linear {
            at.issue = linear.issue(id)?;
        }
        Ok(at)
    }

    fn ask(&self, repo: &str, query: &str, variables: &Value) -> Result<Repository, Trouble> {
        let mut data = self.http.graphql(&self.token(repo, Purpose::Read)?, query, variables)?;
        // The issue may come from another repository than the rest.
        if let Some(issue) = data.pointer_mut("/tracker/issue").map(Value::take) {
            data["repository"]["issue"] = issue;
        }
        data["repository"]["viewer"] = data["viewer"].take();
        serde_json::from_value(data["repository"].take())
            .map_err(|_| trouble(Ours::Unreachable, "serde_json::Error in Github::ask".into()))
    }

    fn any_page<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        query: &str,
        mut variables: Value,
        path: &str,
        matches: impl Fn(T) -> Result<bool, Trouble>,
    ) -> Result<bool, Trouble> {
        let mut seen = HashSet::new();
        loop {
            let data = self
                .http
                .graphql_with(token, query, &variables, false)
                .map_err(bug_read_failed)?;
            let page = data.pointer(path).ok_or_else(incomplete_bug)?;
            let Page { nodes, page_info } = Page::<T>::deserialize(page).map_err(|_| incomplete_bug())?;
            for node in nodes {
                if matches(node)? {
                    return Ok(true);
                }
            }
            if !page_info.has_next_page {
                return Ok(false);
            }
            let cursor = page_info
                .end_cursor
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(incomplete_bug)?;
            if !seen.insert(cursor.clone()) {
                return Err(incomplete_bug());
            }
            variables["after"] = cursor.into();
        }
    }

    /// An issue asks for a change in its own repository, and one in Linear in its team's. In Linear and in the shared
    /// tracker, a line like `Repo: owner/name` may name another.
    fn id(&self, tracker: &str, issue: &IssueNode) -> Option<ItemId> {
        let usual = self.linear.as_ref().and_then(|linear| linear.repo(tracker));
        let repo = match self.named(tracker, issue) {
            Some(name) => name.trim().trim_matches('`').to_lowercase(),
            None => usual.unwrap_or(tracker).to_owned(),
        };
        let id = format!("{tracker}#{}:{repo}", issue.number);
        self.repos()
            .any(|known| known == repo)
            .then(|| id.parse().ok())
            .flatten()
    }

    fn named<'a>(&self, tracker: &str, issue: &'a IssueNode) -> Option<&'a str> {
        if self.tracker.as_deref() != Some(tracker)
            && self.linear.as_ref().and_then(|linear| linear.repo(tracker)).is_none()
        {
            return None;
        }
        issue.body.lines().find_map(|line| line.trim().strip_prefix("Repo:"))
    }

    /// The pull request for this round of work. One that ended before the label was put on belongs to the last round.
    fn current<'a>(&self, at: &'a Repository) -> Option<&'a PullNode> {
        let label = at.issue.as_ref().and_then(|issue| issue.label(&self.labels.ready));
        let since = label.map(|label| label.created_at.as_str()).unwrap_or_default();
        let pulls = at.pull_requests.as_ref()?;
        pulls.nodes.iter().rev().find(|pull| {
            // Anyone can use our branch's name in their own fork.
            !pull.is_cross_repository && (pull.state == "OPEN" || pull.closed_at.as_deref() >= Some(since))
        })
    }

    fn open(&self, id: &ItemId) -> Result<(Repository, PullNode), Trouble> {
        let at = self.look(id)?;
        let pull = self.current(&at).cloned();
        let pull = pull.ok_or_else(|| trouble(Ours::Refused, format!("{id} has no pull request")))?;
        Ok((at, pull))
    }

    fn label(&self, id: &ItemId, labels: &[String]) -> Result<(), Trouble> {
        let (_, pull) = self.open(id)?;
        let token = self.token(id.repo(), Purpose::Talk)?;
        self.post_labels(id, pull.number, &token, labels)
    }

    fn post_labels(&self, id: &ItemId, number: u64, token: &str, labels: &[String]) -> Result<(), Trouble> {
        let path = format!("/repos/{}/issues/{number}/labels", id.repo());
        self.http.post(token, &path, &json!({ "labels": labels })).map(drop)
    }

    fn copied(&self, labels: &[String]) -> Vec<String> {
        labels
            .iter()
            .filter(|label| self.labels.copied.contains(label))
            .cloned()
            .collect()
    }

    /// One that was deleted or moved, or that names another repository by now, is as good as closed.
    fn tracked_issue(&self, id: &ItemId) -> Result<Option<IssueNode>, Trouble> {
        let issue = self.look(id)?.issue;
        Ok(issue.filter(|issue| self.id(id.tracker(), issue).as_ref() == Some(id)))
    }

    fn problem(&self, id: &ItemId, issue: &IssueNode) -> Result<Option<shipru_core::Issue>, Trouble> {
        let Some(label) = issue.label(&self.labels.ready) else {
            return Ok(None);
        };
        let stranger = self.stranger(id, label, &issue.user_content_edits, &issue.timeline_items)?;
        Ok(stranger
            .or_else(|| shipru_core::Issue::missing_from(&issue.body))
            .or_else(|| {
                let labels = &issue.labels.nodes;
                self.sections
                    .iter()
                    .filter(|(name, _)| labels.iter().any(|label| label.name.eq_ignore_ascii_case(name)))
                    .find_map(|(_, heading)| shipru_core::Issue::missing_section(&issue.body, heading))
            }))
    }

    /// Whether somebody who may not change the repository labelled it, or changed its words since.
    fn stranger(
        &self,
        id: &ItemId,
        label: &Happened,
        edits: &Nodes<Edit>,
        happened: &Nodes<Happened>,
    ) -> Result<Option<shipru_core::Issue>, Trouble> {
        if !self.may_change(id, label.actor.as_ref())? {
            return Ok(Some(shipru_core::Issue::LabelledByStranger));
        }
        let edits = edits.nodes.iter().map(|edit| (&edit.edited_at, &edit.editor));
        let renames = happened.nodes.iter().filter(|event| event.is("RenamedTitleEvent"));
        for (at, by) in edits.chain(renames.map(|event| (&event.created_at, &event.actor))) {
            if *at > label.created_at && !self.may_change(id, by.as_ref())? {
                return Ok(Some(shipru_core::Issue::ChangedAfterLabel));
            }
        }
        Ok(None)
    }

    /// Whether this account may change the repository anyway.
    fn may_change(&self, id: &ItemId, who: Option<&Actor>) -> Result<bool, Trouble> {
        let Some(who) = who else { return Ok(false) };
        if who.kind == LINEAR_USER {
            return Ok(self.people.iter().any(|email| email.eq_ignore_ascii_case(&who.login)));
        }
        let bot = who.kind == "Bot";
        if !bot && who.login.to_ascii_lowercase().ends_with(BOT_SUFFIX) {
            return Ok(false);
        }
        let login = if bot {
            format!("{}{BOT_SUFFIX}", who.login)
        } else {
            who.login.clone()
        };
        let accounts = self.repos.iter().find(|(repo, _)| repo == id.repo());
        if accounts.is_some_and(|(_, accounts)| accounts.iter().any(|name| name.eq_ignore_ascii_case(&login))) {
            return Ok(true);
        }
        if bot {
            return Ok(false);
        }
        // GitHub permissions still belong to the repository where the label or edit happened.
        let repo = id.tracker();
        let entry = (repo.to_owned(), login);
        let known = |access: &HashMap<_, (bool, Instant)>| {
            let (may, asked) = access.get(&entry)?;
            (asked.elapsed() < BELIEVED).then_some(*may)
        };
        if let Some(may) = known(&self.access.lock().unwrap_or_else(PoisonError::into_inner)) {
            return Ok(may);
        }
        let token = self.token(repo, Purpose::Read)?;
        let answer = self
            .http
            .get(&token, &format!("/repos/{repo}/collaborators/{}/permission", entry.1))?;
        let may = matches!(answer["permission"].as_str(), Some("admin" | "write"));
        let mut access = self.access.lock().unwrap_or_else(PoisonError::into_inner);
        access.insert(entry, (may, Instant::now()));
        Ok(may)
    }

    fn describe(&self, node: IssueNode, problem: Option<shipru_core::Issue>) -> Issue {
        Issue {
            label: node.label(&self.labels.ready).map(Happened::key),
            title: node.title,
            body: node.body,
            labels: node.labels.nodes.into_iter().map(|label| label.name).collect(),
            open: node.state == "OPEN",
            blocked: node.dependencies.blocked_by > 0,
            problem,
            offered: false,
            dependabot: false,
            linked: vec![],
            pull: None,
            wishes: vec![],
            given_up: vec![],
            issue_changed: false,
            answers: String::new(),
            heard: vec![],
        }
    }
}

impl Github {
    fn list_ready(&self, place: &str, unknown: impl Fn(&IssueNode)) -> Result<Vec<(ItemId, Issue)>, Trouble> {
        let issues = match &self.linear {
            Some(linear) if place.starts_with(LINEAR) => linear.ready(place, &self.labels.ready)?,
            _ => self.labelled(place)?,
        };
        let mut ready = vec![];
        for issue in issues {
            match self.id(place, &issue) {
                Some(id) => ready.push((id, self.describe(issue, None))),
                None => unknown(&issue),
            }
        }
        Ok(ready)
    }

    /// Use the tracker address only for the reply. Never admit it as a fallback repository.
    fn stop_unknown(&self, place: &str, issue: &IssueNode) -> Result<(), Trouble> {
        let ready = &self.labels.ready;
        if issue.state != "OPEN" || !has_label(ready, &issue.labels) {
            return Ok(());
        }
        if self.named(place, issue).is_none() {
            issue.warn_unknown_repo(place);
            return Ok(());
        }
        let label = issue.labelling(ready)?;
        let id: ItemId = format!("{place}#{}", issue.number)
            .parse()
            .map_err(|_| trouble(Ours::Unreachable, "invalid issue address".into()))?;
        let label = label.key();
        let mark = format!("unknown-repo-{label}");
        if !self.has_comment(&id, &mark)? {
            let reason = "the line `Repo:` names no repository it works in";
            let text = format!(
                "Shipru stopped because {reason}. Write only `Repo: owner/name` on that line.\n\nTo retry, {RELABEL}."
            );
            self.comment(&id, &mark, &text)?;
            warn!(place, issue = issue.number, "Shipru stopped because {reason}");
        }
        self.remove_ready(&id, &label, None)
    }

    /// Check the label and the requested repository again. A reply may already have led to an edit.
    fn remove_ready(&self, id: &ItemId, label: &str, target: Option<&ItemId>) -> Result<(), Trouble> {
        let ready = &self.labels.ready;
        let linear = self.linear(id)?;
        let current = match linear {
            Some(source) => source.issue(id)?,
            None => self.look(id)?.issue,
        };
        let Some(issue) = current.filter(|node| node.state == "OPEN" && has_label(ready, &node.labels)) else {
            return Ok(());
        };
        if self.id(id.tracker(), &issue).as_ref() != target
            || (target.is_none() && self.named(id.tracker(), &issue).is_none())
        {
            return Ok(());
        }
        let before = issue.labelling(ready)?;
        if before.key() != label {
            return Ok(());
        }
        if let Some(source) = linear {
            return source.remove_label(id, &issue.labels, ready);
        }
        let token = self.token(id.tracker(), Purpose::Talk)?;
        let name: String = url::form_urlencoded::byte_serialize(ready.as_bytes()).collect();
        let name = name.replace('+', "%20");
        let path = format!("/repos/{}/issues/{}/labels/{name}", id.tracker(), id.number());
        if !self.http.delete(&token, &path)? {
            return Ok(());
        }

        // GitHub deletes by name. A new request between the look and the DELETE goes with it.
        let Some(after) = self.look(id)?.issue.filter(|issue| {
            issue.state == "OPEN"
                && target.is_none_or(|expected| self.id(id.tracker(), issue).as_ref() == Some(expected))
        }) else {
            return Ok(());
        };
        let latest = after.labelling(ready)?;
        if latest.created_at < before.created_at {
            return Err(trouble(Ours::Unreachable, "GitHub returned stale label events".into()));
        }
        if !has_label(ready, &after.labels) && latest.id != before.id {
            let mark = format!("lost-{}", latest.id);
            if !self.has_comment(id, &mark)? {
                self.comment(id, &mark, "Shipru removed your new ready label. Please add it again.")?;
            }
        }
        Ok(())
    }

    /// The open issues with the ready label.
    fn labelled(&self, repo: &str) -> Result<Vec<IssueNode>, Trouble> {
        let (owner, name) = repo.split_once('/').unwrap_or_default();
        let mut found = vec![];
        let mut after = None;
        loop {
            let variables = json!({ "owner": owner, "name": name, "label": self.labels.ready, "after": after });
            let Some(issues) = self.ask(repo, &format!("{READY}{ISSUE}"), &variables)?.issues else {
                return Ok(found);
            };
            found.extend(issues.nodes);
            after = issues.page_info.end_cursor;
            if !issues.page_info.has_next_page {
                return Ok(found);
            }
        }
    }

    fn offers_in(&self, repo: &str) -> Result<Vec<(ItemId, Offer)>, Trouble> {
        let Some(label) = &self.labels.review else {
            return Ok(vec![]);
        };
        let (owner, name) = repo.split_once('/').unwrap_or_default();
        let (mut found, mut after) = (vec![], None);
        loop {
            let variables = json!({ "owner": owner, "name": name, "label": label, "after": after });
            let at = self
                .ask(repo, OFFERS, &variables)
                .map_err(|error| trouble(error.what, "GitHub could not read the offer list".into()))?;
            let missing = |what: &str| trouble(Ours::Unreachable, format!("GitHub did not return {what} for offers"));
            let page = at.offers.ok_or_else(|| missing("the list"))?;
            if !page.nodes.is_empty() {
                let default = at.default_branch_ref.ok_or_else(|| missing("the default branch"))?;
                found.extend(page.nodes.into_iter().map(|node| {
                    let off_default = node.base_ref_name != default.name;
                    (node, off_default)
                }));
            }
            if !page.page_info.has_next_page {
                break;
            }
            after = Some(page.page_info.end_cursor.ok_or_else(|| missing("the next cursor"))?);
        }
        let mut offers = vec![];
        for (node, off_default) in found {
            let Some(event) = labelled(label, &node.labels, &node.timeline_items) else {
                continue;
            };
            let Ok(id) = format!("{repo}#{}", node.number).parse() else {
                continue;
            };
            // A branch of the same name in a fork does not belong to our item.
            let origin = if !node.is_cross_repository
                && let Some(key) = node.head_ref_name.strip_prefix(&git::branch(""))
            {
                let Some(item) = branch_item(&id, key) else {
                    continue;
                };
                Some(item)
            } else {
                None
            };
            let problem = self.stranger(&id, event, &node.user_content_edits, &node.timeline_items)?;
            let mut words = if origin.is_some() {
                String::new()
            } else {
                format!("{}\n{}", node.head_ref_name, node.body)
            };
            for commit in &node.commits.nodes {
                let _ = write!(words, "\n{}", commit.commit.message);
            }
            let words = words.to_lowercase();
            let wrote = self
                .labels
                .written_by
                .iter()
                .filter(|(text, _)| words.contains(&text.to_lowercase()));
            let mut families: Vec<String> = wrote.map(|(_, family)| family.clone()).collect();
            families.sort();
            families.dedup();
            let mut body = node.body;
            let mut linked = vec![];
            let mut closes = vec![];
            for issue in node.closes.nodes {
                closes.push(issue.url);
                // Whoever asked for the review didn't see these words.
                let unseen = self.stranger(&id, event, &issue.user_content_edits, &issue.timeline_items)?;
                if unseen.is_some() {
                    continue;
                }
                let _ = write!(body, "{}{}\n\n{}", spec::CLOSES, issue.title, issue.body);
                linked.push(issue.body);
            }
            let issue = Issue {
                label: Some(event.key()),
                title: node.title,
                body,
                labels: node.labels.nodes.into_iter().map(|label| label.name).collect(),
                open: true,
                blocked: false,
                problem,
                offered: true,
                dependabot: dependabot(&node.author),
                linked,
                pull: Some(id.number()),
                wishes: vec![],
                given_up: vec![],
                issue_changed: false,
                answers: String::new(),
                heard: vec![],
            };
            offers.push((
                id,
                Offer {
                    origin,
                    issue,
                    head: node.head_ref_oid,
                    base: node.base_ref_name,
                    base_change: node.base_changes.nodes.into_iter().next().map(|change| change.id),
                    off_default,
                    follow: !node.is_draft && !node.is_cross_repository,
                    families,
                    closes,
                    files: node.files.nodes.into_iter().map(|file| file.path).collect(),
                },
            ));
        }
        Ok(offers)
    }
}

impl Visibility for &Github {
    fn public(&self, repo: &str) -> Result<bool, Trouble> {
        let (owner, name) = repo.split_once('/').unwrap_or_default();
        let token = self.token(repo, Purpose::Read)?;
        let answer = self
            .http
            .graphql(&token, VISIBLE, &json!({ "owner": owner, "name": name }))?;
        Ok(answer["repository"]["visibility"] == "PUBLIC")
    }
}

impl Hub for &Github {
    fn places(&self) -> Vec<String> {
        let elsewhere = self
            .tracker
            .iter()
            .filter(|tracker| !self.repos().any(|repo| repo == *tracker));
        let teams = self.linear.iter().flat_map(Linear::trackers);
        self.repos()
            .map(str::to_owned)
            .chain(elsewhere.cloned())
            .chain(teams.cloned())
            .collect()
    }

    fn busy(&self) -> Vec<String> {
        let mut places = self.places();
        let ready = json!([self.labels.ready]);
        let review = self.labels.review.as_ref().map_or_else(String::new, |label| {
            format!(
                "pullRequests(labels: {}, states: OPEN) {{ totalCount }}",
                json!([label])
            )
        });
        let mut query = String::from("query {");
        for (at, place) in places
            .iter()
            .enumerate()
            .filter(|(_, place)| !place.starts_with(LINEAR))
        {
            let (owner, name) = place.split_once('/').unwrap_or_default();
            let (owner, name) = (json!(owner), json!(name));
            let _ = write!(
                query,
                " p{at}: repository(owner: {owner}, name: {name}) {{
                    issues(labels: {ready}, states: OPEN) {{ totalCount }}
                    {review}
                }}"
            );
        }
        query.push('}');
        let any = self.repos().next().unwrap_or_default();
        let token = self.token(any, Purpose::Read);
        // Without an answer every place is asked, and says itself what is wrong.
        if let Ok(counts) = token.and_then(|token| self.http.graphql(&token, &query, &json!({}))) {
            let mut at = 0..;
            places.retain(|_| {
                let count = &counts[format!("p{}", at.next().unwrap_or_default())];
                count["issues"]["totalCount"] != 0
                    || count["pullRequests"]["totalCount"]
                        .as_u64()
                        .is_some_and(|open| open > 0)
            });
        }
        places
    }

    fn offers(&self, place: &str) -> Result<Vec<(ItemId, Offer)>, Trouble> {
        if self.repos().any(|repo| repo == place) {
            self.offers_in(place)
        } else {
            Ok(vec![])
        }
    }

    fn offer(&self, id: &ItemId) -> Result<Option<Offer>, Trouble> {
        let mut offers = self.offers_in(id.repo())?.into_iter();
        Ok(offers.find(|(other, _)| other == id).map(|(_, offer)| offer))
    }

    fn offer_merged(&self, id: &ItemId) -> Result<bool, Trouble> {
        // A merged pull request won't be in the open offers.
        let path = format!("/repos/{}/pulls/{}", id.repo(), id.number());
        let pull = self
            .token(id.repo(), Purpose::Read)
            .and_then(|token| self.http.get(&token, &path))
            .map_err(|error| {
                trouble(
                    error.what,
                    "GitHub could not read the merge state of a rival offer".into(),
                )
            })?;
        pull["merged"].as_bool().ok_or_else(|| {
            trouble(
                Ours::Unreachable,
                "GitHub did not return the merge state of a rival offer".into(),
            )
        })
    }

    fn ready(&self, place: &str) -> Result<Vec<(ItemId, Issue)>, Trouble> {
        self.list_ready(place, |issue| issue.warn_unknown_repo(place))
    }

    fn ready_for_work(&self, place: &str, fault: &dyn Fn(Ours)) -> Result<Vec<(ItemId, Issue)>, Trouble> {
        self.list_ready(place, |issue| {
            if let Err(error) = self.stop_unknown(place, issue) {
                warn!(place, issue = issue.number, fault = ?error.what, "can't stop issue");
                fault(error.what);
            }
        })
    }

    fn issue(&self, id: &ItemId) -> Result<Issue, Trouble> {
        let Some(issue) = self.tracked_issue(id)? else {
            return Ok(Issue::default());
        };
        let problem = self.problem(id, &issue)?;
        Ok(self.describe(issue, problem))
    }

    fn end_request(&self, id: &ItemId, label: &str) -> Result<(), Trouble> {
        if !self.removes_ready(id) {
            return Ok(());
        }
        self.remove_ready(id, label, Some(id))
    }

    fn pushed(&self, id: &ItemId) -> Result<Option<String>, Trouble> {
        Ok(self.look(id)?.branch.map(|branch| branch.target.oid))
    }

    fn push(&self, id: &ItemId, head: &str, workflows: bool) -> Result<bool, Trouble> {
        // GitHub was asked to merge the last commit. It must not take this one before it has passed too.
        self.call_off(id)?;
        let repo = Repo::open(&self.folder, id.repo())?;
        let purpose = if workflows {
            Purpose::PushWorkflows
        } else {
            Purpose::Push
        };
        let remote = Remote {
            token: Some(self.token(id.repo(), purpose)?),
            ..address(id.repo())
        };
        repo.push(&remote, &id.key(), head)
    }

    fn pull(&self, id: &ItemId) -> Result<Option<Pull>, Trouble> {
        let at = self.look(id)?;
        let Some(pull) = self.current(&at) else {
            return Ok(None);
        };
        let state = match (pull.state.as_str(), &pull.merge_commit) {
            ("OPEN", _) => PullState::Open,
            ("MERGED", Some(commit)) => PullState::Merged {
                commit: commit.oid.clone(),
                automatic: pull.merged_by.as_ref().is_some_and(|by| {
                    let us = at.viewer.as_ref().map(|us| plain(&us.login));
                    plain(&by.login) == QUEUE_BOT || Some(plain(&by.login)) == us
                }),
            },
            _ => PullState::Closed,
        };
        Ok(Some(Pull {
            number: pull_number(Some(pull.number))?,
            head: pull.head_ref_oid.clone(),
            state,
            is_draft: pull.is_draft.unwrap_or(false),
        }))
    }

    fn open_pull(&self, id: &ItemId, title: &str, text: &str, labels: &[String]) -> Result<u64, Trouble> {
        let text = self.filtered(text)?;
        let base = self.look(id)?.default_branch_ref.map(|branch| branch.name);
        let pull = json!({ "title": title, "body": text, "head": git::branch(&id.key()), "base": base });
        let token = self.token(id.repo(), Purpose::Talk)?;
        let opened = self.http.post(&token, &format!("/repos/{}/pulls", id.repo()), &pull)?;
        let number = pull_number(opened["number"].as_u64())?;
        // Checks start at once. The verdict tries again if this fails.
        let copied = self.copied(labels);
        if !copied.is_empty() {
            let _ = self.post_labels(id, number, &token, &copied);
        }
        Ok(number)
    }

    fn has_verdict(&self, id: &ItemId, head: &str) -> Result<bool, Trouble> {
        let token = self.token(id.repo(), Purpose::Read)?;
        let commit = format!("/repos/{}/commits/{head}", id.repo());
        let (path, list) = match &self.sign_in {
            SignIn::App(_) => ("check-runs?per_page=100&filter=latest", "check_runs"),
            SignIn::Token(_) => ("status?per_page=100", "statuses"),
        };
        let answer = self.http.get(&token, &format!("{commit}/{path}"))?;
        let empty = vec![];
        let passed = |entry: &Value| match &self.sign_in {
            // Another app may use the same name.
            SignIn::App(app) => entry["name"] == VERDICT && entry["conclusion"] == "success" && app.is(&entry["app"]),
            SignIn::Token(_) => entry["context"] == VERDICT && entry["state"] == "success",
        };
        Ok(answer[list].as_array().unwrap_or(&empty).iter().any(passed))
    }

    fn tells(&self) -> bool {
        !self.verdict_command.is_empty()
    }

    fn tell(&self, id: &ItemId, told: &Told) -> Result<Delivery, Trouble> {
        let Some((program, args)) = self.verdict_command.split_first() else {
            return Ok(Delivery::Delivered);
        };
        let failed = |step: &str| trouble(Ours::Refused, format!("verdict_command: {step}"));
        let text = self.filtered(&told.text)?;
        let (status, mut said) = run(Command::new(program)
            .args(args)
            .env("REPO", id.repo())
            .env("PULL", told.pull.to_string())
            .env("HEAD", &told.head)
            .env("VERDICT", if told.passed { "PASS" } else { "FAIL" })
            .env("REVIEWER", &told.reviewer)
            .env("WRITERS", told.writers.join(" "))
            .env("TEXT", shorten(&text, TEXT).replace('\0', ""))
            .stdin(Stdio::null()))
        .map_err(failed)?;
        match status.code() {
            Some(0) => Ok(Delivery::Delivered),
            Some(EX_DATAERR) => {
                let mut bytes = Vec::new();
                let read = said
                    .rewind()
                    .and_then(|()| said.take((4 * SAID) as u64).read_to_end(&mut bytes));
                let reason = if read.is_ok() {
                    shorten(&String::from_utf8_lossy(&bytes), SAID).trim().to_owned()
                } else {
                    "The program's reason could not be read.".into()
                };
                Ok(Delivery::Refused(reason))
            }
            _ => Err(failed(&status.to_string())),
        }
    }

    fn write_verdict(&self, id: &ItemId, head: &str, text: &str, labels: &[String]) -> Result<(), Trouble> {
        let text = self.filtered(text)?;
        // Before the verdict, which says that all of this is done.
        let copied = self.copied(labels);
        if !copied.is_empty() {
            self.label(id, &copied)?;
        }
        let token = self.token(id.repo(), Purpose::Verdict)?;
        let repo = format!("/repos/{}", id.repo());
        let (path, verdict) = match &self.sign_in {
            SignIn::App(_) => (
                format!("{repo}/check-runs"),
                json!({
                    "name": VERDICT, "head_sha": head, "status": "completed", "conclusion": "success",
                    "output": { "title": VERDICT, "summary": text },
                }),
            ),
            SignIn::Token(_) => (
                format!("{repo}/statuses/{head}"),
                json!({ "context": VERDICT, "state": "success", "description": shorten(&text, 140) }),
            ),
        };
        self.http.post(&token, &path, &verdict).map(drop)
    }

    fn merge_requested(&self, id: &ItemId, head: &str) -> Result<bool, Trouble> {
        let (_, pull) = self.open(id)?;
        Ok(pull.head_ref_oid == head && (pull.auto_merge_request.is_some() || pull.merge_queue_entry.is_some()))
    }

    /// GitHub merges once everything it requires has passed. If nothing is
    /// left to wait for it refuses to wait, so then it is asked to merge now.
    fn request_merge(&self, id: &ItemId, wanted: &Pull) -> Result<(), Trouble> {
        let (at, pull) = self.open(id)?;
        if pull.number != wanted.number {
            let detail = format!("pull request {} took the place of {}", pull.number, wanted.number);
            return Err(trouble(Ours::Refused, detail));
        }
        let head = &wanted.head;
        let token = self.token(id.repo(), Purpose::Merge)?;
        let mut wanted = json!({ "pull": pull.id, "head": head });
        // A merge queue has a method of its own, and there is no way past it.
        if self.rules(id.repo())?.1.queue {
            return self.http.graphql(&token, MERGE, &wanted).map(drop);
        }
        let method = match at {
            Repository {
                squash_merge_allowed: Some(true),
                ..
            } => "squash",
            Repository {
                merge_commit_allowed: Some(true),
                ..
            } => "merge",
            _ => "rebase",
        };
        wanted["method"] = method.to_uppercase().into();
        if self.http.graphql(&token, MERGE, &wanted).is_ok() {
            return Ok(());
        }
        let path = format!("/repos/{}/pulls/{}/merge", id.repo(), pull.number);
        self.http
            .put(&token, &path, &json!({ "sha": head, "merge_method": method }))
            .map(drop)
    }

    fn call_off(&self, id: &ItemId) -> Result<(), Trouble> {
        let at = self.look(id)?;
        let Some(pull) = self.current(&at).filter(|pull| pull.state == "OPEN") else {
            return Ok(());
        };
        let asked = [
            (pull.auto_merge_request.is_some(), DO_NOT_MERGE),
            (pull.merge_queue_entry.is_some(), LEAVE_QUEUE),
        ];
        for (_, query) in asked.into_iter().filter(|(asked, _)| *asked) {
            let token = self.token(id.repo(), Purpose::Merge)?;
            self.http.graphql(&token, query, &json!({ "pull": pull.id }))?;
        }
        Ok(())
    }

    fn hand_over(&self, id: &ItemId) -> Result<(), Trouble> {
        let Some(label) = &self.labels.held else { return Ok(()) };
        self.label(id, std::slice::from_ref(label))
    }

    fn wishes(&self, id: &ItemId) -> Result<Vec<String>, Trouble> {
        let (_, pull) = self.open(id)?;
        let token = self.token(id.repo(), Purpose::Read)?;
        let answer = self.http.graphql(&token, WISHES, &json!({ "pull": pull.id }))?;
        let reviews = answer["node"]["reviews"]["nodes"].as_array().into_iter().flatten();
        let may = reviews.filter(|review| review["authorCanPushToRepository"] == true);
        Ok(may.map(|review| shorten(&wish(review), ASKED)).collect())
    }

    /// Only checks that GitHub's rules require count. Others may fail and it merges all the same.
    fn blocked(&self, id: &ItemId, head: &str) -> Result<Option<Blocked>, Trouble> {
        let at = self.look(id)?;
        let Some(current) = self.current(&at).filter(|pull| pull.head_ref_oid == head) else {
            return Ok(Some(Blocked::Pending));
        };
        let token = self.token(id.repo(), Purpose::Read)?;
        let mut checks = vec![];
        let mut after = None;
        let answer = loop {
            let variables = json!({ "pull": current.id, "after": after });
            let answer = self.http.graphql(&token, CHECKS, &variables)?;
            let commit = &answer["node"]["commits"]["nodes"][0]["commit"];
            if commit["oid"] != head {
                return Ok(Some(Blocked::Pending));
            }
            for check in check_page(commit, &mut after)? {
                if check.required.ok_or_else(incomplete_checks)? && check.name != VERDICT {
                    checks.push(check);
                }
            }
            if after.is_none() {
                break answer;
            }
        };
        let pull = &answer["node"];
        if let Some(asked) = changes_asked(pull, head) {
            return Ok(Some(Blocked::Draft(Draft::ChangesAsked, asked)));
        }
        if pull["mergeable"] == "CONFLICTING" {
            let detail = "The code changed in the meantime, and the draft no longer merges with it.";
            return Ok(Some(Blocked::Draft(Draft::Conflict, detail.into())));
        }
        // What happened to it last. A newer commit makes the rest old news.
        let last = &pull["timelineItems"]["nodes"][0];
        let by = |login: &str| last["actor"]["login"].as_str().map(plain) == Some(plain(login));
        let us = answer["viewer"]["login"].as_str().unwrap_or_default();
        match last["__typename"].as_str() {
            Some("RemovedFromMergeQueueEvent") if by(QUEUE_BOT) => {
                let reason = last["reason"].as_str().unwrap_or("no reason given");
                let detail = format!(
                    "It passed alone, but GitHub's merge queue took it out again after trying it with the newest code: {reason}."
                );
                return Ok(Some(Blocked::Draft(Draft::CheckFailed, detail)));
            }
            Some("AutoMergeDisabledEvent" | "RemovedFromMergeQueueEvent") if !by(us) => {
                return Ok(Some(Blocked::TakenOver));
            }
            _ => {}
        }
        let red: Vec<_> = checks.iter().filter(|check| check.failed()).collect();
        if red.is_empty() {
            if pull["mergeable"] != "MERGEABLE" {
                return Ok(Some(Blocked::Pending));
            }
            let (_, rules) = self.rules(id.repo())?;
            if !rules.passed(&checks) {
                return Ok(Some(Blocked::Pending));
            }
            return Ok((pull["mergeStateStatus"] == "BEHIND").then_some(Blocked::Behind));
        }
        let (owner, name) = id.repo().split_once('/').unwrap_or_default();
        let asked = json!({ "owner": owner, "name": name, "base": pull["baseRefOid"] });
        let base = self.http.graphql(&token, BASE, &asked)?;
        let failed = |commit: &Value| -> Result<Vec<String>, Trouble> {
            let mut after = None;
            let mut checks = check_page(commit, &mut after)?;
            // Follow each base commit by oid, even if the default branch moves again.
            while after.is_some() {
                let oid = commit["oid"].as_str().ok_or_else(incomplete_checks)?;
                let asked = json!({ "owner": owner, "name": name, "base": oid, "after": after, "more": true });
                let page = self.http.graphql(&token, BASE, &asked)?;
                checks.extend(check_page(&page["repository"]["then"], &mut after)?);
            }
            Ok(checks
                .into_iter()
                .filter(Check::failed)
                .map(|check| check.name)
                .collect())
        };
        let then = failed(&base["repository"]["then"])?;
        let now = failed(&base["repository"]["now"]["target"])?;
        let ours = red
            .iter()
            .find(|check| !then.contains(&check.name) && !now.contains(&check.name));
        let Some(check) = ours else {
            // The newest code may have mended it since.
            let Some(check) = red.iter().find(|check| now.contains(&check.name)) else {
                return Ok(Some(Blocked::Behind));
            };
            return Err(Trouble {
                what: Ours::BrokenBase,
                detail: format!("The check {} fails on GitHub without the change too.", check.name),
            });
        };
        let mut detail = format!("The check {} failed on GitHub.", check.name);
        // GitHub's own checks keep a log. Others may not, and their name has to do.
        if let Some(run) = check.database_id {
            let path = format!("/repos/{}/actions/jobs/{run}/logs", id.repo());
            if let Ok(log) = self.http.text(&token, &path) {
                let _ = write!(detail, " From its log:\n\n{}", check_log(&log));
            }
        }
        Ok(Some(Blocked::Draft(Draft::CheckFailed, detail)))
    }

    fn leaks(&self, id: &ItemId) -> Result<bool, Trouble> {
        if id.repo() == id.tracker() {
            return Ok(false);
        }
        Ok(!self.public(id.repo())?)
    }

    fn has_comment(&self, id: &ItemId, mark: &str) -> Result<bool, Trouble> {
        if let Some(linear) = self.linear(id)? {
            return linear.has_comment(id, mark);
        }
        let token = self.token(id.tracker(), Purpose::Read)?;
        for page in 1.. {
            let path = format!(
                "/repos/{}/issues/{}/comments?per_page=100&page={page}",
                id.tracker(),
                id.number()
            );
            let answer = self.http.get(&token, &path)?;
            let incomplete = || trouble(Ours::Unreachable, "GitHub returned incomplete comments".into());
            let comments = answer.as_array().ok_or_else(incomplete)?;
            for comment in comments {
                if comment["body"].as_str().ok_or_else(incomplete)?.contains(&hidden(mark)) {
                    return Ok(true);
                }
            }
            if comments.len() < 100 {
                break;
            }
        }
        Ok(false)
    }

    fn comment(&self, id: &ItemId, mark: &str, text: &str) -> Result<(), Trouble> {
        let text = self.filtered(text)?;
        if let Some(linear) = self.linear(id)? {
            return linear.comment(id, mark, &text);
        }
        let token = self.token(id.tracker(), Purpose::Talk)?;
        let path = format!("/repos/{}/issues/{}/comments", id.tracker(), id.number());
        let body = format!("{text}\n\n{}", hidden(mark));
        self.http.post(&token, &path, &json!({ "body": body })).map(drop)
    }
}

impl Source for &Github {
    fn remote(&self, repo: &str) -> Result<Remote, Trouble> {
        Ok(Remote {
            token: Some(self.token(repo, Purpose::Read)?),
            ..address(repo)
        })
    }

    fn closes_bug(&self, repo: &str, sha: &str) -> Result<bool, Trouble> {
        let (owner, name) = repo.split_once('/').ok_or_else(incomplete_bug)?;
        let token = self.token(repo, Purpose::Read).map_err(bug_read_failed)?;
        let bug = |label: Name| {
            if label.name.is_empty() {
                return Err(incomplete_bug());
            }
            Ok(label.name == "bug")
        };
        let has_bug = |issue: NodeId| {
            if issue.id.is_empty() {
                return Err(incomplete_bug());
            }
            self.any_page(&token, LABELS, json!({ "id": issue.id }), "/node/labels", bug)
        };
        let closes = |pull: Associated| {
            if pull.id.is_empty() {
                return Err(incomplete_bug());
            }
            if !pull.merged {
                return Ok(false);
            }
            let commit = pull.merge_commit.ok_or_else(incomplete_bug)?;
            if !git::full(&commit.oid) || commit.oid.len() != sha.len() {
                return Err(incomplete_bug());
            }
            if commit.oid != sha {
                return Ok(false);
            }
            self.any_page(
                &token,
                CLOSING,
                json!({ "id": pull.id }),
                "/node/closingIssuesReferences",
                has_bug,
            )
        };
        let variables = json!({ "owner": owner, "name": name, "sha": sha });
        self.any_page(
            &token,
            ASSOCIATED,
            variables,
            "/repository/object/associatedPullRequests",
            closes,
        )
    }
}

fn incomplete_bug() -> Trouble {
    trouble(Ours::Unreachable, "GitHub returned incomplete bug references".into())
}

fn bug_read_failed(error: Trouble) -> Trouble {
    trouble(error.what, "GitHub bug lookup failed".into())
}

/// Private, unlinked files keep either side from filling a pipe while we wait.
fn run(command: &mut Command) -> Result<(ExitStatus, File), &'static str> {
    let said = tempfile::tempfile().map_err(|_| "could not open stdout")?;
    let stdout = said.try_clone().map_err(|_| "could not duplicate stdout")?;
    let mut child = command
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "could not start")?;
    let began = Instant::now();
    loop {
        match child.try_wait().map_err(|_| "could not wait")? {
            Some(status) => return Ok((status, said)),
            None if began.elapsed() < TOLD => std::thread::sleep(Duration::from_millis(50)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("it took too long");
            }
        }
    }
}

fn pull_number(number: Option<u64>) -> Result<u64, Trouble> {
    number
        .filter(|number| *number > 0)
        .ok_or_else(|| trouble(Ours::Unreachable, "GitHub returned no pull request number.".into()))
}

fn dependabot(author: &Value) -> bool {
    author["__typename"] == "Bot"
        && author["login"]
            .as_str()
            .is_some_and(|login| login.strip_suffix(BOT_SUFFIX).unwrap_or(login) == "dependabot")
}

/// GitHub writes an app's name with and without this ending.
fn plain(login: &str) -> &str {
    login.trim_end_matches(BOT_SUFFIX)
}

fn address(repo: &str) -> Remote {
    Remote {
        url: format!("https://github.com/{repo}.git"),
        token: None,
        default_ref: None,
    }
}

fn hidden(mark: &str) -> String {
    format!("<!-- shipru {mark} -->")
}

fn shorten(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

fn without_time(line: &str) -> &str {
    let Some((time, rest)) = line.split_once("Z ") else {
        return line;
    };
    let (seconds, fraction) = time.split_once('.').unwrap_or((time, "0"));
    let shape = "0000-00-00T00:00:00";
    if seconds.len() == shape.len()
        && seconds
            .bytes()
            .zip(shape.bytes())
            .all(|(c, want)| if want == b'0' { c.is_ascii_digit() } else { c == want })
        && !fraction.is_empty()
        && fraction.bytes().all(|c| c.is_ascii_digit())
    {
        rest
    } else {
        line
    }
}

/// Cleanup can bury the failure. Keep the lead-up to each error, earliest first.
fn check_log(log: &str) -> String {
    let lines: Vec<_> = log
        .trim_start_matches('\u{feff}')
        .split_inclusive('\n')
        .map(without_time)
        .collect();
    let mut excerpt = String::new();
    let mut end = 0;
    for (i, line) in lines.iter().enumerate() {
        if !line.contains("##[error]") {
            continue;
        }
        let start = i.saturating_sub(25);
        if end != 0 && start > end {
            excerpt.push_str("...\n");
        }
        excerpt.extend(lines[start.max(end)..=i].iter().copied());
        if excerpt.len() >= LOG {
            excerpt.truncate(excerpt.floor_char_boundary(LOG));
            return excerpt;
        }
        end = i + 1;
    }
    if end == 0 {
        return tail(&lines.concat(), LOG).to_owned();
    }
    excerpt
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    squash_merge_allowed: Option<bool>,
    merge_commit_allowed: Option<bool>,
    default_branch_ref: Option<Name>,
    issue: Option<IssueNode>,
    issues: Option<Page<IssueNode>>,
    offers: Option<Page<OfferNode>>,
    #[serde(rename = "ref")]
    branch: Option<Branch>,
    pull_requests: Option<Nodes<PullNode>>,
    viewer: Option<Login>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    nodes: Vec<T>,
    page_info: PageInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct Name {
    id: Option<String>,
    name: String,
}

#[derive(Clone, Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
struct Branch {
    target: Commit,
}

#[derive(Clone, Deserialize)]
struct Commit {
    oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Associated {
    id: String,
    merged: bool,
    // Unmerged pulls can return null, but the field must be present.
    #[serde(deserialize_with = "Option::deserialize")]
    merge_commit: Option<Commit>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullNode {
    id: String,
    number: u64,
    state: String,
    head_ref_oid: String,
    closed_at: Option<String>,
    is_draft: Option<bool>,
    is_cross_repository: bool,
    merge_commit: Option<Commit>,
    merged_by: Option<Login>,
    auto_merge_request: Option<Value>,
    merge_queue_entry: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfferNode {
    number: u64,
    title: String,
    body: String,
    #[serde(default)]
    author: Value,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    base_changes: Nodes<NodeId>,
    is_draft: bool,
    is_cross_repository: bool,
    labels: Nodes<Name>,
    user_content_edits: Nodes<Edit>,
    timeline_items: Nodes<Happened>,
    commits: Nodes<Written>,
    #[serde(rename = "closingIssuesReferences")]
    closes: Nodes<Closes>,
    files: Nodes<ChangedFile>,
}

#[derive(Deserialize)]
struct ChangedFile {
    path: String,
}

#[derive(Deserialize)]
struct NodeId {
    id: String,
}

#[derive(Deserialize)]
struct Written {
    commit: Message,
}

#[derive(Deserialize)]
struct Message {
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Closes {
    url: String,
    title: String,
    body: String,
    user_content_edits: Nodes<Edit>,
    timeline_items: Nodes<Happened>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueNode {
    number: u64,
    title: String,
    body: String,
    state: String,
    #[serde(rename = "issueDependenciesSummary")]
    dependencies: Dependencies,
    labels: Nodes<Name>,
    user_content_edits: Nodes<Edit>,
    timeline_items: Nodes<Happened>,
}

/// How many open issues this one waits for.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dependencies {
    blocked_by: u32,
}

#[derive(Deserialize)]
struct Actor {
    login: String,
    #[serde(rename = "__typename")]
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edit {
    edited_at: String,
    editor: Option<Actor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Happened {
    #[serde(rename = "__typename")]
    kind: String,
    #[serde(default)]
    id: String,
    created_at: String,
    label: Option<Name>,
    actor: Option<Actor>,
}

impl Happened {
    fn key(&self) -> String {
        format!("{} {}", self.created_at, self.id)
    }

    fn is(&self, kind: &str) -> bool {
        self.kind == kind
    }
}

impl IssueNode {
    fn warn_unknown_repo(&self, place: &str) {
        warn!(place, issue = self.number, "names no repository in the settings");
    }

    // Removing a label leaves its event in the timeline.
    fn labelling(&self, name: &str) -> Result<&Happened, Trouble> {
        last_labelling(name, &self.timeline_items)
            .filter(|event| !event.id.is_empty() && !event.created_at.is_empty())
            .ok_or_else(|| trouble(Ours::Unreachable, "GitHub returned incomplete label events".into()))
    }

    fn label(&self, name: &str) -> Option<&Happened> {
        labelled(name, &self.labels, &self.timeline_items)
    }
}

/// Invert ItemId::key only for branches Shipru could have named for a different item.
fn branch_item(pull: &ItemId, key: &str) -> Option<ItemId> {
    let repo = pull.repo();
    let (tracker, number) = key.rsplit_once('/').unwrap_or((repo, key));
    let item = format!("{tracker}#{number}:{repo}").parse::<ItemId>().ok()?;
    (item.key() == key && &item != pull).then_some(item)
}

/// The latest act of putting a label on, if it is still on.
fn labelled<'a>(name: &str, labels: &Nodes<Name>, happened: &'a Nodes<Happened>) -> Option<&'a Happened> {
    if !has_label(name, labels) {
        return None;
    }
    last_labelling(name, happened)
}

fn has_label(name: &str, labels: &Nodes<Name>) -> bool {
    labels.nodes.iter().any(|label| label.name.eq_ignore_ascii_case(name))
}

fn last_labelling<'a>(name: &str, happened: &'a Nodes<Happened>) -> Option<&'a Happened> {
    let on = |label: &Name| label.name.eq_ignore_ascii_case(name);
    let mut events = happened.nodes.iter().rev();
    events.find(|event| event.is("LabeledEvent") && event.label.as_ref().is_some_and(on))
}

/// What people who may change the repository want otherwise in this commit.
fn changes_asked(pull: &Value, head: &str) -> Option<String> {
    let reviews = pull["latestOpinionatedReviews"]["nodes"].as_array();
    let current = |review: &&Value| review["state"] == "CHANGES_REQUESTED" && review["commit"]["oid"] == head;
    let asked: String = reviews.into_iter().flatten().filter(current).map(wish).collect();
    (!asked.is_empty()).then(|| shorten(&asked, ASKED))
}

/// What one person asked for.
fn wish(review: &Value) -> String {
    let who = review["author"]["login"].as_str().unwrap_or("someone");
    let mut asked = format!(
        "{who} asked for changes. {}\n",
        review["body"].as_str().unwrap_or_default()
    );
    for comment in review["comments"]["nodes"].as_array().into_iter().flatten() {
        let place = comment["path"].as_str().unwrap_or_default();
        let line = comment["line"]
            .as_u64()
            .map(|line| format!(":{line}"))
            .unwrap_or_default();
        let _ = writeln!(
            asked,
            "- `{place}{line}`: {}",
            comment["body"].as_str().unwrap_or_default()
        );
    }
    asked
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Check {
    name: String,
    required: Option<bool>,
    conclusion: Option<String>,
    database_id: Option<u64>,
}

impl Check {
    fn passed(&self) -> bool {
        matches!(self.conclusion.as_deref(), Some("SUCCESS" | "NEUTRAL" | "SKIPPED"))
    }

    fn failed(&self) -> bool {
        matches!(self.conclusion.as_deref(), Some("FAILURE" | "ERROR" | "TIMED_OUT"))
    }
}

fn incomplete_checks() -> Trouble {
    trouble(Ours::Unreachable, "GitHub returned incomplete checks".into())
}

fn check_page(commit: &Value, after: &mut Option<String>) -> Result<Vec<Check>, Trouble> {
    let rollup = commit.get("statusCheckRollup").ok_or_else(incomplete_checks)?;
    if rollup.is_null() && after.is_none() {
        return Ok(vec![]);
    }
    let page = Page::<Check>::deserialize(&rollup["contexts"]).map_err(|_| incomplete_checks())?;
    *after = if page.page_info.has_next_page {
        let cursor = page
            .page_info
            .end_cursor
            .filter(|cursor| Some(cursor) != after.as_ref());
        Some(cursor.ok_or_else(incomplete_checks)?)
    } else {
        None
    };
    Ok(page.nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_author_is_excused_as_dependabot() {
        assert!(dependabot(&json!({"__typename": "Bot", "login": "dependabot"})));
        assert!(dependabot(&json!({"__typename": "Bot", "login": "dependabot[bot]"})));
        assert!(!dependabot(&json!({"__typename": "Bot", "login": "other"})));
        assert!(!dependabot(
            &json!({"__typename": "Bot", "login": "dependabot[bot][bot]"})
        ));
        assert!(!dependabot(&json!({"__typename": "User", "login": "dependabot"})));
        assert!(!dependabot(&json!({"login": "dependabot"})));
        assert!(!dependabot(&Value::Null));
    }

    #[test]
    fn an_opening_without_a_number_is_recorded_as_done() {
        for answer in [json!({}), json!({"number": 0}), json!({"number": "9"})] {
            let error = pull_number(answer["number"].as_u64()).unwrap_err();
            assert_eq!(error.what, Ours::Unreachable);
        }
        assert_eq!(pull_number(Some(9)).unwrap(), 9);
    }

    #[test]
    fn a_missing_cursor_hides_the_remaining_checks() {
        let contexts = json!({ "nodes": [], "pageInfo": { "hasNextPage": true, "endCursor": null } });
        let commit = json!({ "statusCheckRollup": { "contexts": contexts } });
        assert!(check_page(&commit, &mut None).is_err());
    }

    #[test]
    fn a_tracker_with_no_default_silently_skips_an_issue_without_a_repo_line() {
        let example = include_str!("../../shipru.example.toml");
        let place = "owner/tracker";
        let github = crate::config::Config::read(&format!("{example}\n[github]\ntracker = '{place}'"))
            .unwrap()
            .github(|_| Some("unused".into()))
            .unwrap();
        let issue: IssueNode = serde_json::from_value(json!({
            "number": 7, "title": "Fix it", "body": "Fix it", "state": "OPEN",
            "issueDependenciesSummary": {"blockedBy": 0},
            "labels": {"nodes": [{"name": "ready"}]},
            "userContentEdits": {"nodes": []}, "timelineItems": {"nodes": []}
        }))
        .unwrap();
        assert!(github.id(place, &issue).is_none());
        let log = tempfile::NamedTempFile::new().unwrap();
        tracing::subscriber::with_default(crate::log::json(log.reopen().unwrap()), || {
            for _ in 0..2 {
                github.stop_unknown(place, &issue).unwrap();
            }
        });
        let log = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(log.matches("names no repository in the settings").count(), 2);
        assert_eq!(log.matches(r#""issue":7"#).count(), 2);
    }

    #[test]
    fn a_label_needs_a_reason() {
        let example = include_str!("../../shipru.example.toml");
        let settings = format!("sections = {{ hard = ' Why HARD: ' }}\n{example}\n[github]\ntrusted = ['writer']");
        let github = crate::config::Config::read(&settings)
            .unwrap()
            .github(|_| Some("unused".into()))
            .unwrap();
        let id = "owner/name#1".parse().unwrap();
        let mut issue: IssueNode = serde_json::from_value(json!({
            "number": 1, "title": "Fix it", "body": "## Acceptance\nIt works", "state": "OPEN",
            "issueDependenciesSummary": {"blockedBy": 0},
            "labels": {"nodes": [{"name": "ready"}, {"name": "easy"}]},
            "userContentEdits": {"nodes": []},
            "timelineItems": {"nodes": [{
                "__typename": "LabeledEvent", "createdAt": "2026-01-01T00:00:00Z",
                "label": {"name": "ready"}, "actor": {"__typename": "User", "login": "writer"}
            }]}
        }))
        .unwrap();
        assert_eq!(github.problem(&id, &issue).unwrap(), None);
        issue.labels.nodes[1].name = "Hard".into();
        let missing = Some(shipru_core::Issue::NoSection);
        assert_eq!(github.problem(&id, &issue).unwrap(), missing);
        issue.body.push_str("\n## Why hard\n  \n## Notes\nLater");
        assert_eq!(github.problem(&id, &issue).unwrap(), missing);
        issue.body = "## Acceptance\nIt works\n## Why hard\nTwo systems disagree.".into();
        assert_eq!(github.problem(&id, &issue).unwrap(), None);
    }

    #[test]
    fn check_log_cleanup_buries_the_error() {
        let time = "2026-01-02T03:04:05.1234567Z ";
        let log = format!("{time}bad line\n{time}##[error]failed\n{}", "cleanup\n".repeat(LOG));
        assert_eq!(check_log(&log), "bad line\n##[error]failed\n");
    }

    #[test]
    fn check_log_without_errors_loses_the_end() {
        let log = format!("{}\n2026-01-02T03:04:05Z done\n", "x".repeat(LOG));
        assert_eq!(check_log(&log), format!("{}\ndone\n", "x".repeat(LOG - 6)));
    }

    #[test]
    fn check_log_repeats_shared_context_or_hides_a_gap() {
        let context = "line\n".repeat(25);
        let log = format!("##[error]a\n{context}##[error]b\n##[error]c\nskip\n{context}##[error]d");
        assert_eq!(check_log(&log), log.replace("skip", "..."));
    }

    #[test]
    fn check_log_later_errors_crowd_out_the_first() {
        let first = format!("##[error]{}", "x".repeat(LOG - "##[error]".len() - 2));
        let log = format!("{first}\né\n##[error]later");
        assert_eq!(check_log(&log), format!("{first}\n"));
    }

    #[test]
    fn a_taken_over_pull_request_is_confused_with_its_issue() {
        let pull = "o/r#9".parse().unwrap();
        for issue in ["o/r#7", "o/other#9:o/r", "linear.app/eng#7:o/r"] {
            let item = issue.parse::<ItemId>().unwrap();
            assert_eq!(branch_item(&pull, &item.key()), Some(item));
        }
        for key in ["9", "o/r/7", "07", "other/7"] {
            assert_eq!(branch_item(&pull, key), None);
        }
    }

    /// Real questions to the real GitHub, which refuses a word it doesn't know. CI asks them, with a token that can only read.
    #[test]
    #[ignore = "needs GITHUB_TOKEN, GITHUB_REPOSITORY and GITHUB_SHA"]
    fn a_question_that_github_does_not_understand() {
        let variable = |name| std::env::var(name).unwrap();
        let (repo, token) = (variable("GITHUB_REPOSITORY"), variable("GITHUB_TOKEN"));
        let sign_in = SignIn::Token(token.clone());
        let api = "https://api.github.com";
        let github = &Github::new(
            api,
            sign_in,
            vec![(repo.clone(), vec![])],
            None,
            Labels {
                ready: "a label that nobody has".into(),
                held: None,
                copied: vec![],
                review: Some("another".into()),
                written_by: BTreeMap::new(),
            },
            &[],
            "unused".into(),
        );
        assert!(github.busy().is_empty(), "it has neither label");
        github.ready(&repo).unwrap();
        github.offers(&repo).unwrap();

        let missing: ItemId = format!("{repo}#999999").parse().unwrap();
        assert!(!github.issue(&missing).unwrap().open);
        assert!(github.pull(&missing).unwrap().is_none());
        assert!(github.pushed(&missing).unwrap().is_none());
        assert!(!github.has_verdict(&missing, &variable("GITHUB_SHA")).unwrap());
        assert!(
            !github
                .has_comment(&format!("{repo}#1").parse().unwrap(), "none")
                .unwrap()
        );

        let elsewhere = format!("rust-lang/rust#1:{repo}").parse().unwrap();
        assert!(!github.leaks(&elsewhere).unwrap(), "the code is public");

        let (owner, name) = repo.split_once('/').unwrap();
        let base = json!({ "owner": owner, "name": name, "base": variable("GITHUB_SHA") });
        let base = github.http.graphql(&token, BASE, &base).unwrap();
        assert!(base["repository"]["now"]["target"].is_object());

        // These need a pull request. GitHub checks the words first, so a made-up one will do.
        let wanted = json!({ "pull": "PR_none", "head": variable("GITHUB_SHA"), "method": "SQUASH" });
        let pull = json!({ "pull": "PR_none" });
        for (query, variables) in [
            (CHECKS, &pull),
            (DO_NOT_MERGE, &pull),
            (LEAVE_QUEUE, &pull),
            (MERGE, &wanted),
        ] {
            let refusal = github
                .http
                .graphql(&token, query, variables)
                .map_or_else(|error| error.detail, |_| String::new());
            assert!(refusal.is_empty() || refusal.contains("PR_none"), "{refusal}");
        }
    }
}
