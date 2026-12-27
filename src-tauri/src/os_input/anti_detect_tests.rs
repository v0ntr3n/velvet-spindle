//! Statistical anti-detection test suite for `crate::os_input`.
//!
//! Validates kinematics, Meyer's overshoot, Kalman constant-velocity residuals (`prN`),
//! velocity peak asymmetry (< 45% duration), 8-13.5 Hz physiological hand tremor,
//! drag profiles, click timing, inertial scrolling, keyboard chord ordering,
//! WPM persona & word-boundary pauses, Win32 Unicode vs scancode & user-interference
//! math, and complete Linux `EV_KEY` scancode table coverage.

use super::keyboard::{
    plan_key_chord, plan_type_text, session_wpm_multiplier, KeySpec, CHORD_MOD_LEAD_IN_MAX_MS,
    CHORD_MOD_LEAD_IN_MIN_MS, CHORD_MOD_TRAIL_OUT_MAX_MS, CHORD_MOD_TRAIL_OUT_MIN_MS,
    MAX_KEY_DWELL_MS, MIN_KEY_DWELL_MS,
};
use super::kinematics::{
    click_timing_ms, generate_drag_trajectory, generate_trajectory, scroll_schedule,
    DISCRETE_WHEEL_DELTA, SAMPLE_INTERVAL_MS,
};
use super::linux::{
    lookup_linux_char_keycode, lookup_linux_keycode, lookup_linux_named_keycode, KEY_DELETE,
    KEY_DOWN, KEY_END, KEY_HOME, KEY_LEFT, KEY_LEFTMETA, KEY_RIGHT, KEY_UP,
};
use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;

/// Computes exact endpoint sums across 64 seeds on long moves (>140px) and
/// confirms Meyer's overshoot + corrective submovement triggers at realistic rate (~22%)
/// while still landing on the exact integer endpoint every single time.
#[test]
fn endpoint_sums_exact_across_64_seeds_including_meyer_overshoot() {
    let x0 = 64.3_f64;
    let y0 = 92.7_f64;
    let x1 = 712.8_f64;
    let y1 = 481.2_f64;
    let exp_dx = (x1 - x0).round() as i32;
    let exp_dy = (y1 - y0).round() as i32;
    let dist = ((exp_dx as f64).powi(2) + (exp_dy as f64).powi(2)).sqrt();
    let ux = (exp_dx as f64) / dist;
    let uy = (exp_dy as f64) / dist;

    let mut overshoot_count = 0usize;
    for seed in 1..=64u64 {
        let steps = generate_trajectory(x0, y0, x1, y1, 72.0, seed);
        assert!(!steps.is_empty());

        let mut acc_x = 0i32;
        let mut acc_y = 0i32;
        let mut max_axial = 0.0_f64;
        for (idx, s) in steps.iter().enumerate() {
            assert_eq!(s.dt_ms, SAMPLE_INTERVAL_MS);
            assert_eq!(s.t_ms, ((idx + 1) as u64) * SAMPLE_INTERVAL_MS);
            acc_x += s.dx;
            acc_y += s.dy;
            let axial = (acc_x as f64) * ux + (acc_y as f64) * uy;
            max_axial = max_axial.max(axial);
        }

        assert_eq!(acc_x, exp_dx, "exact dx mismatch for seed {seed}");
        assert_eq!(acc_y, exp_dy, "exact dy mismatch for seed {seed}");

        if max_axial > dist + 1.5 {
            overshoot_count += 1;
            // Overshoot stays bounded within human Meyer range (<= 11px including lateral/rounding).
            assert!(
                max_axial - dist <= 11.0,
                "seed {seed} overshot too far: {:.2}px",
                max_axial - dist
            );
        }
    }

    // ~22% of 64 seeds is ~14; assert statistically realistic presence (5..=28).
    assert!(
        (5..=28).contains(&overshoot_count),
        "expected ~22% Meyer overshoot incidence across 64 seeds, got {overshoot_count}/64"
    );

    // Also verify exact endpoint sums across 56 drag seeds in all four quadrants.
    let quadrants = [
        (50.0, 60.0, 520.4, 340.6),
        (780.9, 510.2, 140.1, 115.7),
        (120.0, 620.0, 690.5, 180.3),
        (820.2, 95.8, 210.7, 540.9),
    ];
    for seed in 1..=56u64 {
        let (sx, sy, ex, ey) = quadrants[(seed as usize) % quadrants.len()];
        let steps = generate_drag_trajectory(sx, sy, ex, ey, 80.0, seed);
        assert!(!steps.is_empty());
        let sum_dx: i32 = steps.iter().map(|s| s.dx).sum();
        let sum_dy: i32 = steps.iter().map(|s| s.dy).sum();
        assert_eq!(sum_dx, (ex - sx).round() as i32, "drag dx seed {seed}");
        assert_eq!(sum_dy, (ey - sy).round() as i32, "drag dy seed {seed}");
    }
}

