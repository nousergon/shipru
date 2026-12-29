//! The one record of everything that happened. A stage is never stored on its
//! own: it is always computed from the events.

use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use shipru_core::{Event, Illegal, Item, ItemId, Stage};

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
    #[error("{0}: the ledger has an event this release cannot read")]
    Newer(String),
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

/// A ledger opened for reading. Any number may be open while Shipru runs.
pub struct Reader(Connection);

/// The only ledger that can be written. It holds the lock until it is dropped or its process dies.
pub struct Ledger {
    reader: Reader,
    lock: File,
}

impl Reader {
    /// Opens a snapshot, so later writes cannot change which items are readable in this view.
    pub fn open(path: &Path) -> Result<Self, Error> {
        if !path.exists() {
            return Err(Error::Missing(path.to_owned()));
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        match format(&db)? {
            FORMAT => {
                db.execute_batch("BEGIN")?;
                Self::checked(db)
            }
            found => Err(Error::OtherFormat { found }),
        }
    }

    fn checked(db: Connection) -> Result<Self, Error> {
        let found: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        if found != "ok" {
            return Err(Error::Damaged(found));
        }
        // Keep the exclusion in this connection alone; neither the file nor its format changes.
        db.execute_batch(
            "CREATE TEMP TABLE newer (item TEXT PRIMARY KEY);
             CREATE TEMP VIEW readable AS SELECT * FROM main.entry WHERE item NOT IN (SELECT item FROM newer);",
        )?;
        {
            let mut ids = db.prepare("SELECT DISTINCT item FROM entry")?;
            let mut rows = ids.query([])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                match replay(&db, &id, |_| ()) {
                    Err(Error::Newer(_)) => {
                        db.execute("INSERT INTO newer VALUES (?1)", [id])?;
                    }
                    result => drop(result?),
                }
            }
        }
        Ok(Self(db))
    }

    /// Items set aside because this release cannot read their entire history.
    pub fn newer(&self) -> Result<Vec<String>, Error> {
        let mut items = self.0.prepare("SELECT item FROM newer ORDER BY item")?;
        Ok(items.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?)
    }

    fn require_readable(&self, id: &ItemId) -> Result<(), Error> {
        let id = id.to_string();
        let newer: bool = self.0.query_row(
            "SELECT EXISTS (SELECT 1 FROM newer WHERE item = ?1)",
            [&id],
            |row| row.get(0),
        )?;
        if newer {
            return Err(Error::Newer(id));
        }
        Ok(())
    }

    /// How long ago the program that works on this ledger last saw its issues. `None` if none works on it.
    pub fn seen(path: &Path) -> Result<Option<Duration>, Error> {
        let Ok(lock) = File::open(lock_path(path)) else {
            return Ok(None);
        };
        match lock.try_lock_shared() {
            Ok(()) => Ok(None),
            Err(TryLockError::WouldBlock) => Ok(Some(lock.metadata()?.modified()?.elapsed().unwrap_or_default())),
            Err(TryLockError::Error(error)) => Err(Error::Lock(error)),
        }
    }

