//! The HTTP API.

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{ALLOW, CONTENT_TYPE};
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{Either, Full};
use hyper::body::Incoming;
use serde_json::{json, Map, Value};
use telegraph::access::Ask;
use telegraph::connection::Times;
use telegraph::deletion::Deletions;
use telegraph::guard::{component, Guard};
use telegraph::identity::{take, Name, PublicKey, Signer, Signers, HEADER, SHORT};
use telegraph::log::{self, Shipper};
use telegraph::metrics::Text;
use telegraph::server::{answer, json as json_answer, operate, read, serve, with, Reply};
use telegraph::{info, warn};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

use crate::config::Config;
use crate::follow::{self, Followers, Stream};
use crate::intake;
use crate::query::{now, shown, Asked, Deletion};
use crate::store::{About, Allowance, Found, Level, Line, Owner, Store, Time};

const MAX_CONNECTIONS: usize = 128;
/// The most of one request that sends lines.
const MAX_LINES: usize = 8 << 20;
const WITHIN: Duration = Duration::from_secs(30);
/// How often the disk is asked to keep what was written.
const SYNC_EVERY: Duration = Duration::from_secs(1);
/// How often what is over is sealed, and what is too old removed.
const TIDY_EVERY: Duration = Duration::from_secs(60);
const READ: &str = "logbook:SearchLines";
const DELETE: &str = "logbook:DeleteLines";

pub struct Server {
    listener: TcpListener,
    shared: Arc<Shared>,
}

struct Shared {
    store: Store,
    /// Without one, everybody may do everything, and only this machine can ask.
    guard: Option<Guard>,
    /// stationmaster and logbook itself, whose keys logbook has without being told.
    own: Signers,
    /// The tenants that stationmaster says were deleted.
    deletions: Deletions,
    config: Config,
    over_allowance: AtomicU64,
    over_things: AtomicU64,
    accepted: AtomicU64,
    not_allowed: AtomicU64,
    invalid: AtomicU64,
    queries: AtomicU64,
    followers: Followers,
    /// Set when the server stops, so that answers that go on end.
    stopping: watch::Sender<bool>,
}

/// An answer: whole, or one that goes on.
type Answered = Response<Either<Full<Bytes>, Stream>>;

