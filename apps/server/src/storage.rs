//! Single-user paths, atomic snapshots and bounded configuration.
use std::{
    env,
    io::ErrorKind,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use nix::{
    libc::{O_NOFOLLOW, O_NONBLOCK},
    unistd::Uid,
};
use serde::{Deserialize, Serialize};
use tokio::{
    fs::{self, OpenOptions},
    io::{AsyncReadExt, AsyncWriteExt},
};
use uuid::Uuid;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Config {
    #[serde(rename = "budgetMiB")]
    pub budget_mib: Option<u64>,
    pub allowed_executables: Vec<PathBuf>,
    pub notifications: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            budget_mib: None,
            allowed_executables: Vec::new(),
            notifications: true,
        }
    }
}

impl Config {
    pub fn budget(&self, total: u64) -> Result<u64> {
        let max = total / 8 * 5;
        let bytes = match self.budget_mib {
            Some(m) => m.checked_mul(1 << 20).context("budget overflow")?,
            None => max,
        };
        ensure!(
            (1..=max).contains(&bytes),
            "budgetMiB must be positive and at most {}",
            max >> 20
        );
        ensure!(
            self.allowed_executables.len() <= 64
                && self
                    .allowed_executables
                    .iter()
                    .all(|p| p.is_absolute() && p.as_os_str().len() <= 1024),
            "invalid allowedExecutables"
        );
        Ok(bytes)
    }
}

pub fn home() -> Result<PathBuf> {
    let path = PathBuf::from(env::var_os("HOME").context("HOME missing")?);
    ensure!(path.is_absolute(), "absolute HOME required");
    Ok(path)
}

pub async fn root() -> Result<PathBuf> {
    let dir = env::var_os("BALLAST_HOME")
        .map(PathBuf::from)
        .unwrap_or(home()?.join(".ballast"));
    ensure!(
        dir.is_absolute() && dir.join("agent.sock").as_os_str().len() < 104,
        "invalid or too long BALLAST_HOME"
    );
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    if let Err(e) = builder.create(&dir).await
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let meta = fs::symlink_metadata(&dir).await?;
    ensure!(
        meta.is_dir()
            && meta.uid() == Uid::effective().as_raw()
            && meta.permissions().mode() & 0o077 == 0,
        "state directory must be private (0700)"
    );
    Ok(dir)
}

pub async fn read(path: &Path, max: u64) -> Result<Option<Vec<u8>>> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
        .await
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = f.metadata().await?;
    ensure!(
        meta.is_file() && meta.uid() == Uid::effective().as_raw() && meta.mode() & 0o022 == 0,
        "insecure file"
    );
    let mut data = Vec::new();
    f.take(max + 1).read_to_end(&mut data).await?;
    ensure!(data.len() as u64 <= max, "file exceeds size limit");
    Ok(Some(data))
}

pub async fn config(dir: &Path) -> Result<Config> {
    let mut cfg = match read(&dir.join("config.yaml"), 65536).await? {
        Some(bytes) => serde_saphyr::from_str::<Config>(std::str::from_utf8(&bytes)?)
            .context("invalid config.yaml")?,
        None => Config::default(),
    };
    cfg.allowed_executables.sort();
    Ok(cfg)
}

pub async fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let temp = path.with_extension(Uuid::new_v4().to_string());
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)
        .await?;
    let result = async {
        file.write_all(data).await?;
        file.flush().await?;
        file.sync_all().await?;
        fs::rename(&temp, path).await
    }
    .await;
    if result.is_err() {
        let _ = fs::remove_file(temp).await;
    }
    Ok(result?)
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