/// Simulates a 2D constant-velocity Kalman predictor (`prN` metric used by modern anti-bot
/// detectors) and verifies non-zero residual distribution with zero robotic constant-velocity streaks.
#[test]
fn kalman_constant_velocity_residuals_nonzero_without_linear_streaks() {
    let mut all_mean_residuals = Vec::new();

    for seed in 1..=36u64 {
        let steps = generate_trajectory(80.0, 110.0, 740.0, 460.0, 80.0, seed);
        assert!(steps.len() >= 40);

        // Constant-velocity predictor: pred_step[k] = step[k-1], residual = ||step[k] - step[k-1]||
        // (equivalently 2nd difference / innovation of a steady-state CV Kalman tracker at fixed dt=4ms).
        let mut residuals = Vec::with_capacity(steps.len() - 1);
        let mut max_const_vel_streak = 0usize;
        let mut cur_streak = 0usize;

        for w in steps.windows(2) {
            let rx = (w[1].dx - w[0].dx) as f64;
            let ry = (w[1].dy - w[0].dy) as f64;
            residuals.push(rx.hypot(ry));

            if w[1].dx == w[0].dx && w[1].dy == w[0].dy && (w[1].dx != 0 || w[1].dy != 0) {
                cur_streak += 1;
                max_const_vel_streak = max_const_vel_streak.max(cur_streak);
            } else {
                cur_streak = 0;
            }
        }

        let mean = residuals.iter().sum::<f64>() / residuals.len() as f64;
        let var = residuals
            .iter()
            .map(|r| (r - mean).powi(2))
            .sum::<f64>()
            / residuals.len() as f64;
        let std_dev = var.sqrt();

        assert!(
            mean > 0.35,
            "seed {seed}: Kalman CV residual mean too low ({mean:.3}), looks robotic"
        );
        assert!(
            std_dev > 0.25,
            "seed {seed}: Kalman CV residual std too low ({std_dev:.3}), looks constant"
        );
        assert!(
            (max_const_vel_streak as f64) < (steps.len() as f64) * 0.22,
            "seed {seed}: constant-velocity streak {max_const_vel_streak} too long out of {} steps",
            steps.len()
        );
        all_mean_residuals.push(mean);
    }

    let overall_mean = all_mean_residuals.iter().sum::<f64>() / all_mean_residuals.len() as f64;
    assert!(
        overall_mean > 0.45 && overall_mean < 6.0,
        "overall Kalman CV residual mean {overall_mean:.3} outside realistic human range"
    );
}

/// Verifies Sigma-Lognormal velocity peak asymmetry: peak speed occurs strictly before
/// 45% of stroke duration across 50+ seeds (asymmetric acceleration -> deceleration tail).
#[test]
fn velocity_peak_asymmetry_occurs_before_45_percent_across_50_seeds() {
    for seed in 1..=54u64 {
        let steps = generate_trajectory(50.0, 90.0, 760.0, 520.0, 96.0, seed);
        let speeds: Vec<f64> = steps
            .iter()
            .map(|s| ((s.dx as f64).powi(2) + (s.dy as f64).powi(2)).sqrt())
            .collect();

        // 3-tick centered moving average removes single-pixel integer quantization ties
        // without shifting the true continuous velocity mode.
        let smoothed: Vec<f64> = (0..speeds.len())
            .map(|i| {
                let lo = i.saturating_sub(1);
                let hi = (i + 1).min(speeds.len() - 1);
                let sum: f64 = speeds[lo..=hi].iter().sum();
                sum / ((hi - lo + 1) as f64)
            })
            .collect();

        let peak_idx = smoothed
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap()
            .0;
        let peak_ratio = (peak_idx as f64) / (steps.len() as f64);
        assert!(
            peak_ratio > 0.10 && peak_ratio < 0.45,
            "seed {seed}: velocity peak ratio {peak_ratio:.3} not asymmetric (< 0.45)"
        );
    }
}