impl Server {
    /// Opens the store, connects to stationmaster if there is one, and listens.
    pub async fn start(config: &Config) -> io::Result<Self> {
        let dir = config.storage.clone();
        let store = tokio::task::spawn_blocking(move || Store::open(&dir))
            .await
            .map_err(io::Error::other)??;
        let deletions = Deletions::default();
        let mut own = Signers::default();
        let guard = match &config.stationmaster {
            Some(settings) => {
                let (storage, times) = (&config.storage, Times::default());
                let opened = Guard::open_removing("logbook", settings, storage, times, &deletions);
                let (guard, follow) = opened.await?;
                tokio::spawn(follow);
                let me = guard.identity();
                let stationmaster = component("stationmaster").map_err(io::Error::other)?;
                own = Signers::new([
                    signer(stationmaster, &settings.public_key),
                    signer(me.name.clone(), me.key.public()),
                ]);
                Some(guard)
            }
            None => None,
        };
        let listener = TcpListener::bind(config.listen).await?;
        Ok(Self {
            listener,
            shared: Arc::new(Shared {
                store,
                guard,
                own,
                deletions,
                config: config.clone(),
                over_allowance: AtomicU64::new(0),
                over_things: AtomicU64::new(0),
                accepted: AtomicU64::new(0),
                not_allowed: AtomicU64::new(0),
                invalid: AtomicU64::new(0),
                queries: AtomicU64::new(0),
                followers: Followers::default(),
                stopping: watch::Sender::new(false),
            }),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Keeps the lines that logbook says from now on, as it keeps those of the others.
    pub fn keep_own_lines(&self) -> io::Result<()> {
        let mut address = self.local_addr()?;
        if address.ip().is_unspecified() {
            address.set_ip(Ipv4Addr::LOCALHOST.into());
        }
        let url = format!("http://{address}")
            .parse()
            .map_err(io::Error::other)?;
        let identity = self
            .shared
            .guard
            .as_ref()
            .map(|guard| guard.identity().clone());
        log::send_to(Shipper::start(&url, "logbook", identity)?);
        Ok(())
    }

    /// Says what whoever runs logbook should know of how it started.
    pub fn report(&self) {
        match &self.shared.guard {
            Some(guard) => {
                let me = guard.identity();
                info!("{} has the public key {}", me.name, me.key.public());
            }
            None => warn!("without stationmaster everyone on this machine may use logbook"),
        }
        let (store, config) = (&self.shared.store, &self.shared.config);
        let most = |owner| config.limits(owner).size;
        let together = store.owners().iter().map(most).fold(0, u64::saturating_add);
        if together > config.total {
            warn!(
                "the sizes of all tenants add up to more than limits.total; the oldest day of all \
                 goes first"
            );
        }
    }

    pub async fn run_until(self, stop: impl Future<Output = ()>) {
        let shared = self.shared;
        let upkeep = tokio::spawn(upkeep(shared.clone()));
        let removing = tokio::spawn(remove_deleted(shared.clone()));
        let handled = shared.clone();
        let stopping = shared.stopping.clone();
        let stop = async move {
            stop.await;
            stopping.send_replace(true);
        };
        serve(self.listener, MAX_CONNECTIONS, stop, move |request| {
            let shared = handled.clone();
            async move { shared.route(request).await }
        })
        .await;
        upkeep.abort();
        removing.abort();
        if let Err(problem) = shared.store.sync().await {
            eprintln!("warning: cannot keep the last lines: {problem}");
        }
    }
}

/// One that signs for itself only.
fn signer(name: Name, key: &PublicKey) -> Signer {
    Signer {
        name,
        key: key.clone(),
        speaks_for: Vec::new(),
        longest: SHORT,
    }
}

/// Removes the lines of each tenant that was deleted.
async fn remove_deleted(shared: Arc<Shared>) {
    loop {
        shared.deletions.asked().await;
        for tenant in shared.deletions.wanted() {
            // No tenant of another name has lines here.
            let removed = match Owner::tenant(&tenant) {
                Some(owner) => shared.store.delete(&owner).await,
                None => Ok(()),
            };
            match removed {
                Ok(()) => shared.deletions.done(&tenant),
                Err(problem) => {
                    warn!("cannot remove the lines of {tenant}: {problem}");
                    shared.deletions.failed(&tenant, &problem.to_string());
                }
            }
        }
    }
}

async fn upkeep(shared: Arc<Shared>) {
    let mut sync = tokio::time::interval(SYNC_EVERY);
    let mut tidy = tokio::time::interval(TIDY_EVERY);
    let store = &shared.store;
    loop {
        tokio::select! {
            _ = sync.tick() => {
                if let Err(problem) = store.sync().await {
                    eprintln!("warning: cannot keep lines: {problem}");
                }
            }
            _ = tidy.tick() => {
                for owner in store.owners() {
                    let done = async {
                        store.seal(&owner, now()).await?;
                        let limits = shared.config.limits(&owner);
                        store
                            .expire(&owner, now(), limits.age, limits.size)
                            .await
                    };
                    if let Err(problem) = done.await {
                        eprintln!("warning: cannot tidy the lines: {problem}");
                    }
                }
                if let Err(problem) = store.keep_within(shared.config.total).await {
                    eprintln!("warning: cannot keep the lines within their size: {problem}");
                }
            }
        }
    }
}

impl Shared {
    async fn route(self: Arc<Self>, mut request: Request<Incoming>) -> Answered {
        let owner_and_rest = |path: &str| match path.strip_prefix("/v1/tenants/") {
            Some(rest) => {
                let (tenant, rest) = rest.split_once('/')?;
                Some((Owner::tenant(tenant)?, rest.to_string()))
            }
            None => {
                let rest = path.strip_prefix("/v1/").unwrap_or("");
                Some((Owner::Installation, rest.to_string()))
            }
        };
        let follows = match owner_and_rest(request.uri().path()) {
            Some((owner, rest)) if rest == "lines" && request.method() == Method::GET => {
                let parameters = request.uri().query().unwrap_or("");
                let asked = Asked::read(parameters, now());
                asked
                    .ok()
                    .filter(|asked| asked.follow)
                    .map(|asked| (owner, asked))
            }
            _ => None,
        };
        let Some((owner, asked)) = follows else {
            return self.respond(request).await.map(Either::Left);
        };
        match self.caller(&mut request) {
            Ok(caller) => self.follow(owner, caller, asked).await,
            Err(refusal) => refusal.map(Either::Left),
        }
    }

    /// Who asks to read, or the answer that refuses them.
    fn caller(&self, request: &mut Request<Incoming>) -> Result<Option<Name>, Reply> {
        let Some(guard) = &self.guard else {
            return Ok(None);
        };
        let token = take(request.headers_mut(), true);
        guard.signed_in(token.as_deref()).map(Some)
    }

    async fn follow(self: Arc<Self>, owner: Owner, caller: Option<Name>, asked: Asked) -> Answered {
        self.queries.fetch_add(1, Ordering::Relaxed);
        // Before the store is read, so that no line falls between the two.
        let Some(following) = self.followers.follow(&owner) else {
            let text = "too many are following already";
            return answer(StatusCode::TOO_MANY_REQUESTS, text).map(Either::Left);
        };
        match self.found(&owner, caller.as_ref(), asked).await {
            Ok((asked, found, left_out)) => {
                let (sender, stream) = mpsc::channel(1);
                let follow = follow::Follow {
                    following,
                    asked,
                    found: found.lines,
                    to: sender,
                };
                let shared = self.clone();
                let may_read = move |name: &str| shared.may_read(caller.as_ref(), name);
                tokio::spawn(follow.run(may_read, self.stopping.subscribe()));
                let body = Either::Right(Stream(stream));
                ndjson(body, left_out, found.incomplete)
            }
            Err(problem) => unreadable(&problem).map(Either::Left),
        }
    }

    async fn respond(&self, mut request: Request<Incoming>) -> Reply {
        if let Some(answer) = operate(&request, || Ok(()), || self.metrics()) {
            return answer;
        }
        let path = request.uri().path().to_string();
        if path == "/v1/logs" {
            return match *request.method() {
                Method::POST => self.take_in(request).await,
                _ => allowed_only("POST"),
            };
        }
        let (owner, rest) = match path.strip_prefix("/v1/tenants/") {
            Some(rest) => {
                let Some((tenant, rest)) = rest.split_once('/') else {
                    return nothing();
                };
                match Owner::tenant(tenant) {
                    Some(owner) => (owner, rest),
                    None => return nothing(),
                }
            }
            None => (Owner::Installation, path.strip_prefix("/v1/").unwrap_or("")),
        };
        if rest == "lines/delete" && matches!(owner, Owner::Tenant(_)) {
            return match *request.method() {
                Method::POST => self.delete(&owner, request).await,
                _ => allowed_only("POST"),
            };
        }
        if !matches!(rest, "lines" | "lines/about" | "lines/usage") {
            return nothing();
        }
        if request.method() != Method::GET {
            return allowed_only("GET");
        }
        // Who asks, before anything is said.
        let caller = match self.caller(&mut request) {
            Ok(caller) => caller,
            Err(refusal) => return refusal,
        };
        self.queries.fetch_add(1, Ordering::Relaxed);
        let parameters = request.uri().query().unwrap_or("");
        let found = match rest {
            "lines" => self.lines(&owner, caller.as_ref(), parameters).await,
            "lines/usage" => self.usage(&owner, caller.as_ref()).await,
            _ => self.about(&owner, caller.as_ref()).await,
        };
        found.unwrap_or_else(|problem| unreadable(&problem))
    }

    /// The sender, if it is one of those in `own`.
    fn own_sender(&self, request: &mut Request<Incoming>) -> Option<Name> {
        let token = request.headers().get(HEADER)?.to_str().ok()?;
        let audience = component("logbook").ok()?;
        let caller = self.own.check(token, &audience).ok()?;
        request.headers_mut().remove(HEADER);
        Some(caller.name)
    }

    async fn take_in(&self, mut request: Request<Incoming>) -> Reply {
        let sender = match &self.guard {
            Some(guard) => match self.own_sender(&mut request) {
                Some(sender) => Some(sender),
                None => match guard.caller(request.headers_mut(), false) {
                    Ok(sender) => Some(sender),
                    Err(refusal) => return refusal,
                },
            },
            None => None,
        };
        let body = match read(request.into_body(), MAX_LINES, WITHIN).await {
            Ok(body) => body,
            Err(refusal) => return refusal,
        };
        let Some(batch) = intake::read(&body, sender.as_ref(), now(), self.config.age) else {
            return answer(
                StatusCode::BAD_REQUEST,
                "these are not OpenTelemetry's logs",
            );
        };
        self.not_allowed
            .fetch_add(batch.not_allowed, Ordering::Relaxed);
        self.invalid.fetch_add(batch.invalid, Ordering::Relaxed);
        for (owner, lines) in batch.lines {
            let room = Allowance {
                day: self.config.limits(&owner).allowance,
                things: self.config.things,
            };
            match self.store.add_within(&owner, lines, room).await {
                Ok(added) => {
                    // Without the lines that only say that some were dropped.
                    let said = added
                        .lines
                        .iter()
                        .filter(|(_, line)| line.from == "logbook");
                    let accepted = added.lines.len() - said.count();
                    self.accepted.fetch_add(accepted as u64, Ordering::Relaxed);
                    self.over_allowance
                        .fetch_add(added.over_allowance, Ordering::Relaxed);
                    self.over_things
                        .fetch_add(added.over_things, Ordering::Relaxed);
                    self.followers.hand_on(&owner, added.lines);
                }
                // The sender tries again, and what was stored is not taken twice.
                Err(problem) => {
                    eprintln!("warning: cannot store lines: {problem}");
                    let text = "the lines cannot be stored now";
                    return answer(StatusCode::SERVICE_UNAVAILABLE, text);
                }
            }
        }
        answer(StatusCode::OK, "{}")
    }

    async fn delete(&self, owner: &Owner, mut request: Request<Incoming>) -> Reply {
        let caller = match self.caller(&mut request) {
            Ok(caller) => caller,
            Err(refusal) => return refusal,
        };
        let parameters = request.uri().query().unwrap_or("");
        let asked = match Deletion::read(parameters, now()) {
            Ok(asked) => asked,
            Err(problem) => return answer(StatusCode::BAD_REQUEST, &problem),
        };
        let about = match self.store.about(owner).await {
            Ok(about) => about,
            Err(problem) => return unreadable(&problem),
        };
        let things: Vec<_> = about
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| asked.takes(name))
            .collect();
        // Whoever may not delete is told the same, whether there is such a thing or not.
        let refused = if things.is_empty() {
            let Owner::Tenant(tenant) = owner else {
                return nothing();
            };
            let all = format!("logbook:{}:lines", tenant.as_str());
            !self.may(caller.as_ref(), DELETE, &all)
        } else {
            !things
                .iter()
                .all(|name| self.may(caller.as_ref(), DELETE, name))
        };
        if refused {
            let text = "you may not delete these lines";
            return answer(StatusCode::FORBIDDEN, text);
        }
        let by = caller.as_ref().map_or("someone", Name::as_str);
        let mut deleted = 0;
        for name in things {
            let gone = self
                .store
                .delete_lines(owner, &name, asked.since, asked.until)
                .await;
            let gone = match gone {
                Ok(gone) => gone,
                Err(problem) => {
                    warn!("{by} could not delete all lines about {name}: {problem}");
                    let text = "not all of them could be deleted; logbook's own log says why";
                    return answer(StatusCode::INTERNAL_SERVER_ERROR, text);
                }
            };
            deleted += gone;
            self.write_down(owner, name, by, gone, &asked).await;
        }
        json_answer(StatusCode::OK, &json!({ "deleted": deleted }))
    }

    /// Says who deleted lines, on standard error, and among the lines of the thing if any went.
    async fn write_down(&self, owner: &Owner, about: About, by: &str, gone: u64, asked: &Deletion) {
        let what = match gone {
            1 => "1 line".into(),
            _ => format!("{gone} lines"),
        };
        let was = if gone == 1 { "was" } else { "were" };
        let (from, to) = (shown(asked.since), shown(asked.until));
        let text = format!("{what} from {from} to {to} {was} deleted by {by}");
        eprintln!("{about}: {text}");
        if gone == 0 {
            return;
        }
        let time = now();
        let line = Line {
            time,
            // The time tells these lines apart.
            number: time,
            level: Some(Level::Warn),
            from: "logbook".into(),
            text,
            ..Line::default()
        };
        let lines = vec![(about, line)];
        match self.store.add_within(owner, lines, Allowance::NONE).await {
            Ok(added) => self.followers.hand_on(owner, added.lines),
            Err(problem) => eprintln!("warning: cannot write that down: {problem}"),
        }
    }

    /// Whether the caller may read about `name`.
    fn may_read(&self, caller: Option<&Name>, name: &str) -> bool {
        self.may(caller, READ, name)
    }

    fn may(&self, caller: Option<&Name>, action: &str, name: &str) -> bool {
        let (Some(guard), Some(caller)) = (&self.guard, caller) else {
            return true;
        };
        let Ok(resource) = name.parse() else {
            return false;
        };
        let ask = Ask {
            caller,
            action,
            resource: &resource,
            facts: &[],
        };
        guard.allow(&ask, None).is_ok()
    }

    /// What has lines, is asked for and may be read; since when; and whether some may not.
    async fn permitted(
        &self,
        owner: &Owner,
        caller: Option<&Name>,
        wanted: impl Fn(&str) -> bool,
    ) -> io::Result<(Vec<(About, Time)>, bool)> {
        let mut about = self.store.about(owner).await?;
        about.retain(|(name, _)| wanted(name));
        let all = about.len();
        about.retain(|(name, _)| self.may_read(caller, name));
        let left_out = about.len() < all;
        Ok((about, left_out))
    }

    /// The lines in the store that are asked for and may be read, what was asked with the things
    /// that are searched, and whether some may not be read.
    async fn found(
        &self,
        owner: &Owner,
        caller: Option<&Name>,
        mut asked: Asked,
    ) -> io::Result<(Asked, Found, bool)> {
        let (about, left_out) = self
            .permitted(owner, caller, |name| asked.takes(name))
            .await?;
        asked.query.about = about.into_iter().map(|(name, _)| name).collect();
        let found = self.store.search(owner, &asked.query).await?;
        Ok((asked, found, left_out))
    }

    async fn lines(
        &self,
        owner: &Owner,
        caller: Option<&Name>,
        parameters: &str,
    ) -> io::Result<Reply> {
        let asked = match Asked::read(parameters, now()) {
            Ok(asked) => asked,
            Err(problem) => return Ok(answer(StatusCode::BAD_REQUEST, &problem)),
        };
        let (_, found, left_out) = self.found(owner, caller, asked).await?;
        let lines = found.lines.iter().map(|(about, line)| shape(about, line));
        Ok(listed(lines, left_out, found.incomplete))
    }

    async fn about(&self, owner: &Owner, caller: Option<&Name>) -> io::Result<Reply> {
        let (about, left_out) = self.permitted(owner, caller, |_| true).await?;
        let lines = about
            .iter()
            .map(|(name, since)| json!({"about": name, "since": shown(*since)}));
        Ok(listed(lines, left_out, false))
    }

    /// What the owner used today, of what it may.
    async fn usage(&self, owner: &Owner, caller: Option<&Name>) -> io::Result<Reply> {
        let tenant = match owner {
            Owner::Tenant(name) => name.as_str(),
            Owner::Installation => "",
        };
        if !self.may_read(caller, &format!("logbook:{tenant}:usage")) {
            let text = "you may not see what was used";
            return Ok(answer(StatusCode::FORBIDDEN, text));
        }
        let limits = self.config.limits(owner);
        let usage = self.store.usage(owner, now()).await?;
        let told = json!({
            "used": usage.used,
            "allowance": limits.allowance,
            "disk": usage.disk,
            "size": limits.size,
            "dropped": {"allowance": usage.over_allowance, "things": usage.over_things},
        });
        Ok(json_answer(StatusCode::OK, &told))
    }

    fn metrics(&self) -> String {
        let mut text = Text::default();
        let name = "logbook_lines_total";
        text.head(name, "counter", "Lines that were sent, by result.");
        for (result, count) in [
            ("accepted", &self.accepted),
            ("not_allowed", &self.not_allowed),
            ("invalid", &self.invalid),
            ("over_allowance", &self.over_allowance),
            ("over_things", &self.over_things),
        ] {
            let count = count.load(Ordering::Relaxed);
            text.sample(name, &format!("result=\"{result}\""), count);
        }
        let name = "logbook_queries_total";
        text.head(name, "counter", "Requests to read lines.");
        text.sample(name, "", self.queries.load(Ordering::Relaxed));
        let name = "logbook_followers";
        text.head(name, "gauge", "Those who follow right now.");
        text.sample(name, "", self.followers.count() as u64);
        let name = "logbook_damaged_files_total";
        text.head(name, "counter", "Files that were damaged and set aside.");
        text.sample(name, "", self.store.damaged());
        if let Some(guard) = &self.guard {
            guard.metrics("logbook", &mut text);
        }
        text.finish()
    }
}

/// A line as the API gives it.
pub(crate) fn shape(about: &str, line: &Line) -> Value {
    let mut shown_line = Map::new();
    let mut put = |key: &str, value: Value| shown_line.insert(key.into(), value);
    put("time", shown(line.time).into());
    put("about", about.into());
    put("text", line.text.as_str().into());
    if let Some(level) = line.level {
        put("level", format!("{level:?}").to_lowercase().into());
    }
    for (key, value) in [
        ("call", &line.call),
        ("trace", &line.trace),
        ("event", &line.event),
    ] {
        if let Some(value) = value {
            put(key, value.as_str().into());
        }
    }
    if line.cut {
        put("cut", true.into());
    }
    put("from", line.from.as_str().into());
    Value::Object(shown_line)
}

/// One JSON object on each line of text.
fn listed(lines: impl Iterator<Item = Value>, left_out: bool, incomplete: bool) -> Reply {
    let body: String = lines.map(|line| format!("{line}\n")).collect();
    ndjson(Full::new(body.into()), left_out, incomplete)
}

fn ndjson<B>(body: B, left_out: bool, incomplete: bool) -> Response<B> {
    let mut reply = Response::new(body);
    let ndjson = HeaderValue::from_static("application/x-ndjson");
    reply.headers_mut().insert(CONTENT_TYPE, ndjson);
    for (header, there) in [
        ("logbook-left-out", left_out),
        ("logbook-incomplete", incomplete),
    ] {
        if there {
            let yes = HeaderValue::from_static("true");
            reply.headers_mut().insert(header, yes);
        }
    }
    reply
}

fn unreadable(problem: &io::Error) -> Reply {
    warn!("cannot read lines: {problem}");
    let text = "the lines cannot be read";
    answer(StatusCode::INTERNAL_SERVER_ERROR, text)
}

fn nothing() -> Reply {
    answer(StatusCode::NOT_FOUND, "there is nothing here")
}

fn allowed_only(method: &'static str) -> Reply {
    let answer = answer(StatusCode::METHOD_NOT_ALLOWED, "not this method");
    with(answer, ALLOW, method)
}
