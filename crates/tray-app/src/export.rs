//! 导出任务在后台执行，界面仅轮询结果；正常退出时等待文件写完。
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::i18n::Lang;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportRange {
    Hours24,
    Days7,
    Days30,
    #[default]
    All,
}

impl ExportRange {
    pub const ALL: [Self; 4] = [Self::Hours24, Self::Days7, Self::Days30, Self::All];

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Hours24 => "export.range_24h",
            Self::Days7 => "export.range_7d",
            Self::Days30 => "export.range_30d",
            Self::All => "export.range_all",
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
            Self::All => "all",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|range| range.token() == value)
    }

    /// Capture on the calling thread, before the export worker starts. The
    /// interval contains exactly N minute buckets, including the current one.
    pub fn capture(self) -> ExportRequest {
        self.at(SystemTime::now())
    }

    fn at(self, now: SystemTime) -> ExportRequest {
        let seconds = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .min((i64::MAX - 60) as u64) as i64;
        let end = seconds / 60 * 60 + 60;
        let seconds = match self {
            Self::Hours24 => 86_400,
            Self::Days7 => 7 * 86_400,
            Self::Days30 => 30 * 86_400,
            Self::All => {
                return ExportRequest {
                    range: self,
                    from: 0,
                    to: i64::MAX,
                }
            }
        };
        ExportRequest {
            range: self,
            from: end.saturating_sub(seconds).max(0),
            to: end,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportRequest {
    range: ExportRange,
    from: i64,
    to: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeArgumentError {
    Missing,
    Invalid(String),
    Duplicate,
}

impl RangeArgumentError {
    pub fn message(&self, lang: Lang) -> String {
        match self {
            Self::Missing => lang.t("cli.export_range_missing").into(),
            Self::Invalid(value) => lang.format("cli.export_range_invalid", &[("value", value)]),
            Self::Duplicate => lang.t("cli.export_range_duplicate").into(),
        }
    }
}

/// Only export's optional range argument is interpreted here. Existing command
/// flags retain their behavior; omitted range keeps the historical all-data export.
pub fn parse_range_argument(args: &[String]) -> Result<ExportRange, RangeArgumentError> {
    let mut range = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let value = if arg == "--range" {
            index += 1;
            Some(
                args.get(index)
                    .filter(|value| !value.starts_with('-'))
                    .ok_or(RangeArgumentError::Missing)?
                    .as_str(),
            )
        } else {
            arg.strip_prefix("--range=")
        };
        if let Some(value) = value {
            if range.is_some() {
                return Err(RangeArgumentError::Duplicate);
            }
            if value.is_empty() {
                return Err(RangeArgumentError::Missing);
            }
            range = Some(
                ExportRange::parse(value)
                    .ok_or_else(|| RangeArgumentError::Invalid(value.into()))?,
            );
        }
        index += 1;
    }
    Ok(range.unwrap_or_default())
}

/// Data returned by the worker. Format only when displayed so a language change
/// during export takes effect. Paths remain absolute for CLI and opening files.
#[derive(Debug)]
pub struct ExportedHistory {
    range: ExportRange,
    pub rows: u64,
    pub path: String,
}

pub fn export_history_csv(request: ExportRequest) -> Result<ExportedHistory, String> {
    let result = export_history_to(
        &crate::engine::db_path(),
        request,
        &[
            tm_store::default_export_dir(),
            tm_store::data_dir().join("exports"),
        ],
    );
    match &result {
        Ok(report) => {
            log::info!(target: "tramoing::export", "导出完成（{}）：{} 行 → {}", request.range.token(), report.rows, report.path)
        }
        Err(error) => log::error!(target: "tramoing::export", "导出失败：{error}"),
    }
    result
}

fn export_history_to(
    database: &std::path::Path,
    request: ExportRequest,
    directories: &[std::path::PathBuf],
) -> Result<ExportedHistory, String> {
    let empty = || ExportedHistory {
        range: request.range,
        rows: 0,
        path: String::new(),
    };
    if !database.try_exists().map_err(|e| e.to_string())? {
        return Ok(empty());
    }
    let store = tm_store::Store::open_read_only(database).map_err(|e| e.to_string())?;
    let has_rows = store
        .has_samples_between(request.from, request.to)
        .map_err(|e| e.to_string())?;
    if !has_rows {
        return Ok(empty());
    }
    let stamp = store.local_now_stamp().map_err(|e| e.to_string())?;
    let mut last_error = String::new();
    for directory in directories {
        for suffix in 0..1000 {
            let stem = if request.range == ExportRange::All {
                format!("Tramoing-{stamp}")
            } else {
                format!("Tramoing-{stamp}-{}", request.range.token())
            };
            let name = if suffix == 0 {
                format!("{stem}.csv")
            } else {
                format!("{stem}-{suffix}.csv")
            };
            let path = directory.join(name);
            match store.export_csv(request.from, request.to, &path) {
                Ok(rows) => {
                    return Ok(ExportedHistory {
                        range: request.range,
                        rows,
                        path: path.to_string_lossy().into_owned(),
                    })
                }
                Err(tm_store::StoreError::Io(error))
                    if error.kind() == std::io::ErrorKind::AlreadyExists =>
                {
                    last_error = error.to_string();
                }
                Err(error) => {
                    last_error = error.to_string();
                    break;
                }
            }
        }
    }
    Err(last_error)
}

pub fn export_message(result: &Result<ExportedHistory, String>, lang: Lang) -> String {
    match result {
        Ok(report) if report.rows == 0 && report.range != ExportRange::All => {
            lang.t("export.no_history_in_range").into()
        }
        Ok(report) if report.rows == 0 => lang.t("export.no_history").into(),
        Ok(report) => lang.format(
            "export.completed",
            &[("count", &report.rows.to_string()), ("path", &report.path)],
        ),
        Err(error) => lang.format("export.failed", &[("error", error)]),
    }
}

pub struct ExportJob<T = String> {
    result: Receiver<T>,
    worker: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> ExportJob<T> {
    pub fn start(
        export: impl FnOnce() -> T + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, result) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("file-export".into())
            .spawn(move || {
                let message = export();
                let _ = tx.send(message);
                wake();
            })?;
        Ok(Self {
            result,
            worker: Some(worker),
        })
    }

    pub fn try_result(&self) -> Result<T, TryRecvError> {
        self.result.try_recv()
    }
}

impl<T> Drop for ExportJob<T> {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn finite_ranges_capture_exact_minute_buckets_and_exclude_the_next_minute() {
        let minute = 100 * 86_400;
        for (range, days) in [
            (ExportRange::Hours24, 1),
            (ExportRange::Days7, 7),
            (ExportRange::Days30, 30),
        ] {
            let request = range.at(UNIX_EPOCH + Duration::from_secs(minute + 42));
            assert_eq!(request.from, (minute + 60 - days * 86_400) as i64);
            assert_eq!(request.to, (minute + 60) as i64);
            assert_eq!(request.to - request.from, (days * 86_400) as i64);
            assert_eq!(
                request,
                range.at(UNIX_EPOCH + Duration::from_secs(minute + 59))
            );
            let next = range.at(UNIX_EPOCH + Duration::from_secs(minute + 60));
            assert_eq!(next.from - request.from, 60);
            assert_eq!(next.to - request.to, 60);
        }
        let beginning = ExportRange::Hours24.at(UNIX_EPOCH);
        assert_eq!((beginning.from, beginning.to), (0, 60));
        let all = ExportRange::All.at(UNIX_EPOCH);
        assert_eq!((all.from, all.to), (0, i64::MAX));
        assert_eq!(ExportRange::default(), ExportRange::All);
    }

    #[test]
    fn range_arguments_are_explicit_and_reject_missing_invalid_or_duplicate_values() {
        let parse = |args: &[&str]| {
            parse_range_argument(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(parse(&["--export"]), Ok(ExportRange::All));
        for range in ExportRange::ALL {
            assert_eq!(parse(&["--export", "--range", range.token()]), Ok(range));
            assert_eq!(
                parse(&["--export", &format!("--range={}", range.token())]),
                Ok(range)
            );
        }
        for args in [
            vec!["--export", "--range"],
            vec!["--range", "--export"],
            vec!["--export", "--range="],
        ] {
            assert_eq!(parse(&args), Err(RangeArgumentError::Missing));
        }
        assert_eq!(
            parse(&["--export", "--range", "2d"]),
            Err(RangeArgumentError::Invalid("2d".into()))
        );
        assert_eq!(
            parse(&["--export", "--range=24h", "--range", "all"]),
            Err(RangeArgumentError::Duplicate)
        );
    }

    #[test]
    fn selected_history_is_filtered_without_overwriting_an_existing_export() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("history.db");
        let destination = root.path().join("exports");
        let now = UNIX_EPOCH + Duration::from_secs(100 * 86_400 + 42);
        let mut store = tm_store::Store::open(&database).unwrap();
        for range in [
            ExportRange::Hours24,
            ExportRange::Days7,
            ExportRange::Days30,
        ] {
            let request = range.at(now);
            for (at, label) in [
                (request.from - 60, "before"),
                (request.from, "first"),
                (request.to - 60, "current"),
                (request.to, "future"),
            ] {
                store
                    .add_deltas(
                        UNIX_EPOCH + Duration::from_secs(at as u64),
                        &[(
                            tm_core::AppKey::new(format!("{}-{label}", range.token())),
                            101,
                            17,
                        )],
                    )
                    .unwrap();
            }
            let report =
                export_history_to(&database, request, std::slice::from_ref(&destination)).unwrap();
            let text = std::fs::read_to_string(&report.path).unwrap();
            assert!(text.contains(&format!(",{}-first,", range.token())));
            assert!(text.contains(&format!(",{}-current,", range.token())));
            assert!(!text.contains(&format!(",{}-before,", range.token())));
            assert!(!text.contains("-future,"));
            assert!(report.path.contains(&format!("-{}.csv", range.token())));
            std::fs::write(&report.path, "user edited this export").unwrap();
            let second =
                export_history_to(&database, request, std::slice::from_ref(&destination)).unwrap();
            assert_ne!(report.path, second.path);
            assert_eq!(
                std::fs::read_to_string(report.path).unwrap(),
                "user edited this export"
            );
        }
        let all = export_history_to(&database, ExportRange::All.at(now), &[destination]).unwrap();
        assert_eq!(all.rows, 12);
        let text = std::fs::read_to_string(all.path).unwrap();
        assert!(text.contains("-before,"));
        assert!(text.contains("-future,"));
    }

    #[test]
    fn no_matching_history_does_not_create_a_file_and_export_falls_back_to_next_directory() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("history.db");
        let fallback = root.path().join("exports");
        let request = ExportRange::Hours24.at(UNIX_EPOCH + Duration::from_secs(172_842));
        let mut store = tm_store::Store::open(&database).unwrap();
        store
            .add_deltas(UNIX_EPOCH, &[(tm_core::AppKey::new("old"), 100, 0)])
            .unwrap();
        let empty = export_history_to(&database, request, std::slice::from_ref(&fallback)).unwrap();
        assert_eq!(empty.rows, 0);
        assert!(empty.path.is_empty());
        let result = Ok(empty);
        assert_eq!(
            export_message(&result, Lang::EN),
            "No history in the selected range"
        );
        assert_eq!(
            export_message(&result, Lang::ZH_CN),
            "所选范围内没有历史数据"
        );
        assert!(!fallback.exists());
        store
            .add_deltas(
                UNIX_EPOCH + Duration::from_secs(request.from as u64),
                &[(tm_core::AppKey::new("inside"), 100, 0)],
            )
            .unwrap();
        let blocked = root.path().join("not-a-directory");
        std::fs::write(&blocked, "preserve").unwrap();
        let report =
            export_history_to(&database, request, &[blocked.clone(), fallback.clone()]).unwrap();
        assert_eq!(report.rows, 1);
        assert!(std::path::Path::new(&report.path).starts_with(fallback));
        assert_eq!(std::fs::read_to_string(blocked).unwrap(), "preserve");
    }

    #[test]
    fn export_results_use_the_language_at_display_time() {
        let result = Ok(ExportedHistory {
            range: ExportRange::All,
            rows: 7,
            path: "/tmp/{count}.csv".into(),
        });
        assert_eq!(
            export_message(&result, Lang::EN),
            "Exported 7 rows → /tmp/{count}.csv"
        );
        assert_eq!(
            export_message(&result, Lang::ZH_CN),
            "已导出 7 行 → /tmp/{count}.csv"
        );
        assert_eq!(
            export_message(&Err("disk full".into()), Lang::EN),
            "Export failed: disk full"
        );
    }

    #[test]
    fn slow_export_keeps_caller_available_and_wakes_it_after_completion() {
        let (release, blocked) = mpsc::channel();
        let (ready, woke) = mpsc::channel();
        let job = ExportJob::<String>::start(
            move || {
                blocked.recv().unwrap();
                "exported".into()
            },
            move || {
                ready.send(()).unwrap();
            },
        )
        .unwrap();
        assert_eq!(job.try_result(), Err(TryRecvError::Empty));
        release.send(()).unwrap();
        woke.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(job.try_result().unwrap(), "exported");
    }

    #[test]
    fn shutdown_waits_for_the_export_to_finish() {
        let (done, completed) = mpsc::channel();
        let job = ExportJob::<String>::start(
            move || {
                done.send(()).unwrap();
                "done".into()
            },
            || {},
        )
        .unwrap();
        drop(job);
        assert_eq!(completed.try_recv(), Ok(()));
    }
}
