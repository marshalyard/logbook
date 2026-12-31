//! Lines that components send, read by those who may.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http::{Method, Request, Uri};
use http_body_util::{BodyExt, Full};
use logbook::server::Server;
use serde_json::{json, Value};
use telegraph::client::{self, Http};
use telegraph::identity::{Identity, Key, SIGN_IN};
use telegraph::log::{Level, Line, Shipper};
use telegraph::testing::{signs, Stationmaster, TIMES};
use tokio::sync::oneshot;

const RESIZE: &str = "roundhouse:shop:function/resize";
const SEND: &str = "roundhouse:shop:function/send";
const DEV: &str = "stationmaster:shop:account/dev";
const ROUNDHOUSE: &str = "stationmaster::component/roundhouse";
const STATIONMASTER: &str = "stationmaster::component/stationmaster";
const LOGBOOK: &str = "stationmaster::component/logbook";

struct Logbook {
    url: String,
    client: Http,
    station: Option<Stationmaster>,
    dir: tempfile::TempDir,
    stop: Option<oneshot::Sender<()>>,
    running: tokio::task::JoinHandle<()>,
}

#[derive(Debug)]
struct Answer {
    status: u16,
    left_out: bool,
    lines: Vec<Value>,
    text: String,
}

impl Answer {
    fn texts(&self) -> Vec<&str> {
        assert_eq!(self.status, 200, "{}", self.text);
        self.lines
            .iter()
            .map(|line| line["text"].as_str().unwrap())
            .collect()
    }
}

impl Logbook {
    /// One that asks a stationmaster, or with `asks` false, one that lets everybody.
    async fn start(asks: bool) -> Self {
        Self::start_with(asks, "").await
    }

    /// `more` is further sections of the config.
    async fn start_with(asks: bool, more: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let mut yaml = format!(
            "server: {{ listen: '127.0.0.1:0' }}\nstorage: {{ path: '{}' }}\n",
            data.display()
        );
        let station = if asks {
            let station = Stationmaster::new("logbook", &data, dir.path(), TIMES).await;
            yaml.push_str(&format!(
                "stationmaster: {{ url: 'http://{}', public_key: '{}' }}\n",
                station.address,
                station.identity.key.public()
            ));
            Some(station)
        } else {
            None
        };
        yaml.push_str(more);
        let config = logbook::config::load(&yaml, &|_| None).unwrap();
        let server = Server::start(&config).await.unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let (stop, stopped) = oneshot::channel::<()>();
        let running = tokio::spawn(server.run_until(async {
            let _ = stopped.await;
        }));
        Self {
            url,
            client: client::http(false).unwrap().0,
            station,
            dir,
            stop: Some(stop),
            running,
        }
    }

    fn station(&mut self) -> &mut Stationmaster {
        self.station.as_mut().unwrap()
    }

    /// Lets `who` read the lines about `resources`.
    async fn allow(&mut self, who: &str, resources: &[&str]) {
        self.grant(who, &["logbook:SearchLines"], resources).await;
    }

    async fn grant(&mut self, who: &str, actions: &[&str], resources: &[&str]) {
        let policy = format!("{}-reads", who.replace(":account/", ":policy/"));
        let content = json!({"policy": {"applies_to": "holders", "statements": [
            {"effect": "allow", "actions": actions, "resources": resources}]}});
        let station = self.station();
        station.set(&policy, &serde_json::from_value(content).unwrap());
        let mut entry = signs(&station.identity(who), &[]);
        entry.holds = vec![policy.parse().unwrap()];
        station.set(who, &entry);
        station.settled().await;
    }

    /// A component that logbook knows, sending as telegraph does.
    async fn component(&mut self, name: &str) -> Shipper {
        let identity: Option<Identity> = match &mut self.station {
            Some(station) => {
                let identity = station.identity(name);
                station.set(name, &signs(&identity, &[]));
                station.settled().await;
                Some(identity)
            }
            None => None,
        };
        let service = name.rsplit('/').next().unwrap();
        Shipper::start(&self.url.parse().unwrap(), service, identity).unwrap()
    }

