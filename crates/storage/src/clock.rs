use std::{
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rusqlite::Connection;

use crate::StorageError;

const LIVE_DRIFT_TOLERANCE: Duration = Duration::from_secs(5);
pub(crate) const RESTART_MAX_GAP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub(crate) trait ClockSource: Send + Sync + 'static {
    fn read(&self) -> (SystemTime, Duration);
}

pub(crate) struct SystemClock(Instant);

impl SystemClock {
    pub(crate) fn new() -> Self {
        Self(Instant::now())
    }
}

impl ClockSource for SystemClock {
    fn read(&self) -> (SystemTime, Duration) {
        // Read wall time last so it can reveal a suspend between these calls.
        let monotonic = self.0.elapsed();
        (SystemTime::now(), monotonic)
    }
}

pub(crate) struct SecurityClock {
    source: Box<dyn ClockSource>,
    process_anchor: Mutex<ClockState>,
}

#[derive(Default)]
struct ClockState {
    anchor: Option<(i64, Duration)>,
    watermark: Option<(i64, Duration)>,
    // Read-only inspection may raise the watermark, but cannot renew freshness.
    latest: Option<(i64, Duration)>,
    permit_fault: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Discontinuity {
    Forward,
    Untrusted,
}

impl ClockState {
    fn discontinuity(&self, ms: i64, mono: Duration, floor: i64) -> Result<(), Discontinuity> {
        if ms < floor
            || self
                .watermark
                .is_some_and(|(wall, prior)| ms < wall || mono < prior)
        {
            return Err(Discontinuity::Untrusted);
        }
        if let Some((wall, prior)) = self.anchor {
            let elapsed = mono.checked_sub(prior).ok_or(Discontinuity::Untrusted)?;
            let wall_elapsed = u64::try_from(ms - wall)
                .map(Duration::from_millis)
                .map_err(|_| Discontinuity::Untrusted)?;
            if elapsed.abs_diff(wall_elapsed) > LIVE_DRIFT_TOLERANCE {
                return Err(if wall_elapsed > elapsed {
                    Discontinuity::Forward
                } else {
                    Discontinuity::Untrusted
                });
            }
        } else if floor != 0 && Duration::from_millis((ms - floor) as u64) > RESTART_MAX_GAP {
            return Err(Discontinuity::Forward);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PermitDeadline {
    pub(crate) wall_ms: i64,
    pub(crate) monotonic_ms: i64,
}

#[derive(Clone, Copy)]
pub(crate) struct DisclosureTime {
    pub(crate) wall_ms: i64,
    pub(crate) upper_wall_ms: i64,
    pub(crate) monotonic_ms: i64,
    pub(crate) recent_admission: bool,
}

impl SecurityClock {
    pub(crate) fn new(source: impl ClockSource) -> Self {
        Self {
            source: Box::new(source),
            process_anchor: Mutex::new(ClockState::default()),
        }
    }

    /// Persist the observation in autocommit before checking credentials. A rejected
    /// or rolled back request must not undo an already observed expiration.
    pub(crate) fn observe(&self, conn: &Connection) -> Result<i64, StorageError> {
        self.observe_checked(conn, || true)
    }

    pub(crate) fn observe_checked(
        &self,
        conn: &Connection,
        before_update: impl FnOnce() -> bool,
    ) -> Result<i64, StorageError> {
        self.observe_inner(conn, before_update)
            .inspect_err(|_| self.latch_permit_fault())
    }

    fn observe_inner(
        &self,
        conn: &Connection,
        before_update: impl FnOnce() -> bool,
    ) -> Result<i64, StorageError> {
        if !conn.is_autocommit() {
            return Err(StorageError::ClockUnavailable);
        }
        let floor = self.floor(conn)?.0;
        let mut state = self
            .process_anchor
            .lock()
            .map_err(|_| StorageError::ClockUnavailable)?;
        let (ms, monotonic, result) = self.inspect_sample(&mut state, floor)?;
        result.map_err(|_| StorageError::ClockUnavailable)?;
        if ms != floor {
            if !before_update() {
                return Err(StorageError::Cancelled);
            }
            let changed = conn.execute(
                "UPDATE security_clock SET last_accepted_ms = ?1 WHERE singleton = 1 AND last_accepted_ms = ?2",
                [ms, floor],
            ).map_err(StorageError::from_rusqlite)?;
            if changed != 1 {
                return Err(StorageError::ClockUnavailable);
            }
        }
        state.anchor.get_or_insert((ms, monotonic));
        state.latest = Some((ms, monotonic));
        Ok(ms)
    }

    pub(crate) fn floor(&self, conn: &Connection) -> Result<(i64, i64), StorageError> {
        conn.query_row(
            "SELECT last_accepted_ms, write_generation FROM security_clock WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(StorageError::from_rusqlite)
    }

    pub(crate) fn blocked_forward_sample(
        &self,
        conn: &Connection,
    ) -> Result<(i64, i64, i64, Duration), StorageError> {
        let (floor, generation) = self
            .floor(conn)
            .inspect_err(|_| self.latch_permit_fault())?;
        let mut state = self
            .process_anchor
            .lock()
            .map_err(|_| StorageError::ClockUnavailable)?;
        let (wall, monotonic, result) = self.inspect_sample(&mut state, floor)?;
        if floor == 0 || wall <= floor || result != Err(Discontinuity::Forward) {
            return Err(StorageError::Conflict(
                "clock is not blocked on a forward sample".to_owned(),
            ));
        }
        Ok((floor, generation, wall, monotonic))
    }

    pub(crate) fn set_anchor_after_commit(&self, wall: i64, monotonic: Duration) {
        *self
            .process_anchor
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = ClockState {
            anchor: Some((wall, monotonic)),
            watermark: Some((wall, monotonic)),
            latest: Some((wall, monotonic)),
            permit_fault: false,
        };
    }

    fn latch_permit_fault(&self) {
        self.process_anchor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .permit_fault = true;
    }

    pub(crate) fn permit_fault(&self) -> bool {
        self.process_anchor
            .lock()
            .map_or(true, |state| state.permit_fault)
    }

    pub(crate) fn deadline_for(
        &self,
        now: i64,
        wall_ms: i64,
    ) -> Result<PermitDeadline, StorageError> {
        let state = self
            .process_anchor
            .lock()
            .map_err(|_| StorageError::ClockUnavailable)?;
        let (_, monotonic) = state
            .latest
            .filter(|_| !state.permit_fault)
            .ok_or(StorageError::ClockUnavailable)?;
        let deadline = PermitDeadline {
            wall_ms,
            monotonic_ms: millis(monotonic)?
                .checked_add(wall_ms - now)
                .ok_or(StorageError::ClockUnavailable)?,
        };
        drop(state);
        self.check_permit_deadline(deadline)?;
        Ok(deadline)
    }

    // Inside the commit gate, the last accepted preflight sample already includes the database floor.
    pub(crate) fn check_permit_deadline(
        &self,
        deadline: PermitDeadline,
    ) -> Result<(), StorageError> {
        let mut state = self
            .process_anchor
            .lock()
            .map_err(|_| StorageError::ClockUnavailable)?;
        if state.permit_fault {
            return Err(StorageError::ClockUnavailable);
        }
        let (wall, monotonic, result) = self.inspect_sample(&mut state, 0)?;
        result.map_err(|_| StorageError::ClockUnavailable)?;
        state.latest = Some((wall, monotonic));
        if wall >= deadline.wall_ms || millis(monotonic)? >= deadline.monotonic_ms {
            return Err(StorageError::WritePermitRequired);
        }
        Ok(())
    }

    /// Inspect both clocks without writing SQLite or refreshing the last admission sample.
    /// Some platform monotonic clocks do not advance during suspend.
    pub(crate) fn disclosure_time(&self, floor: i64) -> Option<DisclosureTime> {
        let mut state = self.process_anchor.lock().ok()?;
        let (wall, mono, result) = self.inspect_sample(&mut state, floor).ok()?;
        result.ok()?;
        let (previous_wall, previous_mono) = state.latest.filter(|_| !state.permit_fault)?;
        let elapsed = mono.checked_sub(previous_mono)?;
        let wall_elapsed = Duration::from_millis(u64::try_from(wall - previous_wall).ok()?);
        let recent_admission =
            elapsed <= LIVE_DRIFT_TOLERANCE && wall_elapsed <= LIVE_DRIFT_TOLERANCE;
        let projected_wall = previous_wall.checked_add(millis(elapsed).ok()?)?;
        let upper_wall_ms = wall
            .max(projected_wall)
            .checked_add(millis(LIVE_DRIFT_TOLERANCE).ok()?)?;
        Some(DisclosureTime {
            wall_ms: wall,
            upper_wall_ms,
            monotonic_ms: millis(mono).ok()?,
            recent_admission,
        })
    }

    /// Read-only conservative clock sample for offline pre-promotion checks before any
    /// DB write has anchored `latest`. Enforces backward-clock and 7-day gap rules without
    /// writing to `security_clock`.
    pub(crate) fn offline_readonly_sample(&self, floor: i64) -> Option<DisclosureTime> {
        let mut state = self.process_anchor.lock().ok()?;
        let (wall, mono, result) = self.inspect_sample(&mut state, floor).ok()?;
        result.ok()?;
        if state.permit_fault {
            return None;
        }
        let upper_wall_ms = wall.checked_add(millis(LIVE_DRIFT_TOLERANCE).ok()?)?;
        Some(DisclosureTime {
            wall_ms: wall,
            upper_wall_ms,
            monotonic_ms: millis(mono).ok()?,
            recent_admission: false,
        })
    }

    fn inspect_sample(
        &self,
        state: &mut ClockState,
        floor: i64,
    ) -> Result<(i64, Duration, Result<(), Discontinuity>), StorageError> {
        let (wall, monotonic) = self.source.read();
        let wall_ms = wall
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| millis(duration).ok())
            .filter(|&ms| ms > 0 && millis(monotonic).is_ok());
        let Some(ms) = wall_ms else {
            state.permit_fault = true;
            return Err(StorageError::ClockUnavailable);
        };
        let result = state.discontinuity(ms, monotonic, floor);
        if result.is_ok() {
            state.watermark = Some((ms, monotonic));
        } else {
            state.permit_fault = true;
        }
        Ok((ms, monotonic, result))
    }
}

fn millis(value: Duration) -> Result<i64, StorageError> {
    i64::try_from(value.as_millis()).map_err(|_| StorageError::ClockUnavailable)
}
