//! Private, size-bounded request/reply protocol.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use ballast_core::Pressure;
use nix::unistd::Uid;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use uuid::Uuid;

pub const DEADLINE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Status,
    Check { peak: u64 },
    Reserve { peak: u64, authorized: bool },
    Beat { token: Uuid, pid: i32 },
    Release { token: Uuid, outcome: Outcome },
    Resolve { id: Uuid },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Exited,
    Failed,
    Cancelled,
    Terminated,
    Killed,
    SpawnFailed,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub pressure: Pressure,
    pub total: u64,
    pub budget: u64,
    pub available: u64,
    pub jobs: Vec<Job>,
    pub native_events: bool,
    pub history_ok: bool,
    pub dropped_events: u64,
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<Uuid>,
    pub stop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<Uuid>,
    pub daemon_pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: Uuid,
    pub peak: u64,
    pub pid: Option<i32>,
    pub bytes: u64,
    pub authorized: bool,
    pub confirmed: bool,
}

pub fn verify(stream: &UnixStream) -> Result<()> {
    ensure!(
        stream.peer_cred()?.uid() == Uid::effective().as_raw(),
        "different user"
    );
    Ok(())
}

pub async fn receive<T: DeserializeOwned>(stream: &mut UnixStream, max: u32) -> Result<T> {
    let size = stream.read_u32().await?;
    ensure!(size > 0 && size <= max, "invalid frame length");
    let mut bytes = vec![0; size as usize];
    stream.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).context("invalid frame")
}

pub async fn send<T: Serialize>(stream: &mut UnixStream, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    stream.write_u32(u32::try_from(bytes.len())?).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}
