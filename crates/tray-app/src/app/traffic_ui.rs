use super::*;
use crate::engine::{UsageHistory, UsageRange};
use std::collections::BTreeMap;

mod app_picker;
mod loading;

#[cfg(test)]
mod tests;

/// Selected app keys and their chart colors. Keep colors stable when the
/// traffic ranking changes or another app is added to the comparison.
pub(super) type SelectedApps = BTreeMap<String, usize>;

impl App {
    pub(super) fn traffic_history_visible(&self) -> bool {
        self.visible && self.view == View::Settings && self.settings_tab == SettingsTab::Statistics
    }

    pub(super) fn traffic_history_group(&mut self, ui: &mut egui::Ui, p: &Palette, lang: Lang) {
        let visible = self.traffic_history_visible();
        settings_group(ui, p, "traffic-history", lang.t("traffic.title"), |ui| {
            if range_row(ui, p, lang, &mut self.traffic_range) {
                self.traffic_viewport = Default::default();
            }
            let history = self.rx.usage_history(visible.then_some(self.traffic_range));
            match history {
                None if visible => loading::show(ui, p, lang),
                None => {}
                Some(Err(error)) => {
                    settings_note(ui, p, lang.t("traffic.unavailable")).on_hover_text(error);
                }
                Some(Ok(history)) => {
                    show_history(
                        ui,
                        p,
                        lang,
                        &history,
                        &mut self.traffic_apps,
                        &mut self.icons,
                        &mut self.traffic_viewport,
                    );
                }
            }
        });
    }
}

fn range_row(ui: &mut egui::Ui, p: &Palette, lang: Lang, range: &mut UsageRange) -> bool {
    let ranges = [
        UsageRange::Hour1,
        UsageRange::Hours6,
        UsageRange::Hours12,
        UsageRange::Hours24,
    ];
    let choices = ranges.map(|range| {
        let label = lang.format(
            "traffic.hours_short",
            &[("hours", &range.hours().to_string())],
        );
        (range, label)
    });
    let options = choices
        .each_ref()
        .map(|(range, label)| (*range, label.as_str()));
    option_row(ui, p, lang.t("traffic.range"), range, &options)
}

fn show_history(
    ui: &mut egui::Ui,
    p: &Palette,
    lang: Lang,
    history: &UsageHistory,
    selected: &mut SelectedApps,
    icons: &mut IconSet,
    viewport: &mut traffic_plot::Viewport,
) {
    app_picker::show(ui, p, lang, history, selected, icons);
    if history.apps.is_empty() {
        settings_note(ui, p, lang.t("traffic.empty"));
        return;
    }
    let overview = selected.is_empty();
    let (rx, tx) = if overview {
        history.all_totals()
    } else {
        selected
            .keys()
            .map(|key| history.app_totals(key))
            .fold((0u64, 0u64), |(rx, tx), (app_rx, app_tx)| {
                (rx.saturating_add(app_rx), tx.saturating_add(app_tx))
            })
    };
    settings_separator(ui, p);
    ui.add_space(8.0);
    ui.columns(2, |columns| {
        let metrics = [
            ("network.download", rx, p.download, false),
            ("network.upload", tx, p.upload, true),
        ];
        for (column, (key, value, color, dashed)) in columns.iter_mut().zip(metrics) {
            column.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if overview {
                    let (line, _) =
                        ui.allocate_exact_size(Vec2::new(14.0, 10.0), egui::Sense::hover());
                    let points = [line.left_center(), line.right_center()];
                    let stroke = Stroke::new(2.0_f32, color);
                    if dashed {
                        ui.painter()
                            .extend(egui::Shape::dashed_line(&points, stroke, 4.5, 2.5));
                    } else {
                        ui.painter().line_segment(points, stroke);
                    }
                }
                ui.label(RichText::new(lang.t(key)).size(11.0).color(p.subtext));
                ui.label(
                    RichText::new(format_bytes(value))
                        .font(theme::display_font(14.0))
                        .color(p.text),
                );
            });
        }
    });
    ui.add_space(4.0);
    let hint = if overview {
        let lines = traffic_plot::Line::directions(lang, p, history.series(None));
        traffic_plot::show(ui, p, lang, history.from, history.range, &lines, viewport);
        "traffic.interval_hint"
    } else {
        let apps = app_picker::app_labels(selected.keys());
        let mut lines = Vec::with_capacity(apps.len());
        let width = ui.available_width();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 16.0;
            for (name, key) in &apps {
                let color = traffic_plot::app_color(selected[*key], p.dark);
                let mut label = egui::text::LayoutJob::default();
                let font = egui::FontId::proportional(11.0);
                label.append("●  ", 0.0, egui::TextFormat::simple(font.clone(), color));
                label.append(name, 0.0, egui::TextFormat::simple(font, p.text));
                label.wrap.max_width = width;
                label.wrap.max_rows = 1;
                label.wrap.break_anywhere = true;
                let galley = ui.painter().layout_job(label);
                ui.label(galley).on_hover_text(key.as_str());
                lines.push(traffic_plot::Line::app(
                    name,
                    color,
                    history.series(Some(key)),
                ));
            }
        });
        traffic_plot::show(ui, p, lang, history.from, history.range, &lines, viewport);
        "traffic.app_interval_hint"
    };
    settings_note(ui, p, lang.t(hint));
}
