//! logbook: the logs of functions and components.

use std::io::{self, Write as _};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, UNIX_EPOCH};

use logbook::config::{self, Config};
use logbook::server::Server;
use logbook::store::{self, Owner, Query};
use telegraph::{process, warn};
use tokio::sync::oneshot;

const USAGE: &str = "usage:
  logbook run <config.yaml>
  logbook check <config.yaml>
  logbook read <folder> <tenant> [<text>]
  logbook read <folder> --installation [<text>]
  logbook --version | --help";

/// The most lines that `read` prints: the newest.
const MOST: usize = 1000;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["--version" | "-V"] => {
            println!("logbook {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["check", path] => load(path).map(|_| println!("ok")),
        ["run", path] => run(path),
        ["read", folder, of] => read(folder, of, None),
        ["read", folder, of, text] => read(folder, of, Some(text)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

fn load(path: &str) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    config::load(&text, &|name| std::env::var(name).ok())
        .map_err(|problems| format!("{path}:\n{problems}"))
}

fn run(path: &str) -> Result<(), String> {
    let config = load(path)?;
    let runtime = tokio::runtime::Runtime::new().map_err(|error| error.to_string())?;
    let result = runtime.block_on(serve(config));
    runtime.shutdown_background();
    result
}

async fn serve(config: Config) -> Result<(), String> {
    let server = Server::start(&config)
        .await
        .map_err(|error| format!("cannot start: {error}"))?;
    server
        .keep_own_lines()
        .map_err(|error| format!("cannot start: {error}"))?;
    server.report();
    // Installed before saying we are listening; until then a signal ends the process.
    let (mut hang_up, mut end) = process::signals().map_err(|error| error.to_string())?;
    let address = server.local_addr().map_err(|error| error.to_string())?;
    eprintln!("listening on {address}");
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(server.run_until(async {
        let _ = stopped.await;
    }));
    loop {
        tokio::select! {
            () = hang_up.asked() => warn!("a change of the config needs a restart"),
            () = end.asked() => break,
        }
    }
    eprintln!("stopping");
    let _ = stop.send(());
    let finish = async {
        let _ = server.await;
    };
    end.finish(finish, "cutting off requests that still run")
        .await;
    Ok(())
}

fn read(folder: &str, of: &str, text: Option<&str>) -> Result<(), String> {
    let folder = Path::new(folder);
    if !folder.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    let owner = match of {
        "--installation" => Owner::Installation,
        name => Owner::tenant(name).ok_or_else(|| format!("`{name}` cannot be a tenant"))?,
    };
    let failed = |problem: io::Error| problem.to_string();
    let about = store::about(folder, &owner).map_err(failed)?;
    let query = Query {
        about: about.into_iter().map(|(about, _)| about).collect(),
        until: u64::MAX,
        text: text.map(String::from),
        limit: MOST,
        ..Query::default()
    };
    let found = store::search(folder, &owner, &query).map_err(failed)?;
    let mut out = io::stdout().lock();
    for (about, line) in found.lines {
        let shown = telegraph::log::Line {
            about: &about,
            level: line.level,
            call: line.call.as_deref(),
            trace: line.trace.as_deref(),
            event: line.event.as_deref(),
        };
        let time = UNIX_EPOCH + Duration::from_nanos(line.time);
        // The reader may stop, as `head` does.
        if writeln!(out, "{}", shown.format(time, &line.text)).is_err() {
            break;
        }
    }
    if found.incomplete {
        eprintln!("warning: some lines are missing, as something is damaged");
    }
    Ok(())
}
