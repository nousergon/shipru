//! The one record of everything that happened. A stage is never stored on its
//! own: it is always computed from the events.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Value;
use shipru_core::{Event, Fault, Illegal, Item, ItemId, Ours, Stage};

/// One row, with the item as it was after it.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: ItemId,
    /// Milliseconds since 1970, UTC.
    pub at: u64,
    pub event: Event,
    pub after: Item,
}

/// An item that is not finished, with the labels its issue had when it was taken.
#[derive(Debug, Clone)]
pub struct Waiting {
    pub id: ItemId,
    pub stage: Stage,
    /// An agent has worked on it since it was labelled.
    pub begun: bool,
    /// It is a pull request that somebody else offered for review.
    pub offered: bool,
    pub labels: Vec<String>,
    /// When it was labelled, in milliseconds since 1970, UTC.
    pub since: u64,
    /// When something last happened to it.
    pub last: u64,
}

/// Raised by one with every change to `ledger.sql`, together with the step that upgrades an older file.
const FORMAT: i64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("another Shipru is already using {}", .0.display())]
    InUse(PathBuf),
    #[error("there is no ledger at {}", .0.display())]
    Missing(PathBuf),
    #[error("the ledger has format {found}, and this Shipru reads format {FORMAT}. Install the version that wrote it")]
    OtherFormat { found: i64 },
    #[error("{item}: {source}")]
    Illegal { item: ItemId, source: Illegal },
    #[error("the ledger does not balance: {item} entry {seq}: {problem}")]
    Unbalanced { item: String, seq: i64, problem: String },
    #[error("a newer release of Shipru wrote about {0} what this one can't read")]
    Newer(ItemId),
    #[error("the ledger file is damaged: {0}")]
    Damaged(String),
    #[error("the ledger could not be read or written: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("the ledger's lock file could not be used: {0}")]
    Lock(#[from] std::io::Error),
    #[error("an event could not be written as JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// How many items are in each stage. They add up to the items ever seen.
pub type Balance = BTreeMap<Stage, u64>;

/// What an agent used in some time. Costs are in millionths of a US dollar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Used {
    pub cost: u64,
    /// The cost of its dearest session.
    pub dearest: u64,
    pub tokens: u64,
}

/// Why another pull request is a version of this work.
pub enum Rival {
    SameIssue(ItemId),
    SameFiles(ItemId),
}

/// A ledger opened for reading. Any number may be open while Shipru runs. The second part names the items about which a
/// newer release wrote what this one can't read. They are left alone, so that a step back to an older release can work on
/// the others.
pub struct Reader(Connection, BTreeSet<ItemId>);

/// The only ledger that can be written. It holds the lock until it is dropped or its process dies.
pub struct Ledger {
    reader: Reader,
    lock: Lock,
}

struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing alone leaves the lock held by a child between fork and exec.
        let _ = self.0.unlock();
    }
}

// Both offers and issues compare distinct paths against the new request's list.
const OVERLAP: &str = "EXISTS (SELECT 1 FROM own_files)
                     AND 2 * (SELECT count(*) FROM own_files WHERE value IN (
                         SELECT value FROM json_each(e.event, '$.files')
                     )) >= (SELECT count(*) FROM own_files)";

