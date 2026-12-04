//! On-demand connection snapshots. The UI never performs OS queries or retains
//! a previous application's result while a new request is being collected.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tm_core::{AppKey, ConnectionReport};

pub const DISPLAY_LIMIT: usize = 200;
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct Details {
    pub updated_at: Instant,
    pub total: usize,
    pub established: usize,
    pub listening: usize,
    pub result: Result<ConnectionReport, String>,
}

#[derive(Default)]
struct State {
    app: Option<AppKey>,
    revision: u64,
    details: Option<Arc<Details>>,
}

#[derive(Clone, Default)]
pub struct Requests(Arc<Mutex<State>>);

impl Requests {
    pub fn select(&self, app: Option<AppKey>) {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if state.app != app {
            state.app = app;
            state.revision = state.revision.wrapping_add(1);
            state.details = None;
        }
    }

    pub fn details(&self, app: &AppKey) -> Option<Arc<Details>> {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        (state.app.as_ref() == Some(app))
            .then(|| state.details.clone())
            .flatten()
    }
}

pub struct Worker {
    requests: Requests,
    last_query: Option<(u64, Instant)>,
    #[cfg(any(windows, test))]
    query: Option<std::thread::JoinHandle<QueryResult>>,
}

#[cfg(any(windows, test))]
type QueryResult = (u64, Instant, Result<ConnectionReport, String>);

impl Worker {
    pub fn new(requests: Requests) -> Self {
        Self {
            requests,
            last_query: None,
            #[cfg(any(windows, test))]
            query: None,
        }
    }

    pub fn refresh(&mut self, query: impl FnOnce(&AppKey) -> Result<ConnectionReport, String>) {
        self.refresh_at(Instant::now(), query);
    }

    fn refresh_at(
        &mut self,
        now: Instant,
        query: impl FnOnce(&AppKey) -> Result<ConnectionReport, String>,
    ) {
        let Some((app, revision)) = self.request_at(now) else {
            return;
        };
        self.complete(revision, now, query(&app));
    }

    #[cfg(any(windows, test))]
    pub fn refresh_async(
        &mut self,
        query: impl FnOnce(&AppKey) -> Result<ConnectionReport, String> + Send + 'static,
    ) {
        if let Some(job) = self.query.as_ref() {
            if !job.is_finished() {
                return;
            }
            if let Some(job) = self.query.take() {
                if let Ok((revision, at, result)) = job.join() {
                    self.complete(revision, at, result);
                }
            }
        }
        let now = Instant::now();
        let Some((app, revision)) = self.request_at(now) else {
            return;
        };
        match std::thread::Builder::new()
            .name("connections".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| query(&app)))
                    .unwrap_or_else(|_| Err("连接详情查询线程异常".into()));
                (revision, Instant::now(), result)
            }) {
            Ok(job) => self.query = Some(job),
            Err(error) => {
                self.complete(revision, now, Err(format!("无法启动连接详情查询：{error}")))
            }
        }
    }

    fn request_at(&mut self, now: Instant) -> Option<(AppKey, u64)> {
        let (app, revision) = {
            let state = self
                .requests
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let app = state.app.clone()?;
            (app, state.revision)
        };
        if self.last_query.is_some_and(|(last, at)| {
            last == revision && now.saturating_duration_since(at) < REFRESH_INTERVAL
        }) {
            return None;
        }
        self.last_query = Some((revision, now));
        Some((app, revision))
    }

    fn complete(&self, revision: u64, now: Instant, mut result: Result<ConnectionReport, String>) {
        let (total, established, listening) = if let Ok(report) = &mut result {
            report.connections.sort_by(|a, b| {
                display_priority(a)
                    .cmp(&display_priority(b))
                    .then_with(|| a.cmp(b))
            });
            report.connections.dedup();
            let total = report.connections.len();
            let established = report
                .connections
                .iter()
                .filter(|row| row.state == tm_core::ConnectionState::Established)
                .count();
            let listening = report
                .connections
                .iter()
                .filter(|row| row.state == tm_core::ConnectionState::Listen)
                .count();
            report.connections.truncate(DISPLAY_LIMIT);
            (total, established, listening)
        } else {
            (0, 0, 0)
        };
        let mut state = self
            .requests
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // A hidden panel or a new selection invalidates any in-flight query.
        if state.revision == revision {
            state.details = Some(Arc::new(Details {
                updated_at: now,
                total,
                established,
                listening,
                result,
            }));
        }
    }
}

