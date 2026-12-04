//! Keep unsaved preferences until an atomic write succeeds. Retries always use
//! the current settings, so an older failed write cannot undo newer changes.
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use super::Settings;

const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(crate) struct SaveState {
    dirty: bool,
    save_at: Option<Instant>,
    pending_read: Option<PendingRead>,
    retry_at: Option<Instant>,
    failures: u32,
    error: Option<String>,
}

/// Only allocated if startup failed to read the existing file.
struct PendingRead {
    previous: Settings,
    edits: BTreeMap<String, String>,
    removed_pins: Vec<String>,
}

impl PendingRead {
    fn record(&mut self, settings: &Settings) {
        // Both strings use the same serializer and field order. Keep the latest
        // explicit edit even if its value has since returned to the UI default.
        let previous = self.previous.serialize();
        let current = settings.serialize();
        for (before, after) in previous.lines().zip(current.lines()) {
            if before != after {
                if let Some((key, value)) = after.split_once('=') {
                    if key != "pinned_apps" {
                        self.edits.insert(key.into(), value.into());
                    }
                }
            }
        }
        for app in &self.previous.pinned_apps {
            if !settings.is_pinned(app)
                && !self
                    .removed_pins
                    .iter()
                    .any(|removed| super::same_app(app, removed))
            {
                self.removed_pins.push(app.clone());
            }
        }
        self.previous = settings.clone();
    }

    fn merge(self, original: String) -> Settings {
        let mut text = original;
        for (key, value) in self.edits {
            text.push('\n');
            text.push_str(&key);
            text.push('=');
            text.push_str(&value);
        }
        let mut settings = Settings::parse(&text);
        settings.pinned_apps.retain(|app| {
            !self
                .removed_pins
                .iter()
                .any(|removed| super::same_app(app, removed))
        });
        for app in self.previous.pinned_apps {
            if !settings.is_pinned(&app) {
                settings.toggle_pin(&app);
            }
        }
        settings
    }
}

impl SaveState {
    pub fn load(path: &Path) -> (Settings, Self) {
        let mut state = Self::default();
        let settings = Settings::read_from(path).unwrap_or_else(|error| {
            state.pending_read = Some(PendingRead {
                previous: Settings::default(),
                edits: BTreeMap::new(),
                removed_pins: Vec::new(),
            });
            state.failed(Instant::now(), error);
            Settings::default()
        });
        (settings, state)
    }

    pub fn awaiting_read(&self) -> bool {
        self.pending_read.is_some()
    }

    pub fn retention_days(&self, settings: &Settings) -> Option<i64> {
        (!self.awaiting_read()).then_some(settings.retention_days)
    }

    pub fn request(&mut self, settings: &Settings) {
        self.request_at(settings, Instant::now());
    }

    fn request_at(&mut self, settings: &Settings, now: Instant) {
        self.dirty = true;
        self.save_at = Some(now + SAVE_DEBOUNCE);
        if let Some(pending) = &mut self.pending_read {
            pending.record(settings);
        }
    }

