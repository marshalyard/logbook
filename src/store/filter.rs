//! A [Bloom filter](https://en.wikipedia.org/wiki/Bloom_filter) for each block, which can say that
//! a block certainly has no such text, call, trace or event.
//!
//! The hashing is written here, as a filter that was stored has to mean the same for as long as its
//! part is kept.

use std::collections::HashSet;

use super::line::Line;
use super::read::Query;

/// The bits for each different entry.
const BITS_EACH: usize = 10;
const LEAST: usize = 512;
const MOST: usize = 16 << 10;
/// The bit positions of one entry.
const POSITIONS: u32 = 4;
/// The length of the pieces of text that go in.
const PIECE: usize = 3;

/// What an entry is, so that a call cannot be taken for text.
const TEXT: u8 = 0;
const CALL: u8 = 1;
const TRACE: u8 = 2;
const EVENT: u8 = 3;

/// The filter of these lines.
pub(super) fn build<'a>(lines: impl Iterator<Item = &'a Line>) -> Vec<u8> {
    let mut entries = HashSet::new();
    for line in lines {
        let pieces = line.text.as_bytes().windows(PIECE);
        entries.extend(pieces.map(|piece| hash(TEXT, piece)));
        let values = [
            (CALL, &line.call),
            (TRACE, &line.trace),
            (EVENT, &line.event),
        ];
        for (kind, value) in values {
            entries.extend(value.iter().map(|value| hash(kind, value.as_bytes())));
        }
    }
    let size = (entries.len() * BITS_EACH).div_ceil(8);
    let size = size.next_power_of_two().clamp(LEAST, MOST);
    let mut filter = vec![0; size];
    for entry in entries {
        for bit in positions(entry, size) {
            filter[bit / 8] |= 1 << (bit % 8);
        }
    }
    filter
}

/// What a filter has to have for a block to be worth reading.
pub(super) fn wanted(query: &Query) -> Vec<u64> {
    let text = query.text.iter();
    let mut wanted: Vec<u64> = text
        .flat_map(|text| text.as_bytes().windows(PIECE))
        .map(|piece| hash(TEXT, piece))
        .collect();
    let values = [
        (CALL, &query.call),
        (TRACE, &query.trace),
        (EVENT, &query.event),
    ];
    for (kind, value) in values {
        wanted.extend(value.iter().map(|value| hash(kind, value.as_bytes())));
    }
    wanted
}

/// Whether the filter may have all that is `wanted`.
pub(super) fn may_have(filter: &[u8], wanted: &[u64]) -> bool {
    !filter.is_empty()
        && wanted.iter().all(|&entry| {
            positions(entry, filter.len()).all(|bit| filter[bit / 8] & (1 << (bit % 8)) != 0)
        })
}

/// FNV-1a with a final mix, so that short entries differ in every bit.
fn hash(kind: u8, bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in std::iter::once(&kind).chain(bytes) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash = (hash ^ (hash >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hash = (hash ^ (hash >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    hash ^ (hash >> 31)
}

fn positions(entry: u64, size: usize) -> impl Iterator<Item = usize> {
    let bits = size as u64 * 8;
    let (first, step) = (entry & 0xffff_ffff, (entry >> 32) | 1);
    (0..u64::from(POSITIONS))
        .map(move |i| usize::try_from((first + i * step) % bits).expect("a filter is small"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_rules_out_what_is_not_there_and_never_what_is() {
        let lines: Vec<Line> = (0..200)
            .map(|n| Line {
                text: format!("resized image {n} of the order"),
                call: Some(format!("call-{n}")),
                ..Line::default()
            })
            .collect();
        let filter = build(lines.iter());
        let has = |query: Query| may_have(&filter, &wanted(&query));
        let text = |text: &str| Query {
            text: Some(text.into()),
            ..Query::default()
        };
        let call = |call: &str| Query {
            call: Some(call.into()),
            ..Query::default()
        };
        assert!(has(text("image 137 of")) && has(call("call-137")));
        assert!(!has(text("timeout")) && !has(call("call-9000")));
        // A call is not text, and the other way round.
        assert!(!has(text("call-137")));
    }
}
