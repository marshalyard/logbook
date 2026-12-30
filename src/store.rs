//! logbook's own store: a folder for each tenant, one for each day in it, and in that the files of
//! lines. Nothing else touches these files.
//!
//! ```text
//! tenants/shop/2026-12-30/000001.part
//! tenants/shop/2026-12-30/000002.open
//! installation/2026-12-30/000001.open
//! ```
//!
//! An open file is one of [`telegraph::records`], with one record for each line. When it is large, or
//! its day is over, it is sealed into the part with the same number.

mod filter;
mod limits;
mod line;
mod part;
mod read;
mod write;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub use limits::Allowance;
pub use line::{Line, MOST_TEXT};
pub use read::{about, search, Found, Query};
pub use telegraph::log::Level;

use write::Writer;

/// What a line is about, such as `roundhouse:shop:function/resize`.
pub type About = String;
/// Nanoseconds since 1970, in UTC.
pub type Time = u64;

/// What an open file starts with.
const MAGIC: [u8; 8] = *b"LGOPEN\0\x01";
const TENANTS: &str = "tenants";
const INSTALLATION: &str = "installation";

/// A tenant, or the installation: what has a folder of its own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Owner {
    Tenant(TenantName),
    Installation,
}

/// The name of a tenant, which is safe as a folder's name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TenantName(String);

impl TenantName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Owner {
    /// `None` unless `name` can be a tenant's.
    pub fn tenant(name: &str) -> Option<Self> {
        telegraph::tenant::check_name(name).ok()?;
        Some(Self::Tenant(TenantName(name.into())))
    }

    fn folder(&self, store: &Path) -> PathBuf {
        match self {
            Self::Tenant(name) => store.join(TENANTS).join(&name.0),
            Self::Installation => store.join(INSTALLATION),
        }
    }
}

/// What became of lines that were to be stored.
#[derive(Debug, Default)]
pub struct Added {
    /// Those that were stored, with those that say that some were not.
    pub lines: Vec<(About, Line)>,
    /// Lines that the day's allowance had no room for.
    pub over_allowance: u64,
    /// Lines about one thing too many.
    pub over_things: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct Usage {
    /// The bytes of text of the day.
    pub used: u64,
    pub over_allowance: u64,
    pub over_things: u64,
    pub disk: u64,
}

/// The store, for the one process that writes it. Cheap to clone.
#[derive(Clone)]
pub struct Store(Arc<Inner>);

struct Inner {
    dir: PathBuf,
    /// One for each owner, so that no two ever write in one folder.
    writers: Mutex<HashMap<Owner, Arc<tokio::sync::Mutex<Writer>>>>,
    /// Files that were set aside.
    damaged: AtomicU64,
}

impl Store {
    /// Opens the store in `dir`, recovering what was being written when it was last used.
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut owners = vec![Owner::Installation];
        for name in read::folders(&dir.join(TENANTS))? {
            owners.extend(Owner::tenant(&name));
        }
        let mut writers = HashMap::new();
        let mut damaged = 0;
        for owner in owners {
            let (writer, set_aside) = Writer::recover(owner.folder(dir))?;
            damaged += set_aside;
            writers.insert(owner, Arc::new(tokio::sync::Mutex::new(writer)));
        }
        Ok(Self(Arc::new(Inner {
            dir: dir.into(),
            writers: Mutex::new(writers),
            damaged: AtomicU64::new(damaged),
        })))
    }

    /// How many files were found damaged and set aside.
    pub fn damaged(&self) -> u64 {
        self.0.damaged.load(Ordering::Relaxed)
    }

    /// Who has lines, or had since the store was opened.
    pub fn owners(&self) -> Vec<Owner> {
        self.writers().keys().cloned().collect()
    }

    /// Writes the lines, and returns how many there were that it did not have yet.
    pub async fn add(&self, of: &Owner, lines: Vec<(About, Line)>) -> io::Result<usize> {
        Ok(self
            .add_within(of, lines, Allowance::NONE)
            .await?
            .lines
            .len())
    }

    /// Like [`add`](Self::add), as far as there is room, and says what was stored and what not.
    pub async fn add_within(
        &self,
        of: &Owner,
        lines: Vec<(About, Line)>,
        room: Allowance,
    ) -> io::Result<Added> {
        let mut writer = self.writer(of).lock_owned().await;
        blocking(move || writer.add(lines, room)).await
    }

