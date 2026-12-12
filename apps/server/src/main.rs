//! Ballast user-level memory pressure protection for macOS.
#![forbid(unsafe_code)]

mod client;
mod daemon;
mod history;
mod platform;
mod protocol;
mod service;
mod storage;
mod telemetry;

use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

use anyhow::{Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use protocol::{Reply, Request};
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Monitor macOS memory pressure and supervise opted-in jobs",
    after_help = "Examples:\n  ballast service install\n  ballast check --peak 36GiB\n  ballast \
                  run --peak 36GiB -- ./model-test\n  ballast history --since 1h\n\nState: \
                  ~/.ballast   Config: ~/.ballast/config.yaml   Temporary refusal: exit 75"
)]
struct Cli {
    /// Emit machine-readable results for queries.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Policy {
    Observe,
    Terminate,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Show current memory pressure, budget and reservations.
    Status,
    /// Rank visible processes by physical footprint.
    Top {
        #[arg(short,long,default_value_t=10,value_parser=clap::value_parser!(u16).range(1..=100))]
        limit: u16,
    },
    /// Read recent events even when the daemon is offline.
    History {
        #[arg(long,default_value="1h",value_parser=duration)]
        since: u64,
    },
    /// Test admission without reserving capacity.
    Check {
        #[arg(long,value_parser=size)]
        peak: u64,
    },
    /// Reserve a peak and wait for a direct child. Defaults to observation only.
    #[command(visible_alias = "protect")]
    Run {
        #[arg(long,value_parser=size)]
        peak: u64,
        /// Termination also requires an exact configured executable.
        #[arg(long,value_enum,default_value_t=Policy::Observe)]
        on_pressure: Policy,
        /// Permit SIGKILL after five seconds of sustained critical pressure.
        #[arg(long)]
        allow_kill: bool,
        #[arg(required = true, last = true)]
        command: Vec<OsString>,
    },
    /// Forget an orphaned lease only after checking the task has stopped.
    Resolve {
        id: Uuid,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Validate and display the effective YAML configuration.
    Config,
    /// Manage the login agent.
    Service {
        #[command(subcommand)]
        action: service::Action,
    },
    /// Run the service in the foreground.
    Daemon,
}

fn quantity(value: &str, units: &[(&str, u64)]) -> Result<u64, String> {
    units
        .iter()
        .find_map(|(suffix, factor)| {
            let digits = value.strip_suffix(suffix)?;
            if digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            digits
                .parse::<u64>()
                .ok()?
                .checked_mul(*factor)
                .filter(|n| *n > 0)
        })
        .ok_or_else(|| "expected positive integer and supported unit".to_string())
}
fn size(value: &str) -> Result<u64, String> {
    quantity(value, &[("GiB", 1 << 30), ("MiB", 1 << 20)])
        .map_err(|_| "use a positive size such as 36GiB or 512MiB".into())
}
fn duration(value: &str) -> Result<u64, String> {
    quantity(value, &[("s", 1), ("m", 60), ("h", 3600), ("d", 86400)]).and_then(|n| {
        if n <= 604800 {
            Ok(n)
        } else {
            Err("maximum history is 7d".into())
        }
    })
}
fn gib(bytes: u64) -> String {
    format!("{:.2} GiB", bytes as f64 / 1073741824.)
}
fn json(value: &impl Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)?;
    Ok(())
}
fn display(reply: &Reply, check: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "Pressure  {:?}    Physical  {}    Events  {}    History  {}",
        reply.pressure,
        gib(reply.total),
        if reply.native_events {
            "Dispatch + polling"
        } else {
            "polling"
        },
        if reply.history_ok { "ok" } else { "degraded" }
    )?;
    writeln!(
        out,
        "Budget    {} available of {}    Admission  {}",
        gib(reply.available),
        gib(reply.budget),
        reply
            .reason
            .as_deref()
            .unwrap_or(if check { "allowed" } else { "open" })
    )?;
    for job in &reply.jobs {
        writeln!(
            out,
            "{}  PID {:>6}  peak {}  footprint {}  {}  {}",
            job.id,
            job.pid.unwrap_or_default(),
            gib(job.peak),
            gib(job.bytes),
            if job.confirmed { "live" } else { "unconfirmed" },
            if job.authorized {
                "terminate"
            } else {
                "observe"
            }
        )?;
    }
    Ok(())
}

