//! 可启停的独立性能采样，不被网络采集或历史库 I/O 阻塞。

use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tm_core::temperature::Temperatures;

const START_RETRY: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct Reading {
    pub cpu: Option<f64>,
    pub gpu: Option<f64>,
    pub temperatures: Temperatures,
    at: Instant,
}

enum Command {
    Interval(Duration),
    Stop,
}

struct Worker {
    command: mpsc::Sender<Command>,
    latest: Arc<Mutex<Option<Reading>>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn request_stop(&self) {
        let _ = self.command.send(Command::Stop);
    }

    fn spawn(
        interval: Duration,
        mut sample: impl FnMut() -> Reading + Send + 'static,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Self> {
        let (command, commands) = mpsc::channel();
        let latest = Arc::new(Mutex::new(None));
        let output = latest.clone();
        let thread = thread::Builder::new()
            .name("performance".into())
            .spawn(move || {
                let mut interval = interval;
                let publish = |sample: &mut dyn FnMut() -> Reading| {
                    let reading = sample();
                    *output.lock().unwrap_or_else(|error| error.into_inner()) = Some(reading);
                    wake();
                };
                publish(&mut sample);
                let mut next = Instant::now() + interval;
                loop {
                    match commands.recv_timeout(next.saturating_duration_since(Instant::now())) {
                        Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Ok(Command::Interval(new)) => {
                            interval = new;
                            next = Instant::now() + interval;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            publish(&mut sample);
                            next = Instant::now() + interval;
                        }
                    }
                }
            })?;
        Ok(Self {
            command,
            latest,
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.request_stop();
        if let Some(worker) = self.thread.take() {
            // Native sampling and its destructors can block. Only reap a thread
            // that has already exited; dropping a live handle detaches it.
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Configuration {
    interval: Duration,
    temperatures: bool,
}

pub struct Monitor {
    worker: Option<Worker>,
    retiring: Option<Worker>,
    requested: Option<Configuration>,
    active: Configuration,
    retry_at: Option<Instant>,
    wake: Arc<dyn Fn() + Send + Sync>,
    pub error: Option<String>,
}

impl Monitor {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            worker: None,
            retiring: None,
            requested: None,
            active: Configuration {
                interval: Duration::from_secs(2),
                temperatures: false,
            },
            retry_at: None,
            wake: Arc::new(wake),
            error: None,
        }
    }

    /// Apply the latest settings without waiting for an in-flight native query.
    pub fn configure(&mut self, enabled: bool, seconds: u64, temperatures: bool) {
        self.configure_with(enabled, seconds, temperatures, Self::spawn_worker);
    }

    /// Advance pending restarts from the UI heartbeat, including while hidden.
    /// The desired settings are retained while the previous worker is retiring.
    pub fn poll(&mut self) {
        self.poll_with(Self::spawn_worker);
    }

    fn configure_with(
        &mut self,
        enabled: bool,
        seconds: u64,
        temperatures: bool,
        spawn: impl FnOnce(Duration, bool, Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Worker>,
    ) {
        let requested = enabled.then_some(Configuration {
            interval: Duration::from_secs(match seconds {
                1 | 2 | 5 => seconds,
                _ => 2,
            }),
            temperatures,
        });
        if self.requested != requested {
            self.requested = requested;
            self.retry_at = None;
        }
        self.poll_with(spawn);
    }

    fn poll_with(
        &mut self,
        spawn: impl FnOnce(Duration, bool, Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Worker>,
    ) {
        if self.worker.as_ref().is_some_and(|worker| {
            self.requested
                .is_none_or(|config| self.active.temperatures != config.temperatures)
                || worker.is_finished()
        }) {
            debug_assert!(self.retiring.is_none());
            let worker = self.worker.take().unwrap();
            worker.request_stop();
            self.retiring = Some(worker);
        }
        if self.retiring.as_ref().is_some_and(Worker::is_finished) {
            self.retiring = None;
        }
        let Some(requested) = self.requested else {
            self.error = None;
            return;
        };
        // At most one active or retiring sampler. Rapid toggles cannot build
        // a backlog of native queries or start a second WMI fallback process.
        if self.retiring.is_some() {
            return;
        }
        if let Some(worker) = &self.worker {
            if self.active.interval != requested.interval {
                let _ = worker.command.send(Command::Interval(requested.interval));
                self.active.interval = requested.interval;
            }
            return;
        }
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        match spawn(
            requested.interval,
            requested.temperatures,
            self.wake.clone(),
        ) {
            Ok(worker) => {
                self.active = requested;
                self.worker = Some(worker);
                self.error = None;
                self.retry_at = None;
            }
            Err(error) => {
                let error = error.to_string();
                if self.error.as_deref() != Some(error.as_str()) {
                    log::warn!(target: "tramoing::performance", "{error}");
                }
                self.error = Some(error);
                self.retry_at = Some(Instant::now() + START_RETRY);
            }
        }
    }

    fn spawn_worker(
        interval: Duration,
        temperatures: bool,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Worker> {
        #[cfg(target_os = "macos")]
        let mut cpu = None;
        #[cfg(windows)]
        let mut native = None;
        let mut thermal = None;
        let mut last_source = String::new();
        let mock = std::env::var_os("TM_FORCE_MOCK").is_some();
        let started = Instant::now();
        Worker::spawn(
            interval,
            move || {
                let (cpu, gpu) = if mock {
                    let t = started.elapsed().as_secs_f64();
                    (
                        Some(28.0 + 9.0 * (t * 0.4).sin()),
                        Some(14.0 + 6.0 * (t * 0.3).cos()),
                    )
                } else {
                    #[cfg(target_os = "macos")]
                    {
                        (
                            cpu.get_or_insert_with(tm_macos::utilization::CpuSampler::default)
                                .sample(),
                            tm_macos::utilization::gpu_percent(),
                        )
                    }
                    #[cfg(windows)]
                    {
                        native
                            .get_or_insert_with(tm_windows::utilization::Sampler::default)
                            .sample()
                    }
                };
                let temperatures = if !temperatures {
                    Temperatures::default()
                } else if mock {
                    Temperatures {
                        cpu: Some(54.0),
                        gpu: Some(48.0),
                        source: "Demo data".into(),
                        ..Default::default()
                    }
                } else {
                    // Construct native providers on this worker too: even an
                    // initial probe must not delay the settings click.
                    #[cfg(target_os = "macos")]
                    let thermal =
                        thermal.get_or_insert_with(tm_macos::temperature::Sampler::default);
                    #[cfg(windows)]
                    let thermal =
                        thermal.get_or_insert_with(tm_windows::temperature::Sampler::default);
                    thermal.sample()
                };
                if !temperatures.source.is_empty() && temperatures.source != last_source {
                    log::info!(target: "tramoing::temperature", "{}", temperatures.source);
                    last_source = temperatures.source.clone();
                }
                Reading {
                    cpu,
                    gpu,
                    temperatures,
                    at: Instant::now(),
                }
            },
            wake,
        )
    }

    pub fn reading(&self) -> Option<Reading> {
        let worker = self.worker.as_ref()?;
        if worker.is_finished() {
            return None;
        }
        worker
            .latest
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .filter(|reading| {
                reading.at.elapsed() <= self.active.interval * 3 + Duration::from_secs(2)
            })
    }
}

/// 和菜单栏网速一样使用固定宽度；不可用是 --%，不误报成空闲的 0%。
pub fn menu_percent(value: Option<f64>) -> String {
    match value.filter(|v| v.is_finite() && (0.0..=100.0).contains(v)) {
        Some(value) => format!("{value:>3.0}%"),
        None => " --%".into(),
    }
}

pub fn menu_temperature(value: Option<f64>) -> String {
    match value.and_then(tm_core::temperature::valid) {
        Some(value) => format!("{value:>3.0}°C"),
        None => " --°C".into(),
    }
}

pub fn menu_reading(
    usage: Option<f64>,
    temperature: Option<f64>,
    show_temperature: bool,
) -> String {
    let usage = menu_percent(usage);
    if show_temperature {
        format!("{usage} {}", menu_temperature(temperature))
    } else {
        usage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_reading(cpu: f64) -> Reading {
        Reading {
            cpu: Some(cpu),
            gpu: None,
            temperatures: Temperatures::default(),
            at: Instant::now(),
        }
    }

    struct Finished(mpsc::Sender<()>);

    impl Drop for Finished {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    fn blocked_worker(
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        finished: mpsc::Sender<()>,
    ) -> Worker {
        let finished = Finished(finished);
        Worker::spawn(
            Duration::from_secs(5),
            move || {
                let _keep_alive = &finished;
                let _ = entered.send(());
                // Bound a regression failure instead of hanging the test suite.
                let _ = release.recv_timeout(Duration::from_secs(5));
                test_reading(17.0)
            },
            Arc::new(|| {}),
        )
        .unwrap()
    }

    fn wait_finished(worker: &Worker) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !worker.is_finished() {
            assert!(Instant::now() < deadline, "worker failed to exit");
            thread::yield_now();
        }
    }

    #[test]
    fn default_monitor_stops_immediately_and_poll_starts_only_the_latest_configuration() {
        let (entered, entries) = mpsc::channel();
        let (release, releases) = mpsc::channel();
        let (finished, finishes) = mpsc::channel();
        let mut monitor = Monitor::new(|| {});
        monitor.configure_with(true, 1, true, move |_, _, _| {
            Ok(blocked_worker(entered, releases, finished))
        });
        entries.recv_timeout(Duration::from_secs(2)).unwrap();
        // A previously published sample must disappear as soon as stopped.
        *monitor.worker.as_ref().unwrap().latest.lock().unwrap() = Some(test_reading(9.0));
        assert_eq!(monitor.reading().unwrap().cpu, Some(9.0));

        let before = Instant::now();
        monitor.configure(false, 1, false);
        assert!(before.elapsed() < Duration::from_secs(1));
        assert!(monitor.reading().is_none());
        assert!(monitor.worker.is_none());
        assert!(!monitor.retiring.as_ref().unwrap().is_finished());
        for i in 0..100 {
            monitor.configure_with(i % 2 == 0, 2, i % 3 == 0, |_, _, _| {
                panic!("a retiring sampler must prevent every replacement")
            });
            monitor.poll_with(|_, _, _| panic!("poll must also wait for retirement"));
            assert!(monitor.reading().is_none());
            assert!(monitor.worker.is_none());
            assert!(monitor.retiring.is_some());
        }
        monitor.configure_with(true, 5, false, |_, _, _| {
            panic!("the last configuration must wait for retirement too")
        });

        release.send(()).unwrap();
        finishes.recv_timeout(Duration::from_secs(2)).unwrap();
        wait_finished(monitor.retiring.as_ref().unwrap());
        // A final publish by the old worker cannot restore its visible reading.
        assert!(monitor.reading().is_none());
        let (published, publications) = mpsc::channel();
        // No new configure call is required once the original worker exits.
        monitor.poll_with(move |interval, temperatures, _| {
            assert_eq!(interval, Duration::from_secs(5));
            assert!(!temperatures);
            Worker::spawn(
                interval,
                || test_reading(42.0),
                Arc::new(move || {
                    let _ = published.send(());
                }),
            )
        });
        publications.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(monitor.retiring.is_none());
        assert_eq!(monitor.reading().unwrap().cpu, Some(42.0));
        assert_eq!(monitor.active.interval, Duration::from_secs(5));
        assert!(!monitor.active.temperatures);
        monitor.configure(false, 5, false);
        if let Some(worker) = &monitor.retiring {
            wait_finished(worker);
        }
    }

    #[test]
    fn default_monitor_temperature_change_and_drop_do_not_wait_for_inflight_query() {
        // Cover both active and already-retiring workers at final UI teardown.
        for change_temperature in [false, true] {
            let (entered, entries) = mpsc::channel();
            let (release, releases) = mpsc::channel();
            let (finished, finishes) = mpsc::channel();
            let mut monitor = Monitor::new(|| {});
            monitor.configure_with(true, 1, true, move |_, _, _| {
                Ok(blocked_worker(entered, releases, finished))
            });
            entries.recv_timeout(Duration::from_secs(2)).unwrap();
            let before = Instant::now();
            if change_temperature {
                monitor.configure(true, 1, false);
                assert!(monitor.worker.is_none());
                assert!(monitor.retiring.is_some());
                assert!(monitor.reading().is_none());
            }
            drop(monitor);
            assert!(before.elapsed() < Duration::from_secs(1));
            assert!(finishes.try_recv().is_err());
            release.send(()).unwrap();
            finishes.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(entries.try_recv().is_err(), "Stop prevents another sample");
        }
    }

    #[test]
    fn default_monitor_poll_restarts_a_finished_worker() {
        let mut monitor = Monitor::new(|| {});
        monitor.configure_with(true, 1, false, |_, _, wake| {
            Worker::spawn(Duration::from_secs(5), || test_reading(1.0), wake)
        });
        let worker = monitor.worker.as_ref().unwrap();
        worker.request_stop();
        wait_finished(worker);
        let mut restarted = false;
        monitor.poll_with(|_, _, wake| {
            restarted = true;
            Worker::spawn(Duration::from_secs(5), || test_reading(2.0), wake)
        });
        assert!(restarted);
        assert!(monitor.retiring.is_none());
        monitor.worker.as_ref().unwrap().request_stop();
        wait_finished(monitor.worker.as_ref().unwrap());
    }

    #[test]
    fn default_monitor_disabled_while_retiring_does_not_restart_after_exit() {
        let (entered, entries) = mpsc::channel();
        let (release, releases) = mpsc::channel();
        let (finished, finishes) = mpsc::channel();
        let mut monitor = Monitor::new(|| {});
        monitor.configure_with(true, 1, true, move |_, _, _| {
            Ok(blocked_worker(entered, releases, finished))
        });
        entries.recv_timeout(Duration::from_secs(2)).unwrap();
        monitor.configure(false, 1, false);
        monitor.configure(true, 5, true);
        monitor.configure(false, 2, false);
        release.send(()).unwrap();
        finishes.recv_timeout(Duration::from_secs(2)).unwrap();
        wait_finished(monitor.retiring.as_ref().unwrap());
        monitor.poll_with(|_, _, _| panic!("disabled monitor must remain stopped"));
        assert!(monitor.worker.is_none());
        assert!(monitor.retiring.is_none());
        assert!(monitor.reading().is_none());
    }

    #[test]
    fn startup_failures_are_throttled_until_retry_or_changed_settings() {
        fn fail(_: Duration, _: bool, _: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Worker> {
            Err(std::io::Error::other("thread creation unavailable"))
        }
        let mut monitor = Monitor::new(|| {});
        monitor.configure_with(true, 1, false, fail);
        assert_eq!(
            monitor.error.as_deref(),
            Some("thread creation unavailable")
        );
        for _ in 0..100 {
            monitor.poll_with(|_, _, _| panic!("poll must respect the retry deadline"));
            monitor.configure_with(true, 1, false, |_, _, _| {
                panic!("unchanged overlay settings must respect the retry deadline")
            });
        }
        monitor.retry_at = Some(Instant::now());
        let mut retried = false;
        monitor.poll_with(|interval, temperatures, wake| {
            retried = true;
            fail(interval, temperatures, wake)
        });
        assert!(retried);
        monitor.configure_with(true, 5, true, |interval, temperatures, wake| {
            assert_eq!(interval, Duration::from_secs(5));
            assert!(temperatures);
            Worker::spawn(interval, || test_reading(1.0), wake)
        });
        assert!(monitor.worker.is_some());
        assert!(monitor.error.is_none());
        assert!(monitor.retry_at.is_none());
        monitor.worker.as_ref().unwrap().request_stop();
        wait_finished(monitor.worker.as_ref().unwrap());
    }

    #[test]
    fn temperatures_can_be_hidden_without_hiding_utilization() {
        assert_eq!(menu_reading(Some(28.0), Some(54.0), true), " 28%  54°C");
        assert_eq!(menu_reading(Some(28.0), None, true), " 28%  --°C");
        assert_eq!(menu_reading(Some(28.0), Some(54.0), false), " 28%");
        assert_eq!(menu_temperature(Some(f64::NAN)), " --°C");
        assert_eq!(menu_temperature(Some(151.0)), " --°C");
        assert_eq!(menu_temperature(Some(150.0)), "150°C");
    }

    #[test]
    fn menu_percent_has_constant_width_and_distinguishes_unavailable() {
        for value in [
            Some(0.0),
            Some(9.5),
            Some(99.6),
            Some(100.0),
            None,
            Some(f64::NAN),
            Some(-1.0),
        ] {
            assert_eq!(menu_percent(value).len(), 4);
        }
        assert_eq!(menu_percent(None), " --%");
        assert_eq!(menu_percent(Some(0.0)), "  0%");
        assert_eq!(menu_percent(Some(99.6)), "100%");
    }

    #[test]
    fn worker_changes_interval_stops_promptly_and_keeps_only_latest_reading() {
        let (changed, changes) = mpsc::channel();
        let mut count = 0.0;
        let worker = Worker::spawn(
            Duration::from_secs(5),
            move || {
                count += 1.0;
                Reading {
                    cpu: Some(count),
                    gpu: None,
                    temperatures: Temperatures::default(),
                    at: Instant::now(),
                }
            },
            Arc::new(move || {
                let _ = changed.send(());
            }),
        )
        .unwrap();
        changes.recv_timeout(Duration::from_secs(2)).unwrap();
        worker
            .command
            .send(Command::Interval(Duration::from_millis(10)))
            .unwrap();
        for _ in 0..3 {
            changes.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        assert!(worker.latest.lock().unwrap().as_ref().unwrap().cpu.unwrap() >= 4.0);
        worker
            .command
            .send(Command::Interval(Duration::from_secs(5)))
            .unwrap();
        let before = Instant::now();
        drop(worker);
        assert!(before.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn disable_removes_worker_and_stale_readings_are_hidden() {
        let (changed, changes) = mpsc::channel();
        let mut monitor = Monitor::new(|| {});
        monitor.configure(false, 2, true);
        assert!(monitor.worker.is_none());
        monitor.worker = Some(
            Worker::spawn(
                Duration::from_secs(5),
                || Reading {
                    cpu: Some(12.0),
                    gpu: Some(34.0),
                    temperatures: Temperatures::default(),
                    at: Instant::now(),
                },
                Arc::new(move || {
                    let _ = changed.send(());
                }),
            )
            .unwrap(),
        );
        changes.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(monitor.reading().unwrap().cpu, Some(12.0));
        monitor
            .worker
            .as_ref()
            .unwrap()
            .latest
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .at = Instant::now() - Duration::from_secs(30);
        assert!(monitor.reading().is_none());
        monitor.configure(false, 2, true);
        assert!(monitor.worker.is_none());
        assert!(monitor.reading().is_none());
    }
}
