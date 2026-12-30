//! Reading, which changes nothing, so it works beside the process that writes.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use telegraph::records::{self, Header};

use super::filter;
use super::line::{self, Line, MOST_STORED};
use super::part::{Block, Part, Problem};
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
        self.about.contains(about) && self.matches(line)
    }

    /// Whether the line is one that is asked for, whatever it is about.
    pub fn matches(&self, line: &Line) -> bool {
        let is = |wanted: &Option<String>, has: &Option<String>| wanted.is_none() || wanted == has;
        (self.since..=self.until).contains(&line.time)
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
    let wanted = filter::wanted(query);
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
        let room = query.limit - found.len();
        let (mut of_day, damaged) = search_day(&folder.join(day), query, &wanted, room)?;
        incomplete |= damaged;
        of_day.append(&mut found);
        found = of_day;
    }
    Ok(Found {
        lines: found,
        incomplete,
    })
}

/// The newest `room` lines of a day that match, and whether something damaged was skipped.
fn search_day(
    day: &Path,
    query: &Query,
    wanted: &[u64],
    room: usize,
) -> io::Result<(Vec<(About, Line)>, bool)> {
    let files = DayFiles::open(day)?;
    let mut incomplete = files.unreadable;
    let mut found = Vec::new();
    for path in &files.open {
        incomplete |= !lines(path, &mut |about, line| {
            if query.takes(&about, &line) {
                found.push((about, line));
            }
        })?;
    }
    keep_newest(&mut found, room);

    let mut blocks = Vec::new();
    for part in &files.parts {
        let fits = |block: &&Block| {
            block.first <= query.until
                && block.last >= query.since
                && query.about.contains(&block.about)
                && query.level.is_none_or(|level| block.has_level(level))
        };
        blocks.extend(part.blocks.iter().filter(fits).map(|block| (part, block)));
    }
    // The newest first, so that the rest need not be read once there are enough.
    blocks.sort_by_key(|(_, block)| std::cmp::Reverse(block.last));
    for (part, block) in blocks {
        let enough = found.len() >= room;
        if enough
            && found
                .first()
                .is_some_and(|(_, line)| block.last < line.time)
        {
            break;
        }
        if !part.may_have(block, wanted)? {
            continue;
        }
        let text = |text: &str| query.text.as_deref().is_none_or(|part| text.contains(part));
        let Some(lines) = part.lines(block, text)? else {
            incomplete = true;
            continue;
        };
        for line in lines {
            if query.takes(&block.about, &line) {
                found.push((block.about.clone(), line));
            }
        }
        keep_newest(&mut found, room);
    }
    Ok((found, incomplete))
}

fn keep_newest(found: &mut Vec<(About, Line)>, most: usize) {
    found.sort_by_key(|(_, line)| (line.time, line.run, line.number));
    found.drain(..found.len().saturating_sub(most));
}

/// The files of a day as they were at one moment.
struct DayFiles {
    parts: Vec<Part>,
    /// The open files that have no part yet.
    open: Vec<PathBuf>,
    /// A part is damaged or of a newer version.
    unreadable: bool,
}

impl DayFiles {
    fn open(day: &Path) -> io::Result<Self> {
        // Listed again if a file is gone before it is opened, as sealing replaces one by another.
        'again: loop {
            let (parts, open) = day_files(day)?;
            let mut files = Self {
                parts: Vec::new(),
                open: Vec::new(),
                unreadable: false,
            };
            for path in &parts {
                match Part::open(path) {
                    Ok(part) => files.parts.push(part),
                    Err(Problem::Damaged | Problem::Newer) => files.unreadable = true,
                    Err(Problem::Io(problem)) if problem.kind() == io::ErrorKind::NotFound => {
                        continue 'again;
                    }
                    Err(Problem::Io(problem)) => return Err(problem),
                }
            }
            for path in open {
                if parts.contains(&path.with_extension("part")) {
                    continue;
                }
                if !path.exists() {
                    continue 'again;
                }
                files.open.push(path);
            }
            return Ok(files);
        }
    }
}

/// The things that have lines, and since when.
pub fn about(store: &Path, of: &Owner) -> io::Result<Vec<(About, Time)>> {
    things(&of.folder(store))
}

/// Like [`about`], for an owner's folder.
pub(super) fn things(folder: &Path) -> io::Result<Vec<(About, Time)>> {
    let mut since = BTreeMap::new();
    let mut note = |about: &About, time: Time| {
        let first = since.entry(about.clone()).or_insert(time);
        *first = time.min(*first);
    };
    for day in folders(folder)? {
        let files = DayFiles::open(&folder.join(day))?;
        for block in files.parts.iter().flat_map(|part| &part.blocks) {
            note(&block.about, block.first);
        }
        for path in files.open {
            lines(&path, &mut |about, line| note(&about, line.time))?;
        }
    }
    Ok(since.into_iter().collect())
}

/// Hands each line of an open file to `visit`, up to one that is not all there yet. `false` if
/// there is damage.
pub(super) fn lines(path: &Path, visit: &mut dyn FnMut(About, Line)) -> io::Result<bool> {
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

/// The parts and the open files of a day's folder, each in order.
pub(super) fn day_files(day: &Path) -> io::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let (mut parts, mut open) = (Vec::new(), Vec::new());
    for path in files(day)? {
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("part") => parts.push(path),
            Some("open") => open.push(path),
            _ => {}
        }
    }
    Ok((parts, open))
}

/// Everything in a day's folder, in order. Nothing if it is not there.
pub(super) fn files(day: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(day) {
        Ok(entries) => entries,
        Err(problem) if problem.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(problem) => return Err(problem),
    };
    let mut files = Vec::new();
    for entry in entries {
        files.push(entry?.path());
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
