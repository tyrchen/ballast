//! Read-only kernel and process telemetry.
use std::cmp::Reverse;

use anyhow::Result;
use ballast_core::Pressure;
use libproc::{
    pid_rusage::{RUsageInfoV0, pidrusage},
    proc_pid::name,
    processes::{ProcFilter, pids_by_type},
};
use serde::Serialize;
use sysctl::{Ctl, Sysctl};

pub fn kernel(key: &str) -> Result<String> {
    Ok(Ctl::new(key)?.value_string()?)
}

pub fn total() -> Result<u64> {
    Ok(kernel("hw.memsize")?.parse()?)
}

pub fn pressure() -> Pressure {
    match kernel("kern.memorystatus_vm_pressure_level").as_deref() {
        Ok("1") => Pressure::Normal,
        Ok("2") => Pressure::Warning,
        Ok("4") => Pressure::Critical,
        _ => Pressure::Unknown,
    }
}

pub fn footprint(pid: i32) -> Option<u64> {
    pidrusage::<RUsageInfoV0>(pid)
        .ok()
        .map(|r| r.ri_phys_footprint)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Process {
    pub pid: i32,
    pub name: String,
    pub bytes: u64,
}

pub fn top(limit: usize) -> Result<Vec<Process>> {
    let mut rows: Vec<_> = pids_by_type(ProcFilter::All)?
        .into_iter()
        .filter_map(|id| i32::try_from(id).ok())
        .filter_map(|pid| Some((footprint(pid)?, pid)))
        .collect();
    rows.sort_unstable_by_key(|r| Reverse(*r));
    Ok(rows
        .into_iter()
        .take(limit)
        .map(|(bytes, pid)| Process {
            pid,
            bytes,
            name: name(pid)
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect(),
        })
        .collect())
}

/// Darwin xsw_usage begins with total, available and used bytes.
pub fn swap() -> Option<u64> {
    let value = Ctl::new("vm.swapusage").ok()?.value().ok()?;
    let bytes = value.as_struct()?;
    Some(u64::from_ne_bytes(bytes.get(16..24)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_should_read_real_macos_counters() -> Result<()> {
        assert!(total()? > 0);
        assert_ne!(pressure(), Pressure::Unknown);
        assert!(!kernel("kern.bootsessionuuid")?.is_empty());
        assert!(footprint(i32::try_from(std::process::id())?).is_some_and(|b| b > 0));
        Ok(())
    }
}