/// Verifies presence of physiological 8-13.5 Hz hand tremor in detrended lateral
/// trajectory residuals using a discrete Fourier transform (DFT) at 250 Hz sampling.
#[test]
fn physiological_8_to_13_5_hz_tremor_band_is_detectable_by_dft() {
    let fs = 1000.0 / (SAMPLE_INTERVAL_MS as f64); // 250 Hz

    let dft_band_power = |signal: &[f64], f_lo: f64, f_hi: f64| -> f64 {
        let n = signal.len() as f64;
        let mut total = 0.0_f64;
        let mut f = f_lo;
        while f <= f_hi + 1e-9 {
            let mut re = 0.0_f64;
            let mut im = 0.0_f64;
            for (k, &x) in signal.iter().enumerate() {
                let angle = -2.0 * PI * f * (k as f64) / fs;
                re += x * angle.cos();
                im += x * angle.sin();
            }
            total += (re * re + im * im) / (n * n);
            f += 0.5;
        }
        total
    };

    let mut tremor_present_seeds = 0usize;
    let total_seeds = 30usize;

    for seed in 1..=(total_seeds as u64) {
        let steps = generate_trajectory(40.0, 120.0, 820.0, 440.0, 84.0, seed);
        let n = steps.len();
        assert!(n >= 70, "expected >= 280ms stroke for tremor spectral resolution");

        let total_dx: i32 = steps.iter().map(|s| s.dx).sum();
        let total_dy: i32 = steps.iter().map(|s| s.dy).sum();
        let dist = ((total_dx as f64).powi(2) + (total_dy as f64).powi(2)).sqrt();
        let px = -(total_dy as f64) / dist;
        let py = (total_dx as f64) / dist;

        // Cumulative lateral displacement perpendicular to chord.
        let mut lateral = Vec::with_capacity(n);
        let mut cx = 0.0_f64;
        let mut cy = 0.0_f64;
        for s in &steps {
            cx += s.dx as f64;
            cy += s.dy as f64;
            lateral.push(cx * px + cy * py);
        }

        // High-pass detrend by subtracting a 21-sample (~84ms) moving average,
        // isolating the 8-13.5 Hz physiological tremor from the low-frequency bow arc.
        let half_w = 10usize;
        let detrended: Vec<f64> = (0..n)
            .map(|i| {
                let lo = i.saturating_sub(half_w);
                let hi = (i + half_w).min(n - 1);
                let avg = lateral[lo..=hi].iter().sum::<f64>() / ((hi - lo + 1) as f64);
                lateral[i] - avg
            })
            .collect();

        let tremor_power = dft_band_power(&detrended, 8.0, 13.5);
        let high_band_power = dft_band_power(&detrended, 25.0, 50.0);

        if tremor_power > 0.05 && tremor_power > high_band_power * 1.5 {
            tremor_present_seeds += 1;
        }
    }

    assert!(
        tremor_present_seeds >= 24,
        "expected strong 8-13.5 Hz tremor band in >= 24/{total_seeds} seeds, got {tremor_present_seeds}"
    );
}

