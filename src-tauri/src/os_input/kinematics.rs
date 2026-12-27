//! 250 Hz (4 ms) Sigma-Lognormal + Fitts's Law pointer kinematics, Meyer's
//! optimized submovement overshoot/correction, drag trajectories, human click
//! timing, and inertial discrete scroll scheduling.
//!
//! Pure Rust, zero platform dependencies, deterministic when seeded.

use std::f64::consts::PI;

/// Fixed 250 Hz sampling period (4 ms per step).
pub const SAMPLE_INTERVAL_MS: u64 = 4;

/// Minimum and maximum Fitts's Law ballistic movement duration (ms).
pub const MIN_DURATION_MS: f64 = 90.0;
pub const MAX_DURATION_MS: f64 = 1400.0;

/// Standard discrete wheel detent (`120`, matching Win32 `WHEEL_DELTA`).
pub const DISCRETE_WHEEL_DELTA: i32 = 120;

/// Minimum ballistic move distance (px) eligible for Meyer's submovement overshoot.
pub const OVERSHOOT_MIN_DISTANCE_PX: f64 = 140.0;

/// Probability (~22%) of triggering Meyer's overshoot + corrective micro-submovement
/// on medium/long ballistic sweeps (`dist > 140px`).
pub const OVERSHOOT_PROBABILITY: f64 = 0.22;

/// One relative pointer delta at a fixed 4 ms interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrajectoryStep {
    pub dx: i32,
    pub dy: i32,
    pub dt_ms: u64,
    pub t_ms: u64,
}

/// One discrete `±120` wheel detent tick with inertial inter-tick delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollStep {
    /// Signed wheel delta (`+120` or `-120`).
    pub delta: i32,
    /// Inertial inter-tick delay in milliseconds (`18..=68 ms`).
    pub delay_ms: u64,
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

    fn range_u64(&mut self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next_u64() % (hi - lo + 1))
    }

    /// Triangular-distributed integer in `lo..=hi` (clusters naturally around midpoint).
    fn triangular_u64(&mut self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            return lo;
        }
        let a = self.range_u64(lo, hi);
        let b = self.range_u64(lo, hi);
        ((a + b) / 2).clamp(lo, hi)
    }
}

struct SubmovementParams {
    total_dx: i32,
    total_dy: i32,
    steps: usize,
    mu: f64,
    sigma: f64,
    arc_amp: f64,
    tremor_amp: f64,
    tremor_freq: f64,
    tremor_phase: f64,
    friction_amp: f64,
    friction_freq: f64,
    friction_phase: f64,
    start_step_index: usize,
}

