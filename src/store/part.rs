//! A part: a sealed file of lines, in blocks of one `about` each, with a filter for every block and
//! an index at the end. All numbers are little-endian.
//!
//! ```text
//! header   magic with the version (8), compression (1), 0 (3), checksum (4)
//! blocks   each one's lines, one after another
//! filters  one for each block
//! index    the highest number of each run, then an entry for each block
//! footer   where the index starts (8), its length (4) and checksum (4), magic (8), checksum (4)
//! ```

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

use telegraph::records::sync_dir;

use super::filter;
use super::line::{self, Line, MOST_STORED};
use super::{About, Level, Time};

const MAGIC: [u8; 8] = *b"LGPART\0\x01";
/// Each block is compressed on its own, with zstd.
const ZSTD: u8 = 1;
/// Higher levels are slower, and do not make log lines much smaller.
const LEVEL: i32 = 1;
const HEADER: u64 = 16;
const FOOTER: u64 = 28;
/// A block is closed once it has this many bytes of lines.
const BLOCK: usize = 256 << 10;
/// No block is larger unpacked, so one that says so is damaged.
const MOST_UNPACKED: usize = BLOCK + MOST_STORED;

/// What the index says about one block.
#[derive(Debug, Clone)]
pub(super) struct Block {
    pub about: About,
    start: u64,
    stored: u32,
    unpacked: u32,
    checksum: u32,
    pub first: Time,
    pub last: Time,
    levels: u8,
    lines: u32,
    filter_start: u64,
    filter_length: u32,
    filter_checksum: u32,
}

impl Block {
    pub(super) fn has_level(&self, level: Level) -> bool {
        self.levels & line::level_bit(level) != 0
    }
}

/// Why a part cannot be read.
pub(super) enum Problem {
    Damaged,
    /// Written by a newer logbook.
    Newer,
    Io(io::Error),
}

impl From<io::Error> for Problem {
    fn from(problem: io::Error) -> Self {
        match problem.kind() {
            io::ErrorKind::UnexpectedEof => Self::Damaged,
            _ => Self::Io(problem),
        }
    }
}

/// Writes the lines to `path` as a part. It is there as a whole or not at all.
///
/// `seen` are runs of lines that are not here any more, so that those are still not taken again.
pub(super) fn write(
    path: &Path,
    mut lines: Vec<(About, Line)>,
    seen: &[([u8; 16], u64)],
) -> io::Result<()> {
    lines.sort_by(|(a, x), (b, y)| (a, x.time, x.run, x.number).cmp(&(b, y.time, y.run, y.number)));
    let mut runs: BTreeMap<[u8; 16], u64> = seen.iter().copied().collect();
    for (_, line) in &lines {
        let highest = runs.entry(line.run).or_insert(line.number);
        *highest = line.number.max(*highest);
    }

    let new = path.with_extension("new");
    match fs::remove_file(&new) {
        Err(problem) if problem.kind() != io::ErrorKind::NotFound => return Err(problem),
        _ => {}
    }
    let file = OpenOptions::new().write(true).create_new(true).open(&new)?;
    let mut file = BufWriter::new(file);
    let mut header = MAGIC.to_vec();
    header.extend([ZSTD, 0, 0, 0]);
    header.extend(crc32c::crc32c(&header).to_le_bytes());
    file.write_all(&header)?;

    let mut at = HEADER;
    let mut blocks = Vec::new();
    let mut filters = Vec::new();
    let mut rest = &lines[..];
    while let Some((about, _)) = rest.first() {
        let mut bytes = Vec::new();
        let mut count = 0;
        let mut levels = 0;
        let (mut first, mut last) = (Time::MAX, 0);
        while let Some((next, line)) = rest.get(count) {
            if next != about || bytes.len() >= BLOCK {
                break;
            }
            line::encode_line(&mut bytes, line);
            levels |= line.level.map_or(0, line::level_bit);
            (first, last) = (first.min(line.time), last.max(line.time));
            count += 1;
        }
        let filter = filter::build(rest[..count].iter().map(|(_, line)| line));
        let packed = zstd::bulk::compress(&bytes, LEVEL)?;
        file.write_all(&packed)?;
        let length = u32::try_from(packed.len()).expect("a block is small");
        blocks.push(Block {
            about: about.clone(),
            start: at,
            stored: length,
            unpacked: u32::try_from(bytes.len()).expect("a block is small"),
            checksum: crc32c::crc32c(&packed),
            first,
            last,
            levels,
            lines: u32::try_from(count).expect("a block is small"),
            // Known once all blocks are written.
            filter_start: 0,
            filter_length: u32::try_from(filter.len()).expect("a filter is small"),
            filter_checksum: crc32c::crc32c(&filter),
        });
        filters.push(filter);
        at += u64::from(length);
        rest = &rest[count..];
    }
    for (block, filter) in blocks.iter_mut().zip(&filters) {
        block.filter_start = at;
        file.write_all(filter)?;
        at += filter.len() as u64;
    }

    let index = encode_index(&runs, &blocks);
    file.write_all(&index)?;
    let mut footer = at.to_le_bytes().to_vec();
    footer.extend(
        u32::try_from(index.len())
            .map_err(io::Error::other)?
            .to_le_bytes(),
    );
    footer.extend(crc32c::crc32c(&index).to_le_bytes());
    footer.extend(MAGIC);
    footer.extend(crc32c::crc32c(&footer).to_le_bytes());
    file.write_all(&footer)?;
    file.into_inner()?.sync_all()?;
    fs::rename(&new, path)?;
    sync_dir(path.parent().expect("the part is in a folder"))
}

