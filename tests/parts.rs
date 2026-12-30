//! Sealing open files into parts.

use std::fs;
use std::path::{Path, PathBuf};

use logbook::store::{About, Level, Line, Owner, Query, Store};

const SECOND: u64 = 1_000_000_000;
const DAY: u64 = 86_400 * SECOND;
/// 2026-12-30T12:00:00Z.
const NOON: u64 = 1_798_632_000 * SECOND;

fn shop() -> Owner {
    Owner::tenant("shop").unwrap()
}

/// Always the same, and unlike one another.
fn mixed(number: u64) -> u64 {
    (number + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 7
}

fn line(number: u64) -> (About, Line) {
    let mixed = mixed(number);
    let line = Line {
        time: NOON + (mixed % 1000) * SECOND,
        number,
        run: [1; 16],
        level: mixed.is_multiple_of(7).then_some(Level::Error),
        from: "roundhouse".into(),
        call: Some(format!("call-{}", mixed % 40)),
        trace: Some(format!("trace-{}", mixed % 30)),
        event: mixed
            .is_multiple_of(3)
            .then(|| format!("event-{}", mixed % 20)),
        text: format!("order {} answered {} ✓", mixed % 500, 200 + mixed % 9),
        ..Line::default()
    };
    (format!("function/f{}", mixed % 3), line)
}

fn everything() -> Query {
    Query {
        about: (0..3).map(|n| format!("function/f{n}")).collect(),
        until: u64::MAX,
        limit: 1_000_000,
        ..Query::default()
    }
}

/// What a search should find, worked out from a plain list.
fn expected(all: &[(About, Line)], query: &Query) -> Vec<(About, Line)> {
    let is = |wanted: &Option<String>, has: &Option<String>| wanted.is_none() || wanted == has;
    let mut found: Vec<_> = all
        .iter()
        .filter(|(about, line)| {
            query.about.contains(about)
                && (query.since..=query.until).contains(&line.time)
                && (query.level.is_none() || query.level == line.level)
                && is(&query.call, &line.call)
                && is(&query.trace, &line.trace)
                && is(&query.event, &line.event)
                && query.text.as_ref().is_none_or(|t| line.text.contains(t))
        })
        .cloned()
        .collect();
    found.sort_by_key(|(_, line)| (line.time, line.run, line.number));
    found.drain(..found.len().saturating_sub(query.limit));
    found
}

fn questions() -> Vec<Query> {
    let all = everything();
    let mut queries = vec![
        all.clone(),
        Query {
            limit: 17,
            ..all.clone()
        },
    ];
    for n in 0..40 {
        let m = mixed(1000 + n);
        let mut query = all.clone();
        match n % 8 {
            0 => query.text = Some(format!("order {} ", m % 500)),
            // Too short for a filter, and not in ASCII.
            1 => query.text = Some(["✓", "20", "r 4"][usize::try_from(m % 3).unwrap()].into()),
            2 => query.call = Some(format!("call-{}", m % 40)),
            3 => query.trace = Some(format!("trace-{}", m % 30)),
            4 => query.event = Some(format!("event-{}", m % 20)),
            5 => query.level = Some(Level::Error),
            6 => {
                query.since = NOON + (m % 500) * SECOND;
                query.until = query.since + 100 * SECOND;
            }
            _ => query.about = vec![format!("function/f{}", m % 3)],
        }
        query.limit = [5, 1000, 1_000_000][usize::try_from(m % 3).unwrap()];
        queries.push(query);
    }
    queries
}

async fn answers_like_a_list(store: &Store, all: &[(About, Line)]) {
    for query in questions() {
        let found = store.search(&shop(), &query).await.unwrap();
        assert!(!found.incomplete);
        assert_eq!(found.lines, expected(all, &query), "{query:?}");
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir.join("tenants/shop/2026-12-30"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn part(dir: &Path) -> PathBuf {
    dir.join("tenants/shop/2026-12-30/000001.part")
}

async fn sealed(dir: &Path, lines: u64) -> (Store, Vec<(About, Line)>) {
    let store = Store::open(dir).unwrap();
    let all: Vec<_> = (0..lines).map(line).collect();
    store.add(&shop(), all.clone()).await.unwrap();
    store.seal(&shop(), NOON + DAY).await.unwrap();
    (store, all)
}

#[tokio::test]
async fn a_part_answers_like_the_lines_it_was_made_from() {
    let dir = tempfile::tempdir().unwrap();
    let (store, mut all) = sealed(dir.path(), 20_000).await;
    assert_eq!(names(dir.path()), ["000001.part"]);
    answers_like_a_list(&store, &all).await;
    // Lines that come later go into a new open file, and both are searched.
    let more: Vec<_> = (20_000..23_000).map(line).collect();
    all.extend(more.clone());
    store.add(&shop(), more).await.unwrap();
    assert_eq!(names(dir.path()), ["000001.part", "000002.open"]);
    answers_like_a_list(&store, &all).await;
    let about = store.about(&shop()).await.unwrap();
    assert_eq!(about.len(), 3);
    let first = all.iter().filter(|(a, _)| a == "function/f0");
    assert_eq!(about[0].1, first.map(|(_, line)| line.time).min().unwrap());
}

#[tokio::test]
async fn a_day_that_is_not_over_is_not_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.add(&shop(), vec![line(0)]).await.unwrap();
    store.seal(&shop(), NOON + SECOND).await.unwrap();
    assert_eq!(names(dir.path()), ["000001.open"]);
}

#[tokio::test]
async fn an_open_file_that_grows_large_is_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let text = "x".repeat(10_000);
    for batch in 0..10 {
        let lines = (0..100).map(|n| {
            let (about, mut line) = line(batch * 100 + n);
            line.text = text.clone();
            (about, line)
        });
        store.add(&shop(), lines.collect()).await.unwrap();
    }
    assert_eq!(names(dir.path()), ["000001.part", "000002.open"]);
    let found = store.search(&shop(), &everything()).await.unwrap();
    assert_eq!(found.lines.len(), 1000);
}

#[tokio::test]
async fn a_line_that_was_sealed_is_not_taken_again() {
    let dir = tempfile::tempdir().unwrap();
    let (store, all) = sealed(dir.path(), 100).await;
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.add(&shop(), all.clone()).await.unwrap(), 0);
    answers_like_a_list(&store, &all).await;
}

#[tokio::test]
async fn a_crash_after_sealing_leaves_no_line_twice() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let all: Vec<_> = (0..100).map(line).collect();
    store.add(&shop(), all.clone()).await.unwrap();
    let open = dir.path().join("tenants/shop/2026-12-30/000001.open");
    let kept = fs::read(&open).unwrap();
    store.seal(&shop(), NOON + DAY).await.unwrap();
    // As if logbook had stopped before it removed the open file, and in the middle of a part.
    fs::write(&open, kept).unwrap();
    fs::write(open.with_file_name("000002.new"), b"half").unwrap();
    answers_like_a_list(&store, &all).await;
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(names(dir.path()), ["000001.part"]);
    answers_like_a_list(&store, &all).await;
}

