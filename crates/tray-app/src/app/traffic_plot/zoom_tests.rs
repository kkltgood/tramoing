use super::*;
use egui::{Event, MouseWheelUnit, Pos2, RawInput};

const FROM: i64 = 1_800_000_000;
const MINUTES: usize = 1440;

struct Chart {
    ctx: egui::Context,
    viewport: Viewport,
    points: Vec<Option<(u64, u64)>>,
    scroll: f32,
}

impl Chart {
    fn new() -> Self {
        let mut points = vec![None; MINUTES];
        for (index, rx) in [(0, 100), (300, 1024), (1000, 512), (MINUTES - 1, 200)] {
            points[index] = Some((rx, 1));
        }
        Self {
            ctx: egui::Context::default(),
            viewport: Viewport::default(),
            points,
            scroll: 0.0,
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        let p = crate::theme::palette(false);
        let lines = Line::directions(Lang::EN, &p, &self.points);
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(360.0, 245.0))),
            events,
            ..Default::default()
        };
        self.viewport.capture_input(&self.ctx, &mut input);
        self.ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let panel = crate::app::settings_scroll_area(220.0, None).show(ui, |ui| {
                    show(
                        ui,
                        &p,
                        Lang::EN,
                        FROM,
                        UsageRange::Hours24,
                        &lines,
                        &mut self.viewport,
                    );
                    // Settings below the chart give an unconsumed wheel gesture room to scroll.
                    ui.add_space(500.0);
                });
                self.scroll = panel.state.offset.y;
            });
        })
    }

    fn span(&self) -> f64 {
        let window = self.viewport.window(FROM);
        window.end - window.start
    }

    fn click(&mut self, at: Pos2) {
        self.frame(vec![Event::PointerMoved(at)]);
        self.frame(vec![button(at, true)]);
        self.frame(vec![button(at, false)]);
    }

    fn full(&mut self) -> (egui::FullOutput, Vec<Pos2>) {
        self.frame(vec![]);
        let full = self.frame(vec![]);
        let color = crate::theme::palette(false).download;
        let markers: Vec<_> = full
            .shapes
            .iter()
            .filter_map(|item| match &item.shape {
                Shape::Circle(marker) if marker.fill == color => Some(marker.center),
                _ => None,
            })
            .collect();
        assert_eq!(markers.len(), 4);
        (full, markers)
    }
}

fn label(output: &egui::FullOutput, value: &str) -> Option<Pos2> {
    output.shapes.iter().find_map(|item| match &item.shape {
        Shape::Text(text) if text.galley.job.text == value => {
            Some(text.visual_bounding_rect().center())
        }
        _ => None,
    })
}

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

fn wheel(unit: MouseWheelUnit, y: f32) -> Event {
    Event::MouseWheel {
        unit,
        delta: egui::vec2(0.0, y),
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn wheel_and_native_pinch_preserve_the_minute_at_each_pointer_position() {
    let mut chart = Chart::new();
    let (full, markers) = chart.full();
    assert!(label(&full, "+").is_none());
    assert!(label(&full, "−").is_none());
    for (index, pointer) in [(300, markers[1]), (1000, markers[2])] {
        chart.frame(vec![
            Event::PointerMoved(pointer),
            wheel(MouseWheelUnit::Line, 1.0),
        ]);
        let span = chart.span();
        assert!(span < MINUTES as f64);
        chart.frame(vec![Event::Zoom(2.0)]);
        assert!((chart.span() * 2.0 - span).abs() < 0.001);
        // egui-winit emits standalone Zoom events for a macOS pinch; the
        // previous pointer and minute must survive even without a PointerMoved.
        let hovered = chart.frame(vec![]);
        let minute = local_interval(FROM + index * USAGE_MINUTE_SECS, USAGE_MINUTE_SECS).unwrap();
        assert!(label(&hovered, &minute).is_some());
        assert_eq!(chart.ctx.zoom_factor(), 1.0);
        assert_eq!(chart.scroll, 0.0);
        chart.frame(vec![Event::Zoom(0.5)]);
        assert!((chart.span() - span).abs() < 0.001);
        chart.frame(vec![wheel(MouseWheelUnit::Line, -1.0)]);
        assert!((chart.span() - MINUTES as f64).abs() < 0.01);
    }
}

#[test]
fn touchpad_scroll_zooms_smoothly_inside_the_plot_and_scrolls_settings_outside() {
    let mut chart = Chart::new();
    let (_, markers) = chart.full();
    let focus = markers[2];
    chart.frame(vec![Event::PointerMoved(focus)]);
    // Sub-point deltas from a precision trackpad must affect the chart,
    // without rounding each event away or leaking momentum to the settings.
    for _ in 0..8 {
        let before = chart.span();
        chart.frame(vec![wheel(MouseWheelUnit::Point, 0.4)]);
        assert!(chart.span() < before);
    }
    assert!(chart.span() > MINUTES as f64 * 0.9);
    for _ in 0..8 {
        chart.frame(vec![wheel(MouseWheelUnit::Point, -0.4)]);
    }
    assert!((chart.span() - MINUTES as f64).abs() < 0.01);
    let outside = egui::pos2(focus.x, 185.0);
    chart.frame(vec![wheel(MouseWheelUnit::Line, 1.0)]);
    chart.frame(vec![
        wheel(MouseWheelUnit::Line, -1.0),
        Event::PointerMoved(outside),
    ]);
    for _ in 0..12 {
        chart.frame(vec![]);
    }
    assert_eq!(
        chart.scroll, 0.0,
        "no smoothed wheel tail after leaving the chart"
    );

    chart.frame(vec![
        Event::PointerMoved(outside),
        wheel(MouseWheelUnit::Point, -42.0),
    ]);
    chart.frame(vec![]);
    assert!(
        chart.scroll > 0.0,
        "scroll over the settings below the plot"
    );
    assert!((chart.span() - MINUTES as f64).abs() < 0.01);
}

#[test]
fn zoom_limits_fit_and_drag_work_after_zooming_at_an_old_peak() {
    let mut chart = Chart::new();
    let (_, markers) = chart.full();
    let focus = markers[1];
    chart.click(focus);
    chart.click(focus);
    assert!(chart.span() < MINUTES as f64);
    for _ in 0..12 {
        chart.frame(vec![Event::Zoom(2.0)]);
    }
    assert!((chart.span() - 5.0).abs() < 0.001);
    let before = chart.viewport.window(FROM);
    let end = focus + egui::vec2(65.0, 10.0);
    chart.frame(vec![Event::PointerMoved(focus), button(focus, true)]);
    chart.frame(vec![Event::PointerMoved(end)]);
    chart.frame(vec![button(end, false)]);
    let after = chart.viewport.window(FROM);
    assert!(after.start < before.start && after.end < before.end);
    assert!((chart.span() - 5.0).abs() < 0.001);
    let reset = label(&chart.frame(vec![]), Lang::EN.t("traffic.zoom_reset")).unwrap();
    chart.click(reset);
    assert_eq!(chart.viewport.window(FROM), 0.0..MINUTES as f64);
    chart.frame(vec![
        Event::PointerMoved(focus),
        wheel(MouseWheelUnit::Line, -3.0),
    ]);
    assert_eq!(chart.viewport.window(FROM), 0.0..MINUTES as f64);
    assert_eq!(chart.scroll, 0.0);
}