    /// Where one item is now. An unreadable item is not a new one.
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
             FROM readable AS e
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
            if let (Ok(id), Some(stage)) = (item.parse(), stage.filter(|stage| stage.unfinished())) {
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

    /// The other pull requests offered for review that close one of the issues that this one closes.
    pub fn rivals(&self, id: &ItemId) -> Result<Vec<ItemId>, Error> {
        self.require_readable(id)?;
        let mut others = self.0.prepare_cached(
            "SELECT DISTINCT e.item FROM readable AS e, json_each(e.event, '$.closes') AS issue
             WHERE e.kind = 'offered' AND e.item != ?1 AND issue.value IN (
                 SELECT own.value FROM entry, json_each(entry.event, '$.closes') AS own
                 WHERE entry.item = ?1 AND entry.kind = 'offered'
             )",
        )?;
        let rows = others.query_map([id.to_string()], |row| row.get::<_, String>(0))?;
        Ok(rows
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .filter_map(|id| id.parse().ok())
            .collect())
    }

    /// Whether this commit was once the newest of an item.
    pub fn has_head(&self, id: &ItemId, head: &str) -> Result<bool, Error> {
        self.require_readable(id)?;
        Ok(self.0.query_row(
            "SELECT EXISTS (SELECT 1 FROM entry WHERE item = ?1 AND event ->> 'head' = ?2)",
            [&id.to_string(), head],
            |row| row.get(0),
        )?)
    }

    /// How many issues were finished at `since` or later: landed, or found done already.
    pub fn finished(&self, since: u64) -> Result<u32, Error> {
        Ok(self.0.query_row(
            "SELECT count(DISTINCT item) FROM readable WHERE at >= ?1 AND kind IN ('merged', 'already_done')",
            [i64::try_from(since).unwrap_or(i64::MAX)],
            |row| row.get(0),
        )?)
    }

    /// What happened to one item, for a person: when, in UTC, the stage it was in after it, and the event as JSON.
    pub fn log(&self, id: &ItemId) -> Result<Vec<(String, String, String)>, Error> {
        self.require_readable(id)?;
        let mut entries = self.0.prepare(
            "SELECT datetime(at / 1000, 'unixepoch'), to_stage, event FROM entry WHERE item = ?1 ORDER BY seq",
        )?;
        let rows = entries.query_map([id.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Changes that landed before `until` and were never looked at again: the item, its commit and when it landed.
    /// One whose issue was labelled again is left out, because the work on it goes on.
    pub fn unaged(&self, until: u64) -> Result<Vec<(ItemId, String, u64)>, Error> {
        let mut landed = self.0.prepare_cached(
            "SELECT item, event ->> 'commit', at FROM readable AS e
             WHERE kind = 'merged' AND at <= ?1 AND to_stage = (
                 SELECT to_stage FROM entry WHERE item = e.item ORDER BY seq DESC LIMIT 1
             ) AND NOT EXISTS (
                 SELECT 1 FROM entry WHERE item = e.item AND seq > e.seq AND kind IN ('aged', 'merged')
             )",
        )?;
        let mut rows = landed.query([i64::try_from(until).unwrap_or(i64::MAX)])?;
        let mut found = vec![];
        while let Some(row) = rows.next()? {
            let (item, commit, at): (String, String, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
            if let Ok(id) = item.parse() {
                found.push((id, commit, at.unsigned_abs()));
            }
        }
        Ok(found)
    }

    /// What went wrong last, in words. They can hold what an outside program said, so they never go into the log.
    pub fn last_failure(&self, id: &ItemId) -> Result<Option<String>, Error> {
        self.require_readable(id)?;
        let failure = self.0.query_row(
            "SELECT event ->> 'detail' FROM entry WHERE item = ?1 AND kind = 'failed' ORDER BY seq DESC LIMIT 1",
            [id.to_string()],
            |row| row.get(0),
        );
        Ok(failure.optional()?)
    }

    /// What an agent used lately. Charges already reported still count against its budget,
    /// even when the item cannot be worked on by this release.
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

    /// Counts the items by stage only if this release can verify every history.
    pub fn verify(&self) -> Result<Balance, Error> {
        if let Some(id) = self
            .0
            .query_row("SELECT item FROM newer LIMIT 1", [], |row| row.get(0))
            .optional()?
        {
            return Err(Error::Newer(id));
        }
        let mut balance: Balance = Stage::ALL.map(|stage| (stage, 0)).into();
        for item in self.each(|_| ())? {
            *balance.entry(item.stage).or_default() += 1;
        }
        Ok(balance)
    }

    /// The entire history of each readable item, in order within each item.
    pub fn entries(&self) -> Result<Vec<Entry>, Error> {
        let mut entries = vec![];
        self.each(|entry| entries.push(entry))?;
        Ok(entries)
    }

    /// Computes every item again, and shows each entry on the way.
    fn each(&self, mut show: impl FnMut(Entry)) -> Result<Vec<Item>, Error> {
        let mut ids = self
            .0
            .prepare("SELECT item FROM readable GROUP BY item ORDER BY min(id)")?;
        let mut rows = ids.query([])?;
        let mut items = vec![];
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            if let Some((item, _)) = replay(&self.0, &id, &mut show)? {
                items.push(item);
            }
        }
        Ok(items)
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
        // It has not looked around yet, whatever the one before it did.
        lock.set_modified(UNIX_EPOCH).map_err(Error::Lock)?;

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

        Ok(Self {
            reader: Reader::checked(db)?,
            lock,
        })
    }

    /// Leaves a sign that the loop still turns and sees its issues, for `Reader::seen`.
    pub fn alive(&self) -> Result<(), Error> {
        self.lock.set_modified(SystemTime::now()).map_err(Error::Lock)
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

fn format(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA user_version", [], |row| row.get(0))
}

fn add(write: &Transaction<'_>, id: &ItemId, event: &Event) -> Result<Item, Error> {
    let name = id.to_string();
    let (before, seq) = replay(write, &name, |_| ())?.map_or((None, 0), |(item, seq)| (Some(item), seq));
    let after = Item::after(before.as_ref(), event).map_err(|source| Error::Illegal {
        item: id.clone(),
        source,
    })?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    write.execute(
        "INSERT INTO entry (item, seq, at, from_stage, to_stage, event) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        (
            name,
            seq + 1,
            i64::try_from(now).unwrap_or(i64::MAX),
            before.map(|item| item.stage.name()),
            after.stage.name(),
            serde_json::to_string(event)?,
        ),
    )?;
    Ok(after)
}

/// Computes an item from its entries, and its last entry's number.
fn replay(db: &Connection, id: &str, mut show: impl FnMut(Entry)) -> Result<Option<(Item, i64)>, Error> {
    let mut entries =
        db.prepare_cached("SELECT seq, from_stage, to_stage, event, at FROM entry WHERE item = ?1 ORDER BY seq")?;
    let mut rows = entries.query([id])?;
    let mut now = None;
    let mut last = 0;
    let mut stage = None;
    let mut newer = false;
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        let wrong = |problem: String| Error::Unbalanced {
            item: id.to_owned(),
            seq,
            problem,
        };
        let (from, to, event): (Option<String>, String, String) = (row.get(1)?, row.get(2)?, row.get(3)?);
        if seq != last + 1 {
            return Err(wrong(format!("the entry before it is {last}")));
        }
        if from != stage {
            return Err(wrong("it does not start where the last one ended".into()));
        }
        last = seq;
        let item_id: ItemId = id.parse().map_err(|_| wrong("its name is not an issue".into()))?;
        let at = row.get::<_, i64>(4)?.unsigned_abs();
        let event: Option<Event> = match serde_json::from_str(&event) {
            Ok(event) => Some(event),
            Err(error) if error.classify() == serde_json::error::Category::Data => {
                // A typed decoder can stop at a data error before reaching broken JSON later in the row.
                serde_json::from_str::<serde::de::IgnoredAny>(&event)
                    .map_err(|_| wrong("invalid event JSON".into()))?;
                newer = true;
                None
            }
            Err(_) => return Err(wrong("invalid event JSON".into())),
        };
        // After an unknown event, only the on-disk sequence and stage links can be checked.
        if let Some(event) = event.filter(|_| !newer) {
            let item = Item::after(now.as_ref(), &event).map_err(|_| wrong("illegal event for its stage".into()))?;
            if item.stage.name() != to {
                return Err(wrong("its end stage disagrees with its event".into()));
            }
            show(Entry {
                id: item_id,
                at,
                event,
                after: item.clone(),
            });
            now = Some(item);
        }
        stage = Some(to);
    }
    if newer {
        return Err(Error::Newer(id.to_owned()));
    }
    Ok(now.map(|item| (item, last)))
}