fn build_lognormal_submovement(
    params: &SubmovementParams,
    rng: &mut SplitMix64,
    out: &mut Vec<TrajectoryStep>,
) {
    let steps = params.steps.max(1);
    let dist = ((params.total_dx as f64).powi(2) + (params.total_dy as f64).powi(2)).sqrt();
    if dist == 0.0 {
        return;
    }

    let ux = (params.total_dx as f64) / dist;
    let uy = (params.total_dy as f64) / dist;
    let px = -uy;
    let py = ux;

    let mut weights = Vec::with_capacity(steps);
    let mut weight_sum = 0.0_f64;
    for i in 1..=steps {
        let tau_mid = (i as f64 - 0.5) / (steps as f64);
        let z = (tau_mid.ln() - params.mu) / params.sigma;
        let lognormal = (-0.5 * z * z).exp() / (tau_mid * params.sigma * (2.0 * PI).sqrt());
        // Smooth tail taper over the final 14% so velocity settles cleanly near zero.
        let tail_fade = if tau_mid > 0.86 {
            let r = ((1.0 - tau_mid) / 0.14).clamp(0.0, 1.0);
            r * r * (3.0 - 2.0 * r)
        } else {
            1.0
        };
        let friction = if params.friction_amp > 0.0 {
            let t_sec = (i as f64) * (SAMPLE_INTERVAL_MS as f64 / 1000.0);
            let wave = (2.0 * PI * params.friction_freq * t_sec + params.friction_phase).sin();
            let jitter = rng.range(-0.45, 0.45);
            (1.0 + params.friction_amp * (0.65 * wave + 0.35 * jitter)).clamp(0.35, 1.65)
        } else {
            1.0
        };
        let w = (lognormal * tail_fade * friction).max(1e-6);
        weights.push(w);
        weight_sum += w;
    }

    let mut acc_x: i32 = 0;
    let mut acc_y: i32 = 0;
    let mut cum_w = 0.0_f64;

    for (idx, w) in weights.into_iter().enumerate() {
        let i = idx + 1;
        cum_w += w;
        let s = if i == steps {
            1.0
        } else {
            (cum_w / weight_sum).clamp(0.0, 1.0)
        };
        let u = (i as f64) / (steps as f64);
        let lateral = if i == steps {
            0.0
        } else {
            let envelope = (PI * u).sin();
            let bow = envelope * params.arc_amp;
            let t_sec = (i as f64) * (SAMPLE_INTERVAL_MS as f64 / 1000.0);
            let tremor = (2.0 * PI * params.tremor_freq * t_sec + params.tremor_phase).sin()
                * params.tremor_amp
                * envelope;
            bow + tremor
        };

        let target_x = (params.total_dx as f64) * s + px * lateral;
        let target_y = (params.total_dy as f64) * s + py * lateral;

        let ix = if i == steps {
            params.total_dx - acc_x
        } else {
            (target_x - acc_x as f64).round() as i32
        };
        let iy = if i == steps {
            params.total_dy - acc_y
        } else {
            (target_y - acc_y as f64).round() as i32
        };
        acc_x += ix;
        acc_y += iy;

        let global_i = params.start_step_index + i;
        out.push(TrajectoryStep {
            dx: ix,
            dy: iy,
            dt_ms: SAMPLE_INTERVAL_MS,
            t_ms: (global_i as u64) * SAMPLE_INTERVAL_MS,
        });
    }
}

