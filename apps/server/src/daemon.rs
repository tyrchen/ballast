//! Single owner of the durable reservation ledger and pressure episode.
use std::{
    collections::HashMap,
    env,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, ensure};
use ballast_core::{Episode, Pressure};
use nix::{errno::Errno, libc::O_NOFOLLOW, sys::signal::kill, unistd::Pid};
use serde::{Deserialize, Serialize};
use tokio::{
    fs::{self, OpenOptions},
    io::AsyncReadExt,
    net::{UnixListener, UnixStream},
    process::Command,
    signal::unix::{SignalKind, signal},
    task::JoinSet,
    time::{MissedTickBehavior, interval, timeout},
};
use tracing::warn;
use uuid::Uuid;

use crate::{
    history::{Event, History},
    platform,
    protocol::{self, DEADLINE, Job, Reply, Request},
    storage,
};

const MAX_JOBS: usize = 64;
const FRESH: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lease {
    token: Uuid,
    job: Job,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ledger {
    boot: String,
    leases: Vec<Lease>,
    intervened: bool,
    #[serde(default)]
    cooling: bool,
}

struct Agent {
    path: PathBuf,
    ledger: Ledger,
    beats: HashMap<Uuid, Instant>,
    total: u64,
    budget: u64,
    history: History,
    episode: Episode,
    pressure: Pressure,
    native: bool,
    start: Instant,
    last: SystemTime,
    normal_since: Option<Instant>,
    generation: Uuid,
    frozen: bool,
}

impl Agent {
    async fn open(dir: &Path) -> Result<Self> {
        let cfg = storage::config(dir).await?;
        let total = platform::total()?;
        let budget = cfg.budget(total)?;
        let boot = platform::kernel("kern.bootsessionuuid")?;
        Uuid::parse_str(boot.trim_end_matches(char::from(0)))?;
        let path = dir.join("ledger.json");
        let mut ledger = match storage::read(&path, 128 * 1024).await? {
            Some(data) => serde_json::from_slice::<Ledger>(&data)?,
            None => Ledger {
                boot: boot.clone(),
                leases: vec![],
                intervened: false,
                cooling: false,
            },
        };
        if ledger.boot != boot {
            ledger = Ledger {
                boot,
                leases: vec![],
                intervened: false,
                cooling: false,
            };
        }
        ensure!(ledger.leases.len() <= MAX_JOBS, "invalid ledger");
        for lease in &mut ledger.leases {
            lease.job.confirmed = false;
        }
        let mut episode = Episode::default();
        if ledger.intervened || ledger.cooling {
            episode.sample(Duration::ZERO, Pressure::Unknown);
        }
        let history = History::start(dir.to_path_buf(), cfg.notifications);
        Ok(Self {
            path,
            ledger,
            beats: HashMap::new(),
            total,
            budget,
            history,
            episode,
            pressure: Pressure::Unknown,
            native: false,
            start: Instant::now(),
            last: SystemTime::now(),
            normal_since: None,
            generation: Uuid::new_v4(),
            frozen: false,
        })
    }

    async fn commit(&mut self, next: Ledger) -> Result<()> {
        let bytes = serde_json::to_vec(&next)?;
        ensure!(!self.frozen, "ledger frozen; restart service");
        match timeout(DEADLINE, storage::atomic(&self.path, &bytes)).await {
            Ok(result) => result?,
            Err(_) => {
                self.frozen = true;
                anyhow::bail!("ledger timeout; restart service")
            }
        }
        self.ledger = next;
        Ok(())
    }

    async fn sample(&mut self, tick: bool) -> Result<()> {
        let gap = self.last.elapsed().map_or(true, |d| d.as_secs() > 8);
        self.last = SystemTime::now();
        if gap {
            self.episode.sample(self.start.elapsed(), Pressure::Unknown);
            self.normal_since = None;
            self.beats.clear();
        }
        let next = platform::pressure();
        if gap || next != self.pressure {
            self.generation = Uuid::new_v4();
        }
        let notify = self.episode.sample(self.start.elapsed(), next);
        if next == Pressure::Normal {
            self.normal_since.get_or_insert_with(Instant::now);
        } else {
            self.normal_since = None;
        }
        if next != self.pressure || notify || tick {
            let kind = if notify {
                "alert"
            } else if next != self.pressure {
                "pressure"
            } else {
                "sample"
            };
            self.history.record(Event::new(kind, next, None, 0), notify);
            if notify {
                for lease in &self.ledger.leases {
                    self.history.record(
                        Event::new(
                            "footprint",
                            next,
                            Some(lease.job.id),
                            lease
                                .job
                                .pid
                                .and_then(platform::footprint)
                                .unwrap_or_default(),
                        ),
                        false,
                    );
                }
            }
        }
        self.pressure = next;
        for lease in &mut self.ledger.leases {
            let job = &mut lease.job;
            job.confirmed = self
                .beats
                .get(&lease.token)
                .is_some_and(|at| at.elapsed() < FRESH);
            job.bytes = job.pid.and_then(platform::footprint).unwrap_or_default();
        }

        let recovered = self
            .normal_since
            .is_some_and(|t| t.elapsed().as_secs() >= 30);
        let cooling = gap || next != Pressure::Normal || (self.ledger.cooling && !recovered);
        if !self.frozen && (cooling != self.ledger.cooling || (self.ledger.intervened && recovered))
        {
            let mut ledger = self.ledger.clone();
            ledger.cooling = cooling;
            if recovered {
                ledger.intervened = false;
            }
            self.commit(ledger).await?;
        }
        Ok(())
    }

    fn snapshot(&self, peak: u64) -> Reply {
        let jobs: Vec<_> = self.ledger.leases.iter().map(|l| l.job.clone()).collect();
        let available = jobs
            .iter()
            .fold(self.budget, |left, j| left.saturating_sub(j.peak));
        let missing = jobs.iter().any(|j| !j.confirmed);
        let reason = if self.frozen {
            Some("ledger frozen; restart service".into())
        } else if jobs.len() >= MAX_JOBS {
            Some("job limit reached".to_owned())
        } else {
            self.episode
                .check(peak, available, missing)
                .err()
                .map(|e| e.to_string())
        };
        Reply {
            daemon_pid: std::process::id(),
            jobs,
            available,
            budget: self.budget,
            total: self.total,
            pressure: self.pressure,
            native_events: self.native,
            history_ok: self.history.healthy(),
            dropped_events: self.history.dropped(),
            reason,
            ..Reply::default()
        }
    }

    async fn reserve(&mut self, peak: u64, authorized: bool) -> Result<Reply> {
        let mut reply = self.snapshot(peak);
        if reply.reason.is_some() {
            self.history
                .record(Event::new("refused", self.pressure, None, peak), false);
            return Ok(reply);
        }
        let token = Uuid::new_v4();
        let id = Uuid::new_v4();
        let mut next = self.ledger.clone();
        next.leases.push(Lease {
            token,
            job: Job {
                id,
                peak,
                authorized,
                pid: None,
                bytes: 0,
                confirmed: true,
            },
        });
        self.commit(next).await?;
        self.beats.insert(token, Instant::now());
        self.history
            .record(Event::new("reserved", self.pressure, Some(id), peak), false);
        reply.token = Some(token);
        Ok(reply)
    }

    async fn beat(&mut self, token: Uuid, pid: i32) -> Result<Reply> {
        ensure!(pid > 1, "invalid pid");
        let mut next = self.ledger.clone();
        let lease = next
            .leases
            .iter_mut()
            .find(|l| l.token == token)
            .context("unknown lease")?;
        ensure!(lease.job.pid.is_none_or(|p| p == pid), "pid changed");
        let first = lease.job.pid.is_none();
        lease.job.pid = Some(pid);
        lease.job.confirmed = true;
        lease.job.bytes = platform::footprint(pid).unwrap_or_default();
        if first {
            self.commit(next).await?;
        } else {
            self.ledger = next;
        }
        self.beats.insert(token, Instant::now());
        let mut reply = Reply {
            pressure: self.pressure,
            generation: Some(self.generation),
            ..Reply::default()
        };
        if !self.ledger.intervened && self.pressure == Pressure::Critical {
            let eligible: Vec<_> = self
                .ledger
                .leases
                .iter()
                .filter(|l| l.job.confirmed && l.job.authorized)
                .map(|l| (l.token, l.job.bytes))
                .collect();
            if eligible
                .iter()
                .max_by_key(|(_, b)| *b)
                .is_some_and(|(id, _)| *id == token)
                && self.episode.select(&eligible, self.total / 10) == Some(token)
            {
                let mut next = self.ledger.clone();
                next.intervened = true;
                self.commit(next).await?;
                reply.stop = true;
                if let Some(l) = self.ledger.leases.iter().find(|l| l.token == token) {
                    self.history.record(
                        Event::new("stopRequested", self.pressure, Some(l.job.id), l.job.bytes),
                        false,
                    );
                }
            }
        }
        Ok(reply)
    }

    async fn handle(&mut self, req: Request) -> Result<Reply> {
        self.sample(false).await?;
        match req {
            Request::Status => Ok(self.snapshot(1)),
            Request::Check { peak } => Ok(self.snapshot(peak)),
            Request::Reserve { peak, authorized } => self.reserve(peak, authorized).await,
            Request::Beat { token, pid } => self.beat(token, pid).await,
            Request::Release { token, outcome } => {
                self.remove(|l| l.token == token, &format!("{outcome:?}"))
                    .await
            }
            Request::Resolve { id } => {
                ensure!(
                    self.start.elapsed() > FRESH,
                    "wait for supervisors to reconnect"
                );
                self.remove(
                    |l| {
                        l.job.id == id
                            && !l.job.confirmed
                            && l.job.pid.is_none_or(|pid| {
                                pid > 1
                                    && matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH))
                            })
                    },
                    "resolved",
                )
                .await
            }
        }
    }

    async fn remove(&mut self, matches: impl Fn(&Lease) -> bool, kind: &str) -> Result<Reply> {
        let mut next = self.ledger.clone();
        let idx = next
            .leases
            .iter()
            .position(matches)
            .context("unknown or active reservation")?;
        let lease = next.leases.remove(idx);
        self.commit(next).await?;
        self.beats.remove(&lease.token);
        self.history.record(
            Event::new(kind, self.pressure, Some(lease.job.id), lease.job.bytes),
            false,
        );
        Ok(Reply::default())
    }
}

