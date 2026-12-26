//! Pre-launch / engine-boundary fingerprint sanitizer — parity port of
//! `sanitize_fingerprint_config()` in the desktop launcher and Node/Python SDKs.
//!
//! Guarantees that every profile reaching `chrome.exe` (including legacy saved
//! profiles, third-party imports, or raw upstream templates) satisfies all
//! anti-bot / Chromium 159 invariants without breaking idempotency.

use serde_json::{json, Map, Value};

use crate::auto_resolve::align_speech_default_voice_for_host;
use crate::languages::{accept_language_header, chrome_languages};
use crate::profile::{config_claims_linux_desktop, config_claims_mobile};
use crate::randomize::{drop_windows11_webgpu_features, normalize_platform};

/// Margin subtracted from `screen.avail_height` when clamping desktop `window.outer_height`.
/// Windows 1.25x host DPR DIP round-trip inflates non-maximized `outerHeight` by +1..+2 DIPs
/// (`req % 4 in {0,3}` -> +2; `req % 4 in {1,2}` -> +1), so `avail_height - 2` guarantees
/// `window.outerHeight <= screen.availHeight` across 1.0x..2.0x DPR for all `avail_height mod 4`.
pub const DESKTOP_OUTER_HEIGHT_MARGIN: i64 = 2;

/// Desktop WebGPU compression prefix impossible on mobile Qualcomm Adreno GPUs.
pub const ADRENO_DESKTOP_WEBGPU_PREFIX: &str = "texture-compression-bc";

/// Desktop WebGL compressed texture extensions impossible on mobile Qualcomm Adreno GPUs.
pub const ADRENO_DESKTOP_WEBGL_EXTENSIONS: &[&str] = &[
    "WEBGL_compressed_texture_s3tc",
    "WEBGL_compressed_texture_s3tc_srgb",
    "EXT_texture_compression_bptc",
    "EXT_texture_compression_rgtc",
];

/// Default Chromium 159 GREASE brand/version backfilled on Android profiles that omit them.
pub const ANDROID_GREASE_BRAND: &str = "Not/A)Brand";
pub const ANDROID_GREASE_VERSION: &str = "8";
pub const ANDROID_GREASE_FULL_VERSION: &str = "8.0.0.0";

fn as_finite_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(|x| x.as_f64()).filter(|n| n.is_finite())
}

fn as_int(v: Option<&Value>) -> i64 {
    v.and_then(|x| x.as_i64().or_else(|| x.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)))
        .unwrap_or(0)
}

fn is_mobile_or_android(cfg: &Value) -> bool {
    if config_claims_mobile(cfg) {
        return true;
    }
    cfg.pointer("/navigator/platform")
        .and_then(|v| v.as_str())
        .is_some_and(|p| normalize_platform(p) == "Android")
}

fn is_linux_desktop(cfg: &Value) -> bool {
    if is_mobile_or_android(cfg) {
        return false;
    }
    if config_claims_linux_desktop(cfg) {
        return true;
    }
    cfg.pointer("/navigator/user_agent")
        .and_then(|v| v.as_str())
        .is_some_and(|ua| ua.to_ascii_lowercase().contains("x11; linux"))
}

fn is_windows_desktop(cfg: &Value) -> bool {
    if is_mobile_or_android(cfg) {
        return false;
    }
    if cfg
        .pointer("/navigator/platform")
        .and_then(|v| v.as_str())
        .is_some_and(|p| normalize_platform(p) == "Windows")
    {
        return true;
    }
    cfg.pointer("/navigator/user_agent")
        .and_then(|v| v.as_str())
        .is_some_and(|ua| ua.to_ascii_lowercase().contains("windows nt"))
}

fn is_mac_desktop(cfg: &Value) -> bool {
    if is_mobile_or_android(cfg) {
        return false;
    }
    if cfg
        .pointer("/navigator/platform")
        .and_then(|v| v.as_str())
        .is_some_and(|p| normalize_platform(p) == "macOS")
    {
        return true;
    }
    cfg.pointer("/navigator/user_agent")
        .and_then(|v| v.as_str())
        .is_some_and(|ua| ua.to_ascii_lowercase().contains("macintosh"))
}

