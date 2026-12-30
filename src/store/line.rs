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

/// A line as an open file has it: what it is about, then the line.
pub(super) fn encode(about: &About, line: &Line) -> Vec<u8> {
    let mut into = Vec::with_capacity(64 + about.len() + line.text.len());
    encode_about(&mut into, about);
    encode_line(&mut into, line);
    into
}

pub(super) fn encode_about(into: &mut Vec<u8>, about: &About) {
    string(into, about, MOST_NAME);
}

pub(super) fn encode_line(into: &mut Vec<u8>, line: &Line) {
    into.extend(line.time.to_le_bytes());
    into.extend(line.number.to_le_bytes());
    into.extend(line.run);
    let level = line
        .level
        .and_then(|level| LEVELS.iter().position(|&l| l == level));
    let level = level.map_or(0, |at| u8::try_from(at + 1).expect("there are five"));
    let cut = line.cut || line.text.len() > MOST_TEXT;
    into.push(level | if cut { CUT } else { 0 });
    string(into, &line.from, MOST_NAME);
    for optional in [&line.call, &line.trace, &line.event] {
        string(into, optional.as_deref().unwrap_or(""), MOST_NAME);
    }
    string(into, &line.text, MOST_TEXT);
}

/// `None` if the bytes are not a line of an open file.
pub(super) fn decode(mut from: &[u8]) -> Option<(About, Line)> {
    let about = text(&mut from)?;
    let line = decode_line(&mut from)?;
    from.is_empty().then_some((about, line))
}

/// Takes one line from the start of `from`.
pub(super) fn decode_line(from: &mut &[u8]) -> Option<Line> {
    decode_line_if(from, |_| true)?
}

/// Takes one line from the start of `from`, and gives it only if `wanted` takes its text. Building
/// a line costs far more than looking at its text, and a search drops most of them.
pub(super) fn decode_line_if(
    from: &mut &[u8],
    wanted: impl Fn(&str) -> bool,
) -> Option<Option<Line>> {
    let time = u64::from_le_bytes(take(from)?);
    let number = u64::from_le_bytes(take(from)?);
    let run = take(from)?;
    let [flags] = take(from)?;
    let level = usize::from(flags & 7).checked_sub(1);
    let (component, call, trace, event, body) = (
        borrowed(from)?,
        borrowed(from)?,
        borrowed(from)?,
        borrowed(from)?,
        borrowed(from)?,
    );
    if !wanted(body) {
        return Some(None);
    }
    let there = |value: &str| (!value.is_empty()).then(|| value.to_string());
    Some(Some(Line {
        time,
        number,
        run,
        level: level.and_then(|at| LEVELS.get(at).copied()),
        cut: flags & CUT != 0,
        from: component.into(),
        call: there(call),
        trace: there(trace),
        event: there(event),
        text: body.into(),
    }))
}

/// The bit of a level in a set of them.
pub(super) fn level_bit(level: Level) -> u8 {
    1 << LEVELS.iter().position(|&l| l == level).unwrap_or(0)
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

pub(super) fn take<const N: usize>(from: &mut &[u8]) -> Option<[u8; N]> {
    let (taken, rest) = from.split_first_chunk()?;
    *from = rest;
    Some(*taken)
}

pub(super) fn text(from: &mut &[u8]) -> Option<String> {
    borrowed(from).map(String::from)
}

fn borrowed<'a>(from: &mut &'a [u8]) -> Option<&'a str> {
    let length = usize::from(u16::from_le_bytes(take(from)?));
    let (taken, rest) = from.split_at_checked(length)?;
    *from = rest;
    std::str::from_utf8(taken).ok()
}