    /// What the owner used on the day of `now`, and takes on disk.
    pub async fn usage(&self, of: &Owner, now: Time) -> io::Result<Usage> {
        let mut writer = self.writer(of).lock_owned().await;
        let folder = of.folder(&self.0.dir);
        blocking(move || {
            let used = writer.used(read::day_name(now / read::DAY))?;
            Ok(Usage {
                used: used.total,
                over_allowance: used.over_allowance,
                over_things: used.over_things,
                disk: write::size(&folder)?,
            })
        })
        .await
    }

    /// Removes the oldest day of all, until everything together takes no more than `size` bytes.
    pub async fn keep_within(&self, size: u64) -> io::Result<()> {
        let mut days = Vec::new();
        for owner in self.owners() {
            let writer = self.writer(&owner).lock_owned().await;
            for (day, bytes) in blocking(move || writer.days()).await? {
                days.push((day, owner.clone(), bytes));
            }
        }
        days.sort_by(|a, b| a.0.cmp(&b.0));
        let mut total: u64 = days.iter().map(|(_, _, bytes)| bytes).sum();
        for (day, owner, bytes) in days {
            if total <= size {
                break;
            }
            let mut writer = self.writer(&owner).lock_owned().await;
            blocking(move || writer.remove_day(&day)).await?;
            total -= bytes;
        }
        Ok(())
    }

    /// Asks the disk to keep what was written. To be called every second.
    pub async fn sync(&self) -> io::Result<()> {
        let all: Vec<_> = self.writers().values().cloned().collect();
        for writer in all {
            let mut writer = writer.lock_owned().await;
            blocking(move || writer.sync()).await?;
        }
        Ok(())
    }

    /// Seals the open files of the days before that of `now`. To be called now and then.
    pub async fn seal(&self, of: &Owner, now: Time) -> io::Result<()> {
        let mut writer = self.writer(of).lock_owned().await;
        blocking(move || writer.seal_before(now)).await
    }

    /// The newest lines that match, oldest of them first.
    pub async fn search(&self, of: &Owner, query: &Query) -> io::Result<Found> {
        let (dir, of, query) = (self.0.dir.clone(), of.clone(), query.clone());
        blocking(move || search(&dir, &of, &query)).await
    }

    /// The things that have lines, and since when.
    pub async fn about(&self, of: &Owner) -> io::Result<Vec<(About, Time)>> {
        let (dir, of) = (self.0.dir.clone(), of.clone());
        blocking(move || about(&dir, &of)).await
    }

    /// Removes the lines about one thing from `since` to `until`, and says how many there were.
    pub async fn delete_lines(
        &self,
        of: &Owner,
        about: &str,
        since: Time,
        until: Time,
    ) -> io::Result<u64> {
        let mut writer = self.writer(of).lock_owned().await;
        let about = about.to_string();
        blocking(move || writer.delete_lines(&about, since, until)).await
    }

    /// Removes every line of an owner that was deleted, and takes none of it from now on, until
    /// the store is opened again.
    pub async fn delete(&self, of: &Owner) -> io::Result<()> {
        let mut writer = self.writer(of).lock_owned().await;
        blocking(move || writer.delete()).await
    }

    /// Removes every line of the owner.
    pub async fn remove_all(&self, of: &Owner) -> io::Result<()> {
        let mut writer = self.writer(of).lock_owned().await;
        blocking(move || writer.remove_all()).await
    }

    /// Removes the days that are older than `age` at `now`, then the oldest until the rest takes no
    /// more than `size` bytes.
    pub async fn expire(&self, of: &Owner, now: Time, age: Duration, size: u64) -> io::Result<()> {
        let mut writer = self.writer(of).lock_owned().await;
        blocking(move || writer.expire(now, age, size)).await
    }

    /// The bytes that the owner's files take.
    pub async fn size(&self, of: &Owner) -> io::Result<u64> {
        let folder = of.folder(&self.0.dir);
        blocking(move || write::size(&folder)).await
    }

    fn writers(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<Owner, Arc<tokio::sync::Mutex<Writer>>>> {
        self.0
            .writers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn writer(&self, of: &Owner) -> Arc<tokio::sync::Mutex<Writer>> {
        let mut writers = self.writers();
        let writer = writers.entry(of.clone()).or_insert_with(|| {
            Arc::new(tokio::sync::Mutex::new(Writer::new(of.folder(&self.0.dir))))
        });
        writer.clone()
    }
}

/// Runs work on files where it may block.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|problem| Err(io::Error::other(problem)))
}
