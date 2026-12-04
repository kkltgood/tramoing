//! 开发用渲染截图：只在隔离的 debug 演示实例中启用，不读取桌面。
//! TM_CAPTURE_PPM 指定输出路径，TM_CAPTURE_AFTER 指定等待采样的秒数。

use std::io::Write;
use std::time::Instant;

use eframe::egui;

pub fn enabled() -> bool {
    std::env::var_os("TM_FORCE_MOCK").is_some()
        && std::env::var_os("TM_DATA_DIR").is_some()
        && std::env::var_os("TM_CAPTURE_PPM").is_some()
}

/// Seed the isolated statistics capture with two transfer patterns and two recording gaps.
pub fn statistics_store() -> Result<tm_store::Store, tm_store::StoreError> {
    use std::time::{Duration, SystemTime};
    use tm_core::AppKey;

    let mut store = tm_store::Store::open_memory()?;
    let now = SystemTime::now();
    let browser = AppKey::from("Lumen Browser");
    let sync = AppKey::from("Atlas Sync");
    let minutes = 24 * 60_u64;
    for minute in 0..minutes {
        if matches!(minute, 375..435 | 1080..1125) {
            continue;
        }
        let peak = |center, width: u64| width.saturating_sub(minute.abs_diff(center)).pow(2);
        let downloads =
            600 + (minute / 4 % 9) * 32 + peak(255, 100) + 2 * peak(825, 120) + peak(1260, 75);
        let uploads = 480 + (minute / 6 % 7) * 32 + peak(540, 95) + 2 * peak(990, 85);
        let age = (minutes - 1 - minute) * 60;
        store.add_deltas(
            now - Duration::from_secs(age),
            &[
                (browser.clone(), downloads * 1024, downloads * 64),
                (sync.clone(), uploads * 128, uploads * 1024),
            ],
        )?;
    }
    Ok(store)
}

/// Hold a reveal at a reproducible intermediate frame for visual QA.
pub fn connection_reveal(progress: f32) -> f32 {
    if !enabled() {
        return progress;
    }
    std::env::var("TM_CAPTURE_REVEAL_PROGRESS")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
        .unwrap_or(progress)
}

/// Exercise the repeated peer and long-address layouts without live sockets.
pub fn connection_details(
    details: Option<std::sync::Arc<crate::engine::connections::Details>>,
) -> Option<std::sync::Arc<crate::engine::connections::Details>> {
    if !enabled() {
        return details;
    }
    capture_connection_details(details.map(|value| (*value).clone())).map(std::sync::Arc::new)
}

fn capture_connection_details(
    details: Option<crate::engine::connections::Details>,
) -> Option<crate::engine::connections::Details> {
    if !enabled() {
        return details;
    }
    let state = std::env::var("TM_CAPTURE_STATE").unwrap_or_default();
    if state == "connections-short" {
        return details.map(|mut details| {
            if let Ok(report) = &mut details.result {
                report.connections.truncate(1);
                report.unverified_processes = 27;
                details.total = report.connections.len();
                details.established = details.total;
                details.listening = 0;
            }
            details
        });
    }
    if matches!(
        state.as_str(),
        "connections-empty" | "connections-incomplete"
    ) {
        return Some(crate::engine::connections::Details {
            updated_at: Instant::now(),
            total: 0,
            established: 0,
            listening: 0,
            result: Ok(tm_core::ConnectionReport {
                unverified_processes: if state == "connections-incomplete" {
                    25
                } else {
                    0
                },
                ..Default::default()
            }),
        });
    }
    if state == "connections-help" {
        return details.map(|mut details| {
            if let Ok(report) = &mut details.result {
                report.unverified_processes = 27;
            }
            details
        });
    }
    if !matches!(
        state.as_str(),
        "connections-duplicates" | "connections-long"
    ) {
        return details;
    }
    use tm_core::{
        Connection, ConnectionEndpoint, ConnectionProtocol, ConnectionReport, ConnectionState,
    };
    let long = state == "connections-long";
    let connections = (0..4)
        .map(|i| Connection {
            pid: 4012 + i / 2,
            protocol: if long {
                ConnectionProtocol::Tcp6
            } else {
                ConnectionProtocol::Tcp4
            },
            local: ConnectionEndpoint {
                address: if long {
                    "fe80::1234:5678:9abc:def0%en0"
                } else {
                    "127.0.0.1"
                }
                .into(),
                port: 52148 + i as u16,
            },
            remote: Some(ConnectionEndpoint {
                address: if long {
                    "2001:db8:1234:5678:9abc:def0:1234:5678"
                } else {
                    "127.0.0.1"
                }
                .into(),
                port: if long { 443 } else { 7897 },
            }),
            state: ConnectionState::Established,
        })
        .collect();
    Some(crate::engine::connections::Details {
        updated_at: Instant::now(),
        total: 4,
        established: 4,
        listening: 0,
        result: Ok(ConnectionReport {
            connections,
            warning: None,
            unverified_processes: 0,
        }),
    })
}

