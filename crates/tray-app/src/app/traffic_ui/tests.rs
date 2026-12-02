use super::*;
use std::time::{Duration, UNIX_EPOCH};

fn visible_labels<'a>(
    output: &'a egui::FullOutput,
    label: &'a str,
) -> impl Iterator<Item = egui::Rect> + 'a {
    output.shapes.iter().filter_map(move |item| {
        let egui::Shape::Text(text) = &item.shape else {
            return None;
        };
        let bounds = text.visual_bounding_rect().intersect(item.clip_rect);
        (text.galley.job.text == label && bounds.is_positive()).then_some(bounds)
    })
}

fn label_center(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
    visible_labels(output, label)
        .next()
        .unwrap_or_else(|| panic!("missing visible label {label}"))
        .center()
}

fn assert_icon_above(
    output: &egui::FullOutput,
    label: &str,
    is_icon: impl Fn(&egui::Shape) -> bool,
) {
    let name = label_center(output, label);
    assert!(
        output.shapes.iter().any(|item| {
            let bounds = item.shape.visual_bounding_rect().intersect(item.clip_rect);
            is_icon(&item.shape)
                && bounds.is_positive()
                && name.y > bounds.bottom()
                && name.y - bounds.center().y < 40.0
                && (name.x - bounds.center().x).abs() < 4.0
        }),
        "missing icon above {label}"
    );
}

fn keystroke(key: egui::Key) -> Vec<egui::Event> {
    [true, false]
        .into_iter()
        .map(|pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        })
        .collect()
}

fn chart_frame(
    ctx: &egui::Context,
    events: Vec<egui::Event>,
    mut show: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(360.0, 420.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, &mut show);
        },
    )
}