fn recent() -> i64 {
    const RECENT: Duration = Duration::from_secs(14 * 24 * 60 * 60);
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(RECENT);
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

impl Reader {
    pub fn open(path: &Path) -> Result<Self, Error> {
        if !path.exists() {
            return Err(Error::Missing(path.to_owned()));
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        match format(&db)? {
            FORMAT => Self::over(db),
            found => Err(Error::OtherFormat { found }),
        }
    }

    fn over(db: Connection) -> Result<Self, Error> {
        let mut newer = BTreeSet::new();
        for item in items(&db)? {
            if let Err(Error::Newer(id)) = replay(&db, &item, |_| ()) {
                newer.insert(id);
            }
        }
        Ok(Self(db, newer))
    }

    /// The items that only a newer release can work on.
    pub fn newer(&self) -> &BTreeSet<ItemId> {
        &self.1
    }

    /// How long ago the program that works on this ledger last saw its issues. `None` if none works on it.
    pub fn seen(path: &Path) -> Result<Option<Duration>, Error> {
        let Ok(lock) = File::open(lock_path(path)) else {
            return Ok(None);
        };
        match lock.try_lock_shared() {
            Ok(()) => {
                lock.unlock().map_err(Error::Lock)?;
                Ok(None)
            }
            Err(TryLockError::WouldBlock) => Ok(Some(lock.metadata()?.modified()?.elapsed().unwrap_or_default())),
            Err(TryLockError::Error(error)) => Err(Error::Lock(error)),
        }
    }

    /// Where one item is now.
    pub fn item(&self, id: &ItemId) -> Result<Option<Item>, Error> {
        Ok(replay(&self.0, &id.to_string(), |_| ())?.map(|(item, _)| item))
    }

    /// The items Shipru still has work on. Whoever asked first comes first, and an item that was asked for anew waits
    /// behind the others.
    pub fn unfinished(&self) -> Result<Vec<Waiting>, Error> {
        let mut latest = self.0.prepare_cached(
            "SELECT e.item, e.to_stage, taken.event ->> 'labels', taken.at,
                 EXISTS (SELECT 1 FROM entry WHERE item = e.item AND kind IN ('started', 'worked') AND seq > taken.seq),
                 e.at, taken.kind = 'offered'
             FROM entry AS e
             JOIN entry AS taken ON taken.item = e.item AND taken.seq = (
                 SELECT max(seq) FROM entry WHERE item = e.item AND kind IN ('admitted', 'relabelled', 'offered')
             )
             WHERE e.seq = (SELECT max(seq) FROM entry WHERE item = e.item)
             ORDER BY taken.id",
        )?;
        let mut rows = latest.query([])?;
        let mut waiting = vec![];
        while let Some(row) = rows.next()? {
            let (item, stage, labels): (String, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            let stage = Stage::ALL.into_iter().find(|known| known.name() == stage);
            if let (Ok(id), Some(stage)) = (item.parse(), stage.filter(|stage| stage.unfinished()))
                && !self.1.contains(&id)
            {
                let labels = serde_json::from_str(&labels)?;
                let since = row.get::<_, i64>(3)?.unsigned_abs();
                waiting.push(Waiting {
                    id,
                    stage,
                    begun: row.get(4)?,
                    labels,
                    since,
                    last: row.get::<_, i64>(5)?.unsigned_abs(),
                    offered: row.get(6)?,
                });
            }
        }
        Ok(waiting)
    }

    /// The most recent used-up issue changing the same repository, then the lowest item id.
    pub fn predecessor(&self, id: &ItemId, files: &[String]) -> Result<Option<ItemId>, Error> {
        if files.is_empty() {
            return Ok(None);
        }
        let mut query = self.0.prepare_cached(&format!(
            "WITH own_files AS (SELECT DISTINCT value FROM json_each(?1))
             SELECT e.item, max(stop.at) FROM entry AS e JOIN entry AS stop ON stop.item = e.item
             WHERE e.kind = 'lineage' AND stop.kind = 'stopped' AND stop.event ->> 'why' = 'used_up'
                 AND stop.at >= ?2 AND {OVERLAP}
             GROUP BY e.item"
        ))?;
        let mut rows = query.query((serde_json::to_string(files)?, recent()))?;
        let mut best = None;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let other: ItemId = name
                .parse()
                .map_err(|_| Error::Damaged("invalid issue identifier".into()))?;
            if other.repo() == id.repo() && other.issue() != id.issue() {
                let candidate = (std::cmp::Reverse(row.get::<_, i64>(1)?), other);
                if best.as_ref().is_none_or(|known| candidate < *known) {
                    best = Some(candidate);
                }
            }
        }
        Ok(best.map(|(_, id)| id))
    }

    /// Other offers that close the same issue, using the full offer history. If this offer's latest version names
    /// no issue, also include recent offers in the same repository that share at least half its listed paths.
    /// The caller checks whether GitHub merged the file-only matches.
    pub fn rivals(&self, id: &ItemId) -> Result<Vec<Rival>, Error> {
        let mut others = self.0.prepare_cached(&format!(
            "WITH own_issues AS (
                 SELECT own.value FROM entry, json_each(entry.event, '$.closes') AS own
                 WHERE entry.item = ?1 AND entry.kind = 'offered'
             ), latest_offer AS (
                 SELECT event FROM entry WHERE item = ?1 AND kind = 'offered' ORDER BY seq DESC LIMIT 1
             ), own_files AS (
                 SELECT DISTINCT value FROM json_each((SELECT event FROM latest_offer), '$.files')
             ), matches AS (
                 SELECT e.item, 1 AS same_issue FROM entry AS e, json_each(e.event, '$.closes') AS issue
                 WHERE e.kind = 'offered' AND e.item != ?1 AND issue.value IN (SELECT value FROM own_issues)
                 UNION ALL
                 SELECT e.item, 0 FROM entry AS e
                 WHERE e.kind = 'offered' AND e.item != ?1 AND e.at >= ?3
                     AND substr(e.item, 1, instr(e.item, '#') - 1) = ?2
                     AND e.seq = (SELECT max(seq) FROM entry WHERE item = e.item AND kind = 'offered')
                     AND NOT EXISTS (SELECT 1 FROM entry WHERE item = e.item AND kind = 'merged')
                     AND NOT EXISTS (SELECT 1 FROM json_each((SELECT event FROM latest_offer), '$.closes'))
                     AND {OVERLAP}
             )
             SELECT item, max(same_issue) FROM matches GROUP BY item ORDER BY max(same_issue) DESC, item",
        ))?;
        let since = recent();
        let rows = others.query_map((id.to_string(), id.repo(), since), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?;
        Ok(rows
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter_map(|(name, same_issue)| {
                let id = name.parse().ok()?;
                Some(if same_issue {
                    Rival::SameIssue(id)
                } else {
                    Rival::SameFiles(id)
                })
            })
            .collect())
    }

    /// Whether this commit was once the newest of an item.
    pub fn has_head(&self, id: &ItemId, head: &str) -> Result<bool, Error> {
        Ok(self.0.query_row(
            "SELECT EXISTS (SELECT 1 FROM entry WHERE item = ?1 AND event ->> 'head' = ?2)",
            [&id.to_string(), head],
            |row| row.get(0),
        )?)
    }

    /// How many issues were finished at `since` or later: landed, or found done already.
    pub fn finished(&self, since: u64) -> Result<u32, Error> {
        Ok(self.0.query_row(
            "SELECT count(DISTINCT item) FROM entry WHERE at >= ?1 AND kind IN ('merged', 'already_done')",
            [i64::try_from(since).unwrap_or(i64::MAX)],
            |row| row.get(0),
        )?)
    }

    /// What happened to one item, for a person: when, in UTC, the stage it was in after it, and the event as JSON.
    pub fn log(&self, id: &ItemId) -> Result<Vec<(String, String, String)>, Error> {
        let mut entries = self.0.prepare(
            "SELECT datetime(at / 1000, 'unixepoch'), to_stage, event FROM entry WHERE item = ?1 ORDER BY seq",
        )?;
        let rows = entries.query_map([id.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Changes that landed before `until` and still need this look: the item, its commit and when it landed.
    /// One whose issue was labelled again is left out, because the work on it goes on.
    pub fn unaged(&self, until: u64, kind: &str) -> Result<Vec<(ItemId, String, u64)>, Error> {
        self.pending(until, kind, None)
    }

    pub(crate) fn pending(
        &self,
        until: u64,
        kind: &str,
        item: Option<&ItemId>,
    ) -> Result<Vec<(ItemId, String, u64)>, Error> {
        let query = "SELECT item, event ->> 'commit', at FROM entry AS e
             WHERE kind = 'merged' AND at <= ?1 AND to_stage = (
                 SELECT to_stage FROM entry WHERE item = e.item ORDER BY seq DESC LIMIT 1
             ) AND NOT EXISTS (
                 SELECT 1 FROM entry WHERE item = e.item AND seq > e.seq AND kind IN (?2, 'merged', 'relabelled')
             )";
        let until = i64::try_from(until).unwrap_or(i64::MAX);
        // Rechecking one merge can use the item index instead of scanning the whole ledger again.
        let mut landed;
        let mut rows = if let Some(id) = item {
            landed = self.0.prepare_cached(&format!("{query} AND item = ?3"))?;
            landed.query((until, kind, id.to_string()))?
        } else {
            landed = self.0.prepare_cached(query)?;
            landed.query((until, kind))?
        };
        let mut found = vec![];
        while let Some(row) = rows.next()? {
            let item: String = row.get(0)?;
            let id: ItemId = item
                .parse()
                .map_err(|_| Error::Damaged("invalid issue identifier".into()))?;
            if !self.1.contains(&id) {
                let at =
                    u64::try_from(row.get::<_, i64>(2)?).map_err(|_| Error::Damaged("invalid merge time".into()))?;
                found.push((id, row.get(1)?, at));
            }
        }
        Ok(found)
    }

    /// What went wrong last, for `shipru try`. A provider's refusal can repeat the job, so only the ledger keeps it.
    pub fn last_failure(&self, id: &ItemId) -> Result<Option<String>, Error> {
        let failure = self.0.query_row(
            "SELECT event FROM entry WHERE item = ?1 AND kind = 'failed' ORDER BY seq DESC LIMIT 1",
            [id.to_string()],
            |row| row.get::<_, String>(0),
        );
        let Some(failure) = failure.optional()? else {
            return Ok(None);
        };
        match serde_json::from_str::<Event>(&failure) {
            Ok(Event::Failed { fault, detail, .. }) => Ok(Some(match fault {
                Fault::Ours(Ours::ContentRefused) => Ours::ContentRefused.words().into(),
                _ => detail,
            })),
            _ => Err(Error::Damaged("a failed entry could not be read".into())),
        }
    }

    /// Agents with repeated session failures, the count in each one's latest qualifying window, and its last fault.
    pub fn failing_agents(&self, now: Duration) -> Result<Vec<(String, usize, Ours)>, Error> {
        // Three failures in four hours are enough to flag an agent even when another takes over its work.
        const FAILURES: usize = 3;
        const WINDOW_MS: i64 = 4 * 60 * 60 * 1000;

        let now = i64::try_from(now.as_millis()).unwrap_or(i64::MAX);
        let active = now.saturating_sub(WINDOW_MS);
        // A report can still be active when the start of its qualifying window is nearly eight hours old.
        let mut query = self.0.prepare_cached(
            "SELECT at, event FROM entry WHERE kind = 'failed' AND at BETWEEN ?1 AND ?2 ORDER BY at, id",
        )?;
        let mut rows = query.query((active.saturating_sub(WINDOW_MS), now))?;
        let mut agents = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let (at, event): (i64, String) = (row.get(0)?, row.get(1)?);
            let Event::Failed {
                fault: Fault::Ours(what @ (Ours::Unreachable | Ours::Credential | Ours::AgentStopped)),
                agent: Some(agent),
                ..
            } = serde_json::from_str(&event)?
            else {
                continue;
            };
            let (window, report) = agents.entry(agent).or_insert_with(|| (VecDeque::new(), None));
            while window
                .front()
                .is_some_and(|first| *first < at.saturating_sub(WINDOW_MS))
            {
                window.pop_front();
            }
            window.push_back(at);
            if at >= active && window.len() >= FAILURES {
                *report = Some((window.len(), what));
            }
        }
        Ok(agents
            .into_iter()
            .filter_map(|(agent, (_, report))| report.map(|(count, what)| (agent, count, what)))
            .collect())
    }

    /// What an agent used lately. It counts only what the agent reported.
    pub fn used(&self, agent: &str, lately: Duration) -> Result<Used, Error> {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(lately);
        let mut sum = self.0.prepare_cached(
            "SELECT coalesce(sum(event ->> 'cost'), 0),
                    coalesce(max(event ->> 'cost'), 0),
                    coalesce(sum((event ->> '$.tokens.input') + (event ->> '$.tokens.output')), 0)
             FROM entry WHERE kind = 'worked' AND at >= ?1 AND event ->> '$.agent.name' = ?2",
        )?;
        let since = i64::try_from(since.as_millis()).unwrap_or(i64::MAX);
        let number = |row: &rusqlite::Row<'_>, at| Ok::<_, rusqlite::Error>(row.get::<_, i64>(at)?.unsigned_abs());
        Ok(sum.query_row((since, agent), |row| {
            Ok(Used {
                cost: number(row, 0)?,
                dearest: number(row, 1)?,
                tokens: number(row, 2)?,
            })
        })?)
    }

    /// Reads every entry again and proves that nothing was lost, changed or added by anyone else. The stages of the items
    /// that only a newer release can work on are not known, so those are not in the balance.
    pub fn verify(&self) -> Result<Balance, Error> {
        let found: String = self.0.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        if found != "ok" {
            return Err(Error::Damaged(found));
        }
        let mut balance: Balance = Stage::ALL.map(|stage| (stage, 0)).into();
        for item in self.each(|_| ())? {
            *balance.entry(item.stage).or_default() += 1;
        }
        Ok(balance)
    }

    /// Everything that ever happened, in order within each item.
    pub fn entries(&self) -> Result<Vec<Entry>, Error> {
        let mut entries = vec![];
        self.each(|entry| entries.push(entry))?;
        Ok(entries)
    }

    /// Computes every item again, and shows each entry on the way.
    fn each(&self, mut show: impl FnMut(Entry)) -> Result<Vec<Item>, Error> {
        // One view of the file, even while Shipru writes to it.
        let view = self.0.unchecked_transaction()?;
        let ids = items(&view)?;
        let items = ids.iter().map(|id| replay(&view, id, &mut show));
        items
            .filter(|item| !matches!(item, Err(Error::Newer(_))))
            .filter_map(|item| Some(item.transpose()?.map(|(item, _)| item)))
            .collect()
    }
}

impl std::ops::Deref for Ledger {
    type Target = Reader;

    fn deref(&self) -> &Reader {
        &self.reader
    }
}

impl Ledger {
    /// Opens the ledger, creating it if there is none, and refuses one that does not balance.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path(path))?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Error::InUse(path.to_owned()),
            TryLockError::Error(error) => Error::Lock(error),
        })?;
        let lock = Lock(lock);
        // It has not looked around yet, whatever the one before it did.
        lock.0.set_modified(UNIX_EPOCH).map_err(Error::Lock)?;

        let mut db = Connection::open(path)?;
        // Readers and backups can work while Shipru writes, and a written entry survives a power cut.
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let setup = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let empty = setup.query_row("SELECT count(*) = 0 FROM sqlite_schema", [], |row| row.get(0))?;
        match format(&setup)? {
            0 if empty => {
                setup.execute_batch(include_str!("ledger.sql"))?;
                setup.pragma_update(None, "user_version", FORMAT)?;
            }
            FORMAT => {}
            found => return Err(Error::OtherFormat { found }),
        }
        setup.commit()?;

        let ledger = Self {
            reader: Reader::over(db)?,
            lock,
        };
        ledger.verify()?;
        Ok(ledger)
    }

    /// Leaves a sign that the loop still turns and sees its issues, for `Reader::seen`.
    pub fn alive(&self) -> Result<(), Error> {
        self.lock.0.set_modified(SystemTime::now()).map_err(Error::Lock)
    }

    /// Adds one event and returns what the item became. A refused event changes nothing.
    pub fn record(&mut self, id: &ItemId, event: &Event) -> Result<Item, Error> {
        let write = self
            .reader
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let item = add(&write, id, event)?;
        write.commit()?;
        Ok(item)
    }

    /// Adds two events or none. No crash and no reader ever sees the first alone.
    pub fn record_both(&mut self, id: &ItemId, [first, second]: [&Event; 2]) -> Result<[Item; 2], Error> {
        let write = self
            .reader
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let items = [add(&write, id, first)?, add(&write, id, second)?];
        write.commit()?;
        Ok(items)
    }
}

fn lock_path(ledger: &Path) -> PathBuf {
    let mut path = ledger.as_os_str().to_owned();
    path.push(".lock");
    path.into()
}

/// Every item ever seen, the first one first.
fn items(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT item FROM entry GROUP BY item ORDER BY min(id)")?
        .query_map([], |row| row.get(0))?
        .collect()
}

fn format(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA user_version", [], |row| row.get(0))
}

fn add(write: &Transaction<'_>, id: &ItemId, event: &Event) -> Result<Item, Error> {
    let name = id.to_string();
    let (before, seq) = replay(write, &name, |_| ())?.map_or((None, 0), |(item, seq)| (Some(item), seq));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let at = i64::try_from(now).unwrap_or(i64::MAX);
    let after = Item::after(before.as_ref(), event, at.unsigned_abs()).map_err(|source| Error::Illegal {
        item: id.clone(),
        source,
    })?;
    // Two polls can have seen the same change before either recorded it.
    if matches!(event, Event::MergeWait { .. }) && before.as_ref() == Some(&after) {
        return Ok(after);
    }
    let mut event = serde_json::to_value(event)?;
    event["release"] = RELEASE.into();
    write.execute(
        "INSERT INTO entry (item, seq, at, from_stage, to_stage, event) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        (
            name,
            seq + 1,
            at,
            before.map(|item| item.stage.name()),
            after.stage.name(),
            event.to_string(),
        ),
    )?;
    Ok(after)
}

