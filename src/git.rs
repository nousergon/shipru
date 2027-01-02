//! The code itself: our own bare copy of each repository, and folders filled
//! from it for one step each. No setting or hook from such a folder is ever
//! used, because an agent may have written it.

use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fmt::Write as _,
    fs::{self, File},
    io::{self, BufRead, BufReader},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::PermissionsExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use sha2::{Digest, Sha256};
use shipru_core::Ours;
use uuid::Uuid;

use crate::engine::{Change, Trouble};

/// The follow-up window in milliseconds.
pub(crate) const WEEK: u64 = 7 * 24 * 60 * 60 * 1000;

/// How much history an agent gets to read.
const HISTORY: &str = "50";
/// The author of drafts made here.
const AUTHOR: &str = "shipru@localhost";
/// Who wrote a commit that doesn't say it, such as a person's.
pub(crate) const UNKNOWN: &str = "?";
/// Git's own name for a folder with nothing in it.
const EMPTY: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// Where GitHub's workflow files are.
pub const WORKFLOWS: &str = ".github/workflows";

/// Where a repository comes from, and the sign-in for it if it needs one.
pub struct Remote {
    pub url: String,
    pub token: Option<String>,
    /// The default branch's full ref if the source's HEAD can point elsewhere.
    pub default_ref: Option<String>,
}

/// Files that are in no commit, each with a print of what it holds.
pub type Extra = BTreeMap<PathBuf, Vec<u8>>;

pub(crate) enum Repairs<'a> {
    Skip,
    Titles,
    WithBugs(&'a dyn Fn(&str) -> Result<bool, Trouble>),
}

/// Our copy of one repository.
#[derive(Debug, Clone)]
pub struct Repo {
    dir: PathBuf,
}

impl Repo {
    /// Creates our copy of a repository, or finds it.
    pub fn open(folder: &Path, name: &str) -> Result<Self, Trouble> {
        let repo = Self {
            dir: folder.join("repos").join(format!("{name}.git")),
        };
        if !repo.dir.join("HEAD").exists() {
            fs::create_dir_all(&repo.dir).map_err(broken)?;
            repo.git(["init", "--bare", "--quiet"])?;
        }
        Ok(repo)
    }

    /// A bare repository. It never holds a sign-in.
    pub fn folder(&self) -> &Path {
        &self.dir
    }

    /// Brings our copy up to date and returns the default branch's newest commit.
    pub fn fetch(&self, remote: &Remote) -> Result<String, Trouble> {
        let default = remote.default_ref.as_deref().unwrap_or("HEAD");
        let mut command = self.command([
            "fetch",
            "--prune",
            "--quiet",
            "--no-tags",
            &remote.url,
            &format!("+{default}:refs/shipru/default"),
            "+refs/heads/shipru/*:refs/shipru/pushed/*",
        ]);
        sign_in(&mut command, remote);
        output(command).map_err(|error| Trouble {
            what: Ours::Unreachable,
            ..error
        })?;
        self.git(["rev-parse", "refs/shipru/default"])
    }

    /// Gets the newest commit of a pull request, which may come from a fork.
    pub fn fetch_pull(&self, remote: &Remote, number: u64) -> Result<(), Trouble> {
        let from = format!("+refs/pull/{number}/head:refs/shipru/offered/{number}");
        let mut command = self.command(["fetch", "--quiet", "--no-tags", &remote.url, &from]);
        sign_in(&mut command, remote);
        output(command).map(drop).map_err(|error| Trouble {
            what: Ours::Unreachable,
            ..error
        })
    }

    /// Pushes exactly this commit. `false` if someone else pushed first, which is never overwritten.
    pub fn push(&self, remote: &Remote, key: &str, commit: &str) -> Result<bool, Trouble> {
        let target = format!("{commit}:refs/heads/{}", branch(key));
        let mut command = self.command(["push", "--porcelain", &remote.url, &target]);
        sign_in(&mut command, remote);
        let pushed = command.output().map_err(broken)?;
        if pushed.status.success() {
            self.draft_git(["update-ref", &sent_ref(key), commit])?;
            return Ok(true);
        }
        // The form that programs may rely on: a line that starts with "!" and ends with the reason.
        let said = String::from_utf8_lossy(&pushed.stdout);
        let mut refused = said.lines().filter(|line| line.starts_with('!'));
        if refused.any(|line| line.contains("(fetch first)") || line.contains("(non-fast-forward)")) {
            return Ok(false);
        }
        let detail = format!("{said}{}", String::from_utf8_lossy(&pushed.stderr));
        let what = if detail.contains("remote rejected") {
            Ours::Refused
        } else {
            Ours::Unreachable
        };
        Err(Trouble { what, detail })
    }

    /// Where the next draft of an issue starts: the last draft with the newest
    /// code merged in. If the two conflict, the new code wins and the draft is
    /// written again on top. The published branch only ever moves forward.
    pub fn start(&self, key: &str, default: &str) -> Result<String, Trouble> {
        let Some(last) = self.last(key)? else {
            return Ok(default.to_owned());
        };
        match self.catch_up(key, &last, default)? {
            Some(merged) => Ok(merged),
            None => self.with_latest(key, &format!("{default}^{{tree}}"), &last, default),
        }
    }

    /// The default branch's code, as the newest commit of the issue's branch. What was there stays in its history, so nothing
    /// is ever pushed by force.
    fn over(&self, last: &str, default: &str) -> Result<String, Trouble> {
        self.join(&format!("{default}^{{tree}}"), last, default)
    }

    /// Lets the next draft begin from the default branch. `false` if a person wrote into the issue's branch: their work is
    /// never dropped.
    pub fn start_again(&self, key: &str, default: &str) -> Result<bool, Trouble> {
        let Some(last) = self.last(key)? else {
            return Ok(true);
        };
        let writers = self.writers(key)?;
        if writers.iter().any(|writer| writer == UNKNOWN) {
            return Ok(false);
        }
        // It did already, and was asked again after a crash.
        if writers.is_empty() {
            return Ok(true);
        }
        let fresh = match self.replace(key, &last)? {
            Some((parent, _)) if self.contains(default, &parent)? => default.to_owned(),
            Some((parent, _)) => self.over(&parent, default)?,
            None => self.over(&last, default)?,
        };
        self.forget(key, &fresh)?;
        Ok(true)
    }

