//! The allowance of a day, the number of things, and the size of everything together.

use std::time::Duration;

use logbook::store::{About, Allowance, Level, Line, Owner, Query, Store};

const SECOND: u64 = 1_000_000_000;
const DAY: u64 = 86_400 * SECOND;
/// 2026-12-30T12:00:00Z.
const NOON: u64 = 1_798_632_000 * SECOND;

fn shop() -> Owner {
    Owner::tenant("shop").unwrap()
}

/// A line of 100 bytes.
fn line(about: &str, number: u64, time: u64) -> (About, Line) {
    let line = Line {
        time,
        number,
        run: [1; 16],
        from: "roundhouse".into(),
        text: format!("{number:0100}"),
        ..Line::default()
    };
    (About::from(about), line)
}

fn lines(about: &str, numbers: std::ops::Range<u64>) -> Vec<(About, Line)> {
    numbers.map(|n| line(about, n, NOON + n)).collect()
}

const ROOM: Allowance = Allowance {
    day: 1000,
    things: 3,
};

async fn texts(store: &Store, about: &str) -> Vec<String> {
    let query = Query {
        about: vec![about.into()],
        until: u64::MAX,
        limit: 1000,
        ..Query::default()
    };
    let found = store.search(&shop(), &query).await.unwrap();
    found.lines.into_iter().map(|(_, line)| line.text).collect()
}

#[tokio::test]
async fn one_thing_may_use_half_of_the_day_and_is_told_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let added = store.add_within(&shop(), lines("a", 1..9), ROOM).await;
    let added = added.unwrap();
    assert_eq!((added.over_allowance, added.over_things), (3, 0));
    // Five that fit, and the line that says so.
    assert_eq!(added.lines.len(), 6);
    let kept = texts(&store, "a").await;
    assert_eq!(kept.len(), 6);
    let said = kept.iter().filter(|text| text.contains("allowance"));
    assert_eq!(said.count(), 1, "{kept:?}");
    let more = store.add_within(&shop(), lines("a", 9..10), ROOM).await;
    assert!(more.unwrap().lines.is_empty());
    // Another still has its share.
    let other = store.add_within(&shop(), lines("b", 10..11), ROOM).await;
    assert_eq!(other.unwrap().lines.len(), 1);
}

#[tokio::test]
async fn a_tenth_is_kept_for_errors_and_the_next_day_is_new() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .add_within(&shop(), lines("a", 1..6), ROOM)
        .await
        .unwrap();
    let added = store.add_within(&shop(), lines("b", 6..11), ROOM).await;
    // 900 of 1000 are for any line.
    assert_eq!(added.unwrap().over_allowance, 1);
    let mut error = line("c", 11, NOON);
    error.1.level = Some(Level::Error);
    error.1.text.truncate(20);
    let added = store.add_within(&shop(), vec![error], ROOM).await.unwrap();
    assert_eq!(added.over_allowance, 0);
    let tomorrow = vec![line("a", 12, NOON + DAY)];
    let added = store.add_within(&shop(), tomorrow, ROOM).await.unwrap();
    assert_eq!(added.lines.len(), 1);
}

#[tokio::test]
async fn what_was_used_is_known_after_a_restart_also_when_sealed() {
    for seal in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store
            .add_within(&shop(), lines("a", 1..5), ROOM)
            .await
            .unwrap();
        if seal {
            store.seal(&shop(), NOON + DAY).await.unwrap();
        }
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        let added = store.add_within(&shop(), lines("a", 5..8), ROOM).await;
        assert_eq!(added.unwrap().over_allowance, 2, "sealed: {seal}");
        let usage = store.usage(&shop(), NOON).await.unwrap();
        // The line that says so is not counted.
        assert_eq!(usage.used, 500, "sealed: {seal}");
        assert_eq!(usage.over_allowance, 2);
        assert!(usage.disk > 0);
    }
}

#[tokio::test]
async fn there_are_only_so_many_things() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    for (number, about) in ["a", "b", "c"].into_iter().enumerate() {
        let one = vec![line(about, number as u64 + 1, NOON)];
        store.add_within(&shop(), one, ROOM).await.unwrap();
    }
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    let more = vec![line("d", 4, NOON), line("a", 5, NOON)];
    let added = store.add_within(&shop(), more, ROOM).await.unwrap();
    assert_eq!((added.over_things, added.lines.len()), (1, 1));
    assert_eq!(store.usage(&shop(), NOON).await.unwrap().over_things, 1);
    // Room again once their days are gone.
    let week = Duration::from_secs(7 * 86_400);
    store
        .expire(&shop(), NOON + 10 * DAY, week, u64::MAX)
        .await
        .unwrap();
    let late = vec![line("d", 6, NOON + 10 * DAY)];
    let added = store.add_within(&shop(), late, ROOM).await.unwrap();
    assert_eq!(added.lines.len(), 1);
}

#[tokio::test]
async fn when_all_together_is_too_much_the_oldest_day_of_all_goes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let billing = Owner::tenant("billing").unwrap();
    store
        .add(&billing, vec![line("a", 1, NOON - DAY)])
        .await
        .unwrap();
    store.add(&shop(), lines("a", 2..3)).await.unwrap();
    let all = store.size(&billing).await.unwrap() + store.size(&shop()).await.unwrap();
    store.keep_within(all).await.unwrap();
    assert!(store.size(&billing).await.unwrap() > 0);
    store.keep_within(all - 1).await.unwrap();
    assert_eq!(store.size(&billing).await.unwrap(), 0);
    assert!(store.size(&shop()).await.unwrap() > 0);
}

#[test]
fn a_tenant_can_have_its_own_limits() {
    let yaml =
        "server: { listen: '127.0.0.1:0' }\nlimits: { allowance: 1MiB, total: 2GiB, things: 5 }\n\
                tenants: { shop: { age: 30d, allowance: 2MiB } }\n";
    let config = logbook::config::load(yaml, &|_| None).unwrap();
    let shop = config.limits(&shop());
    assert_eq!(shop.age, Duration::from_secs(30 * 86_400));
    assert_eq!((shop.size, shop.allowance), (1 << 30, 2 << 20));
    let other = config.limits(&Owner::tenant("billing").unwrap());
    assert_eq!(other.allowance, 1 << 20);
    assert_eq!((config.total, config.things), (2 << 30, 5));
    let wrong = "server: { listen: '127.0.0.1:0' }\ntenants: { Not_one: {} }\n";
    assert!(logbook::config::load(wrong, &|_| None).is_err());
}