/// Computes an item from its entries, and its last entry's number.
fn replay(db: &Connection, name: &str, mut show: impl FnMut(Entry)) -> Result<Option<(Item, i64)>, Error> {
    let mut entries =
        db.prepare_cached("SELECT seq, from_stage, to_stage, event, at FROM entry WHERE item = ?1 ORDER BY seq")?;
    let mut rows = entries.query([name])?;
    let mut now: Option<Item> = None;
    let (mut last, mut stage) = (0, None);
    let mut newer = None;
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        let wrong = |problem: String| Error::Unbalanced {
            item: name.to_owned(),
            seq,
            problem,
        };
        let id: ItemId = name.parse().map_err(|_| wrong("its name is not an issue".into()))?;
        let (from, to, event): (Option<String>, String, String) = (row.get(1)?, row.get(2)?, row.get(3)?);
        if seq != last + 1 {
            return Err(wrong(format!("the entry before it is {last}")));
        }
        if from != stage {
            return Err(wrong("it does not start where the last one ended".into()));
        }
        let at = row.get::<_, i64>(4)?.unsigned_abs();
        let read = match newer {
            None => read(now.as_ref(), &event, &to, at),
            Some(_) => Err("the one before it is from a newer release".into()),
        };
        match read {
            Ok((event, item)) => {
                show(Entry {
                    id,
                    at,
                    event,
                    after: item.clone(),
                });
                now = Some(item);
            }
            Err(_) if is_newer(&event) => newer = Some(id),
            Err(problem) => return Err(wrong(problem)),
        }
        (last, stage) = (seq, Some(to));
    }
    match newer {
        Some(id) => Err(Error::Newer(id)),
        None => Ok(now.map(|item| (item, last))),
    }
}