/// Generates a 250 Hz Sigma-Lognormal pointer trajectory from `(start_x, start_y)`
/// to `(end_x, end_y)`.
///
/// Guarantees:
/// - Zero-distance moves (`round(end - start) == (0, 0)`) return an empty `Vec`.
/// - Exact integer endpoint sum: `sum(dx) == round(end_x - start_x)` and
///   `sum(dy) == round(end_y - start_y)` (including when Meyer's overshoot triggers).
/// - Monotonic 4 ms timestamps (`t_ms = 4, 8, 12, ...`).
/// - Asymmetric bell-shaped Sigma-Lognormal velocity profile (peak before 45% duration,
///   longer deceleration tail) with subtle physiological lateral arc & 8–13.5 Hz tremor.
/// - On medium/long ballistic moves (`dist > 140px`), ~22% of seeded trajectories include
///   Meyer's optimized submovement overshoot (`2..=8 px` axial + small lateral offset)
///   followed by a smooth damped lognormal corrective micro-submovement to exact target.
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
    let primary_steps = ((duration_ms / SAMPLE_INTERVAL_MS as f64).round() as usize)
        .max((MIN_DURATION_MS / SAMPLE_INTERVAL_MS as f64) as usize);

    // Sigma-Lognormal shape parameters: theoretical mode exp(mu - sigma^2) sits in ~25..36%,
    // keeping peak velocity cleanly < 45% of duration even after integer quantization.
    let mu = rng.range(-1.05, -0.85);
    let sigma = rng.range(0.42, 0.52);

    let max_arc = (dist * 0.045).clamp(0.5, 16.0);
    let arc_sign = if rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
    let arc_amp = arc_sign * rng.range(max_arc * 0.35, max_arc);

    // Physiological 8.5-13.0 Hz hand tremor: survives 1px quantization on sweeps >= 120px.
    let tremor_amp = if dist >= 120.0 {
        rng.range(0.95, 1.75)
    } else if dist >= 25.0 {
        rng.range(0.45, 1.10)
    } else {
        0.0
    };
    let tremor_freq = rng.range(8.5, 13.0);
    let tremor_phase = rng.range(0.0, 2.0 * PI);

    let do_overshoot = dist > OVERSHOOT_MIN_DISTANCE_PX && rng.next_f64() < OVERSHOOT_PROBABILITY;

    if do_overshoot {
        let ux = (total_dx as f64) / dist;
        let uy = (total_dy as f64) / dist;
        let px = -uy;
        let py = ux;

        let overshoot_axial = rng.range(2.4, 8.0);
        let lat_sign = if rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
        let overshoot_lat = lat_sign * rng.range(0.6, 2.5);

        let mut delta_over_x = (ux * overshoot_axial + px * overshoot_lat).round() as i32;
        let mut delta_over_y = (uy * overshoot_axial + py * overshoot_lat).round() as i32;

        // Guarantee integer rounding still overshoots along the primary axis by >= 2px.
        let proj = (delta_over_x as f64) * ux + (delta_over_y as f64) * uy;
        if proj < 2.0 {
            delta_over_x = (ux * 3.0).round() as i32;
            delta_over_y = (uy * 3.0).round() as i32;
        }
        if delta_over_x == 0 && delta_over_y == 0 {
            delta_over_x = if total_dx >= 0 { 2 } else { -2 };
        }

        let over_dx = total_dx + delta_over_x;
        let over_dy = total_dy + delta_over_y;
        let corr_dx = total_dx - over_dx;
        let corr_dy = total_dy - over_dy;

        // Corrective micro-submovement duration: 60..=112 ms (15..=28 ticks at 250 Hz).
        let corr_steps = rng.range_u64(15, 28) as usize;
        let corr_mu = rng.range(-0.96, -0.78);
        let corr_sigma = rng.range(0.42, 0.52);
        let corr_arc = (if rng.next_f64() < 0.5 { -1.0 } else { 1.0 }) * rng.range(0.2, 0.7);

        let mut out = Vec::with_capacity(primary_steps + corr_steps);
        let primary = SubmovementParams {
            total_dx: over_dx,
            total_dy: over_dy,
            steps: primary_steps,
            mu,
            sigma,
            arc_amp,
            tremor_amp,
            tremor_freq,
            tremor_phase,
            friction_amp: 0.0,
            friction_freq: 0.0,
            friction_phase: 0.0,
            start_step_index: 0,
        };
        build_lognormal_submovement(&primary, &mut rng, &mut out);

        let corrective = SubmovementParams {
            total_dx: corr_dx,
            total_dy: corr_dy,
            steps: corr_steps,
            mu: corr_mu,
            sigma: corr_sigma,
            arc_amp: corr_arc,
            tremor_amp: 0.0,
            tremor_freq,
            tremor_phase,
            friction_amp: 0.0,
            friction_freq: 0.0,
            friction_phase: 0.0,
            start_step_index: out.len(),
        };
        build_lognormal_submovement(&corrective, &mut rng, &mut out);
        return out;
    }

    let mut out = Vec::with_capacity(primary_steps);
    let primary = SubmovementParams {
        total_dx,
        total_dy,
        steps: primary_steps,
        mu,
        sigma,
        arc_amp,
        tremor_amp,
        tremor_freq,
        tremor_phase,
        friction_amp: 0.0,
        friction_freq: 0.0,
        friction_phase: 0.0,
        start_step_index: 0,
    };
    build_lognormal_submovement(&primary, &mut rng, &mut out);
    out
}

