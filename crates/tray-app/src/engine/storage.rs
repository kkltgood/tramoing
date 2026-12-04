//! SQLite and recovery files belong to this worker. Sampling only hands over
//! bounded batches and reads a small status snapshot, without waiting for
//! database operations or recovery-file writes.
use super::{history, open_store, recover_pending_until, unix_now, usage, Pending, FLUSH_EVERY};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};
use tm_core::AppKey;
use tm_store::Store;

pub(super) const MAX_BATCH_RECORDS: usize = 4096;
pub(super) const MAX_BATCH_KEY_BYTES: usize = 2 * 1024 * 1024;
const QUEUED_BATCHES: usize = 4;
const HEARTBEAT: Duration = Duration::from_secs(1);

#[derive(Clone, Default)]
pub(super) struct Status {
    pub totals: Option<(u64, u64)>,
    pub totals_error: Option<String>,
    pub error: Option<String>,
    updated_at: Option<Instant>,
}

pub(super) struct Client {
    sender: Option<SyncSender<Pending>>,
    pending: Pending,
    last_send: Instant,
    status: Arc<Mutex<Status>>,
    stopping: Arc<AtomicBool>,
    final_batch: Arc<Mutex<Option<Pending>>>,
    worker: Option<JoinHandle<()>>,
    local_error: Option<String>,
    lost: (u64, u64),
    mock: bool,
    recovery_dir: PathBuf,
}

impl Client {
    pub fn spawn(
        mock: bool,
        path: PathBuf,
        retention: Arc<AtomicI64>,
        usage: usage::Requests,
    ) -> Self {
        Self::spawn_with(mock, path.clone(), retention, usage, move || {
            open_store(mock, &path)
        })
    }

