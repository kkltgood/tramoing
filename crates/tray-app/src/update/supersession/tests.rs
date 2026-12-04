use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;

const OLD: &str = "999.0.0";
const NEW: &str = "1000.0.0";

fn pending(version: &str, body: &[u8]) -> PendingDownload {
    PendingDownload {
        release: Available {
            version: version.into(),
            notes: String::new(),
            pub_date: String::new(),
            homepage: RELEASES_URL.into(),
            asset: Some(Asset {
                url: "http://127.0.0.1:0/package".into(),
                sha256: sha256_reader(std::io::Cursor::new(body)).unwrap(),
                size: body.len() as u64,
            }),
        },
        platform: PLATFORM.into(),
        install_policy: InstallPolicy::Ask,
        download_mode: DownloadMode::Automatic,
        fallback: None,
        replacement_error: None,
    }
}

fn write_installer(root: &Path, version: &str, body: &[u8]) -> PathBuf {
    let path = download::installer_path(version, root).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
    path
}

fn settle(updater: &mut Updater) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while updater.is_busy() && updater.phase != Phase::Restarting {
        updater.poll();
        assert!(Instant::now() < deadline, "phase: {:?}", updater.phase);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn read_pending(root: &Path) -> PendingDownload {
    serde_json::from_slice(&std::fs::read(root.join("pending.json")).unwrap()).unwrap()
}

fn ready(root: &Path) -> Updater {
    pending(OLD, b"old").save(root).unwrap();
    write_installer(root, OLD, b"old");
    let mut updater = Updater::new();
    updater.restore_download_from(root.to_owned());
    settle(&mut updater);
    assert!(matches!(&updater.phase, Phase::Ready { version, .. } if version == OLD));
    updater.take_install_action();
    updater
}

fn read_request(stream: &mut impl Read) {
    let mut request = Vec::new();
    while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
        let mut buffer = [0; 1024];
        let count = stream.read(&mut buffer).unwrap();
        assert!(count > 0, "request ended before its headers");
        request.extend_from_slice(&buffer[..count]);
        assert!(request.len() <= 8192, "unexpectedly large request");
    }
}

fn serve_manifest(release: Option<&Available>) -> (String, std::thread::JoinHandle<()>) {
    let body = match release {
        Some(release) => serde_json::json!({
            "version": release.version,
            "homepage": release.homepage,
            "platforms": release.asset.as_ref().map(|asset| std::collections::BTreeMap::from([(PLATFORM, asset)])),
        }),
        None => serde_json::json!({ "version": CURRENT, "platforms": {} }),
    };
    // A missing platform is valid; a null platforms field is not.
    let mut body = body;
    if body["platforms"].is_null() {
        body["platforms"] = serde_json::json!({});
    }
    let body = body.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/manifest", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        read_request(&mut stream);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });
    (url, worker)
}

/// Keep the response blocked so tests can inspect the durable transaction in flight.
fn serve_gated(body: &[u8]) -> (String, Sender<()>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/package", listener.local_addr().unwrap());
    let body = body.to_vec();
    let (release, wait) = channel();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        read_request(&mut stream);
        if wait.recv_timeout(Duration::from_secs(10)).is_ok() {
            // A preflight timeout can close the connection before the response.
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    (url, release, worker)
}

#[test]
fn refresh_preserves_ready_package_prompt_and_policy_for_non_replacements() {
    let mut equal = pending(OLD, b"old").release;
    equal.version = format!("{OLD}+build2");
    let mut no_asset = pending(NEW, b"new").release;
    no_asset.asset = None;
    for release in [
        Some(equal),
        Some(pending("998.0.0", b"old").release),
        Some(no_asset),
        None,
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut updater = ready(root.path());
        updater.defer_install().unwrap();
        let snapshot = updater.phase.clone();
        let metadata = std::fs::read(root.path().join("pending.json")).unwrap();
        let (url, server) = serve_manifest(release.as_ref());
        updater.check_source(Some(url));
        assert!(updater.is_checking());
        assert_eq!(updater.ready_prompt_version(), Some(OLD));
        settle(&mut updater);
        server.join().unwrap();
        assert_eq!(updater.phase, snapshot);
        assert!(updater.is_install_deferred());
        assert!(updater.take_install_action().is_none());
        assert_eq!(
            std::fs::read(root.path().join("pending.json")).unwrap(),
            metadata
        );
    }
}

#[test]
fn refresh_failure_keeps_ready_and_does_not_create_another_prompt() {
    let root = tempfile::tempdir().unwrap();
    let mut updater = ready(root.path());
    let snapshot = updater.phase.clone();
    updater.check_source(Some("file:///invalid".into()));
    settle(&mut updater);
    assert_eq!(updater.phase, snapshot);
    assert!(matches!(updater.take_check_result(), Some(Err(_))));
    assert!(updater.take_install_action().is_none());
}

#[test]
fn install_preflight_preserves_exact_consent_offline_and_for_same_version() {
    for online in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut updater = ready(root.path());
        let manifest = online.then(|| serve_manifest(Some(&pending(OLD, b"old").release)));
        let (called, calls) = channel();
        updater.request_install_with(
            manifest.as_ref().map(|(url, _)| url.clone()),
            move |path, version| {
                assert_eq!(version, OLD);
                assert_eq!(std::fs::read(path).unwrap(), b"old");
                called.send(()).unwrap();
                Ok(())
            },
        );
        settle(&mut updater);
        calls.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(updater.phase, Phase::Restarting);
        if let Some((_, server)) = manifest {
            server.join().unwrap();
        }
    }
}