/// Generates a 250 Hz drag trajectory from `(start_x, start_y)` to `(end_x, end_y)`.
///
/// Compared to ballistic moves, button-down dragging has:
/// - Slower Fitts duration (`~1.35x`, jittered `1.26..=1.44x`),
/// - Lower lateral bow (`~0.020 * dist`, capped at `7.5 px`),
/// - Subtle axial friction jitter and gentle physiological tremor,
/// - No overshoot (avoids over-selecting or slipping past slider targets),
/// - Exact integer endpoint sum and monotonic 4 ms timestamps.
pub fn generate_drag_trajectory(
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
    let mut rng = SplitMix64::new(seed ^ 0x517C_C1B7_2722_0A95);

    let drag_scale = rng.range(1.26, 1.44);
    let duration_ms = (fitts_duration_ms(dist, target_width) * drag_scale)
        .clamp(MIN_DURATION_MS * 1.25, MAX_DURATION_MS * 1.35);
    let steps = ((duration_ms / SAMPLE_INTERVAL_MS as f64).round() as usize)
        .max(((MIN_DURATION_MS * 1.25) / SAMPLE_INTERVAL_MS as f64) as usize);

    let mu = rng.range(-1.02, -0.82);
    let sigma = rng.range(0.44, 0.54);

    // Lower lateral bow than ballistic sweeps.
    let max_arc = (dist * 0.020).clamp(0.25, 7.5);
    let arc_sign = if rng.next_f64() < 0.5 { -1.0 } else { 1.0 };
    let arc_amp = arc_sign * rng.range(max_arc * 0.25, max_arc);

    let tremor_amp = if dist >= 25.0 {
        rng.range(0.40, 1.00)
    } else {
        0.0
    };
    let tremor_freq = rng.range(8.5, 13.0);
    let tremor_phase = rng.range(0.0, 2.0 * PI);

    // Subtle drag friction stick-slip modulation.
    let friction_amp = rng.range(0.08, 0.16);
    let friction_freq = rng.range(4.5, 11.5);
    let friction_phase = rng.range(0.0, 2.0 * PI);

    let mut out = Vec::with_capacity(steps);
    let params = SubmovementParams {
        total_dx,
        total_dy,
        steps,
        mu,
        sigma,
        arc_amp,
        tremor_amp,
        tremor_freq,
        tremor_phase,
        friction_amp,
        friction_freq,
        friction_phase,
        start_step_index: 0,
    };
    build_lognormal_submovement(&params, &mut rng, &mut out);
    out
}

/// Returns human click timing `(pre_click_dwell_ms, hold_ms, inter_click_gaps_ms)`:
/// - `pre_click_dwell_ms`: `25..=75 ms` hover-settle pause before mousedown,
/// - `hold_ms`: `48..=118 ms` button press hold duration,
/// - `inter_click_gaps_ms`: `click_count.saturating_sub(1)` gaps, each `75..=155 ms`.
pub fn click_timing_ms(seed: u64, click_count: u32) -> (u64, u64, Vec<u64>) {
    let mut rng = SplitMix64::new(seed ^ 0xA076_1D64_78BD_642F);
    let pre_click_dwell_ms = rng.triangular_u64(25, 75);
    let hold_ms = rng.triangular_u64(48, 118);
    let gap_count = click_count.saturating_sub(1).min(10) as usize;
    let mut inter_click_gaps_ms = Vec::with_capacity(gap_count);
    for _ in 0..gap_count {
        inter_click_gaps_ms.push(rng.triangular_u64(75, 155));
    }
    (pre_click_dwell_ms, hold_ms, inter_click_gaps_ms)
}

/// Returns a subtle `0..=1 px` per-axis micro-tremor offset for double/triple clicks.
pub fn click_micro_tremor(seed: u64) -> (i32, i32) {
    let mut rng = SplitMix64::new(seed ^ 0xE703_7ED1_A0B4_28DB);
    let axis = |r: &mut SplitMix64| -> i32 {
        match r.next_u64() % 9 {
            0 | 1 => -1,
            2 | 3 => 1,
            _ => 0,
        }
    };
    (axis(&mut rng), axis(&mut rng))
}

