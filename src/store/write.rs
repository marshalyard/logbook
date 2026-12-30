//! What writes in one owner's folder, and nothing else does.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use telegraph::records::{self, sync_dir};

use super::line::{self, Line};
use super::read::{day_name, folders, open_files, DAY};
use super::{About, Time, MAGIC};

pub(super) struct Writer {
    folder: PathBuf,
    /// The highest number stored of each run, so that a line sent twice is kept once.
    seen: HashMap<[u8; 16], u64>,
    /// The file that is written in each day.
    open: HashMap<String, Open>,
}

struct Open {
    file: File,
    salt: u32,
    bytes: u64,
    /// Whether something was written that the disk was not asked to keep.
    unsynced: bool,
}

impl Writer {
    pub(super) fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            seen: HashMap::new(),
            open: HashMap::new(),
        }
    }

    /// Reads the folder as a process that stopped left it. Also returns how many files were
    /// damaged and set aside.
    pub(super) fn recover(folder: PathBuf) -> io::Result<(Self, u64)> {
        let mut writer = Self::new(folder);
        let mut damaged = 0;
        for day in folders(&writer.folder)? {
            let dir = writer.folder.join(&day);
            for path in open_files(&dir)? {
                let mut payloads = Vec::new();
                let found = records::recover(&path, &MAGIC, true, &mut |_, payload| {
                    payloads.push(payload.to_vec());
                });
                for (_, line) in payloads.iter().filter_map(|payload| line::decode(payload)) {
                    writer.saw(&line);
                }
                let open = match found {
                    Ok(found) => {
                        let file = OpenOptions::new().append(true).open(&path)?;
                        // What a process that crashed wrote may not have reached the disk.
                        file.sync_data()?;
                        Open {
                            file,
                            salt: found.salt,
                            bytes: found.bytes,
                            unsynced: false,
                        }
                    }
                    Err(problem) if problem.kind() == io::ErrorKind::InvalidData => {
                        eprintln!("warning: {problem}; setting it aside");
                        damaged += 1;
                        set_aside(&path, &payloads)?
                    }
                    Err(problem) => return Err(problem),
                };
                writer.open.insert(day.clone(), open);
            }
        }
        Ok((writer, damaged))
    }

    fn saw(&mut self, line: &Line) {
        let highest = self.seen.entry(line.run).or_insert(line.number);
        *highest = line.number.max(*highest);
    }

    pub(super) fn add(&mut self, lines: Vec<(About, Line)>) -> io::Result<usize> {
        let mut seen = HashMap::new();
        let mut days: HashMap<u64, Vec<Vec<u8>>> = HashMap::new();
        let mut added = 0;
        for (about, line) in lines {
            let highest = seen.get(&line.run).or_else(|| self.seen.get(&line.run));
            if highest.is_some_and(|&highest| line.number <= highest) {
                continue;
            }
            seen.insert(line.run, line.number);
            let encoded = line::encode(&about, &line);
            days.entry(line.time / DAY).or_default().push(encoded);
            added += 1;
        }
        for (day, payloads) in days {
            self.append(day_name(day), &payloads)?;
        }
        // Only now, so that lines that could not be written are taken when they come again.
        self.seen.extend(seen);
        Ok(added)
    }

    fn append(&mut self, day: String, payloads: &[Vec<u8>]) -> io::Result<()> {
        if !self.open.contains_key(&day) {
            let dir = self.folder.join(&day);
            create_dirs(&dir)?;
            let open = create(&dir.join(name(1, "open")))?;
            self.open.insert(day.clone(), open);
        }
        let open = self.open.get_mut(&day).expect("opened above");
        let mut buffer = Vec::new();
        for payload in payloads {
            let after_sync = !open.unsynced && buffer.is_empty();
            records::encode(payload, after_sync, open.salt, &mut buffer);
        }
        if let Err(problem) = open.file.write_all(&buffer) {
            // What was half written would be in the way of everything after it.
            open.file.set_len(open.bytes)?;
            return Err(problem);
        }
        open.bytes += buffer.len() as u64;
        open.unsynced = true;
        Ok(())
    }

    pub(super) fn sync(&mut self) -> io::Result<()> {
        for open in self.open.values_mut().filter(|open| open.unsynced) {
            open.file.sync_data()?;
            open.unsynced = false;
        }
        Ok(())
    }

    pub(super) fn remove_all(&mut self) -> io::Result<()> {
        self.open.clear();
        self.seen.clear();
        remove(&self.folder)
    }

    pub(super) fn expire(&mut self, now: Time, age: Duration, most: u64) -> io::Result<()> {
        let age = Time::try_from(age.as_nanos()).unwrap_or(Time::MAX);
        // A day goes when all of it is older than the age.
        let first_kept = day_name(now.saturating_sub(age) / DAY);
        let mut days = Vec::new();
        for day in folders(&self.folder)? {
            let bytes = size(&self.folder.join(&day))?;
            days.push((day, bytes));
        }
        let mut total: u64 = days.iter().map(|(_, bytes)| bytes).sum();
        for (day, bytes) in days {
            if day >= first_kept && total <= most {
                break;
            }
            self.open.remove(&day);
            remove(&self.folder.join(day))?;
            total -= bytes;
        }
        Ok(())
    }
}

/// The bytes that the files in `folder` and below it take.
pub(super) fn size(folder: &Path) -> io::Result<u64> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(problem) if problem.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(problem) => return Err(problem),
    };
    let mut total = 0;
    for entry in entries {
        let entry = entry?;
        total += if entry.file_type()?.is_dir() {
            size(&entry.path())?
        } else {
            entry.metadata()?.len()
        };
    }
    Ok(total)
}

fn name(number: u32, kind: &str) -> String {
    format!("{number:06}.{kind}")
}

fn create(path: &Path) -> io::Result<Open> {
    let (file, salt) = records::create(path, &MAGIC)?;
    Ok(Open {
        file,
        salt,
        bytes: records::FILE_HEADER,
        unsynced: false,
    })
}

/// Copies the lines before the damage into the next file, and keeps the damaged one aside.
fn set_aside(path: &Path, payloads: &[Vec<u8>]) -> io::Result<Open> {
    let number = path
        .file_stem()
        .and_then(|stem| stem.to_str()?.parse::<u32>().ok());
    let next = number.unwrap_or(0) + 1;
    let new = path.with_file_name(name(next, "new"));
    // One may be left from a crash while doing this.
    match fs::remove_file(&new) {
        Err(problem) if problem.kind() != io::ErrorKind::NotFound => return Err(problem),
        _ => {}
    }
    let mut open = create(&new)?;
    let mut buffer = Vec::new();
    for payload in payloads {
        records::encode(payload, buffer.is_empty(), open.salt, &mut buffer);
    }
    open.file.write_all(&buffer)?;
    open.file.sync_data()?;
    open.bytes += buffer.len() as u64;
    fs::rename(path, path.with_extension("damaged"))?;
    fs::rename(&new, path.with_file_name(name(next, "open")))?;
    sync_dir(path.parent().expect("the file is in a folder"))?;
    Ok(open)
}

/// Creates the folder and those above it that are missing, so that a crash does not lose them.
fn create_dirs(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let parent = dir.parent().expect("the folder is in the store");
    create_dirs(parent)?;
    fs::create_dir(dir)?;
    sync_dir(parent)
}

fn remove(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Ok(()) => sync_dir(folder.parent().expect("the folder is in the store")),
        Err(problem) if problem.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(problem) => Err(problem),
    }
}
