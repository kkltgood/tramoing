use super::{egui, Lang, Palette, UsageRange, USAGE_MINUTE_SECS, ZOOM_BAR_HEIGHT};
use std::ops::Range;

const MIN_MINUTES: f64 = 5.0;

#[derive(Clone, Copy)]
struct PlotHit {
    plot: egui::Rect,
    visible: egui::Rect,
    layer: egui::LayerId,
    viewport: egui::ViewportId,
    frame: u64,
    from: i64,
}

#[derive(Default)]
pub(in crate::app) struct Viewport {
    range: UsageRange,
    minutes: Option<f64>,
    // Store absolute time when inspecting older history. At the live edge,
    // the visible window follows newly recorded minutes instead.
    start_time: Option<f64>,
    drag_origin: Option<(f64, f64)>,
    plot_hit: Option<PlotHit>,
    pub(super) cache: super::cache::PlotCache,
}

impl Viewport {
    fn total(&self) -> f64 {
        (self.range.hours() * 60) as f64
    }

    pub(super) fn window(&self, from: i64) -> Range<f64> {
        let total = self.total();
        let span = self.minutes.unwrap_or(total);
        let latest = total - span;
        let start = self
            .start_time
            .map_or(latest, |ts| (ts - from as f64) / USAGE_MINUTE_SECS as f64)
            .clamp(0.0, latest);
        start..(start + span).min(total)
    }

    pub(super) fn bounds(&self, from: i64) -> Range<usize> {
        let window = self.window(from);
        window.start.floor() as usize..window.end.ceil() as usize
    }

    fn set_start(&mut self, from: i64, first: f64) {
        let latest = self.total() - self.minutes.unwrap_or(self.total());
        let first = first.clamp(0.0, latest);
        self.start_time =
            (first < latest).then_some(from as f64 + first * USAGE_MINUTE_SECS as f64);
    }

    fn zoom(&mut self, from: i64, factor: f64, anchor: f64) {
        let old = self.window(from);
        let span = self.minutes.unwrap_or(self.total());
        let next = (span / factor).clamp(MIN_MINUTES, self.total());
        if span == next {
            return;
        }
        self.minutes = (next < self.total()).then_some(next);
        self.drag_origin = None;
        self.set_start(from, old.start + anchor * (span - next));
    }

    pub(super) fn record_plot(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        from: i64,
        plot: egui::Rect,
    ) {
        if !response.enabled() {
            self.plot_hit = None;
            return;
        }
        let transform = ctx
            .layer_transform_to_global(response.layer_id)
            .unwrap_or_default();
        self.plot_hit = Some(PlotHit {
            plot: transform * plot,
            visible: transform * plot.intersect(response.interact_rect),
            layer: response.layer_id,
            viewport: ctx.viewport_id(),
            frame: ctx.cumulative_frame_nr(),
            from,
        });
    }

    // Route before egui distributes wheel detents over subsequent input frames.
    // This keeps a chart gesture out of the enclosing settings scroll area.
    pub(in crate::app) fn capture_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let Some(hit) = self.plot_hit else { return };
        if raw.viewport_id != hit.viewport
            || ctx.cumulative_frame_nr_for(hit.viewport) != hit.frame + 1
        {
            return;
        }
        let mut pointer = ctx.input_for(hit.viewport, |input| input.pointer.hover_pos());
        raw.events.retain(|event| {
            let factor = match *event {
                egui::Event::PointerMoved(pos) | egui::Event::PointerButton { pos, .. } => {
                    pointer = Some(pos);
                    return true;
                }
                egui::Event::PointerGone | egui::Event::WindowFocused(false) => {
                    pointer = None;
                    return true;
                }
                egui::Event::Zoom(factor) if factor.is_finite() && factor > 0.0 => {
                    f64::from(factor)
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if modifiers.is_none()
                    && delta.y.is_finite()
                    && delta.y != 0.0
                    && delta.y.abs() >= delta.x.abs() =>
                {
                    let sensitivity = match unit {
                        egui::MouseWheelUnit::Line => 1.2_f64.ln(),
                        egui::MouseWheelUnit::Point => 0.008,
                        egui::MouseWheelUnit::Page => std::f64::consts::LN_2,
                    };
                    (f64::from(delta.y) * sensitivity).exp()
                }
                _ => return true,
            };
            let Some(pos) = pointer
                .filter(|p| hit.visible.contains(*p) && ctx.layer_id_at(*p) == Some(hit.layer))
            else {
                return true;
            };
            self.zoom(
                hit.from,
                factor,
                f64::from((pos.x - hit.plot.left()) / hit.plot.width()),
            );
            false
        });
    }

    pub(super) fn zoom_in(&mut self, from: i64, anchor: f32) {
        self.zoom(from, 2.0, f64::from(anchor));
    }

    pub(super) fn toolbar(
        &mut self,
        ui: &mut egui::Ui,
        p: &Palette,
        lang: Lang,
        range: UsageRange,
    ) {
        if self.range != range {
            *self = Self {
                range,
                ..Default::default()
            };
        }
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), ZOOM_BAR_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let reset = egui::Button::new(
                    egui::RichText::new(lang.t("traffic.zoom_reset"))
                        .size(12.0)
                        .color(p.text),
                )
                .min_size(egui::vec2(26.0, ZOOM_BAR_HEIGHT))
                .fill(p.chip)
                .stroke(egui::Stroke::new(1.0_f32, p.border))
                .corner_radius(6);
                if ui.add_enabled(self.zoomed(), reset).clicked() {
                    *self = Self {
                        range,
                        ..Default::default()
                    };
                }
                let hint = match (self.zoomed(), cfg!(target_os = "macos")) {
                    (true, true) => "traffic.pan_hint_macos",
                    (false, true) => "traffic.zoom_hint_macos",
                    (true, false) => "traffic.pan_hint",
                    (false, false) => "traffic.zoom_hint",
                };
                ui.label(
                    egui::RichText::new(lang.t(hint))
                        .size(11.0)
                        .color(p.subtext),
                );
            },
        );
    }

    pub(super) fn zoomed(&self) -> bool {
        self.minutes.is_some()
    }

    pub(super) fn pan(&mut self, from: i64, response: &egui::Response) {
        if !response.dragged_by(egui::PointerButton::Primary) {
            self.drag_origin = None;
            return;
        }
        if let (Some((start, minutes_per_point)), Some(delta)) =
            (self.drag_origin, response.total_drag_delta())
        {
            self.set_start(
                from,
                (start - from as f64) / USAGE_MINUTE_SECS as f64
                    - f64::from(delta.x) * minutes_per_point,
            );
        }
    }

    pub(super) fn start_drag(&mut self, from: i64, width: f32) {
        let window = self.window(from);
        self.drag_origin = Some((
            from as f64 + window.start * USAGE_MINUTE_SECS as f64,
            (window.end - window.start) / f64::from(width),
        ));
    }
}
