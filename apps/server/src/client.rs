//! Local RPC and direct child supervision. Never signal a caller-supplied PID.
use std::{
    ffi::OsString,
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::ExitStatus,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use ballast_core::Pressure;
use libproc::proc_pid::pidpath;
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use tokio::{
    fs,
    io::AsyncReadExt,
    net::UnixStream,
    process::{Child, Command},
    signal::unix::{SignalKind, signal},
    time::{MissedTickBehavior, interval, timeout},
};
use tracing::warn;
use uuid::Uuid;

use crate::{
    platform,
    protocol::{self, DEADLINE, Outcome, Reply, Request},
    storage,
};

pub async fn rpc(dir: &Path, request: Request) -> Result<Reply> {
    timeout(DEADLINE, async {
        let mut stream = UnixStream::connect(dir.join("agent.sock"))
            .await
            .context("ballastd offline; run ballast service install or ballast daemon")?;
        protocol::verify(&stream)?;
        protocol::send(&mut stream, &request).await?;
        protocol::receive(&mut stream, 65536).await
    })
    .await
    .context("ballastd timed out")?
}

async fn authorize(dir: &Path, program: &OsString) -> Result<PathBuf> {
    let path = fs::canonicalize(program).await?;
    let meta = fs::metadata(&path).await?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "requires a native executable with one link"
    );
    let mut magic = [0; 4];
    fs::File::open(&path).await?.read_exact(&mut magic).await?;
    ensure!(
        matches!(
            u32::from_be_bytes(magic),
            0xcffaedfe | 0xcafebabe | 0xcafebabf
        ),
        "not a native macOS binary"
    );
    let cfg = storage::config(dir).await?;
    cfg.budget(platform::total()?)?;
    ensure!(
        cfg.allowed_executables.contains(&path),
        "executable not registered in allowedExecutables"
    );
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid executable name")?;
    let golden = name
        .strip_prefix("golden_greedy-")
        .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    ensure!(
        golden
            || matches!(
                name,
                "qwen4" | "llama-cli" | "llama-bench" | "llama-server" | "golden_greedy"
            ),
        "only supported native model executables can opt into termination"
    );
    Ok(path)
}

#[derive(Debug, Default)]
struct Guard {
    requested: bool,
    sent: Option<Instant>,
    forced: bool,
    cancelled: bool,
}

impl Guard {
    fn decide(
        &mut self,
        stop: bool,
        eligible: bool,
        allow_kill: bool,
        now: Instant,
    ) -> Option<Signal> {
        if self.cancelled || !eligible {
            self.sent = None;
            return None;
        }
        if stop && !self.requested {
            self.requested = true;
            self.sent = Some(now);
            return Some(Signal::SIGTERM);
        }
        if allow_kill
            && self
                .sent
                .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(5))
        {
            self.sent = None;
            self.forced = true;
            return Some(Signal::SIGKILL);
        }
        None
    }
    fn outcome(&self, status: ExitStatus) -> Outcome {
        if self.cancelled {
            Outcome::Cancelled
        } else if self.forced && status.signal() == Some(9) {
            Outcome::Killed
        } else if self.requested && status.signal() == Some(15) {
            Outcome::Terminated
        } else if status.success() {
            Outcome::Exited
        } else {
            Outcome::Failed
        }
    }
}

struct Supervisor<'a> {
    child: Child,
    pid: i32,
    dir: &'a Path,
    token: Uuid,
    allowed: Option<&'a Path>,
    force: bool,
    minimum: u64,
    guard: Guard,
}

