use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use bytes::Bytes;
use http::Request;
use http_body_util::{BodyExt, Full};

use logbook::store::{Level, Line, Owner, Store};
use telegraph::client;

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

/// Ends the program when the test does.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn its_own_lines_are_among_what_it_keeps() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.yaml");
    let yaml = format!(
        "server: {{ listen: '127.0.0.1:0' }}\nstorage: {{ path: '{}' }}\n",
        dir.path().join("data").display()
    );
    std::fs::write(&config, yaml).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_logbook"))
        .args(["run", config.to_str().unwrap()])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut running = Running(child);
    let mut said = BufReader::new(running.0.stderr.take().unwrap()).lines();
    let warning = said.next().unwrap().unwrap();
    assert!(
        warning.starts_with("warning: without stationmaster"),
        "{warning}"
    );
    let listening = said.next().unwrap().unwrap();
    let address = listening.strip_prefix("listening on ").unwrap();

    let (client, _) = client::http(false).unwrap();
    let url = format!("http://{address}/v1/lines");
    let mut lines = String::new();
    for _ in 0..100 {
        let mut request = Request::new(Full::new(Bytes::new()));
        *request.uri_mut() = url.parse().unwrap();
        let response = client.request(request).await.unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        lines = String::from_utf8(body.to_vec()).unwrap();
        if !lines.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(lines.contains("without stationmaster everyone"), "{lines}");
    assert!(lines.contains("\"level\":\"warn"), "{lines}");
    assert!(
        lines.contains("stationmaster::component/logbook"),
        "{lines}"
    );
}