    pub fn next_flush_after(&self, now: Instant) -> Option<Duration> {
        if !self.dirty && !self.awaiting_read() {
            return None;
        }
        let due = if self.awaiting_read() {
            self.retry_at
        } else {
            self.save_at.max(self.retry_at)
        };
        Some(due.unwrap_or(now).saturating_duration_since(now))
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// True when the UI must apply preferences recovered from disk.
    pub fn flush(&mut self, settings: &mut Settings, now: Instant, force: bool) -> bool {
        if !self.awaiting_read() && !self.dirty {
            return false;
        }
        self.flush_to(&Settings::path(), settings, now, force)
    }

    fn flush_to(
        &mut self,
        path: &Path,
        settings: &mut Settings,
        now: Instant,
        force: bool,
    ) -> bool {
        let mut recovered = false;
        if self.awaiting_read() {
            if !force && self.retry_at.is_some_and(|at| now < at) {
                return false;
            }
            match std::fs::read_to_string(path) {
                Ok(text) => {
                    *settings = self.pending_read.take().unwrap().merge(text);
                    self.retry_at = None;
                    self.failures = 0;
                    self.error = None;
                    recovered = true;
                }
                Err(error) => {
                    self.failed(now, error);
                    return false;
                }
            }
        }
        self.flush_with(now, force, || {
            tm_store::files::atomic_write(path, settings.serialize().as_bytes())
        });
        recovered
    }

    fn flush_with(&mut self, now: Instant, force: bool, save: impl FnOnce() -> io::Result<()>) {
        if !self.dirty || (!force && self.save_at.max(self.retry_at).is_some_and(|at| now < at)) {
            return;
        }
        match save() {
            Ok(()) => {
                if self.error.take().is_some() {
                    log::info!(target: "tramoing::settings", "设置保存已恢复");
                }
                self.dirty = false;
                self.save_at = None;
                self.retry_at = None;
                self.failures = 0;
            }
            Err(error) => self.failed(now, error),
        }
    }

    fn failed(&mut self, now: Instant, error: io::Error) {
        let message = error.to_string();
        if self.error.as_deref() != Some(&message) {
            let operation = if self.awaiting_read() {
                "读取"
            } else {
                "保存"
            };
            log::error!(target: "tramoing::settings", "{operation}设置失败，将自动重试：{message}");
        }
        self.error = Some(message);
        self.failures = self.failures.saturating_add(1);
        let delay = Duration::from_secs((1u64 << self.failures.saturating_sub(1).min(5)).min(30));
        self.retry_at = Some(now.max(Instant::now()) + delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapid_edits_save_only_the_final_value_after_the_quiet_period() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.conf");
        let mut settings = Settings::default();
        let mut state = SaveState::default();
        let start = Instant::now();
        for (offset, limit) in [(0, 5), (100, 10), (200, 20)] {
            let now = start + Duration::from_millis(offset);
            settings.max_apps = limit;
            state.request_at(&settings, now);
            state.flush_to(&path, &mut settings, now, false);
            assert!(!path.exists());
        }
        let last = start + Duration::from_millis(200);
        assert_eq!(state.next_flush_after(last), Some(SAVE_DEBOUNCE));
        state.flush_to(&path, &mut settings, last + SAVE_DEBOUNCE, false);
        assert_eq!(Settings::read_from(&path).unwrap().max_apps, 20);
        assert_eq!(state.next_flush_after(last + SAVE_DEBOUNCE), None);
        settings.max_apps = 5;
        state.request_at(&settings, last + SAVE_DEBOUNCE);
        state.flush_to(&path, &mut settings, last + SAVE_DEBOUNCE, true);
        assert_eq!(Settings::read_from(&path).unwrap().max_apps, 5);
    }

    #[test]
    fn read_failure_protects_original_settings_and_merges_edits_after_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.conf");
        let damaged = b"retention_days=90\n#\xff";
        std::fs::write(&path, damaged).unwrap();
        let (mut settings, mut state) = SaveState::load(&path);
        assert_eq!(state.retention_days(&settings), None);
        settings.max_apps = 20;
        settings.last_check = 123;
        settings.game_overlay.opacity = 67;
        settings.alert_mb = 100;
        settings.toggle_pin("new app");
        settings.toggle_pin("remove me");
        state.request(&settings);
        settings.alert_mb = 0;
        settings.toggle_pin("remove me");
        state.request(&settings);
        let now = Instant::now() + SAVE_DEBOUNCE;
        assert!(!state.flush_to(&path, &mut settings, now, true));
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
        std::fs::remove_file(&path).unwrap();
        assert!(!state.flush_to(&path, &mut settings, now, true));
        assert!(!path.exists());
        assert_eq!(state.retention_days(&settings), None);

        std::fs::write(
            &path,
            "retention_days=90\nrow_limit=5\nupdate_check=off\nalert_mb=500\npinned_apps=[\"old app\",\"remove me\"]\ngame_overlay_x=123\n",
        )
        .unwrap();
        let due = state.retry_at.unwrap();
        assert!(state.flush_to(&path, &mut settings, due, false));
        assert_eq!(state.retention_days(&settings), Some(90));
        assert_eq!(settings.max_apps, 20);
        assert_eq!(settings.last_check, 123);
        assert!(!settings.update_check);
        assert_eq!(settings.alert_mb, 0);
        assert_eq!(settings.pinned_apps, ["old app", "new app"]);
        assert_eq!(settings.game_overlay.x, 123);
        assert_eq!(settings.game_overlay.opacity, 67);
        assert_eq!(Settings::read_from(&path).unwrap(), settings);
        assert!(state.error().is_none());
    }

    #[test]
    fn missing_and_legacy_settings_retain_the_default_policy_and_edits_still_apply() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.conf");
        for contents in [None, Some("row_limit=20\n")] {
            if let Some(contents) = contents {
                std::fs::write(&path, contents).unwrap();
            }
            let (mut settings, mut state) = SaveState::load(&path);
            assert_eq!(state.retention_days(&settings), Some(30));
            settings.retention_days = 7;
            state.request(&settings);
            assert!(!state.flush_to(&path, &mut settings, Instant::now() + SAVE_DEBOUNCE, false));
            assert_eq!(state.retention_days(&settings), Some(7));
            assert_eq!(Settings::read_from(&path).unwrap(), settings);
        }
    }

    #[test]
    fn failed_write_remains_pending_and_recovery_saves_the_latest_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.conf");
        std::fs::create_dir(&path).unwrap();
        let mut settings = Settings::default();
        let mut state = SaveState::default();
        state.request(&settings);
        let now = Instant::now() + SAVE_DEBOUNCE;
        state.flush_with(now, false, || {
            tm_store::files::atomic_write(&path, settings.serialize().as_bytes())
        });
        assert!(state.dirty);
        assert!(state.error().is_some());
        let retry_at = state.retry_at.unwrap();
        std::fs::remove_dir(&path).unwrap();
        settings.max_apps = 20;
        settings.game_overlay.opacity = 73;
        state.request(&settings);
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
        let settings = Settings::default();
        let mut state = SaveState::default();
        let mut now = Instant::now() + Duration::from_secs(1);
        state.request(&settings);
        for seconds in [1, 2, 4, 8, 16, 30, 30] {
            state.flush_with(now, false, || Err(io::Error::other("disk unavailable")));
            let next = state.retry_at.unwrap();
            assert_eq!(next.duration_since(now), Duration::from_secs(seconds));
            state.request(&settings);
            state.flush_with(next - Duration::from_millis(1), false, || {
                panic!("must wait until the retry deadline")
            });
            now = next;
        }
    }

    #[test]
    fn exit_flush_bypasses_backoff_but_only_clears_pending_on_success() {
        let settings = Settings::default();
        let mut state = SaveState::default();
        state.request(&settings);
        let now = Instant::now() + SAVE_DEBOUNCE;
        state.flush_with(now, false, || Err(io::Error::other("locked")));
        state.flush_with(now, true, || Err(io::Error::other("still locked")));
        assert!(state.dirty);
        assert_eq!(state.error(), Some("still locked"));
        state.flush_with(now, true, || Ok(()));
        assert!(!state.dirty);
        assert!(state.error().is_none());
    }
}
