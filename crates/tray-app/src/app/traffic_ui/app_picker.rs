use super::*;
use std::cmp::Reverse;

const MENU_WIDTH: f32 = 202.0;
const MENU_INSET: i8 = 6;
const COLUMNS: usize = 3;

pub(super) fn show(
    ui: &mut egui::Ui,
    p: &Palette,
    lang: Lang,
    history: &UsageHistory,
    selected: &mut SelectedApps,
    icons: &mut IconSet,
) {
    let all = lang.t("traffic.all_apps");
    let first = selected.keys().next().map(String::as_str);
    let caption = match (selected.len(), first) {
        (1, Some(key)) => pretty_name(key),
        (0, _) => all.to_owned(),
        (count, _) => lang.format("traffic.selected_count", &[("count", &count.to_string())]),
    };
    let (row, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 38.0), egui::Sense::hover());
    let control = egui::Align2::RIGHT_CENTER
        .align_size_within_rect(egui::vec2(136.0_f32.min(row.width() * 0.65), 30.0), row);
    let id = ui.make_persistent_id("traffic-app-picker");
    let popup_id = id.with("popup");
    let was_open = egui::Popup::is_id_open(ui.ctx(), popup_id);
    let button = ui
        .interact(control, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    button.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::ComboBox,
            true,
            format!("{} · {caption}", lang.t("traffic.app")),
        )
    });
    let painter = ui.painter();
    let mut label = row.shrink2(egui::vec2(2.0, 0.0));
    label.max.x = control.left() - 6.0;
    ellipsis_text(
        painter,
        label,
        lang.t("traffic.app"),
        12.0,
        p.text,
        Align::Min,
    );
    painter.rect(
        control,
        8.0,
        p.surface,
        Stroke::new(
            1.0_f32,
            if was_open || button.hovered() {
                p.accent
            } else {
                p.border
            },
        ),
        egui::StrokeKind::Inside,
    );
    surface::focus(painter, control, &button, p);
    let center = egui::pos2(control.left() + 17.0, control.center().y);
    let icon_rect = egui::Rect::from_center_size(center, Vec2::splat(18.0));
    paint_app_icon(icons, painter, icon_rect, first, p);
    let mut text_rect = control;
    text_rect.min.x = icon_rect.right() + 6.0;
    text_rect.max.x = control.right() - 21.0;
    ellipsis_text(painter, text_rect, &caption, 12.0, p.text, Align::Min);
    let chevron = egui::pos2(control.right() - 11.0, center.y);
    let direction = if was_open { -1.0 } else { 1.0 };
    painter.add(egui::Shape::line(
        vec![
            chevron + egui::vec2(-3.5, -1.5 * direction),
            chevron + egui::vec2(0.0, 2.0 * direction),
            chevron + egui::vec2(3.5, -1.5 * direction),
        ],
        Stroke::new(1.3_f32, p.subtext),
    ));
    if !was_open {
        button.clone().on_hover_text(if selected.len() == 1 {
            first.unwrap_or(&caption)
        } else {
            &caption
        });
    }
    if !was_open
        && button.has_focus()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown))
    {
        ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
        egui::Popup::open_id(ui.ctx(), popup_id);
    }
    let escape = was_open && ui.input(|i| i.key_pressed(egui::Key::Escape));
    let frame = egui::Frame::popup(ui.style())
        .fill(p.surface)
        .inner_margin(MENU_INSET)
        .corner_radius(9)
        .stroke(Stroke::new(1.0_f32, p.border));
    egui::Popup::from_toggle_button_response(&button)
        .id(popup_id)
        .align(egui::RectAlign::BOTTOM_END)
        .align_alternatives(&[egui::RectAlign::TOP_END])
        .gap(3.0)
        .width(MENU_WIDTH)
        .frame(frame)
        .layout(Layout::top_down(Align::Min))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let tiles = choices(history, selected, all);
            let first_selected = selected.keys().next().map(String::as_str);
            let focus_index = (!was_open)
                .then(|| {
                    tiles
                        .iter()
                        .position(|(key, _)| key.as_deref() == first_selected)
                })
                .flatten();
            ui.set_width(MENU_WIDTH - f32::from(MENU_INSET) * 2.0 - 2.0);
            ui.spacing_mut().item_spacing = Vec2::splat(3.0);
            egui::ScrollArea::vertical()
                .animated(false)
                .max_height(202.0)
                .show(ui, |ui| {
                    let width =
                        (ui.available_width() - ui.spacing().item_spacing.x * 2.0) / COLUMNS as f32;
                    for (row, choices) in tiles.chunks(COLUMNS).enumerate() {
                        ui.horizontal(|ui| {
                            for (column, (key, name)) in choices.iter().enumerate() {
                                let key = key.as_deref();
                                let checked = key.map_or_else(
                                    || selected.is_empty(),
                                    |key| selected.contains_key(key),
                                );
                                let tile = draw_tile(ui, p, icons, key, name, checked, width);
                                if focus_index == Some(row * COLUMNS + column) {
                                    tile.request_focus();
                                    tile.scroll_to_me(Some(Align::Center));
                                } else if tile.gained_focus() {
                                    tile.scroll_to_me(None);
                                }
                                if tile.clicked() {
                                    if let Some(key) = key {
                                        if selected.remove(key).is_none() {
                                            let color = (0..=selected.len())
                                                .find(|index| {
                                                    !selected.values().any(|used| used == index)
                                                })
                                                .unwrap();
                                            selected.insert(key.to_owned(), color);
                                        }
                                    } else {
                                        selected.clear();
                                    }
                                }
                            }
                        });
                    }
                });
        });
    if escape {
        button.request_focus();
    }
}

