use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use logbook::store::{About, Level, Line, Owner, Query, Store};

const SECOND: u64 = 1_000_000_000;
const DAY: u64 = 86_400 * SECOND;
/// 2026-12-30T12:00:00Z.
const NOON: u64 = 1_798_632_000 * SECOND;

fn shop() -> Owner {
    Owner::tenant("shop").unwrap()
}

fn line(number: u64, time: u64, text: &str) -> (About, Line) {
    let line = Line {
        time,
        number,
        run: [1; 16],
        from: "roundhouse".into(),
        text: text.into(),
        ..Line::default()
    };
    (About::from("function/resize"), line)
}

fn everything() -> Query {
    Query {
        about: vec![About::from("function/resize"), About::from("function/send")],
        since: 0,
        until: u64::MAX,
        limit: 1000,
        ..Query::default()
    }
}

async fn texts(store: &Store, owner: &Owner, query: &Query) -> Vec<String> {
    let found = store.search(owner, query).await.unwrap();
    assert!(!found.incomplete);
    found.lines.into_iter().map(|(_, line)| line.text).collect()
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(files(&path));
        } else {
            all.push(path);
        }
    }
    all.sort();
    all
}

#[tokio::test]
async fn what_was_added_is_read_back_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let (about, mut one) = line(1, NOON, "resized 3 images");
    one.level = Some(Level::Error);
    one.call = Some("9f2c".into());
    one.trace = Some("4bf9".into());
    one.event = Some("A-1042".into());
    let added = store.add(&shop(), vec![(about.clone(), one.clone())]).await;
    assert_eq!(added.unwrap(), 1);
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    let found = store.search(&shop(), &everything()).await.unwrap();
    assert_eq!(found.lines, [(about, one)]);
    let day = dir.path().join("tenants/shop/2026-12-30/000001.open");
    assert_eq!(files(dir.path()), [day]);
}

#[tokio::test]
async fn a_search_takes_the_newest_that_match_and_gives_the_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut lines = vec![
        line(1, NOON - DAY, "yesterday, timeout"),
        // Later by its number, but earlier by the clock.
        line(2, NOON + SECOND, "third"),
        line(3, NOON, "second, timeout"),
    ];
    let (_, mut other) = line(4, NOON + 2 * SECOND, "from send, timeout");
    other.level = Some(Level::Warn);
    other.call = Some("a01b".into());
    lines.push((About::from("function/send"), other));
    store.add(&shop(), lines).await.unwrap();

    let all = everything();
    let newest = Query {
        limit: 3,
        ..all.clone()
    };
    assert_eq!(
        texts(&store, &shop(), &newest).await,
        ["second, timeout", "third", "from send, timeout"]
    );
    let text = Query {
        text: Some("timeout".into()),
        about: vec!["function/resize".into()],
        ..all.clone()
    };
    assert_eq!(
        texts(&store, &shop(), &text).await,
        ["yesterday, timeout", "second, timeout"]
    );
    let times = Query {
        since: NOON,
        until: NOON + SECOND,
        ..all.clone()
    };
    assert_eq!(
        texts(&store, &shop(), &times).await,
        ["second, timeout", "third"]
    );
    let level = Query {
        level: Some(Level::Warn),
        ..all.clone()
    };
    assert_eq!(texts(&store, &shop(), &level).await, ["from send, timeout"]);
    let call = Query {
        call: Some("a01b".into()),
        ..all.clone()
    };
    assert_eq!(texts(&store, &shop(), &call).await, ["from send, timeout"]);
    // Nothing is permitted, so nothing is found.
    let none = Query {
        about: Vec::new(),
        ..all
    };
    assert!(texts(&store, &shop(), &none).await.is_empty());
    assert_eq!(
        store.about(&shop()).await.unwrap(),
        [
            (About::from("function/resize"), NOON - DAY),
            (About::from("function/send"), NOON + 2 * SECOND),
        ]
    );
}

