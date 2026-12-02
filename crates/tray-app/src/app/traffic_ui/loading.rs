use super::*;

pub(super) fn show(ui: &mut egui::Ui, p: &Palette, lang: Lang) {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), traffic_plot::PLOT_HEIGHT),
        egui::Sense::hover(),
    );
    let status = lang.t("traffic.loading");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::ProgressIndicator, true, status)
    });
    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter_at(rect);
    let font = egui::FontId::proportional(12.0);
    let label = painter.layout_no_wrap(status.into(), font, p.subtext);
    let indicator_size = 22.0;
    let gap = 5.0;
    let status_height = indicator_size + gap + label.size().y;
    let top = rect.center().y - status_height / 2.0;
    let spinner = egui::Rect::from_center_size(
        egui::pos2(rect.center().x, top + indicator_size / 2.0),
        egui::Vec2::splat(indicator_size),
    );
    let label_pos = egui::pos2(
        rect.center().x - label.size().x / 2.0,
        spinner.bottom() + gap,
    );

    let guides = rect.shrink2(egui::vec2(4.0, 14.0));
    let stroke = Stroke::new(0.8_f32, mix(p.surface, p.border, 0.7));
    for y in [guides.top(), guides.center().y, guides.bottom()] {
        painter.hline(guides.x_range(), y, stroke);
    }
    let clear = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2(
            label.size().x.max(indicator_size) + 20.0,
            status_height + 8.0,
        ),
    );
    painter.rect_filled(clear, 4.0, p.surface);
    painter.circle_stroke(
        spinner.center(),
        indicator_size / 2.0 - 2.0,
        Stroke::new(1.5_f32, p.border),
    );
    if ui.style().animation_time > 0.0 {
        egui::Spinner::new().color(p.accent).paint_at(ui, spinner);
    } else {
        painter.circle_filled(spinner.center_top() + egui::vec2(0.0, 2.0), 2.0, p.accent);
    }
    painter.galley(label_pos, label, p.subtext);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_chart_animates_while_its_localized_status_stays_centered() {
        for (dark, lang) in [(false, Lang::EN), (true, Lang::ZH_CN)] {
            let ctx = egui::Context::default();
            let p = theme::palette(dark);
            let phases = [0.35, 0.85].map(|time| {
                let mut chart = egui::Rect::NOTHING;
                let output = ctx.run(
                    egui::RawInput {
                        time: Some(time),
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(320.0, 280.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            chart = ui.scope(|ui| show(ui, &p, lang)).response.rect;
                        });
                    },
                );
                assert_eq!(chart.height(), traffic_plot::PLOT_HEIGHT);
                let mut arc = None;
                let mut status = None;
                for item in output.shapes {
                    match item.shape {
                        egui::Shape::Path(path) if path.points.len() > 4 => arc = Some(path.points),
                        egui::Shape::Text(text)
                            if text.galley.job.text == lang.t("traffic.loading") =>
                        {
                            status = Some(egui::Rect::from_min_size(text.pos, text.galley.size()))
                        }
                        _ => {}
                    }
                }
                let label = status.expect("localized status");
                assert!(
                    (chart.center().x - label.center().x).abs() < 1.0,
                    "chart {chart:?}, status {label:?}"
                );
                assert!(chart.contains_rect(label));
                arc.expect("pending animation")
            });
            assert_ne!(phases[0], phases[1]);
        }
    }
}