    /// Who wrote what an issue's branch holds, as each commit says in its message. The next draft builds on all of it.
    /// One that doesn't say it, such as one of a release before 0.1, gives `UNKNOWN`.
    pub fn writers(&self, key: &str) -> Result<Vec<String>, Trouble> {
        let Some(last) = self.last(key)? else {
            return Ok(vec![]);
        };
        let range = format!("refs/shipru/default..{last}");
        // Where the branch began again from the default branch, nothing of what came before is left.
        let merges = self.git(["log", "--merges", "--format=%H %T %P", &range])?;
        let mut since = "refs/shipru/default";
        for merge in merges.lines() {
            let [commit, tree, _, default] = merge.split(' ').collect::<Vec<_>>()[..] else {
                continue;
            };
            if self.git(["rev-parse", &format!("{default}^{{tree}}")])? == tree {
                since = commit;
                break;
            }
        }
        let since = format!("^{since}");
        self.written_by(&range, &since)
    }

    fn written_by(&self, range: &str, limit: &str) -> Result<Vec<String>, Trouble> {
        let names = self.draft_git([
            "log",
            "--reverse",
            "--no-merges",
            "--format=by %(trailers:key=Written-by,valueonly,separator=%x0aby%x20)",
            limit,
            range,
        ])?;
        let mut writers: Vec<String> = Vec::new();
        for line in names.lines() {
            let name = Some(line.trim_start_matches("by").trim())
                .filter(|name| !name.is_empty())
                .unwrap_or(UNKNOWN);
            if !writers.iter().any(|known| known == name) {
                writers.push(name.to_owned());
            }
        }
        Ok(writers)
    }

    /// The last draft of an issue.
    pub fn last(&self, key: &str) -> Result<Option<String>, Trouble> {
        let pushed = self.find(&pushed_ref(key))?;
        let ours = self.find(&draft_ref(key))?;
        Ok(match (pushed, ours) {
            (Some(pushed), Some(ours)) if self.contains(&ours, &pushed)? => Some(ours),
            (Some(pushed), _) => Some(pushed),
            (None, ours) => ours,
        })
    }

    /// An issue's commit with the newest code merged in, or `None` if the two conflict.
    pub fn catch_up(&self, key: &str, commit: &str, default: &str) -> Result<Option<String>, Trouble> {
        if self.contains(commit, default)? {
            return Ok(Some(commit.to_owned()));
        }
        let Some(tree) = self.merge_tree(commit, default)? else {
            return Ok(None);
        };
        self.with_latest(key, &tree, commit, default).map(Some)
    }

    fn merge_tree(&self, left: &str, right: &str) -> Result<Option<String>, Trouble> {
        self.try_git(["merge-tree", "--write-tree", "--name-only", left, right])
    }

    fn with_latest(&self, key: &str, tree: &str, last: &str, default: &str) -> Result<String, Trouble> {
        let head = if let Some((parent, _)) = self.replace(key, last)? {
            // Merge below the draft so the next repair can still replace it.
            let base = if self.contains(default, &parent)? {
                default.to_owned()
            } else if let Some(tree) = self.merge_tree(&parent, default)? {
                self.join(&tree, &parent, default)?
            } else {
                self.over(&parent, default)?
            };
            let message = self.draft_git(["show", "-s", "--format=%B", last])?;
            self.draft_git(["commit-tree", tree, "-p", &base, "-m", &message])?
        } else {
            self.join(tree, last, default)?
        };
        self.keep(key, &head)?;
        Ok(head)
    }

    fn join(&self, tree: &str, commit: &str, default: &str) -> Result<String, Trouble> {
        let message = "Merge the latest code";
        self.draft_git(["commit-tree", tree, "-p", commit, "-p", default, "-m", message])
    }

    /// Fills an empty folder with one commit and some history. The folder
    /// shares nothing with our copy, so whoever writes there can't change it.
    pub fn check_out(&self, commit: &str, into: &Path) -> Result<(), Trouble> {
        self.bring(None, commit, into)
    }

    /// Turns a folder that was checked out at `now` into `then`, and leaves what is in no commit.
    pub fn turn(&self, folder: &Path, now: &str, then: &str) -> Result<(), Trouble> {
        // Whatever ran in the folder may have changed its git settings, and git obeys those.
        fs::remove_dir_all(folder.join(".git")).map_err(broken)?;
        self.bring(Some(now), then, folder)
    }

    fn bring(&self, now: Option<&str>, then: &str, folder: &Path) -> Result<(), Trouble> {
        let here = |args: &[&str]| {
            let mut command = git();
            command.arg("-C").arg(folder).args(args);
            output(command)
        };
        let url = format!("file://{}", self.dir.display());
        here(&["init", "--quiet", "--initial-branch=work"])?;
        if let Some(now) = now {
            // Git removes only files it knows of.
            here(&["fetch", "--quiet", "--depth", "1", &url, now])?;
            here(&["read-tree", now])?;
        }
        here(&["fetch", "--quiet", "--depth", HISTORY, &url, then])?;
        here(&["reset", "--quiet", "--hard", then]).map(drop)
    }

    /// Every file in a folder that is not part of a commit, as it is now.
    pub fn extra(&self, folder: &Path, commit: &str) -> Result<Extra, Trouble> {
        let index = self.dir.join(format!("index-{}", Uuid::new_v4()));
        output(self.on(folder, &index, &["read-tree", commit]))?;
        let listed = self.on(folder, &index, &["ls-files", "-z", "--others"]).output();
        fs::remove_file(&index).map_err(broken)?;
        let listed = listed.map_err(broken)?;
        if !listed.status.success() {
            return Err(broken(io::Error::other("it could not list the files")));
        }
        let names = listed.stdout.split(|&byte| byte == 0).filter(|name| !name.is_empty());
        let files = names.map(|name| {
            let name = PathBuf::from(OsStr::from_bytes(name.strip_suffix(b"/").unwrap_or(name)));
            Ok((name.clone(), print(&folder.join(name))?))
        });
        files.collect::<io::Result<_>>().map_err(broken)
    }

    /// Git can skip a broken ref with only a warning. Never decide what to publish from a partial answer.
    fn draft_git<const N: usize>(&self, args: [&str; N]) -> Result<String, Trouble> {
        self.try_git(args)?.ok_or_else(|| Trouble {
            what: Ours::Git,
            detail: format!("git {} failed in Repo::draft_git", args[0]),
        })
    }

