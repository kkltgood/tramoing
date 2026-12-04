//! 后台采样、原始字节记账、按时间推进的窗口和可重试的历史写入。
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tm_core::{AppKey, AppRate, RateCalculator, WindowTracker, MAX_SLOTS};
use tm_sampler::{CounterSession, MockSampler, Sampler, SamplerError};
use tm_store::Store;

const FLUSH_EVERY: Duration = Duration::from_secs(5);
const STALE_AFTER: Duration = Duration::from_secs(4);
const RESTART_AFTER: Duration = Duration::from_secs(15);
const NOTIFY_AFTER: Duration = Duration::from_secs(30);
pub const TREND_SAMPLES: usize = 60;
type Deltas = Vec<(AppKey, u64, u64)>;

/// Kept by the engine so a replacement sampler can resume the same helper's
/// counters. Clearing visible rates during a failure must not erase this baseline.
#[derive(Default)]
struct CounterContinuity {
    previous: Option<CounterSession>,
    restarted: bool,
    source_clock: Option<(u64, Instant)>,
    last_observed: Option<Instant>,
}

impl CounterContinuity {
    fn restarted(&mut self) {
        self.restarted = true;
    }

    fn needs_reset(&mut self, current: Option<CounterSession>, source_reset: bool) -> bool {
        let reset = match (self.previous, current) {
            (Some(previous), Some(current)) => {
                // A transport reset alone does not reset counters. Identity and
                // position must both agree before overriding that conservative hint.
                previous.id != current.id
                    || current.sequence < previous.sequence
                    || match (previous.sampled_at_us, current.sampled_at_us) {
                        (Some(previous), Some(current)) => current < previous,
                        (None, None) => false,
                        _ => true,
                    }
            }
            (None, None) => self.restarted || source_reset,
            _ => true,
        };
        self.previous = current;
        self.restarted = false;
        if reset {
            self.source_clock = None;
        }
        reset
    }

    fn source_time(&mut self, mapped: Option<Instant>, received_at: Instant) -> Option<Instant> {
        let Some(at) = self.previous.and_then(|session| session.sampled_at_us) else {
            return mapped;
        };
        // The transport's first-frame delay can change after reconnect. Keep
        // the raw-source anchor beside the retained counter baseline, including
        // when the sampler object is replaced, so that rate intervals cannot
        // shrink to the difference between two unrelated transport anchors.
        let (base, anchor) = *self
            .source_clock
            .get_or_insert((at, mapped.unwrap_or(received_at)));
        anchor.checked_add(Duration::from_micros(at.checked_sub(base)?))
    }

    fn observe(
        &mut self,
        session: Option<CounterSession>,
        source_reset: bool,
        mapped: Option<Instant>,
        received_at: Instant,
        wall: SystemTime,
    ) -> (bool, SampleTimes, Instant) {
        let previous_session = self.previous;
        let reset = self.needs_reset(session, source_reset);
        let times = sample_times(self.source_time(mapped, received_at), received_at, wall);
        let previous_at = self.last_observed.replace(times.observed);
        // A cumulative gap has no per-second breakdown. A rolling window may
        // include those bytes only while it covers the entire observed interval.
        let window_at = match (previous_at, previous_session, session) {
            (Some(previous), Some(last), Some(current))
                if !reset
                    && (source_reset
                        || current.sequence.saturating_sub(last.sequence) > 1
                        || times.observed.saturating_duration_since(previous) >= STALE_AFTER) =>
            {
                previous
            }
            _ => times.observed,
        };
        (reset, times, window_at)
    }
}

struct SamplerIssue {
    level: log::Level,
    message: String,
}

/// 缺帧先显示恢复状态，留出一次自动重连的机会，再通知持续故障。
/// 重建采样器不代表采集恢复；只有成功帧才能重置累计失采时间。
struct SamplerHealth {
    last_good: Instant,
    attempt_started: Instant,
    issue: Option<SamplerIssue>,
    timeout_issue: bool,
}

impl SamplerHealth {
    fn new(now: Instant) -> Self {
        Self {
            last_good: now,
            attempt_started: now,
            issue: None,
            timeout_issue: false,
        }
    }

    fn started(&mut self, now: Instant) {
        self.attempt_started = now;
    }

    fn recovered(&mut self, now: Instant) {
        if self.issue.take().is_some() {
            log::info!(target: "tramoing::sampler", "采集已恢复");
        }
        self.last_good = now;
        self.timeout_issue = false;
    }

    fn error(&self) -> Option<&str> {
        self.issue.as_ref().map(|issue| issue.message.as_str())
    }

    fn record(&mut self, level: log::Level, message: String) {
        if !self
            .issue
            .as_ref()
            .is_some_and(|issue| issue.level == level && issue.message == message)
        {
            log::log!(target: "tramoing::sampler", level, "{message}");
            self.issue = Some(SamplerIssue { level, message });
        }
    }

    fn failed(&mut self, message: String) {
        self.timeout_issue = false;
        self.record(log::Level::Error, message);
    }