    async fn ask(&mut self, method: Method, path: &str, who: Option<&str>) -> Answer {
        let request = self.request(method, path, who);
        let response = self.client.request(request).await.unwrap();
        let status = response.status().as_u16();
        let left_out = response.headers().contains_key("logbook-left-out");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        let lines = text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok());
        Answer {
            status,
            left_out,
            lines: lines.collect(),
            text,
        }
    }

    fn request(&mut self, method: Method, path: &str, who: Option<&str>) -> Request<Full<Bytes>> {
        let mut request = Request::new(Full::new(Bytes::new()));
        *request.method_mut() = method;
        *request.uri_mut() = format!("{}{path}", self.url).parse().unwrap();
        if let Some(who) = who {
            let identity = self.station().identity(who);
            let audience = "stationmaster::component/logbook".parse().unwrap();
            let token = identity.token(&identity.name, &[&audience], SIGN_IN);
            let token = token.parse().unwrap();
            request.headers_mut().insert("marshalyard-token", token);
        }
        request
    }

    /// Asks to be given what comes, as long as the answer is kept.
    async fn follow(&mut self, path: &str, who: &str) -> Following {
        let request = self.request(Method::GET, path, Some(who));
        let response = self.client.request(request).await.unwrap();
        assert_eq!(response.status(), 200);
        Following {
            body: response.into_body(),
            read: String::new(),
        }
    }

    async fn get(&mut self, path: &str, who: &str) -> Answer {
        self.ask(Method::GET, path, Some(who)).await
    }
}

async fn send(shipper: &Shipper, lines: &[(&str, &str)]) {
    for (about, text) in lines {
        shipper.push(&Line::about(about), SystemTime::now(), text);
    }
    shipper.flush().await;
}

#[tokio::test]
async fn what_a_component_sends_is_read_by_those_who_may() {
    let mut logbook = Logbook::start(true).await;
    logbook.allow(DEV, &[RESIZE]).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    let line = Line {
        level: Some(Level::Error),
        call: Some("9f2c"),
        trace: Some("0af7651916cd43dd8448eb211c80319c"),
        event: Some("A-1042"),
        ..Line::about(RESIZE)
    };
    roundhouse.push(&line, SystemTime::now(), "stopped\u{1b}");
    send(
        &roundhouse,
        &[
            (SEND, "sent"),
            ("roundhouse:shop2:function/resize", "theirs"),
        ],
    )
    .await;

    let answer = logbook.get("/v1/tenants/shop/lines", DEV).await;
    assert_eq!(answer.texts(), ["stopped\u{1b}"]);
    assert!(answer.left_out);
    let line = &answer.lines[0];
    assert_eq!(line["about"], RESIZE);
    assert_eq!(line["level"], "error");
    assert_eq!(line["call"], "9f2c");
    assert_eq!(line["trace"], "0af7651916cd43dd8448eb211c80319c");
    assert_eq!(line["event"], "A-1042");
    assert_eq!(line["from"], "roundhouse");
    let time = line["time"].as_str().unwrap();
    assert!(time.len() == 24 && time.ends_with('Z'), "{time}");
    let about = logbook.get("/v1/tenants/shop/lines/about", DEV).await;
    assert_eq!(about.lines.len(), 1, "{}", about.text);
    assert_eq!(about.lines[0]["about"], RESIZE);
    assert!(about.left_out);
}

#[tokio::test]
async fn strangers_and_other_tenants_learn_nothing() {
    let mut logbook = Logbook::start(true).await;
    let other = "stationmaster:billing:account/dev";
    logbook
        .allow(other, &["roundhouse:billing:function/*"])
        .await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    send(&roundhouse, &[(RESIZE, "ours")]).await;
    for path in [
        "/v1/tenants/shop/lines",
        "/v1/tenants/shop/lines/about",
        "/v1/lines",
    ] {
        assert_eq!(
            logbook.ask(Method::GET, path, None).await.status,
            401,
            "{path}"
        );
        let answer = logbook.get(path, other).await;
        assert_eq!(answer.status, 200, "{path}");
        assert!(answer.lines.is_empty(), "{}", answer.text);
    }
    // Nobody can write without being known.
    let stranger = Shipper::start(&logbook.url.parse().unwrap(), "roundhouse", None).unwrap();
    send(&stranger, &[(RESIZE, "forged")]).await;
    assert_eq!(stranger.counts(), (0, 1));
}

