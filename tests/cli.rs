use std::process::Command;

use logbook::store::{Level, Line, Owner, Store};

fn run(args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_logbook"))
        .args(args)
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    (output.status.success(), text)
}

#[tokio::test]
async fn read_prints_the_lines_of_a_tenant() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let line = |number, text: &str| {
        let line = Line {
            time: 1_798_643_045_123_000_000 + number,
            number,
            level: (number == 2).then_some(Level::Error),
            call: Some("9f2c".into()),
            text: text.into(),
            ..Line::default()
        };
        ("roundhouse:shop:function/resize".to_string(), line)
    };
    let lines = vec![line(1, "resized 3 images"), line(2, "stopped\u{1b}")];
    let shop = Owner::tenant("shop").unwrap();
    store.add(&shop, lines).await.unwrap();

    // While the store is still in use.
    let folder = dir.path().to_str().unwrap();
    let (ok, all) = run(&["read", folder, "shop"]);
    assert!(ok);
    assert_eq!(
        all,
        "2026-12-30T15:04:05.123Z roundhouse:shop:function/resize call=9f2c: resized 3 images\n\
         2026-12-30T15:04:05.123Z roundhouse:shop:function/resize level=error call=9f2c: stopped\\u{1b}\n"
    );
    let (_, some) = run(&["read", folder, "shop", "images"]);
    assert_eq!(some.lines().count(), 1);
    assert_eq!(run(&["read", folder, "other"]), (true, String::new()));
    assert!(!run(&["read", folder, "../shop"]).0);
    assert!(!run(&["read", "/nowhere/at/all", "shop"]).0);
}

#[test]
fn it_says_its_version() {
    let version = format!("logbook {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(run(&["--version"]), (true, version));
    assert!(!run(&["nothing"]).0);
}
