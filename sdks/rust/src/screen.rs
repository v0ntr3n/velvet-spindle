//! Screen strategies — three modes matching the launcher's
//! `clamp_screen_to_real_display`:
//!
//! * `Profile` — keep whatever the fingerprint claims.
//! * `CapToHost` — macOS default. Scale screen/window down if the host is
//!   smaller than the FP claim; no-op on size otherwise.
//! * `UseHost` — Win/Linux default. Overwrite screen/window with the host
//!   display, keeping/deriving taskbar insets by profile OS.
//!
//! Non-profile modes sync `device_pixel_ratio` to the host scale when readable,
//! and in every mode a window bigger than its screen is fitted ([`fit_window_to_screen`]).

use serde_json::{json, Value};

use crate::host::{host_screen_scale, host_screen_size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenStrategy {
    Profile,
    CapToHost,
    UseHost,
}

/// Default screen mode for a `navigator.platform`, matching the launcher. A phone
/// keeps its own screen whatever its platform says: [`apply_screen_strategy`] leaves it.
pub fn default_screen_mode_for(platform: &str) -> ScreenStrategy {
    match crate::randomize::normalize_platform(platform) {
        "macOS" => ScreenStrategy::CapToHost,
        "Windows" | "Linux" => ScreenStrategy::UseHost,
        _ => ScreenStrategy::Profile,
    }
}

fn as_int(v: Option<&Value>) -> i64 {
    v.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

/// Apply `mode` to `cfg` in place. No-op for `Profile` or when the host size
/// can't be probed, and for a phone in every mode, as in the launcher (#131).
/// Returns `true` when a non-profile mode had a real host screen size available.
pub fn apply_screen_strategy(cfg: &mut Value, mode: ScreenStrategy) -> bool {
    if crate::profile::config_claims_mobile(cfg) {
        return false;
    }
    let host = if mode == ScreenStrategy::Profile {
        None
    } else {
        host_screen_size().map(|(w, h)| (w as i64, h as i64))
    };
    let scale = if mode == ScreenStrategy::Profile {
        None
    } else {
        host_screen_scale()
    };
    apply_screen_strategy_with_host(cfg, mode, host, scale)
}

/// Apply `mode` to `cfg` in place using an explicit host screen size and scale.
/// Returns `true` when `mode != Profile` and `host` was provided.
pub fn apply_screen_strategy_with_host(
    cfg: &mut Value,
    mode: ScreenStrategy,
    host: Option<(i64, i64)>,
    host_scale: Option<f64>,
) -> bool {
    if crate::profile::config_claims_mobile(cfg) {
        return false;
    }
    let applied_host = mode != ScreenStrategy::Profile && host.is_some();
    if let Some((hw, hh)) = host {
        match mode {
            ScreenStrategy::CapToHost => cap_to_host(cfg, hw, hh),
            ScreenStrategy::UseHost => use_host(cfg, hw, hh),
            ScreenStrategy::Profile => {}
        }
    }
    if mode != ScreenStrategy::Profile {
        if let Some(scale) = host_scale.filter(|s| s.is_finite() && *s > 0.0) {
            if let Some(scr) = cfg.get_mut("screen").and_then(|s| s.as_object_mut()) {
                scr.insert("device_pixel_ratio".into(), json!(scale));
            }
        }
    }
    fill_window_from_screen(cfg);
    fit_window_to_screen(cfg);
    applied_host
}

/// Derive a desktop `window` block from `screen` when `window` is missing or
/// names no positive outer dimensions — mirrors `fill_window_from_screen` in
/// `src-tauri/src/launch.rs`. Preserves extra keys such as `keep_focus`.
pub fn fill_window_from_screen(cfg: &mut Value) -> bool {
    if crate::profile::config_claims_mobile(cfg) {
        return false;
    }
    let Some(scr) = cfg.get("screen").and_then(|v| v.as_object()) else {
        return false;
    };
    let (w, h) = (as_int(scr.get("width")), as_int(scr.get("height")));
    if w <= 0 || h <= 0 {
        return false;
    }
    if let Some(win) = cfg.get("window").and_then(|v| v.as_object()) {
        if as_int(win.get("outer_width")) > 0 && as_int(win.get("outer_height")) > 0 {
            return false;
        }
    }
    let raw_aw = as_int(scr.get("avail_width"));
    let raw_ah = as_int(scr.get("avail_height"));
    let avail_w = (if raw_aw > 0 { raw_aw } else { w }).min(w).max(1);
    let avail_h = (if raw_ah > 0 { raw_ah } else { h }).min(h).max(1);
    let outer_h = (avail_h - crate::sanitize::DESKTOP_OUTER_HEIGHT_MARGIN).max(1);
    if !cfg.get("window").map(|w| w.is_object()).unwrap_or(false) {
        cfg["window"] = json!({});
    }
    let Some(win) = cfg.get_mut("window").and_then(|v| v.as_object_mut()) else {
        return false;
    };
    win.insert("outer_width".into(), json!(avail_w));
    win.insert("outer_height".into(), json!(outer_h));
    win.insert("inner_width".into(), json!(avail_w));
    win.insert("inner_height".into(), json!((outer_h - 87).max(1)));
    true
}

/// Fitted landscape window size for `--window-size=W,H` when `--shardx-real-screen`
/// is passed. Uses `window.outer_width`/`outer_height`, falling back to
/// `screen.avail_width` × `screen.avail_height - 2` (`DESKTOP_OUTER_HEIGHT_MARGIN`).
pub fn real_screen_window_size(cfg: &Value) -> Option<(i64, i64)> {
    if let Some(win) = cfg.get("window").and_then(|v| v.as_object()) {
        let (ow, oh) = (as_int(win.get("outer_width")), as_int(win.get("outer_height")));
        if ow > 0 && oh > 0 {
            return Some((ow, oh));
        }
    }
    if let Some(scr) = cfg.get("screen").and_then(|v| v.as_object()) {
        let (w, h) = (as_int(scr.get("width")), as_int(scr.get("height")));
        let (raw_aw, raw_ah) = (as_int(scr.get("avail_width")), as_int(scr.get("avail_height")));
        let aw = if raw_aw > 0 {
            if w > 0 { raw_aw.min(w) } else { raw_aw }
        } else {
            w
        };
        let ah = if raw_ah > 0 {
            if h > 0 { raw_ah.min(h) } else { raw_ah }
        } else {
            h
        };
        if aw > 0 && ah > 0 {
            return Some((aw, (ah - crate::sanitize::DESKTOP_OUTER_HEIGHT_MARGIN).max(1)));
        }
    }
    None
}

/// A window bigger than its screen's work area shrinks to fit (#215), as the launcher's
/// `fit_window_to_screen`: outer within avail, inner within outer, the browser's chrome kept.
pub fn fit_window_to_screen(cfg: &mut Value) -> bool {
    if crate::profile::config_claims_mobile(cfg) {
        return false;
    }
    let (Some(scr), Some(win)) = (cfg.get("screen"), cfg.get("window")) else { return false };
    let (w, h) = (as_int(scr.get("width")), as_int(scr.get("height")));
    let (ow, oh) = (as_int(win.get("outer_width")), as_int(win.get("outer_height")));
    if w <= 0 || h <= 0 || ow <= 0 || oh <= 0 {
        return false;
    }
    let avail = |k: &str, full: i64| Some(as_int(scr.get(k))).filter(|v| *v > 0).unwrap_or(full).min(full);
    let (aw, ah) = (avail("avail_width", w), avail("avail_height", h));
    let (iw, ih) = (as_int(win.get("inner_width")), as_int(win.get("inner_height")));
    // A side that does not fit takes the size the launcher derives for it (avail_height - 2
    // avoids Windows 1.25x DPR +2 DIP round-trip overflow when avail_height % 4 == 0).
    let max_oh = (ah - crate::sanitize::DESKTOP_OUTER_HEIGHT_MARGIN).max(1);
    let fit_ow = ow.min(aw);
    let fit_oh = if oh > max_oh { max_oh } else { oh };
    let inner = |i: i64, outer: i64, fitted: i64| {
        if i <= 0 {
            return i;
        }
        let shrunk = if fitted < outer { fitted - (outer - i).max(0) } else { i };
        shrunk.clamp(1, fitted)
    };
    let (fit_iw, fit_ih) = (inner(iw, ow, fit_ow), inner(ih, oh, fit_oh));
    if (fit_ow, fit_oh, fit_iw, fit_ih) == (ow, oh, iw, ih) {
        return false;
    }
    let Some(win) = cfg.get_mut("window").and_then(|v| v.as_object_mut()) else { return false };
    win.insert("outer_width".into(), json!(fit_ow));
    win.insert("outer_height".into(), json!(fit_oh));
    if iw > 0 {
        win.insert("inner_width".into(), json!(fit_iw));
    }
    if ih > 0 {
        win.insert("inner_height".into(), json!(fit_ih));
    }
    true
}

fn cap_to_host(cfg: &mut Value, hw: i64, hh: i64) {
    let Some(scr) = cfg.get("screen").and_then(|s| s.as_object()).cloned() else {
        return;
    };
    let fp_w = as_int(scr.get("width"));
    let fp_h = as_int(scr.get("height"));
    if fp_w <= 0 || fp_h <= 0 {
        return;
    }
    if hw >= fp_w && hh >= fp_h {
        return;
    }
    let ratio = (hw as f64 / fp_w as f64).min(hh as f64 / fp_h as f64);
    let scale = |v: i64| ((v as f64 * ratio).round() as i64).max(1);

    let fp_aw = {
        let v = as_int(scr.get("avail_width"));
        if v > 0 { v } else { fp_w }
    };
    let fp_ah = {
        let v = as_int(scr.get("avail_height"));
        if v > 0 { v } else { fp_h }
    };

    let scr_mut = cfg["screen"].as_object_mut().unwrap();
    scr_mut.insert("width".into(), json!(scale(fp_w)));
    scr_mut.insert("height".into(), json!(scale(fp_h)));
    scr_mut.insert("avail_width".into(), json!(scale(fp_aw)));
    scr_mut.insert("avail_height".into(), json!(scale(fp_ah)));

    if let Some(win) = cfg.get_mut("window").and_then(|w| w.as_object_mut()) {
        for k in ["outer_width", "inner_width", "outer_height", "inner_height"] {
            let v = as_int(win.get(k));
            if v > 0 {
                win.insert(k.into(), json!(scale(v)));
            }
        }
    }
}

fn use_host(cfg: &mut Value, hw: i64, hh: i64) {
    let claims_windows = cfg
        .get("navigator")
        .and_then(|n| n.get("platform"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .starts_with("win");
    let min_win_taskbar = if claims_windows {
        crate::sanitize::windows_min_taskbar_height(cfg)
    } else {
        40
    };
    if !cfg.get("screen").map(|s| s.is_object()).unwrap_or(false) {
        cfg["screen"] = json!({});
    }
    let scr = cfg["screen"].as_object_mut().unwrap();
    let fp_w = as_int(scr.get("width"));
    let fp_h = as_int(scr.get("height"));
    let fp_aw = as_int(scr.get("avail_width"));
    let fp_ah = as_int(scr.get("avail_height"));
    let inset_w = if fp_w > 0 && fp_aw > 0 { (fp_w - fp_aw).max(0) } else { 0 };
    let mut inset_h = if fp_h > 0 && fp_ah > 0 { (fp_h - fp_ah).max(0) } else { 0 };
    if inset_h == 0 && claims_windows {
        inset_h = min_win_taskbar;
    }
    let avail_w = (hw - inset_w).max(1);
    let avail_h = (hh - inset_h).max(1);

    scr.insert("width".into(), json!(hw));
    scr.insert("height".into(), json!(hh));
    scr.insert("avail_width".into(), json!(avail_w));
    scr.insert("avail_height".into(), json!(avail_h));

    if !cfg.get("window").map(|w| w.is_object()).unwrap_or(false) {
        cfg["window"] = json!({});
    }
    let win = cfg["window"].as_object_mut().unwrap();
    let outer_h = (avail_h - crate::sanitize::DESKTOP_OUTER_HEIGHT_MARGIN).max(1);
    win.insert("outer_width".into(), json!(avail_w));
    win.insert("outer_height".into(), json!(outer_h));
    win.insert("inner_width".into(), json!(avail_w));
    win.insert("inner_height".into(), json!((outer_h - 87).max(1)));
}

#[cfg(test)]
mod fit_tests {
    use super::*;

    fn screen() -> Value {
        json!({ "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1032 })
    }

    /// #215: the window the issue saw on a 1920x1080 screen.
    #[test]
    fn a_window_bigger_than_its_screen_is_fitted_in_the_profile_mode_too() {
        let mut cfg = json!({ "screen": screen(), "window": {
            "outer_width": 2560, "outer_height": 1391, "inner_width": 2560, "inner_height": 1304, "keep_focus": true } });
        apply_screen_strategy(&mut cfg, ScreenStrategy::Profile);
        assert_eq!(cfg["window"], json!({
            "outer_width": 1920, "outer_height": 1030, "inner_width": 1920, "inner_height": 943, "keep_focus": true }));
        assert!(!fit_window_to_screen(&mut cfg), "a fitted window stays");
    }

    #[test]
    fn a_window_that_fits_and_a_phone_are_left_alone() {
        let mut fits = json!({ "screen": screen(), "window": {
            "outer_width": 1280, "outer_height": 800, "inner_width": 1280, "inner_height": 713 } });
        let before = fits.clone();
        assert!(!fit_window_to_screen(&mut fits));
        assert_eq!(fits, before);
        let mut phone = json!({ "client_hints": { "mobile": true }, "screen": { "width": 412, "height": 892 },
                                "window": { "outer_width": 980, "outer_height": 1800 } });
        assert!(!fit_window_to_screen(&mut phone));
        assert_eq!(phone["window"]["outer_width"], 980);
    }

    #[test]
    fn use_host_preserves_windows_taskbar_and_syncs_dpr() {
        let mut cfg = json!({
            "navigator": { "platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
            "screen": { "width": 2048, "height": 1280, "avail_width": 2048, "avail_height": 1232, "device_pixel_ratio": 1.25 },
            "window": { "outer_width": 2048, "outer_height": 1231, "inner_width": 2048, "inner_height": 1144 }
        });
        apply_screen_strategy_with_host(&mut cfg, ScreenStrategy::UseHost, Some((1920, 1080)), Some(1.0));
        assert_eq!(cfg["screen"]["width"], 1920);
        assert_eq!(cfg["screen"]["height"], 1080);
        assert_eq!(cfg["screen"]["avail_height"], 1032);
        assert_eq!(cfg["screen"]["device_pixel_ratio"], 1.0);
        assert_eq!(cfg["window"]["outer_height"], 1030);
    }

    #[test]
    fn use_host_defaults_windows_taskbar_to_40_when_absent() {
        let mut cfg = json!({
            "navigator": { "platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
            "screen": { "width": 1920, "height": 1080, "device_pixel_ratio": 1.25 }
        });
        apply_screen_strategy_with_host(&mut cfg, ScreenStrategy::UseHost, Some((1920, 1080)), Some(1.0));
        assert_eq!(cfg["screen"]["avail_height"], 1040);
        assert_eq!(cfg["screen"]["device_pixel_ratio"], 1.0);
    }

    #[test]
    fn use_host_leaves_linux_without_taskbar_and_syncs_dpr() {
        let mut cfg = json!({
            "navigator": { "platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)" },
            "screen": { "width": 1808, "height": 1017, "avail_width": 1808, "avail_height": 1017, "device_pixel_ratio": 1.0625 }
        });
        apply_screen_strategy_with_host(&mut cfg, ScreenStrategy::UseHost, Some((1440, 900)), Some(1.0));
        assert_eq!(cfg["screen"]["width"], 1440);
        assert_eq!(cfg["screen"]["avail_height"], 900);
        assert_eq!(cfg["screen"]["device_pixel_ratio"], 1.0);
    }

    #[test]
    fn cap_to_host_syncs_dpr_without_shrinking_when_host_is_larger() {
        let mut cfg = json!({
            "navigator": { "platform": "macOS", "user_agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" },
            "screen": { "width": 1440, "height": 900, "avail_width": 1440, "avail_height": 875, "device_pixel_ratio": 2.0 },
            "window": { "outer_width": 1440, "outer_height": 874, "inner_width": 1440, "inner_height": 787 }
        });
        apply_screen_strategy_with_host(&mut cfg, ScreenStrategy::CapToHost, Some((2560, 1440)), Some(1.0));
        assert_eq!(cfg["screen"]["width"], 1440);
        assert_eq!(cfg["screen"]["avail_height"], 875);
        assert_eq!(cfg["screen"]["device_pixel_ratio"], 1.0);
    }

    #[test]
    fn profile_and_mobile_keep_screen_and_dpr() {
        let mut win = json!({
            "navigator": { "platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
            "screen": { "width": 2048, "height": 1280, "avail_width": 2048, "avail_height": 1232, "device_pixel_ratio": 1.25 },
            "window": { "outer_width": 2048, "outer_height": 1230, "inner_width": 2048, "inner_height": 1143 }
        });
        let before = win.clone();
        apply_screen_strategy_with_host(&mut win, ScreenStrategy::Profile, Some((1920, 1080)), Some(1.0));
        assert_eq!(win, before);

        let mut phone = json!({
            "navigator": { "platform": "Linux armv81", "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/158.0.0.0 Mobile" },
            "client_hints": { "mobile": true, "platform": "Android" },
            "screen": { "width": 412, "height": 892, "avail_width": 412, "avail_height": 892, "device_pixel_ratio": 3.5 },
            "window": { "outer_width": 412, "outer_height": 892, "inner_width": 412, "inner_height": 806 }
        });
        let before_phone = phone.clone();
        apply_screen_strategy_with_host(&mut phone, ScreenStrategy::UseHost, Some((1920, 1080)), Some(1.0));
        apply_screen_strategy_with_host(&mut phone, ScreenStrategy::CapToHost, Some((1920, 1080)), Some(1.0));
        assert_eq!(phone, before_phone);
    }

    #[test]
    fn fill_window_from_screen_and_real_screen_window_size() {
        let mut cfg = json!({
            "navigator": { "platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)" },
            "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1080 },
            "window": { "keep_focus": true }
        });
        assert!(fill_window_from_screen(&mut cfg));
        assert_eq!(
            cfg["window"],
            json!({ "keep_focus": true, "outer_width": 1920, "outer_height": 1078, "inner_width": 1920, "inner_height": 991 })
        );
        assert!(!fill_window_from_screen(&mut cfg), "already populated window stays");
        assert_eq!(real_screen_window_size(&cfg), Some((1920, 1078)));
        assert_eq!(
            real_screen_window_size(&json!({ "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1040 } })),
            Some((1920, 1038))
        );
        assert!(apply_screen_strategy_with_host(&mut cfg.clone(), ScreenStrategy::UseHost, Some((1920, 1080)), Some(1.0)));
        assert!(!apply_screen_strategy_with_host(&mut cfg.clone(), ScreenStrategy::UseHost, None, None));
        assert!(!apply_screen_strategy_with_host(&mut cfg.clone(), ScreenStrategy::Profile, Some((1920, 1080)), Some(1.0)));
    }
}