#[tokio::test]
async fn a_component_writes_only_about_its_own_things() {
    let mut logbook = Logbook::start(true).await;
    let operator = "stationmaster::account/operator";
    logbook
        .allow(operator, &["stationmaster::component/*"])
        .await;
    logbook.allow(DEV, &["*:shop:*"]).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    let pointsman = logbook
        .component("stationmaster::component/pointsman")
        .await;
    send(
        &roundhouse,
        &[
            (ROUNDHOUSE, "connected"),
            (RESIZE, "a function"),
            ("pointsman:shop:events", "forged"),
            ("stationmaster::component/pointsman", "forged"),
            ("roundhouse:shop:destination/x", "forged"),
            ("no name", "forged"),
        ],
    )
    .await;
    send(
        &pointsman,
        &[("pointsman:shop:events", "gave up"), (RESIZE, "forged")],
    )
    .await;

    let answer = logbook.get("/v1/tenants/shop/lines", DEV).await;
    let mut texts = answer.texts();
    texts.sort_unstable();
    assert_eq!(texts, ["a function", "gave up"]);
    assert_eq!(
        logbook.get("/v1/lines", operator).await.texts(),
        ["connected"]
    );
    // What is refused does not stop the rest of a request.
    assert_eq!(roundhouse.counts(), (6, 0));
    let metrics = logbook.ask(Method::GET, "/metrics", None).await.text;
    assert!(
        metrics.contains("logbook_lines_total{result=\"not_allowed\"} 5"),
        "{metrics}"
    );
    assert!(
        metrics.contains("logbook_lines_total{result=\"accepted\"} 3"),
        "{metrics}"
    );
}

#[tokio::test]
async fn a_query_says_which_lines() {
    let mut logbook = Logbook::start(false).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    let long_ago = SystemTime::now() - Duration::from_secs(2 * 3600);
    roundhouse.push(&Line::about(RESIZE), long_ago, "long ago");
    let error = Line {
        level: Some(Level::Error),
        call: Some("a01b"),
        ..Line::about(SEND)
    };
    roundhouse.push(&Line::about(RESIZE), SystemTime::now(), "one timeout");
    roundhouse.push(&error, SystemTime::now(), "two & three");
    // A clock that is far ahead is not believed.
    let ahead = SystemTime::now() + Duration::from_secs(3600);
    roundhouse.push(&Line::about(RESIZE), ahead, "from the future");
    roundhouse.flush().await;

    let all = ["one timeout", "two & three", "from the future"];
    for (query, expected) in [
        ("", &all[..]),
        ("?since=3h", &["long ago", all[0], all[1], all[2]][..]),
        ("?since=2000-01-01T00:00:00Z&limit=1", &all[2..]),
        ("?until=1h&since=3h", &["long ago"][..]),
        ("?about=function/resize", &[all[0], all[2]][..]),
        ("?about=function/se*", &all[1..2]),
        ("?about=roundhouse:shop:function/send", &all[1..2]),
        ("?text=%26%20three", &all[1..2]),
        ("?level=error", &all[1..2]),
        ("?call=a01b", &all[1..2]),
        ("?about=function/none", &[][..]),
    ] {
        let path = format!("/v1/tenants/shop/lines{query}");
        let answer = logbook.ask(Method::GET, &path, None).await;
        assert_eq!(answer.texts(), expected, "{query}");
    }
    for query in [
        "?since=yesterday",
        "?limit=1001",
        "?limit=x",
        "?level=loud",
        "?colour=red",
    ] {
        let path = format!("/v1/tenants/shop/lines{query}");
        let answer = logbook.ask(Method::GET, &path, None).await;
        assert_eq!(answer.status, 400, "{query}");
    }
    let status = |path: &'static str, method: Method| (method, path);
    for (method, path) in [
        status("/v1/tenants/Shop/lines", Method::GET),
        status("/v1/tenants/shop/nothing", Method::GET),
        status("/v1/tenants/shop/lines", Method::DELETE),
        status("/v1/logs", Method::GET),
    ] {
        let got = logbook.ask(method, path, None).await.status;
        assert!(got == 404 || got == 405, "{path}: {got}");
    }
    assert_eq!(logbook.ask(Method::GET, "/readyz", None).await.status, 200);
}

