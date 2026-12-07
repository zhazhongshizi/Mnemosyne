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
        (SystemTime::now(), self.0.elapsed())
    }
}

pub(crate) struct SecurityClock {
    source: Box<dyn ClockSource>,
    process_anchor: Mutex<Option<(i64, Duration)>>,
}

impl SecurityClock {
    pub(crate) fn new(source: impl ClockSource) -> Self {
        Self {
            source: Box::new(source),
            process_anchor: Mutex::new(None),
        }
    }

    /// Run only on the single worker, before the business transaction. Persist the
    /// observation even when auth is denied, otherwise an observed expiry could
    /// be forgotten by a rollback or restart. This writes no business state.
    pub(crate) fn observe(&self, conn: &Connection) -> Result<i64, StorageError> {
        if !conn.is_autocommit() {
            return Err(StorageError::ClockUnavailable);
        }
        let (ms, monotonic) = self.sample()?;
        let floor = self.floor(conn)?.0;
        let mut anchor = self
            .process_anchor
            .lock()
            .map_err(|_| StorageError::ClockUnavailable)?;
        Self::validate(ms, monotonic, floor, *anchor)?;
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
        anchor.get_or_insert((ms, monotonic));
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
        if floor == 0 || wall <= floor || Self::validate(wall, monotonic, floor, *anchor).is_ok() {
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
            .unwrap_or_else(|e| e.into_inner()) = Some((wall, monotonic));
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
