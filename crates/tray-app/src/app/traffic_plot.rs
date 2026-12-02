use eframe::egui::{self, Align2, Color32, FontId, Rect, Shape, Stroke};
use tm_core::format_bytes;

use crate::engine::{UsageRange, USAGE_MINUTE_SECS};
use crate::settings::local_time;
use crate::theme::{Lang, Palette};

mod curve;
mod viewport;
pub(super) use viewport::Viewport;

pub(super) const PLOT_HEIGHT: f32 = 112.0;
pub(super) const ZOOM_BAR_HEIGHT: f32 = 24.0;

#[derive(Clone, Copy, PartialEq)]
enum Traffic {
    Download,
    Upload,
    Total,
}

impl Traffic {
    fn bytes(self, (rx, tx): (u64, u64)) -> u64 {
        match self {
            Self::Download => rx,
            Self::Upload => tx,
            Self::Total => rx.saturating_add(tx),
        }
    }
}

pub(super) struct Line<'a> {
    label: &'a str,
    color: Color32,
    traffic: Traffic,
    buckets: &'a [Option<(u64, u64)>],
}

impl<'a> Line<'a> {
    pub(super) fn directions(
        lang: Lang,
        p: &Palette,
        buckets: &'a [Option<(u64, u64)>],
    ) -> [Self; 2] {
        [
            ("network.download", p.download, Traffic::Download),
            ("network.upload", p.upload, Traffic::Upload),
        ]
        .map(|(key, color, traffic)| Self {
            label: lang.t(key),
            color,
            traffic,
            buckets,
        })
    }

    pub(super) fn app(label: &'a str, color: Color32, buckets: &'a [Option<(u64, u64)>]) -> Self {
        Self {
            label,
            color,
            traffic: Traffic::Total,
            buckets,
        }
    }
}

pub(super) fn app_color(index: usize, dark: bool) -> Color32 {
    // Space successive selections by the golden angle around the color wheel.
    let hue = (0.58 + index as f64 * 0.381_966_011).fract() as f32;
    let (saturation, value) = if dark { (0.83, 0.98) } else { (0.95, 0.25) };
    egui::ecolor::Hsva::new(hue, saturation, value, 1.0).into()
}