#[test]
fn others_cannot_reach_it_without_stationmaster() {
    let refused = logbook::config::load("{}", &|_| None)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("stationmaster"), "{refused}");
    assert!(logbook::config::load("server: { listen: '127.0.0.1:8030' }", &|_| None).is_ok());
}

#[tokio::test]
async fn what_was_used_is_told_to_those_who_may() {
    let limits = "limits: { allowance: 1KiB }\n";
    let mut logbook = Logbook::start_with(true, limits).await;
    logbook.allow(DEV, &[RESIZE, "logbook:shop:usage"]).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    let long = "x".repeat(300);
    let line = (RESIZE, long.as_str());
    send(&roundhouse, &[line, line, line]).await;
    let usage = logbook.get("/v1/tenants/shop/lines/usage", DEV).await;
    assert_eq!(usage.status, 200, "{}", usage.text);
    let usage: Value = serde_json::from_str(&usage.text).unwrap();
    assert_eq!(usage["allowance"], 1024);
    assert_eq!(usage["size"], 1 << 30);
    assert_eq!(usage["dropped"]["allowance"], 2);
    assert!(usage["used"].as_u64().unwrap() >= 300);
    let other = "stationmaster:shop:account/other";
    logbook.allow(other, &[RESIZE]).await;
    let refused = logbook.get("/v1/tenants/shop/lines/usage", other).await;
    assert_eq!(refused.status, 403, "{}", refused.text);
}

#[tokio::test]
async fn a_deleted_tenant_has_no_lines_and_gets_none() {
    let mut logbook = Logbook::start(true).await;
    logbook.allow(DEV, &[RESIZE]).await;
    let theirs = "stationmaster:shop2:account/dev";
    let resize2 = "roundhouse:shop2:function/resize";
    logbook.allow(theirs, &[resize2]).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    send(&roundhouse, &[(RESIZE, "ours"), (resize2, "theirs")]).await;
    let folder = logbook.dir.path().join("data/tenants/shop");
    assert!(folder.exists());

    logbook.station().delete_tenant("shop");
    logbook.station().settled().await;
    let start = std::time::Instant::now();
    while folder.exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "still there");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Late lines are not taken.
    send(&roundhouse, &[(RESIZE, "late"), (resize2, "more")]).await;
    assert!(!folder.exists());
    let other = logbook.get("/v1/tenants/shop2/lines", theirs).await;
    assert_eq!(other.texts(), ["theirs", "more"]);
}

const ADMIN: &str = "stationmaster:shop:account/admin";
const RANGE: &str = "since=10m&until=2099-01-01T00:00:00Z";

/// Asks to delete lines of `shop`.
async fn delete(logbook: &mut Logbook, who: &str, parameters: &str) -> Answer {
    let path = format!("/v1/tenants/shop/lines/delete?{parameters}");
    logbook.ask(Method::POST, &path, Some(who)).await
}