/// Compares drag trajectories against ballistic sweeps: slower (~1.35x) and straighter
/// (lower lateral bow).
#[test]
fn drag_trajectories_are_slower_and_straighter_than_ballistic_moves() {
    let mut sum_ballistic_steps = 0.0_f64;
    let mut sum_drag_steps = 0.0_f64;
    let mut sum_ballistic_bow = 0.0_f64;
    let mut sum_drag_bow = 0.0_f64;
    let trials = 32usize;

    let max_lateral = |steps: &[super::kinematics::TrajectoryStep]| -> f64 {
        let tx: i32 = steps.iter().map(|s| s.dx).sum();
        let ty: i32 = steps.iter().map(|s| s.dy).sum();
        let d = ((tx as f64).powi(2) + (ty as f64).powi(2)).sqrt();
        let px = -(ty as f64) / d;
        let py = (tx as f64) / d;
        let mut cx = 0.0;
        let mut cy = 0.0;
        let mut peak = 0.0_f64;
        for s in steps {
            cx += s.dx as f64;
            cy += s.dy as f64;
            peak = peak.max((cx * px + cy * py).abs());
        }
        peak
    };

    for seed in 1..=(trials as u64) {
        let b = generate_trajectory(100.0, 200.0, 620.0, 420.0, 80.0, seed);
        let d = generate_drag_trajectory(100.0, 200.0, 620.0, 420.0, 80.0, seed);
        sum_ballistic_steps += b.len() as f64;
        sum_drag_steps += d.len() as f64;
        sum_ballistic_bow += max_lateral(&b);
        sum_drag_bow += max_lateral(&d);
    }

    let duration_ratio = sum_drag_steps / sum_ballistic_steps;
    assert!(
        duration_ratio > 1.15 && duration_ratio < 1.55,
        "expected drag duration ~1.35x ballistic, got {duration_ratio:.2}x"
    );
    assert!(
        sum_drag_bow < sum_ballistic_bow * 0.70,
        "expected lower drag lateral bow ({:.2}) than ballistic ({:.2})",
        sum_drag_bow / trials as f64,
        sum_ballistic_bow / trials as f64
    );
}

/// Validates click timing and inertial scroll cadence diversity across 50+ seeds.
#[test]
fn click_timing_and_inertial_scroll_have_non_uniform_human_distributions() {
    let mut dwells = HashSet::new();
    let mut holds = HashSet::new();
    let mut gaps = HashSet::new();
    for seed in 1..=60u64 {
        let (d, h, gs) = click_timing_ms(seed, 3);
        assert!((25..=75).contains(&d));
        assert!((48..=118).contains(&h));
        assert_eq!(gs.len(), 2);
        for g in gs {
            assert!((75..=155).contains(&g));
            gaps.insert(g);
        }
        dwells.insert(d);
        holds.insert(h);
    }
    assert!(dwells.len() >= 15 && holds.len() >= 20 && gaps.len() >= 20);

    for seed in 1..=32u64 {
        let sched = scroll_schedule(1200.0, true, seed);
        assert_eq!(sched.len(), 10);
        let mut unique_delays = HashSet::new();
        for s in &sched {
            assert_eq!(s.delta, -DISCRETE_WHEEL_DELTA);
            assert!((18..=68).contains(&s.delay_ms));
            unique_delays.insert(s.delay_ms);
        }
        assert!(
            unique_delays.len() >= 4,
            "seed {seed}: scroll cadence too uniform ({unique_delays:?})"
        );
        let mid_avg = (sched[4].delay_ms + sched[5].delay_ms) as f64 / 2.0;
        let edge_avg = (sched[0].delay_ms + sched[9].delay_ms) as f64 / 2.0;
        assert!(
            mid_avg < edge_avg,
            "seed {seed}: middle burst ({mid_avg:.1}ms) not faster than edges ({edge_avg:.1}ms)"
        );
    }
}

