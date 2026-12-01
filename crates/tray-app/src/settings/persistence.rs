//! Keep unsaved preferences until an atomic write succeeds. Retries always use
//! the current settings, so an older failed write cannot undo newer changes.
use std::io;
use std::time::{Duration, Instant};

use super::Settings;

#[derive(Default)]
pub(crate) struct SaveState {
    dirty: bool,
    retry_at: Option<Instant>,
    failures: u32,
    error: Option<String>,
}

impl SaveState {
    pub fn request(&mut self) {
        self.dirty = true;
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn flush(&mut self, settings: &Settings, now: Instant, force: bool) {
        self.flush_with(now, force, || settings.save());
    }

    fn flush_with(&mut self, now: Instant, force: bool, save: impl FnOnce() -> io::Result<()>) {
        if !self.dirty || (!force && self.retry_at.is_some_and(|at| now < at)) {
            return;
        }
        match save() {
            Ok(()) => {
                if self.error.take().is_some() {
                    log::info!(target: "tramoing::settings", "设置保存已恢复");
                }
                self.dirty = false;
                self.retry_at = None;
                self.failures = 0;
            }
            Err(error) => {
                let message = error.to_string();
                if self.error.as_deref() != Some(&message) {
                    log::error!(target: "tramoing::settings", "保存设置失败，将自动重试：{message}");
                }
                self.error = Some(message);
                self.failures = self.failures.saturating_add(1);
                let delay =
                    Duration::from_secs((1u64 << self.failures.saturating_sub(1).min(5)).min(30));
                // Base the delay on completion, not the start of a slow disk write.
                self.retry_at = Some(now.max(Instant::now()) + delay);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_write_remains_pending_and_recovery_saves_the_latest_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.conf");
        std::fs::create_dir(&path).unwrap();
        let mut settings = Settings::default();
        let mut state = SaveState::default();
        let now = Instant::now();
        state.request();
        state.flush_with(now, false, || {
            tm_store::files::atomic_write(&path, settings.serialize().as_bytes())
        });
        assert!(state.dirty);
        assert!(state.error().is_some());
        let retry_at = state.retry_at.unwrap();
        std::fs::remove_dir(&path).unwrap();
        settings.max_apps = 20;
        settings.game_overlay.opacity = 73;
        state.request();
        state.flush_with(retry_at - Duration::from_millis(1), false, || {
            panic!("new edits must not bypass the failed-write backoff")
        });
        state.flush_with(retry_at, false, || {
            tm_store::files::atomic_write(&path, settings.serialize().as_bytes())
        });
        assert_eq!(
            Settings::parse(&std::fs::read_to_string(path).unwrap()),
            settings
        );
        assert!(!state.dirty);
        assert!(state.error().is_none());
        state.flush_with(retry_at + Duration::from_secs(60), false, || {
            panic!("a successful save must stop retries")
        });
    }

    #[test]
    fn persistent_errors_back_off_and_new_changes_keep_the_deadline() {
        let mut state = SaveState::default();
        let mut now = Instant::now() + Duration::from_secs(1);
        state.request();
        for seconds in [1, 2, 4, 8, 16, 30, 30] {
            state.flush_with(now, false, || Err(io::Error::other("disk unavailable")));
            let next = state.retry_at.unwrap();
            assert_eq!(next.duration_since(now), Duration::from_secs(seconds));
            state.request();
            state.flush_with(next - Duration::from_millis(1), false, || {
                panic!("must wait until the retry deadline")
            });
            now = next;
        }
    }

    #[test]
    fn exit_flush_bypasses_backoff_but_only_clears_pending_on_success() {
        let mut state = SaveState::default();
        let now = Instant::now();
        state.request();
        state.flush_with(now, false, || Err(io::Error::other("locked")));
        state.flush_with(now, true, || Err(io::Error::other("still locked")));
        assert!(state.dirty);
        assert_eq!(state.error(), Some("still locked"));
        state.flush_with(now, true, || Ok(()));
        assert!(!state.dirty);
        assert!(state.error().is_none());
    }
}
