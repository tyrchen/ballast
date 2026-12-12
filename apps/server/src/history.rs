//! Bounded in-memory timeline with asynchronous local persistence.
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, ensure};
use ballast_core::Pressure;
use serde::{Deserialize, Serialize};
use tokio::{process::Command, sync::mpsc, time::timeout};
use tracing::warn;
use uuid::Uuid;

use crate::{
    platform,
    storage::{atomic, now, read},
};

const MAX: u64 = 32 << 20;
const WEEK: u64 = 7 * 86400;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub time: u64,
    pub kind: String,
    pub pressure: Pressure,
    pub job: Option<Uuid>,
    pub bytes: u64,
    pub swap: Option<u64>,
}

impl Event {
    pub fn new(kind: &str, pressure: Pressure, job: Option<Uuid>, bytes: u64) -> Self {
        Self {
            time: now(),
            kind: kind.to_owned(),
            pressure,
            job,
            bytes,
            swap: platform::swap(),
        }
    }
}

pub async fn load(dir: &Path) -> Result<VecDeque<Event>> {
    let entries = match read(&dir.join("history.json"), MAX).await? {
        Some(data) => serde_json::from_slice::<VecDeque<Event>>(&data)?,
        None => VecDeque::new(),
    };
    Ok(entries)
}

#[derive(Debug)]
pub struct History {
    tx: mpsc::Sender<(Event, bool)>,
    healthy: Arc<AtomicBool>,
    notifications: bool,
    dropped: AtomicU64,
    worker: tokio::task::JoinHandle<()>,
}

impl History {
    pub fn start(dir: PathBuf, notifications: bool) -> Self {
        let (tx, mut rx) = mpsc::channel::<(Event, bool)>(256);
        let healthy = Arc::new(AtomicBool::new(true));
        let flag = healthy.clone();
        let worker = tokio::spawn(async move {
            let mut entries = match load(&dir).await {
                Ok(rows) => rows,
                Err(error) => {
                    warn!(%error,"history unavailable");
                    flag.store(false, Ordering::Relaxed);
                    return;
                }
            };
            let mut samples = VecDeque::with_capacity(121);
            let mut batch = Vec::with_capacity(256);
            while rx.recv_many(&mut batch, 256).await > 0 {
                let cutoff = now().saturating_sub(WEEK);
                let mut dirty = entries.front().is_some_and(|e| e.time <= cutoff);
                for (event, notify) in batch.drain(..) {
                    if event.kind == "sample" {
                        samples.push_back(event);
                        while samples.len() > 120
                            || samples
                                .front()
                                .is_some_and(|s| now().saturating_sub(s.time) > 120)
                        {
                            samples.pop_front();
                        }
                    } else {
                        if notify {
                            entries.extend(samples.drain(..));
                        }
                        entries.push_back(event);
                        dirty = true;
                    }
                }
                if !dirty {
                    continue;
                }
                entries.make_contiguous().sort_by_key(|e| e.time);
                entries.retain(|e| e.time > cutoff);
                while entries.len() > 8192 {
                    entries.pop_front();
                }
                let save = async {
                    let data = serde_json::to_vec(&entries)?;
                    ensure!(data.len() <= MAX as usize, "history full");
                    atomic(&dir.join("history.json"), &data).await
                };
                if !matches!(timeout(Duration::from_secs(3), save).await, Ok(Ok(()))) {
                    flag.store(false, Ordering::Relaxed);
                    warn!("cannot persist history");
                }
                // Coalesce bursts without delaying the first event or pressure decisions.
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        Self {
            tx,
            healthy,
            notifications,
            dropped: AtomicU64::new(0),
            worker,
        }
    }

    pub fn record(&self, event: Event, notify: bool) {
        if notify && self.notifications {
            tokio::spawn(async {
                let message = r#"display notification "Memory pressure is elevated. Run ballast status." with title "Ballast""#;
                let mut command = Command::new("/usr/bin/osascript");
                command.args(["-e", message]).kill_on_drop(true);
                let result = timeout(Duration::from_secs(3), command.output()).await;
                if !matches!(result,Ok(Ok(ref out)) if out.status.success()) {
                    warn!("notification unavailable");
                }
            });
        }
        if self.tx.try_send((event, notify)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            self.healthy.store(false, Ordering::Relaxed);
        }
    }
    pub async fn finish(self) -> Result<()> {
        drop(self.tx);
        timeout(Duration::from_secs(4), self.worker).await??;
        Ok(())
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Relaxed) && !self.tx.is_closed()
    }
}