#[test]
fn newer_package_needs_new_consent_and_old_cache_is_deleted_only_after_commit() {
    for on_next_launch in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut updater = ready(root.path());
        if on_next_launch {
            updater.defer_install().unwrap();
            drop(updater);
            updater = Updater::new();
            updater.restore_download_from(root.path().to_owned());
            settle(&mut updater);
            assert_eq!(
                updater.take_install_action(),
                Some(InstallAction::InstallOnLaunch)
            );
        }
        let old_path = download::installer_path(OLD, root.path()).unwrap();
        let new_path = download::installer_path(NEW, root.path()).unwrap();
        let (package_url, release_package, package_server) = serve_gated(b"new");
        let mut release = pending(NEW, b"new").release;
        release.asset.as_mut().unwrap().url = package_url;
        let (url, server) = serve_manifest(Some(&release));
        updater.request_install_with(Some(url), |_, _| {
            panic!("old consent must not install either package")
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        while updater.is_checking() {
            updater.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(&updater.phase, Phase::Downloading { version, .. } if version == NEW));
        assert_eq!(std::fs::read(&old_path).unwrap(), b"old");
        assert_eq!(
            read_pending(root.path()).fallback.unwrap().release.version,
            OLD
        );
        assert!(!new_path.exists());
        release_package.send(()).unwrap();
        settle(&mut updater);
        server.join().unwrap();
        package_server.join().unwrap();
        assert!(matches!(&updater.phase, Phase::Ready { version, .. } if version == NEW));
        assert_eq!(
            updater.take_install_action(),
            Some(InstallAction::Prompt {
                version: NEW.into()
            })
        );
        assert!(!updater.is_install_deferred());
        let saved = read_pending(root.path());
        assert_eq!(saved.release.version, NEW);
        assert!(saved.fallback.is_none());
        assert_eq!(std::fs::read(new_path).unwrap(), b"new");
        let deadline = Instant::now() + Duration::from_secs(3);
        while old_path.exists() {
            assert!(
                Instant::now() < deadline,
                "old verified installer not cleaned"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn periodic_replacement_does_not_execute_next_launch_in_current_session() {
    let root = tempfile::tempdir().unwrap();
    let mut updater = ready(root.path());
    updater.defer_install().unwrap();
    let (package_url, release_package, package_server) = serve_gated(b"new");
    let mut release = pending(NEW, b"new").release;
    release.asset.as_mut().unwrap().url = package_url;
    let (url, server) = serve_manifest(Some(&release));
    updater.check_source(Some(url));
    release_package.send(()).unwrap();
    settle(&mut updater);
    server.join().unwrap();
    package_server.join().unwrap();
    assert_eq!(
        updater.take_install_action(),
        Some(InstallAction::Prompt {
            version: NEW.into()
        })
    );
    assert!(!updater.is_install_deferred());
}

#[test]
fn stalled_preflight_times_out_and_installs_the_authorized_cached_version() {
    let root = tempfile::tempdir().unwrap();
    let mut updater = ready(root.path());
    let (url, release_response, server) = serve_gated(b"{}");
    let (called, calls) = channel();
    updater.request_install_with(Some(url), move |path, version| {
        assert_eq!(version, OLD);
        assert_eq!(std::fs::read(path).unwrap(), b"old");
        called.send(()).unwrap();
        Ok(())
    });
    settle(&mut updater);
    calls.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(updater.take_check_result(), Some(Err(_))));
    assert_eq!(updater.phase, Phase::Restarting);
    drop(release_response);
    server.join().unwrap();
}

fn replacement(root: &Path) -> Updater {
    let mut updater = ready(root);
    let old = updater.pending_download.clone().unwrap();
    let mut newer = pending(NEW, b"new");
    newer.fallback = Some(Box::new(old));
    newer.save(root).unwrap();
    updater.pending_download = Some(newer);
    updater.set(Phase::Downloading {
        version: NEW.into(),
        pct: 0.3,
    });
    updater
}

#[test]
fn failed_or_paused_replacement_reverifies_backup_and_keeps_it_installable() {
    for terminal in [
        Event::DownloadFailed("offline".into()),
        Event::DownloadPaused,
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut updater = replacement(root.path());
        updater.tx.send(terminal).unwrap();
        settle(&mut updater);
        assert!(updater.can_install_cached());
        assert_eq!(updater.ready_prompt_version(), Some(OLD));
        assert_eq!(read_pending(root.path()).release.version, OLD);
        assert!(read_pending(root.path()).fallback.is_none());
        assert!(download::installer_path(OLD, root.path()).unwrap().exists());
        assert_eq!(
            updater.take_install_action(),
            Some(InstallAction::Prompt {
                version: OLD.into()
            })
        );
        updater.install_with(|path, version| {
            assert_eq!(version, OLD);
            assert_eq!(std::fs::read(path).unwrap(), b"old");
            Ok(())
        });
        settle(&mut updater);
        assert_eq!(updater.phase, Phase::Restarting);
    }
}

#[test]
fn interrupted_replacement_recovers_backup_or_commits_a_complete_new_package() {
    for complete in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let updater = replacement(root.path());
        if complete {
            write_installer(root.path(), NEW, b"new");
        }
        drop(updater);
        let mut restored = Updater::new();
        restored.restore_download_from(root.path().to_owned());
        settle(&mut restored);
        let expected = if complete { NEW } else { OLD };
        assert_eq!(restored.ready_prompt_version(), Some(expected));
        assert_eq!(read_pending(root.path()).release.version, expected);
        assert!(read_pending(root.path()).fallback.is_none());
        assert_eq!(
            restored.take_install_action(),
            Some(InstallAction::Prompt {
                version: expected.into()
            })
        );
    }
}

#[test]
fn commit_failure_preserves_old_installer_and_backup_metadata() {
    let root = tempfile::tempdir().unwrap();
    let mut updater = replacement(root.path());
    let new_path = write_installer(root.path(), NEW, b"new");
    let durable = root.path().join("pending.json");
    std::fs::rename(&durable, root.path().join("original-task.json")).unwrap();
    std::fs::create_dir(&durable).unwrap();
    updater
        .tx
        .send(Event::Downloaded {
            version: NEW.into(),
            path: new_path,
        })
        .unwrap();
    settle(&mut updater);
    assert_eq!(updater.ready_prompt_version(), Some(OLD));
    assert!(updater.can_install_cached());
    assert!(download::installer_path(OLD, root.path()).unwrap().exists());
    let saved: PendingDownload =
        serde_json::from_slice(&std::fs::read(root.path().join("original-task.json")).unwrap())
            .unwrap();
    assert_eq!(saved.fallback.unwrap().release.version, OLD);
}

#[test]
fn commit_failure_with_an_outdated_backup_pauses_instead_of_waiting_forever() {
    let root = tempfile::tempdir().unwrap();
    let mut updater = replacement(root.path());
    let pending = updater.pending_download.as_mut().unwrap();
    pending.fallback.as_mut().unwrap().release.version = CURRENT.into();
    pending.save(root.path()).unwrap();
    let new_path = write_installer(root.path(), NEW, b"new");
    let durable = root.path().join("pending.json");
    std::fs::rename(&durable, root.path().join("original-task.json")).unwrap();
    std::fs::create_dir(&durable).unwrap();
    updater
        .tx
        .send(Event::Downloaded {
            version: NEW.into(),
            path: new_path.clone(),
        })
        .unwrap();
    settle(&mut updater);
    assert!(
        matches!(&updater.phase, Phase::Paused { version, error: Some(_), .. } if version == NEW)
    );
    assert!(updater.can_check());
    assert!(updater.take_install_action().is_none());
    assert!(new_path.exists());
    assert!(root.path().join("original-task.json").exists());
}

#[test]
fn replacement_cannot_start_when_its_backup_cannot_be_persisted() {
    let root = tempfile::tempdir().unwrap();
    let mut updater = ready(root.path());
    let durable = root.path().join("pending.json");
    std::fs::rename(&durable, root.path().join("original-task.json")).unwrap();
    std::fs::create_dir(&durable).unwrap();
    let (url, server) = serve_manifest(Some(&pending(NEW, b"new").release));
    updater.check_source(Some(url));
    settle(&mut updater);
    server.join().unwrap();
    assert_eq!(updater.ready_prompt_version(), Some(OLD));
    assert!(updater.can_install_cached());
    assert_eq!(
        updater.pending_download.as_ref().unwrap().release.version,
        OLD
    );
    assert!(!download::installer_path(NEW, root.path()).unwrap().exists());
    assert_eq!(
        std::fs::read(download::installer_path(OLD, root.path()).unwrap()).unwrap(),
        b"old"
    );
    let saved: PendingDownload =
        serde_json::from_slice(&std::fs::read(root.path().join("original-task.json")).unwrap())
            .unwrap();
    assert_eq!(saved.release.version, OLD);
}

#[test]
fn fallback_can_be_deferred_again_without_losing_next_launch_intent() {
    let root = tempfile::tempdir().unwrap();
    let mut updater = replacement(root.path());
    updater
        .tx
        .send(Event::DownloadFailed("offline".into()))
        .unwrap();
    settle(&mut updater);
    updater.defer_install().unwrap();
    drop(updater);
    let mut restored = Updater::new();
    restored.restore_download_from(root.path().to_owned());
    settle(&mut restored);
    assert_eq!(
        restored.take_install_action(),
        Some(InstallAction::InstallOnLaunch)
    );
    assert!(!restored.is_install_deferred());
}

#[test]
fn corrupt_backup_is_never_offered_and_late_checks_cannot_replace_installation() {
    let root = tempfile::tempdir().unwrap();
    let mut updater = replacement(root.path());
    write_installer(root.path(), OLD, b"bad");
    updater
        .tx
        .send(Event::DownloadFailed("offline".into()))
        .unwrap();
    settle(&mut updater);
    assert!(!updater.can_install_cached());
    assert!(updater.take_install_action().is_none());
    let phase = Phase::Installing {
        version: OLD.into(),
        path: PathBuf::from("in-use"),
    };
    updater.set(phase.clone());
    updater
        .tx
        .send(Event::CheckFinished {
            generation: 0,
            result: Ok(Some(pending(NEW, b"new").release)),
        })
        .unwrap();
    updater
        .tx
        .send(Event::DownloadFailed("late failure".into()))
        .unwrap();
    updater.poll();
    assert_eq!(updater.phase, phase);
}

#[test]
fn unusable_fallback_keeps_latest_discovery_available() {
    for missing in [false, true] {
        for interrupted in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut updater = replacement(root.path());
            let old_path = download::installer_path(OLD, root.path()).unwrap();
            if missing {
                std::fs::remove_file(old_path).unwrap();
            } else {
                write_installer(root.path(), OLD, b"bad");
            }
            if interrupted {
                drop(updater);
                updater = Updater::new();
                updater.restore_download_from(root.path().to_owned());
            } else {
                updater
                    .tx
                    .send(Event::DownloadFailed("new package unavailable".into()))
                    .unwrap();
            }
            settle(&mut updater);

            let assert_recoverable = |updater: &mut Updater, notify: bool| {
                assert!(!updater.can_install_cached());
                assert!(updater.take_install_action().is_none());
                assert!(
                    updater.can_check(),
                    "latest discovery disabled; missing={missing}, interrupted={interrupted}, notify={notify}, phase={:?}",
                    updater.phase,
                );
                let Phase::Paused {
                    version,
                    pct,
                    error: Some(error),
                } = &updater.phase
                else {
                    panic!(
                        "unusable fallback must expose an error: {:?}",
                        updater.phase
                    );
                };
                assert_eq!(version, OLD);
                assert_eq!(*pct, 0.0, "invalid installer is not downloaded progress");
                assert!(!error.trim().is_empty());
                let error = error.clone();
                if notify {
                    assert!(error.contains("missing or invalid"));
                    assert_eq!(updater.take_download_error(), Some(error));
                } else {
                    assert!(updater.take_download_error().is_none());
                }
                let durable = read_pending(root.path());
                assert_eq!(durable.release.version, OLD);
                assert!(matches!(durable.download_mode, DownloadMode::Exhausted));
            };
            assert_recoverable(&mut updater, true);

            drop(updater);
            let mut restored = Updater::new();
            restored.restore_download_from(root.path().to_owned());
            settle(&mut restored);
            assert_recoverable(&mut restored, false);

            let (package_url, release_package, package_server) = serve_gated(b"new");
            let mut release = pending(NEW, b"new").release;
            release.asset.as_mut().unwrap().url = package_url;
            let (url, manifest_server) = serve_manifest(Some(&release));
            restored.check_source(Some(url));
            let deadline = Instant::now() + Duration::from_secs(3);
            while restored.is_checking() {
                restored.poll();
                assert!(Instant::now() < deadline, "latest discovery did not finish");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                matches!(&restored.phase, Phase::Downloading { version, .. } if version == NEW)
            );
            assert_eq!(read_pending(root.path()).release.version, NEW);
            release_package.send(()).unwrap();
            settle(&mut restored);
            manifest_server.join().unwrap();
            package_server.join().unwrap();
            assert_eq!(restored.ready_prompt_version(), Some(NEW));
            assert_eq!(
                restored.take_install_action(),
                Some(InstallAction::Prompt {
                    version: NEW.into(),
                }),
            );
            assert_eq!(
                std::fs::read(download::installer_path(NEW, root.path()).unwrap()).unwrap(),
                b"new",
            );
        }
    }
}