pub(super) fn show(
    ui: &mut egui::Ui,
    p: &Palette,
    lang: Lang,
    from: i64,
    range: UsageRange,
    lines: &[Line<'_>],
    viewport: &mut Viewport,
) {
    viewport.toolbar(ui, p, lang, range);
    let zoomed = viewport.zoomed();
    let sense = if zoomed {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::click()
    };
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), PLOT_HEIGHT), sense);
    if lines.is_empty() || !ui.is_rect_visible(rect) {
        return;
    }
    viewport.pan(from, &response);
    let visible = viewport.bounds(from);
    let window = viewport.window(from);
    let span = window.end - window.start;
    let peak = lines
        .iter()
        .flat_map(|line| {
            line.buckets[visible.clone()]
                .iter()
                .flatten()
                .map(move |point| line.traffic.bytes(*point))
        })
        .max()
        .unwrap_or(0);
    let ceiling = axis_ceiling(peak);
    let painter = ui.painter();
    let font = FontId::proportional(10.0);
    let labels = [ceiling, ceiling / 2, 0]
        .map(|value| painter.layout_no_wrap(format_bytes(value), font.clone(), p.unit));
    let gutter = labels
        .iter()
        .map(|label| label.size().x)
        // Reserve room for normal byte labels so a new y scale leaves the time axis in place.
        .fold(
            painter
                .layout_no_wrap("1023.99 GB".into(), font.clone(), p.unit)
                .size()
                .x,
            f32::max,
        )
        + 7.0;
    let plot = Rect::from_min_max(
        rect.min + egui::vec2(gutter, 8.0),
        rect.max - egui::vec2(3.0, 19.0),
    );
    if !plot.is_positive() {
        return;
    }
    viewport.record_plot(ui.ctx(), &response, from, plot);
    if response.drag_started_by(egui::PointerButton::Primary) {
        viewport.start_drag(from, plot.width());
        viewport.pan(from, &response);
        ui.ctx().request_repaint();
    }
    if response.double_clicked_by(egui::PointerButton::Primary) {
        if let Some(pos) = response
            .interact_pointer_pos()
            .filter(|pos| plot.contains(*pos))
        {
            viewport.zoom_in(from, (pos.x - plot.left()) / plot.width());
            ui.ctx().request_repaint();
        }
    }
    let response = if zoomed {
        let cursor = if response.dragged() {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        };
        response.on_hover_and_drag_cursor(cursor)
    } else {
        response
    };
    for (label, y) in labels
        .into_iter()
        .zip([plot.top(), plot.center().y, plot.bottom()])
    {
        let pos = egui::pos2(plot.left() - 7.0 - label.size().x, y - label.size().y / 2.0);
        painter.galley(pos, label, p.unit);
        painter.hline(plot.x_range(), y, Stroke::new(0.8_f32, p.border));
    }
    let minutes = range.hours() * 60;
    for (fraction, align) in [
        (0.0, Align2::LEFT_TOP),
        (0.5, Align2::CENTER_TOP),
        (1.0, Align2::RIGHT_TOP),
    ] {
        let minute = (window.start + fraction * span).floor() as i64;
        let minutes_ago = minutes - minute;
        let label = if zoomed {
            let Some(time) = local_time(from + minute * USAGE_MINUTE_SECS) else {
                continue;
            };
            format!("{:02}:{:02}", time.tm_hour, time.tm_min)
        } else {
            match minutes_ago {
                0 => lang.t("traffic.now").into(),
                1..60 => lang.format(
                    "traffic.minutes_ago",
                    &[("minutes", &minutes_ago.to_string())],
                ),
                _ => lang.format(
                    "traffic.hours_ago",
                    &[("hours", &(minutes_ago / 60).to_string())],
                ),
            }
        };
        let x = egui::lerp(plot.x_range(), fraction as f32);
        painter.text(
            egui::pos2(x, plot.bottom() + 5.0),
            align,
            label,
            font.clone(),
            p.unit,
        );
    }

    // 每个点在对应时段的中点，空白段仍然占用实际经过的时间。
    let position = |index: usize, bytes: u64| {
        egui::pos2(
            egui::lerp(
                plot.x_range(),
                ((index as f64 + 0.5 - window.start) / span) as f32,
            ),
            plot.bottom() - plot.height() * (bytes as f64 / ceiling as f64) as f32,
        )
    };
    // Fractional edge minutes can extend beyond the visible window.
    let curve_painter =
        painter.with_clip_rect(Rect::from_x_y_ranges(plot.x_range(), rect.y_range()));
    for line in lines {
        let mut offset = visible.start;
        let dashed = line.traffic == Traffic::Upload;
        let stroke = Stroke::new(if dashed { 1.6_f32 } else { 2.0_f32 }, line.color);
        for run in
            line.buckets[visible.clone()].chunk_by(|left, right| left.is_some() == right.is_some())
        {
            if let Some(first) = run[0] {
                if run.len() == 1 {
                    let point = position(offset, line.traffic.bytes(first));
                    curve_painter.circle_filled(point, if dashed { 1.9 } else { 2.6 }, line.color);
                } else {
                    let samples = run
                        .iter()
                        .flatten()
                        .enumerate()
                        .map(|(i, &pair)| position(offset + i, line.traffic.bytes(pair)))
                        .collect();
                    let path = curve::smooth_path(samples, painter.ctx().pixels_per_point());
                    if dashed {
                        curve_painter.extend(Shape::dashed_line(&path, stroke, 4.5, 2.5));
                    } else {
                        curve_painter.add(Shape::line(path, stroke));
                    }
                }
            }
            offset += run.len();
        }
    }

    let Some(pointer) = response
        .hover_pos()
        .filter(|pos| !response.dragged() && plot.contains(*pos))
    else {
        return;
    };
    let fraction = f64::from((pointer.x - plot.left()) / plot.width());
    let index = ((window.start + fraction * span) as usize).min(visible.end - 1);
    painter.vline(
        position(index, 0).x.clamp(plot.left(), plot.right()),
        plot.y_range(),
        Stroke::new(1.0_f32, p.subtext),
    );
    let mut values = Vec::new();
    for line in lines {
        if let Some(pair) = line.buckets[index] {
            let bytes = line.traffic.bytes(pair);
            let point = position(index, bytes);
            let radius = if line.traffic == Traffic::Upload {
                2.3
            } else {
                3.4
            };
            curve_painter.circle_filled(point, radius, line.color);
            values.push((line, bytes, (point.y - pointer.y).abs()));
        }
    }
    let start = from + index as i64 * USAGE_MINUTE_SECS;
    let mut labels = Vec::new();
    if let Some(interval) = local_interval(start, USAGE_MINUTE_SECS) {
        labels.push((interval, p.text));
    }
    let readout_font = FontId::proportional(11.0);
    if values.is_empty() {
        labels.push((lang.t("traffic.no_records").into(), p.subtext));
    } else {
        // When the selection is large, give priority to the lines closest to the pointer.
        let row_height = painter
            .fonts_mut(|fonts| fonts.row_height(&readout_font))
            .ceil();
        let rows = ((plot.height() - 8.0) / row_height) as usize;
        let available = rows.saturating_sub(labels.len());
        let mut omitted = 0;
        if values.len() > available {
            let limit = available.saturating_sub(1).max(1);
            omitted = values.len() - limit;
            values.sort_by(|a, b| a.2.total_cmp(&b.2));
            values.truncate(limit);
        }
        for (line, bytes, _) in values {
            let amount = format_bytes(bytes);
            let label = if line.traffic == Traffic::Total {
                // Keep the amount visible even if a long app name is elided.
                format!("{amount}  {}", line.label)
            } else {
                format!("{}  {amount}", line.label)
            };
            labels.push((label, line.color));
        }
        if omitted > 0 {
            labels.push((format!("+{omitted}"), p.subtext));
        }
    }
    // Keep the readout inside the plot, opposite the pointer. Painting it in
    // the same widget lets the cursor scrub continuously in the narrow popup.
    let lines: Vec<_> = labels
        .into_iter()
        .map(|(text, color)| {
            let mut job = egui::text::LayoutJob::simple(
                text,
                readout_font.clone(),
                color,
                (plot.width() - 14.0).max(1.0),
            );
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            painter.layout_job(job)
        })
        .collect();
    let width = lines.iter().map(|line| line.size().x).fold(0.0, f32::max) + 14.0;
    let height = lines.iter().map(|line| line.size().y).sum::<f32>() + 8.0;
    let left = if pointer.x < plot.center().x {
        plot.right() - width
    } else {
        plot.left()
    };
    let readout = Rect::from_min_size(
        egui::pos2(left.max(rect.left()), plot.top()),
        egui::vec2(width, height),
    );
    painter.rect_filled(readout, 5.0, p.surface);
    painter.rect_stroke(
        readout,
        5.0,
        Stroke::new(1.0_f32, p.border),
        egui::StrokeKind::Inside,
    );
    let mut pos = readout.min + egui::vec2(7.0, 4.0);
    for line in lines {
        let line_height = line.size().y;
        painter.galley(pos, line, p.text);
        pos.y += line_height;
    }
}