fn is_adreno_gpu(cfg: &Value) -> bool {
    if let Some(gl) = cfg.get("webgl").and_then(|v| v.as_object()) {
        let renderer = gl
            .get("renderer")
            .or_else(|| gl.get("unmasked_renderer"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let vendor = gl
            .get("vendor")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if renderer.contains("adreno") || vendor.contains("qualcomm") {
            return true;
        }
    }
    if let Some(wgpu) = cfg.get("webgpu").and_then(|v| v.as_object()) {
        let vendor = wgpu
            .get("vendor")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let arch = wgpu
            .get("architecture")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if vendor == "qualcomm" || arch.starts_with("adreno") {
            return true;
        }
    }
    false
}

fn is_desktop_battery_state(b: &Map<String, Value>) -> bool {
    b.get("charging").and_then(|v| v.as_bool()) == Some(true)
        && as_finite_f64(b.get("level")) == Some(1.0)
        && as_finite_f64(b.get("charging_time")) == Some(0.0)
}

fn is_non_laptop_desktop(cfg: &Value) -> bool {
    if is_mobile_or_android(cfg) {
        return false;
    }
    if is_mac_desktop(cfg) {
        return true;
    }
    let Some(bat) = cfg.get("battery").and_then(|v| v.as_object()) else {
        return false;
    };
    if bat.get("laptop").and_then(|v| v.as_bool()) == Some(false) {
        return true;
    }
    bat.get("laptop").and_then(|v| v.as_bool()) != Some(true) && is_desktop_battery_state(bat)
}

fn windows_major_version(cfg: &Value) -> Option<u32> {
    let ver = ["/client_hints/platform_version", "/navigator/platform_version"]
        .iter()
        .filter_map(|p| cfg.pointer(p)?.as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())?;
    let head = ver.split('.').next()?;
    if !head.is_empty() && head.bytes().all(|b| b.is_ascii_digit()) {
        head.parse().ok()
    } else {
        None
    }
}

/// Minimum Windows taskbar height: 48px on Windows 11 (`major >= 13`), 40px on Windows 10.
pub fn windows_min_taskbar_height(cfg: &Value) -> i64 {
    match windows_major_version(cfg) {
        Some(m) if m >= 13 => 48,
        _ => 40,
    }
}

fn is_desktop_adreno_webgl_ext(ext: &str) -> bool {
    let lower = ext.to_ascii_lowercase();
    lower.starts_with("webgl_compressed_texture_s3tc")
        || ADRENO_DESKTOP_WEBGL_EXTENSIONS
            .iter()
            .any(|e| e.eq_ignore_ascii_case(ext))
}

fn is_infinity_string(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "infinity" | "+infinity" | "-infinity" | "inf" | "+inf" | "-inf"
    )
}

fn ensure_obj<'a>(cfg: &'a mut Value, key: &str) -> Option<&'a mut Map<String, Value>> {
    let obj = cfg.as_object_mut()?;
    let slot = obj
        .entry(key)
        .or_insert_with(|| Value::Object(Map::new()));
    if !slot.is_object() {
        *slot = Value::Object(Map::new());
    }
    slot.as_object_mut()
}

/// Mutates `config` in place to enforce all fingerprint integrity invariants.
/// Idempotent: returns `true` if any field was modified, `false` otherwise.
pub fn sanitize_fingerprint_config(config: &mut Value) -> bool {
    sanitize_fingerprint_config_for_host(config, crate::host::host_os_name())
}

