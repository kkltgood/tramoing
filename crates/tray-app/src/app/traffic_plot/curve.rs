use eframe::egui::{pos2, Pos2};

/// Interpolate a continuous run of equally spaced minute samples in screen space.
pub(super) fn smooth_path(samples: Vec<Pos2>, pixels_per_point: f32) -> Vec<Pos2> {
    if samples.len() < 3 {
        return samples;
    }
    let spacing_px = (samples[1].x - samples[0].x) * pixels_per_point;
    if spacing_px <= 1.0 {
        return samples;
    }
    let mut path = Vec::with_capacity(samples.len());
    path.push(samples[0]);
    let mut start_slope = samples[1].y - samples[0].y;
    for (i, pair) in samples.windows(2).enumerate() {
        let start = pair[0];
        let end = pair[1];
        let delta = end.y - start.y;
        let end_slope = samples
            .get(i + 2)
            .map_or(delta, |next| tangent(delta, next.y - end.y));

        // Hermite polynomial in one minute of normalized time.
        let quadratic = 3.0 * delta - 2.0 * start_slope - end_slope;
        let cubic = start_slope + end_slope - 2.0 * delta;
        // The maximum second derivative bounds the linear approximation error
        // by max|y''| / (8 * steps²). Aim for a third of a physical pixel.
        let curvature = (2.0 * quadratic)
            .abs()
            .max((2.0 * quadratic + 6.0 * cubic).abs());
        let steps = (curvature * pixels_per_point * 3.0 / 8.0)
            .sqrt()
            .ceil()
            .clamp(1.0, spacing_px.ceil()) as usize;
        for step in 1..steps {
            let t = step as f32 / steps as f32;
            let y = start.y + t * (start_slope + t * (quadratic + t * cubic));
            path.push(pos2(start.x + t * (end.x - start.x), y));
        }
        path.push(end);
        start_slope = end_slope;
    }
    path
}

// The harmonic mean preserves monotonicity on either side of each sample.
// A flat tangent at a peak or plateau keeps the curve inside the two readings.
fn tangent(incoming: f32, outgoing: f32) -> f32 {
    if incoming * outgoing <= 0.0 {
        0.0
    } else {
        2.0 * incoming * outgoing / (incoming + outgoing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_runs_hit_each_minute_and_preserve_extrema_and_plateaus() {
        let samples: Vec<_> = [0.0, 65.0, 66.0, 5.0, 5.0, 80.0, 0.0]
            .into_iter()
            .enumerate()
            .map(|(i, y)| pos2(32.0 * i as f32, y))
            .collect();
        let path = smooth_path(samples.clone(), 2.0);
        let mut first = 0;
        for pair in samples.windows(2) {
            let count = path[first..].iter().position(|&p| p == pair[1]).unwrap();
            let segment = &path[first..=first + count];
            assert_eq!(segment[0], pair[0]);
            let change = pair[1].y - pair[0].y;
            for edge in segment.windows(2) {
                assert!(edge[0].x < edge[1].x);
                let rise = edge[1].y - edge[0].y;
                assert!(if change == 0.0 {
                    rise == 0.0
                } else {
                    rise * change >= 0.0
                });
            }
            first += count;
        }
        let rising_peak = path
            .iter()
            .find(|p| p.x > 0.0 && p.x < samples[1].x)
            .unwrap();
        let straight = rising_peak.x / samples[1].x * samples[1].y;
        assert!((rising_peak.y - straight).abs() > 0.01);
    }

    #[test]
    fn short_straight_and_subpixel_runs_need_no_extra_vertices() {
        let pair = vec![pos2(0.0, 3.0), pos2(24.0, 8.0)];
        assert_eq!(smooth_path(pair.clone(), 2.0), pair);
        let straight = vec![pos2(0.0, 3.0), pos2(24.0, 6.0), pos2(48.0, 9.0)];
        assert_eq!(smooth_path(straight.clone(), 2.0), straight);
        let dense_peak = vec![pos2(0.0, 3.0), pos2(0.4, 64.0), pos2(0.8, 0.0)];
        assert_eq!(smooth_path(dense_peak.clone(), 2.0), dense_peak);
    }
}