impl Supervisor<'_> {
    async fn eligible(&self) -> bool {
        let Some(path) = self.allowed else {
            return false;
        };
        if !matches!(timeout(DEADLINE, storage::config(self.dir)).await,Ok(Ok(cfg)) if cfg.allowed_executables.iter().any(|p|p==path) && cfg.budget(platform::total().unwrap_or_default()).is_ok())
        {
            return false;
        }
        self.allowed
            .is_some_and(|path| pidpath(self.pid).is_ok_and(|actual| Path::new(&actual) == path))
            && platform::footprint(self.pid).is_some_and(|bytes| bytes >= self.minimum)
            && platform::pressure() == Pressure::Critical
    }

    fn forward(&mut self, sig: Signal) {
        // Only this owner waits. An exited, unreaped child cannot have its PID reused.
        if self.child.id() == u32::try_from(self.pid).ok()
            && let Err(error) = kill(Pid::from_raw(self.pid), sig)
        {
            warn!(%error,"child signal failed");
            self.guard.sent = None;
        }
    }

    async fn wait(&mut self) -> Result<ExitStatus> {
        let mut term = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut hangup = signal(SignalKind::hangup())?;
        let mut tick = interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last = SystemTime::now();
        let mut offline = false;
        let mut generation = None;
        loop {
            tokio::select! {
                biased;
                result=self.child.wait()=>return Ok(result?),
                _=term.recv()=>{self.guard.cancelled=true;self.forward(Signal::SIGTERM);}
                _=interrupt.recv()=>{self.guard.cancelled=true;self.forward(Signal::SIGINT);}
                _=hangup.recv()=>{self.guard.cancelled=true;self.forward(Signal::SIGHUP);}
                _=tick.tick()=>{
                    let result=rpc(self.dir,Request::Beat{token:self.token,pid:self.pid}).await;
                    let fresh=last.elapsed().is_ok_and(|elapsed|elapsed<Duration::from_secs(4));
                    last=SystemTime::now();
                    if let Ok(reply)=result && reply.reason.is_none(){
                        offline=false;
                        if generation!=reply.generation{self.guard.sent=None;}
                        generation=reply.generation;
                        let eligible=fresh && generation.is_some() && reply.pressure==Pressure::Critical && self.eligible().await;
                        if let Some(sig)=self.guard.decide(reply.stop,eligible,self.force,Instant::now()){
                            warn!(?sig,"stopping authorized computation");
                            self.forward(sig);
                        }
                    }else{
                        self.guard.sent=None;
                        if !offline{warn!("lost reservation contact; automatic intervention suspended");}
                        offline=true;
                    }
                }
            }
        }
    }
}

async fn release(dir: &Path, token: Uuid, outcome: Outcome) {
    for _ in 0..3 {
        if rpc(dir, Request::Release { token, outcome })
            .await
            .is_ok_and(|r| r.reason.is_none())
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    warn!("release unconfirmed; inspect ballast status");
}

pub async fn run(
    dir: &Path,
    peak: u64,
    terminate: bool,
    force: bool,
    args: &[OsString],
) -> Result<i32> {
    let (program, argv) = args.split_first().context("missing executable")?;
    ensure!(
        !force || terminate,
        "--allow-kill requires --on-pressure terminate"
    );
    let allowed = if terminate {
        Some(authorize(dir, program).await?)
    } else {
        None
    };
    let minimum = platform::total()? / 10;
    let response = rpc(
        dir,
        Request::Reserve {
            peak,
            authorized: terminate,
        },
    )
    .await?;
    let Some(token) = response.token else {
        warn!(reason=?response.reason,"admission refused");
        return Ok(75);
    };
    if platform::pressure() != Pressure::Normal {
        release(dir, token, Outcome::SpawnFailed).await;
        return Ok(75);
    }
    let child = match Command::new(allowed.as_deref().unwrap_or_else(|| Path::new(program)))
        .args(argv)
        .spawn()
    {
        Ok(c) => c,
        Err(error) => {
            release(dir, token, Outcome::SpawnFailed).await;
            bail!("cannot launch task: {error}")
        }
    };
    let pid = i32::try_from(child.id().context("missing child pid")?)?;
    ensure!(pid > 1, "invalid child pid");
    let mut supervisor = Supervisor {
        child,
        pid,
        dir,
        token,
        allowed: allowed.as_deref(),
        force,
        minimum,
        guard: Guard::default(),
    };
    let status = supervisor.wait().await?;
    release(dir, token, supervisor.guard.outcome(status)).await;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_should_require_continuous_authorization() {
        let now = Instant::now();
        let mut g = Guard::default();
        assert_eq!(g.decide(true, false, true, now), None);
        assert_eq!(g.decide(true, true, true, now), Some(Signal::SIGTERM));
        assert_eq!(
            g.decide(false, true, true, now + Duration::from_secs(4)),
            None
        );
        assert_eq!(
            g.decide(false, false, true, now + Duration::from_secs(5)),
            None
        );
        assert_eq!(
            g.decide(false, true, true, now + Duration::from_secs(6)),
            None
        );
    }
    #[test]
    fn test_should_escalate_only_once_when_explicit() {
        for allow in [false, true] {
            let now = Instant::now();
            let mut g = Guard::default();
            assert_eq!(g.decide(true, true, allow, now), Some(Signal::SIGTERM));
            assert_eq!(
                g.decide(false, true, allow, now + Duration::from_secs(5)),
                allow.then_some(Signal::SIGKILL)
            );
            assert_eq!(
                g.decide(false, true, allow, now + Duration::from_secs(6)),
                None
            );
        }
    }
}