#[tokio::test]
async fn a_damaged_block_is_skipped_and_said() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = sealed(dir.path(), 1000).await;
    let mut bytes = fs::read(part(dir.path())).unwrap();
    // In the first block, which starts after the header.
    bytes[40] ^= 1;
    fs::write(part(dir.path()), bytes).unwrap();
    let found = store.search(&shop(), &everything()).await.unwrap();
    assert!(found.incomplete);
    assert!(!found.lines.is_empty() && found.lines.len() < 1000);
}

#[tokio::test]
async fn a_part_with_a_damaged_index_is_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = sealed(dir.path(), 100).await;
    drop(store);
    let mut bytes = fs::read(part(dir.path())).unwrap();
    let end = bytes.len();
    bytes[end - 40] ^= 1;
    fs::write(part(dir.path()), bytes).unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.damaged(), 1);
    assert_eq!(names(dir.path()), ["000001.damaged"]);
    // Its number is not used again.
    store.add(&shop(), vec![line(200)]).await.unwrap();
    assert_eq!(names(dir.path()), ["000001.damaged", "000002.open"]);
}

#[tokio::test]
async fn a_part_of_a_newer_version_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = sealed(dir.path(), 100).await;
    drop(store);
    let mut bytes = fs::read(part(dir.path())).unwrap();
    bytes[7] = 2;
    fs::write(part(dir.path()), &bytes).unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.damaged(), 0);
    assert_eq!(fs::read(part(dir.path())).unwrap(), bytes);
    let found = store.search(&shop(), &everything()).await.unwrap();
    assert!(found.incomplete && found.lines.is_empty());
}

#[tokio::test]
async fn a_part_takes_less_room_than_its_lines() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let all: Vec<_> = (0..5000).map(line).collect();
    store.add(&shop(), all.clone()).await.unwrap();
    let open = store.size(&shop()).await.unwrap();
    store.seal(&shop(), NOON + DAY).await.unwrap();
    let sealed = store.size(&shop()).await.unwrap();
    assert!(sealed < open / 2, "{sealed} of {open}");
    answers_like_a_list(&store, &all).await;
}
