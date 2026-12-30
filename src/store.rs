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
        Ok(self.add_new(of, lines).await?.len())
    }

    /// Like [`add`](Self::add), and gives the lines that it did not have.
    pub async fn add_new(
        &self,
        of: &Owner,
        lines: Vec<(About, Line)>,
    ) -> io::Result<Vec<(About, Line)>> {
        let mut writer = self.writer(of).lock_owned().await;
        blocking(move || writer.add(lines)).await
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
