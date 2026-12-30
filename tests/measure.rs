//! How fast the store is, and how much room it takes. Not run with the other tests:
//!
//! ```sh
//! cargo test --release --test measure -- --ignored --nocapture
//! ```
//!
//! `LINES=7000000` measures with about 1 GiB of stored lines.

use std::time::Instant;

use logbook::store::{Line, Owner, Query, Store};

/// Unless `LINES` says another number.
const LINES: u64 = 200_000;
/// As many as telegraph sends at once.
const BATCH: u64 = 512;
const FUNCTIONS: u64 = 10;

/// The same lines each time: a request log, much like what a function prints.
fn line(number: u64) -> (String, Line) {
    // Any mixing will do, as long as it is always the same.
    let mixed = (number + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let line = Line {
        time: 1_798_632_000_000_000_000 + number * 1_000_000,
        number,
        run: [1; 16],
        from: "roundhouse".into(),
        call: Some(format!("{:016x}", mixed >> 3)),
        trace: Some(format!("{:032x}", u128::from(mixed) * 3)),
        text: format!(
            "GET /orders/{} answered {} in {} ms for customer c-{:05}",
            mixed % 100_000,
            if mixed.is_multiple_of(50) { 500 } else { 200 },
            mixed % 900,
            (mixed >> 17) % 5000,
        ),
        ..Line::default()
    };
    let about = format!("roundhouse:shop:function/f{}", number % FUNCTIONS);
    (about, line)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, not a test"]
async fn measure() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let shop = Owner::tenant("shop").unwrap();
    let lines = std::env::var("LINES").map_or(LINES, |lines| lines.parse().unwrap());

    let started = Instant::now();
    for first in (0..lines).step_by(usize::try_from(BATCH).unwrap()) {
        let batch = (first..lines.min(first + BATCH)).map(line).collect();
        store.add(&shop, batch).await.unwrap();
    }
    store.sync().await.unwrap();
    let took = started.elapsed().as_secs_f64();
    println!("taken in: {:.0} lines a second", lines as f64 / took);
    let text: usize = (0..lines).map(|number| line(number).1.text.len()).sum();
    println!("text: {:.1} MB", text as f64 / 1e6);
    // What is left in the open file, as at the end of its day.
    let tomorrow = line(lines).1.time + 86_400_000_000_000;
    store.seal(&shop, tomorrow).await.unwrap();
    println!(
        "on disk: {:.1} MB",
        store.size(&shop).await.unwrap() as f64 / 1e6
    );

    let newest = Query {
        about: vec!["roundhouse:shop:function/f3".into()],
        until: u64::MAX,
        limit: 200,
        ..Query::default()
    };
    let rare = Query {
        about: (0..FUNCTIONS)
            .map(|n| format!("roundhouse:shop:function/f{n}"))
            .collect(),
        text: Some(line(1234).1.text),
        ..newest.clone()
    };
    for (name, query) in [("one function's newest", newest), ("a rare text", rare)] {
        let started = Instant::now();
        let found = store.search(&shop, &query).await.unwrap();
        assert!(!found.lines.is_empty());
        println!("{name}: {:.0} ms", started.elapsed().as_secs_f64() * 1000.0);
    }

    let started = Instant::now();
    drop(store);
    Store::open(dir.path()).unwrap();
    println!(
        "opened again: {:.0} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
}
