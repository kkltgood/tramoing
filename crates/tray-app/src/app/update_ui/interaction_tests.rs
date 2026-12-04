use super::{egui, tests::label_position, theme, Choice, Lang, PromptState, UpdatePrompt};

fn text_center(output: &egui::FullOutput, text: &str) -> Option<egui::Pos2> {
    output
        .shapes
        .iter()
        .find_map(|shape| label_position(&shape.shape, text))
}

fn painted_label<'a>(
    output: &'a egui::FullOutput,
    label: &str,
) -> (&'a egui::epaint::TextShape, egui::Rect) {
    output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => {
                Some((text, shape.clip_rect))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing label: {label}"))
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

enum BodyInteraction<'a> {
    None,
    ExpandDetails,
    ScrollToNotice { title: &'a str, notice: &'a str },
}

fn compact_keyboard_choices(
    prompt: &UpdatePrompt,
    lang: Lang,
    state: PromptState<'_>,
    size: egui::Vec2,
    interaction: BodyInteraction<'_>,
) -> (Vec<Choice>, egui::FullOutput) {
    let ctx = egui::Context::default();
    theme::install_cjk(&ctx);
    ctx.style_mut(|style| style.animation_time = 0.0);
    let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    let frame = |events| {
        let mut choice = None;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(viewport),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let background = ui.button("Background action");
                    assert!(!background.clicked() && !background.has_focus());
                });
                choice = prompt.show(ctx, &theme::palette(true), lang, state);
            },
        );
        (choice, output)
    };

    frame(vec![]);
    let (_, initial) = frame(vec![]);
    if let (UpdatePrompt::Download { error, .. }, BodyInteraction::ExpandDetails) =
        (prompt, &interaction)
    {
        assert!(text_center(&initial, error).is_none());
        let position = text_center(&initial, lang.t("update.details")).expect("details control");
        for pressed in [true, false] {
            let (choice, _) = frame(vec![
                egui::Event::PointerMoved(position),
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
            assert_eq!(choice, None);
        }
        let (_, expanded) = frame(vec![]);
        assert!(text_center(&expanded, error).is_some());
    }
    if let BodyInteraction::ScrollToNotice { title, notice } = interaction {
        let (text, clip) = painted_label(&initial, title);
        let before = text.visual_bounding_rect();
        let visible = before.intersect(clip).intersect(viewport);
        assert!(visible.is_positive());
        let mut events = vec![egui::Event::PointerMoved(visible.center())];
        events.extend((0..12).map(|_| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -6.0),
            modifiers: egui::Modifiers::NONE,
        }));
        frame(events);
        let (_, scrolled) = frame(vec![]);
        let (text, _) = painted_label(&scrolled, title);
        assert!(
            text.visual_bounding_rect().top() < before.top(),
            "body did not scroll"
        );
        let (text, clip) = painted_label(&scrolled, notice);
        assert!(text.visual_bounding_rect().intersect(clip).is_positive());
    }

    let mut visited = std::collections::HashSet::new();
    let mut choices = Vec::new();
    for _ in 0..24 {
        let (choice, output) = frame(keystroke(egui::Key::Tab));
        assert_eq!(choice, None);
        let Some(focused) = ctx.memory(|memory| memory.focused()) else {
            continue;
        };
        if !visited.insert(focused) {
            break;
        }
        let response = ctx.read_response(focused).expect("focused widget");
        if text_center(&output, lang.t("update.details"))
            .is_some_and(|position| response.rect.contains(position))
        {
            continue;
        }
        if let (Some(choice), _) = frame(keystroke(egui::Key::Enter)) {
            assert!(
                viewport.contains_rect(response.rect)
                    && response.interact_rect.contains_rect(response.rect),
                "{choice:?} is clipped: {:?}, active {:?}, viewport {viewport:?}",
                response.rect,
                response.interact_rect,
            );
            choices.push(choice);
        }
    }
    (choices, initial)
}

#[test]
fn keyboard_reaches_the_enabled_choices_in_a_compact_panel_with_long_errors() {
    let restart = UpdatePrompt::restart("2.1.0-rc.1".to_owned());
    let failed = UpdatePrompt::Download {
        error: "The update server closed the connection before completing the download.\n"
            .repeat(15),
        browser_error: Some("No default browser is configured for HTTPS links.".to_owned()),
    };
    for lang in [Lang::EN, Lang::ZH_CN] {
        for (prompt, can_install, expected) in [
            (&restart, true, &[Choice::Restart, Choice::Later][..]),
            (&restart, false, &[Choice::Later][..]),
            (
                &failed,
                true,
                &[Choice::Manual, Choice::Resume, Choice::Later][..],
            ),
        ] {
            let (reached, _) = compact_keyboard_choices(
                prompt,
                lang,
                PromptState::ready(can_install),
                egui::vec2(360.0, 426.0),
                BodyInteraction::ExpandDetails,
            );
            assert!(
                expected.len() == reached.len()
                    && expected.iter().all(|choice| reached.contains(choice)),
                "{}: expected {expected:?}, reached {reached:?}",
                lang.code()
            );
        }
    }
}

