//! 250 Hz (4 ms) Sigma-Lognormal + Fitts's Law pointer kinematics.
//!
//! Pure Rust, zero platform dependencies, deterministic when seeded.

use std::f64::consts::PI;

/// Fixed 250 Hz sampling period (4 ms per step).
pub const SAMPLE_INTERVAL_MS: u64 = 4;

/// Minimum and maximum Fitts's Law movement duration (ms).
pub const MIN_DURATION_MS: f64 = 90.0;
pub const MAX_DURATION_MS: f64 = 1400.0;

/// One relative pointer delta at a fixed 4 ms interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrajectoryStep {
    pub dx: i32,
    pub dy: i32,
    pub dt_ms: u64,
    pub t_ms: u64,
}

/// Fitts's Law movement duration in milliseconds:
/// `T_ms = (95.0 + 135.0 * log2(D / W.max(8.0) + 1.0)).clamp(90.0, 1400.0)`.
pub fn fitts_duration_ms(distance_px: f64, target_width_px: f64) -> f64 {
    let d = if distance_px.is_finite() && distance_px > 0.0 {
        distance_px
    } else {
        0.0
    };
    let w = if target_width_px.is_finite() && target_width_px > 0.0 {
        target_width_px.max(8.0)
    } else {
        64.0
    };
    let raw = 95.0 + 135.0 * (d / w + 1.0).log2();
    raw.clamp(MIN_DURATION_MS, MAX_DURATION_MS)
}

#[derive(Clone, Copy)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    fn next_f64(&mut self) -> f64 {
        let top53 = self.next_u64() >> 11;
        (top53 as f64) / ((1u64 << 53) as f64)
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