/// Same as [`sanitize_fingerprint_config`] with an explicit `host_os` for
/// deterministic same-OS vs cross-OS speech voice ordering.
pub fn sanitize_fingerprint_config_for_host(config: &mut Value, host_os: &str) -> bool {
    if !config.is_object() {
        return false;
    }
    let mut changed = false;
    let mobile = is_mobile_or_android(config);
    let adreno = mobile && is_adreno_gpu(config);

    // 1. WebGPU: strip null limits, remove 0/0 subgroups (+ subgroup features), fix RDNA-2 (64,64)->(32,64),
    //    and strip Win11-only WebGPU features on Win10 profiles.
    if let Some(wgpu) = config.get_mut("webgpu").and_then(|v| v.as_object_mut()) {
        if let Some(limits) = wgpu.get_mut("limits").and_then(|v| v.as_object_mut()) {
            let before = limits.len();
            limits.retain(|_, v| !v.is_null());
            if limits.len() != before {
                changed = true;
            }
        }

        let min_sg = as_finite_f64(wgpu.get("subgroupMinSize"));
        let max_sg = as_finite_f64(wgpu.get("subgroupMaxSize"));
        if min_sg.is_some_and(|n| n <= 0.0) || max_sg.is_some_and(|n| n <= 0.0) {
            if wgpu.remove("subgroupMinSize").is_some() {
                changed = true;
            }
            if wgpu.remove("subgroupMaxSize").is_some() {
                changed = true;
            }
            if let Some(feats) = wgpu.get_mut("features").and_then(|v| v.as_array_mut()) {
                let before = feats.len();
                feats.retain(|f| {
                    !matches!(f.as_str(), Some("subgroups" | "subgroup-size-control"))
                });
                if feats.len() != before {
                    changed = true;
                }
            }
        } else if wgpu
            .get("architecture")
            .and_then(|v| v.as_str())
            .is_some_and(|a| a.eq_ignore_ascii_case("rdna-2"))
            && min_sg == Some(64.0)
            && max_sg == Some(64.0)
        {
            wgpu.insert("subgroupMinSize".into(), json!(32));
            changed = true;
        }
    }
    if drop_windows11_webgpu_features(config) {
        changed = true;
    }

    // 2. Mobile Adreno: strip desktop WebGPU BC compression and desktop WebGL S3TC/BPTC/RGTC extensions.
    if adreno {
        if let Some(feats) = config
            .pointer_mut("/webgpu/features")
            .and_then(|v| v.as_array_mut())
        {
            let before = feats.len();
            feats.retain(|f| {
                !f.as_str().is_some_and(|s| {
                    s.to_ascii_lowercase()
                        .starts_with(ADRENO_DESKTOP_WEBGPU_PREFIX)
                })
            });
            if feats.len() != before {
                changed = true;
            }
        }
        if let Some(gl) = config.get_mut("webgl").and_then(|v| v.as_object_mut()) {
            for key in ["extensions", "extensions_v2"] {
                if let Some(list) = gl.get_mut(key).and_then(|v| v.as_array_mut()) {
                    let before = list.len();
                    list.retain(|e| !e.as_str().is_some_and(is_desktop_adreno_webgl_ext));
                    if list.len() != before {
                        changed = true;
                    }
                }
            }
        }
    }

    // 3. Mobile Android required metadata backfill: navigator.vendor, client_hints.grease_*,
    //    screen.color_gamut, navigator.languages / accept_language / icu_locale, and 60-voice speech.
    if mobile {
        let mut raw_lang = String::new();
        let mut effective_lang = "en-US".to_string();

        if let Some(nav) = ensure_obj(config, "navigator") {
            let missing_vendor = nav
                .get("vendor")
                .and_then(|v| v.as_str())
                .map_or(true, |s| s.trim().is_empty());
            if missing_vendor {
                nav.insert("vendor".into(), Value::String("Google Inc.".into()));
                changed = true;
            }

            raw_lang = nav
                .get("language")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if raw_lang.is_empty() {
                nav.insert("language".into(), Value::String("en-US".into()));
                effective_lang = "en-US".to_string();
                changed = true;
            } else if raw_lang.eq_ignore_ascii_case("auto") {
                // Keep "auto" sentinel intact for pre-resolve callers while backfilling concrete defaults.
                effective_lang = "en-US".to_string();
            } else {
                effective_lang = raw_lang.clone();
            }

            let derived_langs = chrome_languages(&effective_lang);
            let missing_langs = nav
                .get("languages")
                .and_then(|v| v.as_array())
                .map_or(true, |a| a.is_empty());
            if missing_langs {
                nav.insert("languages".into(), json!(derived_langs));
                changed = true;
            }
            let missing_accept = nav
                .get("accept_language")
                .and_then(|v| v.as_str())
                .map_or(true, |s| s.trim().is_empty());
            if missing_accept {
                let basis: Vec<String> = nav
                    .get("languages")
                    .and_then(|v| v.as_array())
                    .and_then(|a| {
                        a.iter()
                            .map(|x| x.as_str().map(String::from))
                            .collect::<Option<Vec<_>>>()
                    })
                    .filter(|v| !v.is_empty())
                    .unwrap_or(derived_langs);
                nav.insert(
                    "accept_language".into(),
                    Value::String(accept_language_header(&basis)),
                );
                changed = true;
            }
        }

        if let Some(ch) = ensure_obj(config, "client_hints") {
            if ch
                .get("grease_brand")
                .and_then(|v| v.as_str())
                .map_or(true, |s| s.trim().is_empty())
            {
                ch.insert("grease_brand".into(), Value::String(ANDROID_GREASE_BRAND.into()));
                changed = true;
            }
            if ch
                .get("grease_version")
                .and_then(|v| v.as_str())
                .map_or(true, |s| s.trim().is_empty())
            {
                ch.insert("grease_version".into(), Value::String(ANDROID_GREASE_VERSION.into()));
                changed = true;
            }
            if ch
                .get("grease_full_version")
                .and_then(|v| v.as_str())
                .map_or(true, |s| s.trim().is_empty())
            {
                let gv = ch
                    .get("grease_version")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(ANDROID_GREASE_VERSION);
                let full = if gv.contains('.') {
                    gv.to_string()
                } else {
                    format!("{gv}.0.0.0")
                };
                ch.insert("grease_full_version".into(), Value::String(full));
                changed = true;
            }
        }

        if let Some(scr) = config.get_mut("screen").and_then(|v| v.as_object_mut()) {
            if scr
                .get("color_gamut")
                .and_then(|v| v.as_str())
                .map_or(true, |s| s.trim().is_empty())
            {
                scr.insert("color_gamut".into(), Value::String("srgb".into()));
                changed = true;
            }
        }

        if config
            .get("icu_locale")
            .and_then(|v| v.as_str())
            .map_or(true, |s| s.trim().is_empty())
        {
            if let Some(obj) = config.as_object_mut() {
                obj.insert("icu_locale".into(), Value::String(effective_lang.clone()));
                changed = true;
            }
        }

        // Seed 60-voice Android catalog if absent/empty even when navigator.language is still "auto".
        let has_voices = config
            .pointer("/speech/voices")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
        if !has_voices {
            if raw_lang.eq_ignore_ascii_case("auto") {
                if let Some(slot) = config.pointer_mut("/navigator/language") {
                    *slot = Value::String(effective_lang);
                }
                if align_speech_default_voice_for_host(config, host_os) {
                    changed = true;
                }
                if let Some(slot) = config.pointer_mut("/navigator/language") {
                    *slot = Value::String(raw_lang);
                }
            } else if align_speech_default_voice_for_host(config, host_os) {
                changed = true;
            }
        }
    }

    // Align speech voices whenever concrete navigator.language + voices exist.
    if align_speech_default_voice_for_host(config, host_os) {
        changed = true;
    }

    // 4. Float32 DPR noise rounding (e.g. 2.549999952316284 -> 2.55; preserves exact 1.0625 / 2.625).
    if let Some(scr) = config.get_mut("screen").and_then(|v| v.as_object_mut()) {
        if let Some(dpr) = as_finite_f64(scr.get("device_pixel_ratio")).filter(|&v| v > 0.0) {
            let rounded = (dpr * 10_000.0).round() / 10_000.0;
            if (rounded - dpr).abs() > 1e-12 {
                let val = if rounded.fract() == 0.0 {
                    json!(rounded as i64)
                } else {
                    json!(rounded)
                };
                scr.insert("device_pixel_ratio".into(), val);
                changed = true;
            }
        }
    }

    // 5. Battery "Infinity" string cleanup & ignored connection.save_data strip.
    if let Some(bat) = config.get_mut("battery").and_then(|v| v.as_object_mut()) {
        for key in ["charging_time", "discharging_time"] {
            let is_inf = bat
                .get(key)
                .and_then(|v| v.as_str())
                .is_some_and(is_infinity_string);
            if is_inf {
                bat.insert(key.into(), Value::Null);
                changed = true;
            }
        }
    }
    if let Some(conn) = config.get_mut("connection").and_then(|v| v.as_object_mut()) {
        if conn.remove("save_data").is_some() {
            changed = true;
        }
    }

    // 6. Clamp navigator.max_touch_points = 0 on non-laptop desktop profiles.
    if is_non_laptop_desktop(config) {
        if let Some(nav) = config.get_mut("navigator").and_then(|v| v.as_object_mut()) {
            if as_finite_f64(nav.get("max_touch_points")).is_some_and(|n| n > 0.0) {
                nav.insert("max_touch_points".into(), json!(0));
                changed = true;
            }
        }
    }

    // 7. Enforce webauthn.uvpa = false on Linux desktop profiles.
    if is_linux_desktop(config) {
        if let Some(wa) = ensure_obj(config, "webauthn") {
            if wa.get("uvpa").and_then(|v| v.as_bool()) != Some(false) {
                wa.insert("uvpa".into(), Value::Bool(false));
                changed = true;
            }
        }
    }

    // 8. Enforce OS taskbar/Dock insets and window.outer_* <= screen.avail_* geometry invariants.
    let win_desktop = is_windows_desktop(config);
    let mac_desktop = is_mac_desktop(config);
    let lin_desktop = is_linux_desktop(config);
    let min_win_taskbar = if win_desktop {
        windows_min_taskbar_height(config)
    } else {
        40
    };

    let screen_bounds: Option<(i64, i64)> = if let Some(scr) = config.get_mut("screen").and_then(|v| v.as_object_mut()) {
        let w = as_int(scr.get("width"));
        let h = as_int(scr.get("height"));
        if w > 0 && h > 0 {
            let raw_aw = as_int(scr.get("avail_width"));
            let aw = if raw_aw > 0 { raw_aw.min(w) } else { w };
            if raw_aw > w || (scr.contains_key("avail_width") && raw_aw <= 0) {
                scr.insert("avail_width".into(), json!(aw));
                changed = true;
            }

            let mut avail_top = as_int(scr.get("avail_top"));
            if avail_top < 0 || avail_top >= h {
                avail_top = 0;
                scr.insert("avail_top".into(), json!(0));
                changed = true;
            }

            let raw_ah = as_int(scr.get("avail_height"));
            let mut ah = if raw_ah > 0 { raw_ah.min(h) } else { h };
            if raw_ah > h || (scr.contains_key("avail_height") && raw_ah <= 0) {
                scr.insert("avail_height".into(), json!(ah));
                changed = true;
            }

            if !mobile {
                if win_desktop {
                    if h - ah < min_win_taskbar {
                        ah = (h - min_win_taskbar).max(1);
                        scr.insert("avail_height".into(), json!(ah));
                        scr.entry("avail_width".to_string()).or_insert_with(|| json!(aw));
                        changed = true;
                    }
                } else if mac_desktop {
                    if avail_top < 24 {
                        avail_top = 25;
                        scr.insert("avail_top".into(), json!(avail_top));
                        changed = true;
                    }
                    if avail_top + ah >= h {
                        ah = (h - avail_top - 56).max(1);
                        scr.insert("avail_height".into(), json!(ah));
                        scr.entry("avail_width".to_string()).or_insert_with(|| json!(aw));
                        changed = true;
                    }
                } else if lin_desktop && h - ah < 24 {
                    ah = (h - 32).max(1);
                    scr.insert("avail_height".into(), json!(ah));
                    scr.entry("avail_width".to_string()).or_insert_with(|| json!(aw));
                    changed = true;
                }
            }

            Some((aw, ah))
        } else {
            None
        }
    } else {
        None
    };

    if let (Some((aw, ah)), Some(win)) = (screen_bounds, config.get_mut("window").and_then(|v| v.as_object_mut())) {
        let ow = as_int(win.get("outer_width"));
        let oh = as_int(win.get("outer_height"));
        if ow > 0 && oh > 0 {
            let max_outer_h = if mobile {
                ah
            } else {
                (ah - DESKTOP_OUTER_HEIGHT_MARGIN).max(1)
            };
            let fit_ow = ow.min(aw);
            let fit_oh = oh.min(max_outer_h);
            let iw = as_int(win.get("inner_width"));
            let ih = as_int(win.get("inner_height"));
            let clamp_inner = |inner: i64, outer: i64, fitted: i64| -> i64 {
                if inner <= 0 {
                    return inner;
                }
                let shrunk = if fitted < outer {
                    fitted - (outer - inner).max(0)
                } else {
                    inner
                };
                shrunk.clamp(1, fitted)
            };
            let fit_iw = clamp_inner(iw, ow, fit_ow);
            let fit_ih = clamp_inner(ih, oh, fit_oh);
            if fit_ow != ow {
                win.insert("outer_width".into(), json!(fit_ow));
                changed = true;
            }
            if fit_oh != oh {
                win.insert("outer_height".into(), json!(fit_oh));
                changed = true;
            }
            if iw > 0 && fit_iw != iw {
                win.insert("inner_width".into(), json!(fit_iw));
                changed = true;
            }
            if ih > 0 && fit_ih != ih {
                win.insert("inner_height".into(), json!(fit_ih));
                changed = true;
            }
        }
    }

    changed
}