fn click(
    pos: egui::Pos2,
    frame: &mut impl FnMut(Vec<egui::Event>) -> egui::FullOutput,
) -> egui::FullOutput {
    for pressed in [true, false] {
        frame(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
    }
    frame(vec![])
}

#[test]
fn grid_selects_apps_by_exact_path_and_keeps_the_popup_open() {
    let mut store = tm_store::Store::open_memory().unwrap();
    let from = 1_800_000_000;
    for (offset, app, rx, tx) in [
        (60, "/A/Mail.app", 23, 14),
        (86_340, "/B/Mail.app", 400, 91),
        (120, "/usr/sbin/syncd", 16, 2),
    ] {
        store
            .add_deltas(
                UNIX_EPOCH + Duration::from_secs((from + offset) as u64),
                &[(tm_core::AppKey::from(app), rx, tx)],
            )
            .unwrap();
    }
    let history = UsageHistory::load(&store, from + 86_400, UsageRange::Hours24).unwrap();
    let ctx = egui::Context::default();
    let mut icons = IconSet::new(ctx.clone());
    let gear = icons.service_icon().id();
    theme::install_cjk(&ctx);
    ctx.style_mut(|style| style.animation_time = 0.0);
    let lang = Lang::EN;
    let mut selected = SelectedApps::new();
    let mut viewport = traffic_plot::Viewport::default();
    let mut frame = |events| {
        chart_frame(&ctx, events, |ui| {
            icons.poll();
            show_history(
                ui,
                &theme::palette(false),
                lang,
                &history,
                &mut selected,
                &mut icons,
                &mut viewport,
            )
        })
    };
    let initial = frame(vec![]);
    for label in [
        "439 B",
        "107 B",
        lang.t("network.download"),
        lang.t("network.upload"),
    ] {
        label_center(&initial, label);
    }
    let menu = click(
        label_center(&initial, lang.t("traffic.all_apps")),
        &mut frame,
    );
    let mail_badge = |shape: &egui::Shape| matches!(shape, egui::Shape::Text(text) if text.galley.job.text == "M");
    let service_badge =
        |shape: &egui::Shape| matches!(shape, egui::Shape::Mesh(mesh) if mesh.texture_id == gear);
    let all = lang.t("traffic.all_apps");
    let tile_all = visible_labels(&menu, all)
        .map(|r| r.center())
        .max_by(|a, b| a.y.total_cmp(&b.y))
        .unwrap();
    let tile_a = label_center(&menu, "Mail · A");
    let tile_b = label_center(&menu, "Mail · B");
    let tile_service = label_center(&menu, "syncd");
    assert!((tile_a.y - tile_all.y).abs() < 2.0 && (tile_b.y - tile_a.y).abs() < 2.0);
    assert!(tile_all.x < tile_b.x && tile_b.x < tile_a.x);
    assert!((tile_service.x - tile_all.x).abs() < 2.0 && tile_service.y > tile_all.y);
    assert_icon_above(&menu, "Mail · A", mail_badge);
    assert_icon_above(&menu, "Mail · B", mail_badge);
    assert_icon_above(&menu, "syncd", service_badge);

    for (tile, download, upload) in [
        (tile_a, "23 B", "14 B"),
        (tile_b, "423 B", "105 B"),
        (tile_a, "400 B", "91 B"),
        (tile_b, "439 B", "107 B"),
        (tile_service, "16 B", "2 B"),
        (tile_all, "439 B", "107 B"),
    ] {
        let result = click(tile, &mut frame);
        label_center(&result, "Mail · A");
        label_center(&result, download);
        label_center(&result, upload);
    }
    click(tile_a, &mut frame);
    let multi = click(tile_service, &mut frame);
    let count = lang.format("traffic.selected_count", &[("count", "2")]);
    label_center(&multi, &count);
    frame(keystroke(egui::Key::Escape));
    let closed = frame(vec![]);
    assert!(visible_labels(&closed, "Mail · A").next().is_none());
    label_center(&closed, &count);
    label_center(&closed, "●  Mail");
    label_center(&closed, "●  syncd");
    assert_eq!(
        selected,
        SelectedApps::from([("/A/Mail.app".into(), 0), ("/usr/sbin/syncd".into(), 1)])
    );
}

#[test]
fn app_menu_ranks_download_plus_upload_in_the_current_range() {
    let to = 1_800_000_000;
    let mut store = tm_store::Store::open_memory().unwrap();
    for (minutes_ago, key, rx, tx) in [
        (5, "Downloader", 100, 0),
        (5, "Uploader", 1, 100),
        (5, "Balanced", 50, 50),
        (90, "Downloader", 20, 0),
    ] {
        store
            .add_deltas(
                UNIX_EPOCH + Duration::from_secs(to - minutes_ago * 60),
                &[(AppKey::from(key), rx, tx)],
            )
            .unwrap();
    }
    let selected = SelectedApps::from([("Absent".into(), 0)]);
    for (range, expected) in [
        (
            UsageRange::Hour1,
            ["All", "Uploader", "Balanced", "Downloader", "Absent"],
        ),
        (
            UsageRange::Hours24,
            ["All", "Downloader", "Uploader", "Balanced", "Absent"],
        ),
    ] {
        let history = UsageHistory::load(&store, to as i64, range).unwrap();
        let labels: Vec<_> = app_picker::choices(&history, &selected, "All")
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(labels, expected);
    }
}

#[test]
fn switching_ranges_keeps_selected_apps_as_their_samples_age_out() {
    let to = 1_800_000_000;
    let mail = "/A/Mail.app";
    let mut store = tm_store::Store::open_memory().unwrap();
    for (minutes_ago, download, upload) in [
        (18 * 60, 160, 80),
        (9 * 60, 120, 60),
        (3 * 60, 60, 30),
        (20, 13, 7),
    ] {
        store
            .add_deltas(
                UNIX_EPOCH + Duration::from_secs((to - minutes_ago * 60) as u64),
                &[
                    (AppKey::from(mail), download, upload),
                    (AppKey::from("Sync"), 900, 900),
                ],
            )
            .unwrap();
    }

    let old = "/A/Archive.app";
    store
        .add_deltas(
            UNIX_EPOCH + Duration::from_secs((to - 18 * 3600) as u64),
            &[(AppKey::from(old), 33, 12)],
        )
        .unwrap();
    let ctx = egui::Context::default();
    let mut icons = IconSet::new(ctx.clone());
    theme::install_cjk(&ctx);
    ctx.style_mut(|style| style.animation_time = 0.0);
    let palette = theme::palette(false);
    let lang = Lang::EN;
    let mut range = UsageRange::default();
    let mut selected = SelectedApps::from([(mail.to_owned(), 0), (old.to_owned(), 1)]);
    let mut viewport = traffic_plot::Viewport::default();
    let mut frame = |events| {
        chart_frame(&ctx, events, |ui| {
            range_row(ui, &palette, lang, &mut range);
            let history = UsageHistory::load(&store, to, range).unwrap();
            show_history(
                ui,
                &palette,
                lang,
                &history,
                &mut selected,
                &mut icons,
                &mut viewport,
            );
        })
    };
    let mut output = frame(vec![]);
    label_center(&output, "386 B");
    label_center(&output, "189 B");

    let count = lang.format("traffic.selected_count", &[("count", "2")]);
    for (button, download, upload) in [
        ("12h", "193 B", "97 B"),
        ("6h", "73 B", "37 B"),
        ("1h", "13 B", "7 B"),
        ("24h", "386 B", "189 B"),
    ] {
        output = click(label_center(&output, button), &mut frame);
        for label in [count.as_str(), download, upload] {
            label_center(&output, label);
        }
        label_center(&output, lang.t("traffic.app_interval_hint"));
    }
    assert_eq!(
        selected,
        SelectedApps::from([(mail.to_owned(), 0), (old.to_owned(), 1)])
    );

    // Mail has a record in this hour, but the retained Archive selection is idle.
    selected.remove(mail);
    let hour = UsageHistory::load(&store, to, UsageRange::Hour1).unwrap();
    let idle = chart_frame(&ctx, vec![], |ui| {
        show_history(
            ui,
            &palette,
            lang,
            &hour,
            &mut selected,
            &mut icons,
            &mut viewport,
        );
    });
    label_center(&idle, "Archive");
    label_center(&idle, lang.t("network.download"));
    label_center(&idle, lang.t("network.upload"));
    assert!(visible_labels(&idle, "0 B").count() >= 2);
    assert!(visible_labels(&idle, lang.t("traffic.empty"))
        .next()
        .is_none());
}

#[test]
fn large_app_picker_scrolls_to_long_names_and_restores_keyboard_focus() {
    let mut store = tm_store::Store::open_memory().unwrap();
    let to = 1_800_000_000;
    let long = "Zed Database Synchronization Utility";
    let mut deltas: Vec<_> = (0..36)
        .map(|i| (AppKey::new(format!("App {i:02}")), 15, 2))
        .collect();
    deltas.push((AppKey::from(long), 9, 7));
    store
        .add_deltas(UNIX_EPOCH + Duration::from_secs(to - 60), &deltas)
        .unwrap();
    let history = UsageHistory::load(&store, to as i64, UsageRange::Hours24).unwrap();
    let ctx = egui::Context::default();
    theme::install_cjk(&ctx);
    ctx.style_mut(|style| style.animation_time = 0.0);
    let mut icons = IconSet::new(ctx.clone());
    let mut selected = SelectedApps::new();
    let mut viewport = traffic_plot::Viewport::default();
    let mut frame = |events| {
        chart_frame(&ctx, events, |ui| {
            show_history(
                ui,
                &theme::palette(false),
                Lang::EN,
                &history,
                &mut selected,
                &mut icons,
                &mut viewport,
            );
        })
    };
    let initial = frame(vec![]);
    let menu = click(
        label_center(&initial, Lang::EN.t("traffic.all_apps")),
        &mut frame,
    );
    assert!(visible_labels(&menu, long).next().is_none());
    let pointer = label_center(&menu, "App 00");
    for _ in 0..12 {
        frame(vec![
            egui::Event::PointerMoved(pointer),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -100.0),
                modifiers: egui::Modifiers::NONE,
            },
        ]);
    }
    let bottom = frame(vec![]);
    let tile = visible_labels(&bottom, long)
        .next()
        .expect("scroll reveals the last row");
    assert!(tile.width() < 90.0, "the long name must fit one tile");
    assert!(visible_labels(&bottom, "App 00").next().is_none());
    click(tile.center(), &mut frame);
    frame(keystroke(egui::Key::Escape));
    let closed = frame(vec![]);
    label_center(&closed, "9 B");
    let caption = label_center(&closed, long);
    let control = closed
        .shapes
        .iter()
        .find_map(|item| match &item.shape {
            egui::Shape::Rect(s) if s.rect.contains(caption) && s.stroke.width > 0.0 => {
                Some(s.rect)
            }
            _ => None,
        })
        .expect("compact selector around the caption");
    assert!(control.width() <= 150.0 && control.height() <= 34.0);
    frame(keystroke(egui::Key::ArrowDown));
    let reopened = frame(vec![]);
    assert_eq!(
        visible_labels(&reopened, long).count(),
        2,
        "keyboard reopens on the selected app"
    );
    let dismissed = click(egui::pos2(15.0, 395.0), &mut frame);
    assert_eq!(visible_labels(&dismissed, long).count(), 1);
    assert_eq!(selected, SelectedApps::from([(long.to_owned(), 0)]));
}