#[tokio::test]
async fn a_line_that_is_sent_twice_is_kept_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let both = vec![line(1, NOON, "one"), line(2, NOON, "two")];
    assert_eq!(store.add(&shop(), both.clone()).await.unwrap(), 2);
    assert_eq!(store.add(&shop(), both.clone()).await.unwrap(), 0);
    drop(store);
    // Also when the answer was lost because logbook stopped.
    let store = Store::open(dir.path()).unwrap();
    let mut more = both;
    more.push(line(3, NOON, "three"));
    assert_eq!(store.add(&shop(), more).await.unwrap(), 1);
    assert_eq!(
        texts(&store, &shop(), &everything()).await,
        ["one", "two", "three"]
    );
}

#[tokio::test]
async fn tenants_share_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let other = Owner::tenant("shop2").unwrap();
    store
        .add(&shop(), vec![line(1, NOON, "shop")])
        .await
        .unwrap();
    store
        .add(&other, vec![line(1, NOON, "shop2")])
        .await
        .unwrap();
    store
        .add(&Owner::Installation, vec![line(1, NOON, "ours")])
        .await
        .unwrap();
    assert_eq!(texts(&store, &other, &everything()).await, ["shop2"]);
    assert_eq!(
        texts(&store, &Owner::Installation, &everything()).await,
        ["ours"]
    );
    store.remove_all(&shop()).await.unwrap();
    assert!(texts(&store, &shop(), &everything()).await.is_empty());
    assert_eq!(texts(&store, &other, &everything()).await, ["shop2"]);
    assert!(!dir.path().join("tenants/shop").exists());
    // A number that was used before the removal is new again.
    assert_eq!(
        store
            .add(&shop(), vec![line(1, NOON, "anew")])
            .await
            .unwrap(),
        1
    );
    for name in ["", "..", "a/b", "Shop", "-a"] {
        assert!(Owner::tenant(name).is_none(), "{name}");
    }
}

#[tokio::test]
async fn an_unfinished_write_is_cut_off_and_writing_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .add(&shop(), vec![line(1, NOON, "one")])
        .await
        .unwrap();
    drop(store);
    let path = files(dir.path()).remove(0);
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&[9, 0, 0, 0, 1, 2]).unwrap();
    // A reader stops before it.
    let store = Store::open(dir.path()).unwrap();
    store
        .add(&shop(), vec![line(2, NOON, "two")])
        .await
        .unwrap();
    assert_eq!(texts(&store, &shop(), &everything()).await, ["one", "two"]);
}

#[tokio::test]
async fn a_damaged_file_is_set_aside_and_what_is_before_the_damage_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .add(&shop(), vec![line(1, NOON, "one")])
        .await
        .unwrap();
    let path = files(dir.path()).remove(0);
    let first = fs::metadata(&path).unwrap().len();
    store
        .add(&shop(), vec![line(2, NOON, "two")])
        .await
        .unwrap();
    // So that the third is marked as written after the second reached the disk.
    store.sync().await.unwrap();
    store
        .add(&shop(), vec![line(3, NOON, "three")])
        .await
        .unwrap();
    drop(store);
    let mut bytes = fs::read(&path).unwrap();
    bytes[first as usize + 20] ^= 1;
    fs::write(&path, bytes).unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.damaged(), 1);
    assert_eq!(texts(&store, &shop(), &everything()).await, ["one"]);
    let day = dir.path().join("tenants/shop/2026-12-30");
    assert_eq!(
        files(dir.path()),
        [day.join("000001.damaged"), day.join("000002.open")]
    );
    store
        .add(&shop(), vec![line(4, NOON, "four")])
        .await
        .unwrap();
    assert_eq!(texts(&store, &shop(), &everything()).await, ["one", "four"]);
}