/// Verifies key-chord ordering (all modifiers down before key, up after key in LIFO order),
/// lead-in 18-45ms, trail-out 15-38ms, word-boundary pauses, and WPM persona variance.
#[test]
fn keyboard_chord_ordering_and_dhakal_typing_statistics() {
    let mod_sets: [&[&str]; 6] = [
        &["Control"],
        &["Ctrl", "Shift"],
        &["Alt", "Tab"],
        &["Win", "Shift"],
        &["Super", "Alt"],
        &["Control", "Alt", "Shift"],
    ];
    for (idx, raw_mods) in mod_sets.iter().enumerate() {
        let mods: Vec<String> = raw_mods.iter().map(|s| (*s).to_string()).collect();
        let actions = plan_key_chord("k", &mods, 500 + idx as u64);

        let main_down_pos = actions
            .iter()
            .position(|a| !a.is_up && a.key == KeySpec::Char('k'))
            .expect("main key down");
        let main_up_pos = actions
            .iter()
            .position(|a| a.is_up && a.key == KeySpec::Char('k'))
            .expect("main key up");
        assert!(main_down_pos > 0, "expected modifiers down before main key");
        assert_eq!(main_up_pos, main_down_pos + 1);
        assert!(actions[..main_down_pos].iter().all(|a| !a.is_up));
        assert!(actions[main_up_pos + 1..].iter().all(|a| a.is_up));
        assert!(
            (CHORD_MOD_LEAD_IN_MIN_MS..=CHORD_MOD_LEAD_IN_MAX_MS)
                .contains(&actions[main_down_pos].delay_ms)
        );
        assert!(
            (CHORD_MOD_TRAIL_OUT_MIN_MS..=CHORD_MOD_TRAIL_OUT_MAX_MS)
                .contains(&actions[main_up_pos + 1].delay_ms)
        );
    }

    // Word-boundary IKI should be longer on average than alternating-hand intra-word IKI,
    // and per-session WPM persona multiplier should produce spread across sessions.
    let phrase = "the quick brown fox jumps over the lazy dog and types fast";
    let mut wb_ikis = Vec::new();
    let mut intra_ikis = Vec::new();
    let mut total_durations = Vec::new();

    for seed in 1..=30u64 {
        let mult = session_wpm_multiplier(seed);
        assert!((0.85..=1.18).contains(&mult));

        let actions = plan_type_text(phrase, seed);
        let mut active: HashMap<KeySpec, u64> = HashMap::new();
        let mut char_downs: Vec<(char, u64)> = Vec::new();
        let mut t = 0u64;

        for a in &actions {
            t += a.delay_ms;
            if !a.is_up {
                assert!(active.insert(a.key.clone(), t).is_none());
                if let KeySpec::Char(ch) = a.key {
                    char_downs.push((ch, t));
                }
            } else {
                let down_t = active.remove(&a.key).expect("balanced release");
                if matches!(a.key, KeySpec::Char(_)) {
                    let dwell = t - down_t;
                    assert!((MIN_KEY_DWELL_MS..=MAX_KEY_DWELL_MS).contains(&dwell));
                }
            }
        }
        assert!(active.is_empty());
        total_durations.push(t);

        for w in char_downs.windows(2) {
            let iki = w[1].1.saturating_sub(w[0].1);
            if w[0].0 == ' ' && w[1].0.is_ascii_alphabetic() {
                wb_ikis.push(iki as f64);
            } else if w[0].0.is_ascii_alphabetic() && w[1].0.is_ascii_alphabetic() {
                intra_ikis.push(iki as f64);
            }
        }
    }

    let wb_mean = wb_ikis.iter().sum::<f64>() / wb_ikis.len() as f64;
    let intra_mean = intra_ikis.iter().sum::<f64>() / intra_ikis.len() as f64;
    assert!(
        wb_mean > intra_mean + 10.0,
        "expected word-boundary IKI ({wb_mean:.1}ms) > intra-word IKI ({intra_mean:.1}ms)"
    );

    let min_dur = *total_durations.iter().min().unwrap();
    let max_dur = *total_durations.iter().max().unwrap();
    assert!(
        (max_dur as f64) / (min_dur as f64) > 1.18,
        "expected per-session WPM persona spread in total duration ({min_dur}ms..{max_dur}ms)"
    );
}

