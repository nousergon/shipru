//! The settings file, and what the known agents need. A word it doesn't know
//! is an error, so a spelling mistake never passes for a setting.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::ErrorKind,
    iter::once,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use serde::Deserialize;
use shipru_core::{ItemId, spec};
use thiserror::Error;
use url::Url;

use crate::{
    alert::Alerts,
    alone,
    compare::Choice,
    engine::{Agent, ReviewBy, Settings, Shutdown},
    git::{UNKNOWN, WORKFLOWS},
    github::{self, App, Github, Labels, Linear, SignIn},
    installed,
    pi::{self, Price},
    sandbox::Host,
    switches::{self, Roster, Switches},
    workshop::{Install, Limits, Program, Project, RepeatReviews, Shop, SignInFile},
};

/// Files that decide what may merge, so no agent's change to them merges by itself. The same goes for `.github`.
const ALWAYS_HELD: [&str; 4] = ["CODEOWNERS", "docs/CODEOWNERS", "shipru.toml", "**/shipru.toml"];

#[derive(Debug, Error)]
pub enum Error {
    #[error("the settings can't be read: {0}")]
    Form(#[from] toml::de::Error),
    #[error("{0}")]
    Meaning(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Look, and change nothing.
    Observe,
    /// Open reviewed pull requests. A person merges.
    Propose,
    /// Also ask GitHub to merge.
    Land,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    trace_store: Option<crate::trace::Store>,
    /// For every repository that doesn't set its own.
    #[serde(default = "observe")]
    level: Level,
    #[serde(default = "ready")]
    ready_label: String,
    /// Goes on a pull request that only a person may merge, so that it shows up in a list.
    held_label: Option<String>,
    /// These go from an issue to its pull request.
    #[serde(default)]
    pull_labels: Vec<String>,
    /// The section each of these labels asks for in an issue.
    #[serde(default)]
    sections: BTreeMap<String, String>,
    /// On a pull request of anybody else, it asks for one review of it, as a comment.
    review_label: Option<String>,
    /// A program and its arguments that gets the verdict on each pull request, as when it has to come from an account of its
    /// own. For a pull request of somebody else it takes the place of the comment. It is the operator's own.
    #[serde(default)]
    verdict_command: Vec<String>,
    text_command: Option<CommandSetting>,
    /// Whose models wrote such a pull request: a text in its branch's name, its own text or a commit message, and the
    /// family. Without a match, a person wrote it.
    #[serde(default)]
    written_by: BTreeMap<String, String>,
    /// Labels that put an issue ahead of others, the most urgent first.
    #[serde(default)]
    priority_labels: Vec<String>,
    /// Where Shipru keeps its ledger and its copies of the code.
    /// Has to be said, because a new version that looked in another place would start with an empty record.
    pub folder: PathBuf,
    /// A file with `router`, `agents`, `roles` and `switches`, so that one short file says which models work, and in which order.
    /// It stands beside this one, and in a repository only a person may merge a change to it.
    models_file: Option<String>,
    /// The variable with a web address to tell when a person is needed. It can be a Slack webhook.
    alerts_env: Option<String>,
    /// Tells a person if fewer issues than this were finished in 24 hours while others waited all that time.
    finished_a_day: Option<u32>,
    #[serde(default)]
    github: GithubSettings,
    linear: Option<LinearSettings>,
    repo: Vec<Repository>,
    router: Option<pi::Router>,
    agents: BTreeMap<String, AgentSettings>,
    roles: Roles,
    switches: Option<SwitchSettings>,
    #[serde(default)]
    limits: LimitSettings,
    #[serde(default)]
    sandbox: SandboxSettings,
}

/// How to sign in: with an app, or with one token for everything.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct GithubSettings {
    app_id: Option<String>,
    /// The app's private key file.
    key_file: Option<PathBuf>,
    /// The variable that holds a token, if there is no app. Without it, `GITHUB_TOKEN` or the sign-in of GitHub's `gh`.
    token_env: Option<String>,
    /// A repository whose issues may ask for a change in any other, with a line like `Repo: owner/name`.
    tracker: Option<String>,
    /// Accounts whose label counts in every repository although they have no access of their own, such as `name[bot]`.
    trusted: Vec<String>,
}

/// Issues in Linear. The code and the pull requests stay on GitHub.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinearSettings {
    /// The variable that holds a key of Linear's.
    key_env: String,
    /// Whose label counts, by the address of their account. Linear doesn't know who may change a repository.
    people: Vec<String>,
    /// The key of each team, such as `ENG`, and the repository its issues are about. A line like `Repo: owner/name` in an
    /// issue may name another.
    teams: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Repository {
    name: String,
    level: Option<Level>,
    /// Accounts whose label counts here, in addition to `github.trusted`.
    #[serde(default)]
    trusted: Vec<String>,
    /// One command. Its exit code is the answer. `$BASE` is the newest commit without the change. `$TESTS` may
    /// name test files, so that it runs only those: in `shipru compare`, and to see whether tests that failed also fail
    /// without the change. Both need a `JUnit` report in `$REPORT`.
    check: String,
    /// Variables for the check, the install command and the agents. `{installed}` is a folder that only the install
    /// command writes to and the others read.
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// Folders, files and patterns that only a person may merge a change to, besides `ALWAYS_HELD` and `.github`.
    #[serde(default)]
    hold: Vec<String>,
    /// A program and its arguments. It starts in a bare Git repository that it can only read, where the change is
    /// `$BASE...$HEAD`, and holds it for a person by failing. What it prints says why. `$REPO` is the
    /// repository's name, and the file `$ISSUE` holds the title, labels and text of the issue as they are now. It is no
    /// shell line, where a failure can go unseen.
    #[serde(default)]
    hold_command: Vec<String>,
    /// Lets a draft change GitHub's workflow files. Nothing of it is pushed before a review, and a person merges it.
    #[serde(default)]
    workflows: bool,
    /// What waits for a person only if `hold_command` says so: files of `install.lists`, and `WORKFLOWS`.
    #[serde(default)]
    only_hold_command: Vec<String>,
    /// Where its tests are: folders, files and patterns. Only `shipru compare` needs it.
    #[serde(default)]
    tests: Vec<String>,
    /// What says how they run, if it isn't among them. A model may change it, but isn't graded with its own.
    #[serde(default)]
    test_settings: Vec<String>,
    install: Option<InstallSettings>,
    /// Lets the check reach every server on this machine, and start its own where it can have no network of its own.
    #[serde(default)]
    local_servers: bool,
}

/// How a project gets what it depends on. Nothing else that runs for it has a network.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallSettings {
    /// It runs on the default branch, never on a draft.
    command: String,
    add: Option<String>,
    /// Files that say what to install, such as a lock file. Only a person may merge a change to them.
    lists: Vec<String>,
    /// Where it may download from, such as `pypi.org`.
    hosts: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentSettings {
    /// Which agent program. Without it, an agent with a model runs in Pi and any other is named after its program.
    runs: Option<String>,
    /// A name the router or Codex knows.
    model: Option<String>,
    family: String,
    /// When to stop it, by what it says it used in 24 hours.
    daily_usd: Option<f64>,
    daily_tokens: Option<u64>,
    #[serde(default)]
    public_only: bool,
    /// Issues with any of these labels are written by another agent.
    #[serde(default)]
    not_for: Vec<String>,
    /// A program and its arguments. While it fails, this agent begins nothing. For a plan with a limit of its own, it can
    /// look at how much of that is used.
    #[serde(default)]
    ready_command: Vec<String>,
    /// For a model whose price the agent can't know, so its cost is counted.
    price: Option<Price>,
    /// Replaces the program's usual command, such as `["npx", "pi-acp"]`.
    command: Option<Vec<String>>,
    /// The program's own session modes, in place of any Shipru would choose.
    write_mode: Option<SessionMode>,
    review_mode: Option<SessionMode>,
    /// Variables it needs, by name. Their values come from Shipru's own environment.
    #[serde(default)]
    env: Vec<String>,
    /// More hosts it may reach, such as `example.com` or `example.com:8443`. `router` is the one in `[router]`.
    #[serde(default)]
    hosts: Vec<String>,
}

// Keep rejected modes and commands out of TOML's error excerpt.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SessionMode {
    Name(String),
    Invalid(serde::de::IgnoredAny),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Frequency {
    OneIn(std::num::NonZeroU64),
    Invalid(serde::de::IgnoredAny),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum CommandSetting {
    Program(Vec<String>),
    Invalid(serde::de::IgnoredAny),
}

fn command<'a>(setting: &'a Option<CommandSetting>, name: &str) -> Result<Option<&'a Vec<String>>, Error> {
    match setting {
        None => Ok(None),
        Some(CommandSetting::Program(args)) if args.first().is_some_and(|name| !name.trim().is_empty()) => {
            Ok(Some(args))
        }
        Some(_) => Err(wrong(format!("{name} needs a program and its arguments"))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Roles {
    write: Vec<String>,
    /// Lets the results of `shipru compare` decide who writes: the cheapest that solves at least half goes first.
    #[serde(default)]
    best_first: bool,
    /// Labels that tell kinds of issues apart, such as easy from hard. Each kind then has its own best.
    #[serde(default)]
    kinds: Vec<String>,
    #[serde(default)]
    review: Vec<String>,
    #[serde(default = "other_family")]
    review_by: ReviewBy,
    second_review_one_in: Option<Frequency>,
    #[serde(default)]
    unreviewed_labels: Vec<String>,
    label_command: Option<CommandSetting>,
    unreviewed_writers: Option<Vec<String>>,
    /// A file with the project's own rules for a change. Every writer and every reviewer goes by them. In a repository only a
    /// person may merge a change to it.
    rules_file: Option<PathBuf>,
}

/// What another program, such as a console, may change while Shipru runs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SwitchSettings {
    /// Where that program writes its choice. Nothing that Shipru runs may write there.
    file: PathBuf,
    /// Everyone it may choose to write, and to review. Without a list, those in `roles`.
    write: Option<Vec<String>>,
    review: Option<Vec<String>>,
    /// The most issues at once that it may choose. Without it, `limits.parallel`.
    parallel: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct LimitSettings {
    parallel: usize,
    reviews: usize,
    one_check: bool,
    attempts: u32,
    /// This many reviews in a row may turn one version of a change down. Then its author thinks it through first.
    review_rounds: u32,
    repeat_reviews: RepeatReviews,
    life_refusals: u32,
    life_sessions: u32,
    /// A change that adds more lines gets no review, unless its issue or pull request says why it has to.
    review_lines: Option<u32>,
    /// Files that don't count there, because nobody writes them by hand.
    uncounted: Vec<String>,
    /// Whether somebody else's pull request has to answer the rules in `rules_file` before it is reviewed.
    rules_answered: bool,
    drain_minutes: u32,
    write_minutes: u64,
    review_minutes: u64,
    check_minutes: u64,
    free_gb: u32,
}

impl Default for LimitSettings {
    fn default() -> Self {
        Self {
            parallel: 2,
            reviews: 1,
            one_check: false,
            attempts: 3,
            review_rounds: 2,
            repeat_reviews: RepeatReviews::default(),
            life_refusals: 4,
            life_sessions: 40,
            review_lines: None,
            uncounted: ["*.lock", "*package-lock.json", "*pnpm-lock.yaml", "*go.sum"]
                .map(String::from)
                .into(),
            rules_answered: false,
            drain_minutes: 0,
            write_minutes: 60,
            review_minutes: 30,
            check_minutes: 30,
            free_gb: 2,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SandboxSettings {
    /// Folders with the tools that agents and checks may read and run.
    #[serde(default)]
    tools: Vec<PathBuf>,
}

impl AgentSettings {
    fn runs<'a>(&'a self, name: &'a str) -> &'a str {
        let other = if self.model.is_some() { "pi" } else { name };
        self.runs.as_deref().unwrap_or(other)
    }

    fn model(&self, name: &str) -> String {
        let model = self.model.clone();
        model.unwrap_or_else(|| format!("{}'s default", self.runs(name)))
    }
}

/// What `models_file` may hold, besides tables for other programs, whose names begin with `x-`.
const MODELS: [&str; 4] = ["router", "agents", "roles", "switches"];

/// The name of a file that decides for Shipru. It becomes a pattern for git, and what it names is what a person has to merge.
/// `None` if it would fit something else.
fn plain(file: &Path) -> Option<&str> {
    let name = file.file_name()?.to_str()?;
    let fits = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let good = name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(fits);
    good.then_some(name)
}

/// The name of this file, after those of all links on the way to it. Whoever changes one of these gives Shipru another
/// file. `None` if one of the names isn't plain. The file has to be there.
fn on_the_way(file: &Path) -> Option<Vec<String>> {
    let (mut names, mut path) = (vec![], file.to_owned());
    // The first link from the root on, so that none before it is passed over.
    while let Some((link, target)) = path
        .ancestors()
        .filter_map(|at| Some((at, fs::read_link(at).ok()?)))
        .last()
    {
        names.push(plain(link)?.to_owned());
        let rest = path.strip_prefix(link).ok()?;
        let next = link.with_file_name(target);
        path = if rest.as_os_str().is_empty() {
            next
        } else {
            next.join(rest)
        };
    }
    names.push(plain(&path)?.to_owned());
    Some(names)
}

impl Config {
    /// The settings in this file, and in the one that it names.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let read = |file: &Path| {
            fs::read_to_string(file).map_err(|error| {
                let why = if file == path && error.kind() == ErrorKind::NotFound {
                    "file not found. Run `shipru init` in the repository or name the file with `--config`".to_owned()
                } else {
                    error.to_string()
                };
                wrong(format!("the settings {} can't be read: {why}", file.display()))
            })
        };
        let text = read(path)?;
        let mut settings: toml::Table = toml::from_str(&text)?;
        let Some(file) = settings
            .get("models_file")
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
        else {
            return Self::read(&text);
        };
        let beside = path.with_file_name(&file);
        if plain(&beside) != Some(&file) || beside.is_symlink() {
            return Err(wrong(format!(
                "models_file = {file:?} has to be the plain name of a file beside the settings, and no link"
            )));
        }
        let models: toml::Table = toml::from_str(&read(&beside)?).map_err(|error| wrong(format!("{file}: {error}")))?;
        for (name, value) in models {
            // As in Docker Compose, another program's part of the file.
            if name.starts_with("x-") {
                continue;
            }
            if !MODELS.contains(&name.as_str()) {
                return Err(wrong(format!("{file}: {name} belongs in the other file")));
            }
            if settings.insert(name.clone(), value).is_some() {
                return Err(wrong(format!("{name} stands in both files")));
            }
        }
        settings.try_into::<Self>()?.checked()
    }

    pub fn read(text: &str) -> Result<Self, Error> {
        let config: Self = toml::from_str(text)?;
        if config.models_file.is_some() {
            return Err(wrong(
                "models_file names a second file, so these settings have to come from a file too",
            ));
        }
        config.checked()
    }

    fn checked(self) -> Result<Self, Error> {
        if matches!(self.limits.repeat_reviews, RepeatReviews::Invalid(_)) {
            return Err(wrong("limits.repeat_reviews must be whole or repair"));
        }
        if self.trace_store.as_ref().is_some_and(|store| !store.valid()) {
            return Err(wrong("trace_store needs a command and its arguments or an S3 prefix"));
        }
        if matches!(self.roles.second_review_one_in, Some(Frequency::Invalid(_))) {
            return Err(wrong("roles.second_review_one_in must be a positive integer"));
        }
        command(&self.roles.label_command, "label_command")?;
        command(&self.text_command, "text_command")?;
        let config = self;
        for (name, agent) in &config.agents {
            for (key, mode) in [("write_mode", &agent.write_mode), ("review_mode", &agent.review_mode)] {
                if let Some(mode) = mode
                    && !matches!(mode, SessionMode::Name(id) if !id.trim().is_empty())
                {
                    return Err(wrong(format!("agents.{name}.{key} needs a mode name")));
                }
            }
        }
        for name in config.roles.write.iter().chain(&config.roles.review) {
            config.agent(name)?;
        }
        if config.roles.write.is_empty() {
            return Err(wrong("roles.write names no agent"));
        }
        let allowed = config.switches.as_ref().and_then(|switches| switches.write.as_ref());
        for name in config.roles.unreviewed_writers.iter().flatten() {
            if name == UNKNOWN || !allowed.unwrap_or(&config.roles.write).contains(name) {
                return Err(wrong("roles.unreviewed_writers may name only agents in roles.write"));
            }
        }
        if let Some(switches) = &config.switches {
            if !switches.file.is_absolute() {
                return Err(wrong("switches.file needs a whole path, from the root on"));
            }
            for (part, allowed, default) in [
                ("write", &switches.write, &config.roles.write),
                ("review", &switches.review, &config.roles.review),
            ] {
                let allowed = allowed.as_ref().unwrap_or(default);
                for name in allowed {
                    config.agent(name)?;
                }
                if !default.iter().all(|name| allowed.contains(name)) {
                    return Err(wrong(format!("switches.{part} has to name everyone in roles.{part}")));
                }
            }
            if switches.parallel.is_some_and(|most| most < config.limits.parallel) {
                return Err(wrong("switches.parallel can't be less than limits.parallel"));
            }
        }
        if config.roles.review.is_empty() && config.roles.review_by != ReviewBy::Off {
            return Err(wrong(
                "roles.review names no agent. Name one, or set review_by = \"off\"",
            ));
        }
        if config.review_label.is_some() && config.roles.review_by == ReviewBy::Off {
            return Err(wrong("review_label needs a review, and review_by is \"off\""));
        }
        for repo in &config.repo {
            if format!("{}#1", repo.name).parse::<ItemId>().is_err() {
                return Err(wrong(format!("the repository {:?} is not owner/name", repo.name)));
            }
            if repo.workflows && config.roles.review_by == ReviewBy::Off {
                return Err(wrong("workflows = true needs a review, and review_by is \"off\""));
            }
            let lists = repo.install.iter().flat_map(|install| &install.lists);
            let known: Vec<_> = lists.map(String::as_str).chain([WORKFLOWS]).collect();
            if let Some(other) = repo
                .only_hold_command
                .iter()
                .find(|file| !known.contains(&file.as_str()))
            {
                return Err(wrong(format!(
                    "only_hold_command may name files of install.lists and {WORKFLOWS:?}, not {other:?}"
                )));
            }
            if repo.hold_command.is_empty() && !repo.only_hold_command.is_empty() {
                return Err(wrong("only_hold_command needs a hold_command"));
            }
            let same = |other: &&Repository| other.name.eq_ignore_ascii_case(&repo.name);
            if config.repo.iter().filter(same).count() > 1 {
                return Err(wrong(format!(
                    "the repository {} has more than one [[repo]]",
                    repo.name
                )));
            }
        }
        for (team, repo) in config.linear.iter().flat_map(|linear| &linear.teams) {
            if !config.repos().any(|known| known.eq_ignore_ascii_case(repo)) {
                return Err(wrong(format!("linear.teams.{team}: {repo} has no [[repo]]")));
            }
        }
        Ok(config)
    }

    /// `variable` reads Shipru's own environment.
    pub fn github(&self, variable: impl Fn(&str) -> Option<String>) -> Result<Github, Error> {
        let settings = &self.github;
        let sign_in = match (&settings.app_id, &settings.key_file) {
            (Some(id), Some(file)) => {
                let key = fs::read_to_string(file)
                    .map_err(|error| wrong(format!("the key file {} can't be read: {error}", file.display())))?;
                SignIn::App(App::new(id.clone(), &key).map_err(|error| wrong(error.detail))?)
            }
            (None, None) => {
                let name = settings.token_env.as_deref();
                let token = variable(name.unwrap_or("GITHUB_TOKEN")).filter(|token| !token.is_empty());
                let token = token.or_else(|| name.is_none().then(github_cli).flatten());
                let missing = || match name {
                    Some(name) => wrong(format!("GitHub needs the variable {name}, or an app")),
                    None => wrong("GitHub needs a sign-in: run `gh auth login`, set GITHUB_TOKEN, or use an app"),
                };
                SignIn::Token(token.ok_or_else(missing)?)
            }
            _ => return Err(wrong("github.app_id and github.key_file go together")),
        };
        // Only an app's verdict can be told from one that somebody else wrote.
        if self.lands().next().is_some() && matches!(sign_in, SignIn::Token(_)) {
            return Err(wrong("level = \"land\" needs a GitHub app"));
        }
        let mut github = Github::new(
            github::API,
            sign_in,
            self.repo
                .iter()
                .map(|repo| (repo.name.clone(), repo.trusted.clone()))
                .collect(),
            settings.tracker.as_deref(),
            Labels {
                ready: self.ready_label.clone(),
                held: self.held_label.clone(),
                copied: self.pull_labels.clone(),
                review: self.review_label.clone(),
                written_by: self.written_by.clone(),
            },
            &settings.trusted,
            self.folder.clone(),
        );
        github.require_sections(self.sections.clone());
        github.tell_verdicts_to(self.verdict_command.clone());
        if let Some(args) = command(&self.text_command, "text_command")? {
            github.filter_text_with(args.clone());
        }
        if let Some(linear) = &self.linear {
            let key = variable(&linear.key_env).filter(|key| !key.is_empty());
            let key = key.ok_or_else(|| wrong(format!("Linear needs the variable {}", linear.key_env)))?;
            let source = Linear::new(github::LINEAR_API, key, &linear.teams);
            github.listen_to(source, linear.people.clone());
        }
        Ok(github)
    }

    pub fn alerts(&self, variable: impl Fn(&str) -> Option<String>) -> Result<Alerts, Error> {
        let address = |name: &String| variable(name).ok_or_else(|| wrong(format!("alerts need the variable {name}")));
        Ok(Alerts::new(self.alerts_env.as_ref().map(address).transpose()?))
    }

    /// While this file is there, no new issue is begun.
    pub fn pause_file(&self) -> PathBuf {
        self.folder.join("paused")
    }

    pub fn repos(&self) -> impl Iterator<Item = &str> {
        self.repo.iter().map(|repo| repo.name.as_str())
    }

    fn at(&self, allowed: impl Fn(Level) -> bool) -> impl Iterator<Item = &str> {
        let at = move |repo: &&Repository| allowed(repo.level.unwrap_or(self.level));
        self.repo.iter().filter(at).map(|repo| repo.name.as_str())
    }

    /// The repositories where Shipru changes something.
    pub fn works_on(&self) -> impl Iterator<Item = &str> {
        self.at(|level| level != Level::Observe)
    }

    /// The repositories where Shipru asks GitHub to merge.
    pub fn lands(&self) -> impl Iterator<Item = &str> {
        self.at(|level| level == Level::Land)
    }

    /// Whether a change is normally reviewed.
    pub fn reviews(&self) -> bool {
        self.roles.review_by != ReviewBy::Off
    }

    /// An issue number in the first repository.
    pub fn first(&self, number: u64) -> Result<ItemId, Error> {
        let repo = self
            .repo
            .first()
            .ok_or_else(|| wrong("the settings name no repository"))?;
        let id = format!("{}#{number}", repo.name).parse();
        id.map_err(|_| wrong(format!("{:?} is not owner/name", repo.name)))
    }

    /// Where the results of `shipru compare` are.
    pub fn comparisons(&self) -> PathBuf {
        self.folder.join("compare")
    }

    /// Each agent and its model in the settings, for comparing writers.
    pub fn models(&self) -> BTreeMap<String, String> {
        let model = |(name, agent): (&String, &AgentSettings)| (name.clone(), agent.model(name));
        self.agents.iter().map(model).collect()
    }

    fn families(&self) -> BTreeMap<String, String> {
        let family = |(name, agent): (&String, &AgentSettings)| (name.clone(), agent.family.clone());
        self.agents.iter().map(family).collect()
    }

    /// These agents, or all that write if none is named.
    pub fn writers(&self, names: &[String]) -> Result<Vec<Agent>, Error> {
        self.with_limits(if names.is_empty() { &self.roles.write } else { names })
    }

    fn with_limits(&self, names: &[String]) -> Result<Vec<Agent>, Error> {
        let agent = |name: &String| {
            let settings = self.agent(name)?;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a negative limit is zero"
            )]
            let daily_cost = settings.daily_usd.map(|usd| (usd * 1e6) as u64);
            Ok(Agent {
                name: name.clone(),
                family: settings.family.clone(),
                public_only: settings.public_only,
                daily_cost,
                daily_tokens: settings.daily_tokens,
                not_for: settings.not_for.clone(),
            })
        };
        names.iter().map(agent).collect()
    }

    /// How long running sessions may continue after the first stop signal.
    pub fn drain(&self) -> Duration {
        Duration::from_secs(u64::from(self.limits.drain_minutes) * 60)
    }

    fn switches(&self) -> Result<Option<Switches>, Error> {
        let Some(switches) = &self.switches else {
            return Ok(None);
        };
        Ok(Some(Switches {
            file: switches.file.clone(),
            allowed: Roster {
                write: self.writers(switches.write.as_deref().unwrap_or_default())?,
                review: self.with_limits(switches.review.as_ref().unwrap_or(&self.roles.review))?,
                parallel: switches.parallel.unwrap_or(self.limits.parallel),
            },
        }))
    }

    /// For a console: what the switches may choose, and who works now.
    pub fn who_works(&self) -> Result<Option<switches::Report>, Error> {
        let settings = Roster {
            write: self.writers(&[])?,
            review: self.with_limits(&self.roles.review)?,
            parallel: self.limits.parallel,
        };
        let report = |switches: Switches| switches.report(&settings, self.roles.best_first, SystemTime::now());
        Ok(self.switches()?.map(report))
    }

    pub fn settings(&self) -> Result<Settings, Error> {
        Ok(Settings {
            priority_labels: self.priority_labels.clone(),
            repos: self.works_on().map(str::to_lowercase).collect(),
            families: self.families(),
            writers: self.writers(&[])?,
            reviewers: self.with_limits(&self.roles.review)?,
            choice: self
                .roles
                .best_first
                .then(|| Choice::new(self.comparisons(), self.roles.kinds.clone(), self.models())),
            review_by: self.roles.review_by,
            second_review_one_in: match self.roles.second_review_one_in {
                Some(Frequency::OneIn(n)) => Some(n),
                _ => None,
            },
            unreviewed_labels: self.roles.unreviewed_labels.clone(),
            label_command: command(&self.roles.label_command, "label_command")?.cloned(),
            unreviewed_writers: self.roles.unreviewed_writers.clone(),
            attempts: self.limits.attempts,
            review_rounds: self.limits.review_rounds.max(1) as usize,
            life_refusals: self.limits.life_refusals,
            life_sessions: self.limits.life_sessions,
            finished_a_day: self.finished_a_day,
            pause_file: self.pause_file(),
            land: self.lands().map(str::to_lowercase).collect(),
            parallel: self.limits.parallel,
            switches: self.switches()?,
            reviews: self.limits.reviews,
        })
    }

    /// The agents that write or review.
    pub fn with_a_role(&self) -> Vec<String> {
        let more = self
            .switches
            .iter()
            .flat_map(|switches| [&switches.write, &switches.review]);
        let mut names = [self.roles.write.as_slice(), &self.roles.review].concat();
        names.extend(more.flatten().flatten().cloned());
        names.sort();
        names.dedup();
        names
    }

    /// Only these `agents` can work there, so no other needs to be installed or signed in. `variable` reads Shipru's own
    /// environment.
    pub fn shop<S>(
        &self,
        agents: &[String],
        source: S,
        stop: Arc<Shutdown>,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Result<Shop<S>, Error> {
        let mut programs = HashMap::new();
        for name in agents {
            programs.insert(name.clone(), self.program(name, &variable)?);
        }
        let rules = self.roles.rules_file.as_ref().map(|file| {
            let bad = |why: &str| wrong(format!("rules_file {} {why}", file.display()));
            let text = fs::read_to_string(file).map_err(|error| bad(&format!("can't be read: {error}")))?;
            let names = on_the_way(file).ok_or_else(|| bad("has to have a plain name, and so has every link to it"))?;
            Ok::<_, Error>((names, text))
        });
        let (rules_names, rules) = rules.transpose()?.unzip();
        let none = |rules: &String| spec::unanswered(rules, "").is_empty();
        if self.limits.rules_answered && rules.as_ref().is_none_or(none) {
            return Err(wrong(
                "rules_answered needs a rules_file with numbered rules, such as `- **1a** Do little.`",
            ));
        }
        let path = variable("PATH").unwrap_or_default();
        let project = |repo: &Repository| -> Result<_, Error> {
            let commands = repo.install.iter().flat_map(|i| once(&i.command).chain(&i.add));
            let lines = once(&repo.check).chain(commands).map(String::as_str);
            let words = lines
                .flat_map(str::split_whitespace)
                .chain(repo.hold_command.first().map(String::as_str));
            let programs = words.filter(|word| !word.contains('/'));
            let install = repo.install.as_ref().map(|install| -> Result<_, Error> {
                let hosts = install.hosts.iter().map(|name| host(name));
                Ok(Install {
                    command: install.command.clone(),
                    add: install.add.clone(),
                    lists: install.lists.clone(),
                    hosts: hosts.collect::<Result<_, _>>()?,
                })
            });
            let project = Project {
                check: repo.check.clone(),
                always_held: ALWAYS_HELD
                    .iter()
                    .map(ToString::to_string)
                    .chain(
                        self.models_file
                            .iter()
                            .chain(rules_names.iter().flatten())
                            .map(|file| format!(":(icase,glob)**/{file}")),
                    )
                    .collect(),
                hold: repo.hold.clone(),
                hold_command: repo.hold_command.clone(),
                only_hold_command: repo.only_hold_command.clone(),
                workflows: repo.workflows,
                tests: repo.tests.clone(),
                test_settings: repo.test_settings.clone(),
                install: install.transpose()?,
                local_servers: repo.local_servers,
                tools: programs
                    .filter_map(|word| installed::places(word, &path))
                    .flatten()
                    .collect(),
                env: repo.env.clone().into_iter().collect(),
            };
            Ok((repo.name.to_lowercase(), project))
        };
        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        Ok(Shop {
            trace_store: self.trace_store.clone(),
            rules,
            dir: self.folder.clone(),
            installed: self.folder.join("installed"),
            source,
            programs,
            projects: self.repo.iter().map(project).collect::<Result<_, _>>()?,
            tools: self.sandbox.tools.clone(),
            helper: alone::helper(),
            limits: Limits {
                start: minutes(2),
                write: minutes(self.limits.write_minutes),
                review: minutes(self.limits.review_minutes),
                check: minutes(self.limits.check_minutes),
                free: u64::from(self.limits.free_gb) << 30,
                kept_free: u64::from(self.limits.free_gb) << 29,
                repeat_reviews: self.limits.repeat_reviews,
                review_lines: self.limits.review_lines,
                uncounted: self.limits.uncounted.clone(),
                rules_answered: self.limits.rules_answered,
            },
            stop,
            sound: HashMap::new().into(),
            one_check: self.limits.one_check.then(Mutex::default),
        })
    }

    fn agent(&self, name: &str) -> Result<&AgentSettings, Error> {
        let agent = self.agents.get(name);
        agent.ok_or_else(|| wrong(format!("roles names {name}, but there is no [agents.{name}]")))
    }

    fn router_host(&self) -> Result<Host, Error> {
        let router = self.router.as_ref().ok_or_else(|| wrong("there is no [router]"))?;
        // Told without the address, because it may hold a secret.
        let unread = || wrong("the url of [router] can't be read");
        let url = Url::parse(&router.url).map_err(|_| unread())?;
        Ok(Host {
            name: url.host_str().ok_or_else(unread)?.to_lowercase(),
            port: url.port_or_known_default().ok_or_else(unread)?,
        })
    }

    fn program(&self, name: &str, variable: &impl Fn(&str) -> Option<String>) -> Result<Program, Error> {
        let agent = self.agent(name)?;
        let runs = agent.runs(name);
        let mut program = Program {
            command: vec![],
            ready_command: agent.ready_command.clone(),
            model: agent.model(name),
            model_from_settings: agent.model.is_some(),
            family: agent.family.clone(),
            write_mode: None,
            review_mode: None,
            places: vec![],
            env: vec![],
            hosts: vec![],
            pi: None,
            sign_in: None,
            knows_cost: true,
            is_claude: false,
        };
        let mut variables = agent.env.clone();
        // What to install when a program is missing.
        let mut from = None;
        let mut also = None;
        match runs {
            "claude" => {
                program.is_claude = true;
                program.command = vec!["claude-agent-acp".into()];
                from = Some("@agentclientprotocol/claude-agent-acp");
                program.write_mode = Some("auto".into());
                // It asks before it changes something, and gets a no. Its plan mode would want a yes to a plan instead of
                // a verdict, and the no to that ends the review.
                program.review_mode = Some("default".into());
                program.hosts = hosts(&["api.anthropic.com:443"])?;
                // On a Mac its own sign-in is in the keychain, which the sandbox closes.
                let given = ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"];
                let given = given
                    .into_iter()
                    .find(|name| variable(name).is_some_and(|value| !value.is_empty()));
                // On a plan it still names a price, which nobody pays.
                program.knows_cost = given != Some("CLAUDE_CODE_OAUTH_TOKEN");
                variables.push(given.map(str::to_owned).ok_or_else(|| {
                    wrong(format!(
                        "{name} needs a sign-in. Run `claude setup-token`, and put what it prints in the variable CLAUDE_CODE_OAUTH_TOKEN"
                    ))
                })?);
            }
            "codex" => {
                const CONFIG: &str = "CODEX_CONFIG";
                let listed = variables.iter().any(|name| name == CONFIG);
                if listed || agent.model.is_some() {
                    variables.retain(|name| name != CONFIG);
                    let value = if listed { variable(CONFIG) } else { None };
                    if value.is_none() && agent.model.is_none() {
                        return Err(wrong(format!("{name} needs the variable {CONFIG}")));
                    }
                    let config = codex_config(value.as_deref().unwrap_or("{}"), agent.model.as_deref())?;
                    program.env.push((CONFIG.into(), config));
                }
                program.command = vec!["codex-acp".into()];
                from = Some("@agentclientprotocol/codex-acp");
                // Its own sandbox can't start inside ours on Linux, and ours holds it to the same limits.
                program.write_mode = Some("agent-full-access".into());
                program.review_mode = Some("agent-full-access".into());
                program.hosts = hosts(&["chatgpt.com:443", "api.openai.com:443", "auth.openai.com:443"])?;
                program.knows_cost = false;
                let home = variable("HOME").unwrap_or_default();
                program.sign_in = Some(SignInFile {
                    from: PathBuf::from(home).join(".codex/auth.json"),
                    to: ".codex/auth.json".into(),
                });
            }
            "pi" => {
                let (Some(router), Some(_)) = (&self.router, &agent.model) else {
                    return Err(wrong(format!("{name} runs in Pi, so it needs a model and a [router]")));
                };
                program.command = vec!["pi-acp".into()];
                from = Some("pi-acp @earendil-works/pi-coding-agent");
                also = Some("pi".to_owned());
                program.hosts = vec![self.router_host()?];
                program.knows_cost = agent.price.is_some();
                program.pi = Some((router.clone(), agent.price));
                variables.extend(router.key_env.clone());
            }
            _ if agent.command.is_some() => {}
            _ => {
                return Err(wrong(format!(
                    "{name} runs {runs:?}, which Shipru doesn't know. Give its command too"
                )));
            }
        }
        if agent.daily_usd.is_some() && !program.knows_cost {
            return Err(wrong(format!(
                "{name} has daily_usd but its cost can't be counted. For a model behind a router, give its price"
            )));
        }
        if let Some(command) = &agent.command {
            program.command.clone_from(command);
        }
        if let Some(SessionMode::Name(mode)) = &agent.write_mode {
            program.write_mode = Some(mode.clone());
        }
        if let Some(SessionMode::Name(mode)) = &agent.review_mode {
            program.review_mode = Some(mode.clone());
        }
        let path = variable("PATH").unwrap_or_default();
        for needed in program.command.first().into_iter().chain(&also) {
            let places = installed::places(needed, &path).ok_or_else(|| {
                let how = from.filter(|_| agent.command.is_none());
                let how = how
                    .map(|package| format!(". Run `npm install -g {package}`"))
                    .unwrap_or_default();
                wrong(format!(
                    "{name} needs the program {needed}, which is not installed{how}"
                ))
            })?;
            program.places.extend(places);
        }
        for name in &agent.hosts {
            program.hosts.push(match name.as_str() {
                "router" => self.router_host()?,
                _ => host(name)?,
            });
        }
        for wanted in variables {
            let value = variable(&wanted).ok_or_else(|| wrong(format!("{name} needs the variable {wanted}")))?;
            program.env.push((wanted, value));
        }
        Ok(program)
    }
}

fn codex_config(value: &str, model: Option<&str>) -> Result<String, Error> {
    let invalid = || wrong("invalid CODEX_CONFIG");
    let mut config: serde_json::Value = serde_json::from_str(value).map_err(|_| invalid())?;
    let fields = config.as_object_mut().ok_or_else(invalid)?;
    if let Some(model) = model {
        fields.insert("model".into(), model.into());
    }
    let Some(providers) = fields.get_mut("model_providers") else {
        return Ok(if model.is_some() {
            config.to_string()
        } else {
            value.into()
        });
    };
    for provider in providers.as_object_mut().ok_or_else(invalid)?.values_mut() {
        let fields = provider.as_object_mut().ok_or_else(invalid)?;
        fields.entry("env_http_headers").or_insert(serde_json::json!({}));
        for field in ["http_headers", "env_http_headers"] {
            if let Some(headers) = fields.get_mut(field) {
                let headers = headers.as_object_mut().ok_or_else(invalid)?;
                headers.retain(|name, _| !name.eq_ignore_ascii_case(crate::trace::TRACEPARENT));
            }
        }
        provider["env_http_headers"][crate::trace::TRACEPARENT] = crate::trace::TRACEPARENT_ENV.into();
    }
    Ok(config.to_string())
}

fn hosts(names: &[&str]) -> Result<Vec<Host>, Error> {
    names.iter().map(|name| host(name)).collect()
}

/// One of a list of hosts, such as `example.com` or `example.com:8443`.
fn host(text: &str) -> Result<Host, Error> {
    let (name, port) = text.split_once(':').unwrap_or((text, "443"));
    let plain = |c: char| c.is_ascii_alphanumeric() || "-._".contains(c);
    let port = port
        .parse()
        .ok()
        .filter(|_| !name.is_empty() && name.chars().all(plain));
    Ok(Host {
        name: name.to_lowercase(),
        port: port.ok_or_else(|| wrong("a list of hosts has one that isn't like example.com or example.com:8443"))?,
    })
}

/// The token that GitHub's own command line has for the GitHub that Shipru works on, if it is installed and signed in.
fn github_cli() -> Option<String> {
    let output = Command::new("gh")
        .args(["auth", "token", "--hostname", "github.com"])
        .output()
        .ok()?;
    let token = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !token.is_empty()).then_some(token)
}

fn wrong(text: impl Into<String>) -> Error {
    Error::Meaning(text.into())
}

fn observe() -> Level {
    Level::Observe
}

fn ready() -> String {
    "ready".into()
}

fn other_family() -> ReviewBy {
    ReviewBy::OtherFamily
}
