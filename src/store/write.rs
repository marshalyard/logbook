//! What writes in one owner's folder, and nothing else does.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use telegraph::records::{self, sync_dir};

use super::limits::{Allowance, Room, Used};
use super::line::{self, Line};
use super::part::{self, Part, Problem};
use super::read::{self, day_files, day_name, files, folders, DAY};
use super::{About, Added, Time, MAGIC};

/// An open file of this size is sealed.
const SEAL_AT: u64 = 8 << 20;

pub(super) struct Writer {
    folder: PathBuf,
    /// The highest number stored of each run, so that a line sent twice is kept once.
    seen: HashMap<[u8; 16], u64>,
    /// The file that is written in each day.
    open: HashMap<String, Open>,
    /// What was written of each day that lines came for.
    used: HashMap<String, Used>,
    /// The things that have lines. Read when first needed, and again after days are removed.
    things: Option<HashSet<About>>,
    /// The owner was deleted, so nothing is written any more.
    deleted: bool,
}

struct Open {
    path: PathBuf,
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
            used: HashMap::new(),
            things: None,
            deleted: false,
        }
    }

    /// Reads the folder as a process that stopped left it. Also returns how many files were
    /// damaged and set aside.
    pub(super) fn recover(folder: PathBuf) -> io::Result<(Self, u64)> {
        let mut writer = Self::new(folder);
        let mut damaged = 0;
        for day in folders(&writer.folder)? {
            damaged += writer.recover_day(&day)?;
        }
        Ok((writer, damaged))
    }

    fn recover_day(&mut self, day: &str) -> io::Result<u64> {
        let dir = self.folder.join(day);
        let mut damaged = 0;
        // Half of a part that was being written.
        for path in files(&dir)? {
            if path.extension().is_some_and(|extension| extension == "new") {
                fs::remove_file(path)?;
            }
        }
        let (parts, open) = day_files(&dir)?;
        for path in &parts {
            match Part::open(path) {
                Ok(part) => {
                    for (run, number) in part.runs {
                        self.saw(run, number);
                    }
                }
                Err(Problem::Damaged) => {
                    eprintln!("warning: {} is damaged; setting it aside", path.display());
                    fs::rename(path, path.with_extension("damaged"))?;
                    damaged += 1;
                }
                Err(Problem::Newer) => {
                    eprintln!("warning: {} is of a newer logbook", path.display());
                }
                Err(Problem::Io(problem)) => return Err(problem),
            }
        }
        for path in open {
            // The part was finished, and only the open file was not removed yet.
            if parts.contains(&path.with_extension("part")) {
                fs::remove_file(path)?;
                continue;
            }
            let mut payloads = Vec::new();
            let found = records::recover(&path, &MAGIC, true, &mut |_, payload| {
                payloads.push(payload.to_vec());
            });
            for (_, line) in payloads.iter().filter_map(|payload| line::decode(payload)) {
                self.saw(line.run, line.number);
            }
            let open = match found {
                Ok(found) => {
                    let file = OpenOptions::new().append(true).open(&path)?;
                    // What a process that crashed wrote may not have reached the disk.
                    file.sync_data()?;
                    Open {
                        path,
                        file,
                        salt: found.salt,
                        bytes: found.bytes,
                        unsynced: false,
                    }
                }
                Err(problem) if problem.kind() == io::ErrorKind::InvalidData => {
                    eprintln!("warning: {problem}; setting it aside");
                    damaged += 1;
                    set_aside(&path, next_number(&dir)?, &payloads)?
                }
                Err(problem) => return Err(problem),
            };
            self.open.insert(day.into(), open);
        }
        Ok(damaged)
    }

    /// Seals the open files of the days before that of `now`.
    pub(super) fn seal_before(&mut self, now: Time) -> io::Result<()> {
        let today = day_name(now / DAY);
        let over: Vec<String> = self
            .open
            .keys()
            .filter(|&day| *day < today)
            .cloned()
            .collect();
        for day in over {
            self.seal(&day)?;
        }
        Ok(())
    }

    /// Makes the day's open file into the part with the same number.
    fn seal(&mut self, day: &str) -> io::Result<()> {
        let Some(open) = self.open.get(day) else {
            return Ok(());
        };
        let path = open.path.clone();
        let mut lines = Vec::new();
        if !read::lines(&path, &mut |about, line| lines.push((about, line)))? {
            // Sealing would lose what is after the damage without a trace.
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is damaged", path.display()),
            ));
        }
        part::write(&path.with_extension("part"), lines, &[])?;
        self.open.remove(day);
        fs::remove_file(&path)?;
        sync_dir(path.parent().expect("the file is in a folder"))
    }

    fn saw(&mut self, run: [u8; 16], number: u64) {
        let highest = self.seen.entry(run).or_insert(number);
        *highest = number.max(*highest);
    }

    pub(super) fn add(&mut self, lines: Vec<(About, Line)>, room: Allowance) -> io::Result<Added> {
        if self.deleted {
            return Ok(Added::default());
        }
        let added = self.add_counted(lines, room);
        if added.is_err() {
            // What was counted was not all written.
            self.used.clear();
            self.things = None;
        }
        added
    }

    fn add_counted(&mut self, lines: Vec<(About, Line)>, room: Allowance) -> io::Result<Added> {
        let mut seen = HashMap::new();
        let mut days: HashMap<u64, Vec<Vec<u8>>> = HashMap::new();
        let mut added = Added::default();
        for (about, line) in lines {
            let highest = seen.get(&line.run).or_else(|| self.seen.get(&line.run));
            if highest.is_some_and(|&highest| line.number <= highest) {
                continue;
            }
            seen.insert(line.run, line.number);
            let day = line.time / DAY;
            let new_thing = room.things < usize::MAX && !self.things()?.contains(&about);
            let is_one_too_many = new_thing && self.things()?.len() >= room.things;
            let used = self.used(day_name(day))?;
            let line = if is_one_too_many {
                used.over_things += 1;
                added.over_things += 1;
                continue;
            } else if room.day == u64::MAX {
                line
            } else {
                match used.take(&about, &line, room.day) {
                    Room::Taken => line,
                    Room::None => {
                        added.over_allowance += 1;
                        continue;
                    }
                    Room::Said(said) => {
                        added.over_allowance += 1;
                        *said
                    }
                }
            };
            if let Some(things) = &mut self.things {
                things.insert(about.clone());
            }
            days.entry(day)
                .or_default()
                .push(line::encode(&about, &line));
            added.lines.push((about, line));
        }
        for (day, payloads) in days {
            self.append(day_name(day), &payloads)?;
        }
        // Only now, so that lines that could not be written are taken when they come again.
        self.seen.extend(seen);
        Ok(added)
    }

    fn things(&mut self) -> io::Result<&HashSet<About>> {
        if self.things.is_none() {
            let things = read::things(&self.folder)?;
            self.things = Some(things.into_iter().map(|(about, _)| about).collect());
        }
        Ok(self.things.as_ref().expect("read above"))
    }

    pub(super) fn used(&mut self, day: String) -> io::Result<&mut Used> {
        if !self.used.contains_key(&day) {
            let used = Used::read(&self.folder.join(&day))?;
            self.used.insert(day.clone(), used);
        }
        Ok(self.used.get_mut(&day).expect("read above"))
    }

    /// The days that there are, oldest first, with the bytes of each.
    pub(super) fn days(&self) -> io::Result<Vec<(String, u64)>> {
        let mut days = Vec::new();
        for day in folders(&self.folder)? {
            let bytes = size(&self.folder.join(&day))?;
            days.push((day, bytes));
        }
        Ok(days)
    }

    pub(super) fn remove_day(&mut self, day: &str) -> io::Result<()> {
        self.open.remove(day);
        self.used.remove(day);
        self.things = None;
        remove(&self.folder.join(day))
    }

    fn append(&mut self, day: String, payloads: &[Vec<u8>]) -> io::Result<()> {
        if !self.open.contains_key(&day) {
            let dir = self.folder.join(&day);
            create_dirs(&dir)?;
            let open = create(&dir.join(name(next_number(&dir)?, "open")))?;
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
        if open.bytes >= SEAL_AT {
            // The lines are written, so this is no reason to refuse them. It is tried again with
            // the next ones.
            if let Err(problem) = self.seal(&day) {
                eprintln!("warning: cannot seal: {problem}");
            }
        }
        Ok(())
    }

    pub(super) fn sync(&mut self) -> io::Result<()> {
        for open in self.open.values_mut().filter(|open| open.unsynced) {
            open.file.sync_data()?;
            open.unsynced = false;
        }
        Ok(())
    }

    /// Removes the lines about one thing from `since` to `until`, and says how many there were.
    /// They are not taken again if they are sent again.
    pub(super) fn delete_lines(
        &mut self,
        about: &str,
        since: Time,
        until: Time,
    ) -> io::Result<u64> {
        let (first, last) = (day_name(since / DAY), day_name(until / DAY));
        let mut removed = 0;
        for day in folders(&self.folder)? {
            if day < first || day > last {
                continue;
            }
            // A part is written as a whole, so it can be written anew without some.
            self.seal(&day)?;
            let (parts, _) = day_files(&self.folder.join(&day))?;
            for path in parts {
                removed += delete_from(&path, about, since, until)?;
            }
        }
        self.things = None;
        Ok(removed)
    }

    /// Removes every line, and takes none from now on.
    pub(super) fn delete(&mut self) -> io::Result<()> {
        self.deleted = true;
        self.remove_all()
    }

    pub(super) fn remove_all(&mut self) -> io::Result<()> {
        self.open.clear();
        self.seen.clear();
        self.used.clear();
        self.things = None;
        remove(&self.folder)
    }

    pub(super) fn expire(&mut self, now: Time, age: Duration, most: u64) -> io::Result<()> {
        let age = Time::try_from(age.as_nanos()).unwrap_or(Time::MAX);
        // A day goes when all of it is older than the age.
        let first_kept = day_name(now.saturating_sub(age) / DAY);
        let days = self.days()?;
        let mut total: u64 = days.iter().map(|(_, bytes)| bytes).sum();
        for (day, bytes) in days {
            if day >= first_kept && total <= most {
                break;
            }
            self.remove_day(&day)?;
            total -= bytes;
        }
        Ok(())
    }
}

