use super::{theme, App, Lang, Palette};
use crate::settings::UpdateCheckResult;
use crate::update::{InstallAction, Phase};
use eframe::egui::{self, Color32, RichText, Stroke, Vec2};

#[cfg(test)]
mod interaction_tests;

pub(super) enum UpdatePrompt {
    Restart {
        version: String,
        defer_error: Option<String>,
    },
    Download {
        error: String,
        browser_error: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Restart,
    RetryLatest,
    Cached,
    Later,
    Manual,
    Resume,
}

#[derive(Clone, Copy)]
struct PromptState<'a> {
    can_install: bool,
    checking: bool,
    cached_available: bool,
    install_error: Option<&'a str>,
}

impl PromptState<'_> {
    #[cfg(test)]
    fn ready(can_install: bool) -> Self {
        Self {
            can_install,
            checking: false,
            cached_available: false,
            install_error: None,
        }
    }

    fn enables(self, action: Choice) -> bool {
        match action {
            Choice::Restart | Choice::Cached => self.can_install && !self.checking,
            Choice::Later | Choice::RetryLatest => !self.checking,
            Choice::Manual | Choice::Resume => true,
        }
    }
}

impl UpdatePrompt {
    pub(super) fn restart(version: String) -> Self {
        Self::Restart {
            version,
            defer_error: None,
        }
    }

    pub(super) fn download_failed(error: String) -> Self {
        Self::Download {
            error,
            browser_error: None,
        }
    }