// Round up on a binary scale so ticks near whole KB/MB values stay readable.
fn axis_ceiling(peak: u64) -> u64 {
    let peak = peak.max(2);
    let step = ((1u64 << peak.ilog2()) / 4).max(2);
    peak.div_ceil(step).saturating_mul(step)
}

fn local_interval(start: i64, bucket_secs: i64) -> Option<String> {
    let end = local_time(start.checked_add(bucket_secs)?)?;
    let start = local_time(start)?;
    let start_label = format!(
        "{:02}-{:02} {:02}:{:02}",
        start.tm_mon + 1,
        start.tm_mday,
        start.tm_hour,
        start.tm_min
    );
    let mut end_label = String::new();
    if (start.tm_year, start.tm_yday) != (end.tm_year, end.tm_yday) {
        end_label = format!("{:02}-{:02} ", end.tm_mon + 1, end.tm_mday);
    }
    Some(format!(
        "{start_label} – {end_label}{:02}:{:02}",
        end.tm_hour, end.tm_min
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_inspects_the_interval_under_the_pointer_including_gaps() {
        for (range, left_tick, center_tick) in [
            (UsageRange::Hour1, "1h ago", "30m ago"),
            (UsageRange::Hours6, "6h ago", "3h ago"),
            (UsageRange::Hours12, "12h ago", "6h ago"),
            (UsageRange::Hours24, "24h ago", "12h ago"),
        ] {
            inspect_range(range, left_tick, center_tick);
        }
    }

    fn inspect_range(range: UsageRange, left_tick: &str, center_tick: &str) {
        let ctx = egui::Context::default();
        let p = crate::theme::palette(false);
        let from = 1_800_000_000;
        let bucket_secs = USAGE_MINUTE_SECS;
        let duration = range.hours() * 3600;
        let mut buckets = vec![None; (duration / bucket_secs) as usize];
        buckets[0] = Some((13, 5));
        *buckets.last_mut().unwrap() = Some((0, 0));
        let lines = Line::directions(Lang::EN, &p, &buckets);
        let draw = |pointer| frame(&ctx, &p, from, range, &lines, pointer);
        let output = draw(None);
        for label in [left_tick, center_tick, "Now"] {
            assert!(
                output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, Shape::Text(text) if text.galley.job.text == label)
                }),
                "missing axis tick {label}"
            );
        }
        let mut markers = output.shapes.iter().filter_map(|shape| match &shape.shape {
            Shape::Circle(circle) if circle.fill == p.download => Some(circle.center),
            _ => None,
        });
        let first = markers.next().unwrap();
        let last = markers.next().unwrap();
        assert!(markers.next().is_none());
        assert!(
            last.x - first.x > 250.0,
            "keep the full time range between isolated records"
        );
        let gap = first.lerp(last, 0.5);
        for (position, expected) in [
            (
                first,
                vec![
                    local_interval(from, bucket_secs).unwrap(),
                    "Download  13 B".into(),
                    "Upload  5 B".into(),
                ],
            ),
            (gap, vec![Lang::EN.t("traffic.no_records").into()]),
            (
                last,
                vec![
                    local_interval(from + duration - bucket_secs, bucket_secs).unwrap(),
                    "Download  0 B".into(),
                ],
            ),
        ] {
            draw(Some(position));
            let output = draw(Some(position));
            for label in expected {
                assert!(
                    output.shapes.iter().any(|shape| {
                        matches!(&shape.shape, Shape::Text(text) if text.galley.job.text == label)
                    }),
                    "missing tooltip label {label}"
                );
            }
        }
    }

    fn frame(
        ctx: &egui::Context,
        p: &Palette,
        from: i64,
        range: UsageRange,
        lines: &[Line<'_>],
        pointer: Option<egui::Pos2>,
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(350.0, 220.0),
            )),
            events: pointer.into_iter().map(egui::Event::PointerMoved).collect(),
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show(
                    ui,
                    p,
                    Lang::EN,
                    from,
                    range,
                    lines,
                    &mut Viewport::default(),
                )
            });
        })
    }

    #[test]
    fn app_curves_and_hover_show_independent_minute_totals() {
        let ctx = egui::Context::default();
        let p = crate::theme::palette(false);
        let from = 1_800_000_000;
        let mut a = vec![None; 60];
        let mut b = a.clone();
        a[15] = Some((40, 4));
        a[16] = Some((10, 1));
        b[15] = Some((3, 2));
        b[16] = Some((15, 20));
        let a_color = app_color(0, p.dark);
        let b_color = app_color(1, p.dark);
        assert_ne!(a_color, b_color);
        let lines = [
            Line::app("Mail", a_color, &a),
            Line::app("Sync", b_color, &b),
        ];
        let draw = |pointer| frame(&ctx, &p, from, UsageRange::Hour1, &lines, pointer);
        let output = draw(None);
        let path = |color| {
            output
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    Shape::Path(path)
                        if path.stroke.color == egui::epaint::ColorMode::Solid(color) =>
                    {
                        Some(&path.points)
                    }
                    _ => None,
                })
                .unwrap()
        };
        let mail = path(a_color);
        let sync = path(b_color);
        assert_eq!(mail.len(), 2);
        assert_eq!(sync.len(), 2);
        assert_eq!(mail[0].x, sync[0].x);
        assert!(mail[0].y < sync[0].y && mail[1].y > sync[1].y);
        let pointer = Some(mail[0]);
        draw(pointer);
        let inspected = draw(pointer);
        for expected in ["44 B  Mail", "5 B  Sync"] {
            assert!(
                inspected.shapes.iter().any(|item| {
                    matches!(&item.shape, Shape::Text(text) if text.galley.job.text == expected)
                }),
                "missing app readout {expected}"
            );
        }
    }

    #[test]
    fn crowded_app_readout_fits_and_includes_the_nearest_curve() {
        let ctx = egui::Context::default();
        let p = crate::theme::palette(true);
        let series: Vec<_> = (0..24)
            .map(|index| {
                let mut points = vec![None; 60];
                points[10] = Some((index * 9, index));
                (format!("App {index}"), points)
            })
            .collect();
        let lines: Vec<_> = series
            .iter()
            .enumerate()
            .map(|(index, (name, points))| Line::app(name, app_color(index, p.dark), points))
            .collect();
        let draw = |pointer| frame(&ctx, &p, 1_800_000_000, UsageRange::Hour1, &lines, pointer);
        let output = draw(None);
        let pointer = output
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                Shape::Circle(circle) if circle.fill == lines[23].color => Some(circle.center),
                _ => None,
            })
            .unwrap();
        draw(Some(pointer));
        let inspected = draw(Some(pointer));
        let time_axis = inspected
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                Shape::Text(text) if text.galley.job.text == "Now" => Some(text.pos.y),
                _ => None,
            })
            .unwrap();
        let labels: Vec<_> = inspected
            .shapes
            .iter()
            .filter_map(|item| match &item.shape {
                Shape::Text(text) => Some(text),
                _ => None,
            })
            .collect();
        assert!(labels
            .iter()
            .any(|text| text.galley.job.text == "230 B  App 23"));
        let more = labels
            .iter()
            .find(|text| {
                text.galley
                    .job
                    .text
                    .strip_prefix('+')
                    .is_some_and(|n| n.parse::<usize>().is_ok())
            })
            .unwrap();
        assert!(more.visual_bounding_rect().bottom() < time_axis);
    }
}

#[cfg(test)]
mod zoom_tests;
