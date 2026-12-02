use super::*;

pub(super) fn show(
    response: &egui::Response,
    p: &Palette,
    lang: Lang,
    enabled: bool,
) -> Option<ExportRange> {
    let popup_id = response.id.with("export-range");
    if !enabled {
        egui::Popup::close_id(&response.ctx, popup_id);
        return None;
    }
    #[cfg(debug_assertions)]
    if crate::ui_capture::enabled()
        && std::env::var("TM_CAPTURE_STATE").as_deref() == Ok("export-menu")
    {
        egui::Popup::open_id(&response.ctx, popup_id);
    }
    let was_open = egui::Popup::is_id_open(&response.ctx, popup_id);
    let keyboard_open =
        !was_open && response.clicked() && !response.clicked_by(egui::PointerButton::Primary);
    let escape = was_open
        && response
            .ctx
            .input(|input| input.key_pressed(egui::Key::Escape));
    let mut chosen = None;
    egui::Popup::menu(response)
        .id(popup_id)
        .align(egui::RectAlign::TOP_START)
        .gap(6.0)
        .width(184.0)
        .frame(
            egui::Frame::NONE
                .fill(p.surface)
                .stroke(Stroke::new(1.0_f32, p.border))
                .corner_radius(10)
                .inner_margin(6)
                .shadow(egui::epaint::Shadow {
                    offset: [0, 4],
                    blur: 12,
                    spread: 0,
                    color: Color32::from_black_alpha(if p.dark { 58 } else { 24 }),
                }),
        )
        .show(|ui| {
            ui.set_width(172.0);
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.visuals_mut().override_text_color = Some(p.text);
            ui.visuals_mut().widgets.hovered.weak_bg_fill = mix(p.surface, p.accent, 0.12);
            ui.visuals_mut().widgets.active.weak_bg_fill = mix(p.surface, p.accent, 0.18);
            for range in ExportRange::ALL {
                let label = lang.t(range.label_key());
                let option = ui.add_sized(
                    [ui.available_width(), 30.0],
                    egui::Button::new(RichText::new(label).size(12.0)).frame_when_inactive(false),
                );
                if keyboard_open && range == ExportRange::Hours24 {
                    option.request_focus();
                }
                if option.clicked() {
                    chosen = Some(range);
                    ui.close();
                }
            }
        });
    if chosen.is_some() || escape {
        response.request_focus();
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(
        ctx: &egui::Context,
        lang: Lang,
        dark: bool,
        enabled: bool,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, Option<ExportRange>) {
        let mut selected = None;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(WINDOW_W, PANEL_H),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let palette = theme::palette(dark);
                    let response = action_button(
                        ui,
                        egui::Rect::from_min_size(
                            egui::pos2(16.0, PANEL_H - 44.0),
                            egui::vec2(80.0, 28.0),
                        ),
                        "export-test",
                        lang.t("ui.export"),
                        &palette,
                        paint_export_icon,
                    );
                    selected = show(&response, &palette, lang, enabled);
                });
            },
        );
        (output, selected)
    }

    fn pointer(at: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn menu_fits_above_footer_and_exports_only_the_selected_range() {
        for lang in [Lang::EN, Lang::ZH_CN] {
            for dark in [false, true] {
                let ctx = egui::Context::default();
                theme::install_cjk(&ctx);
                let frame = |events| render(&ctx, lang, dark, true, events);
                frame(vec![]);
                for range in ExportRange::ALL {
                    for pressed in [true, false] {
                        assert_eq!(frame(pointer(egui::pos2(52.0, 452.0), pressed)).1, None);
                    }
                    let output = frame(vec![]).0;
                    let mut target = None;
                    for option in ExportRange::ALL {
                        let text = output.shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Text(text)
                                if text.galley.job.text == lang.t(option.label_key()) =>
                            {
                                Some(text.visual_bounding_rect())
                            }
                            _ => None,
                        });
                        let rect = text.expect("all four export options must be visible");
                        assert!(rect.left() >= 0.0 && rect.right() <= WINDOW_W);
                        assert!(rect.top() >= 0.0 && rect.bottom() < PANEL_H - 44.0);
                        if option == range {
                            target = Some(rect.center());
                        }
                    }
                    assert_eq!(frame(pointer(target.unwrap(), true)).1, None);
                    assert_eq!(frame(pointer(target.unwrap(), false)).1, Some(range));
                    assert!(!egui::Popup::is_any_open(&ctx));
                    frame(vec![]);
                }
            }
        }
    }

    #[test]
    fn keyboard_focus_highlights_the_range_that_enter_exports() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let p = theme::palette(false);
        let frame = |events| render(&ctx, Lang::EN, false, true, events);
        let key = |key, pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![]);
        frame(vec![key(egui::Key::Tab, true)]);
        frame(vec![
            key(egui::Key::Tab, false),
            key(egui::Key::Enter, true),
        ]);
        frame(vec![
            key(egui::Key::Enter, false),
            key(egui::Key::Tab, true),
        ]);
        let (output, _) = frame(vec![key(egui::Key::Tab, false)]);
        let label = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if text.galley.job.text == Lang::EN.t(ExportRange::Days7.label_key()) =>
                {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap();
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Rect(rect) if rect.rect.contains(label) && rect.fill == mix(p.surface, p.accent, 0.18)
        )));
        assert_eq!(
            frame(vec![key(egui::Key::Enter, true)]).1,
            Some(ExportRange::Days7)
        );
    }

    #[test]
    fn dismissing_or_disabling_the_menu_never_starts_an_export() {
        let ctx = egui::Context::default();
        let frame = |enabled, events| render(&ctx, Lang::EN, false, enabled, events);
        frame(true, vec![]);
        for pressed in [true, false] {
            assert_eq!(
                frame(true, pointer(egui::pos2(52.0, 452.0), pressed)).1,
                None
            );
        }
        assert!(egui::Popup::is_any_open(&ctx));
        assert_eq!(
            frame(
                true,
                vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            )
            .1,
            None,
        );
        assert!(!egui::Popup::is_any_open(&ctx));
        for pressed in [true, false] {
            assert_eq!(
                frame(false, pointer(egui::pos2(52.0, 452.0), pressed)).1,
                None
            );
        }
        assert!(!egui::Popup::is_any_open(&ctx));
    }
}