    fn show(
        &self,
        ctx: &egui::Context,
        palette: &Palette,
        lang: Lang,
        state: PromptState<'_>,
    ) -> Option<Choice> {
        let ready = matches!(self, Self::Restart { .. });
        let modal_id = egui::Id::new(("update-prompt", ready));
        let viewport = ctx.content_rect();
        let edge_gap = 16.0;
        let width = (viewport.width() - 2.0 * edge_gap).clamp(1.0, 352.0);
        let inset = if width < 280.0 { 14 } else { 20 };
        let frame = egui::Frame::NONE
            .fill(palette.surface)
            .stroke(Stroke::new(1.0_f32, palette.border))
            .inner_margin(egui::Margin::symmetric(inset, 16))
            .corner_radius(16)
            .shadow(egui::epaint::Shadow {
                offset: [0, 7],
                blur: 24,
                spread: 0,
                color: Color32::from_black_alpha(if palette.dark { 76 } else { 48 }),
            });
        let margin = frame.total_margin().sum();
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            modal_id.with("shade"),
        ))
        .rect_filled(
            viewport,
            super::PANEL_RADIUS,
            Color32::from_rgba_unmultiplied(14, 22, 39, if palette.dark { 166 } else { 108 }),
        );
        egui::Modal::new(modal_id)
            .frame(frame)
            .backdrop_color(Color32::TRANSPARENT)
            .show(ctx, |ui| {
                let content_width = (width - margin.x).max(1.0);
                ui.set_width(content_width);
                ui.spacing_mut().item_spacing = egui::vec2(BUTTON_GAP, 0.0);
                let header = self.status_row(ui, palette, lang, state.checking);
                let mut choice = header.inner;
                let buttons = if ready {
                    [
                        (Choice::Later, "update.next_launch", ButtonRole::Secondary),
                        (
                            if state.cached_available {
                                Choice::RetryLatest
                            } else {
                                Choice::Restart
                            },
                            if state.cached_available {
                                "update.retry_latest"
                            } else {
                                "update.restart_now"
                            },
                            ButtonRole::Primary,
                        ),
                    ]
                } else {
                    [
                        (Choice::Resume, "update.resume", ButtonRole::Secondary),
                        (Choice::Manual, "update.manual", ButtonRole::External),
                    ]
                };
                let min_widths = buttons.map(|(_, key, role)| role.width(ui, lang.t(key)));
                let pair_width = content_width - BUTTON_GAP;
                let stack = min_widths[0] + min_widths[1] > pair_width;
                let widths = if stack {
                    [content_width; 2]
                } else {
                    let left = (pair_width / 2.0)
                        .max(min_widths[0])
                        .min(pair_width - min_widths[1]);
                    [left, pair_width - left]
                };
                let cached = ready && state.cached_available;
                let footer_height = if stack {
                    2.0 * ACTION_HEIGHT + BUTTON_GAP
                } else {
                    ACTION_HEIGHT
                } + if cached {
                    ACTION_HEIGHT + BUTTON_GAP
                } else {
                    0.0
                };
                let body_height = viewport.height()
                    - 2.0 * edge_gap
                    - margin.y
                    - header.response.rect.height()
                    - HEADER_GAP
                    - FOOTER_GAP
                    - footer_height;
                ui.add_space(HEADER_GAP);
                egui::ScrollArea::vertical()
                    .id_salt("update-message")
                    .max_height(body_height.max(1.0))
                    .min_scrolled_height(1.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.message(ui, palette, lang, state));
                let (divider, _) = ui.allocate_exact_size(
                    egui::vec2(content_width, FOOTER_GAP),
                    egui::Sense::hover(),
                );
                ui.painter().hline(
                    divider.x_range(),
                    divider.center().y,
                    Stroke::new(1.0_f32, palette.border),
                );
                let mut button = |ui: &mut egui::Ui, index: usize| {
                    let (action, key, role) = buttons[index];
                    if dialog_button(
                        ui,
                        palette,
                        lang.t(key),
                        widths[index],
                        role,
                        state.enables(action),
                    ) {
                        choice = Some(action);
                    }
                };
                if stack {
                    ui.vertical_centered(|ui| {
                        button(ui, 1);
                        ui.add_space(BUTTON_GAP);
                        button(ui, 0);
                    });
                } else {
                    ui.horizontal(|ui| {
                        button(ui, 0);
                        button(ui, 1);
                    });
                }
                if cached {
                    ui.add_space(BUTTON_GAP);
                    if dialog_button(
                        ui,
                        palette,
                        lang.t("update.install_cached"),
                        content_width,
                        ButtonRole::Secondary,
                        state.enables(Choice::Cached),
                    ) {
                        choice = Some(Choice::Cached);
                    }
                }
                choice
            })
            .inner
    }

    fn status_row(
        &self,
        ui: &mut egui::Ui,
        palette: &Palette,
        lang: Lang,
        checking: bool,
    ) -> egui::InnerResponse<Option<Choice>> {
        let ready = matches!(self, Self::Restart { .. });
        let (signal, label) = if ready && checking {
            (palette.download, "update.checking_latest")
        } else if ready {
            (palette.download, "update.verified")
        } else {
            (palette.warn, "update.software_update")
        };
        let ink = if palette.dark {
            signal
        } else {
            super::mix(signal, palette.text, 0.32)
        };
        ui.horizontal(|ui| {
            let tint = super::mix(
                palette.surface,
                signal,
                if palette.dark { 0.16 } else { 0.11 },
            );
            if ready && checking {
                ui.add_sized(
                    Vec2::splat(28.0),
                    egui::Spinner::new().size(20.0).color(ink),
                );
            } else {
                status_icon(ui, ink, tint, ready);
            }
            ui.label(
                RichText::new(lang.t(label))
                    .font(theme::display_font(12.0))
                    .color(ink),
            );
            if ready {
                return None;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                dialog_button(
                    ui,
                    palette,
                    lang.t("update.later"),
                    0.0,
                    ButtonRole::Dismiss,
                    true,
                )
                .then_some(Choice::Later)
            })
            .inner
        })
    }

    fn message(&self, ui: &mut egui::Ui, palette: &Palette, lang: Lang, state: PromptState<'_>) {
        let (title, body) = match self {
            Self::Restart { version, .. } => (
                lang.format("update.prompt_title", &[("version", version)]),
                if state.cached_available {
                    "update.cached_fallback_body"
                } else {
                    "update.prompt_body"
                },
            ),
            Self::Download { .. } => (
                lang.t("update.retry_status").to_owned(),
                "update.fallback_body",
            ),
        };
        let title_size = if ui.available_width() < 240.0 {
            21.0
        } else {
            24.0
        };
        ui.add(
            egui::Label::new(
                RichText::new(title)
                    .font(theme::display_font(title_size))
                    .color(palette.text),
            )
            .wrap(),
        );
        ui.add_space(7.0);
        ui.add(
            egui::Label::new(
                RichText::new(lang.t(body))
                    .size(13.0)
                    .line_height(Some(19.0))
                    .color(palette.subtext),
            )
            .wrap(),
        );
        let notice = match self {
            Self::Restart { .. } if state.checking => None,
            Self::Restart {
                defer_error: Some(error),
                ..
            } => Some(lang.format("update.defer_error", &[("error", error)])),
            Self::Restart { .. } if !state.can_install => {
                Some(lang.t("sensors.finish_install_first").to_owned())
            }
            Self::Restart { .. } => state.install_error.map(str::to_owned),
            Self::Download { browser_error, .. } => browser_error.clone(),
        };
        if let Some(notice) = notice {
            ui.add_space(8.0);
            ui.add(
                egui::Label::new(RichText::new(notice).size(12.0).color(palette.warn))
                    .wrap()
                    .selectable(true),
            );
        }
        if let Self::Download { error, .. } = self {
            ui.add_space(6.0);
            egui::CollapsingHeader::new(
                RichText::new(lang.t("update.details"))
                    .size(11.5)
                    .color(palette.subtext),
            )
            .id_salt("download-failure-details")
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(error)
                            .monospace()
                            .size(11.5)
                            .color(palette.text),
                    )
                    .wrap()
                    .selectable(true),
                );
            });
        }
    }
}

