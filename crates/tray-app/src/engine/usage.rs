//! Rolling windows of recorded traffic shared with the statistics tab.
use super::history::{day_range, Maintenance};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use tm_store::{Bucket, Store};

pub const USAGE_MINUTE_SECS: i64 = 60;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Default)]
pub enum UsageRange {
    #[default]
    Hours24,
    Hours12,
    Hours6,
    Hour1,
}

impl UsageRange {
    pub fn hours(self) -> i64 {
        match self {
            Self::Hours24 => 24,
            Self::Hours12 => 12,
            Self::Hours6 => 6,
            Self::Hour1 => 1,
        }
    }
}

type Minute = Option<(u64, u64)>;

#[derive(Debug)]
pub struct AppUsage {
    records: Vec<Bucket>,
    totals: (u64, u64),
    series: OnceLock<Vec<Minute>>,
}

#[derive(Debug)]
pub struct UsageHistory {
    pub range: UsageRange,
    pub from: i64,
    pub to: i64,
    pub apps: BTreeMap<String, AppUsage>,
    all: Vec<Minute>,
    idle: Vec<Minute>,
    totals: (u64, u64),
}

impl UsageHistory {
    pub(crate) fn load(
        store: &Store,
        to: i64,
        range: UsageRange,
    ) -> Result<Self, tm_store::StoreError> {
        let duration = range.hours() * 3600;
        let from = to - duration;
        let mut all = vec![None; (duration / USAGE_MINUTE_SECS) as usize];
        let mut totals = (0, 0);
        let mut apps = BTreeMap::new();
        for (key, records) in store.app_timelines(from, to)? {
            let mut app_totals = (0, 0);
            for bucket in &records {
                let minute = ((bucket.ts - from) / USAGE_MINUTE_SECS) as usize;
                let bytes = (bucket.rx, bucket.tx);
                add_bytes(all[minute].get_or_insert((0, 0)), bytes);
                add_bytes(&mut app_totals, bytes);
            }
            add_bytes(&mut totals, app_totals);
            apps.insert(
                key,
                AppUsage {
                    records,
                    totals: app_totals,
                    series: OnceLock::new(),
                },
            );
        }
        let idle = all.iter().map(|point| point.map(|_| (0, 0))).collect();
        Ok(Self {
            range,
            from,
            to,
            apps,
            all,
            idle,
            totals,
        })
    }

    pub fn app_totals(&self, key: &str) -> (u64, u64) {
        self.apps.get(key).map_or((0, 0), |app| app.totals)
    }

    pub fn all_totals(&self) -> (u64, u64) {
        self.totals
    }

    /// None selects the all-app overview. A selected app is idle in minutes
    /// recorded only by other apps. Minutes with no records remain gaps.
    pub fn series(&self, key: Option<&str>) -> &[Minute] {
        let Some(key) = key else { return &self.all };
        let Some(app) = self.apps.get(key) else {
            return &self.idle;
        };
        app.series.get_or_init(|| {
            let mut points = self.idle.clone();
            for bucket in &app.records {
                let minute = ((bucket.ts - self.from) / USAGE_MINUTE_SECS) as usize;
                points[minute] = Some((bucket.rx, bucket.tx));
            }
            points
        })
    }
}

fn add_bytes(total: &mut (u64, u64), bytes: (u64, u64)) {
    total.0 = total.0.saturating_add(bytes.0);
    total.1 = total.1.saturating_add(bytes.1);
}

type ChartResult = Result<Arc<UsageHistory>, String>;

#[derive(Default)]
struct State {
    range: Option<UsageRange>,
    revision: u64,
    result: Option<ChartResult>,
}

