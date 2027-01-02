//! One issue from a file, worked on in a folder of code instead of GitHub.
//! It takes the same road through the loop, so it shows what a real issue would get.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, PoisonError},
};

use shipru_core::{ItemId, TurnedDown};

use crate::{
    engine::{Blocked, Delivery, Hub, Issue, Offer, Pull, PullState, Told, Trouble, Visibility},
    git::{Remote, Repo},
    workshop::Source,
};

const LOCAL_PULL: u64 = 1;

pub struct Local {
    /// Where the code is, and where the finished branch goes.
    pub code: PathBuf,
    /// Where our own copy of it is.
    pub folder: PathBuf,
    pub issue: Issue,
    offered: Option<(ItemId, Offer)>,
    default_ref: Option<String>,
    head: Mutex<Option<String>>,
}

impl Local {
    /// The first line of `text` is the title.
    pub fn new(code: PathBuf, folder: PathBuf, text: &str) -> Self {
        let (title, body) = text.trim_start().split_once('\n').unwrap_or((text, ""));
        let issue = Issue {
            title: title.trim_start_matches('#').trim().to_owned(),
            body: body.to_owned(),
            open: true,
            label: Some("try".into()),
            ..Issue::default()
        };
        Self {
            code,
            folder,
            issue,
            offered: None,
            default_ref: None,
            head: Mutex::default(),
        }
    }

    fn git() -> Command {
        let mut command = Command::new("git");
        command.env_clear().env("GIT_CONFIG_NOSYSTEM", "1");
        command
    }

    fn resolve(&self, revision: &str) -> Result<String, String> {
        let parse = |name: &str| {
            let resolved = Self::git()
                .current_dir(&self.code)
                .args(["rev-parse", "--verify", "--end-of-options", name])
                .output()
                .map_err(|_| "could not run git")?;
            if !resolved.status.success() {
                return Err(format!("{revision:?} does not name a commit"));
            }
            Ok(String::from_utf8_lossy(&resolved.stdout).trim().to_owned())
        };
        // A suffix on :/pattern would become part of the search.
        let object = parse(revision)?;
        parse(&format!("{object}^{{commit}}"))
    }

