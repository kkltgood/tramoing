//! Replace a verified pending release only after its successor is ready.

use super::*;

impl Updater {
    pub fn is_checking(&self) -> bool {
        matches!(self.phase, Phase::Checking)
    }

    pub fn ready_prompt_version(&self) -> Option<&str> {
        let phase = if self.is_checking() {
            self.ready_before_check.as_ref()?
        } else {
            &self.phase
        };
        match phase {
            Phase::Ready { version, .. } => Some(version),
            _ => None,
        }
    }

    pub fn can_install_cached(&self) -> bool {
        matches!(self.phase, Phase::Ready { .. })
            && self
                .pending_download
                .as_ref()
                .is_some_and(|pending| pending.replacement_error.is_some())
    }

    pub fn install_cached(&mut self) -> bool {
        if self.can_install_cached() {
            return self.install_with(launch_installer);
        }
        false
    }

    pub(super) fn request_install_with(
        &mut self,
        source: Option<String>,
        launch: impl FnOnce(&Path, &str) -> Result<(), String> + Send + 'static,
    ) -> bool {
        if self.prepare_install() {
            // Consume the exact version's authorization before contacting the network.
            // A newer version gets a fresh prompt, including after NextLaunch restore.
            self.start_check(source, Some(Box::new(launch)));
        }
        false
    }

    pub(super) fn finish_check(
        &mut self,
        generation: u64,
        result: Result<Option<Available>, String>,
    ) {
        if self.active_check != Some(generation) || !self.is_checking() {
            return;
        }
        self.active_check = None;
        let install = self.install_after_check.take();
        match result {
            Err(error) => {
                log::warn!(target: "tramoing::update", "检查更新失败：{error}");
                self.check_failed(error);
                if let Some(launch) = install {
                    // Offline checks do not revoke consent for an already verified package.
                    self.install_with(launch);
                }
            }
            Ok(available) => {
                self.check_result = Some(Ok(available
                    .as_ref()
                    .map(|release| release.version.clone())));
                if let Some(ready) = self.ready_before_check.take() {
                    let newer = matches!(&ready, Phase::Ready { version, .. }
                        if available.as_ref().is_some_and(|release| newer_installable(release, version)));
                    self.set(ready);
                    if newer {
                        self.download(available.as_ref().unwrap(), true);
                    } else if let Some(launch) = install {
                        self.install_with(launch);
                    }
                    // Same/older manifests and missing assets cannot discard the ready
                    // package, its prompt, or the user's deferred-install preference.
                    return;
                }
                match available {
                    Some(release) => {
                        log_line(&format!(
                            "发现新版本 {}（当前 {CURRENT}，发布于 {}）",
                            release.version, release.pub_date
                        ));
                        self.set(Phase::Available(release.clone()));
                        if release.asset.is_some() {
                            self.download(&release, true);
                        } else {
                            self.forget_pending();
                        }
                    }
                    None => {
                        self.forget_pending();
                        self.set(Phase::Latest);
                    }
                }
            }
        }
    }

    pub(super) fn replacement_failed_before_start(&mut self, error: String) {
        let message = fallback_message(&error);
        if let Some(pending) = &mut self.pending_download {
            pending.replacement_error = Some(message.clone());
            // The old on-disk task is still intact if this optional notice cannot be saved.
            if let Err(error) = pending.save(&self.root) {
                log::warn!(target: "tramoing::update", "{error}");
            }
        }
        if let Phase::Ready {
            version,
            launch_error,
            ..
        } = &mut self.phase
        {
            *launch_error = Some(message);
            self.install_action = Some(InstallAction::Prompt {
                version: version.clone(),
            });
        }
    }

    /// Roll back metadata, then reverify the backup on a worker before offering it.
    /// No installer is launched as a side effect of replacement failure.
    pub(super) fn restore_fallback(&mut self, error: &str) -> bool {
        let Some(mut backup) = self
            .pending_download
            .as_ref()
            .and_then(|pending| pending.fallback.clone())
        else {
            return false;
        };
        let valid_backup = backup.platform == PLATFORM
            && newer_installable(&backup.release, CURRENT)
            && self.pending_download.as_ref().is_some_and(|pending| {
                newer_installable(&pending.release, &backup.release.version)
            });
        if !valid_backup {
            return false;
        }
        backup.fallback = None;
        backup.install_policy = InstallPolicy::Manual;
        backup.download_mode = DownloadMode::Paused;
        backup.replacement_error = Some(fallback_message(error));
        if let Err(error) = backup.save(&self.root) {
            // Keep the original transaction (which also contains the backup) on disk.
            log::warn!(target: "tramoing::update", "恢复旧更新任务记录失败：{error}");
            backup
                .replacement_error
                .as_mut()
                .unwrap()
                .push_str(&format!("；{error}"));
        }
        let version = backup.release.version.clone();
        let asset = backup.release.asset.clone();
        self.pending_download = Some(*backup);
        self.install_action = None;
        self.download_error = None;
        self.set(Phase::Paused {
            version: version.clone(),
            pct: 1.0,
            error: None,
        });
        let Some(asset) = asset else { return true };
        if update_url(&asset.url).is_err() || !download::valid_sha256(&asset.sha256) {
            return true;
        }
        let root = self.root.clone();
        self.verifying_cache = true;
        self.start_download_task(version.clone(), 1.0, move |_, stopped| {
            download::restore(&asset, &version, &root, stopped)
        });
        true
    }

    /// Persist the new target without its backup before scheduling any deletion.
    pub(super) fn commit_replacement(&mut self) -> Result<(), String> {
        let Some(pending) = &self.pending_download else {
            return Ok(());
        };
        if pending.fallback.is_none() {
            return Ok(());
        }
        let mut committed = pending.clone();
        committed.fallback = None;
        committed.replacement_error = None;
        committed.install_policy = InstallPolicy::Ask;
        committed.download_mode = DownloadMode::Paused;
        // The downloader syncs file contents before rename. Persist that rename
        // as well before committing metadata that permits deletion of the backup.
        #[cfg(unix)]
        {
            let installer = download::installer_path(&committed.release.version, &self.root)?;
            std::fs::File::open(installer.parent().ok_or("更新目录无效")?)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| format!("无法持久化新版安装包：{error}"))?;
        }
        committed.save(&self.root)?;
        self.pending_download = Some(committed);
        Ok(())
    }

    pub(super) fn clean_superseded(&self, version: &str) {
        let root = self.root.clone();
        let version = version.to_owned();
        if let Err(error) = std::thread::Builder::new().name("update-superseded-cleanup".into()).spawn(move || {
            if let Err(error) = cache::remove_superseded(&root, &version) {
                log::warn!(target: "tramoing::update", "清理已替代更新缓存失败，下次启动重试：{error}");
            }
        }) {
            log::warn!(target: "tramoing::update", "无法启动旧更新缓存清理：{error}");
        }
    }
}

#[cfg(test)]
mod tests;

fn fallback_message(error: &str) -> String {
    format!("新版更新未能就绪，已保留原安装包 / New update is not ready; the previous installer is available: {error}")
}

fn newer_installable(release: &Available, ready: &str) -> bool {
    let (Ok(new), Ok(old)) = (parse_version(&release.version), parse_version(ready)) else {
        return false;
    };
    new.cmp_precedence(&old).is_gt()
        && release.asset.as_ref().is_some_and(|asset| {
            download::valid_sha256(&asset.sha256) && update_url(&asset.url).is_ok()
        })
}

pub(super) fn launch_installer(path: &Path, version: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return tm_macos::installation::start_update(path, version);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = version;
        run_installer(path)
    }
}