fn display_priority(connection: &tm_core::Connection) -> u8 {
    use tm_core::ConnectionState::*;
    match connection.state {
        Established => 0,
        SynSent | SynReceived => 1,
        Listen => 3,
        Bound => 4,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::{Connection, ConnectionEndpoint, ConnectionProtocol, ConnectionState};

    #[test]
    fn requests_are_throttled_and_inflight_results_cannot_cross_selection() {
        let requests = Requests::default();
        let mut worker = Worker::new(requests.clone());
        let now = Instant::now();
        worker.refresh_at(now, |_| panic!("hidden panel must not query"));
        requests.select(Some(AppKey::from("a")));
        worker.refresh_at(now, |_| Ok(ConnectionReport::default()));
        assert!(requests.details(&AppKey::from("a")).is_some());
        let first = requests.details(&AppKey::from("a")).unwrap();
        assert!(Arc::ptr_eq(
            &first,
            &requests.details(&AppKey::from("a")).unwrap()
        ));
        worker.refresh_at(now + Duration::from_secs(1), |_| panic!("must throttle"));
        worker.refresh_at(now + Duration::from_secs(2), |_| {
            requests.select(Some(AppKey::from("b")));
            Ok(ConnectionReport::default())
        });
        assert!(requests.details(&AppKey::from("a")).is_none());
        assert!(requests.details(&AppKey::from("b")).is_none());
        worker.refresh_at(now + Duration::from_secs(2), |_| Err("offline".into()));
        assert!(requests
            .details(&AppKey::from("b"))
            .unwrap()
            .result
            .is_err());
        requests.select(None);
        assert!(requests.details(&AppKey::from("b")).is_none());
    }

    #[test]
    fn background_query_does_not_block_sampling_or_publish_an_obsolete_selection() {
        let requests = Requests::default();
        requests.select(Some(AppKey::from("a")));
        let mut worker = Worker::new(requests.clone());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        worker.refresh_async(move |_| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(ConnectionReport::default())
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        requests.select(Some(AppKey::from("b")));
        worker.refresh_async(|_| panic!("at most one OS query can be running"));
        assert!(requests.details(&AppKey::from("b")).is_none());
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.query.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        worker.refresh_async(|app| {
            assert_eq!(app.as_str(), "b");
            Err("new selection".into())
        });
        assert!(requests.details(&AppKey::from("a")).is_none());
        assert!(requests.details(&AppKey::from("b")).is_none());
        while !worker.query.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        worker.refresh_async(|_| panic!("query must respect the refresh interval"));
        assert_eq!(
            requests
                .details(&AppKey::from("b"))
                .unwrap()
                .result
                .as_ref()
                .unwrap_err(),
            "new selection"
        );
    }

    #[test]
    fn rows_are_deduplicated_bounded_and_replaced_on_failure() {
        let requests = Requests::default();
        requests.select(Some(AppKey::from("a")));
        let mut worker = Worker::new(requests.clone());
        let now = Instant::now();
        worker.refresh_at(now, |_| {
            let mut rows: Vec<_> = (0..250)
                .rev()
                .map(|port| Connection {
                    pid: 1,
                    protocol: ConnectionProtocol::Tcp4,
                    local: ConnectionEndpoint {
                        address: "127.0.0.1".into(),
                        port,
                    },
                    remote: None,
                    state: ConnectionState::Listen,
                })
                .collect();
            rows.push(rows[0].clone());
            Ok(ConnectionReport {
                connections: rows,
                warning: Some("TCP/IPv6: unavailable".into()),
                unverified_processes: 7,
            })
        });
        let details = requests.details(&AppKey::from("a")).unwrap();
        assert_eq!(details.total, 250);
        let report = details.result.as_ref().unwrap();
        assert_eq!(report.warning.as_deref(), Some("TCP/IPv6: unavailable"));
        assert_eq!(report.unverified_processes, 7);
        let rows = &report.connections;
        assert_eq!(rows.len(), DISPLAY_LIMIT);
        assert_eq!(rows[0].local.port, 0);
        worker.refresh_at(now + REFRESH_INTERVAL, |_| Err("offline".into()));
        let details = requests.details(&AppKey::from("a")).unwrap();
        assert_eq!(details.total, 0);
        assert_eq!(details.result.as_ref().unwrap_err(), "offline");
    }

    #[test]
    fn summary_counts_precede_display_limit_and_established_rows_stay_visible() {
        let requests = Requests::default();
        requests.select(Some(AppKey::from("app")));
        let mut worker = Worker::new(requests.clone());
        worker.refresh(|_| {
            let mut connections: Vec<_> = (0..250)
                .map(|port| Connection {
                    pid: 1,
                    protocol: ConnectionProtocol::Tcp4,
                    local: ConnectionEndpoint {
                        address: "127.0.0.1".into(),
                        port,
                    },
                    remote: None,
                    state: ConnectionState::Listen,
                })
                .collect();
            connections.push(Connection {
                pid: 999,
                protocol: ConnectionProtocol::Tcp4,
                local: ConnectionEndpoint {
                    address: "192.0.2.1".into(),
                    port: 52100,
                },
                remote: Some(ConnectionEndpoint {
                    address: "198.51.100.1".into(),
                    port: 443,
                }),
                state: ConnectionState::Established,
            });
            Ok(ConnectionReport {
                connections,
                warning: None,
                unverified_processes: 0,
            })
        });
        let details = requests.details(&AppKey::from("app")).unwrap();
        assert_eq!(
            (details.total, details.established, details.listening),
            (251, 1, 250)
        );
        let rows = &details.result.as_ref().unwrap().connections;
        assert_eq!(rows.len(), DISPLAY_LIMIT);
        assert_eq!(rows[0].state, ConnectionState::Established);
    }
}
