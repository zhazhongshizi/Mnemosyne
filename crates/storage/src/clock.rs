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

    fn monotonic(&self) -> Duration {
        self.read().1
    }
}

pub(crate) struct SystemClock(Instant);

impl SystemClock {
    pub(crate) fn new() -> Self {
        Self(Instant::now())
    }
}

impl ClockSource for SystemClock {
    fn read(&self) -> (SystemTime, Duration) {
        (SystemTime::now(), self.0.elapsed())
    }

    fn monotonic(&self) -> Duration {
        self.0.elapsed()
    }
}

pub(crate) struct SecurityClock {
    source: Box<dyn ClockSource>,
    process_anchor: Mutex<ClockState>,
}

#[derive(Default)]
struct ClockState {
    anchor: Option<(i64, Duration)>,
    latest: Option<(i64, Duration)>,
    permit_fault: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct PermitDeadline {
    pub(crate) wall_ms: i64,
    pub(crate) monotonic_ms: i64,
}

impl SecurityClock {
    pub(crate) fn new(source: impl ClockSource) -> Self {
        Self {
            source: Box::new(source),
            process_anchor: Mutex::new(ClockState::default()),
        }
    }

    /// Run only on the single worker, before the business transaction. Persist the
    /// observation even when auth is denied, otherwise an observed expiry could
    /// be forgotten by a rollback or restart. This writes no business state.
    pub(crate) fn observe(&self, conn: &Connection) -> Result<i64, StorageError> {
        let result = self.observe_inner(conn);
        if result.is_err() {
            self.latch_permit_fault();
        }
        result
    }

    fn observe_inner(&self, conn: &Connection) -> Result<i64, StorageError> {
        if !conn.is_autocommit() {
            return Err(StorageError::ClockUnavailable);
        }
        let (ms, monotonic) = self.sample()?;
        let floor = self.floor(conn)?.0;
        let mut anchor = self
            .process_anchor
            .lock()
            .map_err(|_| StorageError::ClockUnavailable)?;
        Self::validate(ms, monotonic, floor, anchor.anchor)?;
        if ms != floor {
            let changed = conn
                .execute(
                    "UPDATE security_clock SET last_accepted_ms = ?1 WHERE singleton = 1 AND last_accepted_ms = ?2",
                    [ms, floor],
                )
                .map_err(StorageError::from_rusqlite)?;
            if changed != 1 {
                return Err(StorageError::ClockUnavailable);
            }
        }
        anchor.anchor.get_or_insert((ms, monotonic));
        anchor.latest = Some((
            anchor.latest.map_or(ms, |(wall, _)| wall.max(ms)),
            monotonic,
        ));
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
        let (floor, generation) = self.floor(conn)?;
        let (wall, monotonic) = self.sample()?;
        let anchor = self
            .process_anchor
            .lock()
            .map_err(|_| StorageError::ClockUnavailable)?;
        if floor == 0
            || wall <= floor
            || Self::validate(wall, monotonic, floor, anchor.anchor).is_ok()
        {
            return Err(StorageError::Conflict(
                "clock is not blocked on a forward sample".to_owned(),
            ));
        }
        drop(anchor);
        self.latch_permit_fault();
        Ok((floor, generation, wall, monotonic))
    }

    pub(crate) fn set_anchor_after_commit(&self, wall: i64, monotonic: Duration) {
        *self
            .process_anchor
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = ClockState {
            anchor: Some((wall, monotonic)),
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
        let monotonic_ms = millis(monotonic)?
            .checked_add(wall_ms - now)
            .ok_or(StorageError::ClockUnavailable)?;
        let deadline = PermitDeadline {
            wall_ms,
            monotonic_ms,
        };
        drop(state);
        self.check_permit_deadline(deadline)?;
        Ok(deadline)
    }

    // Called inside the commit gate without touching SQLite (which owns the progress callback).
    pub(crate) fn check_permit_deadline(
        &self,
        deadline: PermitDeadline,
    ) -> Result<(), StorageError> {
        let sample = self.sample();
        let mut state = self
            .process_anchor
            .lock()
            .map_err(|_| StorageError::ClockUnavailable)?;
        if state.permit_fault {
            return Err(StorageError::ClockUnavailable);
        }
        let valid = sample.and_then(|(wall, monotonic)| {
            let floor = state.latest.map_or(0, |(ms, _)| ms);
            Self::validate(wall, monotonic, floor, state.anchor)?;
            Ok((wall, monotonic, millis(monotonic)?))
        });
        let (wall, monotonic, mono_ms) = valid.inspect_err(|_| state.permit_fault = true)?;
        state.latest = Some((wall, monotonic));
        if wall >= deadline.wall_ms || mono_ms >= deadline.monotonic_ms {
            return Err(StorageError::WritePermitRequired);
        }
        Ok(())
    }

    /// An upper bound used only to disclose short-lived evidence. An old sample
    /// cannot prove that a wall-time window is still open after long inactivity.
    pub(crate) fn monotonic_deadline_reached(&self, deadline_ms: i64) -> bool {
        millis(self.source.monotonic()).is_ok_and(|now| now >= deadline_ms)
    }

    pub(crate) fn disclosure_upper_ms(&self) -> Option<i64> {
        let state = self.process_anchor.lock().ok()?;
        let (wall, prior_mono) = state.latest.filter(|_| !state.permit_fault)?;
        let elapsed = self.source.monotonic().checked_sub(prior_mono)?;
        if elapsed > LIVE_DRIFT_TOLERANCE {
            return None;
        }
        wall.checked_add(millis(elapsed.checked_add(LIVE_DRIFT_TOLERANCE)?).ok()?)
    }

    fn sample(&self) -> Result<(i64, Duration), StorageError> {
        let (wall, monotonic) = self.source.read();
        let ms = wall
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_millis()).ok())
            .filter(|&ms| ms > 0)
            .ok_or(StorageError::ClockUnavailable)?;
        Ok((ms, monotonic))
    }

    fn validate(
        ms: i64,
        monotonic: Duration,
        floor: i64,
        anchor: Option<(i64, Duration)>,
    ) -> Result<(), StorageError> {
        if ms < floor {
            return Err(StorageError::ClockUnavailable);
        }
        if let Some((prior_wall, prior_mono)) = anchor {
            let monotonic_elapsed = monotonic
                .checked_sub(prior_mono)
                .ok_or(StorageError::ClockUnavailable)?;
            let wall_elapsed = u64::try_from(ms - prior_wall)
                .map(Duration::from_millis)
                .map_err(|_| StorageError::ClockUnavailable)?;
            if wall_elapsed.abs_diff(monotonic_elapsed) > LIVE_DRIFT_TOLERANCE {
                return Err(StorageError::ClockUnavailable);
            }
        } else if floor != 0
            && Duration::from_millis(
                u64::try_from(ms - floor).map_err(|_| StorageError::ClockUnavailable)?,
            ) > RESTART_MAX_GAP
        {
            return Err(StorageError::ClockUnavailable);
        }
        Ok(())
    }
}

fn millis(value: Duration) -> Result<i64, StorageError> {
    i64::try_from(value.as_millis()).map_err(|_| StorageError::ClockUnavailable)
}