    /// A checkout's HEAD can point anywhere. Use origin's recorded default branch, preferring its local tip.
    fn default_branch(&self) -> Result<(String, String), &'static str> {
        let git = || {
            let mut command = Self::git();
            command.current_dir(&self.code);
            command
        };
        let unknown = "could not determine the default branch";
        let exists = |name: &str| {
            let checked = git().args(["show-ref", "--verify", "--quiet", name]).output();
            match checked.map_err(|_| unknown)?.status.code() {
                Some(0) => Ok(true),
                Some(1) => Ok(false),
                _ => Err(unknown),
            }
        };
        let origin = git()
            .args(["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])
            .output()
            .map_err(|_| unknown)?;
        match origin.status.code() {
            Some(0) => {
                let tracked = std::str::from_utf8(&origin.stdout).map_err(|_| unknown)?;
                let tracked = tracked.strip_suffix('\n').ok_or(unknown)?;
                let name = tracked.strip_prefix("refs/remotes/origin/").ok_or(unknown)?;
                if !exists(tracked)? {
                    return Err(unknown);
                }
                let local = format!("refs/heads/{name}");
                let reference = if exists(&local)? { local } else { tracked.to_owned() };
                Ok((name.to_owned(), reference))
            }
            Some(1) => {
                // A standalone repository has no recorded default. Accept a single conventional branch.
                let mut found = None;
                for name in ["main", "master"] {
                    let reference = format!("refs/heads/{name}");
                    if exists(&reference)? {
                        if found.is_some() {
                            return Err(unknown);
                        }
                        found = Some((name.into(), reference));
                    }
                }
                found.ok_or(unknown)
            }
            _ => Err(unknown),
        }
    }

    /// Resolve the revision and find its base before throwing away the previous try.
    pub fn prepare(
        &mut self,
        id: &ItemId,
        review: Option<&str>,
        earlier: Option<(&str, &Path)>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let review = review
            .map(|revision| Ok::<_, String>((self.resolve(revision)?, self.default_branch()?)))
            .transpose()?;
        if let Some((revision, file)) = earlier {
            self.issue.heard.push(TurnedDown {
                head: self.resolve(revision).map_err(|_| "--earlier does not name a commit")?,
                by: None,
                findings: fs::read_to_string(file).map_err(|_| "could not read --findings")?,
            });
        }
        if self.folder.exists() {
            fs::remove_dir_all(&self.folder)?;
        }
        fs::create_dir_all(&self.folder)?;
        let Some((head, (base, default_ref))) = review else {
            return Ok(());
        };

        // The usual fetch only brings the default and Shipru's branches.
        let repo = Repo::open(&self.folder, id.repo()).map_err(|trouble| trouble.detail)?;
        let fetched = Self::git()
            .current_dir(repo.folder())
            .args(["fetch", "--quiet", "--no-tags"])
            .arg(&self.code)
            .arg(&head)
            .args(self.issue.heard.iter().map(|one| &one.head))
            .output()
            .map_err(|_| "could not run git")?;
        if !fetched.status.success() {
            return Err("could not fetch the commit to review".into());
        }
        self.issue.offered = true;
        self.issue.linked.push(self.issue.body.clone());
        let offer = Offer {
            origin: None,
            issue: self.issue.clone(),
            head,
            base,
            base_change: None,
            off_default: false,
            follow: false,
            families: vec![],
            closes: vec![],
            files: vec![],
        };
        self.offered = Some((id.clone(), offer));
        self.default_ref = Some(default_ref);
        Ok(())
    }

    fn head(&self) -> Option<String> {
        self.head.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Source for &Local {
    fn remote(&self, _: &str) -> Result<Remote, Trouble> {
        Ok(Remote {
            url: format!("file://{}", self.code.display()),
            token: None,
            default_ref: self.default_ref.clone(),
        })
    }
}

impl Visibility for &Local {}

impl Hub for &Local {
    fn places(&self) -> Vec<String> {
        self.offered.iter().map(|(id, _)| id.repo().to_owned()).collect()
    }
    fn ready(&self, _: &str) -> Result<Vec<(ItemId, Issue)>, Trouble> {
        Ok(vec![])
    }
    fn issue(&self, _: &ItemId) -> Result<Issue, Trouble> {
        Ok(self.issue.clone())
    }
    fn removes_ready(&self, _: &ItemId) -> bool {
        false
    }
    fn end_request(&self, _: &ItemId, _: &str) -> Result<(), Trouble> {
        Ok(())
    }
    fn offers(&self, _: &str) -> Result<Vec<(ItemId, Offer)>, Trouble> {
        Ok(self.offered.iter().cloned().collect())
    }
    fn offer(&self, _: &ItemId) -> Result<Option<Offer>, Trouble> {
        Ok(self.offered.as_ref().map(|(_, offer)| offer.clone()))
    }
    fn offer_merged(&self, _: &ItemId) -> Result<bool, Trouble> {
        Ok(false)
    }
    fn pushed(&self, _: &ItemId) -> Result<Option<String>, Trouble> {
        Ok(self.head())
    }
    fn push(&self, id: &ItemId, head: &str, _: bool) -> Result<bool, Trouble> {
        let pushed = Repo::open(&self.folder, id.repo())?.push(&self.remote(id.repo())?, &id.key(), head)?;
        *self.head.lock().unwrap_or_else(PoisonError::into_inner) = Some(head.to_owned());
        Ok(pushed)
    }
    fn pull(&self, _: &ItemId) -> Result<Option<Pull>, Trouble> {
        Ok(self.head().map(|head| Pull {
            number: LOCAL_PULL,
            head,
            state: PullState::Open,
        }))
    }
    fn open_pull(&self, _: &ItemId, _: &str, _: &str, _: &[String]) -> Result<u64, Trouble> {
        Ok(LOCAL_PULL)
    }
    fn has_verdict(&self, _: &ItemId, _: &str) -> Result<bool, Trouble> {
        Ok(false)
    }
    fn write_verdict(&self, _: &ItemId, _: &str, text: &str, _: &[String]) -> Result<(), Trouble> {
        println!("{text}");
        Ok(())
    }
    fn merge_requested(&self, _: &ItemId, _: &str) -> Result<bool, Trouble> {
        Ok(true)
    }
    fn review_asked(&self, _: &ItemId, _: &Pull) -> Result<bool, Trouble> {
        Ok(false)
    }
    fn request_merge(&self, _: &ItemId, _: &Pull, _: bool) -> Result<bool, Trouble> {
        Ok(true)
    }
    fn call_off(&self, _: &ItemId) -> Result<(), Trouble> {
        Ok(())
    }
    fn hand_over(&self, _: &ItemId) -> Result<(), Trouble> {
        Ok(())
    }
    fn blocked(&self, _: &ItemId, _: &str) -> Result<Option<Blocked>, Trouble> {
        Ok(None)
    }
    fn wishes(&self, _: &ItemId) -> Result<Vec<String>, Trouble> {
        Ok(vec![])
    }
    fn leaks(&self, _: &ItemId) -> Result<bool, Trouble> {
        Ok(false)
    }
    fn has_comment(&self, _: &ItemId, _: &str) -> Result<bool, Trouble> {
        Ok(false)
    }
    fn tells(&self) -> bool {
        false
    }
    fn tell(&self, _: &ItemId, _: &Told) -> Result<Delivery, Trouble> {
        Ok(Delivery::Delivered)
    }
    fn comment(&self, _: &ItemId, _: &str, text: &str) -> Result<(), Trouble> {
        println!("{text}");
        Ok(())
    }
}