/// Verifies full Linux `EV_KEY` scancode table coverage across all printable ASCII,
/// control keys, navigation keys, function keys, and modifiers (runs on Windows too!).
#[test]
fn linux_ev_key_scancode_table_covers_all_ascii_and_named_keys() {
    // Every printable ASCII byte `0x20..=0x7E` must resolve to a valid non-zero Linux EV_KEY.
    for b in 0x20u8..=0x7Eu8 {
        let ch = b as char;
        let (code, _shift) = lookup_linux_char_keycode(ch)
            .unwrap_or_else(|| panic!("missing Linux EV_KEY mapping for ASCII char '{ch}'"));
        assert!(code > 0 && code <= 127, "invalid Linux keycode {code} for '{ch}'");
    }
    assert_eq!(lookup_linux_char_keycode('\n'), Some((0x1C, false)));
    assert_eq!(lookup_linux_char_keycode('\t'), Some((0x0F, false)));

    // Named keys & extended keys must resolve to exact Linux `input-event-codes.h` values.
    let expected_named = [
        ("Escape", 1),
        ("Backspace", 14),
        ("Tab", 15),
        ("Enter", 28),
        ("Control", 29),
        ("Shift", 42),
        ("ShiftRight", 54),
        ("Alt", 56),
        ("Space", 57),
        ("CapsLock", 58),
        ("F1", 59),
        ("F10", 68),
        ("F11", 87),
        ("F12", 88),
        ("Home", KEY_HOME),
        ("ArrowUp", KEY_UP),
        ("ArrowLeft", KEY_LEFT),
        ("ArrowRight", KEY_RIGHT),
        ("End", KEY_END),
        ("ArrowDown", KEY_DOWN),
        ("Delete", KEY_DELETE),
        ("Meta", KEY_LEFTMETA),
    ];
    for (name, expected_code) in expected_named {
        let (code, shift) = lookup_linux_named_keycode(name)
            .unwrap_or_else(|| panic!("missing Linux EV_KEY mapping for named key '{name}'"));
        assert_eq!(code, expected_code, "wrong Linux keycode for '{name}'");
        assert!(!shift, "named key '{name}' should not require auto-shift");
    }

    // Non-ASCII characters return None from hardware EV_KEY table (handled via keysym/IME fallback).
    assert_eq!(lookup_linux_keycode(&KeySpec::Char('ệ')), None);
    assert_eq!(lookup_linux_keycode(&KeySpec::Char('中')), None);
}

#[cfg(windows)]
#[test]
fn win32_unicode_fallback_vs_ascii_scancode_and_interference_math() {
    use super::win32::{
        check_user_interference, resolve_key_dispatch, KeyDispatchMode,
        USER_INTERFERENCE_THRESHOLD_PX,
    };

    // Full printable ASCII uses hardware KEYEVENTF_SCANCODE, never KEYEVENTF_UNICODE.
    for b in 0x20u8..=0x7Eu8 {
        let ch = b as char;
        let mode = resolve_key_dispatch(&KeySpec::Char(ch))
            .unwrap_or_else(|| panic!("missing dispatch for ASCII '{ch}'"));
        assert!(
            matches!(mode, KeyDispatchMode::Scancode { scancode, .. } if scancode != 0),
            "ASCII '{ch}' must use hardware scancode, got {mode:?}"
        );
    }

    // Vietnamese & CJK & emoji fall back cleanly to KEYEVENTF_UNICODE UTF-16 units.
    for ch in ['ế', 'ư', 'đ', 'ộ', '中', '日', '한', '🔥'] {
        let mode = resolve_key_dispatch(&KeySpec::Char(ch))
            .unwrap_or_else(|| panic!("missing Unicode fallback for '{ch}'"));
        let mut expected_buf = [0u16; 2];
        let expected_units = ch.encode_utf16(&mut expected_buf).to_vec();
        assert_eq!(
            mode,
            KeyDispatchMode::Unicode {
                utf16_units: expected_units
            },
            "expected KEYEVENTF_UNICODE fallback for '{ch}'"
        );
    }

    // User interference guard exact boundary check (80px).
    assert_eq!(USER_INTERFERENCE_THRESHOLD_PX, 80.0);
    assert!(check_user_interference(500, 500, 580, 500).is_ok()); // exactly 80.0px
    assert!(check_user_interference(500, 500, 500, 420).is_ok()); // exactly 80.0px
    assert!(check_user_interference(500, 500, 581, 500).is_err()); // 81.0px -> abort
    assert!(check_user_interference(500, 500, 443, 443).is_err()); // ~80.61px -> abort
}