/// The event of one entry, and the item after it.
fn read(before: Option<&Item>, event: &str, to: &str, at: u64) -> Result<(Event, Item), String> {
    let event: Event = serde_json::from_str(event).map_err(|error| error.to_string())?;
    let item = Item::after(before, &event, at).map_err(|error| error.to_string())?;
    match item.stage.name() {
        name if name == to => Ok((event, item)),
        name => Err(format!("it says {to}, but its events make it {name}")),
    }
}

/// The release that writes an entry puts its own version beside the event.
const RELEASE: &str = env!("CARGO_PKG_VERSION");

/// Whether a newer release than this one wrote it.
fn is_newer(event: &str) -> bool {
    let numbers = |version: &str| -> Vec<u64> {
        let parts = version.split(|c: char| !c.is_ascii_digit());
        parts.filter_map(|part| part.parse().ok()).collect()
    };
    let event: Value = serde_json::from_str(event).unwrap_or_default();
    event["release"]
        .as_str()
        .is_some_and(|by| numbers(by) > numbers(RELEASE))
}

#[cfg(test)]
#[test]
fn a_child_starting_git_keeps_a_closed_ledger_locked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shipru.db");
    let ledger = Ledger::open(&path).unwrap();
    // Between fork and exec the child shares the same open file description.
    let _inherited = ledger.lock.0.try_clone().unwrap();
    drop(ledger);
    Ledger::open(&path).unwrap();
}

