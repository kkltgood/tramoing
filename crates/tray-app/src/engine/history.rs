//! History maintenance state stays separate from live sampling and each storage operation.
use std::time::{Duration, Instant};

use super::{set_error, Pending};
use tm_store::Store;

const PRUNE_EVERY: Duration = Duration::from_secs(3600);
const PRUNE_RETRY: Duration = Duration::from_secs(30);
const PRUNE_RETRY_MAX: Duration = Duration::from_secs(300);
const PRUNE_BATCH_ROWS: usize = 5000;

/// Include the current partial minute and 1,439 preceding minute buckets.
/// Both ends are fixed from one wall-clock reading; future buckets are excluded.
pub(super) fn day_range(now: i64) -> (i64, i64) {
    let minute = now.div_euclid(60) * 60;
    (minute.saturating_sub(86_340), minute.saturating_add(60))
}

fn retention_cutoff(now: i64, days: i64) -> i64 {
    (now.div_euclid(60) * 60).saturating_sub(days.clamp(1, 365) * 86_400)
}

struct PruneSchedule {
    days: Option<i64>,
    next: Option<Instant>,
    retry: Duration,
}

impl Default for PruneSchedule {
    fn default() -> Self {
        Self {
            days: None,
            next: None,
            retry: PRUNE_RETRY,
        }
    }
}

impl PruneSchedule {
    fn invalidate(&mut self) {
        self.next = None;
        self.retry = PRUNE_RETRY;
    }

    fn due(&mut self, now: Instant, days: i64) -> bool {
        let days = days.clamp(1, 365);
        if self.days != Some(days) {
            self.days = Some(days);
            self.invalidate();
        }
        self.next.is_none_or(|next| now >= next)
    }

    fn completed(&mut self, now: Instant, success: bool) {
        if success {
            self.next = Some(now + PRUNE_EVERY);
            self.retry = PRUNE_RETRY;
        } else {
            self.next = Some(now + self.retry);
            self.retry = (self.retry * 2).min(PRUNE_RETRY_MAX);
        }
    }
}

#[derive(Default)]
struct Issues {
    open: Option<String>,
    recovery: Option<String>,
    write: Option<String>,
    prune: Option<String>,
    query: Option<String>,
}

impl Issues {
    fn totals_error(&self) -> Option<String> {
        combine([&self.open, &self.recovery, &self.write, &self.query])
    }

    fn summary(&self) -> Option<String> {
        combine([
            &self.open,
            &self.recovery,
            &self.write,
            &self.prune,
            &self.query,
        ])
    }
}

fn combine<'a>(issues: impl IntoIterator<Item = &'a Option<String>>) -> Option<String> {
    let messages: Vec<_> = issues.into_iter().filter_map(Option::as_deref).collect();
    (!messages.is_empty()).then(|| messages.join("；"))
}

fn record(slot: &mut Option<String>, result: Result<(), String>, prefix: &str) {
    match result {
        Ok(()) => *slot = None,
        Err(error) => set_error(slot, format!("{prefix}：{error}")),
    }
}

#[derive(Default)]
pub(super) struct Maintenance {
    issues: Issues,
    prune: PruneSchedule,
    totals: Option<(u64, u64)>,
}

impl Maintenance {
    pub fn run(
        &mut self,
        store: &mut Store,
        pending: &mut Pending,
        now: Instant,
        wall: i64,
        days: i64,
        recovery: Result<(), String>,
    ) {
        self.recovered(recovery);
        self.written(pending.flush(store).map_err(|e| e.to_string()));
        // A zero retention means the settings file could not yet be read.
        // Keep recording and querying history until its real retention is known.
        if days > 0 {
            self.prune(now, wall, days, |before| {
                store
                    .prune_before_batch(before, PRUNE_BATCH_ROWS)
                    .map_err(|e| e.to_string())
            });
        }
        self.query(wall, |from, to| {
            store.total_between(from, to).map_err(|e| e.to_string())
        });
    }

    pub fn opened(&mut self, result: Result<(), String>) {
        if result.is_err() {
            self.totals = None;
        } else {
            self.prune.invalidate();
        }
        record(&mut self.issues.open, result, "历史库暂不可用");
    }

    pub fn recovered(&mut self, result: Result<(), String>) {
        if result.is_err() {
            self.totals = None;
        } else if self.issues.recovery.is_some() {
            // A repaired journal can reintroduce old minutes after the previous prune.
            self.prune.invalidate();
        }
        record(&mut self.issues.recovery, result, "部分历史尚未恢复");
    }