#[tokio::test]
async fn old_days_go_and_then_the_oldest_until_the_size_fits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let text = "x".repeat(1000);
    let lines = (0..5).map(|day| line(day, NOON - (4 - day) * DAY, &format!("{day} {text}")));
    store.add(&shop(), lines.collect()).await.unwrap();
    let days = |store: &Store| {
        let store = store.clone();
        async move {
            let all = texts(&store, &shop(), &everything()).await;
            all.iter()
                .map(|text| text[..1].to_string())
                .collect::<String>()
        }
    };
    let week = Duration::from_secs(7 * 86_400);
    store.expire(&shop(), NOON, week, u64::MAX).await.unwrap();
    assert_eq!(days(&store).await, "01234");
    // A day stays until all of it is older than the age.
    let two = Duration::from_secs(2 * 86_400);
    store.expire(&shop(), NOON, two, u64::MAX).await.unwrap();
    assert_eq!(days(&store).await, "234");
    let size = store.size(&shop()).await.unwrap();
    assert!(size > 3000);
    store.expire(&shop(), NOON, week, size - 1).await.unwrap();
    assert_eq!(days(&store).await, "34");
    assert!(store.size(&shop()).await.unwrap() < size);
    // Writing goes on in a day that was removed.
    store.expire(&shop(), NOON, week, 0).await.unwrap();
    store.add(&shop(), vec![line(9, NOON, "9")]).await.unwrap();
    assert_eq!(days(&store).await, "9");
}

#[tokio::test(flavor = "multi_thread")]
async fn many_can_write_and_read_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut tasks = Vec::new();
    for task in 0..8u8 {
        let store = store.clone();
        tasks.push(tokio::spawn(async move {
            for number in 0..50 {
                let (about, mut line) = line(number, NOON + number, "x");
                line.run = [task; 16];
                store.add(&shop(), vec![(about, line)]).await.unwrap();
                let found = store.search(&shop(), &everything()).await.unwrap();
                assert!(!found.incomplete);
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(texts(&store, &shop(), &everything()).await.len(), 400);
}

#[tokio::test]
async fn deleted_lines_are_gone_and_the_rest_stays() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let send =
        |number, time, text: &str| (About::from("function/send"), line(number, time, text).1);
    // Yesterday's are sealed, today's are in the open file.
    let yesterday = vec![
        line(1, NOON - DAY, "password hunter2, yesterday"),
        send(2, NOON - DAY, "send, yesterday"),
    ];
    store.add(&shop(), yesterday).await.unwrap();
    store.seal(&shop(), NOON).await.unwrap();
    let today = vec![
        line(3, NOON, "password hunter2, today"),
        line(4, NOON + SECOND, "after the range"),
        send(5, NOON, "send, today"),
    ];
    store.add(&shop(), today.clone()).await.unwrap();

    let gone = store
        .delete_lines(&shop(), "function/resize", NOON - DAY, NOON)
        .await;
    assert_eq!(gone.unwrap(), 2);
    let kept = ["send, yesterday", "send, today", "after the range"];
    assert_eq!(texts(&store, &shop(), &everything()).await, kept);
    for path in files(dir.path()) {
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.windows(7).any(|part| part == b"hunter2"), "{path:?}");
    }

    // The sender may send them again, also after a restart. They stay deleted.
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.add(&shop(), today).await.unwrap(), 0);
    assert_eq!(texts(&store, &shop(), &everything()).await, kept);
}

#[tokio::test]
async fn a_thing_whose_lines_are_all_deleted_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let first = vec![line(1, NOON, "a secret")];
    store.add(&shop(), first.clone()).await.unwrap();
    let gone = store
        .delete_lines(&shop(), "function/resize", 0, u64::MAX)
        .await;
    assert_eq!(gone.unwrap(), 1);
    assert_eq!(store.about(&shop()).await.unwrap(), []);
    // Also when the part has nothing left in it.
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.add(&shop(), first).await.unwrap(), 0);
    assert_eq!(store.damaged(), 0);
    // Nothing to delete is no problem.
    let gone = store
        .delete_lines(&shop(), "function/resize", 0, u64::MAX)
        .await;
    assert_eq!(gone.unwrap(), 0);
}
