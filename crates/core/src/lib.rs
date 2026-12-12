//! Deterministic admission and intervention policy (clade:DES-440).
#![forbid(unsafe_code)]

use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Kernel pressure. Unknown samples never authorize admission or signals.
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Pressure {
    /// Telemetry unavailable.
    #[default]
    Unknown,
    /// Healthy.
    Normal,
    /// Elevated.
    Warning,
    /// Immediate attention required.
    Critical,
}

/// Why a job could not start.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// Missing or unhealthy sample.
    #[error("memory pressure is not normal")]
    Pressure,
    /// Recovery interval.
    #[error("waiting for 30 seconds of normal pressure")]
    Cooling,
    /// Missing owner.
    #[error("unconfirmed lease: inspect status before resolving")]
    Unconfirmed,
    /// Cap exceeded.
    #[error("peak exceeds available budget")]
    Budget,
}

/// Tracks one pressure episode using elapsed monotonic time.
#[derive(Debug, Default)]
pub struct Episode {
    pressure: Pressure,
    since: Duration,
    cooling: bool,
    selected: bool,
    notified: bool,
}

impl Episode {
    /// Record a sample and return whether to notify the user.
    ///
    /// ```
    /// use ballast_core::{Episode, Pressure};
    /// assert!(Episode::default().sample(Default::default(), Pressure::Critical));
    /// ```
    pub fn sample(&mut self, now: Duration, next: Pressure) -> bool {
        if next != self.pressure {
            self.since = now;
            self.pressure = next;
        }
        let elapsed = now.saturating_sub(self.since).as_secs();
        if next != Pressure::Normal {
            self.cooling = true;
        } else if elapsed >= 30 {
            self.cooling = false;
            self.selected = false;
            self.notified = false;
        }
        let notify = next == Pressure::Critical || (next == Pressure::Warning && elapsed >= 10);
        if notify && !self.notified {
            self.notified = true;
            return true;
        }
        false
    }

    /// Check a request before committing its reservation.
    ///
    /// # Errors
    /// Returns the first blocking condition.
    ///
    /// ```
    /// use ballast_core::Episode;
    /// assert!(Episode::default().check(1, 10, false).is_err());
    /// ```
    pub fn check(&self, peak: u64, available: u64, missing: bool) -> Result<(), Refusal> {
        if missing {
            return Err(Refusal::Unconfirmed);
        }
        if self.pressure != Pressure::Normal {
            return Err(Refusal::Pressure);
        }
        if self.cooling {
            return Err(Refusal::Cooling);
        }
        if peak == 0 || peak > available {
            return Err(Refusal::Budget);
        }
        Ok(())
    }

    /// Pick at most one eligible target per episode, newest last on ties.
    ///
    /// ```
    /// use ballast_core::Episode;
    /// assert_eq!(Episode::default().select(&[(1, 10)], 5), None);
    /// ```
    pub fn select<T: Copy>(&mut self, eligible: &[(T, u64)], minimum: u64) -> Option<T> {
        if self.selected || self.pressure != Pressure::Critical {
            return None;
        }
        let (id, _) = eligible
            .iter()
            .filter(|(_, bytes)| *bytes >= minimum)
            .max_by_key(|(_, bytes)| *bytes)?;
        self.selected = true;
        Some(*id)
    }
}

#[cfg(test)]
mod tests {
    use Duration as D;

    use super::*;

    #[test]
    fn test_should_debounce_and_require_full_recovery() {
        let mut e = Episode::default();
        assert!(!e.sample(D::ZERO, Pressure::Warning));
        assert!(e.sample(D::from_secs(10), Pressure::Warning));
        assert!(!e.sample(D::from_secs(11), Pressure::Warning));
        e.sample(D::from_secs(12), Pressure::Normal);
        e.sample(D::from_secs(41), Pressure::Normal);
        assert_eq!(e.check(1, 1, false), Err(Refusal::Cooling));
        e.sample(D::from_secs(42), Pressure::Normal);
        assert!(e.check(1, 1, false).is_ok());
        assert_eq!(e.check(1, 1, true), Err(Refusal::Unconfirmed));
    }

    #[test]
    fn test_should_select_only_one_large_authorized_target() {
        let mut e = Episode::default();
        assert!(e.sample(D::ZERO, Pressure::Critical));
        assert_eq!(e.select(&[(1, 9)], 10), None);
        assert_eq!(e.select(&[(1, 11), (2, 11), (3, 10)], 10), Some(2));
        e.sample(D::from_secs(1), Pressure::Unknown);
        e.sample(D::from_secs(2), Pressure::Critical);
        assert_eq!(e.select(&[(4, 20)], 10), None);
    }

    #[test]
    fn test_should_reject_overcommit() {
        let mut e = Episode::default();
        e.sample(D::ZERO, Pressure::Normal);
        for _ in 0..1000 {
            assert!(e.check(36, 40, false).is_ok());
            assert_eq!(e.check(36, 40 - 36, false), Err(Refusal::Budget));
        }
    }
}
