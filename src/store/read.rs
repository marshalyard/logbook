//! Reading, which changes nothing, so it works beside the process that writes.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use telegraph::records::{self, Header};

use super::line::{self, Line, MOST_STORED};
use super::{About, Level, Owner, Time, MAGIC};

pub(super) const DAY: Time = 86_400 * 1_000_000_000;

#[derive(Debug, Clone, Default)]
pub struct Query {
    /// The things to search, already permitted. None finds nothing.
    pub about: Vec<About>,
    pub since: Time,
    /// The last time that is taken.
    pub until: Time,
    /// Lines that contain this, as it is.
    pub text: Option<String>,
    pub level: Option<Level>,
    pub call: Option<String>,
    pub trace: Option<String>,
    pub event: Option<String>,
    pub limit: usize,
}

impl Query {
    fn takes(&self, about: &About, line: &Line) -> bool {
        let is = |wanted: &Option<String>, has: &Option<String>| wanted.is_none() || wanted == has;
        (self.since..=self.until).contains(&line.time)
            && self.about.contains(about)
            && (self.level.is_none() || self.level == line.level)
            && is(&self.call, &line.call)
            && is(&self.trace, &line.trace)
            && is(&self.event, &line.event)
            && self
                .text
                .as_ref()
                .is_none_or(|text| line.text.contains(text))
    }
}

#[derive(Debug)]
pub struct Found {
    pub lines: Vec<(About, Line)>,
    /// Something damaged was skipped.
    pub incomplete: bool,
}

/// The newest lines that match, oldest of them first.
pub fn search(store: &Path, of: &Owner, query: &Query) -> io::Result<Found> {
    let folder = of.folder(store);
    let (first, last) = (day_name(query.since / DAY), day_name(query.until / DAY));
    let mut found = Vec::new();
    let mut incomplete = false;
    // From the newest day back, until there are enough.
    for day in folders(&folder)?.into_iter().rev() {
        if found.len() >= query.limit || query.about.is_empty() || day < first {
            break;
        }
        if day > last {
            continue;
        }
        let mut of_day = Vec::new();
        for file in open_files(&folder.join(day))? {
            incomplete |= !lines(&file, &mut |about, line| {
                if query.takes(&about, &line) {
                    of_day.push((about, line));
                }
            })?;
        }
        of_day.sort_by_key(|(_, line)| (line.time, line.run, line.number));
        let room = query.limit - found.len();
        of_day.drain(..of_day.len().saturating_sub(room));
        of_day.append(&mut found);
        found = of_day;
    }
    Ok(Found {
        lines: found,
        incomplete,
    })
}

/// The things that have lines, and since when.
pub fn about(store: &Path, of: &Owner) -> io::Result<Vec<(About, Time)>> {
    let folder = of.folder(store);
    let mut since = BTreeMap::new();
    for day in folders(&folder)? {
        for file in open_files(&folder.join(day))? {
            lines(&file, &mut |about, line| {
                let first = since.entry(about).or_insert(line.time);
                *first = line.time.min(*first);
            })?;
        }
    }
    Ok(since.into_iter().collect())
}

/// Hands each line of an open file to `visit`, up to one that is not all there yet. `false` if
/// there is damage.
fn lines(path: &Path, visit: &mut dyn FnMut(About, Line)) -> io::Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        // Removed since it was listed.
        Err(problem) if problem.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(problem) => return Err(problem),
    };
    let size = file.metadata()?.len();
    let mut file = BufReader::new(file);
    let Some(salt) = records::read_salt(&mut file, &MAGIC)? else {
        // It may have just been created.
        return Ok(size < records::FILE_HEADER);
    };
    let mut payload = Vec::new();
    loop {
        let header = match Header::read(&mut file) {
            Ok(header) => header,
            Err(problem) if problem.kind() == io::ErrorKind::UnexpectedEof => return Ok(true),
            Err(problem) => return Err(problem),
        };
        let length = header.length() as usize;
        if !header.is_intact(salt) || length > MOST_STORED {
            return Ok(false);
        }
        payload.resize(length, 0);
        match file.read_exact(&mut payload) {
            Ok(()) => {}
            Err(problem) if problem.kind() == io::ErrorKind::UnexpectedEof => return Ok(true),
            Err(problem) => return Err(problem),
        }
        if !header.matches(&payload) {
            return Ok(false);
        }
        let Some((about, line)) = line::decode(&payload) else {
            return Ok(false);
        };
        visit(about, line);
    }
}

/// The names of the folders in `folder`, in order. None if it is not there.
pub(super) fn folders(folder: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(problem) if problem.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(problem) => return Err(problem),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            names.extend(entry.file_name().into_string());
        }
    }
    names.sort();
    Ok(names)
}

/// The open files of a day's folder, in order.
pub(super) fn open_files(day: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(day) {
        Ok(entries) => entries,
        Err(problem) if problem.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(problem) => return Err(problem),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "open")
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The name of the folder for the day that is `day` days after 1970-01-01. Names sort as days do.
pub(super) fn day_name(day: u64) -> String {
    let start = UNIX_EPOCH + Duration::from_secs(day * 86_400);
    // A line for the log starts with the date.
    let mut line = telegraph::log::Line::about("").format(start, "");
    line.truncate("2026-12-30".len());
    line
}