// Keep an app in the picker when its last sample ages out of the active range.
pub(super) fn choices(
    history: &UsageHistory,
    selected: &SelectedApps,
    all: &str,
) -> Vec<(Option<String>, String)> {
    let keys = history.apps.keys().chain(
        selected
            .keys()
            .filter(|key| !history.apps.contains_key(*key)),
    );
    let mut apps = app_labels(keys);
    // Stable sort retains display-name and exact-key order for equal totals.
    apps.sort_by_cached_key(|(_, key)| {
        let (rx, tx) = history.app_totals(key);
        Reverse(u128::from(rx) + u128::from(tx))
    });
    let mut choices = Vec::with_capacity(apps.len() + 1);
    choices.push((None, all.to_owned()));
    choices.extend(
        apps.into_iter()
            .map(|(name, key)| (Some(key.clone()), name)),
    );
    choices
}

pub(super) fn app_labels<'a>(keys: impl Iterator<Item = &'a String>) -> Vec<(String, &'a String)> {
    fn parent(key: &str) -> &str {
        key.rsplit(['/', '\\'])
            .nth(1)
            .filter(|s| !s.is_empty())
            .unwrap_or(key)
    }
    let mut apps: Vec<_> = keys.map(|key| (pretty_name(key), key)).collect();
    apps.sort_unstable();
    for group in apps.chunk_by_mut(|left, right| left.0 == right.0) {
        if group.len() > 1 {
            let mut counts = BTreeMap::new();
            for (_, key) in group.iter() {
                *counts.entry(parent(key)).or_insert(0) += 1;
            }
            for (name, key) in group {
                let folder = parent(key);
                if counts[folder] > 1 {
                    name.clone_from(key);
                } else {
                    name.push_str(" · ");
                    name.push_str(folder);
                }
            }
        }
    }
    apps
}

fn draw_tile(
    ui: &mut egui::Ui,
    p: &Palette,
    icons: &mut IconSet,
    key: Option<&str>,
    name: &str,
    checked: bool,
    width: f32,
) -> egui::Response {
    let (_, rect) = ui.allocate_space(egui::vec2(width, 48.0));
    let response = ui
        .interact(
            rect,
            ui.make_persistent_id(("app", key)),
            egui::Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, checked, name)
    });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if checked || response.hovered() {
            let color = mix(p.surface, p.accent, if checked { 0.14 } else { 0.07 });
            painter.rect_filled(rect, 7.0, color);
        }
        surface::focus(painter, rect, &response, p);
        let icon = egui::Rect::from_center_size(
            egui::pos2(rect.center().x, rect.top() + 17.0),
            Vec2::splat(23.0),
        );
        paint_app_icon(icons, painter, icon, key, p);
        if checked {
            let center = rect.right_top() + egui::vec2(-8.0, 8.0);
            painter.circle_filled(center, 5.0, p.accent);
            painter.add(egui::Shape::line(
                vec![
                    center + egui::vec2(-2.2, 0.0),
                    center + egui::vec2(-0.5, 1.6),
                    center + egui::vec2(2.4, -1.7),
                ],
                Stroke::new(1.2_f32, p.on_selection),
            ));
        }
        let mut caption = rect.shrink2(egui::vec2(2.0, 2.0));
        caption.min.y = icon.bottom() + 1.0;
        ellipsis_text(
            painter,
            caption,
            name,
            10.5,
            if checked { p.accent } else { p.text },
            Align::Center,
        );
    }
    response.on_hover_text(key.unwrap_or(name))
}