/// Generates discrete `±120` wheel ticks with inertial variable inter-tick delays
/// (`18..=68 ms`): slower onset, faster middle burst, slower coasting tail.
///
/// When `invert_sign` is `true` (vertical wheel), positive CSS `deltaY` (scroll down)
/// emits `-120` ticks; when `false` (horizontal wheel), positive CSS `deltaX` (scroll right)
/// emits `+120` ticks.
pub fn scroll_schedule(delta: f64, invert_sign: bool, seed: u64) -> Vec<ScrollStep> {
    if !delta.is_finite() || delta.abs() < 1.0 {
        return Vec::new();
    }
    let count = ((delta.abs() / DISCRETE_WHEEL_DELTA as f64).round() as usize).clamp(1, 200);
    let raw_sign = if delta > 0.0 { 1 } else { -1 };
    let tick_val = DISCRETE_WHEEL_DELTA * if invert_sign { -raw_sign } else { raw_sign };

    let mut rng = SplitMix64::new(seed ^ 0x8EBC_6AF0_9C88_C6E3);
    let mut out = Vec::with_capacity(count);

    if count == 1 {
        let delay_ms = rng.triangular_u64(24, 52);
        out.push(ScrollStep {
            delta: tick_val,
            delay_ms,
        });
        return out;
    }

    for i in 0..count {
        let u = (i as f64) / ((count - 1) as f64);
        // U-shaped inertial profile: slower start (~54ms), fast middle burst (~24ms),
        // slower coasting tail (~60ms), plus per-tick jitter clamped strictly to 18..=68ms.
        let mid_burst = (PI * u).sin().powf(1.2);
        let base_ms = 54.0 - 30.0 * mid_burst + 6.0 * u;
        let jitter_ms = rng.range(-5.5, 5.5);
        let delay_ms = (base_ms + jitter_ms).round().clamp(18.0, 68.0) as u64;
        out.push(ScrollStep {
            delta: tick_val,
            delay_ms,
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
        assert!(generate_drag_trajectory(50.0, 50.0, 50.0, 50.0, 80.0, 4).is_empty());
        assert!(generate_drag_trajectory(f64::INFINITY, 0.0, 10.0, 10.0, 80.0, 5).is_empty());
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
        assert!(
            peak < 40.0,
            "expected smooth bounded per-4ms step (< 40px), got {peak:.2}"
        );
        let peak_idx = speeds
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap()
            .0;
        assert!(
            (peak_idx as f64) < (speeds.len() as f64) * 0.45,
            "expected asymmetric early peak < 45%, peak_idx={peak_idx} of {}",
            speeds.len()
        );
    }

    #[test]
    fn click_timing_and_micro_tremor_respect_bounds() {
        for seed in 1..=40 {
            let (dwell, hold, gaps1) = click_timing_ms(seed, 1);
            assert!((25..=75).contains(&dwell));
            assert!((48..=118).contains(&hold));
            assert!(gaps1.is_empty());

            let (dwell2, hold2, gaps3) = click_timing_ms(seed, 3);
            assert!((25..=75).contains(&dwell2));
            assert!((48..=118).contains(&hold2));
            assert_eq!(gaps3.len(), 2);
            for gap in gaps3 {
                assert!((75..=155).contains(&gap));
            }

            let (tx, ty) = click_micro_tremor(seed);
            assert!((-1..=1).contains(&tx));
            assert!((-1..=1).contains(&ty));
        }
    }

    #[test]
    fn scroll_schedule_emits_discrete_120_ticks_with_inertial_delays() {
        assert!(scroll_schedule(0.0, true, 1).is_empty());
        assert!(scroll_schedule(0.4, true, 1).is_empty());
        assert!(scroll_schedule(f64::NAN, true, 1).is_empty());

        let down = scroll_schedule(960.0, true, 17);
        assert_eq!(down.len(), 8);
        assert!(down.iter().all(|s| s.delta == -DISCRETE_WHEEL_DELTA));
        assert!(down.iter().all(|s| (18..=68).contains(&s.delay_ms)));
        let mid_avg = (down[3].delay_ms + down[4].delay_ms) as f64 / 2.0;
        let edge_avg = (down[0].delay_ms + down[7].delay_ms) as f64 / 2.0;
        assert!(
            mid_avg < edge_avg,
            "expected faster middle scroll burst ({mid_avg:.1}ms) than edges ({edge_avg:.1}ms)"
        );

        let right = scroll_schedule(360.0, false, 19);
        assert_eq!(right.len(), 3);
        assert!(right.iter().all(|s| s.delta == DISCRETE_WHEEL_DELTA));
    }
}
