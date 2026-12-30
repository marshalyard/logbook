//! How much of a day one owner may write, and about how many things.
//!
//! A day is that of a line's time, so what was used of it is in its files, and is known again after
//! a restart. What was dropped is only counted while the process runs.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

use telegraph::log::Level;

use super::line::Line;
use super::part::{Part, Problem};
use super::read::{self, day_files};
use super::About;

/// The run of the lines that logbook makes up, which no component has.
const OWN: [u8; 16] = [0; 16];

/// What an owner may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowance {
    /// The most bytes of text in one day. A tenth is kept for errors, and one thing may use half.
    pub day: u64,
    /// The most things with lines.
    pub things: usize,
}

impl Allowance {
    pub const NONE: Self = Self {
        day: u64::MAX,
        things: usize::MAX,
    };
}

/// What becomes of a line that is to be stored.
pub(super) enum Room {
    Taken,
    /// There is none for it, and that was said before.
    None,
    /// There is none for it, and this says so.
    Said(Box<Line>),
}

/// What was written of one day, and what was dropped.
#[derive(Default)]
pub(super) struct Used {
    pub total: u64,
    by: HashMap<About, u64>,
    pub over_allowance: u64,
    pub over_things: u64,
    /// The things that were told that the allowance is used up.
    told: HashSet<About>,
}

impl Used {
    /// Reads what the files of the day hold.
    pub(super) fn read(day: &Path) -> io::Result<Self> {
        let mut used = Self::default();
        let (parts, open) = day_files(day)?;
        for path in &parts {
            let part = match Part::open(path) {
                Ok(part) => part,
                Err(Problem::Io(problem)) => return Err(problem),
                Err(Problem::Damaged | Problem::Newer) => continue,
            };
            for block in &part.blocks {
                for line in part.lines(block, |_| true)?.unwrap_or_default() {
                    used.count(&block.about, &line);
                }
            }
        }
        for path in open {
            if parts.contains(&path.with_extension("part")) {
                continue;
            }
            read::lines(&path, &mut |about, line| used.count(&about, &line))?;
        }
        Ok(used)
    }

    fn count(&mut self, about: &About, line: &Line) {
        // Not those that only say that others were dropped.
        if line.run == OWN {
            return;
        }
        let bytes = line.text.len() as u64;
        self.total += bytes;
        *self.by.entry(about.clone()).or_default() += bytes;
    }

    /// Counts the line if there is room for it. Else says so, once for each thing.
    pub(super) fn take(&mut self, about: &About, line: &Line, most: u64) -> Room {
        let bytes = line.text.len() as u64;
        let kept_for_errors = if line.level == Some(Level::Error) {
            0
        } else {
            most / 10
        };
        let of_thing = self.by.get(about).copied().unwrap_or(0);
        let day_is_full = self.total.saturating_add(bytes) > most - kept_for_errors;
        let share_is_full = of_thing.saturating_add(bytes) > most / 2;
        if !day_is_full && !share_is_full {
            self.count(about, line);
            return Room::Taken;
        }
        self.over_allowance += 1;
        if !self.told.insert(about.clone()) {
            return Room::None;
        }
        let whose = if share_is_full {
            "its share of today's allowance is"
        } else {
            "today's allowance is"
        };
        Room::Said(Box::new(Line {
            time: line.time,
            run: OWN,
            // The time tells these lines apart.
            number: line.time,
            level: Some(Level::Warn),
            from: "logbook".into(),
            text: format!("{whose} used up; lines are dropped until midnight UTC"),
            ..Line::default()
        }))
    }
}