    pub fn written(&mut self, result: Result<(), String>) {
        if result.is_err() {
            self.totals = None;
        } else if self.issues.write.is_some() {
            self.prune.invalidate();
        }
        record(&mut self.issues.write, result, "历史写入失败，将重试");
    }

    pub fn prune(
        &mut self,
        now: Instant,
        wall: i64,
        days: i64,
        prune: impl FnOnce(i64) -> Result<usize, String>,
    ) {
        if !self.prune.due(now, days) {
            return;
        }
        let result = prune(retention_cutoff(wall, days));
        // A slow busy-timeout must not consume the next retry interval. Tests
        // can use a future Instant without waiting on wall time.
        self.prune
            .completed(now.max(Instant::now()), result.is_ok());
        if result
            .as_ref()
            .is_ok_and(|removed| *removed == PRUNE_BATCH_ROWS)
        {
            // Continue on the next normal flush, yielding to current history
            // writes and chart requests before deleting another bounded batch.
            self.prune.next = Some(now.max(Instant::now()) + super::FLUSH_EVERY);
        }
        record(
            &mut self.issues.prune,
            result.map(|_| ()),
            "清理历史失败，将重试",
        );
    }

    pub fn query(&mut self, wall: i64, query: impl FnOnce(i64, i64) -> Result<(u64, u64), String>) {
        let (from, to) = day_range(wall);
        match query(from, to) {
            Ok(totals) => {
                self.issues.query = None;
                // A successful SELECT is still incomplete while known writes or
                // recovery are failing. Do not publish a plausible partial total.
                self.totals = self.issues.totals_error().is_none().then_some(totals);
            }
            Err(error) => {
                self.totals = None;
                set_error(
                    &mut self.issues.query,
                    format!("最近24小时历史合计查询失败，将重试：{error}"),
                );
            }
        }
    }

    pub fn totals(&self) -> Option<(u64, u64)> {
        self.totals
    }

    pub fn totals_error(&self) -> Option<String> {
        self.issues.totals_error()
    }