fn status_icon(ui: &mut egui::Ui, ink: Color32, tint: Color32, ready: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::hover());
    let painter = ui.painter();
    let center = rect.center();
    painter.rect_filled(rect, 9, tint);
    if ready {
        painter.circle_stroke(center, 7.5, Stroke::new(1.4_f32, ink));
        painter.line(
            vec![
                center + egui::vec2(-3.8, 0.0),
                center + egui::vec2(-1.0, 2.6),
                center + egui::vec2(4.0, -2.8),
            ],
            Stroke::new(1.6_f32, ink),
        );
    } else {
        for x in [-3.0, 3.0] {
            let bar =
                egui::Rect::from_center_size(center + egui::vec2(x, 0.0), egui::vec2(3.0, 12.0));
            painter.rect_filled(bar, 1.5, ink);
        }
    }
}

const ACTION_HEIGHT: f32 = 37.0;
const HEADER_GAP: f32 = 10.0;
const FOOTER_GAP: f32 = 26.0;
const BUTTON_GAP: f32 = 8.0;
const EXTERNAL_ARROW: f32 = 10.0;

fn text_width(ui: &egui::Ui, label: &str, font: egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(label.to_owned(), font, Color32::WHITE)
        .size()
        .x
        .ceil()
}

#[derive(Clone, Copy)]
enum ButtonRole {
    Primary,
    External,
    Secondary,
    Dismiss,
}

impl ButtonRole {
    fn primary(self) -> bool {
        matches!(self, Self::Primary | Self::External)
    }

    fn font(self) -> egui::FontId {
        match self {
            Self::Primary | Self::External => theme::display_font(13.0),
            Self::Secondary => egui::FontId::proportional(13.0),
            Self::Dismiss => egui::FontId::proportional(12.0),
        }
    }

    fn padding(self) -> f32 {
        if matches!(self, Self::Dismiss) {
            8.0
        } else {
            12.0
        }
    }

