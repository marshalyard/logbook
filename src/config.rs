//! logbook's config file.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
pub use telegraph::config::Errors;
use telegraph::config::{address, duration, parse, size, Check, StationmasterFile};
use telegraph::guard::Settings;

use crate::store::Owner;

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub stationmaster: Option<Settings>,
    pub storage: PathBuf,
    /// How long lines are kept.
    pub age: Duration,
    /// The most that one tenant's lines take on disk.
    pub size: u64,
    /// The most bytes of text of one tenant in a day.
    pub allowance: u64,
    /// The most that everything takes on disk.
    pub total: u64,
    /// The most things with lines, of one tenant.
    pub things: usize,
    /// What some tenants have in place of `age`, `size` and `allowance`.
    pub tenants: BTreeMap<String, Limits>,
}

/// How long the lines of one tenant are kept, and how many there can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub age: Duration,
    pub size: u64,
    pub allowance: u64,
}

impl Config {
    pub fn limits(&self, owner: &Owner) -> Limits {
        let own = match owner {
            Owner::Tenant(name) => self.tenants.get(name.as_str()),
            Owner::Installation => None,
        };
        own.copied().unwrap_or(Limits {
            age: self.age,
            size: self.size,
            allowance: self.allowance,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    server: ServerFile,
    #[serde(default)]
    storage: StorageFile,
    #[serde(default)]
    limits: LimitsFile,
    #[serde(default)]
    tenants: BTreeMap<String, TenantFile>,
    stationmaster: Option<StationmasterFile>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerFile {
    listen: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageFile {
    path: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitsFile {
    age: Option<String>,
    tenant: Option<String>,
    allowance: Option<String>,
    total: Option<String>,
    things: Option<usize>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TenantFile {
    age: Option<String>,
    size: Option<String>,
    allowance: Option<String>,
}

pub fn load(text: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, Errors> {
    let file: File = parse(text)?;
    let mut check = Check::new(env);
    let everywhere = SocketAddr::from(([0, 0, 0, 0], 8030));
    let listen = check.value("server.listen", file.server.listen, everywhere, address);
    let asks = file.stationmaster.is_some();
    let stationmaster = check.stationmaster(file.stationmaster);
    if !asks && !listen.ip().is_loopback() {
        let problem = "is needed, as other machines can reach logbook. Without it, listen on \
                       127.0.0.1";
        check.fail("stationmaster", problem);
    }
    let storage = "/var/lib/logbook".into();
    let storage = check.value("storage.path", file.storage.path, storage, |text| {
        Ok(PathBuf::from(text))
    });
    let week = Duration::from_secs(7 * 24 * 60 * 60);
    let age = check.value("limits.age", file.limits.age, week, duration);
    let most = check.value("limits.tenant", file.limits.tenant, 1 << 30, size);
    let daily = file.limits.allowance;
    let allowance = check.value("limits.allowance", daily, 100 << 20, size);
    let total = check.value("limits.total", file.limits.total, 5 << 30, size);
    let things = file.limits.things.unwrap_or(1000);
    let mut tenants = BTreeMap::new();
    for (name, own) in file.tenants {
        let at = format!("tenants.{name}");
        if Owner::tenant(&name).is_none() {
            check.fail(&at, "is not a name of a tenant");
        }
        let limits = Limits {
            age: check.value(&format!("{at}.age"), own.age, age, duration),
            size: check.value(&format!("{at}.size"), own.size, most, size),
            allowance: check.value(&format!("{at}.allowance"), own.allowance, allowance, size),
        };
        tenants.insert(name, limits);
    }
    check.finish(Config {
        listen,
        stationmaster,
        storage,
        age,
        size: most,
        allowance,
        total,
        things,
        tenants,
    })
}