/// A part that is open for reading. The index, filters and blocks come from one file, so it can be
/// replaced or removed meanwhile.
pub(super) struct Part {
    file: File,
    /// The highest number of each run.
    pub runs: Vec<([u8; 16], u64)>,
    pub blocks: Vec<Block>,
}

impl Part {
    pub(super) fn open(path: &Path) -> Result<Self, Problem> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut header = [0; HEADER as usize];
        file.read_exact_at(&mut header, 0)?;
        if header[..7] == MAGIC[..7] && header[7] > MAGIC[7] {
            return Err(Problem::Newer);
        }
        let intact = header[..8] == MAGIC
            && crc32c::crc32c(&header[..12]).to_le_bytes() == header[12..]
            && header[8] == ZSTD;
        if !intact || size < HEADER + FOOTER {
            return Err(Problem::Damaged);
        }
        let mut footer = [0; FOOTER as usize];
        file.read_exact_at(&mut footer, size - FOOTER)?;
        let from = &mut &footer[..];
        let (start, length, checksum) = (number(from), short(from), short(from));
        let intact =
            crc32c::crc32c(&footer[..24]).to_le_bytes() == footer[24..] && footer[16..24] == MAGIC;
        let (Some(start), Some(length), Some(checksum), true) = (start, length, checksum, intact)
        else {
            return Err(Problem::Damaged);
        };
        if start.checked_add(u64::from(length)) != Some(size - FOOTER) {
            return Err(Problem::Damaged);
        }
        let mut index = vec![0; length as usize];
        file.read_exact_at(&mut index, start)?;
        if crc32c::crc32c(&index) != checksum {
            return Err(Problem::Damaged);
        }
        let (runs, blocks) = decode_index(&index, start).ok_or(Problem::Damaged)?;
        Ok(Self { file, runs, blocks })
    }

    /// Whether the block may have all that is `wanted`. A damaged filter says that it may.
    pub(super) fn may_have(&self, block: &Block, wanted: &[u64]) -> io::Result<bool> {
        if wanted.is_empty() {
            return Ok(true);
        }
        let mut bytes = vec![0; block.filter_length as usize];
        self.file.read_exact_at(&mut bytes, block.filter_start)?;
        let damaged = crc32c::crc32c(&bytes) != block.filter_checksum;
        Ok(damaged || filter::may_have(&bytes, wanted))
    }

    /// The lines of a block whose text `wanted` takes, or `None` if the block is damaged.
    pub(super) fn lines(
        &self,
        block: &Block,
        wanted: impl Fn(&str) -> bool,
    ) -> io::Result<Option<Vec<Line>>> {
        let mut packed = vec![0; block.stored as usize];
        self.file.read_exact_at(&mut packed, block.start)?;
        let unpacked = block.unpacked as usize;
        if crc32c::crc32c(&packed) != block.checksum || unpacked > MOST_UNPACKED {
            return Ok(None);
        }
        let Ok(bytes) = zstd::bulk::decompress(&packed, unpacked) else {
            return Ok(None);
        };
        let mut from = &bytes[..];
        let mut lines = Vec::new();
        for _ in 0..block.lines {
            match line::decode_line_if(&mut from, &wanted) {
                Some(line) => lines.extend(line),
                None => return Ok(None),
            }
        }
        Ok((bytes.len() == unpacked).then_some(lines))
    }
}

fn encode_index(runs: &BTreeMap<[u8; 16], u64>, blocks: &[Block]) -> Vec<u8> {
    let count = |length: usize| u32::try_from(length).expect("far fewer").to_le_bytes();
    let mut into = count(runs.len()).to_vec();
    for (run, highest) in runs {
        into.extend(run);
        into.extend(highest.to_le_bytes());
    }
    into.extend(count(blocks.len()));
    for block in blocks {
        line::encode_about(&mut into, &block.about);
        into.extend(block.start.to_le_bytes());
        into.extend(block.stored.to_le_bytes());
        into.extend(block.unpacked.to_le_bytes());
        into.extend(block.checksum.to_le_bytes());
        into.extend(block.first.to_le_bytes());
        into.extend(block.last.to_le_bytes());
        into.push(block.levels);
        into.extend(block.lines.to_le_bytes());
        into.extend(block.filter_start.to_le_bytes());
        into.extend(block.filter_length.to_le_bytes());
        into.extend(block.filter_checksum.to_le_bytes());
    }
    into
}

type Index = (Vec<([u8; 16], u64)>, Vec<Block>);

/// `None` unless it is an index whose blocks and filters are all before `end`.
fn decode_index(mut from: &[u8], end: u64) -> Option<Index> {
    let from = &mut from;
    let mut runs = Vec::new();
    for _ in 0..short(from)? {
        runs.push((line::take(from)?, number(from)?));
    }
    let mut blocks = Vec::new();
    for _ in 0..short(from)? {
        let block = Block {
            about: line::text(from)?,
            start: number(from)?,
            stored: short(from)?,
            unpacked: short(from)?,
            checksum: short(from)?,
            first: number(from)?,
            last: number(from)?,
            levels: line::take::<1>(from)?[0],
            lines: short(from)?,
            filter_start: number(from)?,
            filter_length: short(from)?,
            filter_checksum: short(from)?,
        };
        let within = |start: u64, length: u32| {
            start
                .checked_add(u64::from(length))
                .is_some_and(|to| to <= end)
        };
        if !within(block.start, block.stored) || !within(block.filter_start, block.filter_length) {
            return None;
        }
        blocks.push(block);
    }
    from.is_empty().then_some((runs, blocks))
}

fn number(from: &mut &[u8]) -> Option<u64> {
    line::take(from).map(u64::from_le_bytes)
}

fn short(from: &mut &[u8]) -> Option<u32> {
    line::take(from).map(u32::from_le_bytes)
}