    fn timed_out(&mut self, now: Instant) -> bool {
        let elapsed = now.duration_since(self.last_good);
        // 等待新帧不能覆盖已报告的连接、权限或协议错误。
        if elapsed >= STALE_AFTER && (self.issue.is_none() || self.timeout_issue) {
            self.timeout_issue = true;
            if elapsed >= NOTIFY_AFTER {
                self.record(
                    log::Level::Error,
                    "采集持续中断，自动重连尚未恢复，请检查采集助手".into(),
                );
            } else {
                self.record(log::Level::Warn, "采集暂时中断，正在重新连接".into());
            }
        }
        now.duration_since(self.last_good.max(self.attempt_started)) >= RESTART_AFTER
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SampleTimes {
    source: Instant,
    observed: Instant,
    wall: SystemTime,
}

impl SampleTimes {
    fn wall_at(&self, at: Instant) -> SystemTime {
        self.wall
            .checked_sub(self.observed.saturating_duration_since(at))
            .unwrap_or(UNIX_EPOCH)
    }
}

/// 将源单调时间映射到本机日历时间，积压帧不能被记入消费时的分钟。
/// Windows 跨进程锚点可能因首帧延迟暂时超前；限制窗口落点，但保留源间隔算速率。
fn sample_times(
    source: Option<Instant>,
    received_at: Instant,
    received_wall: SystemTime,
) -> SampleTimes {
    let source = source.unwrap_or(received_at);
    let observed = source.min(received_at);
    let wall = received_wall
        .checked_sub(received_at.duration_since(observed))
        .unwrap_or(UNIX_EPOCH);
    SampleTimes {
        source,
        observed,
        wall,
    }
}

#[derive(Debug, Clone, Default)]
pub struct WindowedRates {
    pub min1: Vec<AppRate>,
    pub min5: Vec<AppRate>,
    pub hour1: Vec<AppRate>,
    /// 提醒直接使用观测到的字节数，启动预热期也不会放大。
    pub min10_bytes: Deltas,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// UI recovery must be confirmed by a snapshot newer than its error notice.
    pub published_at: Option<Instant>,
    pub rates: Vec<AppRate>,
    pub windowed: WindowedRates,
    pub total_rx: f64,
    pub total_tx: f64,
    /// 最近的成功采样点，由采样线程维护，面板收起时也继续更新。
    pub trend: Vec<[f64; 2]>,
    pub session_rx: u64,
    pub session_tx: u64,
    /// None means the history total is unavailable or known to be incomplete;
    /// Some((0, 0)) is a successfully queried empty 24-hour window.
    pub day_totals: Option<(u64, u64)>,
    pub day_error: Option<String>,
    pub error: Option<String>,
    /// Partial-source diagnostics do not invalidate the successfully sampled rates.
    pub warning: Option<String>,
    pub mock: bool,
    pub store_error: Option<String>,
}

pub mod connections;
mod history;
mod storage;
mod usage;
pub use usage::{UsageHistory, UsageRange, USAGE_MINUTE_SECS};

/// App 持有线程所有权。正常退出时先回收采集器，再等待历史线程处理最后一批。
pub struct Engine {
    latest: Arc<Mutex<Option<Snapshot>>>,
    usage: usage::Requests,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
    pub connections: connections::Requests,
}

impl Engine {
    pub fn usage_history(
        &self,
        range: Option<UsageRange>,
    ) -> Option<Result<Arc<UsageHistory>, String>> {
        self.usage.read(range, unix_now())
    }

    pub fn try_recv(&self) -> Result<Snapshot, mpsc::TryRecvError> {
        self.latest
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .ok_or_else(|| {
                if self
                    .worker
                    .as_ref()
                    .is_some_and(|worker| worker.is_finished())
                {
                    mpsc::TryRecvError::Disconnected
                } else {
                    mpsc::TryRecvError::Empty
                }
            })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 按采样发生的分钟合并；写失败时保留原时间，成功提交后才移除。
#[derive(Default)]
struct Pending(BTreeMap<i64, BTreeMap<AppKey, (u64, u64)>>, usize, usize);

#[derive(serde::Serialize, serde::Deserialize)]
struct Recovery {
    id: String,
    minutes: Vec<RecoveryMinute>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RecoveryMinute {
    minute: u64,
    apps: Vec<(String, u64, u64)>,
}

impl Pending {
    fn save_recovery_to(&self, dir: &std::path::Path) -> Result<(), String> {
        use std::sync::atomic::AtomicU64;
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        if self.0.is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = format!(
            "{stamp}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        );
        let recovery = Recovery {
            id: id.clone(),
            minutes: self
                .0
                .iter()
                .map(|(minute, apps)| RecoveryMinute {
                    minute: *minute as u64,
                    apps: apps
                        .iter()
                        .map(|(app, (rx, tx))| (app.as_str().to_owned(), *rx, *tx))
                        .collect(),
                })
                .collect(),
        };
        // An unsuccessful write must leave no partial .json and must not consume
        // the in-memory batch. Only committed files participate in recovery.
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, &recovery).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist_noclobber(dir.join(format!("{id}.json")))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
fn recover_pending_from(store: &mut Store, dir: &std::path::Path) -> Result<(), String> {
    recover_pending_until(store, dir, || false)
}

fn recover_pending_until(
    store: &mut Store,
    dir: &std::path::Path,
    stopped: impl Fn() -> bool,
) -> Result<(), String> {
    if !dir.exists() {
        return Ok(());
    }
    let mut errors = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        if stopped() {
            return Err("恢复暂停，未完成的日志保留在磁盘".into());
        }
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Err(error) = recover_file(store, &path) {
            // Quarantine malformed content once. Transient read/SQLite failures
            // must remain retryable, and one damaged file must not hide healthy
            // history totals indefinitely.
            if error.corrupt {
                match quarantine_recovery(&path) {
                    Ok(quarantined) => {
                        log::warn!(target: "tramoing::store", "恢复日志损坏，已隔离到 {}：{}", quarantined.display(), error.message);
                        continue;
                    }
                    Err(quarantine_error) => {
                        if errors.len() < 8 {
                            errors
                                .push(format!("{}：隔离失败：{quarantine_error}", path.display()));
                        }
                        continue;
                    }
                }
            }
            if errors.len() < 8 {
                errors.push(format!("{}：{}", path.display(), error.message));
            }
            // SQLite failures affect the remaining journals too. Retry on the
            // next cycle instead of paying one busy timeout for every file.
            if error.database {
                break;
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

struct RecoveryError {
    message: String,
    database: bool,
    corrupt: bool,
}

impl RecoveryError {
    fn file(error: impl std::fmt::Display) -> Self {
        Self {
            message: error.to_string(),
            database: false,
            corrupt: false,
        }
    }
    fn database(error: impl std::fmt::Display) -> Self {
        Self {
            message: error.to_string(),
            database: true,
            corrupt: false,
        }
    }

    fn corrupt(error: impl std::fmt::Display) -> Self {
        Self {
            message: error.to_string(),
            database: false,
            corrupt: true,
        }
    }
}

fn quarantine_recovery(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    // The storage worker exclusively owns recovery files. Keep every earlier
    // quarantine, including when a repaired file is copied back for replay.
    for index in 0u64.. {
        let extension = if index == 0 {
            "bad".to_owned()
        } else {
            format!("{index}.bad")
        };
        let destination = path.with_extension(extension);
        if !destination.try_exists()? {
            std::fs::rename(path, &destination)?;
            return Ok(destination);
        }
    }
    unreachable!()
}

fn recover_file(store: &mut Store, path: &std::path::Path) -> Result<(), RecoveryError> {
    let file = std::fs::File::open(path).map_err(RecoveryError::file)?;
    let recovery: Recovery = serde_json::from_reader(file).map_err(|error| {
        if error.is_io() {
            RecoveryError::file(error)
        } else {
            RecoveryError::corrupt(error)
        }
    })?;
    // 先验证整份日志，异常时间戳不能让采样线程 panic 或写入负数分钟。
    for minute in &recovery.minutes {
        if minute.minute > i64::MAX as u64
            || UNIX_EPOCH
                .checked_add(Duration::from_secs(minute.minute))
                .is_none()
        {
            return Err(RecoveryError::corrupt("恢复日志包含无效时间戳"));
        }
    }
    for RecoveryMinute { minute, apps } in recovery.minutes {
        let deltas: Deltas = apps
            .into_iter()
            .map(|(app, rx, tx)| (AppKey::new(app), rx, tx))
            .collect();
        store
            .add_recovered_deltas(
                UNIX_EPOCH + Duration::from_secs(minute),
                &deltas,
                &format!("{}:{minute}", recovery.id),
            )
            .map_err(RecoveryError::database)?;
    }
    std::fs::remove_file(path).map_err(RecoveryError::file)?;
    Ok(())
}

impl Pending {
    #[cfg(test)]
    fn add(&mut self, at: SystemTime, deltas: &[(AppKey, u64, u64)]) {
        assert_eq!(self.add_bounded(at, deltas), (0, 0));
    }

    /// Bound both record count and app-key storage. Existing records can keep
    /// accumulating while a full queue waits for the storage worker to recover.
    fn add_bounded(&mut self, at: SystemTime, deltas: &[(AppKey, u64, u64)]) -> (u64, u64) {
        let minute = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64 / 60 * 60;
        let mut lost = (0u64, 0u64);
        for (app, rx, tx) in deltas {
            if *rx == 0 && *tx == 0 {
                continue;
            }
            let exists = self
                .0
                .get(&minute)
                .is_some_and(|apps| apps.contains_key(app));
            if !exists {
                if self.1 >= storage::MAX_BATCH_RECORDS
                    || self.2.saturating_add(app.as_str().len()) > storage::MAX_BATCH_KEY_BYTES
                {
                    lost.0 = lost.0.saturating_add(*rx);
                    lost.1 = lost.1.saturating_add(*tx);
                    continue;
                }
                self.1 += 1;
                self.2 += app.as_str().len();
            }
            let entry = self
                .0
                .entry(minute)
                .or_default()
                .entry(app.clone())
                .or_default();
            entry.0 = entry.0.saturating_add(*rx);
            entry.1 = entry.1.saturating_add(*tx);
        }
        lost
    }

    fn flush(&mut self, store: &mut Store) -> Result<(), tm_store::StoreError> {
        while let Some((&minute, apps)) = self.0.first_key_value() {
            let deltas: Deltas = apps
                .iter()
                .map(|(k, (rx, tx))| (k.clone(), *rx, *tx))
                .collect();
            store.add_deltas(UNIX_EPOCH + Duration::from_secs(minute as u64), &deltas)?;
            if let Some(apps) = self.0.remove(&minute) {
                self.1 -= apps.len();
                self.2 -= apps.keys().map(|app| app.as_str().len()).sum::<usize>();
            }
        }
        Ok(())
    }
}

pub fn spawn<F>(on_change: F, retention_days: Arc<AtomicI64>) -> Engine
where
    F: Fn() + Send + 'static,
{
    let mock = std::env::var_os("TM_FORCE_MOCK").is_some();
    spawn_with(on_change, mock, move |usage| {
        storage::Client::spawn(mock, db_path(), retention_days, usage)
    })
}

fn spawn_with<F>(
    on_change: F,
    mock: bool,
    storage: impl FnOnce(usage::Requests) -> storage::Client + Send + 'static,
) -> Engine
where
    F: Fn() + Send + 'static,
{
    // UI 只需要最新快照。隐藏窗口或主线程暂时阻塞时不积压整小时的应用列表。
    let latest = Arc::new(Mutex::new(None));
    let output = latest.clone();
    let usage = usage::Requests::default();
    let usage_worker = usage.clone();
    let connections = connections::Requests::default();
    let mut connection_worker = connections::Worker::new(connections.clone());
    let (stop, stop_rx) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("sampler".into())
        .spawn(move || {
            let mut sampler: Option<Box<dyn Sampler>> = None;
            let mut calc = RateCalculator::new();
            let mut continuity = CounterContinuity::default();
            let mut tracker = WindowTracker::new(MAX_SLOTS);
            let mut storage = storage(usage_worker);
            let mut last_sweep = Instant::now();
            let mut health = SamplerHealth::new(Instant::now());
            let mut sample_warning = None;
            let mut retry_at = Instant::now();
            let mut backoff = 1u64;
            let mut trend = VecDeque::with_capacity(TREND_SAMPLES);
            let mut windowed = WindowedRates::default();
            let mut windows_refreshed = Instant::now() - Duration::from_secs(1);

            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                if sampler.is_none() && Instant::now() >= retry_at {
                    match build_sampler(mock) {
                        Ok(s) => {
                            continuity.restarted();
                            calc.set_new_counters_start_at_zero(s.counters_start_at_zero());
                            sampler = Some(s);
                            health.started(Instant::now());
                        }
                        Err(e) => {
                            health.failed(e.to_string());
                            retry_at = Instant::now() + Duration::from_secs(backoff);
                            backoff = (backoff * 2).min(30);
                        }
                    }
                }

                let mut rates = None;
                if let Some(s) = sampler.as_mut() {
                    match s.sample() {
                        Ok(samples) => {
                            let source_reset = s.take_reset();
                            let received_at = Instant::now();
                            let (reset, times, window_at) = continuity.observe(
                                s.counter_session(),
                                source_reset,
                                s.sampled_at(),
                                received_at,
                                SystemTime::now(),
                            );
                            if reset {
                                calc.reset_baseline();
                                trend.clear();
                            }
                            health.recovered(received_at);
                            sample_warning = s.warning();
                            backoff = 1;
                            rates = Some(calc.update(times.source, &samples));
                            let deltas = calc.take_deltas();
                            tracker.push_at(window_at, &deltas);
                            // Unknown gap bytes use the same conservative start
                            // time as rolling windows, rather than a false spike
                            // in the minute when the transport reconnects.
                            storage.record(times.wall_at(window_at), &deltas);
                        }
                        Err(SamplerError::Timeout) => {
                            let restart = health.timed_out(Instant::now());
                            if health.error().is_some() {
                                calc.clear_rates();
                            }
                            if restart {
                                sampler = None;
                                retry_at = Instant::now() + Duration::from_secs(backoff);
                                backoff = (backoff * 2).min(30);
                            }
                        }
                        Err(e) => {
                            health.failed(e.to_string());
                            calc.clear_rates();
                            sampler = None;
                            retry_at = Instant::now() + Duration::from_secs(backoff);
                            backoff = (backoff * 2).min(30);
                        }
                    }
                } else if stop_rx.recv_timeout(Duration::from_millis(200)).is_ok() {
                    break;
                }
                tracker.push_at(Instant::now(), &[]);

                // Windows enumerates OS owner-PID tables independently of the
                // traffic helper; keep that potentially slow query off sampling.
                #[cfg(windows)]
                if !mock {
                    connection_worker.refresh_async(|app| {
                        tm_windows::connections::for_app(app).map_err(|e| e.to_string())
                    });
                }
                let query_sampler = mock || !cfg!(windows);
                if query_sampler {
                    connection_worker.refresh(|app| {
                        if let Some(message) = health.error() {
                            return Err(message.to_owned());
                        }
                        sampler
                            .as_mut()
                            .ok_or_else(|| "采集器暂不可用".to_owned())?
                            .connections(app)
                            .map_err(|e| e.to_string())
                    });
                }

                storage.tick();
                let history = storage.status();
                // In-memory tracker cleanup is independent of retention changes
                // and database retries, so those cannot amplify its scan cost.
                if last_sweep.elapsed() >= Duration::from_secs(3600) {
                    tracker.sweep_idle(MAX_SLOTS);
                    last_sweep = Instant::now();
                }

                let (total_rx, total_tx) = calc.total_bps();
                if health.error().is_some() {
                    // 中断前后的点不连接，避免把缺失采样画成连续的流量。
                    trend.clear();
                } else if rates.is_some() {
                    if trend.len() == TREND_SAMPLES {
                        trend.pop_front();
                    }
                    trend.push_back([total_rx, total_tx]);
                }
                let (session_rx, session_tx) = calc.session_total();
                // During reconnect backoff we wake at 5 Hz. Expiration still
                // advances once per second without sorting unchanged app lists
                // on every retry wakeup.
                if rates.is_some() || windows_refreshed.elapsed() >= Duration::from_secs(1) {
                    windowed = WindowedRates {
                        min1: to_rates(tracker.rates(60)),
                        min5: to_rates(tracker.rates(300)),
                        hour1: to_rates(tracker.rates(3600)),
                        min10_bytes: tracker.bytes(600),
                    };
                    windows_refreshed = Instant::now();
                }
                let snapshot = Snapshot {
                    published_at: Some(Instant::now()),
                    rates: rates.unwrap_or_else(|| calc.snapshot()),
                    windowed: windowed.clone(),
                    total_rx,
                    total_tx,
                    trend: trend.iter().copied().collect(),
                    session_rx,
                    session_tx,
                    day_totals: history.totals,
                    day_error: history.totals_error,
                    error: health.error().map(str::to_owned),
                    warning: sample_warning.clone(),
                    mock,
                    store_error: history.error,
                };
                *output.lock().unwrap_or_else(|error| error.into_inner()) = Some(snapshot);
                on_change();
            }
            // Release the collector before waiting for storage shutdown. The
            // latter drains accepted batches and persists anything SQLite rejects.
            drop(sampler);
            storage.finish();
        })
        .expect("无法启动采样线程");
    Engine {
        latest,
        usage,
        stop,
        worker: Some(worker),
        connections,
    }
}

fn set_error(slot: &mut Option<String>, message: String) {
    if slot.as_ref() != Some(&message) {
        log_error(&message);
    }
    *slot = Some(message);
}

fn log_error(message: &str) {
    log::error!(target: "tramoing::store", "{message}");
}

fn to_rates(rows: Vec<(AppKey, f64, f64)>) -> Vec<AppRate> {
    rows.into_iter()
        .map(|(app, rx_bps, tx_bps)| AppRate {
            app,
            rx_bps,
            tx_bps,
            rx_session: 0,
            tx_session: 0,
        })
        .collect()
}

pub fn db_path() -> std::path::PathBuf {
    std::env::var_os("TM_DB_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(tm_store::default_path)
}

fn open_store(mock: bool, path: &std::path::Path) -> Result<Store, tm_store::StoreError> {
    if mock {
        #[cfg(debug_assertions)]
        if crate::ui_capture::enabled()
            && std::env::var("TM_CAPTURE_STATE").as_deref() == Ok("settings-statistics")
        {
            return crate::ui_capture::statistics_store();
        }
        Store::open_memory()
    } else {
        Store::open_with_busy_timeout(path, Duration::from_millis(100))
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn build_sampler(mock: bool) -> Result<Box<dyn Sampler>, SamplerError> {
    if mock {
        return Ok(Box::new(MockSampler::new()));
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(tm_macos::NettopSampler::spawn()?))
    }
    #[cfg(windows)]
    {
        Ok(Box::new(tm_windows::WindowsSampler::spawn()?))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err(SamplerError::Unsupported("网络采集"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter_session(id: u8, sequence: u64) -> Option<CounterSession> {
        Some(CounterSession {
            id: [id; 16],
            sequence,
            sampled_at_us: Some(sequence * 1_000_000),
        })
    }

    #[test]
    fn recovered_bytes_expire_from_windows_at_the_start_of_the_gap() {
        for transport_reset in [false, true] {
            let start = Instant::now();
            let mut continuity = CounterContinuity::default();
            let mut tracker = WindowTracker::default();
            let mut calc = RateCalculator::new();
            let mut pending = Pending::default();
            let app = AppKey::from("browser");
            let transferred = 150 * 1024 * 1024;
            for (second, bytes, reconnect) in [
                (0, 0, false),
                (721, transferred, transport_reset),
                (722, transferred + 1024, false),
            ] {
                let at = start + Duration::from_secs(second);
                let wall = UNIX_EPOCH + Duration::from_secs(second);
                let (reset, times, window_at) =
                    continuity.observe(counter_session(1, second), reconnect, Some(at), at, wall);
                if reset {
                    calc.reset_baseline();
                }
                calc.update(
                    times.source,
                    &[tm_core::ProcSample::new(1, "browser", bytes, 0)],
                );
                let deltas = calc.take_deltas();
                tracker.push_at(window_at, &deltas);
                tracker.push_at(times.observed, &[]);
                pending.add(times.wall_at(window_at), &deltas);
            }
            for seconds in [60, 300, 600] {
                assert_eq!(tracker.bytes(seconds), vec![(app.clone(), 1024, 0)]);
            }
            assert_eq!(
                tracker.bytes(3600),
                vec![(app.clone(), transferred + 1024, 0)]
            );
            assert_eq!(calc.session_total(), (transferred + 1024, 0));
            assert_eq!(pending.0[&0][&app], (transferred, 0));
            assert_eq!(pending.0[&720][&app], (1024, 0));
        }
    }

    #[test]
    fn reconnect_keeps_the_original_source_anchor_for_rates_and_replayed_frames() {
        // The first connection was delayed by 900ms. After reconnect the
        // sampler maps source=2s to local=2.01s instead of the original 2.9s.
        // Also cover a new sampler object, both immediately and after a 15s stall.
        for (recreate_sampler, resumed_second) in [(false, 2), (true, 2), (true, 17)] {
            let start = Instant::now();
            let mut continuity = CounterContinuity::default();
            let mut calc = RateCalculator::with_smoothing(1.0);
            calc.set_new_counters_start_at_zero(true);
            let feed = |continuity: &mut CounterContinuity,
                        calc: &mut RateCalculator,
                        second: u64,
                        mapped_ms: u64,
                        source_reset: bool| {
                let mapped = start + Duration::from_millis(mapped_ms);
                let reset = continuity.needs_reset(counter_session(1, second), source_reset);
                if reset {
                    calc.reset_baseline();
                }
                let source = continuity.source_time(Some(mapped), mapped);
                let times = sample_times(source, mapped, UNIX_EPOCH + Duration::from_secs(1_000));
                calc.update(
                    times.source,
                    &[tm_core::ProcSample::new(1, "app", second * 10_000, 0)],
                );
                assert!(times.observed <= mapped);
                assert!(times.wall <= UNIX_EPOCH + Duration::from_secs(1_000));
                (reset, times.source)
            };
            continuity.restarted();
            assert!(feed(&mut continuity, &mut calc, 0, 900, true).0);
            assert!(!feed(&mut continuity, &mut calc, 1, 1_900, false).0);
            assert_eq!(calc.total_bps(), (10_000.0, 0.0));
            assert_eq!(calc.take_deltas(), vec![(AppKey::from("app"), 10_000, 0)]);
            calc.clear_rates();
            if recreate_sampler {
                continuity.restarted();
            }
            let (reset, resumed_at) = feed(
                &mut continuity,
                &mut calc,
                resumed_second,
                resumed_second * 1_000 + 10,
                true,
            );
            assert!(!reset);
            assert_eq!(
                resumed_at,
                start + Duration::from_millis(resumed_second * 1_000 + 900)
            );
            assert_eq!(calc.total_bps(), (10_000.0, 0.0));
            assert_eq!(
                calc.take_deltas(),
                vec![(AppKey::from("app"), (resumed_second - 1) * 10_000, 0)]
            );
            // A replay gets a later arrival/transport anchor but the same source
            // instant. It cannot advance RateCalculator's retained baseline.
            let (_, replay_at) = feed(
                &mut continuity,
                &mut calc,
                resumed_second,
                resumed_second * 1_000 + 500,
                true,
            );
            assert_eq!(replay_at, resumed_at);
            assert!(calc.take_deltas().is_empty());
            feed(
                &mut continuity,
                &mut calc,
                resumed_second + 1,
                (resumed_second + 1) * 1_000 + 10,
                false,
            );
            assert_eq!(calc.total_bps(), (10_000.0, 0.0));
            assert_eq!(calc.take_deltas(), vec![(AppKey::from("app"), 10_000, 0)]);
            assert_eq!(calc.session_total(), ((resumed_second + 1) * 10_000, 0));
        }
    }

    #[test]
    fn changed_or_unknown_session_discards_the_previous_source_anchor_with_its_baseline() {
        for replacement in [counter_session(2, 10), counter_session(1, 0), None] {
            let start = Instant::now();
            let mut continuity = CounterContinuity::default();
            let mut calc = RateCalculator::with_smoothing(1.0);
            assert!(continuity.needs_reset(counter_session(1, 10), true));
            let old_anchor = start + Duration::from_millis(900);
            let source = continuity
                .source_time(Some(old_anchor), old_anchor)
                .unwrap();
            calc.update(source, &[tm_core::ProcSample::new(1, "app", 10_000, 0)]);
            assert!(!continuity.needs_reset(counter_session(1, 11), false));
            let previous_at = start + Duration::from_millis(1_900);
            let source = continuity
                .source_time(Some(previous_at), previous_at)
                .unwrap();
            calc.update(source, &[tm_core::ProcSample::new(1, "app", 20_000, 0)]);
            assert_eq!(calc.session_total(), (10_000, 0));

            continuity.restarted();
            assert!(continuity.needs_reset(replacement, true));
            calc.reset_baseline();
            let new_anchor = start + Duration::from_millis(2_010);
            let source = continuity
                .source_time(Some(new_anchor), new_anchor)
                .unwrap();
            assert_eq!(source, new_anchor);
            calc.update(source, &[tm_core::ProcSample::new(1, "app", 70_000, 0)]);
            assert!(calc.take_deltas().is_empty());
            assert_eq!(calc.session_total(), (10_000, 0));
            let next = replacement.map(|session| CounterSession {
                sequence: session.sequence + 1,
                sampled_at_us: session.sampled_at_us.map(|at| at + 1_000_000),
                ..session
            });
            assert!(!continuity.needs_reset(next, false));
            let next_at = new_anchor + Duration::from_secs(1);
            let source = continuity.source_time(Some(next_at), next_at).unwrap();
            assert_eq!(source, next_at);
            calc.update(source, &[tm_core::ProcSample::new(1, "app", 80_000, 0)]);
            assert_eq!(calc.total_bps(), (10_000.0, 0.0));
            assert_eq!(calc.session_total(), (20_000, 0));
        }
    }

    #[test]
    fn same_helper_reconnect_and_sampler_restart_preserve_missing_bytes_without_rate_spike() {
        for recreate_sampler in [false, true] {
            let mut continuity = CounterContinuity::default();
            let mut calc = RateCalculator::with_smoothing(1.0);
            calc.set_new_counters_start_at_zero(true);
            let start = Instant::now();
            continuity.restarted();
            assert!(continuity.needs_reset(counter_session(1, 1), true));
            calc.update(start, &[tm_core::ProcSample::new(1, "app", 100, 0)]);
            assert!(!continuity.needs_reset(counter_session(1, 2), false));
            calc.update(
                start + Duration::from_secs(1),
                &[tm_core::ProcSample::new(1, "app", 1_100, 0)],
            );
            assert_eq!(calc.take_deltas(), vec![(AppKey::from("app"), 1_000, 0)]);
            calc.clear_rates();
            assert_eq!(calc.total_bps(), (0.0, 0.0));
            if recreate_sampler {
                let mut health = SamplerHealth::new(start + Duration::from_secs(1));
                assert!(health.timed_out(start + Duration::from_secs(16)));
                continuity.restarted();
            }
            assert!(!continuity.needs_reset(counter_session(1, 18), true));
            calc.update(
                start + Duration::from_secs(17),
                &[tm_core::ProcSample::new(1, "app", 17_100, 0)],
            );
            assert_eq!(calc.take_deltas(), vec![(AppKey::from("app"), 16_000, 0)]);
            assert_eq!(calc.session_total(), (17_000, 0));
            assert_eq!(calc.total_bps(), (1_000.0, 0.0));
            // Replaying the latest cumulative snapshot cannot add those bytes again.
            assert!(!continuity.needs_reset(counter_session(1, 18), true));
            calc.update(
                start + Duration::from_secs(18),
                &[tm_core::ProcSample::new(1, "app", 17_100, 0)],
            );
            assert!(calc.take_deltas().is_empty());
            assert_eq!(calc.session_total(), (17_000, 0));
        }
    }

    #[test]
    fn different_or_unknown_helper_reconnect_only_establishes_a_safe_baseline() {
        for (previous, current) in [
            (counter_session(1, 10), counter_session(2, 10)),
            (counter_session(1, 10), counter_session(2, 100)),
            (None, None),
            (counter_session(1, 10), None),
            (None, counter_session(1, 10)),
        ] {
            let mut continuity = CounterContinuity::default();
            let mut calc = RateCalculator::new();
            calc.set_new_counters_start_at_zero(true);
            let start = Instant::now();
            continuity.needs_reset(previous, true);
            calc.update(start, &[tm_core::ProcSample::new(1, "app", 100, 0)]);
            calc.update(
                start + Duration::from_secs(1),
                &[tm_core::ProcSample::new(1, "app", 200, 0)],
            );
            assert_eq!(calc.session_total(), (100, 0));
            continuity.restarted();
            assert!(continuity.needs_reset(current, true));
            calc.reset_baseline();
            calc.update(
                start + Duration::from_secs(17),
                &[tm_core::ProcSample::new(1, "app", 50_000, 0)],
            );
            assert!(calc.take_deltas().is_empty());
            assert_eq!(calc.session_total(), (100, 0));
            calc.update(
                start + Duration::from_secs(18),
                &[tm_core::ProcSample::new(1, "app", 50_300, 0)],
            );
            assert_eq!(calc.take_deltas(), vec![(AppKey::from("app"), 300, 0)]);
            assert_eq!(calc.session_total(), (400, 0));
        }
    }

    #[test]
    fn counter_position_regression_is_never_resumed_even_with_a_matching_session_id() {
        let original = counter_session(1, 10);
        for replacement in [
            counter_session(1, 9),
            Some(CounterSession {
                sampled_at_us: Some(0),
                ..original.unwrap()
            }),
            Some(CounterSession {
                sampled_at_us: None,
                ..original.unwrap()
            }),
        ] {
            let mut continuity = CounterContinuity::default();
            continuity.needs_reset(original, false);
            continuity.restarted();
            assert!(continuity.needs_reset(replacement, true));
        }
        // Legacy sources still work normally while their connection is intact.
        let mut continuity = CounterContinuity::default();
        continuity.restarted();
        assert!(continuity.needs_reset(None, false));
        assert!(!continuity.needs_reset(None, false));
        assert!(continuity.needs_reset(None, true));
    }

    #[test]
    fn brief_sampler_stalls_warn_and_clear_on_the_next_successful_frame() {
        let start = Instant::now();
        let mut health = SamplerHealth::new(start);
        for millis in [500, 1000, 3999] {
            assert!(!health.timed_out(start + Duration::from_millis(millis)));
            assert!(health.error().is_none());
        }
        assert!(!health.timed_out(start + Duration::from_secs(4)));
        assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Warn);
        health.recovered(start + Duration::from_secs(5));
        assert!(health.error().is_none());

        // 多次短暂停顿分别计时，不能累积成一次持续故障。
        for seconds in [9, 14, 19, 24, 29, 34] {
            assert!(!health.timed_out(start + Duration::from_secs(seconds)));
            assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Warn);
            health.recovered(start + Duration::from_secs(seconds + 1));
            assert!(health.error().is_none());
        }
    }

    #[test]
    fn prolonged_sampler_stall_escalates_across_restarts_and_resets_after_data_returns() {
        let start = Instant::now();
        let mut health = SamplerHealth::new(start);
        assert!(health.timed_out(start + Duration::from_secs(15)));
        assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Warn);
        health.started(start + Duration::from_secs(16));
        assert!(!health.timed_out(start + Duration::from_millis(29_999)));
        assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Warn);
        assert!(!health.timed_out(start + Duration::from_secs(30)));
        assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Error);
        assert!(health.timed_out(start + Duration::from_secs(31)));
        health.started(start + Duration::from_secs(33));
        assert!(!health.timed_out(start + Duration::from_secs(34)));
        assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Error);

        health.recovered(start + Duration::from_secs(35));
        assert!(health.error().is_none());
        assert!(!health.timed_out(start + Duration::from_millis(38_999)));
        assert!(health.error().is_none());
        assert!(!health.timed_out(start + Duration::from_secs(39)));
        assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Warn);
    }

    #[test]
    fn actual_sampler_failure_is_reported_immediately_and_keeps_its_cause_during_retry() {
        let start = Instant::now();
        for failure in [
            SamplerError::Source("无法访问采集助手；Win32 错误 5".into()),
            SamplerError::Source("采集消息格式无效".into()),
            SamplerError::Closed,
            SamplerError::Spawn(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        ] {
            let mut health = SamplerHealth::new(start);
            let message = failure.to_string();
            health.failed(message.clone());
            assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Error);
            health.started(start + Duration::from_secs(1));
            for seconds in [4, 15, 30, 60] {
                health.timed_out(start + Duration::from_secs(seconds));
                assert_eq!(health.error(), Some(message.as_str()));
                assert_eq!(health.issue.as_ref().unwrap().level, log::Level::Error);
            }
            health.recovered(start + Duration::from_secs(61));
            assert!(health.error().is_none());
        }
    }

    #[test]
    fn slow_ui_receives_only_the_latest_snapshot_and_observes_shutdown() {
        let latest = Arc::new(Mutex::new(None));
        let output = latest.clone();
        let worker = thread::spawn(move || {
            for value in 1..=1000 {
                *output.lock().unwrap() = Some(Snapshot {
                    session_rx: value,
                    ..Snapshot::default()
                });
            }
        });
        while !worker.is_finished() {
            thread::yield_now();
        }
        let (stop, _stopped) = mpsc::channel();
        let engine = Engine {
            latest,
            usage: Default::default(),
            stop,
            worker: Some(worker),
            connections: Default::default(),
        };
        assert_eq!(engine.try_recv().unwrap().session_rx, 1000);
        assert!(matches!(
            engine.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn damaged_recovery_does_not_block_valid_records_or_duplicate_them_on_retry() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, b"not json").unwrap();
        let invalid = dir.path().join("invalid-time.json");
        std::fs::write(
            &invalid,
            format!(
                r#"{{"id":"bad-time","minutes":[{{"minute":{},"apps":[["bad",10,0]]}}]}}"#,
                u64::MAX
            ),
        )
        .unwrap();
        let valid = dir.path().join("valid.json");
        let bytes = br#"{"id":"good","minutes":[{"minute":120,"apps":[["app",123,45]]}]}"#;
        std::fs::write(&valid, bytes).unwrap();
        let mut store = Store::open_memory().unwrap();
        recover_pending_from(&mut store, dir.path()).unwrap();
        assert!(!valid.exists());
        assert!(!broken.exists());
        assert!(!invalid.exists());
        assert_eq!(
            std::fs::read(broken.with_extension("bad")).unwrap(),
            b"not json"
        );
        assert!(invalid.with_extension("bad").exists());
        assert_eq!(store.totals_between(0, 180).unwrap()[0].rx, 123);
        std::fs::write(&valid, bytes).unwrap();
        recover_pending_from(&mut store, dir.path()).unwrap();
        let rows = store.totals_between(0, i64::MAX).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].rx, rows[0].tx), (123, 45));
    }

    #[test]
    fn recovery_quarantine_preserves_previous_damage_and_retries_database_failures() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.json");
        std::fs::write(broken.with_extension("bad"), b"earlier damage").unwrap();
        std::fs::write(&broken, b"new damage").unwrap();
        let mut store = Store::open_memory().unwrap();
        recover_pending_from(&mut store, dir.path()).unwrap();
        assert_eq!(
            std::fs::read(broken.with_extension("bad")).unwrap(),
            b"earlier damage"
        );
        assert_eq!(
            std::fs::read(broken.with_extension("1.bad")).unwrap(),
            b"new damage"
        );

        let database = dir.path().join("history.db");
        drop(Store::open(&database).unwrap());
        let mut read_only = Store::open_read_only(&database).unwrap();
        let journal = dir.path().join("valid.json");
        std::fs::write(
            &journal,
            br#"{"id":"retry","minutes":[{"minute":120,"apps":[["app",123,45]]}]}"#,
        )
        .unwrap();
        assert!(recover_pending_from(&mut read_only, dir.path()).is_err());
        assert!(
            journal.exists(),
            "valid data must not be quarantined on a transient database failure"
        );
        assert!(!journal.with_extension("bad").exists());
        let mut writer = Store::open(&database).unwrap();
        recover_pending_from(&mut writer, dir.path()).unwrap();
        assert_eq!(writer.total_between(120, 180).unwrap(), (123, 45));
    }
    #[test]
    fn first_delta_survives_flush_and_keeps_original_minute() {
        let mut calc = RateCalculator::with_smoothing(1.0);
        let t = Instant::now();
        calc.update(t, &[tm_core::ProcSample::new(1, "app", 0, 0)]);
        calc.update(
            t + Duration::from_secs(1),
            &[tm_core::ProcSample::new(1, "app", 1234, 567)],
        );
        let mut pending = Pending::default();
        pending.add(UNIX_EPOCH + Duration::from_secs(119), &calc.take_deltas());
        pending.add(
            UNIX_EPOCH + Duration::from_secs(121),
            &[(AppKey::from("app"), 20, 0)],
        );
        let mut store = Store::open_memory().unwrap();
        pending.flush(&mut store).unwrap();
        assert!(pending.0.is_empty());
        assert_eq!(store.totals_between(60, 120).unwrap()[0].rx, 1234);
        assert_eq!(store.totals_between(120, 180).unwrap()[0].rx, 20);
        pending.flush(&mut store).unwrap();
        assert_eq!(store.totals_between(0, 180).unwrap()[0].rx, 1254);
    }

    #[test]
    fn queued_samples_keep_source_minutes_and_expire_from_live_windows() {
        let start = Instant::now();
        let wall_start = UNIX_EPOCH + Duration::from_secs(120);
        let mut calc = RateCalculator::with_smoothing(1.0);
        let mut tracker = WindowTracker::new(MAX_SLOTS);
        let mut pending = Pending::default();
        calc.update(start, &[tm_core::ProcSample::new(1, "app", 0, 0)]);
        tracker.push_at(start, &[]);
        let consumed = start + Duration::from_secs(121);
        for (seconds, total) in [(1, 6000), (2, 12000), (61, 18000), (120, 24000)] {
            let times = sample_times(
                Some(start + Duration::from_secs(seconds)),
                consumed,
                wall_start + Duration::from_secs(121),
            );
            calc.update(
                times.source,
                &[tm_core::ProcSample::new(1, "app", total, 0)],
            );
            let deltas = calc.take_deltas();
            tracker.push_at(times.observed, &deltas);
            pending.add(times.wall, &deltas);
            // UI 时间推进会发生在每个积压帧之后，下一帧必须能回填旧桶。
            tracker.push_at(consumed, &[]);
        }
        assert_eq!(tracker.bytes(60), vec![(AppKey::from("app"), 6000, 0)]);
        assert_eq!(tracker.bytes(300), vec![(AppKey::from("app"), 24000, 0)]);
        let mut store = Store::open_memory().unwrap();
        pending.flush(&mut store).unwrap();
        for (minute, bytes) in [(120, 12000), (180, 6000), (240, 6000)] {
            assert_eq!(
                store.totals_between(minute, minute + 60).unwrap()[0].rx,
                bytes
            );
        }
        assert_eq!(calc.session_total(), (24000, 0));
    }

    #[test]
    fn source_clock_jitter_preserves_rate_intervals_without_future_history() {
        let now = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(120);
        assert_eq!(
            sample_times(None, now, wall),
            SampleTimes {
                source: now,
                observed: now,
                wall
            }
        );
        let past = now - Duration::from_millis(1500);
        assert_eq!(
            sample_times(Some(past), now, wall),
            SampleTimes {
                source: past,
                observed: past,
                wall: UNIX_EPOCH + Duration::from_millis(118500)
            }
        );
        let mut calc = RateCalculator::with_smoothing(1.0);
        calc.update(now, &[tm_core::ProcSample::new(1, "app", 0, 0)]);
        // 首帧晚到 0.9 秒，下一帧仅隔 0.1 秒收到，源时间仍相隔一秒。
        let times = sample_times(
            Some(now + Duration::from_secs(1)),
            now + Duration::from_millis(100),
            wall + Duration::from_millis(100),
        );
        calc.update(times.source, &[tm_core::ProcSample::new(1, "app", 1000, 0)]);
        assert_eq!(calc.total_bps(), (1000.0, 0.0));
        assert_eq!(times.observed, now + Duration::from_millis(100));
        assert_eq!(times.wall, wall + Duration::from_millis(100));
    }

    #[test]
    fn mock_stores_are_isolated() {
        let mut a = open_store(true, std::path::Path::new("unused")).unwrap();
        a.add_deltas(SystemTime::now(), &[(AppKey::from("demo"), 100, 0)])
            .unwrap();
        let b = open_store(true, std::path::Path::new("unused")).unwrap();
        assert!(b.totals_between(0, i64::MAX).unwrap().is_empty());
    }

    /// Run this alone: it temporarily overrides this test process's data directory.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires live nettop; run with --test-threads=1"]
    fn live_macos_engine_recovers_and_flushes_on_shutdown() {
        use std::process::Command;

        fn wait_for(engine: &Engine, predicate: impl Fn(&Snapshot) -> bool) -> Snapshot {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Ok(snapshot) = engine.try_recv() {
                    if predicate(&snapshot) {
                        return snapshot;
                    }
                }
                assert!(Instant::now() < deadline, "engine snapshot timed out");
                thread::sleep(Duration::from_millis(25));
            }
        }
        fn child_pid() -> String {
            let output = Command::new("/usr/bin/pgrep")
                .args(["-P", &std::process::id().to_string(), "-x", "nettop"])
                .output()
                .unwrap();
            assert!(output.status.success());
            let pid = String::from_utf8(output.stdout).unwrap();
            let pid = pid.trim();
            assert!(pid.parse::<u32>().is_ok(), "expected one collector");
            pid.to_owned()
        }
        struct RestoreDataDir(Option<std::ffi::OsString>);
        impl Drop for RestoreDataDir {
            fn drop(&mut self) {
                match &self.0 {
                    Some(path) => std::env::set_var("TM_DATA_DIR", path),
                    None => std::env::remove_var("TM_DATA_DIR"),
                }
            }
        }

        assert!(std::env::var_os("TM_FORCE_MOCK").is_none());
        assert!(std::env::var_os("TM_DB_PATH").is_none());
        let _restore = RestoreDataDir(std::env::var_os("TM_DATA_DIR"));
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tramoing-engine-{stamp}"));
        std::env::set_var("TM_DATA_DIR", &dir);
        let engine = spawn(|| {}, Arc::new(AtomicI64::new(30)));
        let before = wait_for(&engine, |s| s.error.is_none());
        assert!(!before.mock);
        let first = child_pid();
        assert!(Command::new("/bin/kill")
            .args(["-TERM", &first])
            .status()
            .unwrap()
            .success());
        let failed = wait_for(&engine, |s| s.error.is_some());
        assert_eq!((failed.total_rx, failed.total_tx), (0.0, 0.0));
        let recovered = wait_for(&engine, |s| s.error.is_none());
        assert!(!recovered.mock);
        let second = child_pid();
        assert_ne!(first, second);
        let settled = Instant::now();
        let last = wait_for(&engine, |_| settled.elapsed() >= Duration::from_secs(5));
        let started = Instant::now();
        drop(engine);
        assert!(started.elapsed() < Duration::from_secs(3));
        let status = Command::new("/bin/ps")
            .args(["-p", &second, "-o", "pid="])
            .output()
            .unwrap();
        assert!(
            !status.status.success(),
            "collector survived engine shutdown"
        );
        let store = Store::open_read_only(&dir.join("history.db")).unwrap();
        let rows = store.totals_between(0, i64::MAX).unwrap();
        let totals = rows
            .iter()
            .fold((0, 0), |(rx, tx), row| (rx + row.rx, tx + row.tx));
        assert!(totals.0 >= last.session_rx && totals.1 >= last.session_tx);
        eprintln!(
            "collector {first} -> {second}; shutdown {:?}; stored {totals:?}; data {}",
            started.elapsed(),
            dir.display()
        );
    }
}