    // For merge-base, merge-tree and diff --quiet, exit 1 is a negative answer.
    fn try_git<const N: usize>(&self, args: [&str; N]) -> Result<Option<String>, Trouble> {
        let failed = || Trouble {
            what: Ours::Git,
            detail: format!("git {} failed in Repo::try_git", args[0]),
        };
        let result = self.command(args).output().map_err(|_| failed())?;
        match (result.status.code(), result.stderr.as_slice()) {
            // A patch can contain arbitrary bytes, even with --text.
            (Some(0), []) if args[0] == "diff" => Ok(Some(String::from_utf8_lossy(&result.stdout).into_owned())),
            (Some(0), []) => {
                let text = String::from_utf8(result.stdout).map_err(|_| failed())?;
                Ok(Some(text.trim_end().to_owned()))
            }
            (Some(1), []) => Ok(None),
            _ => Err(failed()),
        }
    }

    /// The fetched branch covers a crash between pushing and recording the push.
    fn replace(&self, key: &str, base: &str) -> Result<Option<(String, Vec<String>)>, Trouble> {
        let (sent, pushed, default) = (sent_ref(key), pushed_ref(key), "refs/shipru/default");
        let refs = self.draft_git(["for-each-ref", "--contains", base, &sent, &pushed, default])?;
        if !refs.is_empty() {
            return Ok(None);
        }
        let about = self.draft_git(["show", "-s", "--format=%ae %P", base])?;
        let [AUTHOR, parent] = about.split(' ').collect::<Vec<_>>()[..] else {
            return Ok(None);
        };
        let writers = self.written_by(base, "--no-walk")?;
        let known = !writers.is_empty() && writers.iter().all(|name| name != UNKNOWN);
        Ok(known.then(|| (parent.to_owned(), writers)))
    }

    /// Commits what a folder holds now, without the files of `extra` that are still the same.
    /// `None` if nothing changed. Does not move the draft ref; call `keep` after checking the commit.
    pub fn commit(
        &self,
        key: &str,
        parent: &str,
        from: &Path,
        extra: &Extra,
        message: &str,
        writer: &str,
    ) -> Result<Option<String>, Trouble> {
        let index = self.dir.join(format!("index-{}", key.replace('/', "-")));
        let at = |args: &[&str]| output(self.on(from, &index, args));
        at(&["read-tree", parent])?;
        at(&["add", "--all", "."])?;
        let same = extra
            .iter()
            .filter(|(name, before)| print(&from.join(name)).is_ok_and(|now| now == **before));
        let names: Vec<_> = same
            .flat_map(|(name, _)| [name.as_os_str().as_bytes(), b"\0"])
            .collect();
        if !names.is_empty() {
            let list = index.with_extension("list");
            fs::write(&list, names.concat()).map_err(broken)?;
            let mut command = self.on(from, &index, &["update-index", "-z", "--force-remove", "--stdin"]);
            command.stdin(File::open(&list).map_err(broken)?);
            output(command)?;
            fs::remove_file(&list).map_err(broken)?;
        }
        let tree = at(&["write-tree"])?;
        fs::remove_file(&index).map_err(broken)?;
        if tree == self.git(["rev-parse", &format!("{parent}^{{tree}}")])? {
            return Ok(None);
        }
        let draft = self.replace(key, parent)?;
        let (parent, mut writers) = draft.unwrap_or_else(|| (parent.to_owned(), vec![]));
        if !writers.iter().any(|name| name == writer) {
            writers.push(writer.to_owned());
        }
        let mut message = format!("{message}\n");
        for name in writers {
            let _ = write!(message, "\nWritten-by: {name}");
        }
        let head = self.draft_git(["commit-tree", &tree, "-p", &parent, "-m", &message])?;
        Ok(Some(head))
    }

    /// Makes a checked commit the starting point for the next draft.
    pub fn keep(&self, key: &str, head: &str) -> Result<(), Trouble> {
        self.draft_git(["update-ref", &draft_ref(key), head]).map(drop)
    }

    /// Drops the last draft, history and all. The next one starts at `base` again.
    pub fn forget(&self, key: &str, base: &str) -> Result<(), Trouble> {
        self.keep(key, base)
    }

    pub fn parent(&self, head: &str) -> Result<String, Trouble> {
        self.draft_git(["rev-parse", "--verify", &format!("{head}^")])
    }

    /// Whether any of these words is in what a commit adds or removes.
    pub fn mentions(&self, base: &str, head: &str, words: &[String]) -> Result<bool, Trouble> {
        let diff = self.draft_git(["diff", "--no-ext-diff", "--no-textconv", "--text", base, head])?;
        Ok(words.iter().any(|word| diff.contains(word)))
    }

    pub fn changes_workflows(&self, base: &str, head: &str) -> Result<bool, Trouble> {
        let same = self.try_git(["diff", "--quiet", "--no-renames", base, head, "--", WORKFLOWS])?;
        Ok(same.is_none())
    }

    /// All that the issue's branch changes, seen from where it left the default branch.
    pub fn diff(&self, default: &str, head: &str) -> Result<String, Trouble> {
        self.shown(&format!("{default}...{head}"))
    }

    /// All that differs between two commits, wherever each came from.
    pub fn since(&self, earlier: &str, head: &str) -> Result<String, Trouble> {
        self.shown(&format!("{earlier}..{head}"))
    }

    /// Has the default branch changed any file of this change since the earlier draft branched off?
    pub(crate) fn default_changed(&self, earlier: &str, default: &str, head: &str) -> Result<bool, Trouble> {
        let files = |base: &str, tip: &str| {
            let range = format!("{base}...{tip}");
            self.review_diff(["diff", "--no-ext-diff", "--no-renames", "--name-only", "-z", &range])
        };
        let upstream = files(earlier, default)?;
        if upstream.is_empty() {
            return Ok(false);
        }
        let names: HashSet<_> = upstream.split_terminator('\0').collect();
        Ok(files(default, head)?
            .split_terminator('\0')
            .any(|name| names.contains(name)))
    }

    fn shown(&self, range: &str) -> Result<String, Trouble> {
        self.review_diff(["diff", "--no-ext-diff", "--no-textconv", "--no-color", range])
    }

    // A successful diff can warn about multiple merge bases. Keep Git's diagnostics out of the review.
    fn review_diff<const N: usize>(&self, args: [&str; N]) -> Result<String, Trouble> {
        self.git(args).map_err(|_| Trouble {
            what: Ours::Git,
            detail: "git diff failed in Repo::review_diff".to_owned(),
        })
    }

    /// The size of that same change, for the record.
    pub fn change(&self, default: &str, head: String) -> Result<Change, Trouble> {
        self.change_without(&[], default, head)
    }