    fn width(self, ui: &egui::Ui, label: &str) -> f32 {
        let icon = if matches!(self, Self::External) {
            EXTERNAL_ARROW + ui.spacing().icon_spacing
        } else {
            0.0
        };
        text_width(ui, label, self.font()) + 2.0 * self.padding() + icon
    }
}

fn dialog_button(
    ui: &mut egui::Ui,
    palette: &Palette,
    label: &str,
    width: f32,
    role: ButtonRole,
    enabled: bool,
) -> bool {
    let primary = role.primary();
    let dismiss = matches!(role, ButtonRole::Dismiss);
    ui.scope(|ui| {
        if !enabled {
            ui.disable();
        }
        let (fill, ink) = if primary && palette.dark {
            (palette.selection_top, palette.panel_bottom)
        } else if primary {
            (palette.selection, palette.on_selection)
        } else if !dismiss {
            (
                super::mix(palette.surface, palette.chip, 0.45),
                palette.text,
            )
        } else {
            (Color32::TRANSPARENT, palette.subtext)
        };
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.weak_bg_fill = fill;
        widgets.hovered.weak_bg_fill = if primary {
            super::mix(fill, ink, 0.08)
        } else {
            super::mix(palette.surface, palette.accent, 0.09)
        };
        widgets.active.weak_bg_fill = if primary {
            super::mix(fill, ink, 0.14)
        } else {
            super::mix(palette.surface, palette.accent, 0.15)
        };
        ui.spacing_mut().button_padding.x = role.padding();
        let mut atoms = egui::Atoms::new(RichText::new(label).font(role.font()).color(ink));
        let arrow = egui::Id::new("release-page-arrow");
        if matches!(role, ButtonRole::External) {
            atoms.push_right(egui::Atom::custom(arrow, Vec2::splat(EXTERNAL_ARROW)));
        }
        let button = egui::Button::new(atoms)
            .min_size(egui::vec2(
                width,
                if dismiss { 26.0 } else { ACTION_HEIGHT },
            ))
            .stroke(if matches!(role, ButtonRole::Secondary) {
                Stroke::new(1.0_f32, palette.border)
            } else {
                Stroke::NONE
            })
            .corner_radius(8)
            .atom_ui(ui);
        if let Some(rect) = button.rect(arrow) {
            let rect = rect.shrink(1.5);
            let stroke = Stroke::new(1.4_f32, ink);
            ui.painter()
                .line_segment([rect.left_bottom(), rect.right_top()], stroke);
            ui.painter().line(
                vec![rect.left_top(), rect.right_top(), rect.right_bottom()],
                stroke,
            );
        }
        let response = button
            .response
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.has_focus() {
            ui.painter().rect_stroke(
                response.rect.expand(2.0),
                10,
                Stroke::new(1.5_f32, palette.accent),
                egui::StrokeKind::Outside,
            );
        }
        response.clicked()
    })
    .inner
}

impl App {
    pub(super) fn record_update_check_result(&mut self) {
        if let Some(result) = self.update.take_check_result() {
            self.settings.last_check_result = match result {
                Ok(Some(version)) => UpdateCheckResult::Available(version),
                Ok(None) => UpdateCheckResult::Latest,
                Err(error) => UpdateCheckResult::Failed(error),
            };
            self.save_settings();
        }
    }

    pub(super) fn update_check_history(&self, ui: &mut egui::Ui, palette: &Palette, lang: Lang) {
        let time = self.settings.last_check_local_time();
        let message = if self.settings.last_check == 0 {
            lang.t("update.never_checked").to_owned()
        } else {
            let time = time
                .as_deref()
                .unwrap_or_else(|| lang.t("update.time_unknown"));
            let result = history_result(
                lang,
                &self.settings.last_check_result,
                self.update.phase == Phase::Checking,
            );
            lang.format("update.history", &[("time", time), ("result", &result)])
        };
        super::settings_note(ui, palette, &message);
    }

    pub(super) fn has_update_prompt(&self) -> bool {
        self.update_prompt.is_some()
    }

