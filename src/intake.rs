//! Lines as components send them, in OpenTelemetry's JSON for logs, and who may write about what.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;
use telegraph::identity::Name;

use crate::store::{About, Level, Line, Owner, Time};

/// How far a sender's clock may be ahead.
const AHEAD: Duration = Duration::from_secs(10 * 60);

/// What came in one request.
#[derive(Default)]
pub struct Batch {
    pub lines: HashMap<Owner, Vec<(About, Line)>>,
    /// Lines about what the sender does not own.
    pub not_allowed: u64,
    /// Records that are not lines of a component.
    pub invalid: u64,
}

/// Whether the component that signs as `sender` may write about `about`: itself, and the things
/// that it owns.
pub fn may_write(sender: &Name, about: &Name) -> bool {
    if sender == about {
        return true;
    }
    let Some(own) = sender.as_str().strip_prefix("stationmaster::component/") else {
        return false;
    };
    // Several of one component are told apart by what follows its name, as in `pointsman-2`.
    let owner = about.component();
    let is_owner = own == owner
        || own
            .strip_prefix(owner)
            .is_some_and(|rest| rest.starts_with('-'));
    is_owner && (owner != "roundhouse" || about.kind() == "function")
}

/// Reads a request from `sender`, which is not known without stationmaster. `now` is when it
/// arrived, and `age` how long lines are kept. `None` if it is not such a request.
pub fn read(body: &[u8], sender: Option<&Name>, now: Time, age: Duration) -> Option<Batch> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let mut batch = Batch::default();
    for resource in body.get("resourceLogs")?.as_array()? {
        let described = &resource["resource"];
        let run = attribute(described, "logbook.run").and_then(|run| run_of(run.as_str()?));
        let service = attribute(described, "service.name").and_then(Value::as_str);
        let from = sender.map(|name| name.as_str().rsplit('/').next().unwrap_or(""));
        let from = from.or(service).unwrap_or("");
        for scope in resource["scopeLogs"].as_array()? {
            for record in scope["logRecords"].as_array()? {
                let Some((about, mut line)) = run.and_then(|run| line(record, run)) else {
                    batch.invalid += 1;
                    continue;
                };
                let Ok(name) = about.parse::<Name>() else {
                    batch.not_allowed += 1;
                    continue;
                };
                let owner = match name.tenant() {
                    "" => Some(Owner::Installation),
                    tenant => Owner::tenant(tenant),
                };
                let allowed = sender.is_none_or(|sender| may_write(sender, &name));
                let (Some(owner), true) = (owner, allowed) else {
                    batch.not_allowed += 1;
                    continue;
                };
                line.from = from.into();
                let ahead = now.saturating_add(nanos(AHEAD));
                if line.time > ahead || line.time < now.saturating_sub(nanos(age)) {
                    line.time = now;
                }
                batch.lines.entry(owner).or_default().push((about, line));
            }
        }
    }
    Some(batch)
}

fn line(record: &Value, run: [u8; 16]) -> Option<(About, Line)> {
    let text = |key| attribute(record, key).and_then(Value::as_str);
    let about = text("logbook.about")?.to_string();
    let number = attribute(record, "logbook.number")?
        .as_str()?
        .parse()
        .ok()?;
    let level = match record["severityNumber"].as_u64() {
        Some(1..=4) => Some(Level::Trace),
        Some(5..=8) => Some(Level::Debug),
        Some(9..=12) => Some(Level::Info),
        Some(13..=16) => Some(Level::Warn),
        Some(17..=24) => Some(Level::Error),
        _ => None,
    };
    let line = Line {
        time: record["timeUnixNano"].as_str()?.parse().ok()?,
        number,
        run,
        level,
        cut: attribute(record, "logbook.cut").and_then(Value::as_bool) == Some(true),
        from: String::new(),
        call: text("logbook.call").map(String::from),
        trace: record["traceId"].as_str().map(String::from),
        event: text("logbook.event").map(String::from),
        text: record["body"]["stringValue"].as_str()?.into(),
    };
    Some((about, line))
}

/// The value of an attribute, whatever its type.
fn attribute<'a>(of: &'a Value, key: &str) -> Option<&'a Value> {
    let attributes = of["attributes"].as_array()?;
    let found = attributes.iter().find(|one| one["key"] == key)?;
    found["value"].as_object()?.values().next()
}

fn run_of(hex: &str) -> Option<[u8; 16]> {
    let digits = hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    let number = u128::from_str_radix(digits.then_some(hex)?, 16).ok()?;
    Some(number.to_be_bytes())
}

fn nanos(duration: Duration) -> Time {
    Time::try_from(duration.as_nanos()).unwrap_or(Time::MAX)
}