#[test]
fn english_prompts_keep_the_status_and_actions_visible_at_both_panel_widths() {
    let lang = Lang::EN;
    let title = lang.format("update.prompt_title", &[("version", "2.1.0")]);
    for (prompt, status, end, primary, secondary, expected) in [
        (
            UpdatePrompt::restart("2.1.0".into()),
            "update.verified",
            title.as_str(),
            "update.restart_now",
            "update.next_launch",
            &[Choice::Restart, Choice::Later][..],
        ),
        (
            UpdatePrompt::download_failed("offline".into()),
            "update.retry_status",
            lang.t("update.later"),
            "update.manual",
            "update.resume",
            &[Choice::Manual, Choice::Later, Choice::Resume][..],
        ),
    ] {
        for (size, stacked) in [
            (egui::vec2(280.0, 330.0), true),
            (egui::vec2(408.0, 482.0), false),
        ] {
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let (choices, output) = compact_keyboard_choices(
                &prompt,
                lang,
                PromptState::ready(true),
                size,
                BodyInteraction::None,
            );
            assert_eq!(choices.len(), expected.len());
            assert!(expected.iter().all(|choice| choices.contains(choice)));
            let bounds = |label| {
                let (text, clip) = painted_label(&output, label);
                let rect = text.visual_bounding_rect();
                assert!(
                    !text.galley.elided && viewport.contains_rect(rect) && clip.contains_rect(rect),
                    "{label}: {rect:?}, clip {clip:?}"
                );
                rect
            };
            let status_rect = bounds(lang.t(status));
            let end_rect = bounds(end);
            assert!(
                !status_rect.intersects(end_rect),
                "{status} {status_rect:?} overlaps {end} {end_rect:?}"
            );
            let primary_rect = bounds(lang.t(primary));
            let secondary_rect = bounds(lang.t(secondary));
            assert!(!primary_rect.intersects(secondary_rect));
            assert_ne!(
                primary_rect.y_range().intersects(secondary_rect.y_range()),
                stacked
            );
        }
    }
}

#[test]
fn long_version_title_wraps_and_both_actions_work_after_scrolling_the_body() {
    let version = "2.1.0-release.20261130.long-term-support+build.8451.windows.x86-64";
    let error = "The update preference could not be saved.\n".repeat(18);
    let prompt = UpdatePrompt::Restart {
        version: version.into(),
        defer_error: Some(error.clone()),
    };
    for lang in [Lang::EN, Lang::ZH_CN] {
        let title = lang.format("update.prompt_title", &[("version", version)]);
        let notice = lang.format("update.defer_error", &[("error", &error)]);
        let (choices, initial) = compact_keyboard_choices(
            &prompt,
            lang,
            PromptState::ready(true),
            egui::vec2(360.0, 426.0),
            BodyInteraction::ScrollToNotice {
                title: &title,
                notice: &notice,
            },
        );
        assert_eq!(choices.len(), 2);
        assert!(choices.contains(&Choice::Restart) && choices.contains(&Choice::Later));
        let (text, clip) = painted_label(&initial, &title);
        assert!(!text.galley.elided && text.galley.rows.len() > 1);
        let rect = text.visual_bounding_rect();
        assert!(rect.left() >= clip.left() - 0.5 && rect.right() <= clip.right() + 0.5);
        let occurrences: usize = initial
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.matches(version).count()),
                _ => None,
            })
            .sum();
        assert_eq!(
            occurrences,
            1,
            "{}: version appears more than once or is missing",
            lang.code()
        );
    }
}

#[test]
fn checking_blocks_all_ready_choices_and_cached_fallback_keeps_three_actions_visible() {
    let prompt = UpdatePrompt::restart("2.1.0".to_owned());
    let error = "The newer installer did not finish downloading.\n".repeat(12);
    for lang in [Lang::EN, Lang::ZH_CN] {
        for size in [egui::vec2(280.0, 330.0), egui::vec2(408.0, 482.0)] {
            for checking in [false, true] {
                let state = PromptState {
                    checking,
                    cached_available: true,
                    install_error: Some(&error),
                    ..PromptState::ready(true)
                };
                let (choices, output) =
                    compact_keyboard_choices(&prompt, lang, state, size, BodyInteraction::None);
                let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                if checking {
                    assert!(choices.is_empty());
                    let (text, clip) = painted_label(&output, lang.t("update.checking_latest"));
                    assert!(viewport.contains_rect(text.visual_bounding_rect()));
                    assert!(clip.contains_rect(text.visual_bounding_rect()));
                    assert!(text_center(&output, lang.t("sensors.finish_install_first")).is_none());
                } else {
                    assert_eq!(choices.len(), 3);
                    for expected in [Choice::RetryLatest, Choice::Later, Choice::Cached] {
                        assert!(choices.contains(&expected));
                    }
                }
                let mut actions = Vec::new();
                for key in [
                    "update.retry_latest",
                    "update.next_launch",
                    "update.install_cached",
                ] {
                    let (text, clip) = painted_label(&output, lang.t(key));
                    let rect = text.visual_bounding_rect();
                    assert!(
                        !text.galley.elided
                            && viewport.contains_rect(rect)
                            && clip.contains_rect(rect)
                    );
                    assert!(actions
                        .iter()
                        .all(|other: &egui::Rect| !other.intersects(rect)));
                    actions.push(rect);
                }
            }
        }
    }
}
