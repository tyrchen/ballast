//! Real Unix socket with private state and small, disposable processes.
use std::{
    os::unix::fs::PermissionsExt,
    process::{Output, Stdio},
    time::Duration,
};

use anyhow::{Result, ensure};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use serde_json::Value;
use tempfile::TempDir;
use tokio::{
    fs,
    process::{Child, Command},
    time::{sleep, timeout},
};

fn cli(root: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ballast"));
    command.env("BALLAST_HOME", root.path()).kill_on_drop(true);
    command
}

async fn request(root: &TempDir, args: &[&str]) -> Result<Output> {
    Ok(timeout(Duration::from_secs(6), cli(root).args(args).output()).await??)
}

async fn start(root: &TempDir) -> Result<Child> {
    let mut daemon = cli(root).arg("daemon").stdout(Stdio::null()).spawn()?;
    for _ in 0..100 {
        ensure!(daemon.try_wait()?.is_none(), "unexpected daemon exit");
        if request(root, &["status"]).await?.status.success() {
            return Ok(daemon);
        }
        sleep(Duration::from_millis(30)).await;
    }
    anyhow::bail!("daemon startup timeout")
}

async fn status(root: &TempDir) -> Result<Value> {
    let output = request(root, &["--json", "status"]).await?;
    ensure!(output.status.success(), "status failed");
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[tokio::test]
async fn test_should_reserve_once_and_propagate_exit_status() -> Result<()> {
    let root = TempDir::new()?;
    fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).await?;
    fs::write(
        root.path().join("config.yaml"),
        "budgetMiB: 64\nnotifications: false\n",
    )
    .await?;
    let mut daemon = start(&root).await?;
    let args = ["run", "--peak", "48MiB", "--", "/bin/sleep", "1"];
    let (a, b) = tokio::try_join!(request(&root, &args), request(&root, &args))?;
    let mut codes = [a.status.code(), b.status.code()];
    codes.sort();
    assert_eq!(codes, [Some(0), Some(75)]);
    assert_eq!(status(&root).await?["available"], 64 << 20);
    let fail = request(&root, &["run", "--peak", "1MiB", "--", "/usr/bin/false"]).await?;
    assert_eq!(fail.status.code(), Some(1));
    let missing = request(&root, &["run", "--peak", "1MiB", "--", "/does/not/exist"]).await?;
    assert!(!missing.status.success());
    assert_eq!(status(&root).await?["available"], 64 << 20);
    let large = request(&root, &["check", "--peak", "65MiB"]).await?;
    assert_eq!(large.status.code(), Some(75));
    let history = request(&root, &["history", "--since", "1h", "--json"]).await?;
    let text = String::from_utf8(history.stdout)?;
    assert!(text.contains("reserved") && !text.contains("token") && !text.contains("/bin/sleep"));
    daemon.kill().await?;
    Ok(())
}

#[tokio::test]
async fn test_should_recover_lease_across_daemon_restart() -> Result<()> {
    let root = TempDir::new()?;
    fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).await?;
    let mut agent = start(&root).await?;
    let mut job = cli(&root)
        .args(["run", "--peak", "1GiB", "--", "/bin/sleep", "3"])
        .spawn()?;
    for _ in 0..40 {
        if status(&root).await?["jobs"][0]["pid"].is_number() {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let before = status(&root).await?;
    assert!(before["jobs"][0]["pid"].is_number());
    agent.kill().await?;
    let mut agent = start(&root).await?;
    let after = status(&root).await?;
    assert_eq!(before["jobs"][0]["id"], after["jobs"][0]["id"]);
    assert_eq!(before["available"], after["available"]);
    assert!(
        timeout(Duration::from_secs(6), job.wait())
            .await??
            .success()
    );
    assert_eq!(status(&root).await?["jobs"], serde_json::json!([]));
    agent.kill().await?;
    Ok(())
}

#[tokio::test]
async fn test_should_fail_closed_for_bad_config_offline_and_untrusted_tasks() -> Result<()> {
    let root = TempDir::new()?;
    fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).await?;
    let check = request(&root, &["check", "--peak", "1MiB"]).await?;
    assert_eq!(check.status.code(), Some(75));
    let config = root.path().join("config.yaml");
    for body in [
        "budgetMiB: 0",
        "unrecognized: true",
        "allowedExecutables: [relative]",
    ] {
        fs::write(&config, body).await?;
        assert!(!request(&root, &["config"]).await?.status.success());
    }
    fs::write(&config, "allowedExecutables: [/bin/sh]").await?;
    let mut daemon = start(&root).await?;
    let output = request(
        &root,
        &[
            "run",
            "--peak",
            "1MiB",
            "--on-pressure",
            "terminate",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ],
    )
    .await?;
    assert!(!output.status.success());
    assert_eq!(status(&root).await?["jobs"], serde_json::json!([]));
    daemon.kill().await?;
    Ok(())
}

#[tokio::test]
async fn test_should_reject_stale_resolve_and_forward_cancellation() -> Result<()> {
    let root = TempDir::new()?;
    fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).await?;
    let mut daemon = start(&root).await?;
    let mut job = cli(&root)
        .args(["run", "--peak", "32MiB", "--", "/bin/sleep", "10"])
        .spawn()?;
    let mut state = status(&root).await?;
    for _ in 0..50 {
        if state["jobs"][0]["pid"].is_number() {
            break;
        }
        sleep(Duration::from_millis(20)).await;
        state = status(&root).await?;
    }
    let id = state["jobs"][0]["id"].as_str().unwrap();
    assert!(
        !request(&root, &["resolve", id, "--confirm"])
            .await?
            .status
            .success()
    );
    let pid = i32::try_from(job.id().unwrap())?;
    kill(Pid::from_raw(pid), Signal::SIGTERM)?;
    assert_eq!(
        timeout(Duration::from_secs(4), job.wait()).await??.code(),
        Some(143)
    );
    assert_eq!(status(&root).await?["jobs"], serde_json::json!([]));
    daemon.kill().await?;
    Ok(())
}

#[tokio::test]
async fn test_should_preserve_non_socket_and_report_corrupt_history() -> Result<()> {
    let root = TempDir::new()?;
    fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).await?;
    let socket = root.path().join("agent.sock");
    fs::write(&socket, "important").await?;
    assert!(!request(&root, &["daemon"]).await?.status.success());
    assert_eq!(fs::read_to_string(&socket).await?, "important");
    fs::remove_file(&socket).await?;
    fs::write(root.path().join("history.json"), "[").await?;
    let mut daemon = start(&root).await?;
    for _ in 0..30 {
        if status(&root).await?["historyOk"] == false {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(status(&root).await?["historyOk"], false);
    daemon.kill().await?;
    Ok(())
}