async fn native_events(tx: tokio::sync::watch::Sender<(bool, u64)>) -> Result<()> {
    let path = fs::canonicalize(env::current_exe()?)
        .await?
        .with_file_name("ballast-pressure");
    let mut helper = Command::new(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = helper.stdout.take().context("native event pipe missing")?;
    let mut count = 0_u64;
    while stdout.read_u8().await.is_ok() {
        count = count.wrapping_add(1);
        if tx.send((true, count)).is_err() {
            break;
        }
    }
    let _ = helper.wait().await;
    Ok(())
}

async fn incoming(mut stream: UnixStream) -> Result<(UnixStream, Request)> {
    protocol::verify(&stream)?;
    let request = timeout(DEADLINE, protocol::receive(&mut stream, 1024)).await??;
    Ok((stream, request))
}

pub async fn serve(dir: &Path) -> Result<()> {
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(dir.join("daemon.lock"))
        .await?
        .into_std()
        .await;
    lock.try_lock().context("daemon already running")?;
    let path = dir.join("agent.sock");
    if let Ok(meta) = fs::symlink_metadata(&path).await {
        ensure!(
            meta.file_type().is_socket(),
            "unexpected file at socket path"
        );
        fs::remove_file(&path).await?;
    }
    let mut agent = Agent::open(dir).await?;
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).await?;
    let (tx, mut rx) = tokio::sync::watch::channel((false, 0));
    let events = tx.clone();
    let native = tokio::spawn(async move {
        if let Err(error) = native_events(events).await {
            warn!(%error,"using pressure polling");
        }
        let _ = tx.send((false, 0));
    });
    let mut tick = interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut reads = JoinSet::new();
    let mut writes = JoinSet::new();
    let mut listening = true;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut last_tick = Instant::now();
    agent.sample(true).await?;
    loop {
        tokio::select! {
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = tick.tick() => {
                if !agent.native || agent.pressure!=Pressure::Normal || last_tick.elapsed()>=Duration::from_secs(5) {
                    agent.sample(true).await?;
                    last_tick=Instant::now();
                }
            }
            event=rx.changed(),if listening=>{
                listening=event.is_ok();
                agent.native=rx.borrow_and_update().0 && listening;
                agent.sample(true).await?;
            }
            result=listener.accept(),if reads.len()+writes.len()<64=>{
                reads.spawn(incoming(result?.0));
            }
            Some(result)=reads.join_next(),if !reads.is_empty()=>{
                if let Ok(Ok((mut stream,req)))=result{
                    let reply=agent.handle(req).await.unwrap_or_else(|error|Reply{reason:Some(error.to_string()),..Reply::default()});
                    writes.spawn(async move{let _=timeout(DEADLINE,protocol::send(&mut stream,&reply)).await;});
                }
            }
            Some(result)=writes.join_next(),if !writes.is_empty()=>{result?;}
        }
    }

    drop(listener);
    native.abort();
    if let Err(error) = native.await
        && !error.is_cancelled()
    {
        warn!(%error,"pressure listener stopped");
    }
    agent.history.finish().await?;
    fs::remove_file(&path).await?;
    Ok(())
}