    fn can_install_update(&self) -> bool {
        #[cfg(windows)]
        {
            !self.sensor_components.is_installing()
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    pub(super) fn service_update_install_action(&mut self, ctx: &egui::Context) {
        if self.has_update_prompt() {
            return;
        }
        if let Some(error) = self.update.take_download_error() {
            self.update_prompt = Some(UpdatePrompt::download_failed(error));
            self.reveal_panel_for_prompt(ctx);
            return;
        }
        if !self.can_install_update() {
            return;
        }
        match self.update.take_install_action() {
            Some(InstallAction::Prompt { version }) => {
                self.update_prompt = Some(UpdatePrompt::restart(version));
                self.reveal_panel_for_prompt(ctx);
            }
            Some(InstallAction::InstallOnLaunch) => self.start_verified_install(ctx),
            None => {}
        }
    }

    fn start_verified_install(&mut self, ctx: &egui::Context) {
        if !self.can_install_update() || !matches!(self.update.phase, Phase::Ready { .. }) {
            return;
        }
        self.settings.last_check = super::unix_now();
        self.settings.last_check_result = UpdateCheckResult::Pending;
        self.save_settings();
        if self.update.install() {
            crate::update::log_line("升级程序已启动，正在保存历史并退出");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.update.is_checking() {
            ctx.request_repaint();
        }
    }

    pub(super) fn show_update_prompt(
        &mut self,
        ctx: &egui::Context,
        palette: &Palette,
        lang: Lang,
    ) {
        let Some(prompt) = &self.update_prompt else {
            return;
        };
        if matches!(prompt, UpdatePrompt::Restart { version: expected, .. } if self.update.ready_prompt_version() != Some(expected.as_str()))
        {
            self.update_prompt = None;
            return;
        }
        let state = PromptState {
            can_install: self.can_install_update(),
            checking: self.update.is_checking(),
            cached_available: self.update.can_install_cached(),
            install_error: match &self.update.phase {
                Phase::Ready { launch_error, .. } => launch_error.as_deref(),
                _ => None,
            },
        };
        match prompt.show(ctx, palette, lang, state) {
            Some(Choice::Restart) => {
                self.start_verified_install(ctx);
            }
            Some(Choice::RetryLatest) => {
                // Retrying discovery grants no consent to install the retained package.
                self.check_update();
                ctx.request_repaint();
            }
            Some(Choice::Cached) => {
                if self.can_install_update() && self.update.install_cached() {
                    crate::update::log_line("升级程序已启动，正在保存历史并退出");
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            Some(Choice::Later) => {
                if let Some(UpdatePrompt::Restart { defer_error, .. }) = &mut self.update_prompt {
                    if let Err(error) = self.update.defer_install() {
                        *defer_error = Some(error);
                        return;
                    }
                }
                self.update_prompt = None;
            }
            Some(Choice::Manual) => match crate::update::open_url(self.update.release_page()) {
                Ok(()) => self.update_prompt = None,
                Err(error) => {
                    if let Some(UpdatePrompt::Download { browser_error, .. }) =
                        &mut self.update_prompt
                    {
                        *browser_error = Some(error);
                    }
                }
            },
            Some(Choice::Resume) => {
                self.update_prompt = None;
                self.update.resume_download();
            }
            None => {}
        }
    }
}

fn history_result(lang: Lang, result: &UpdateCheckResult, checking: bool) -> String {
    match result {
        UpdateCheckResult::Unknown => lang.t("update.history_unknown").to_owned(),
        UpdateCheckResult::Pending if checking => lang.t("ui.checking").to_owned(),
        UpdateCheckResult::Pending => lang.t("update.history_interrupted").to_owned(),
        UpdateCheckResult::Latest => lang.t("update.history_latest").to_owned(),
        UpdateCheckResult::Available(version) => {
            lang.format("update.history_available", &[("version", version)])
        }
        UpdateCheckResult::Failed(error) => lang.format("update.check_error", &[("error", error)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_history_distinguishes_unrecorded_and_interrupted_results() {
        for lang in [Lang::EN, Lang::ZH_CN] {
            for (result, active, key) in [
                (UpdateCheckResult::Unknown, false, "update.history_unknown"),
                (
                    UpdateCheckResult::Pending,
                    false,
                    "update.history_interrupted",
                ),
                (UpdateCheckResult::Pending, true, "ui.checking"),
                (UpdateCheckResult::Latest, false, "update.history_latest"),
            ] {
                assert_eq!(history_result(lang, &result, active), lang.t(key));
            }
            assert!(
                history_result(lang, &UpdateCheckResult::Available("1.2.0".into()), false)
                    .contains("1.2.0")
            );
            assert!(
                history_result(lang, &UpdateCheckResult::Failed("offline".into()), false)
                    .contains("offline")
            );
        }
    }

    pub(super) fn label_position(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
        match shape {
            egui::Shape::Text(text) if text.galley.job.text == label => {
                Some(text.pos + text.galley.size() / 2.0)
            }
            egui::Shape::Vec(shapes) => {
                shapes.iter().find_map(|shape| label_position(shape, label))
            }
            _ => None,
        }
    }

    #[test]
    fn only_explicit_enabled_update_choices_activate() {
        let restart = UpdatePrompt::restart("2.1.0".to_owned());
        let failure = UpdatePrompt::Download {
            error: "offline".into(),
            browser_error: None,
        };
        let fallback = PromptState {
            cached_available: true,
            ..PromptState::ready(true)
        };
        for (prompt, label, state, expected) in [
            (
                &restart,
                "update.restart_now",
                PromptState::ready(true),
                Some(Choice::Restart),
            ),
            (
                &restart,
                "update.next_launch",
                PromptState::ready(true),
                Some(Choice::Later),
            ),
            (
                &restart,
                "update.restart_now",
                PromptState::ready(false),
                None,
            ),
            (
                &failure,
                "update.manual",
                PromptState::ready(false),
                Some(Choice::Manual),
            ),
            (
                &failure,
                "update.resume",
                PromptState::ready(true),
                Some(Choice::Resume),
            ),
            (
                &failure,
                "update.later",
                PromptState::ready(false),
                Some(Choice::Later),
            ),
            (
                &restart,
                "update.retry_latest",
                fallback,
                Some(Choice::RetryLatest),
            ),
            (
                &restart,
                "update.install_cached",
                fallback,
                Some(Choice::Cached),
            ),
            (
                &restart,
                "update.retry_latest",
                PromptState {
                    can_install: false,
                    ..fallback
                },
                Some(Choice::RetryLatest),
            ),
            (
                &restart,
                "update.install_cached",
                PromptState {
                    can_install: false,
                    ..fallback
                },
                None,
            ),
            (
                &restart,
                "update.retry_latest",
                PromptState {
                    checking: true,
                    ..fallback
                },
                None,
            ),
        ] {
            let ctx = egui::Context::default();
            theme::install_cjk(&ctx);
            let palette = theme::palette(true);
            let mut button = None;
            for frame in 0..8 {
                let events = match frame {
                    2 => vec![egui::Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    3 | 4 | 6 | 7 => {
                        let pos = if frame < 5 {
                            egui::pos2(4.0, 4.0)
                        } else {
                            button.expect("visible choice")
                        };
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed: frame == 3 || frame == 6,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ]
                    }
                    _ => Vec::new(),
                };
                let mut choice = None;
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            Vec2::new(408.0, 482.0),
                        )),
                        time: Some(frame as f64 / 60.0),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        choice = prompt.show(ctx, &palette, Lang::EN, state);
                    },
                );
                button = output
                    .shapes
                    .iter()
                    .find_map(|shape| label_position(&shape.shape, Lang::EN.t(label)));
                assert_eq!(
                    choice.as_ref(),
                    if frame == 7 { expected.as_ref() } else { None },
                    "{label}, frame {frame}"
                );
            }
        }
    }
}