    pub fn error(&self) -> Option<String> {
        self.issues.summary()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_prune_batches_yield_between_flushes_until_cleanup_finishes() {
        let start = Instant::now() + Duration::from_secs(60);
        let mut maintenance = Maintenance::default();
        maintenance.prune(start, 100_000, 30, |_| Ok(PRUNE_BATCH_ROWS));
        maintenance.prune(
            start + super::super::FLUSH_EVERY - Duration::from_secs(1),
            100_000,
            30,
            |_| panic!("must yield between batches"),
        );
        maintenance.prune(start + super::super::FLUSH_EVERY, 100_000, 30, |_| Ok(2));
        maintenance.prune(start + super::super::FLUSH_EVERY * 2, 100_000, 30, |_| {
            panic!("completed cleanup waits an hour")
        });
    }

    #[test]
    fn prune_runs_on_open_and_setting_changes_then_waits_an_hour_after_success() {
        let start = Instant::now() + Duration::from_secs(60);
        let wall = 1_800_000_037;
        let mut maintenance = Maintenance::default();
        maintenance.opened(Ok(()));
        maintenance.recovered(Ok(()));
        maintenance.written(Ok(()));
        maintenance.prune(start, wall, 30, |before| {
            assert_eq!(before, 1_800_000_000 - 30 * 86_400);
            Ok(5)
        });
        for seconds in [5, 30, 3599] {
            maintenance.prune(start + Duration::from_secs(seconds), wall, 30, |_| {
                panic!("unchanged retention must wait until the hourly deadline")
            });
        }
        let changed = start + Duration::from_secs(3599);
        maintenance.prune(changed, wall, 7, |before| {
            assert_eq!(before, 1_800_000_000 - 7 * 86_400);
            Ok(12)
        });
        maintenance.prune(
            changed + PRUNE_EVERY - Duration::from_secs(1),
            wall,
            7,
            |_| panic!("setting change restarts the hourly maintenance interval"),
        );
        maintenance.prune(changed + PRUNE_EVERY, wall, 7, |_| Ok(0));
        assert!(maintenance.error().is_none());
    }

    #[test]
    fn prune_failures_retry_with_capped_backoff_and_success_clears_only_prune_error() {
        let mut maintenance = Maintenance::default();
        let mut now = Instant::now() + Duration::from_secs(60);
        for wait in [30, 60, 120, 240, 300, 300] {
            maintenance.prune(now, 1_800_000_037, 30, |_| Err("locked".into()));
            assert!(maintenance.error().unwrap().contains("清理历史失败"));
            // Routine successful writes and total reads cannot erase this error.
            maintenance.written(Ok(()));
            maintenance.query(1_800_000_037, |_, _| Ok((100, 20)));
            assert_eq!(maintenance.totals(), Some((100, 20)));
            assert!(maintenance.error().unwrap().contains("locked"));
            assert!(maintenance.totals_error().is_none());
            maintenance.prune(now + Duration::from_secs(wait - 1), 0, 30, |_| {
                panic!("failed cleanup must respect its retry deadline")
            });
            now += Duration::from_secs(wait);
        }
        maintenance.recovered(Err("journal damaged".into()));
        maintenance.prune(now, 1_800_000_037, 30, |_| Ok(3));
        assert!(!maintenance.error().unwrap().contains("清理历史失败"));
        assert!(maintenance.error().unwrap().contains("journal damaged"));
        maintenance.prune(now + PRUNE_EVERY - Duration::from_secs(1), 0, 30, |_| {
            panic!("successful retry restores the hourly interval")
        });
    }

    #[test]
    fn settings_changes_and_repaired_pending_history_trigger_immediate_cleanup() {
        let start = Instant::now() + Duration::from_secs(60);
        let mut maintenance = Maintenance::default();
        maintenance.prune(start, 100_000, 30, |_| Err("locked".into()));
        maintenance.prune(start + FLUSH_INTERVAL, 100_000, 1, |_| Ok(1));
        for recovery in [true, false] {
            if recovery {
                maintenance.recovered(Err("retry later".into()));
                maintenance.recovered(Ok(()));
            } else {
                maintenance.written(Err("retry later".into()));
                maintenance.written(Ok(()));
            }
            let mut called = false;
            maintenance.prune(start + FLUSH_INTERVAL * 2, 100_000, 1, |_| {
                called = true;
                Ok(1)
            });
            assert!(
                called,
                "recovered old minutes must not outlive retention for an hour"
            );
        }
    }

    const FLUSH_INTERVAL: Duration = Duration::from_secs(5);

    #[test]
    fn unknown_retention_preserves_old_history_while_maintenance_keeps_recording() {
        use std::time::UNIX_EPOCH;
        use tm_core::AppKey;

        let mut store = Store::open_memory().unwrap();
        let mut pending = Pending::default();
        let mut maintenance = Maintenance::default();
        let now = Instant::now();
        let wall = 1_800_000_000_u64;
        let at = |days_ago: u64| UNIX_EPOCH + Duration::from_secs(wall - days_ago * 86_400);
        for (age, bytes) in [(100, 1), (60, 2), (0, 3)] {
            pending.add(at(age), &[(AppKey::from("app"), bytes, 0)]);
        }
        maintenance.run(&mut store, &mut pending, now, wall as i64, 0, Ok(()));
        assert_eq!(store.row_count().unwrap(), 3);
        assert_eq!(maintenance.totals(), Some((3, 0)));
        maintenance.run(&mut store, &mut pending, now, wall as i64, 90, Ok(()));
        assert_eq!(store.row_count().unwrap(), 2);
        assert_eq!(store.total_between(0, wall as i64).unwrap(), (2, 0));
    }

    #[test]
    fn total_query_failure_discards_old_value_and_all_error_categories_recover_independently() {
        let mut maintenance = Maintenance::default();
        assert_eq!(maintenance.totals(), None);
        maintenance.opened(Err("open locked".into()));
        assert!(maintenance.totals_error().unwrap().contains("open locked"));
        maintenance.opened(Ok(()));
        maintenance.query(100_000, |_, _| Ok((500, 100)));
        assert_eq!(maintenance.totals(), Some((500, 100)));
        maintenance.query(100_005, |_, _| Err("read locked".into()));
        assert_eq!(maintenance.totals(), None);
        assert!(maintenance.totals_error().unwrap().contains("read locked"));
        maintenance.recovered(Err("journal damaged".into()));
        maintenance.written(Err("write locked".into()));
        let error = maintenance.error().unwrap();
        for expected in ["read locked", "journal damaged", "write locked"] {
            assert!(error.contains(expected));
        }
        maintenance.written(Ok(()));
        maintenance.query(100_010, |_, _| Ok((700, 200)));
        assert_eq!(
            maintenance.totals(),
            None,
            "known incomplete recovery is not a valid total"
        );
        assert_eq!(maintenance.error(), maintenance.totals_error());
        assert!(maintenance.error().unwrap().contains("journal damaged"));
        assert!(!maintenance.error().unwrap().contains("locked"));
        maintenance.recovered(Ok(()));
        maintenance.query(100_015, |_, _| Ok((0, 0)));
        assert_eq!(
            maintenance.totals(),
            Some((0, 0)),
            "an empty result is a real zero"
        );
        assert!(maintenance.error().is_none());
        assert!(maintenance.totals_error().is_none());
    }

    #[test]
    fn history_range_uses_exactly_1440_minute_buckets_and_excludes_future_minutes() {
        let minute = 1_800_000_000;
        for second in [0, 1, 59] {
            let (from, to) = day_range(minute + second);
            assert_eq!((from, to), (minute - 86_340, minute + 60));
            assert_eq!((to - from) / 60, 1440);
            assert_eq!(retention_cutoff(minute + second, 1), minute - 86_400);
            let mut maintenance = Maintenance::default();
            maintenance.query(minute + second, |actual_from, actual_to| {
                assert_eq!((actual_from, actual_to), (from, to));
                Ok((0, 0))
            });
        }
        assert_eq!(day_range(minute + 60), (minute - 86_280, minute + 120));
    }

    #[test]
    fn temporary_store_flushes_before_first_prune_applies_new_retention_and_recovers_query_errors()
    {
        use std::time::UNIX_EPOCH;
        use tm_core::AppKey;

        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(&directory.path().join("history.db")).unwrap();
        let wall = 1_800_000_037;
        let minute = 1_800_000_000;
        let at = |seconds: i64| UNIX_EPOCH + Duration::from_secs(seconds as u64);
        for (seconds, amount) in [
            (minute - 31 * 86_400, 100),
            (minute - 10 * 86_400, 200),
            (minute - 7 * 86_400, 300),
            (minute, 400),
            (minute + 60, 500),
        ] {
            store
                .add_deltas(at(seconds), &[(AppKey::from("app"), amount, 0)])
                .unwrap();
        }
        let mut pending = Pending::default();
        pending.add(
            at(minute - 35 * 86_400),
            &[(AppKey::from("late-old"), 99, 0)],
        );
        pending.add(at(minute), &[(AppKey::from("app"), 3, 0)]);
        let mut maintenance = Maintenance::default();
        maintenance.opened(Ok(()));
        let now = Instant::now() + Duration::from_secs(60);
        maintenance.run(&mut store, &mut pending, now, wall, 30, Ok(()));
        assert!(pending.0.is_empty());
        assert_eq!(store.row_count().unwrap(), 4);
        assert_eq!(maintenance.totals(), Some((403, 0)));
        assert!(store
            .totals_between(0, minute - 30 * 86_400)
            .unwrap()
            .is_empty());

        maintenance.run(
            &mut store,
            &mut pending,
            now + FLUSH_INTERVAL,
            wall,
            7,
            Ok(()),
        );
        assert_eq!(store.row_count().unwrap(), 3);
        assert_eq!(
            store
                .total_between(minute - 7 * 86_400, minute - 7 * 86_400 + 60)
                .unwrap(),
            (300, 0),
            "the retention cutoff minute itself must be kept"
        );
        assert_eq!(maintenance.totals(), Some((403, 0)));

        let later_wall = wall + 2 * 86_400;
        let later = now + Duration::from_secs(2 * 86_400);
        maintenance.run(&mut store, &mut pending, later, later_wall, 7, Ok(()));
        assert_eq!(maintenance.totals(), Some((0, 0)));
        assert!(maintenance.error().is_none());

        // A private, schema-less SQLite file exercises real SQL failures without
        // accessing the installed application database or changing its contents.
        let broken_path = directory.path().join("uninitialized.db");
        std::fs::write(&broken_path, []).unwrap();
        let mut broken = Store::open_read_only(&broken_path).unwrap();
        maintenance.opened(Ok(()));
        maintenance.run(&mut broken, &mut pending, later, later_wall, 7, Ok(()));
        assert_eq!(maintenance.totals(), None);
        assert!(maintenance.totals_error().unwrap().contains("合计查询失败"));
        assert!(maintenance.error().unwrap().contains("清理历史失败"));
        maintenance.opened(Ok(()));
        maintenance.run(&mut store, &mut pending, later, later_wall, 7, Ok(()));
        assert_eq!(maintenance.totals(), Some((0, 0)));
        assert!(maintenance.totals_error().is_none());
        assert!(maintenance.error().is_none());
    }
}
