//! logbook's config file.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
pub use telegraph::config::Errors;
use telegraph::config::{address, duration, parse, size, Check, StationmasterFile};
use telegraph::guard::Settings;

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub stationmaster: Option<Settings>,
    pub storage: PathBuf,
    /// How long lines are kept.
    pub age: Duration,
    /// The most that one tenant's lines take on disk.
    pub size: u64,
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
    let size = check.value("limits.tenant", file.limits.tenant, 1 << 30, size);
    check.finish(Config {
        listen,
        stationmaster,
        storage,
        age,
        size,
    })
}