    /// Its size without the files that match any of these. A file that only moved adds no line.
    pub fn change_without(&self, places: &[String], default: &str, head: String) -> Result<Change, Trouble> {
        let range = format!("{default}...{head}");
        let args = [
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--find-renames",
            "--numstat",
            &range,
            "--",
            ".",
        ];
        let without: Vec<String> = places.iter().map(|place| format!(":(exclude){place}")).collect();
        let stat = self.git(args.into_iter().chain(without.iter().map(String::as_str)))?;
        let mut change = Change {
            head,
            files: 0,
            added: 0,
            removed: 0,
            answers: String::new(),
        };
        for line in stat.lines() {
            // Binary files have "-" in place of the numbers.
            let mut counts = line.split('\t').map(|field| field.parse().unwrap_or(0));
            change.files += 1;
            change.added += counts.next().unwrap_or(0);
            change.removed += counts.next().unwrap_or(0);
        }
        Ok(change)
    }

    /// Whether a commit has a file at this place: a file, a folder or a pattern.
    pub fn has(&self, commit: &str, place: &str) -> Result<bool, Trouble> {
        let names = self.git(["diff", "--no-ext-diff", "--name-only", EMPTY, commit, "--", place])?;
        Ok(!names.is_empty())
    }

    /// The changed files that match any of these. Git reads each as a folder, a file or a pattern.
    pub fn touched(&self, default: &str, head: &str, places: &[String]) -> Result<Vec<String>, Trouble> {
        let range = format!("{default}...{head}");
        // Without a place to look for, git would list every file.
        if places.is_empty() {
            return Ok(vec![]);
        }
        let args = ["diff", "--no-ext-diff", "--no-renames", "--name-only", &range, "--"];
        let names = self.git(args.into_iter().chain(places.iter().map(String::as_str)))?;
        Ok(names.lines().map(str::to_owned).collect())
    }

