use super::{
    axis_ceiling, curve, point_position, Color32, Line, Rect, Shape, Stroke, Traffic, UsageRange,
};
use std::ops::Range;

/// One rendered chart per viewport. Replacing the selection, range or geometry
/// replaces the old entry, so zooming/panning cannot grow a history of paths.
#[derive(Default)]
pub(super) struct PlotCache {
    data: Option<Data>,
    geometry: Option<Geometry>,
    shapes: Vec<Shape>,
    #[cfg(test)]
    builds: usize,
}

struct Data {
    from: i64,
    range: UsageRange,
    visible: Range<usize>,
    lines: Vec<CachedLine>,
    ceiling: u64,
}

struct CachedLine {
    color: Color32,
    traffic: Traffic,
    buckets: Vec<Option<(u64, u64)>>,
}

#[derive(PartialEq)]
struct Geometry {
    plot: Rect,
    window: Range<f64>,
    pixels_per_point: f32,
}

impl PlotCache {
    pub(super) fn ceiling(
        &mut self,
        from: i64,
        range: UsageRange,
        visible: Range<usize>,
        lines: &[Line<'_>],
    ) -> u64 {
        // Compare actual bucket contents: the producer may replace the Arc or
        // revise values within the same minute, and neither changes a time key.
        let unchanged = self.data.as_ref().is_some_and(|data| {
            data.from == from
                && data.range == range
                && data.visible == visible
                && data.lines.len() == lines.len()
                && data.lines.iter().zip(lines).all(|(cached, line)| {
                    cached.color == line.color
                        && cached.traffic == line.traffic
                        && cached.buckets == line.buckets[visible.clone()]
                })
        });
        if !unchanged {
            let peak = lines
                .iter()
                .flat_map(|line| {
                    line.buckets[visible.clone()]
                        .iter()
                        .flatten()
                        .map(move |&pair| line.traffic.bytes(pair))
                })
                .max()
                .unwrap_or(0);
            self.data = Some(Data {
                from,
                range,
                visible: visible.clone(),
                lines: lines
                    .iter()
                    .map(|line| CachedLine {
                        color: line.color,
                        traffic: line.traffic,
                        buckets: line.buckets[visible.clone()].to_vec(),
                    })
                    .collect(),
                ceiling: axis_ceiling(peak),
            });
            self.geometry = None;
        }
        self.data
            .as_ref()
            .expect("chart data was initialized")
            .ceiling
    }

    pub(super) fn shapes(
        &mut self,
        plot: Rect,
        window: Range<f64>,
        pixels_per_point: f32,
    ) -> &[Shape] {
        let geometry = Geometry {
            plot,
            window,
            pixels_per_point,
        };
        if self.geometry.as_ref() != Some(&geometry) {
            self.shapes.clear();
            if let Some(data) = &self.data {
                for line in &data.lines {
                    let mut offset = data.visible.start;
                    let dashed = line.traffic == Traffic::Upload;
                    let stroke = Stroke::new(if dashed { 1.6_f32 } else { 2.0_f32 }, line.color);
                    for run in line
                        .buckets
                        .chunk_by(|left, right| left.is_some() == right.is_some())
                    {
                        if let Some(first) = run[0] {
                            let position = |index, pair| {
                                point_position(
                                    plot,
                                    &geometry.window,
                                    data.ceiling,
                                    index,
                                    line.traffic.bytes(pair),
                                )
                            };
                            if run.len() == 1 {
                                self.shapes.push(Shape::circle_filled(
                                    position(offset, first),
                                    if dashed { 1.9 } else { 2.6 },
                                    line.color,
                                ));
                            } else {
                                let samples: Vec<_> = run
                                    .iter()
                                    .flatten()
                                    .enumerate()
                                    .map(|(i, &pair)| position(offset + i, pair))
                                    .collect();
                                let path = curve::smooth_path(&samples, pixels_per_point);
                                if dashed {
                                    self.shapes
                                        .extend(Shape::dashed_line(&path, stroke, 4.5, 2.5));
                                } else {
                                    self.shapes.push(Shape::line(path, stroke));
                                }
                            }
                        }
                        offset += run.len();
                    }
                }
            }
            self.geometry = Some(geometry);
            #[cfg(test)]
            {
                self.builds += 1;
            }
        }
        &self.shapes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    fn render(
        cache: &mut PlotCache,
        buckets: &[Option<(u64, u64)>],
        color: Color32,
        plot: Rect,
        window: Range<f64>,
        dpi: f32,
    ) -> Vec<Shape> {
        cache.ceiling(
            1000,
            UsageRange::Hour1,
            0..buckets.len(),
            &[Line::app("app", color, buckets)],
        );
        cache.shapes(plot, window, dpi).to_vec()
    }

    #[test]
    fn identical_values_reuse_paths_and_in_place_edits_rebuild_them() {
        let mut cache = PlotCache::default();
        let plot = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 100.0));
        let mut buckets = vec![Some((10, 2)), Some((30, 4)), Some((5, 1))];
        let original = render(&mut cache, &buckets, Color32::RED, plot, 0.0..3.0, 1.0);
        let equal_allocation = buckets.clone();
        assert_eq!(
            render(
                &mut cache,
                &equal_allocation,
                Color32::RED,
                plot,
                0.0..3.0,
                1.0
            ),
            original
        );
        assert_eq!(cache.builds, 1);
        buckets[1] = Some((20, 4));
        assert_ne!(
            render(&mut cache, &buckets, Color32::RED, plot, 0.0..3.0, 1.0),
            original
        );
        assert_eq!(cache.builds, 2);
        buckets[1] = None;
        let with_gap = render(&mut cache, &buckets, Color32::RED, plot, 0.0..3.0, 1.0);
        assert_eq!(with_gap.len(), 2);
        assert!(with_gap
            .iter()
            .all(|shape| matches!(shape, Shape::Circle(_))));
        assert_eq!(cache.builds, 3);
    }

    #[test]
    fn geometry_dpi_color_and_time_range_each_invalidate_the_single_entry() {
        let mut cache = PlotCache::default();
        let plot = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 100.0));
        let buckets = [Some((10, 2)), Some((100, 4)), Some((5, 1))];
        render(&mut cache, &buckets, Color32::RED, plot, 0.0..3.0, 1.0);
        for (color, rect, window, dpi) in [
            (Color32::BLUE, plot, 0.0..3.0, 1.0),
            (Color32::BLUE, plot.translate(vec2(2.0, 0.0)), 0.0..3.0, 1.0),
            (Color32::BLUE, plot, 0.5..2.5, 1.0),
            (Color32::BLUE, plot, 0.5..2.5, 2.0),
        ] {
            let before = cache.builds;
            render(&mut cache, &buckets, color, rect, window, dpi);
            assert_eq!(cache.builds, before + 1);
        }
        for (from, range) in [(1001, UsageRange::Hour1), (1001, UsageRange::Hours6)] {
            let before = cache.builds;
            cache.ceiling(
                from,
                range,
                0..3,
                &[Line::app("renamed", Color32::BLUE, &buckets)],
            );
            cache.shapes(plot, 0.5..2.5, 2.0);
            assert_eq!(cache.builds, before + 1);
            assert_eq!(cache.data.as_ref().unwrap().lines.len(), 1);
        }
    }
}