/// 诊断卡片的静态预览；不导出文件，也不伪造真实实例的任务结果。
pub fn diagnostics_result(lang: crate::theme::Lang) -> Option<Result<std::path::PathBuf, String>> {
    if !enabled() {
        return None;
    }
    match std::env::var("TM_CAPTURE_STATE").as_deref() {
        Ok("settings-diagnostics-saved" | "error-prompt-saved") => Some(Ok(tm_store::data_dir()
            .join("diagnostics")
            .join("Tramoing-diagnostics-20261125T095231Z-preview.txt"))),
        Ok("settings-diagnostics-error" | "error-prompt-failed") => Some(Err(lang
            .t("preview.could_not_write_the_report_check_the_destination")
            .into())),
        _ => None,
    }
}

pub fn diagnostics_busy() -> bool {
    enabled()
        && matches!(
            std::env::var("TM_CAPTURE_STATE").as_deref(),
            Ok("settings-diagnostics-busy" | "error-prompt-busy")
        )
}

/// 仅在隔离预览中打开一次指定的颜色面板。
pub fn open_color_picker(ctx: &egui::Context, label: &str, lang: crate::theme::Lang) -> bool {
    if !enabled() {
        return false;
    }
    let target = match std::env::var("TM_CAPTURE_STATE").as_deref() {
        Ok("settings-overlay-color") => lang.t("overlay.frame_rate_label"),
        Ok("settings-color-download") => lang.t("network.download"),
        Ok("settings-color-gpu") => "GPU",
        _ => return false,
    };
    if label != target {
        return false;
    }
    let id = egui::Id::new("capture-color-opened");
    ctx.data_mut(|data| {
        if data.get_temp::<bool>(id).unwrap_or(false) {
            false
        } else {
            data.insert_temp(id, true);
            true
        }
    })
}

#[cfg(windows)]
pub fn prepare_network_panel(
    panel: &mut crate::network_panel::NetworkPanel,
    access: &mut crate::network_access::NetworkAccess,
    lang: crate::theme::Lang,
) {
    if !enabled() {
        return;
    }
    let state = std::env::var("TM_CAPTURE_STATE").unwrap_or_default();
    if state.starts_with("network-add") {
        panel.open();
        if state == "network-add-invalid" {
            panel.preview_invalid_path();
        }
        if state == "network-add-offline" {
            access.error = Some(lang.t("preview.network_helper_offline").into());
        }
    }
}

/// 只给隔离的渲染验证注入状态；不会断开或启动系统的真实采集助手。
pub fn preview_snapshot(
    snapshot: crate::engine::Snapshot,
    lang: crate::theme::Lang,
) -> crate::engine::Snapshot {
    if !enabled() {
        return snapshot;
    }
    let error = match std::env::var("TM_CAPTURE_STATE").as_deref() {
        // 验证有数据、无底部提示的布局；采样和持久化仍使用隔离的演示引擎。
        Ok("list" | "network-add" | "network-add-invalid" | "network-add-offline") => {
            return crate::engine::Snapshot {
                mock: false,
                ..snapshot
            }
        }
        Ok("empty") => None,
        Ok(
            "timeout"
            | "error-prompt"
            | "error-prompt-saved"
            | "error-prompt-busy"
            | "error-prompt-failed",
        ) => Some(lang.t("preview.collector_reconnecting").into()),
        Ok("disconnected") => Some(lang.t("preview.collector_disconnected").into()),
        _ => return snapshot,
    };
    crate::engine::Snapshot {
        error,
        mock: true,
        ..Default::default()
    }
}

pub fn capture(ctx: &egui::Context, started_at: Instant) {
    if !enabled() {
        return;
    }
    let Ok(path) = std::env::var("TM_CAPTURE_PPM") else {
        return;
    };
    let requested = egui::Id::new("render-capture-requested");
    let screenshot = ctx.input(|i| {
        i.events.iter().find_map(|event| match event {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        })
    });
    if let Some(image) = screenshot {
        let result = (|| -> std::io::Result<()> {
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path)?);
            write!(file, "P6\n{} {}\n255\n", image.width(), image.height())?;
            for color in &image.pixels {
                file.write_all(&color.to_array()[..3])?;
            }
            file.flush()
        })();
        eprintln!("[capture] {path}: {result:?}");
        std::env::remove_var("TM_CAPTURE_PPM");
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    } else {
        let after = std::env::var("TM_CAPTURE_AFTER")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(3.0);
        if started_at.elapsed().as_secs_f32() >= after
            && !ctx.data(|d| d.get_temp::<bool>(requested).unwrap_or(false))
        {
            ctx.data_mut(|d| d.insert_temp(requested, true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
    }
}