    /// The workflow files that any commit of a change touches, also one that a later merge undid: GitHub looks at each
    /// commit. A merge itself brings nothing new. What it takes from the default branch is on GitHub already, and that
    /// needs no permission.
    pub fn workflows(&self, base: &str, head: &str) -> Result<Vec<String>, Trouble> {
        let range = format!("{base}..{head}");
        let names = self.git([
            "log",
            "--no-merges",
            "--full-history",
            "--no-renames",
            "--format=",
            "--name-only",
            &range,
            "--",
            WORKFLOWS,
        ])?;
        Ok(names
            .lines()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// The first explicit revert on the default branch in the week after a merge.
    /// Both times are milliseconds since 1970. A week still in progress is unknown.
    pub fn explicit_revert_within_week(
        &self,
        merge: &str,
        merged_at: u64,
        as_of: u64,
    ) -> Result<Option<String>, Trouble> {
        Ok(self.scan_week(merge, merged_at, as_of, Repairs::Skip)?.0)
    }

    /// Explicit revert and overlapping fix, both against the same default branch tip.
    pub fn follow_up(&self, merge: &str, merged_at: u64, as_of: u64) -> Result<(bool, bool), Trouble> {
        let (revert, repaired) = self.scan_week(merge, merged_at, as_of, Repairs::Titles)?;
        Ok((revert.is_some(), repaired))
    }

    pub(crate) fn scan_week(
        &self,
        merge: &str,
        merged_at: u64,
        as_of: u64,
        repairs: Repairs<'_>,
    ) -> Result<(Option<String>, bool), Trouble> {
        let unknown = || Trouble {
            what: Ours::Git,
            detail: "incomplete history or window in Repo::scan_week".to_owned(),
        };
        let cutoff = merged_at.checked_add(WEEK).ok_or_else(unknown)?;
        if as_of < cutoff || !full(merge) {
            return Err(unknown());
        }
        let merge = merge.to_ascii_lowercase();
        let tip = self.draft_git(["show-ref", "--verify", "--hash", "refs/shipru/default"])?;
        if !full(&tip) || tip.len() != merge.len() {
            return Err(unknown());
        }
        let range = format!("{merge}..{tip}^{{commit}}");
        let history = self.draft_git([
            "log",
            "--first-parent",
            "-z",
            "--format=%H %ct %P%n%s%n%B",
            &range,
            "--",
        ])?;
        if !history.is_empty() && !history.ends_with('\0') {
            return Err(unknown());
        }

        // The range alone doesn't prove the merge was on the first-parent chain.
        // Walk newest first, keeping the last match even when the dates run backwards.
        let mut expected = tip.as_str();
        let mut found = None;
        let mut repaired = false;
        for record in history.split_terminator('\0') {
            let (header, message) = record.split_once('\n').ok_or_else(unknown)?;
            let mut fields = header.split(' ');
            let sha = fields.next().ok_or_else(unknown)?;
            let seconds = fields.next().and_then(|s| s.parse::<u64>().ok()).ok_or_else(unknown)?;
            let at = seconds.checked_mul(1000).ok_or_else(unknown)?;
            let parent = fields.next().ok_or_else(unknown)?;
            if sha != expected || !full(parent) || fields.any(|p| !full(p)) {
                return Err(unknown());
            }
            expected = parent;
            if at <= merged_at || at > cutoff {
                continue;
            }
            let (subject, message) = message.split_once('\n').ok_or_else(unknown)?;
            if !repaired && !matches!(repairs, Repairs::Skip) {
                let fix = subject.get(..3).is_some_and(|word| word.eq_ignore_ascii_case("fix"))
                    && subject[3..].starts_with(['(', ':', '!']);
                if fix {
                    repaired = self.overlap(&merge, sha, parent)?;
                } else if let Repairs::WithBugs(closes_bug) = repairs {
                    repaired = self.overlap(&merge, sha, parent)? && closes_bug(sha)?;
                }
            }
            for line in message.lines() {
                let Some(rest) = line.strip_prefix("This reverts commit ") else {
                    continue;
                };
                let word = rest.split_whitespace().next().unwrap_or_default();
                let target = word.strip_suffix(['.', ',']).unwrap_or(word).to_ascii_lowercase();
                if target.len() < 4 || !merge.starts_with(&target) {
                    continue;
                }
                // Git lists every object with this prefix, including non-commits.
                if target == merge || self.draft_git(["rev-parse", &format!("--disambiguate={target}")])? == merge {
                    found = Some(sha.to_owned());
                    break;
                }
            }
        }
        if expected != merge {
            return Err(unknown());
        }
        Ok((found, repaired))
    }

    /// Whether a later change took out any lines still credited to the earlier one.
    pub fn repair_overlap(dir: &Path, original: &str, candidate: &str) -> Result<bool, Trouble> {
        let repo = Self { dir: dir.to_owned() };
        if !full(original) || !full(candidate) {
            return Err(incomplete());
        }
        let original = original.to_ascii_lowercase();
        let candidate = candidate.to_ascii_lowercase();
        let parent = repo.repair_parent(&original, &candidate)?;
        repo.overlap(&original, &candidate, &parent)
    }

    /// The caller has established the first-parent chain from candidate through parent to original.
    fn overlap(&self, original: &str, candidate: &str, parent: &str) -> Result<bool, Trouble> {
        let kind = self.read(["rev-parse", "--is-bare-repository", "--is-shallow-repository"], None)?;
        match kind.as_slice() {
            b"true\nfalse\n" => {}
            b"true\ntrue\n" => {
                // Blame credits inherited lines to the shallow boundary. We need to see past the original.
                self.read(["rev-parse", "--verify", &format!("{original}^1")], None)?;
            }
            _ => return Err(incomplete()),
        }
        let diff = self.read(
            [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--find-renames",
                "--diff-filter=DMR",
                "--numstat",
                "-z",
                "--unified=0",
                "--inter-hunk-context=0",
                "--submodule=short",
                parent,
                candidate,
                "--",
            ],
            None,
        )?;
        if diff.is_empty() {
            return Ok(false);
        }

        // Only the NUL-delimited stats give unquoted paths, including both sides of a rename.
        let end = diff
            .windows(2)
            .position(|pair| pair == b"\0\0")
            .ok_or_else(incomplete)?;
        let patch = String::from_utf8_lossy(&diff[end + 2..]);
        let mut patches = patch
            .strip_prefix("diff --git ")
            .filter(|text| text.ends_with('\n'))
            .ok_or_else(incomplete)?
            .split("\ndiff --git ");
        let mut parts = diff[..end].split(|&b| b == 0);
        let mut found = false;
        while let Some(stat) = parts.next() {
            let mut fields = stat.splitn(3, |&b| b == b'\t');
            let added = fields.next().ok_or_else(incomplete)?;
            let removed = fields.next().ok_or_else(incomplete)?;
            let mut path = fields.next().ok_or_else(incomplete)?;
            if path.is_empty() {
                path = parts.next().ok_or_else(incomplete)?;
                parts.next().filter(|p| !p.is_empty()).ok_or_else(incomplete)?;
            }
            if path.is_empty() {
                return Err(incomplete());
            }
            let counts = if added == b"-" && removed == b"-" {
                None
            } else {
                Some((number(added)?, number(removed)?))
            };
            let path = OsStr::from_bytes(path);
            let patch = patches.next().ok_or_else(incomplete)?;
            for (start, count) in old_ranges(patch, counts)? {
                found |= self.blamed_on(parent, path, start, count, original)?;
            }
        }
        if patches.next().is_some() {
            return Err(incomplete());
        }
        Ok(found)
    }

    fn repair_parent(&self, original: &str, candidate: &str) -> Result<String, Trouble> {
        let tip = self.read(["show-ref", "--verify", "--hash", "refs/shipru/default"], None)?;
        let tip = std::str::from_utf8(&tip)
            .ok()
            .and_then(|s| s.strip_suffix('\n'))
            .ok_or_else(incomplete)?;
        if !full(tip) || tip.len() != original.len() || tip.len() != candidate.len() {
            return Err(incomplete());
        }

        // The range excludes the original. Check that following first parents actually reaches it.
        let range = format!("{original}..{tip}");
        let history = self.read(["rev-list", "--first-parent", "--parents", &range, "--"], None)?;
        let mut expected = tip;
        let mut parent = None;
        for line in std::str::from_utf8(&history).map_err(|_| incomplete())?.lines() {
            let mut fields = line.split(' ');
            if fields.next() != Some(expected) {
                return Err(incomplete());
            }
            let first = fields.next().ok_or_else(incomplete)?;
            if !full(first) || fields.any(|sha| !full(sha)) {
                return Err(incomplete());
            }
            if expected == candidate {
                parent = Some(first);
            }
            expected = first;
        }
        if expected != original {
            return Err(incomplete());
        }
        parent.map(str::to_owned).ok_or_else(incomplete)
    }

    fn blamed_on(
        &self,
        parent: &str,
        path: &OsStr,
        start: usize,
        count: usize,
        original: &str,
    ) -> Result<bool, Trouble> {
        let range = format!("{start},+{count}");
        let blame = self.read(
            [
                "blame",
                "--first-parent",
                "--no-textconv",
                "--porcelain",
                "-L",
                &range,
                parent,
                "--",
            ],
            Some(path),
        )?;
        let blame = String::from_utf8_lossy(&blame);
        let mut lines = blame.lines();
        let mut found = false;
        for offset in 0..count {
            let mut fields = lines.next().ok_or_else(incomplete)?.split(' ');
            let sha = fields.next().ok_or_else(incomplete)?;
            let from = fields.next().ok_or_else(incomplete)?;
            let at = fields.next().ok_or_else(incomplete)?;
            if !full(sha)
                || sha.len() != original.len()
                || number(from)? == 0
                || number(at)? != start.checked_add(offset).ok_or_else(incomplete)?
                || !lines.any(|line| line.starts_with('\t'))
            {
                return Err(incomplete());
            }
            found |= sha == original;
        }
        if lines.next().is_some() {
            return Err(incomplete());
        }
        Ok(found)
    }

    fn read<const N: usize>(&self, args: [&str; N], path: Option<&OsStr>) -> Result<Vec<u8>, Trouble> {
        let result = self
            .command(args)
            .args(path)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .output()
            .map_err(|_| incomplete())?;
        if !result.status.success() || !result.stderr.is_empty() {
            return Err(incomplete());
        }
        Ok(result.stdout)
    }

    /// How many lines a landed change added, and how many of those the default branch still had at `then`, in
    /// seconds since 1970. A line that moved with its file counts as kept.
    pub fn kept(&self, commit: &str, then: u64) -> Result<(u32, u32), Trouble> {
        let default = "refs/shipru/default";
        let before = format!("--before=@{then}");
        let end = self.git(["rev-list", "-1", "--first-parent", &before, default])?;
        // A merge commit brings several, and each line names the one it came from.
        let range = format!("{commit}^1..{commit}");
        let ours = self.git(["rev-list", &range])?;
        let added = self.change(&format!("{commit}^1"), commit.to_owned())?.added;
        let renamed = self.git([
            "diff",
            "--no-ext-diff",
            "-z",
            "-M",
            "--name-status",
            "--diff-filter=R",
            commit,
            &end,
        ])?;
        let renamed: Vec<_> = renamed.split('\0').collect();
        let renamed: BTreeMap<_, _> = renamed.as_chunks().0.iter().map(|[_, old, new]| (*old, *new)).collect();
        let files = self.git(["diff", "--no-ext-diff", "-z", "--name-only", "--diff-filter=d", &range])?;
        let mut kept = 0;
        for file in files.split('\0').filter(|file| !file.is_empty()) {
            let file = renamed.get(file).unwrap_or(&file);
            if self.find(&format!("{end}:{file}"))?.is_some() {
                let lines = self.git(["blame", "-l", "-s", &end, "--", file])?;
                let from = lines.lines().filter_map(|line| line.split(' ').next());
                kept += from.filter(|name| ours.lines().any(|one| one == *name)).count();
            }
        }
        // A binary file has lines here, but none that were counted as added.
        Ok((u32::try_from(kept).unwrap_or(u32::MAX).min(added), added))
    }

    /// A commit of the default branch, in full, and the one before it.
    pub fn step(&self, commit: &str) -> Result<(String, String), Trouble> {
        if !self.contains("refs/shipru/default", commit)? {
            return Err(broken(io::Error::other(format!(
                "{commit} is not on the default branch"
            ))));
        }
        let of = |name: &str| self.git(["rev-parse", "--verify", name]);
        Ok((of(&format!("{commit}^1"))?, of(&format!("{commit}^{{commit}}"))?))
    }

    /// Makes `place` a repository whose newest commit is this one. Nothing later is in it.
    pub fn end_at(&self, commit: &str, place: &Path) -> Result<(), Trouble> {
        if place.exists() {
            fs::remove_dir_all(place).map_err(broken)?;
        }
        fs::create_dir_all(place).map_err(broken)?;
        let there = |args: &[&str]| {
            let mut command = git();
            command.env("GIT_DIR", place).args(args);
            output(command)
        };
        there(&["init", "--bare", "--quiet", "--initial-branch=main"])?;
        let from = format!("file://{}", self.dir.display());
        there(&[
            "fetch",
            "--quiet",
            "--no-tags",
            &from,
            &format!("{commit}:refs/heads/main"),
        ])
        .map(drop)
    }

    /// `head`, but with everything in `places` exactly as it is in another commit.
    pub fn overlay(&self, head: &str, other: &str, places: &[String]) -> Result<String, Trouble> {
        let index = self.dir.join(format!("index-{}", Uuid::new_v4()));
        let args = ["diff-tree", "-r", "-z", "--no-renames", head, other, "--"];
        let changed = self.command(args.into_iter().chain(places.iter().map(String::as_str)));
        let changed = output(changed)?;
        // From `:mode mode name name status` and a path, to `mode name` and a path. A file that is gone has mode 0.
        let mut parts = changed.split('\0').filter(|part| !part.is_empty());
        let mut list = String::new();
        while let (Some(about), Some(path)) = (parts.next(), parts.next()) {
            let fields: Vec<_> = about.split(' ').collect();
            let [_, mode, _, name, _] = fields[..] else {
                return Err(broken(io::Error::other("git described a change in a new way")));
            };
            let _ = write!(list, "{mode} {name}\t{path}\0");
        }
        let wanted = index.with_extension("list");
        fs::write(&wanted, list).map_err(broken)?;
        let at = |args: &[&str]| {
            let mut command = self.command(args.iter().copied());
            command.env("GIT_INDEX_FILE", &index);
            command.stdin(File::open(&wanted).map_err(broken)?);
            output(command)
        };
        at(&["read-tree", head])?;
        at(&["update-index", "-z", "--index-info"])?;
        let tree = at(&["write-tree"])?;
        fs::remove_file(&index)
            .and_then(|()| fs::remove_file(&wanted))
            .map_err(broken)?;
        self.git(["commit-tree", &tree, "-p", head, "-m", "Add the tests"])
    }

    /// The number of lines a file has in a commit. `None` if it isn't there.
    pub fn lines(&self, commit: &str, file: &str) -> Result<Option<usize>, Trouble> {
        let Some(blob) = self.find(&format!("{commit}:{file}"))? else {
            return Ok(None);
        };
        Ok(Some(self.git(["cat-file", "-p", &blob])?.lines().count()))
    }

    /// Whether a file has every word of this name in a commit. A test's name can hold more than one, as in `Kind/case`.
    pub fn holds(&self, commit: &str, file: &str, name: &str) -> Result<bool, Trouble> {
        let Some(blob) = self.find(&format!("{commit}:{file}"))? else {
            return Ok(false);
        };
        let text = self.git(["cat-file", "-p", &blob])?;
        let words = |text| str::split(text, |c: char| !c.is_alphanumeric() && c != '_');
        let there: HashSet<&str> = words(&text).collect();
        Ok(words(name).all(|word| word.is_empty() || there.contains(word)))
    }

    /// What a name in Git stands for, if anything.
    pub fn find(&self, name: &str) -> Result<Option<String>, Trouble> {
        let found = self.command(["rev-parse", "--verify", "--quiet", name]).output();
        let found = found.map_err(broken)?;
        let text = String::from_utf8_lossy(&found.stdout).trim().to_owned();
        Ok(found.status.success().then_some(text))
    }

    fn contains(&self, commit: &str, earlier: &str) -> Result<bool, Trouble> {
        let result = self.try_git(["merge-base", "--is-ancestor", earlier, commit])?;
        Ok(result.is_some())
    }

    fn git<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> Result<String, Trouble> {
        output(self.command(args))
    }

    fn on(&self, folder: &Path, index: &Path, args: &[&str]) -> Command {
        let mut command = self.command(args.iter().copied());
        command.env("GIT_INDEX_FILE", index).env("GIT_WORK_TREE", folder);
        command.current_dir(folder);
        command
    }

    fn command<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> Command {
        let mut command = git();
        command.env("GIT_DIR", &self.dir).args(args);
        command
    }
}

pub(crate) fn full(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn incomplete() -> Trouble {
    Trouble {
        what: Ours::Git,
        detail: "incomplete Git data in Repo::repair_overlap".to_owned(),
    }
}

fn number(value: impl AsRef<[u8]>) -> Result<usize, Trouble> {
    std::str::from_utf8(value.as_ref())
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(incomplete)
}

fn hunk_range(value: &str) -> Result<(usize, usize), Trouble> {
    let (start, count) = value.split_once(',').unwrap_or((value, "1"));
    Ok((number(start)?, number(count)?))
}

/// Check both sides against Git's line totals so a missing hunk can't look like no overlap.
fn old_ranges(patch: &str, counts: Option<(usize, usize)>) -> Result<Vec<(usize, usize)>, Trouble> {
    let mut ranges = Vec::new();
    let mut totals = (0usize, 0usize);
    let mut binary = false;
    for line in patch.lines() {
        if line.starts_with("Binary files ") && line.ends_with(" differ") {
            binary = true;
        }
        if !line.starts_with("@@") {
            continue;
        }
        let header = line
            .strip_prefix("@@ -")
            .and_then(|s| s.split_once(" @@"))
            .ok_or_else(incomplete)?
            .0;
        let (old, new) = header.split_once(" +").ok_or_else(incomplete)?;
        let (start, removed) = hunk_range(old)?;
        let (_, added) = hunk_range(new)?;
        totals.0 = totals.0.checked_add(added).ok_or_else(incomplete)?;
        totals.1 = totals.1.checked_add(removed).ok_or_else(incomplete)?;
        if removed > 0 {
            if start == 0 {
                return Err(incomplete());
            }
            ranges.push((start, removed));
        }
    }
    if binary != counts.is_none() || totals != counts.unwrap_or_default() {
        return Err(incomplete());
    }
    Ok(ranges)
}

/// Tells one state of a file from another. What a folder holds is not looked at.
fn print(path: &Path) -> io::Result<Vec<u8>> {
    let about = fs::symlink_metadata(path)?;
    if about.is_symlink() {
        return Ok(fs::read_link(path)?.into_os_string().into_vec());
    }
    let mut hash = Sha256::new();
    if about.is_file() {
        hash.update(about.permissions().mode().to_le_bytes());
        let mut file = BufReader::with_capacity(1 << 16, File::open(path)?);
        while let part @ [_, ..] = file.fill_buf()? {
            hash.update(part);
            let read = part.len();
            file.consume(read);
        }
    }
    Ok(hash.finalize().to_vec())
}

/// The branch for an issue's pull request.
pub fn branch(key: &str) -> String {
    format!("shipru/{key}")
}

/// The first number whose branch is still free in somebody's repository.
pub fn free_number(code: &Path) -> Result<u64, Trouble> {
    let mut command = git();
    command
        .arg("-C")
        .arg(code)
        .args(["for-each-ref", "--format=%(refname:lstrip=3)", "refs/heads/shipru"]);
    let taken = output(command)?;
    let taken = taken.lines().filter_map(|number| number.parse::<u64>().ok());
    Ok(taken.max().unwrap_or(0) + 1)
}

fn pushed_ref(key: &str) -> String {
    format!("refs/shipru/pushed/{key}")
}

fn sent_ref(key: &str) -> String {
    format!("refs/shipru/sent/{key}")
}

fn draft_ref(key: &str) -> String {
    format!("refs/shipru/draft/{key}")
}

/// Git with none of the machine's settings, so it does the same everywhere.
fn git() -> Command {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        let name_text = name.to_string_lossy();
        // Certificates are the network's business, not ours.
        if name_text.starts_with("GIT_") && !name_text.starts_with("GIT_SSL_") {
            command.env_remove(name);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Shipru")
        .env("GIT_AUTHOR_EMAIL", AUTHOR)
        .env("GIT_COMMITTER_NAME", "Shipru")
        .env("GIT_COMMITTER_EMAIL", AUTHOR)
        .stdin(Stdio::null());
    command
}

/// The token goes in the environment, because every program can read another's arguments.
fn sign_in(command: &mut Command, remote: &Remote) {
    if let Some(token) = &remote.token {
        command
            .env("SHIPRU_TOKEN", token)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "credential.helper")
            .env(
                "GIT_CONFIG_VALUE_0",
                "!f() { echo username=x-access-token; echo \"password=$SHIPRU_TOKEN\"; }; f",
            );
    }
}

fn output(mut command: Command) -> Result<String, Trouble> {
    let output = command.output().map_err(broken)?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned());
    }
    let step = command
        .get_args()
        .find(|arg| !arg.to_string_lossy().starts_with('-'))
        .unwrap_or_default();
    Err(Trouble {
        what: Ours::Git,
        detail: format!(
            "git {} failed: {}",
            step.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    })
}

fn broken(error: io::Error) -> Trouble {
    Trouble {
        what: Ours::Git,
        detail: format!("git could not run: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MERGED: u64 = 1_700_000_000_000;
    const CUTOFF: u64 = 1_700_604_800_000;

    fn commit(repo: &Repo, parents: &[&str], at: u64, message: &str) -> String {
        commit_tree(repo, EMPTY, parents, at, message)
    }

    fn commit_tree(repo: &Repo, tree: &str, parents: &[&str], at: u64, message: &str) -> String {
        let mut command = repo.command(["commit-tree", tree, "-m", message]);
        for parent in parents {
            command.args(["-p", parent]);
        }
        let date = format!("@{} +0000", at / 1000);
        command.env("GIT_AUTHOR_DATE", &date).env("GIT_COMMITTER_DATE", &date);
        output(command).unwrap()
    }

    fn default(repo: &Repo, tip: &str) {
        repo.git(["update-ref", "refs/shipru/default", tip]).unwrap();
    }

    #[test]
    fn a_warning_about_multiple_merge_bases_stops_the_review() {
        let folder = tempfile::tempdir().unwrap();
        let repo = Repo::open(folder.path(), "code").unwrap();
        let left = commit(&repo, &[], MERGED, "left");
        let right = commit(&repo, &[], MERGED, "right");
        let base = commit(&repo, &[&left, &right], MERGED, "merge right");
        let head = commit(&repo, &[&right, &left], MERGED, "merge left");
        assert_eq!(repo.diff(&base, &head).unwrap(), "");
        assert!(!repo.default_changed(&head, &base, &head).unwrap());
    }

    #[test]
    fn an_abbreviated_revert_target_is_missed() {
        let folder = tempfile::tempdir().unwrap();
        let repo = Repo::open(folder.path(), "code").unwrap();
        let merge = commit(&repo, &[], MERGED, "land");
        let short = repo.git(["rev-parse", "--short=7", &merge]).unwrap();
        for message in [
            format!("Revert \"land\"\n\nThis reverts commit {short}. The change broke the build."),
            format!("This reverts commit {merge}, reversing changes made to its parent."),
        ] {
            let revert = commit(&repo, &[&merge], MERGED + 1000, &message);
            default(&repo, &revert);
            assert_eq!(
                repo.explicit_revert_within_week(&merge, MERGED, CUTOFF).unwrap(),
                Some(revert)
            );
        }
    }

    #[test]
    fn the_wrong_commit_gets_credit_for_a_revert() {
        let folder = tempfile::tempdir().unwrap();
        let repo = Repo::open(folder.path(), "code").unwrap();
        // With the fixed identity and date these two commits share four hex digits.
        let merge = commit(&repo, &[], MERGED, "merge 53");
        let other = commit(&repo, &[], MERGED, "merge 114");
        assert_eq!(&merge[..4], &other[..4]);
        let message = format!("This reverts commit {merge}.");
        let early = commit(&repo, &[&merge], MERGED - 1000, &message);
        let side = commit(&repo, &[&merge], MERGED + 1000, &message);
        let wrong = format!(
            "This reverts commit {other}.\nThis reverts commit {}.\nThis reverts commit {merge}oops\nquoted: {message}",
            &merge[..4]
        );
        let join = commit(&repo, &[&early, &side], MERGED + 2000, &wrong);
        default(&repo, &join);
        let scan = || repo.explicit_revert_within_week(&merge, MERGED, CUTOFF).unwrap();
        assert_eq!(scan(), None);
        assert!(repo.explicit_revert_within_week(&side, MERGED, CUTOFF).is_err());

        let first = commit(&repo, &[&join], MERGED + 3000, &message);
        let undo = commit(
            &repo,
            &[&first],
            MERGED + 4000,
            &format!("This reverts commit {first}."),
        );
        default(&repo, &undo);
        assert_eq!(scan().as_ref(), Some(&first));
        default(&repo, &commit(&repo, &[&undo], MERGED + 5000, &message));
        assert_eq!(scan(), Some(first));
    }

    #[test]
    fn the_seven_day_boundary_counts_the_wrong_commit() {
        let folder = tempfile::tempdir().unwrap();
        let repo = Repo::open(folder.path(), "code").unwrap();
        let merge = commit(&repo, &[], MERGED, "land");
        let message = format!("This reverts commit {merge}.");
        let same = commit(&repo, &[&merge], MERGED, &message);
        let late = commit(&repo, &[&same], CUTOFF + 1000, &message);
        default(&repo, &late);
        assert_eq!(
            repo.explicit_revert_within_week(&merge, MERGED, CUTOFF + 1000).unwrap(),
            None
        );

        let last = commit(&repo, &[&late], CUTOFF, &message);
        default(&repo, &commit(&repo, &[&last], MERGED - 1000, "clock went back"));
        assert!(repo.explicit_revert_within_week(&merge, MERGED, CUTOFF - 1).is_err());
        assert_eq!(
            repo.explicit_revert_within_week(&merge, MERGED, CUTOFF).unwrap(),
            Some(last)
        );
    }

    #[test]
    fn bug_metadata_counts_a_change_without_line_overlap() {
        let folder = tempfile::tempdir().unwrap();
        let repo = Repo::open(folder.path(), "code").unwrap();
        let change = |parent: &str, at, subject, contents: &str| {
            let file = folder.path().join("code");
            fs::write(&file, contents).unwrap();
            let blob = repo.git(["hash-object", "-w", file.to_str().unwrap()]).unwrap();
            repo.git(["update-index", "--add", "--cacheinfo", &format!("100644,{blob},code")])
                .unwrap();
            let tree = repo.git(["write-tree"]).unwrap();
            commit_tree(&repo, &tree, &[parent], at, subject)
        };
        let base = commit(&repo, &[], MERGED - 1000, "base");
        let merge = change(&base, MERGED, "land", "one\ntwo\nthree\n");
        let same = change(&merge, MERGED, "same second", "two\nthree\n");
        let candidate = change(&same, CUTOFF, "correct", "three\n");
        let other = change(&candidate, CUTOFF, "add", "three\nfour\n");
        let late = change(&other, CUTOFF + 1000, "late", "four\n");
        default(&repo, &late);
        let scan = |check: &dyn Fn(&str) -> Result<bool, Trouble>| {
            repo.scan_week(&merge, MERGED, CUTOFF + 1000, Repairs::WithBugs(check))
        };
        let negative = |sha: &str| {
            assert_eq!(sha, candidate);
            Ok(false)
        };
        assert_eq!(scan(&negative).unwrap(), (None, false));
        assert!(scan(&|_| Err(incomplete())).is_err());
        assert_eq!(scan(&|sha| Ok(sha == candidate)).unwrap(), (None, true));

        let fix = change(&other, CUTOFF, "fix: correct", "four\n");
        default(&repo, &fix);
        assert_eq!(scan(&|_| panic!("fix needs no lookup")).unwrap(), (None, true));
    }

    #[test]
    fn missing_history_is_reported_as_a_clean_scan() {
        let folder = tempfile::tempdir().unwrap();
        let repo = Repo::open(folder.path(), "code").unwrap();
        let merge = commit(&repo, &[], MERGED, "land");
        let scan = |sha: &str| repo.explicit_revert_within_week(sha, MERGED, CUTOFF);
        assert!(scan(&merge).is_err());
        // rev-parse falls back to a branch with this name when the exact ref is missing.
        repo.git(["update-ref", "refs/heads/refs/shipru/default", &merge])
            .unwrap();
        assert!(scan(&merge).is_err());
        default(&repo, &merge);
        assert_eq!(scan(&merge).unwrap(), None);
        assert!(scan("").is_err());
        assert!(scan("HEAD").is_err());
        assert!(scan(&merge[..7]).is_err());
        assert!(scan(&"0".repeat(40)).is_err());
        assert!(repo.explicit_revert_within_week(&merge, u64::MAX, u64::MAX).is_err());
        default(&repo, &commit(&repo, &[&merge], MERGED + 1000, "keep it"));
        assert_eq!(scan(&merge).unwrap(), None);

        // Git can successfully print a log with an empty committer timestamp.
        let record = folder.path().join("commit");
        fs::write(
            &record,
            format!(
                "tree {EMPTY}\nparent {merge}\nauthor A <a> 1700000000 +0000\ncommitter A <a> invalid +0000\n\nland\n"
            ),
        )
        .unwrap();
        let mut hash = repo.command(["hash-object", "-w", "--literally", "-t", "commit"]);
        hash.arg(record);
        default(&repo, &output(hash).unwrap());
        assert!(scan(&merge).is_err());
    }
}