#[tokio::test]
async fn lines_are_deleted_by_those_who_may_and_that_is_written_down() {
    let mut logbook = Logbook::start(true).await;
    logbook.allow(DEV, &["roundhouse:shop:*"]).await;
    let both = ["logbook:SearchLines", "logbook:DeleteLines"];
    logbook.grant(ADMIN, &both, &[RESIZE]).await;
    let theirs = "stationmaster:shop2:account/admin";
    logbook.grant(theirs, &both, &["roundhouse:shop2:*"]).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    send(&roundhouse, &[(RESIZE, "hunter2"), (SEND, "sent")]).await;

    // To read is not to delete, and another tenant's admin is nobody here.
    let asked = format!("about=function/resize&{RANGE}");
    for who in [DEV, theirs] {
        let refused = delete(&mut logbook, who, &asked).await;
        assert_eq!(refused.status, 403, "{who}: {}", refused.text);
    }
    // Nor does the answer say what there is.
    for thing in ["function/send", "function/none"] {
        let asked = format!("about={thing}&{RANGE}");
        let refused = delete(&mut logbook, ADMIN, &asked).await;
        assert_eq!(refused.status, 403, "{thing}: {}", refused.text);
    }
    let lines = logbook.get("/v1/tenants/shop/lines", DEV).await;
    assert_eq!(lines.texts(), ["hunter2", "sent"]);

    let done = delete(&mut logbook, ADMIN, &asked).await;
    assert_eq!(done.status, 200, "{}", done.text);
    assert_eq!(done.lines[0]["deleted"], 1);
    let lines = logbook.get("/v1/tenants/shop/lines", DEV).await;
    let texts = lines.texts();
    assert_eq!(texts[0], "sent");
    assert!(texts[1].starts_with("1 line from "), "{texts:?}");
    assert!(
        texts[1].ends_with(&format!(" was deleted by {ADMIN}")),
        "{texts:?}"
    );
    assert_eq!(lines.lines[1]["about"], RESIZE);
    assert_eq!(lines.lines[1]["from"], "logbook");
}

#[tokio::test]
async fn what_to_delete_has_to_be_said_in_full() {
    let mut logbook = Logbook::start(true).await;
    logbook
        .grant(ADMIN, &["logbook:*"], &["roundhouse:shop:*"])
        .await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    send(&roundhouse, &[(RESIZE, "stays")]).await;
    for asked in [
        "about=function/resize",
        "about=function/resize&since=1h",
        "about=function/resize&until=2099-01-01T00:00:00Z",
        RANGE,
        &format!("about=function/*&{RANGE}"),
        &format!("about=function/resize&{RANGE}&text=stays"),
    ] {
        let refused = delete(&mut logbook, ADMIN, asked).await;
        assert_eq!(refused.status, 400, "{asked}: {}", refused.text);
    }
    let path = format!("/v1/tenants/shop/lines/delete?about=function/resize&{RANGE}");
    assert_eq!(
        logbook.ask(Method::GET, &path, Some(ADMIN)).await.status,
        405
    );
    assert_eq!(logbook.ask(Method::POST, &path, None).await.status, 401);
    let lines = logbook.get("/v1/tenants/shop/lines", ADMIN).await;
    assert_eq!(lines.texts(), ["stays"]);
}

/// An answer that goes on.
struct Following {
    body: hyper::body::Incoming,
    read: String,
}

impl Following {
    /// The next line, or nothing if the answer has ended.
    async fn line(&mut self) -> Option<String> {
        loop {
            if let Some((line, rest)) = self.read.split_once('\n') {
                let line = line.to_string();
                self.read = rest.to_string();
                return Some(line);
            }
            let frame = tokio::time::timeout(Duration::from_secs(30), self.body.frame());
            let data = frame.await.expect("something in time")?.ok()?;
            let data = data.into_data().unwrap();
            self.read.push_str(std::str::from_utf8(&data).unwrap());
        }
    }

    async fn text(&mut self) -> String {
        let line = self.line().await.expect("the answer goes on");
        let line: Value = serde_json::from_str(&line).unwrap();
        line["text"].as_str().unwrap().into()
    }
}

const FOLLOW: &str = "/v1/tenants/shop/lines?follow";

#[tokio::test]
async fn a_follower_gets_what_was_there_and_then_what_comes() {
    let mut logbook = Logbook::start(true).await;
    logbook.allow(DEV, &[RESIZE]).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    send(&roundhouse, &[(RESIZE, "before"), (SEND, "not yours")]).await;
    let mut following = logbook.follow(FOLLOW, DEV).await;
    assert_eq!(following.text().await, "before");
    send(&roundhouse, &[(SEND, "still not"), (RESIZE, "after")]).await;
    assert_eq!(following.text().await, "after");
    // An empty line shows that the connection lives.
    assert_eq!(following.line().await.as_deref(), Some(""));
}