/// Generates a 250 Hz Sigma-Lognormal pointer trajectory from `(start_x, start_y)`
/// to `(end_x, end_y)`.
///
/// Guarantees:
/// - Zero-distance moves (`round(end - start) == (0, 0)`) return an empty `Vec`.
/// - Exact integer endpoint sum: `sum(dx) == round(end_x - start_x)` and
///   `sum(dy) == round(end_y - start_y)`.
/// - Monotonic 4 ms timestamps (`t_ms = 4, 8, 12, ...`).
/// - Asymmetric bell-shaped Sigma-Lognormal velocity profile (faster rise,
///   longer deceleration tail) with subtle physiological lateral arc & micro-tremor.
pub fn generate_trajectory(
    start_x: f64,
    start_y: f64,
    end_x: f64,
    end_y: f64,
    target_width: f64,
    seed: u64,
) -> Vec<TrajectoryStep> {
    if !start_x.is_finite() || !start_y.is_finite() || !end_x.is_finite() || !end_y.is_finite() {
        return Vec::new();
    }
    let total_dx = (end_x - start_x).round() as i32;
    let total_dy = (end_y - start_y).round() as i32;
    if total_dx == 0 && total_dy == 0 {
        return Vec::new();
    }

    let dist = ((total_dx as f64).powi(2) + (total_dy as f64).powi(2)).sqrt();
    let mut rng = SplitMix64::new(seed);

    let duration_jitter = rng.range(0.92, 1.08);
    let duration_ms = (fitts_duration_ms(dist, target_width) * duration_jitter)
        .clamp(MIN_DURATION_MS, MAX_DURATION_MS);
    let steps = ((duration_ms / SAMPLE_INTERVAL_MS as f64).round() as usize)
        .max((MIN_DURATION_MS / SAMPLE_INTERVAL_MS as f64) as usize);

    // Sigma-Lognormal shape parameters: peak occurs near ~30-38% of duration.
    let mu = rng.range(-0.98, -0.76);
    let sigma = rng.range(0.42, 0.54);

    // Orthogonal unit vector for subtle physiological lateral arc and tremor.
    let ux = (total_dx as f64) / dist;
    let uy = (total_dy as f64) / dist;
    let px = -uy;
    let py = ux;

    let max_arc = (dist * 0.045).clamp(0.5, 16.0);
    let arc_sign = if rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
    let arc_amp = arc_sign * rng.range(max_arc * 0.35, max_arc);

    let tremor_amp = if dist >= 25.0 { rng.range(0.35, 1.05) } else { 0.0 };
    let tremor_freq = rng.range(8.5, 13.5);
    let tremor_phase = rng.range(0.0, 2.0 * PI);

    // Sample asymmetric lognormal velocity weights at bin midpoints and integrate.
    let mut weights = Vec::with_capacity(steps);
    let mut weight_sum = 0.0_f64;
    for i in 1..=steps {
        let tau_mid = (i as f64 - 0.5) / (steps as f64);
        let z = (tau_mid.ln() - mu) / sigma;
        let lognormal = (-0.5 * z * z).exp() / (tau_mid * sigma * (2.0 * PI).sqrt());
        // Smooth tail taper over the final 14% so velocity settles cleanly near zero.
        let tail_fade = if tau_mid > 0.86 {
            let r = ((1.0 - tau_mid) / 0.14).clamp(0.0, 1.0);
            r * r * (3.0 - 2.0 * r)
        } else {
            1.0
        };
        let w = (lognormal * tail_fade).max(1e-6);
        weights.push(w);
        weight_sum += w;
    }

    let mut out = Vec::with_capacity(steps);
    let mut acc_x: i32 = 0;
    let mut acc_y: i32 = 0;
    let mut cum_w = 0.0_f64;

    for (idx, w) in weights.into_iter().enumerate() {
        let i = idx + 1;
        cum_w += w;
        let s = if i == steps { 1.0 } else { (cum_w / weight_sum).clamp(0.0, 1.0) };
        let u = (i as f64) / (steps as f64);
        let lateral = if i == steps {
            0.0
        } else {
            let envelope = (PI * u).sin();
            let bow = envelope * arc_amp;
            let t_sec = (i as f64) * (SAMPLE_INTERVAL_MS as f64 / 1000.0);
            let tremor = (2.0 * PI * tremor_freq * t_sec + tremor_phase).sin()
                * tremor_amp
                * envelope;
            bow + tremor
        };

        let target_x = (total_dx as f64) * s + px * lateral;
        let target_y = (total_dy as f64) * s + py * lateral;

        let ix = if i == steps {
            total_dx - acc_x
        } else {
            (target_x - acc_x as f64).round() as i32
        };
        let iy = if i == steps {
            total_dy - acc_y
        } else {
            (target_y - acc_y as f64).round() as i32
        };
        acc_x += ix;
        acc_y += iy;

        out.push(TrajectoryStep {
            dx: ix,
            dy: iy,
            dt_ms: SAMPLE_INTERVAL_MS,
            t_ms: (i as u64) * SAMPLE_INTERVAL_MS,
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_distance_is_a_noop() {
        assert!(generate_trajectory(100.0, 200.0, 100.0, 200.0, 80.0, 1).is_empty());
        assert!(generate_trajectory(100.2, 200.3, 100.4, 200.1, 80.0, 2).is_empty());
        assert!(generate_trajectory(f64::NAN, 0.0, 100.0, 100.0, 80.0, 3).is_empty());
    }

    #[test]
    fn fitts_duration_is_clamped_and_monotonic_in_distance() {
        let short = fitts_duration_ms(10.0, 100.0);
        let medium = fitts_duration_ms(400.0, 100.0);
        let long = fitts_duration_ms(10_000.0, 8.0);
        assert!((MIN_DURATION_MS..=MAX_DURATION_MS).contains(&short));
        assert!((MIN_DURATION_MS..=MAX_DURATION_MS).contains(&medium));
        assert_eq!(long, MAX_DURATION_MS);
        assert!(short < medium);
    }

    #[test]
    fn trajectory_reaches_exact_endpoint_across_directions() {
        let cases = [
            (0.0, 0.0, 520.4, 310.7, 120.0, 11),
            (800.2, 600.9, 120.1, 95.3, 40.0, 29),
            (300.0, 300.0, 305.0, 296.0, 24.0, 47),
            (10.0, 20.0, 1200.0, 850.0, 160.0, 99),
        ];
        for (x0, y0, x1, y1, w, seed) in cases {
            let steps = generate_trajectory(x0, y0, x1, y1, w, seed);
            assert!(!steps.is_empty());
            let sum_dx: i32 = steps.iter().map(|s| s.dx).sum();
            let sum_dy: i32 = steps.iter().map(|s| s.dy).sum();
            assert_eq!(sum_dx, (x1 - x0).round() as i32, "dx mismatch for seed {seed}");
            assert_eq!(sum_dy, (y1 - y0).round() as i32, "dy mismatch for seed {seed}");
        }
    }

    #[test]
    fn timestamps_are_strictly_monotonic_at_4ms_intervals() {
        let steps = generate_trajectory(50.0, 80.0, 640.0, 410.0, 90.0, 7);
        assert!(steps.len() >= 22);
        for (idx, step) in steps.iter().enumerate() {
            assert_eq!(step.dt_ms, SAMPLE_INTERVAL_MS);
            assert_eq!(step.t_ms, ((idx + 1) as u64) * SAMPLE_INTERVAL_MS);
        }
    }

    #[test]
    fn velocity_profile_has_peak_to_mean_above_1_2_and_bounded_steps() {
        let steps = generate_trajectory(100.0, 120.0, 780.0, 510.0, 100.0, 42);
        let speeds: Vec<f64> = steps
            .iter()
            .map(|s| ((s.dx as f64).powi(2) + (s.dy as f64).powi(2)).sqrt())
            .collect();
        let mean = speeds.iter().sum::<f64>() / speeds.len() as f64;
        let peak = speeds.iter().cloned().fold(0.0_f64, f64::max);
        assert!(
            peak / mean > 1.2,
            "expected Sigma-Lognormal peak/mean > 1.2, got peak={peak:.2}, mean={mean:.2}"
        );
        // Bounded per-step displacement for normal desktop sweep (~780px total).
        assert!(
            peak < 40.0,
            "expected smooth bounded per-4ms step (< 40px), got {peak:.2}"
        );
        // Peak velocity should occur in the first 60% (asymmetric acceleration -> deceleration tail).
        let peak_idx = speeds
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap()
            .0;
        assert!(
            (peak_idx as f64) < (speeds.len() as f64) * 0.60,
            "expected asymmetric early peak, peak_idx={peak_idx} of {}",
            speeds.len()
        );
    }
}
