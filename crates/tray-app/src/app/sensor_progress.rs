use super::{theme, Lang, Palette};
use crate::sensor_components::Phase;
use eframe::egui::{self, RichText};

pub(super) fn show(ui: &mut egui::Ui, p: &Palette, lang: Lang, phase: &Phase) {
    let (label, fraction, ink) = match phase {
        Phase::Idle | Phase::Checking => (lang.t("sensors.checking").into(), None, p.accent),
        Phase::Downloading { pct, label } => {
            let title = if label.is_empty() {
                lang.t("sensors.preparing_download").into()
            } else {
                lang.format("sensors.downloading", &[("item", label)])
            };
            (title, Some(*pct), p.accent)
        }
        Phase::Pausing { pct, .. } => (lang.t("sensors.pausing").into(), Some(*pct), p.subtext),
        Phase::Paused { pct, error } => {
            let (title, ink) = if error.is_some() {
                ("sensors.download_failed", p.warn)
            } else {
                ("sensors.paused", p.subtext)
            };
            (lang.t(title).into(), Some(*pct), ink)
        }
        Phase::Ready { .. } => (lang.t("sensors.ready").into(), Some(1.0), p.download),
        Phase::Installing => (lang.t("sensors.installing").into(), None, p.accent),
        _ => return,
    };
    let fraction = fraction
        .filter(|n| n.is_finite())
        .map(|n| n.clamp(0.0, 1.0));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(4.0);
        egui::containers::Sides::new()
            .shrink_left()
            .height(22.0)
            .spacing(10.0)
            .show(
                ui,
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&label)
                                .font(theme::display_font(13.0))
                                .color(p.text),
                        )
                        .wrap(),
                    );
                },
                |ui| {
                    if let Some(value) = fraction {
                        ui.label(
                            RichText::new(format!("{:.0}%", value * 100.0))
                                .monospace()
                                .size(15.0)
                                .color(ink),
                        );
                    }
                },
            );
        ui.add_space(5.0);
        let (track, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 5.0), egui::Sense::hover());
        response.widget_info(|| {
            let mut info = egui::WidgetInfo::labeled(
                egui::WidgetType::ProgressIndicator,
                ui.is_enabled(),
                &label,
            );
            info.value = fraction.map(|n| (100.0 * f64::from(n)).round());
            info
        });
        if ui.is_rect_visible(track) {
            ui.painter().rect_filled(track, 3, p.border);
            let (left, width) = if let Some(value) = fraction {
                (track.left(), track.width() * value)
            } else {
                // Inspection and installation report no fraction. A moving segment stays
                // detached from the left edge instead of suggesting measured completion.
                let t = if ui.style().animation_time > 0.0 {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(80));
                    ui.input(|i| (0.5 - 0.5 * (i.time * 2.8).cos()) as f32)
                } else {
                    0.5
                };
                (
                    track.left() + track.width() * (0.04 + 0.64 * t),
                    track.width() * 0.28,
                )
            };
            if width > 0.0 {
                let filled = egui::Rect::from_min_size(
                    egui::pos2(left, track.top()),
                    egui::vec2(width, track.height()),
                );
                ui.painter().rect_filled(filled, 3, ink);
            }
        }
        ui.add_space(8.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(phase: &Phase, lang: Lang, dark: bool, width: f32) -> egui::FullOutput {
        let ctx = egui::Context::default();
        theme::install_cjk(&ctx);
        ctx.style_mut(|style| style.animation_time = 0.0);
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 200.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        show(ui, &theme::palette(dark), lang, phase);
                    });
            },
        )
    }

    fn label_rect(output: &egui::FullOutput, label: &str) -> egui::Rect {
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                if text.galley.job.text == label {
                    let rect = text.visual_bounding_rect();
                    assert!(
                        !text.galley.elided && shape.clip_rect.contains_rect(rect),
                        "{label} is clipped: {rect:?}, {:?}",
                        shape.clip_rect
                    );
                    return rect;
                }
            }
        }
        panic!("missing label: {label}");
    }

    fn painted_rect(output: &egui::FullOutput, color: egui::Color32) -> Option<egui::Rect> {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) if rect.fill == color => Some(rect.rect),
            _ => None,
        })
    }

    #[test]
    fn component_and_overall_percentage_stay_visible_in_the_settings_column() {
        let name = "Tramoing Sensors";
        let downloading = Phase::Downloading {
            pct: 0.64,
            label: name.into(),
        };
        for lang in [Lang::EN, Lang::ZH_CN] {
            for dark in [false, true] {
                let p = theme::palette(dark);
                for width in [164.0, 332.0] {
                    let output = render(&downloading, lang, dark, width);
                    let title = label_rect(
                        &output,
                        &lang.format("sensors.downloading", &[("item", name)]),
                    );
                    let number = label_rect(&output, "64%");
                    assert!(title.right() < number.left());
                    let track = painted_rect(&output, p.border).unwrap();
                    let value = painted_rect(&output, p.accent).unwrap();
                    assert!(track.top() >= title.bottom().max(number.bottom()));
                    assert!((value.width() / track.width() - 0.64).abs() < 0.001);
                    assert!(track.contains_rect(value));
                }
            }
        }
    }

    #[test]
    fn waiting_states_have_no_percentage_and_known_progress_matches_the_track() {
        let lang = Lang::EN;
        let p = theme::palette(false);
        for phase in [Phase::Checking, Phase::Installing] {
            let output = render(&phase, lang, false, 180.0);
            assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.contains('%'))));
            let track = painted_rect(&output, p.border).unwrap();
            let segment = painted_rect(&output, p.accent).unwrap();
            assert!(track.left() < segment.left() && segment.right() < track.right());
        }
        for (phase, title, percent, ink) in [
            (
                Phase::Downloading {
                    pct: 0.0,
                    label: String::new(),
                },
                "sensors.preparing_download",
                0,
                p.accent,
            ),
            (
                Phase::Pausing {
                    pct: 0.37,
                    label: ".NET Runtime".into(),
                },
                "sensors.pausing",
                37,
                p.subtext,
            ),
            (
                Phase::Paused {
                    pct: 0.37,
                    error: None,
                },
                "sensors.paused",
                37,
                p.subtext,
            ),
            (
                Phase::Paused {
                    pct: 0.37,
                    error: Some("offline".into()),
                },
                "sensors.download_failed",
                37,
                p.warn,
            ),
            (
                Phase::Ready { error: None },
                "sensors.ready",
                100,
                p.download,
            ),
        ] {
            let output = render(&phase, lang, false, 180.0);
            label_rect(&output, lang.t(title));
            label_rect(&output, &format!("{percent}%"));
            let track = painted_rect(&output, p.border).unwrap();
            let filled = painted_rect(&output, ink).map_or(0.0, |rect| rect.width());
            assert!((100.0 * filled / track.width() - percent as f32).abs() < 0.01);
        }
    }

    #[test]
    fn installed_components_add_no_progress_row_to_normal_readings() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let cursor = ui.cursor();
                for needs_restart in [false, true] {
                    show(
                        ui,
                        &theme::palette(false),
                        Lang::EN,
                        &Phase::Installed { needs_restart },
                    );
                    assert_eq!(ui.cursor(), cursor);
                }
            });
        });
    }
}