    fn spawn_with(
        mock: bool,
        path: PathBuf,
        retention: Arc<AtomicI64>,
        usage: usage::Requests,
        open: impl FnMut() -> Result<Store, tm_store::StoreError> + Send + 'static,
    ) -> Self {
        let (sender, receiver) = mpsc::sync_channel(QUEUED_BATCHES);
        let status = Arc::new(Mutex::new(Status {
            totals_error: Some("正在读取历史".into()),
            updated_at: Some(Instant::now()),
            ..Status::default()
        }));
        let stopping = Arc::new(AtomicBool::new(false));
        let final_batch = Arc::new(Mutex::new(None));
        let recovery_dir = path.with_extension("pending");
        let mut worker = Worker {
            mock,
            recovery_dir: recovery_dir.clone(),
            retention,
            usage,
            status: status.clone(),
            stopping: stopping.clone(),
            final_batch: final_batch.clone(),
            pending: Pending::default(),
            store: None,
            history: history::Maintenance::default(),
            journal_error: None,
            open,
        };
        let worker = thread::Builder::new()
            .name("history-store".into())
            .spawn(move || {
                // Keep ownership of accepted batches across an unexpected storage
                // panic, and attempt recovery-file preservation before exiting.
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run(&receiver)))
                    .is_err()
                {
                    super::log_error("历史工作线程异常，正在保留待写入记录");
                    worker.preserve();
                    while let Ok(batch) = receiver.try_recv() {
                        worker.report_unpreserved();
                        worker.pending = batch;
                        worker.preserve();
                    }
                    worker.report_unpreserved();
                }
            })
            .expect("无法启动历史工作线程");
        Self {
            sender: Some(sender),
            pending: Pending::default(),
            last_send: Instant::now() - FLUSH_EVERY,
            status,
            stopping,
            final_batch,
            worker: Some(worker),
            local_error: None,
            lost: (0, 0),
            mock,
            recovery_dir,
        }
    }

    pub fn record(&mut self, at: SystemTime, deltas: &[(AppKey, u64, u64)]) {
        for delta in deltas {
            let mut lost = self.pending.add_bounded(at, std::slice::from_ref(delta));
            if lost != (0, 0) && !self.pending.0.is_empty() {
                // A full batch is not an overflow when the worker can accept
                // it. Split large samples and minute boundaries without waiting
                // for the regular five-second flush interval.
                self.submit();
                lost = self.pending.add_bounded(at, std::slice::from_ref(delta));
            }
            if lost != (0, 0) && self.lost == (0, 0) {
                super::log_error("历史缓冲已满，部分新增流量无法保留；实时采样继续，历史不完整");
            }
            self.lost.0 = self.lost.0.saturating_add(lost.0);
            self.lost.1 = self.lost.1.saturating_add(lost.1);
        }
    }

    pub fn tick(&mut self) {
        if self.last_send.elapsed() >= FLUSH_EVERY {
            self.submit();
        }
    }

    fn submit(&mut self) {
        if self.pending.0.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.pending);
        let result = self
            .sender
            .as_ref()
            .expect("storage client already stopped")
            .try_send(batch);
        match result {
            Ok(()) => {
                self.last_send = Instant::now();
                self.local_error = None;
            }
            Err(TrySendError::Full(batch)) => {
                self.pending = batch;
                super::set_error(
                    &mut self.local_error,
                    "历史队列暂满，待写数据仍在缓冲；实时采样继续".into(),
                );
            }
            Err(TrySendError::Disconnected(batch)) => {
                self.pending = batch;
                super::set_error(
                    &mut self.local_error,
                    "历史工作线程已停止，待写数据仍在缓冲".into(),
                );
            }
        }
    }

    pub fn status(&self) -> Status {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let stalled = if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            Some("历史工作线程已停止，历史可能不完整".to_owned())
        } else if status
            .updated_at
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(10))
        {
            Some("历史处理长时间未完成，正在等待存储恢复".to_owned())
        } else {
            None
        };
        let loss = (self.lost != (0, 0)).then(|| {
            format!(
                "历史缓冲已满，本次有下载 {} 字节、上传 {} 字节未能保留；历史不完整",
                self.lost.0, self.lost.1
            )
        });
        for error in [self.local_error.as_ref(), loss.as_ref(), stalled.as_ref()]
            .into_iter()
            .flatten()
        {
            status.totals = None;
            append(&mut status.totals_error, error);
            append(&mut status.error, error);
        }
        status
    }

    pub fn finish(&mut self) {
        if let Some(handle) = self.worker.take() {
            *self
                .final_batch
                .lock()
                .unwrap_or_else(|error| error.into_inner()) =
                Some(std::mem::take(&mut self.pending));
            self.stopping.store(true, Ordering::Release);
            self.sender.take();
            if handle.join().is_err() {
                super::log_error("历史工作线程退出失败");
            }
            // A worker that already exited after a panic cannot consume the
            // final sampler batch. Preserve it here during shutdown only.
            if let Some(batch) = self
                .final_batch
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            {
                if !self.mock {
                    if let Err(error) = batch.save_recovery_to(&self.recovery_dir) {
                        super::log_error(&format!("退出时保留待恢复历史失败：{error}"));
                    }
                }
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.finish();
    }
}

fn append(slot: &mut Option<String>, error: &str) {
    match slot {
        Some(value) => {
            value.push('；');
            value.push_str(error);
        }
        None => *slot = Some(error.to_owned()),
    }
}

struct Worker<F> {
    mock: bool,
    recovery_dir: PathBuf,
    retention: Arc<AtomicI64>,
    usage: usage::Requests,
    status: Arc<Mutex<Status>>,
    stopping: Arc<AtomicBool>,
    final_batch: Arc<Mutex<Option<Pending>>>,
    pending: Pending,
    store: Option<Store>,
    history: history::Maintenance,
    journal_error: Option<String>,
    open: F,
}

impl<F: FnMut() -> Result<Store, tm_store::StoreError>> Worker<F> {
    fn run(&mut self, receiver: &Receiver<Pending>) {
        let mut next = Instant::now();
        while !self.stopping.load(Ordering::Acquire) {
            let received = if self.pending.0.is_empty() {
                match receiver.recv_timeout(HEARTBEAT) {
                    Ok(batch) => {
                        self.pending = batch;
                        true
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => false,
                }
            } else {
                thread::sleep(HEARTBEAT);
                false
            };
            let due = received || Instant::now() >= next;
            if due {
                self.cycle(false);
                next = Instant::now() + FLUSH_EVERY;
            }
            self.usage
                .refresh(self.store.as_ref(), &self.history, unix_now(), due);
        }
        // New sampling has stopped. Drain every accepted bounded batch without
        // waiting for the regular retry interval; existing journals stay on disk.
        self.cycle(true);
        while let Ok(batch) = receiver.try_recv() {
            self.report_unpreserved();
            self.pending = batch;
            self.cycle(true);
        }
        let final_batch = self
            .final_batch
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(batch) = final_batch {
            self.report_unpreserved();
            self.pending = batch;
            self.cycle(true);
        }
        self.report_unpreserved();
    }

    fn cycle(&mut self, stopping: bool) {
        if self.store.is_none() {
            match (self.open)() {
                Ok(store) => {
                    self.store = Some(store);
                    self.history.opened(Ok(()));
                }
                Err(error) => self.history.opened(Err(error.to_string())),
            }
        }
        if let Some(store) = self.store.as_mut() {
            if stopping {
                self.history
                    .written(self.pending.flush(store).map_err(|e| e.to_string()));
            } else {
                let recovery = if self.mock {
                    Ok(())
                } else {
                    recover_pending_until(store, &self.recovery_dir, || {
                        self.stopping.load(Ordering::Acquire)
                    })
                };
                self.history.run(
                    store,
                    &mut self.pending,
                    Instant::now(),
                    unix_now(),
                    self.retention.load(Ordering::Relaxed),
                    recovery,
                );
            }
        }
        self.preserve();
        let mut status = Status {
            totals: self.history.totals(),
            totals_error: self.history.totals_error(),
            error: self.history.error(),
            updated_at: Some(Instant::now()),
        };
        if let Some(error) = &self.journal_error {
            status.totals = None;
            append(&mut status.totals_error, error);
            append(&mut status.error, error);
        }
        *self
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = status;
    }

    fn preserve(&mut self) {
        if self.pending.0.is_empty() {
            self.journal_error = None;
        } else if !self.mock {
            match self.pending.save_recovery_to(&self.recovery_dir) {
                Ok(()) => {
                    // Ownership moved to the durable journal. Replaying it uses
                    // its original per-minute transaction token, even if deletion
                    // fails after a successful commit.
                    self.pending = Pending::default();
                    self.journal_error = None;
                }
                Err(error) => super::set_error(
                    &mut self.journal_error,
                    format!("保留待恢复历史失败，数据仍在缓冲：{error}"),
                ),
            }
        }
    }

    fn report_unpreserved(&self) {
        if !self.pending.0.is_empty() {
            super::log_error("退出时数据库及恢复日志均写入失败，仍有历史记录未能保存");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn unavailable() -> Result<Store, tm_store::StoreError> {
        Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "database read-only").into())
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "storage worker timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn failed_database_is_journaled_before_shutdown_and_replay_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let journals = path.with_extension("pending");
        let mut client = Client::spawn_with(
            false,
            path,
            Arc::new(AtomicI64::new(30)),
            Default::default(),
            unavailable,
        );
        client.record(
            UNIX_EPOCH + Duration::from_secs(125),
            &[(AppKey::from("browser"), 123, 45)],
        );
        client.tick();
        let committed = || {
            std::fs::read_dir(&journals)
                .ok()?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        };
        wait_until(|| committed().is_some());
        // The process is still running: failed writes already have durable
        // recovery records, rather than relying on a successful shutdown.
        assert!(client
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished()));
        let journal = committed().unwrap();
        let contents = std::fs::read(&journal).unwrap();
        client.finish();
        let mut store = Store::open_memory().unwrap();
        super::super::recover_pending_from(&mut store, &journals).unwrap();
        assert_eq!(store.total_between(120, 180).unwrap(), (123, 45));
        // Simulate a crash after commit but before deleting the input file.
        std::fs::write(&journal, contents).unwrap();
        super::super::recover_pending_from(&mut store, &journals).unwrap();
        assert_eq!(store.total_between(120, 180).unwrap(), (123, 45));
    }

    #[test]
    fn failed_database_and_journal_keep_bounded_batches_and_report_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let journals = path.with_extension("pending");
        std::fs::write(&journals, "blocks recovery directory").unwrap();
        let mut client = Client::spawn_with(
            false,
            path,
            Arc::new(AtomicI64::new(30)),
            Default::default(),
            unavailable,
        );
        let records: Vec<_> = (0..MAX_BATCH_RECORDS)
            .map(|i| (AppKey::new(format!("app-{i}")), 1, 2))
            .collect();
        client.record(UNIX_EPOCH + Duration::from_secs(120), &records);
        client.tick();
        wait_until(|| {
            client
                .status()
                .error
                .is_some_and(|error| error.contains("保留待恢复历史失败"))
        });
        // One retained worker batch, four queued batches, one sampler batch.
        for minute in 3..=7 {
            client.record(UNIX_EPOCH + Duration::from_secs(minute * 60), &records);
            client.last_send = Instant::now() - FLUSH_EVERY;
            client.tick();
        }
        assert_eq!(client.pending.1, MAX_BATCH_RECORDS);
        client.record(
            UNIX_EPOCH + Duration::from_secs(480),
            &[(AppKey::from("overflow"), 11, 13)],
        );
        assert_eq!(client.pending.1, MAX_BATCH_RECORDS);
        assert!(client.pending.2 <= MAX_BATCH_KEY_BYTES);
        assert_eq!(client.lost, (11, 13));
        let status = client.status();
        assert_eq!(status.totals, None);
        assert!(status
            .error
            .unwrap()
            .contains("下载 11 字节、上传 13 字节未能保留"));
        // Repair the journal destination and stop. Every accepted batch must be
        // saved, including the worker batch whose previous save failed.
        std::fs::remove_file(&journals).unwrap();
        client.finish();
        let mut store = Store::open_memory().unwrap();
        super::super::recover_pending_from(&mut store, &journals).unwrap();
        assert_eq!(
            store.total_between(0, i64::MAX).unwrap(),
            (
                (6 * MAX_BATCH_RECORDS) as u64,
                (12 * MAX_BATCH_RECORDS) as u64
            )
        );
    }

    #[test]
    fn mock_worker_never_creates_database_or_journal_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut client = Client::spawn(
            true,
            dir.path().join("history.db"),
            Arc::new(AtomicI64::new(30)),
            Default::default(),
        );
        client.record(SystemTime::now(), &[(AppKey::from("demo"), 123, 45)]);
        client.tick();
        wait_until(|| client.status().totals == Some((123, 45)));
        client.finish();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn oversized_keys_are_rejected_without_defeating_the_memory_bound() {
        let mut pending = Pending::default();
        let key = AppKey::new("x".repeat(MAX_BATCH_KEY_BYTES + 1));
        assert_eq!(pending.add_bounded(UNIX_EPOCH, &[(key, 7, 9)]), (7, 9));
        assert_eq!((pending.1, pending.2), (0, 0));
        assert!(pending.0.is_empty());
    }

    #[test]
    fn full_batches_are_split_when_the_queue_has_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let (entered, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let mut client = Client::spawn_with(
            false,
            path.clone(),
            Arc::new(AtomicI64::new(365)),
            Default::default(),
            move || {
                entered.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                Store::open(&path)
            },
        );
        waiting.recv_timeout(Duration::from_secs(3)).unwrap();
        let records: Vec<_> = (0..MAX_BATCH_RECORDS)
            .map(|i| (AppKey::new(format!("app-{i}")), 1, 0))
            .collect();
        let at = SystemTime::now();
        client.record(at, &records);
        client.record(at + Duration::from_secs(60), &records);
        let lost = client.lost;
        let queued = client.pending.1;
        release.send(()).unwrap();
        client.finish();
        assert_eq!(lost, (0, 0));
        assert_eq!(queued, MAX_BATCH_RECORDS);
        let store = Store::open_read_only(&dir.path().join("history.db")).unwrap();
        assert_eq!(
            store.total_between(0, i64::MAX).unwrap(),
            ((2 * MAX_BATCH_RECORDS) as u64, 0)
        );
    }

    #[test]
    fn database_failure_stops_replay_before_waiting_on_every_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        drop(Store::open(&path).unwrap());
        let journals = path.with_extension("pending");
        let mut pending = Pending::default();
        pending.add(
            UNIX_EPOCH + Duration::from_secs(120),
            &[(AppKey::from("app"), 5, 0)],
        );
        for _ in 0..20 {
            pending.save_recovery_to(&journals).unwrap();
        }
        let mut readonly = Store::open_read_only(&path).unwrap();
        let visited = std::cell::Cell::new(0);
        let error = super::super::recover_pending_until(&mut readonly, &journals, || {
            visited.set(visited.get() + 1);
            false
        })
        .unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(
            visited.get(),
            1,
            "retry a database failure once per cycle, not once per file"
        );
        assert_eq!(std::fs::read_dir(journals).unwrap().count(), 20);
    }

    #[test]
    fn sampling_keeps_publishing_while_the_database_worker_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let (entered, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let engine = super::super::spawn_with(
            || {},
            true,
            move |usage| {
                Client::spawn_with(
                    false,
                    path,
                    Arc::new(AtomicI64::new(30)),
                    usage,
                    move || {
                        entered.send(()).unwrap();
                        blocked.recv_timeout(Duration::from_secs(10)).unwrap();
                        Store::open_memory()
                    },
                )
            },
        );
        waiting.recv_timeout(Duration::from_secs(3)).unwrap();
        let mut snapshots = 0;
        let mut first = None;
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(2300) {
            if let Ok(snapshot) = engine.try_recv() {
                if first.is_none() {
                    first = snapshot.published_at;
                }
                assert!(snapshot.error.is_none());
                assert!(snapshot.published_at >= first);
                snapshots += 1;
            }
            thread::sleep(Duration::from_millis(20));
        }
        // Release the worker before assertions so failing assertions cannot
        // hang Engine::drop while it correctly joins the storage thread.
        release.send(()).unwrap();
        drop(engine);
        assert!(
            snapshots >= 2,
            "sampling froze while storage waited: {snapshots} snapshots"
        );
    }
}
