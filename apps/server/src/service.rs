//! Per-user launchd management.
use std::{env, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use nix::unistd::Uid;
use tokio::{
    fs,
    process::Command,
    time::{sleep, timeout},
};

use crate::{client::rpc, protocol::Request, storage};

const LABEL: &str = "com.cellis.ballast";

#[derive(Debug, Subcommand)]
pub enum Action {
    /// Install the current binary as a login agent and start it.
    Install,
    /// Start an installed login agent.
    Start,
    /// Stop the agent without deleting its files.
    Stop,
    /// Reload the agent and configuration.
    Restart,
    /// Check whether launchd has loaded the service.
    Status,
    /// Stop and remove the agent, retaining state and the CLI.
    Uninstall,
}

async fn launch(args: &[&str]) -> Result<bool> {
    let out = timeout(
        Duration::from_secs(8),
        Command::new("/bin/launchctl")
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    if !out.status.success() && args.first() != Some(&"print") {
        anyhow::bail!("launchctl failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(out.status.success())
}

pub async fn manage(dir: &Path, action: Action) -> Result<&'static str> {
    ensure!(
        env::var_os("BALLAST_HOME").is_none(),
        "custom state directory requires foreground daemon"
    );
    let domain = format!("gui/{}", Uid::effective());
    let service = format!("{domain}/{LABEL}");
    let agents = storage::home()?.join("Library/LaunchAgents");
    let path = agents.join(format!("{LABEL}.plist"));
    let plist = path.to_str().context("invalid LaunchAgent path")?;
    let loaded = launch(&["print", &service]).await?;
    let old = rpc(dir, Request::Status).await.ok().map(|s| s.daemon_pid);
    if matches!(action, Action::Status) {
        return Ok(if loaded { "loaded" } else { "unloaded" });
    }
    if matches!(action, Action::Install | Action::Restart | Action::Start) {
        ensure!(
            loaded || old.is_none(),
            "another foreground daemon is running"
        );
        storage::config(dir)
            .await?
            .budget(crate::platform::total()?)?;
    }
    if matches!(action, Action::Install) {
        fs::create_dir_all(agents).await?;
        let exe = fs::canonicalize(env::current_exe()?).await?;
        let bin = exe
            .to_str()
            .context("invalid executable path")?
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{LABEL}</string>
<key>ProgramArguments</key><array><string>{bin}</string><string>daemon</string></array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><true/>
<key>ThrottleInterval</key><integer>10</integer>
</dict></plist>
"#
        );
        storage::atomic(&path, xml.as_bytes()).await?;
    }
    if loaded && !matches!(action, Action::Start) {
        launch(&["bootout", &service]).await?;
        for _ in 0..30 {
            if !fs::try_exists(dir.join("agent.sock")).await? {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        ensure!(
            rpc(dir, Request::Status).await.is_err(),
            "old service still running"
        );
    }
    if matches!(action, Action::Stop) {
        return Ok("stopped");
    }
    if matches!(action, Action::Uninstall) {
        if fs::try_exists(&path).await? {
            fs::remove_file(path).await?;
        }
        return Ok("uninstalled");
    }
    if !loaded || !matches!(action, Action::Start) {
        ensure!(
            fs::try_exists(&path).await?,
            "run ballast service install first"
        );
        launch(&["bootstrap", &domain, plist]).await?;
    }
    for _ in 0..40 {
        if let Ok(reply) = rpc(dir, Request::Status).await
            && (matches!(action, Action::Start) || Some(reply.daemon_pid) != old)
        {
            return Ok("running");
        }
        sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!("agent did not become ready; check ballast config and launchctl print {service}")
}
