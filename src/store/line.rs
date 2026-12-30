//! A line, and how it is stored: all numbers little-endian, a string as its length in two bytes and
//! then UTF-8, with a length of 0 for one that is not there.

use telegraph::log::Level;

use super::{About, Time};

/// The most of a line's text that is kept, in bytes.
pub const MOST_TEXT: usize = 16 << 10;
/// The most of every other string.
const MOST_NAME: usize = 512;
/// No stored line is longer, so a longer record is damage.
pub(super) const MOST_STORED: usize = MOST_TEXT + 5 * (MOST_NAME + 2) + 64;

/// Set in the flags when the text was longer than [`MOST_TEXT`].
const CUT: u8 = 1 << 3;
const LEVELS: [Level; 5] = [
    Level::Trace,
    Level::Debug,
    Level::Info,
    Level::Warn,
    Level::Error,
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    /// When it was written, by the component's clock.
    pub time: Time,
    /// Counts up within a `run`.
    pub number: u64,
    /// The start of the component that sent it.
    pub run: [u8; 16],
    pub level: Option<Level>,
    /// Whether the text is only the start of what was written.
    pub cut: bool,
    /// The component that sent it.
    pub from: String,
    pub call: Option<String>,
    pub trace: Option<String>,
    pub event: Option<String>,
    pub text: String,
}

pub(super) fn encode(about: &About, line: &Line) -> Vec<u8> {
    let mut into = Vec::with_capacity(64 + about.len() + line.text.len());
    string(&mut into, about, MOST_NAME);
    into.extend(line.time.to_le_bytes());
    into.extend(line.number.to_le_bytes());
    into.extend(line.run);
    let level = line
        .level
        .and_then(|level| LEVELS.iter().position(|&l| l == level));
    let level = level.map_or(0, |at| u8::try_from(at + 1).expect("there are five"));
    let cut = line.cut || line.text.len() > MOST_TEXT;
    into.push(level | if cut { CUT } else { 0 });
    string(&mut into, &line.from, MOST_NAME);
    for optional in [&line.call, &line.trace, &line.event] {
        string(&mut into, optional.as_deref().unwrap_or(""), MOST_NAME);
    }
    string(&mut into, &line.text, MOST_TEXT);
    into
}

/// `None` if the bytes are not a line.
pub(super) fn decode(mut from: &[u8]) -> Option<(About, Line)> {
    let from = &mut from;
    let about = text(from)?;
    let time = u64::from_le_bytes(take(from)?);
    let number = u64::from_le_bytes(take(from)?);
    let run = take(from)?;
    let [flags] = take(from)?;
    let level = usize::from(flags & 7).checked_sub(1);
    let line = Line {
        time,
        number,
        run,
        level: level.and_then(|at| LEVELS.get(at).copied()),
        cut: flags & CUT != 0,
        from: text(from)?,
        call: Some(text(from)?).filter(|call| !call.is_empty()),
        trace: Some(text(from)?).filter(|trace| !trace.is_empty()),
        event: Some(text(from)?).filter(|event| !event.is_empty()),
        text: text(from)?,
    };
    from.is_empty().then_some((about, line))
}

fn string(into: &mut Vec<u8>, text: &str, most: usize) {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let length = u16::try_from(end).expect("cut above");
    into.extend(length.to_le_bytes());
    into.extend(&text.as_bytes()[..end]);
}

fn take<const N: usize>(from: &mut &[u8]) -> Option<[u8; N]> {
    let (taken, rest) = from.split_first_chunk()?;
    *from = rest;
    Some(*taken)
}

fn text(from: &mut &[u8]) -> Option<String> {
    let length = usize::from(u16::from_le_bytes(take(from)?));
    let (taken, rest) = from.split_at_checked(length)?;
    *from = rest;
    String::from_utf8(taken.to_vec()).ok()
}