#[tokio::test]
async fn only_what_is_asked_for_is_followed() {
    let mut logbook = Logbook::start(true).await;
    logbook.allow(DEV, &["roundhouse:shop:function/*"]).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    let path = format!("{FOLLOW}&about=function/resize&text=yes");
    let mut following = logbook.follow(&path, DEV).await;
    let lines = [(SEND, "yes"), (RESIZE, "no"), (RESIZE, "yes, this")];
    send(&roundhouse, &lines).await;
    assert_eq!(following.text().await, "yes, this");
}

#[tokio::test]
async fn whoever_loses_the_permission_stops_reading() {
    let mut logbook = Logbook::start(true).await;
    logbook.allow(DEV, &[RESIZE]).await;
    let roundhouse = logbook.component(ROUNDHOUSE).await;
    send(&roundhouse, &[(RESIZE, "before")]).await;
    let mut following = logbook.follow(FOLLOW, DEV).await;
    assert_eq!(following.text().await, "before");
    logbook.allow(DEV, &[SEND]).await;
    send(&roundhouse, &[(RESIZE, "secret")]).await;
    assert_eq!(following.line().await, None);
}

#[tokio::test]
async fn a_tenant_has_ten_followers_and_stopping_ends_them() {
    let mut logbook = Logbook::start(true).await;
    logbook.allow(DEV, &[RESIZE]).await;
    let mut all = Vec::new();
    for _ in 0..10 {
        all.push(logbook.follow(FOLLOW, DEV).await);
    }
    assert_eq!(logbook.get(FOLLOW, DEV).await.status, 429);
    // One that leaves makes room.
    all.pop();
    let mut tries = 0;
    loop {
        let request = logbook.request(Method::GET, FOLLOW, Some(DEV));
        let response = logbook.client.request(request).await.unwrap();
        if response.status() == 200 {
            break;
        }
        tries += 1;
        assert!(tries < 100, "no room");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    logbook.stop.take().unwrap().send(()).unwrap();
    assert_eq!(all[0].line().await, None);
    let running = tokio::time::timeout(Duration::from_secs(5), &mut logbook.running);
    running.await.expect("stopped").unwrap();
}

#[tokio::test]
async fn following_up_to_a_time_means_nothing() {
    let mut logbook = Logbook::start(true).await;
    logbook.allow(DEV, &[RESIZE]).await;
    let answer = logbook.get(&format!("{FOLLOW}&until=1m"), DEV).await;
    assert_eq!(answer.status, 400, "{}", answer.text);
}

#[tokio::test]
async fn stationmaster_and_logbook_write_about_themselves() {
    let mut logbook = Logbook::start(true).await;
    let operator = "stationmaster::account/operator";
    logbook
        .allow(operator, &["stationmaster::component/*"])
        .await;
    // Stationmaster tells of no key of its own or of logbook's; logbook knows both already.
    let station = Identity {
        name: STATIONMASTER.parse().unwrap(),
        key: logbook.station().identity.key.clone(),
    };
    let key = Key::open(&logbook.dir.path().join("data/identity.key")).unwrap();
    let own = Identity {
        name: LOGBOOK.parse().unwrap(),
        key: Arc::new(key),
    };
    // Another key under the same name is a stranger's.
    let forged = Identity {
        name: STATIONMASTER.parse().unwrap(),
        key: Arc::new(Key::open(&logbook.dir.path().join("forged.key")).unwrap()),
    };
    let url: Uri = logbook.url.parse().unwrap();
    for (identity, text) in [(station, "started"), (own, "tidied"), (forged, "forged")] {
        let about = identity.name.to_string();
        let shipper = Shipper::start(&url, "a", Some(identity)).unwrap();
        send(&shipper, &[(&about, text)]).await;
        // What is signed with another key waits, as that key may yet become known.
        let sent = u64::from(text != "forged");
        assert_eq!(shipper.counts(), (sent, 0), "{text}");
    }
    let mut texts = logbook.get("/v1/lines", operator).await.texts().join(" ");
    texts.make_ascii_lowercase();
    assert_eq!(texts, "started tidied");
}