impl State {
    fn current_range(&self, to: i64) -> Option<UsageRange> {
        match &self.result {
            Some(Ok(chart)) if chart.to == to && !chart.apps.is_empty() => Some(chart.range),
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Requests(Arc<Mutex<State>>);

impl Requests {
    pub fn read(&self, range: Option<UsageRange>, wall: i64) -> Option<ChartResult> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if state.range != range {
            state.range = range;
            state.revision = state.revision.wrapping_add(1);
            // A quick return to the same chart can reuse this minute's snapshot.
            let cached = state.current_range(day_range(wall).1);
            if cached.is_none() || (range.is_some() && cached != range) {
                state.result = None;
            }
        }
        range.and_then(|_| state.result.clone())
    }

    pub fn refresh(
        &self,
        store: Option<&Store>,
        maintenance: &Maintenance,
        wall: i64,
        flushed: bool,
    ) {
        self.refresh_with(maintenance, wall, flushed, |to, range| {
            store.map(|db| {
                UsageHistory::load(db, to, range)
                    .map(Arc::new)
                    .map_err(|e| e.to_string())
            })
        });
    }

    fn refresh_with(
        &self,
        maintenance: &Maintenance,
        wall: i64,
        flushed: bool,
        load: impl FnOnce(i64, UsageRange) -> Option<ChartResult>,
    ) {
        let (_, to) = day_range(wall);
        let (revision, range, error) = {
            let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
            let Some(range) = state.range else {
                if state.result.is_some()
                    && (state.current_range(to).is_none() || maintenance.totals_error().is_some())
                {
                    state.result = None;
                }
                return;
            };
            if !flushed && state.result.is_some() {
                return;
            }
            let error = maintenance.totals_error();
            // Nonempty charts refresh once per minute. An empty chart or
            // failed read retries on the next history flush.
            if error.is_none() && state.current_range(to) == Some(range) {
                return;
            }
            (state.revision, range, error)
        };
        // Run SQLite on the storage worker, outside the lock used by UI frames.
        let result = match error {
            Some(error) => Some(Err(error)),
            None => load(to, range),
        };
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if state.revision == revision {
            state.result = result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};
    use tm_core::AppKey;

    #[test]
    fn series_uses_persisted_app_keys_across_midnight_and_preserves_empty_intervals() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("history.db");
        let midnight = 20_000 * 86_400;
        let wall = midnight + 60;
        let (from, to) = day_range(wall);
        {
            let mut store = Store::open(&db).unwrap();
            for (minute, app, rx, tx) in [
                (from - 60, "expired", 99, 99),
                (from, "a", 11, 22),
                (from + 60, "b", 3, 4),
                (from + 120, "b", 5, 6),
                (midnight, "a", 7, 8),
                (to, "future", 77, 77),
            ] {
                store
                    .add_deltas(
                        UNIX_EPOCH + Duration::from_secs(minute as u64),
                        &[(AppKey::from(app), rx, tx)],
                    )
                    .unwrap();
            }
        }
        let reader = Store::open_read_only(&db).unwrap();
        let history = UsageHistory::load(&reader, to, UsageRange::Hours24).unwrap();
        assert_eq!(history.apps.len(), 2);
        let a = history.series(Some("a"));
        assert_eq!(a.len(), 1440);
        assert_eq!(a[..4], [Some((11, 22)), Some((0, 0)), Some((0, 0)), None]);
        assert_eq!(a[1438], Some((7, 8)));
        let all = history.series(None);
        assert_eq!(all[..4], [Some((11, 22)), Some((3, 4)), Some((5, 6)), None]);
        assert_eq!(all[1438], Some((7, 8)));
        assert_eq!(all[1439], None);
    }

    #[test]
    fn subscriptions_retry_failed_reads_and_refresh_the_rolling_day_only_while_visible() {
        let requests = Requests::default();
        let day = Some(UsageRange::Hours24);
        let mut maintenance = Maintenance::default();
        let wall = 1_800_000_000;
        let mut store = Store::open_memory().unwrap();
        requests.refresh(Some(&store), &maintenance, wall, true);
        assert!(requests.read(day, wall).is_none(), "no query while hidden");
        requests.refresh(Some(&store), &maintenance, wall, false);
        assert!(requests.read(day, wall).unwrap().unwrap().apps.is_empty());
        store
            .add_deltas(
                UNIX_EPOCH + Duration::from_secs(wall as u64),
                &[(AppKey::from("a"), 123, 0)],
            )
            .unwrap();
        requests.refresh(Some(&store), &maintenance, wall, true);
        let initial = requests.read(day, wall).unwrap().unwrap();
        assert_eq!(initial.series(None).last(), Some(&Some((123, 0))));
        requests.refresh(Some(&store), &maintenance, wall + 5, true);
        assert!(Arc::ptr_eq(
            &initial,
            &requests.read(day, wall).unwrap().unwrap()
        ));
        maintenance.written(Err("busy".into()));
        requests.refresh(Some(&store), &maintenance, wall + 10, true);
        assert!(requests
            .read(day, wall)
            .unwrap()
            .unwrap_err()
            .contains("busy"));
        maintenance.written(Ok(()));
        requests.refresh(Some(&store), &maintenance, wall + 15, true);
        assert_eq!(
            requests.read(day, wall).unwrap().unwrap().from,
            initial.from
        );
        requests.refresh(Some(&store), &maintenance, wall + 60, true);
        assert_eq!(
            requests.read(day, wall + 60).unwrap().unwrap().from,
            initial.from + 60
        );
        assert!(requests.read(None, wall + 60).is_none());
        requests.refresh(Some(&store), &maintenance, wall + 120, true);
        assert!(requests.read(day, wall + 120).is_none());
    }

    #[test]
    fn reopening_reuses_only_a_healthy_snapshot_for_the_same_minute_and_range() {
        let requests = Requests::default();
        let mut maintenance = Maintenance::default();
        let mut store = Store::open_memory().unwrap();
        let wall = 1_800_000_000;
        let range = Some(UsageRange::Hours24);
        store
            .add_deltas(
                UNIX_EPOCH + Duration::from_secs(wall as u64),
                &[(AppKey::from("Browser"), 30, 70)],
            )
            .unwrap();
        assert!(requests.read(range, wall).is_none());
        requests.refresh(Some(&store), &maintenance, wall, true);
        let original = requests.read(range, wall).unwrap().unwrap();
        assert!(requests.read(None, wall).is_none());
        requests.refresh_with(&maintenance, wall + 5, true, |_, _| {
            panic!("query while hidden")
        });
        let reopened = requests.read(range, wall + 10).unwrap().unwrap();
        assert!(Arc::ptr_eq(&original, &reopened));
        requests.refresh_with(&maintenance, wall + 15, true, |_, _| {
            panic!("duplicate query")
        });

        assert!(requests.read(None, wall + 20).is_none());
        maintenance.written(Err("busy".into()));
        requests.refresh(Some(&store), &maintenance, wall + 25, true);
        assert!(requests.read(range, wall + 30).is_none());
        requests.refresh(Some(&store), &maintenance, wall + 30, false);
        assert!(requests.read(range, wall + 30).unwrap().is_err());

        maintenance.written(Ok(()));
        requests.refresh(Some(&store), &maintenance, wall + 35, true);
        requests.read(None, wall + 40);
        assert!(requests.read(Some(UsageRange::Hours6), wall + 45).is_none());
        requests.read(range, wall + 50);
        requests.refresh(Some(&store), &maintenance, wall + 50, false);
        requests.read(None, wall + 55);
        assert!(requests.read(range, wall + 60).is_none());
    }

    #[test]
    fn each_range_keeps_each_recorded_minute_separate() {
        let to = 1_800_000_060;
        for (range, hours, len) in [
            (UsageRange::Hours24, 24, 1440),
            (UsageRange::Hours12, 12, 720),
            (UsageRange::Hours6, 6, 360),
            (UsageRange::Hour1, 1, 60),
        ] {
            let from = to - hours * 3600;
            let mut store = Store::open_memory().unwrap();
            for (minute, bytes) in [
                (from - 60, 512),
                (from, 1),
                (from + 60, 2),
                (to - 60, 4),
                (to, 1024),
            ] {
                store
                    .add_deltas(
                        UNIX_EPOCH + Duration::from_secs(minute as u64),
                        &[(AppKey::from("app"), bytes, bytes * 2)],
                    )
                    .unwrap();
            }
            let chart = UsageHistory::load(&store, to, range).unwrap();
            assert_eq!((chart.from, chart.to, chart.range), (from, to, range));
            let mut expected = vec![None; len];
            expected[0] = Some((1, 2));
            expected[1] = Some((2, 4));
            expected[len - 1] = Some((4, 8));
            assert_eq!(chart.series(None), expected);
            assert_eq!(chart.series(Some("app")), expected);
        }
    }

    #[test]
    fn app_lines_use_exact_keys_and_only_the_overview_sums_apps() {
        let mut store = Store::open_memory().unwrap();
        let from = 1_800_000_000;
        let cap = i64::MAX as u64;
        for (offset, app, rx, tx) in [
            (0, "/A/Mail.app", cap, 1),
            (0, "Notes", cap, 3),
            (0, "Music", 30, 5),
            (0, "/B/Mail.app", 2, 80),
            (60, "/A/Mail.app", 11, cap),
            (60, "Notes", 0, cap),
            (60, "Music", 23, cap),
            (120, "/B/Mail.app", 100, 200),
        ] {
            store
                .add_deltas(
                    UNIX_EPOCH + Duration::from_secs((from + offset) as u64),
                    &[(AppKey::from(app), rx, tx)],
                )
                .unwrap();
        }
        let chart = UsageHistory::load(&store, from + 3600, UsageRange::Hour1).unwrap();
        assert_eq!(
            chart.series(Some("/A/Mail.app"))[..4],
            [Some((cap, 1)), Some((11, cap)), Some((0, 0)), None]
        );
        assert_eq!(
            chart.series(Some("/B/Mail.app"))[..4],
            [Some((2, 80)), Some((0, 0)), Some((100, 200)), None]
        );
        assert_eq!(
            chart.series(Some("absent"))[..4],
            [Some((0, 0)), Some((0, 0)), Some((0, 0)), None]
        );
        assert_eq!(chart.app_totals("/A/Mail.app"), (cap + 11, cap + 1));
        assert_eq!(chart.app_totals("/B/Mail.app"), (102, 280));
        assert_eq!(chart.app_totals("absent"), (0, 0));
        assert_eq!(chart.all_totals(), (u64::MAX, u64::MAX));
        assert_eq!(
            chart.series(None)[..4],
            [
                Some((u64::MAX, 89)),
                Some((34, u64::MAX)),
                Some((100, 200)),
                None
            ]
        );
    }

    #[test]
    fn changing_range_discards_inflight_reads_even_if_the_user_switches_back() {
        let requests = Requests::default();
        let history = Maintenance::default();
        let store = Store::open_memory().unwrap();
        let wall = 1_800_000_000;
        let short = Some(UsageRange::Hour1);
        let long = Some(UsageRange::Hours24);
        assert!(requests.read(short, wall).is_none());
        requests.refresh_with(&history, wall, false, |_, range| {
            assert_eq!(range, UsageRange::Hour1);
            assert!(requests.read(long, wall).is_none());
            assert!(requests.read(short, wall).is_none());
            Some(Err("obsolete read".into()))
        });
        assert!(requests.read(short, wall).is_none());
        requests.refresh(Some(&store), &history, wall, false);
        assert_eq!(
            requests.read(short, wall).unwrap().unwrap().range,
            UsageRange::Hour1
        );
        assert!(
            requests.read(long, wall).is_none(),
            "old series must disappear before the next sample"
        );
        requests.refresh(Some(&store), &history, wall, false);
        let chart = requests.read(long, wall).unwrap().unwrap();
        assert!(chart.apps.is_empty());
        assert_eq!(chart.range, UsageRange::Hours24);
    }
}