async fn execute(cli: Cli) -> Result<i32> {
    let dir = storage::root().await?;
    match cli.command {
        Commands::Daemon => daemon::serve(&dir).await?,
        Commands::Run {
            peak,
            on_pressure,
            allow_kill,
            command,
        } => {
            return client::run(
                &dir,
                peak,
                matches!(on_pressure, Policy::Terminate),
                allow_kill,
                &command,
            )
            .await;
        }
        Commands::Top { limit } => {
            let rows =
                tokio::task::spawn_blocking(move || platform::top(usize::from(limit))).await??;
            if cli.json {
                json(&rows)?
            } else {
                let mut out = io::stdout().lock();
                writeln!(out, "    PID    FOOTPRINT  PROCESS")?;
                for row in rows {
                    writeln!(out, "{:>7} {:>12}  {}", row.pid, gib(row.bytes), row.name)?;
                }
            }
        }
        Commands::History { since } => {
            let events: Vec<_> = history::load(&dir)
                .await?
                .into_iter()
                .filter(|e| storage::now().saturating_sub(e.time) <= since)
                .collect();
            if cli.json {
                json(&events)?
            } else {
                let mut out = io::stdout().lock();
                if events.is_empty() {
                    writeln!(out, "No events in this interval.")?;
                }
                for event in events {
                    writeln!(
                        out,
                        "{}s ago  {:<15} {:?}  {}  swap {}  {}",
                        storage::now().saturating_sub(event.time),
                        event.kind,
                        event.pressure,
                        gib(event.bytes),
                        event.swap.map(gib).unwrap_or_default(),
                        event.job.map(|id| id.to_string()).unwrap_or_default()
                    )?;
                }
            }
        }
        Commands::Config => {
            let cfg = storage::config(&dir).await?;
            let budget = cfg.budget(platform::total()?)?;
            if cli.json {
                json(&cfg)?
            } else {
                writeln!(
                    io::stdout(),
                    "{}  (effective budget {})\n{}",
                    dir.join("config.yaml").display(),
                    gib(budget),
                    serde_saphyr::to_string(&cfg)?
                )?;
            }
        }
        Commands::Service { action } => {
            let state = service::manage(&dir, action).await?;
            if cli.json {
                json(&state)?
            } else {
                writeln!(io::stdout(), "{state}")?;
            }
        }
        Commands::Resolve { id, confirm } => {
            ensure!(confirm, "confirmation required");
            let reply = client::rpc(&dir, Request::Resolve { id }).await?;
            if let Some(reason) = reply.reason {
                anyhow::bail!("{reason}")
            }
            if cli.json {
                json(&id)?
            } else {
                writeln!(io::stdout(), "Resolved {id}")?;
            }
        }
        Commands::Check { .. } | Commands::Status => {
            let req = if let Commands::Check { peak } = cli.command {
                Request::Check { peak }
            } else {
                Request::Status
            };
            let check = matches!(req, Request::Check { .. });
            let reply = client::rpc(&dir, req).await?;
            if cli.json {
                json(&reply)?
            } else {
                display(&reply, check)?;
            }
            if check && reply.reason.is_some() {
                return Ok(75);
            }
        }
    }
    Ok(0)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = if std::env::args_os()
        .next()
        .is_some_and(|p| std::path::Path::new(&p).ends_with("ballastd"))
        && std::env::args_os().len() == 1
    {
        Cli {
            json: false,
            command: Commands::Daemon,
        }
    } else {
        Cli::parse()
    };
    let admission = matches!(cli.command, Commands::Check { .. } | Commands::Run { .. });
    let result = async {
        telemetry::init()?;
        execute(cli).await
    }
    .await;
    match result {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            let _ = writeln!(io::stderr(), "ballast: {error:#}");
            ExitCode::from(if admission { 75 } else { 1 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_should_reject_invalid_units_and_overflow() {
        for s in ["0MiB", "-1GiB", "1GB", "18446744073709551615GiB"] {
            assert!(size(s).is_err());
        }
        assert_eq!(size("36GiB"), Ok(36 << 30));
        assert!(duration("8d").is_err());
    }
}
