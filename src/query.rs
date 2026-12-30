//! What an address asks for, and times as people write them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use telegraph::config::duration;

use crate::store::{Level, Query, Time};

/// The most lines in one answer, and how many when nothing is said.
const MOST: usize = 1000;
const USUAL: usize = 200;
/// How far back, when nothing is said.
const SINCE: Duration = Duration::from_secs(60 * 60);
const SECOND: Time = 1_000_000_000;

/// Which lines to delete: those about one thing between two times. All of it has to be said, as
/// nothing brings them back.
pub struct Deletion {
    /// The name of the thing, whole or what follows the tenant.
    pub about: String,
    pub since: Time,
    pub until: Time,
}

impl Deletion {
    /// Reads what follows the `?`, or says what is wrong with it.
    pub fn read(parameters: &str, now: Time) -> Result<Self, String> {
        let mut said: Vec<&str> = parameters
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| pair.split_once('=').map_or(pair, |(name, _)| name))
            .collect();
        said.sort_unstable();
        if said != ["about", "since", "until"] {
            return Err("say `about`, `since` and `until`, once each, and nothing else".into());
        }
        let asked = Asked::read(parameters, now)?;
        let about = asked.about.unwrap_or_default();
        if about.contains('*') {
            return Err("lines are deleted about one thing, so `about` has no `*`".into());
        }
        Ok(Self {
            about,
            since: asked.query.since,
            until: asked.query.until,
        })
    }

    /// Whether the thing called `name` is the one that is meant.
    pub fn takes(&self, name: &str) -> bool {
        let short = name.splitn(3, ':').last().unwrap_or(name);
        self.about == name || self.about == short
    }
}

/// Which things, and what of their lines.
pub struct Asked {
    /// The name of one thing, or the start of names before a `*`.
    pub about: Option<String>,
    pub query: Query,
    /// Whether to go on with the lines that come.
    pub follow: bool,
}

impl Asked {
    /// Reads what follows the `?`, or says what is wrong with it.
    pub fn read(parameters: &str, now: Time) -> Result<Self, String> {
        let mut about = None;
        let mut follow = false;
        let since = now.saturating_sub(Time::try_from(SINCE.as_nanos()).unwrap_or(0));
        let mut query = Query {
            since,
            until: Time::MAX,
            limit: USUAL,
            ..Query::default()
        };
        for pair in parameters.split('&').filter(|pair| !pair.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = decode(value).ok_or_else(|| format!("`{name}` is not encoded rightly"))?;
            let wrong = |what: &str| format!("`{value}` is not {what}");
            let time = || {
                time(&value, now).ok_or_else(|| wrong("a time such as 1h or 2026-12-30T15:04:05Z"))
            };
            match name {
                "follow" => follow = true,
                "about" => about = Some(value.clone()),
                "since" => query.since = time()?,
                "until" => query.until = time()?,
                "text" => query.text = Some(value.clone()),
                "level" => query.level = Some(level(&value).ok_or_else(|| wrong("a level"))?),
                "call" => query.call = Some(value.clone()),
                "trace" => query.trace = Some(value.clone()),
                "event" => query.event = Some(value.clone()),
                "limit" => {
                    let limit = value
                        .parse()
                        .ok()
                        .filter(|limit| (1..=MOST).contains(limit));
                    query.limit = limit.ok_or_else(|| wrong("a number from 1 to 1000"))?;
                }
                _ => return Err(format!("there is no parameter `{name}`")),
            }
        }
        if follow && query.until != Time::MAX {
            return Err("`until` cannot be followed".into());
        }
        Ok(Self {
            about,
            query,
            follow,
        })
    }

    /// Whether the thing called `name` is asked for: by its whole name, or by what follows the
    /// component and the tenant.
    pub fn takes(&self, name: &str) -> bool {
        let Some(wanted) = &self.about else {
            return true;
        };
        let short = name.splitn(3, ':').last().unwrap_or(name);
        [name, short]
            .iter()
            .any(|name| match wanted.strip_suffix('*') {
                Some(start) => name.starts_with(start),
                None => *name == wanted,
            })
    }
}

fn level(name: &str) -> Option<Level> {
    [
        ("trace", Level::Trace),
        ("debug", Level::Debug),
        ("info", Level::Info),
        ("warn", Level::Warn),
        ("error", Level::Error),
    ]
    .iter()
    .find_map(|&(is, level)| (is == name).then_some(level))
}

fn decode(value: &str) -> Option<String> {
    let mut parts = value.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        let digits = part.get(..2)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        bytes.push(u8::from_str_radix(digits, 16).ok()?);
        bytes.extend(part[2..].bytes());
    }
    String::from_utf8(bytes).ok()
}

/// A time that was so long ago, such as `10m`, or one in UTC, such as `2026-12-30T15:04:05.123Z`.
fn time(text: &str, now: Time) -> Option<Time> {
    if let Ok(ago) = duration(text) {
        return Some(now.saturating_sub(Time::try_from(ago.as_nanos()).ok()?));
    }
    let (date, clock) = text.strip_suffix('Z')?.split_once('T')?;
    let numbers = |text: &str, by: char| -> Option<[u64; 3]> {
        let mut parts = text.split(by).map(|part| part.parse::<u64>().ok());
        let three = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(three)
    };
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let [year, month, day] = numbers(date, '-')?;
    let [hour, minute, second] = numbers(clock, ':')?;
    let within = (1970..=2500).contains(&year)
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second < 61
        && fraction.len() <= 9
        && fraction.bytes().all(|b| b.is_ascii_digit());
    if !within {
        return None;
    }
    let nanos: Time = format!("{fraction:0<9}").parse().ok()?;
    let seconds = days(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
    Some(seconds * SECOND + nanos)
}

/// The days from 1970-01-01, by Howard Hinnant's `days_from_civil`.
fn days(year: u64, month: u64, day: u64) -> u64 {
    let year = if month <= 2 { year - 1 } else { year };
    let (era, of_era) = (year / 400, year % 400);
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let of_year = (153 * shifted + 2) / 5 + day - 1;
    let of_era = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + of_era - 719_468
}

/// `2026-12-30T15:04:05.123Z`.
pub fn shown(time: Time) -> String {
    // A line for the log starts with its time.
    let time = UNIX_EPOCH + Duration::from_nanos(time);
    let mut line = telegraph::log::Line::about("").format(time, "");
    line.truncate("2026-12-30T15:04:05.123Z".len());
    line
}

pub fn now() -> Time {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        Time::try_from(since.as_nanos()).unwrap_or(Time::MAX)
    })
}