/// Writes the part anew without these lines, if it has any of them.
fn delete_from(path: &Path, about: &str, since: Time, until: Time) -> io::Result<u64> {
    // What cannot be read cannot be said to be without them.
    let damaged = || {
        let text = format!("{} is damaged or of a newer logbook", path.display());
        io::Error::new(io::ErrorKind::InvalidData, text)
    };
    let part = Part::open(path).map_err(|problem| match problem {
        Problem::Io(problem) => problem,
        Problem::Damaged | Problem::Newer => damaged(),
    })?;
    let may_have = part
        .blocks
        .iter()
        .any(|block| block.about == about && block.first <= until && block.last >= since);
    if !may_have {
        return Ok(0);
    }
    let mut kept = Vec::new();
    let mut removed = 0;
    for block in &part.blocks {
        for line in part.lines(block, |_| true)?.ok_or_else(damaged)? {
            if block.about == about && (since..=until).contains(&line.time) {
                removed += 1;
            } else {
                kept.push((block.about.clone(), line));
            }
        }
    }
    if removed > 0 {
        part::write(path, kept, &part.runs)?;
    }
    Ok(removed)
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

/// One more than the highest number that a file of the day has, so that none is used twice.
fn next_number(day: &Path) -> io::Result<u32> {
    let numbers = files(day)?;
    let numbers = numbers
        .iter()
        .filter_map(|path| path.file_stem()?.to_str()?.parse::<u32>().ok());
    Ok(numbers.max().unwrap_or(0) + 1)
}

fn create(path: &Path) -> io::Result<Open> {
    let (file, salt) = records::create(path, &MAGIC)?;
    Ok(Open {
        path: path.into(),
        file,
        salt,
        bytes: records::FILE_HEADER,
        unsynced: false,
    })
}

/// Copies the lines before the damage into the next file, and keeps the damaged one aside.
fn set_aside(path: &Path, next: u32, payloads: &[Vec<u8>]) -> io::Result<Open> {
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
    open.path = path.with_file_name(name(next, "open"));
    fs::rename(&new, &open.path)?;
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