#[cfg(test)]
#[test]
fn a_refusal_with_blank_findings_or_rule_breaks_the_metrics_export() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shipru.db");
    let mut ledger = Ledger::open(&path).unwrap();
    let id = "o/r#1".parse().unwrap();
    for event in [
        serde_json::json!({"kind":"offered", "label":"1", "labels":[], "head":"a", "families":[]}),
        serde_json::json!({
            "kind":"worked", "role":"reviewer", "instructions":"hash", "took":1,
            "agent":{"name":"a", "program":"p", "model":"strict", "family":"f"},
            "notes":[
                {"file":"a.rs", "line":1, "problem":"unclear", "rule":" \t"},
                {"file":"a.rs", "line":2, "problem":"unused", "rule":"3b"}
            ]
        }),
        serde_json::json!({
            "kind":"failed", "fault":{"whose":"draft", "what":"review_findings"}, "detail":" ", "agent":"a"
        }),
    ] {
        ledger.record(&id, &serde_json::from_value(event).unwrap()).unwrap();
    }
    let entries = Reader::open(&path).unwrap().entries().unwrap();
    let metrics = serde_json::to_value(crate::metrics::Metrics::of(&entries, 0, u64::MAX)).unwrap();
    let round = &metrics["rounds"][0];
    let review = &round["reviews"][0];
    assert_eq!(review["writer"], "");
    assert_eq!(review["refused"], true);
    assert_eq!(review.get("findings"), Some(&Value::Null));
    let notes = &round["sessions"][0]["notes"];
    assert_eq!(notes[0].get("rule"), Some(&Value::Null));
    assert_eq!(notes[1]["rule"], "3b");
}
