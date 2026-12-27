// User-managed Fingerprint Library.
//
// Each entry is a full FingerprintConfig JSON stored under
// `$CONFIG/shardx-launcher/fingerprints/<id>.json`.  The GPU select in
// the profile editor pulls its options from here — i.e. the user can
// curate which GPUs/devices show up by importing their own JSON files
// (or by deleting bundled ones).
//
// On first run we seed the directory with the bundled gpu presets so
// the launcher is usable out of the box.

use crate::space::profile;
use crate::store;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::path::PathBuf;

/// Minimum OS taskbar/panel insets (CSS px) enforced for desktop profiles.
const WIN10_MIN_TASKBAR_PX: i64 = 40;
const WIN11_MIN_TASKBAR_PX: i64 = 48;
const LINUX_MIN_PANEL_PX: i64 = 28;
const MACOS_MIN_MENUBAR_PX: i64 = 24;
const MACOS_DEFAULT_MENUBAR_PX: i64 = 25;
const MACOS_DEFAULT_DOCK_PX: i64 = 60;
const DEFAULT_DESKTOP_CHROME_HEIGHT_PX: i64 = 87;

/// Minimum safe margin below `screen.avail_height` for desktop `window.outer_height`.
/// At 1.25x Windows host DPR, Win32 DIP<->px window frame round-trip inflates
/// `outerHeight` by +1..+2 DIPs (`req % 4 in {0, 3}` -> +2; `{1, 2}` -> +1), so
/// `avail_height - 1` overflows (`825 > 824`, `817 > 816`, `1033 > 1032`), while
/// `<= avail_height - 2` guarantees `window.outerHeight <= screen.availHeight`
/// across all DPRs (1.0x..2.0x) and all `avail_height mod 4`.
pub(crate) const DESKTOP_WINDOW_OUTER_HEIGHT_MAX_MARGIN_PX: i64 = 2;

/// Recommended margin below `screen.avail_height` when deriving or clamping a
/// desktop window height: leaves a 2px cushion so `screenY + outerHeight <= availHeight`
/// holds across all DPRs (1.0x..2.0x).
pub(crate) const DESKTOP_WINDOW_OUTER_HEIGHT_DERIVED_MARGIN_PX: i64 = 4;

/// WebGPU limit keys present in some upstream templates that ShardX's `profile_loader.cc`
/// does not parse (or leaves `null`).
const UNPARSED_WEBGPU_LIMIT_KEYS: &[&str] = &[
    "maxImmediateSize",
    "maxInterStageShaderComponents",
    "maxStorageBuffersInVertexStage",
    "maxStorageTexturesInVertexStage",
    "maxStorageBuffersInFragmentStage",
    "maxStorageTexturesInFragmentStage",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopOs {
    Windows,
    MacOs,
    Linux,
    Other,
}

fn is_mobile_profile(cfg: &Map<String, Value>) -> bool {
    if profile::claims_mobile(cfg) {
        return true;
    }
    let nav_plat = cfg
        .get("navigator")
        .and_then(|n| n.get("platform"))
        .and_then(Value::as_str)
        .unwrap_or("");
    crate::space::templates::os_of(nav_plat) == "Android"
}

fn desktop_os(cfg: &Map<String, Value>, is_mobile: bool) -> DesktopOs {
    if is_mobile {
        return DesktopOs::Other;
    }
    for (block, key) in [("navigator", "platform"), ("client_hints", "platform")] {
        let raw = cfg
            .get(block)
            .and_then(|b| b.get(key))
            .and_then(Value::as_str)
            .unwrap_or("");
        match crate::space::templates::os_of(raw).as_str() {
            "Windows" => return DesktopOs::Windows,
            "macOS" => return DesktopOs::MacOs,
            "Linux" => return DesktopOs::Linux,
            _ => {}
        }
    }
    DesktopOs::Other
}

fn is_windows11(cfg: &Map<String, Value>) -> bool {
    let pv = ["client_hints", "navigator"]
        .iter()
        .filter_map(|k| cfg.get(*k)?.get("platform_version")?.as_str())
        .find(|v| !v.trim().is_empty());
    pv.and_then(|v| v.trim().split('.').next()?.parse::<u32>().ok())
        .is_some_and(|major| major >= 13)
}

fn is_adreno_gpu(cfg: &Map<String, Value>) -> bool {
    let renderer = cfg
        .get("webgl")
        .and_then(|w| w.get("renderer").or_else(|| w.get("unmasked_renderer")))
        .and_then(Value::as_str)
        .unwrap_or("");
    let arch = cfg
        .get("webgpu")
        .and_then(|w| w.get("architecture"))
        .and_then(Value::as_str)
        .unwrap_or("");
    renderer.to_ascii_lowercase().contains("adreno") || arch.to_ascii_lowercase().contains("adreno")
}

fn is_desktop_webgl_compression_ext(ext: &str) -> bool {
    let lower = ext.to_ascii_lowercase();
    lower.starts_with("webgl_compressed_texture_s3tc")
        || lower.ends_with("_compression_bptc")
        || lower.ends_with("_compression_rgtc")
}

fn is_missing_or_empty_str(obj: &Map<String, Value>, key: &str) -> bool {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .is_none_or(str::is_empty)
}

fn set_default_str(obj: &mut Map<String, Value>, key: &str, value: &str) -> bool {
    if is_missing_or_empty_str(obj, key) {
        obj.insert(key.into(), Value::String(value.into()));
        true
    } else {
        false
    }
}

fn is_non_finite_string(s: &str) -> bool {
    let t = s.trim();
    t.eq_ignore_ascii_case("infinity")
        || t.eq_ignore_ascii_case("+infinity")
        || t.eq_ignore_ascii_case("-infinity")
        || t.eq_ignore_ascii_case("inf")
        || t.eq_ignore_ascii_case("+inf")
        || t.eq_ignore_ascii_case("-inf")
        || t.eq_ignore_ascii_case("nan")
}

/// Maximum allowed `window.outer_height` for a desktop profile given `screen.avail_height`.
pub(crate) fn desktop_max_outer_height(avail_height: i64) -> i64 {
    if avail_height > DESKTOP_WINDOW_OUTER_HEIGHT_MAX_MARGIN_PX {
        avail_height - DESKTOP_WINDOW_OUTER_HEIGHT_MAX_MARGIN_PX
    } else {
        avail_height.max(1)
    }
}

/// Target `window.outer_height` when deriving a fresh desktop window or clamping
/// an overflowing one from `screen.avail_height`.
pub(crate) fn desktop_derived_outer_height(avail_height: i64) -> i64 {
    if avail_height > DESKTOP_WINDOW_OUTER_HEIGHT_DERIVED_MARGIN_PX {
        avail_height - DESKTOP_WINDOW_OUTER_HEIGHT_DERIVED_MARGIN_PX
    } else {
        desktop_max_outer_height(avail_height)
    }
}

fn is_valid_subgroup_size(v: &Value) -> Option<u32> {
    let n = v.as_u64().and_then(|x| u32::try_from(x).ok())?;
    (n >= 4 && n.is_power_of_two()).then_some(n)
}

fn dedup_string_array(arr: &mut Vec<Value>) -> bool {
    let before = arr.len();
    let mut seen = std::collections::HashSet::with_capacity(arr.len());
    arr.retain(|v| match v.as_str() {
        Some(s) => seen.insert(s.to_string()),
        None => true,
    });
    arr.len() != before
}

/// Sanitize a `FingerprintConfig` JSON map in place so legacy saved profiles,
/// third-party imports, and upstream templates cannot leak known defects into
/// `chrome.exe`. Deterministic and idempotent. Returns `true` if modified.
pub fn sanitize_fingerprint_config(cfg: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    let is_mobile = is_mobile_profile(cfg);
    let os = desktop_os(cfg, is_mobile);
    let _is_adreno = is_mobile && is_adreno_gpu(cfg);

    // 1. WebGPU subgroup integrity (invalid/0/negative/non-pow2/inverted/half-missing removal
    //    + RDNA-2 `(64,64) -> (32,64)`), feature deduplication & dependency hygiene,
    //    parser-ignored/null limit cleanup, and mobile desktop BC strip.
    if let Some(wg) = cfg.get_mut("webgpu").and_then(Value::as_object_mut) {
        let min_entry = wg.get("subgroupMinSize");
        let max_entry = wg.get("subgroupMaxSize");
        let bad_subgroup = match (min_entry, max_entry) {
            (None, None) => false,
            (Some(_), None) | (None, Some(_)) => true,
            (Some(mn), Some(mx)) => match (is_valid_subgroup_size(mn), is_valid_subgroup_size(mx)) {
                (Some(a), Some(b)) => a > b,
                _ => true,
            },
        };

        if bad_subgroup {
            if wg.remove("subgroupMinSize").is_some() {
                changed = true;
            }
            if wg.remove("subgroupMaxSize").is_some() {
                changed = true;
            }
            if let Some(feats) = wg.get_mut("features").and_then(Value::as_array_mut) {
                let before = feats.len();
                feats.retain(|v| {
                    !v.as_str()
                        .is_some_and(|s| matches!(s, "subgroups" | "subgroup-size-control"))
                });
                if feats.len() != before {
                    changed = true;
                }
            }
        } else if wg
            .get("architecture")
            .and_then(Value::as_str)
            .is_some_and(|a| a.eq_ignore_ascii_case("rdna-2"))
            && wg.get("subgroupMinSize").and_then(Value::as_i64) == Some(64)
            && wg.get("subgroupMaxSize").and_then(Value::as_i64) == Some(64)
        {
            wg.insert("subgroupMinSize".into(), Value::from(32));
            wg.insert("subgroupMaxSize".into(), Value::from(64));
            changed = true;
        }

        if let Some(feats) = wg.get_mut("features").and_then(Value::as_array_mut) {
            if dedup_string_array(feats) {
                changed = true;
            }
            // `subgroup-size-control` requires `subgroups` in WebGPU.
            let has_subgroups = feats.iter().any(|v| v.as_str() == Some("subgroups"));
            if !has_subgroups {
                let before = feats.len();
                feats.retain(|v| v.as_str() != Some("subgroup-size-control"));
                if feats.len() != before {
                    changed = true;
                }
            }
            if is_mobile {
                let before = feats.len();
                feats.retain(|v| {
                    !v.as_str()
                        .is_some_and(|s| s.to_ascii_lowercase().starts_with("texture-compression-bc"))
                });
                if feats.len() != before {
                    changed = true;
                }
            }
        }

        if let Some(limits) = wg.get_mut("limits").and_then(Value::as_object_mut) {
            let before = limits.len();
            limits.retain(|k, v| !v.is_null() && !UNPARSED_WEBGPU_LIMIT_KEYS.contains(&k.as_str()));
            if limits.len() != before {
                changed = true;
            }
        }
    }

    // 2. WebGL extension deduplication + mobile desktop compression strip (S3TC / BPTC / RGTC).
    if let Some(gl) = cfg.get_mut("webgl").and_then(Value::as_object_mut) {
        for key in ["extensions", "extensions_v2"] {
            if let Some(exts) = gl.get_mut(key).and_then(Value::as_array_mut) {
                if dedup_string_array(exts) {
                    changed = true;
                }
                if is_mobile {
                    let before = exts.len();
                    exts.retain(|v| !v.as_str().is_some_and(is_desktop_webgl_compression_ext));
                    if exts.len() != before {
                        changed = true;
                    }
                }
            }
        }
    }

    // 3. Android required metadata backfill.
    if is_mobile {
        let mut concrete_lang: Option<String> = None;
        if let Some(nav) = cfg.get_mut("navigator").and_then(Value::as_object_mut) {
            changed |= set_default_str(nav, "vendor", "Google Inc.");

            if let Some(lang) = nav
                .get("language")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
                .map(str::to_string)
            {
                let needs_languages = nav
                    .get("languages")
                    .and_then(Value::as_array)
                    .is_none_or(|a| {
                        a.is_empty()
                            || a.iter().all(|v| {
                                v.as_str().map(str::trim).is_none_or(str::is_empty)
                            })
                    });
                let langs_vec = if needs_languages {
                    let derived = crate::chrome_languages::chrome_languages(&lang);
                    let arr = derived.iter().cloned().map(Value::String).collect();
                    nav.insert("languages".into(), Value::Array(arr));
                    changed = true;
                    derived
                } else {
                    nav.get("languages")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default()
                };

                if is_missing_or_empty_str(nav, "accept_language") && !langs_vec.is_empty() {
                    let accept = crate::chrome_languages::accept_language_header(&langs_vec);
                    nav.insert("accept_language".into(), Value::String(accept));
                    changed = true;
                }
                concrete_lang = Some(lang);
            }
        }

        if let Some(lang) = concrete_lang {
            if is_missing_or_empty_str(cfg, "icu_locale") {
                cfg.insert("icu_locale".into(), Value::String(lang));
                changed = true;
            }
        }

        if let Some(ch) = cfg.get_mut("client_hints").and_then(Value::as_object_mut) {
            changed |= set_default_str(ch, "grease_brand", "Not/A)Brand");
            changed |= set_default_str(ch, "grease_version", "8");
            changed |= set_default_str(ch, "grease_full_version", "8.0.0.0");
        }

        if let Some(scr) = cfg.get_mut("screen").and_then(Value::as_object_mut) {
            changed |= set_default_str(scr, "color_gamut", "srgb");
        }
    }

    // 4. Float32 DPR rounding (e.g. 2.549999952316284 -> 2.55).
    if let Some(scr) = cfg.get_mut("screen").and_then(Value::as_object_mut) {
        if let Some(dpr) = scr
            .get("device_pixel_ratio")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            let rounded = (dpr * 10_000.0).round() / 10_000.0;
            if (rounded - dpr).abs() > 1e-12 {
                let clean = if rounded.fract() == 0.0 && rounded <= 16.0 {
                    Value::from(rounded as i64)
                } else {
                    Value::from(rounded)
                };
                scr.insert("device_pixel_ratio".into(), clean);
                changed = true;
            }
        }
    }

    // 5. Battery "Infinity" string cleanup (`FindDouble` fails on string values)
    //    and W3C Battery Status charging/discharging time state coherence.
    if let Some(bat) = cfg.get_mut("battery").and_then(Value::as_object_mut) {
        for key in ["charging_time", "discharging_time"] {
            if bat
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(is_non_finite_string)
            {
                bat.insert(key.into(), Value::Null);
                changed = true;
            }
        }
        if bat.get("charging").and_then(Value::as_bool) == Some(true)
            && bat.get("discharging_time").is_some_and(|v| !v.is_null())
        {
            bat.insert("discharging_time".into(), Value::Null);
            changed = true;
        }
        if bat.get("charging").and_then(Value::as_bool) == Some(false)
            && bat.get("charging_time").is_some_and(|v| !v.is_null())
        {
            bat.insert("charging_time".into(), Value::Null);
            changed = true;
        }
    }

    // 6. Parser-ignored `connection.save_data` cleanup.
    if let Some(conn) = cfg.get_mut("connection").and_then(Value::as_object_mut) {
        if conn.remove("save_data").is_some() {
            changed = true;
        }
    }

    // 7. Non-laptop desktop touchscreen clamp (`battery` present without `laptop: true`, or macOS).
    if !is_mobile {
        let non_laptop = cfg
            .get("battery")
            .is_some_and(|b| b.get("laptop").and_then(Value::as_bool) != Some(true));
        if non_laptop || os == DesktopOs::MacOs {
            if let Some(nav) = cfg.get_mut("navigator").and_then(Value::as_object_mut) {
                if nav
                    .get("max_touch_points")
                    .and_then(Value::as_f64)
                    .is_some_and(|n| n > 0.0)
                {
                    nav.insert("max_touch_points".into(), Value::from(0));
                    changed = true;
                }
            }
        }
    }

    // 8. Linux desktop `webauthn.uvpa = false`.
    if os == DesktopOs::Linux {
        let needs_fix = cfg
            .get("webauthn")
            .and_then(|w| w.get("uvpa"))
            .and_then(Value::as_bool)
            != Some(false);
        if needs_fix {
            let slot = cfg
                .entry("webauthn")
                .or_insert_with(|| Value::Object(Map::new()));
            if !slot.is_object() {
                *slot = Value::Object(Map::new());
            }
            if let Some(wa) = slot.as_object_mut() {
                wa.insert("uvpa".into(), Value::Bool(false));
                changed = true;
            }
        }
    }

    // 9. OS taskbar / Dock / window geometry clamp.
    changed |= sanitize_screen_and_window(cfg, is_mobile, os);

    changed
}

/// Sanitize a `Value` in place if it is a JSON object.
pub fn sanitize_fingerprint_value(payload: &mut Value) -> bool {
    payload
        .as_object_mut()
        .is_some_and(sanitize_fingerprint_config)
}

fn sanitize_screen_and_window(
    cfg: &mut Map<String, Value>,
    is_mobile: bool,
    os: DesktopOs,
) -> bool {
    let mut changed = false;
    let win11 = os == DesktopOs::Windows && is_windows11(cfg);

    let (avail_w, avail_h) = {
        let Some(scr) = cfg.get_mut("screen").and_then(Value::as_object_mut) else {
            return false;
        };
        let w = scr.get("width").and_then(Value::as_i64).unwrap_or(0);
        let h = scr.get("height").and_then(Value::as_i64).unwrap_or(0);
        if w <= 0 || h <= 0 {
            return false;
        }

        let mut aw = scr
            .get("avail_width")
            .and_then(Value::as_i64)
            .filter(|&v| v > 0)
            .unwrap_or(w);
        if aw > w {
            aw = w;
            scr.insert("avail_width".into(), Value::from(aw));
            changed = true;
        } else if scr.get("avail_width").and_then(Value::as_i64).is_some_and(|v| v <= 0) {
            scr.insert("avail_width".into(), Value::from(aw));
            changed = true;
        }

        let mut ah = scr
            .get("avail_height")
            .and_then(Value::as_i64)
            .filter(|&v| v > 0)
            .unwrap_or(h);
        if ah > h {
            ah = h;
            scr.insert("avail_height".into(), Value::from(ah));
            changed = true;
        } else if scr.get("avail_height").and_then(Value::as_i64).is_some_and(|v| v <= 0) {
            scr.insert("avail_height".into(), Value::from(ah));
            changed = true;
        }

        if !is_mobile {
            match os {
                DesktopOs::Windows => {
                    let min_inset = if win11 {
                        WIN11_MIN_TASKBAR_PX
                    } else {
                        WIN10_MIN_TASKBAR_PX
                    };
                    if h > min_inset && (h - ah) < min_inset {
                        ah = (h - min_inset).max(1);
                        scr.insert("avail_height".into(), Value::from(ah));
                        changed = true;
                    }
                }
                DesktopOs::Linux => {
                    if h > LINUX_MIN_PANEL_PX && (h - ah) < LINUX_MIN_PANEL_PX {
                        ah = (h - LINUX_MIN_PANEL_PX).max(1);
                        scr.insert("avail_height".into(), Value::from(ah));
                        changed = true;
                    }
                }
                DesktopOs::MacOs => {
                    let mut avail_top = scr.get("avail_top").and_then(Value::as_i64).unwrap_or(0);
                    if avail_top < MACOS_MIN_MENUBAR_PX && h > MACOS_DEFAULT_MENUBAR_PX {
                        avail_top = MACOS_DEFAULT_MENUBAR_PX;
                        scr.insert("avail_top".into(), Value::from(avail_top));
                        changed = true;
                    }
                    if avail_top + ah >= h {
                        let dock = if h > avail_top + MACOS_DEFAULT_DOCK_PX {
                            MACOS_DEFAULT_DOCK_PX
                        } else {
                            (h - avail_top - 1).max(0)
                        };
                        let next_ah = (h - avail_top - dock).max(1);
                        if next_ah != ah || scr.get("avail_height").is_none() {
                            ah = next_ah;
                            scr.insert("avail_height".into(), Value::from(ah));
                            changed = true;
                        }
                    }
                }
                DesktopOs::Other => {}
            }

            if scr.get("avail_left").and_then(Value::as_i64).is_some_and(|v| v < 0) {
                scr.insert("avail_left".into(), Value::from(0));
                changed = true;
            }
            if scr.get("avail_top").and_then(Value::as_i64).is_some_and(|v| v < 0) {
                scr.insert("avail_top".into(), Value::from(0));
                changed = true;
            }
            let avail_left = scr
                .get("avail_left")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0);
            if avail_left > 0 && avail_left + aw > w {
                aw = (w - avail_left).max(1);
                scr.insert("avail_width".into(), Value::from(aw));
                changed = true;
            }
            let avail_top = scr
                .get("avail_top")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0);
            if avail_top > 0 && avail_top + ah > h {
                ah = (h - avail_top).max(1);
                scr.insert("avail_height".into(), Value::from(ah));
                changed = true;
            }
        }

        (aw, ah)
    };

    if let Some(win) = cfg.get_mut("window").and_then(Value::as_object_mut) {
        let ow = win.get("outer_width").and_then(Value::as_i64).unwrap_or(0);
        let oh = win.get("outer_height").and_then(Value::as_i64).unwrap_or(0);
        let iw = win.get("inner_width").and_then(Value::as_i64).unwrap_or(0);
        let ih = win.get("inner_height").and_then(Value::as_i64).unwrap_or(0);

        if ow > 0 && oh > 0 {
            let max_oh = if is_mobile {
                avail_h.max(1)
            } else {
                desktop_max_outer_height(avail_h)
            };
            let next_ow = ow.min(avail_w).max(1);
            let next_oh = if oh > max_oh {
                if is_mobile {
                    avail_h.max(1)
                } else {
                    desktop_derived_outer_height(avail_h)
                }
            } else {
                oh.max(1)
            };

            let next_iw = if iw > 0 {
                let shrunk = if next_ow < ow {
                    next_ow - (ow - iw).max(0)
                } else {
                    iw
                };
                shrunk.clamp(1, next_ow)
            } else {
                iw
            };
            let next_ih = if ih > 0 {
                let shrunk = if next_oh < oh {
                    let chrome = (oh - ih).max(0);
                    let effective_chrome = if chrome == 0 && !is_mobile && next_oh > DEFAULT_DESKTOP_CHROME_HEIGHT_PX {
                        DEFAULT_DESKTOP_CHROME_HEIGHT_PX
                    } else {
                        chrome
                    };
                    next_oh - effective_chrome
                } else if !is_mobile && ih >= next_oh && next_oh > DEFAULT_DESKTOP_CHROME_HEIGHT_PX {
                    next_oh - DEFAULT_DESKTOP_CHROME_HEIGHT_PX
                } else {
                    ih
                };
                shrunk.clamp(1, next_oh)
            } else {
                ih
            };

            if next_ow != ow {
                win.insert("outer_width".into(), Value::from(next_ow));
                changed = true;
            }
            if next_oh != oh {
                win.insert("outer_height".into(), Value::from(next_oh));
                changed = true;
            }
            if iw > 0 && next_iw != iw {
                win.insert("inner_width".into(), Value::from(next_iw));
                changed = true;
            }
            if ih > 0 && next_ih != ih {
                win.insert("inner_height".into(), Value::from(next_ih));
                changed = true;
            }
        }
    }

    changed
}

/// One row in the library UI; also what the profile editor uses to
/// populate the GPU select.  `payload` is the verbatim FingerprintConfig
/// (without the `_meta` envelope launcher profiles use).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryEntry {
    pub id: String,
    pub label: String,
    pub platform: String,
    pub chrome: String,
    pub gpu: String,
    pub tag_color: String,
    /// True for the bundled starter set — UI marks them so the user
    /// knows they can re-seed by deleting/reimporting.
    #[serde(default)]
    pub builtin: bool,
    /// Full FingerprintConfig JSON.  Stored inline so the frontend can
    /// preview it and the profile editor can read derived fields
    /// (screen, platform, webgl) without a second round-trip.
    pub payload: Value,
}

fn safe_id(id: &str) -> Result<String> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed != id
        || trimmed == "."
        || trimmed == ".."
        || id.contains(['/', '\\', '\0'])
        || id.contains("..")
    {
        anyhow::bail!("invalid fingerprint id");
    }
    Ok(id.to_string())
}

fn path_for(id: &str) -> Result<PathBuf> {
    let id = safe_id(id)?;
    Ok(store::fingerprints_dir()?.join(format!("{id}.json")))
}

/// Seed the library with the bundled GPU presets on the first call
fn tag_color_for(platform: &str) -> String {
    match platform {
        "macOS" => "#8b5cf6".into(),
        "Windows" => "#5dade2".into(),
        "Linux" => "#4ade80".into(),
        // navigator.platform on a phone is "Linux armv8l", so a handset is
        // matched on the prefix rather than on equality.
        p if p.starts_with("Android") || p.starts_with("Linux arm") => "#fb923c".into(),
        _ => "#a78bfa".into(),
    }
}

pub fn list_all() -> Result<Vec<LibraryEntry>> {
    // Pure filesystem read.  Everything in
    //   $CONFIG/shardx-launcher/fingerprints/*.json
    // becomes a library entry, no matter how it got there — UI
    // imports, drag-and-drop, or the user dumping files in by hand.
    // No bundled set, no compile-time tables, no "builtin" concept.
    let dir = store::fingerprints_dir()?;
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if store::is_os_litter(&entry.file_name()) || entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        // One unreadable file must not take the whole library with it.
        let Ok(body) = fs::read_to_string(entry.path()) else { continue };
        // The file name is the entry's id: get and delete find it by that
        // name, and a copy made by hand keeps the id written inside it.
        let stem = entry.path().file_stem().and_then(|s| s.to_str()).map(String::from);
        if let Ok(mut e) = serde_json::from_str::<LibraryEntry>(&body) {
            if let Some(stem) = stem {
                e.id = stem;
            }
            sanitize_fingerprint_value(&mut e.payload);
            out.push(e);
        } else if let Ok(payload) = serde_json::from_str::<Value>(&body) {
            // Bare FingerprintConfig (no LibraryEntry wrapper) — wrap on
            // the fly so user-imported files that came straight from
            // ShardX still show up.
            let id = entry
                .path()
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("imported")
                .to_string();
            out.push(wrap_payload(&id, &payload));
        }
    }
    out.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(out)
}

/// Pull a label / platform / chrome / GPU description out of a raw
/// FingerprintConfig.  Used both at import time and when listing
/// bare-JSON files in the library dir.
fn wrap_payload(id: &str, p: &Value) -> LibraryEntry {
    let mut payload = p.clone();
    sanitize_fingerprint_value(&mut payload);
    let label = payload
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_string();
    let platform = payload
        .get("navigator")
        .and_then(|n| n.get("platform"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let chrome = payload
        .get("client_hints")
        .and_then(|c| c.get("brand_version"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let gpu = payload
        .get("webgl")
        .and_then(|w| w.get("renderer").or_else(|| w.get("unmasked_renderer")))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    LibraryEntry {
        id: id.to_string(),
        label,
        platform: platform.clone(),
        chrome,
        gpu,
        tag_color: tag_color_for(&platform),
        builtin: false,
        payload,
    }
}

pub fn get(id: &str) -> Result<Option<LibraryEntry>> {
    let entries = list_all()?;
    if let Some(hit) = entries.iter().find(|e| e.id == id) {
        return Ok(Some(hit.clone()));
    }
    if let Some(successor) = crate::runtime::retired_successor(id) {
        return Ok(entries.into_iter().find(|e| e.id == successor));
    }
    Ok(None)
}

/// Import a raw FingerprintConfig JSON.  Accepts the user's text and
/// returns the saved entry.  If `id` is empty a slug is derived from
/// `payload.name` (or a UUID if no name).
pub fn import(json_text: &str, id_hint: Option<String>) -> Result<LibraryEntry> {
    let payload: Value =
        serde_json::from_str(json_text).context("not a valid JSON FingerprintConfig")?;
    if !payload.is_object() {
        anyhow::bail!("FingerprintConfig JSON must be an object");
    }
    let raw_id = match id_hint.filter(|s| !s.trim().is_empty()) {
        Some(hint) => safe_id(&hint)?,
        None => payload
            .get("name")
            .and_then(|v| v.as_str())
            .map(slugify)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
    };
    let id = ensure_unique_id(&raw_id)?;
    let entry = wrap_payload(&id, &payload);
    let path = path_for(&id)?;
    fs::write(path, serde_json::to_string_pretty(&entry)?)?;
    Ok(entry)
}

fn slugify(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if c == ' ' || c == '_' || c == '-' || c == '.' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() { uuid::Uuid::new_v4().to_string() } else { trimmed }
}

fn ensure_unique_id(base: &str) -> Result<String> {
    let dir = store::fingerprints_dir()?;
    if !dir.join(format!("{base}.json")).exists() {
        return Ok(base.into());
    }
    for n in 2..1000 {
        let cand = format!("{base}-{n}");
        if !dir.join(format!("{cand}.json")).exists() {
            return Ok(cand);
        }
    }
    Ok(format!("{base}-{}", uuid::Uuid::new_v4()))
}

pub fn delete(id: &str) -> Result<()> {
    let path = path_for(id)?;
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn sanitize_strips_zero_webgpu_subgroups_and_fixes_rdna2() {
        let mut hd5300 = obj(json!({
            "navigator": { "platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/159.0.0.0" },
            "webgpu": {
                "vendor": "intel",
                "architecture": "gen-8",
                "subgroupMinSize": 0,
                "subgroupMaxSize": 0,
                "features": ["shader-f16", "subgroups", "subgroup-size-control", "timestamp-query"]
            }
        }));
        assert!(sanitize_fingerprint_config(&mut hd5300));
        assert!(hd5300["webgpu"].get("subgroupMinSize").is_none());
        assert!(hd5300["webgpu"].get("subgroupMaxSize").is_none());
        assert_eq!(hd5300["webgpu"]["features"], json!(["shader-f16", "timestamp-query"]));
        assert!(!sanitize_fingerprint_config(&mut hd5300), "must be idempotent");

        // Half-zero subgroup range is also removed.
        let mut half_zero = obj(json!({
            "webgpu": {
                "subgroupMinSize": 0,
                "subgroupMaxSize": 32,
                "features": ["subgroups"]
            }
        }));
        assert!(sanitize_fingerprint_config(&mut half_zero));
        assert!(half_zero["webgpu"].get("subgroupMinSize").is_none());
        assert!(half_zero["webgpu"].get("subgroupMaxSize").is_none());
        assert_eq!(half_zero["webgpu"]["features"], json!([]));

        // RDNA-2 (64,64) -> (32,64) while preserving subgroups features.
        let mut rdna2 = obj(json!({
            "webgpu": {
                "vendor": "amd",
                "architecture": "rdna-2",
                "subgroupMinSize": 64,
                "subgroupMaxSize": 64,
                "features": ["subgroups", "subgroup-size-control"]
            }
        }));
        assert!(sanitize_fingerprint_config(&mut rdna2));
        assert_eq!(rdna2["webgpu"]["subgroupMinSize"], json!(32));
        assert_eq!(rdna2["webgpu"]["subgroupMaxSize"], json!(64));
        assert_eq!(rdna2["webgpu"]["features"], json!(["subgroups", "subgroup-size-control"]));
        assert!(!sanitize_fingerprint_config(&mut rdna2));

        // GCN-5 (64,64) is valid hardware and stays untouched.
        let mut gcn5 = obj(json!({
            "webgpu": {
                "vendor": "amd",
                "architecture": "gcn-5",
                "subgroupMinSize": 64,
                "subgroupMaxSize": 64,
                "features": ["subgroups"]
            }
        }));
        assert!(!sanitize_fingerprint_config(&mut gcn5));
        assert_eq!(gcn5["webgpu"]["subgroupMinSize"], json!(64));
        assert_eq!(gcn5["webgpu"]["subgroupMaxSize"], json!(64));
    }

    #[test]
    fn sanitize_strips_desktop_compression_from_mobile_adreno_only() {
        let mut adreno = obj(json!({
            "navigator": {
                "platform": "Android",
                "user_agent": "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Mobile Safari/537.36",
                "vendor": "Google Inc.",
                "language": "auto"
            },
            "client_hints": {
                "mobile": true,
                "grease_brand": "Not/A)Brand",
                "grease_version": "8",
                "grease_full_version": "8.0.0.0"
            },
            "webgl": {
                "vendor": "Google Inc. (Qualcomm)",
                "renderer": "ANGLE (Qualcomm, Adreno (TM) 750, OpenGL ES 3.2)",
                "extensions": [
                    "WEBGL_compressed_texture_astc",
                    "WEBGL_compressed_texture_etc",
                    "WEBGL_compressed_texture_etc1",
                    "WEBGL_compressed_texture_s3tc",
                    "WEBGL_compressed_texture_s3tc_srgb",
                    "EXT_texture_compression_bptc",
                    "EXT_texture_compression_rgtc"
                ],
                "extensions_v2": [
                    "WEBGL_compressed_texture_astc",
                    "WEBGL_compressed_texture_s3tc",
                    "WEBGL_compressed_texture_s3tc_srgb",
                    "EXT_texture_compression_bptc",
                    "EXT_texture_compression_rgtc"
                ]
            },
            "webgpu": {
                "vendor": "qualcomm",
                "architecture": "adreno-7xx",
                "subgroupMinSize": 64,
                "subgroupMaxSize": 128,
                "features": [
                    "texture-compression-astc",
                    "texture-compression-etc2",
                    "texture-compression-bc",
                    "texture-compression-bc-sliced-3d"
                ]
            }
        }));
        assert!(sanitize_fingerprint_config(&mut adreno));
        assert_eq!(
            adreno["webgpu"]["features"],
            json!(["texture-compression-astc", "texture-compression-etc2"])
        );
        assert_eq!(
            adreno["webgl"]["extensions"],
            json!([
                "WEBGL_compressed_texture_astc",
                "WEBGL_compressed_texture_etc",
                "WEBGL_compressed_texture_etc1"
            ])
        );
        assert_eq!(
            adreno["webgl"]["extensions_v2"],
            json!(["WEBGL_compressed_texture_astc"])
        );
        assert!(!sanitize_fingerprint_config(&mut adreno));

        // Desktop GPU keeps BC / S3TC / BPTC / RGTC intact.
        let mut desktop = obj(json!({
            "navigator": {
                "platform": "Windows",
                "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/159.0.0.0"
            },
            "webgl": {
                "renderer": "ANGLE (AMD, Radeon RX 6400)",
                "extensions": ["WEBGL_compressed_texture_s3tc", "EXT_texture_compression_bptc"],
                "extensions_v2": ["WEBGL_compressed_texture_s3tc_srgb", "EXT_texture_compression_rgtc"]
            },
            "webgpu": {
                "vendor": "amd",
                "features": ["texture-compression-bc", "texture-compression-bc-sliced-3d"]
            }
        }));
        assert!(!sanitize_fingerprint_config(&mut desktop));
        assert_eq!(desktop["webgpu"]["features"].as_array().unwrap().len(), 2);
        assert_eq!(desktop["webgl"]["extensions"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn sanitize_backfills_android_required_metadata() {
        let mut android = obj(json!({
            "navigator": {
                "platform": "Android",
                "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/159.0.0.0 Mobile Safari/537.36",
                "language": "vi-VN"
            },
            "client_hints": {
                "brand": "Google Chrome",
                "brand_version": "159",
                "mobile": true
            },
            "screen": {
                "width": 412,
                "height": 892,
                "avail_width": 412,
                "avail_height": 892,
                "device_pixel_ratio": 2.625
            }
        }));
        assert!(sanitize_fingerprint_config(&mut android));
        assert_eq!(android["navigator"]["vendor"], json!("Google Inc."));
        assert_eq!(android["client_hints"]["grease_brand"], json!("Not/A)Brand"));
        assert_eq!(android["client_hints"]["grease_version"], json!("8"));
        assert_eq!(android["client_hints"]["grease_full_version"], json!("8.0.0.0"));
        assert_eq!(android["screen"]["color_gamut"], json!("srgb"));
        let expected_langs = crate::chrome_languages::chrome_languages("vi-VN");
        let expected_accept = crate::chrome_languages::accept_language_header(&expected_langs);
        assert_eq!(android["navigator"]["languages"], json!(expected_langs));
        assert_eq!(android["navigator"]["accept_language"], json!(expected_accept));
        assert_eq!(android["icu_locale"], json!("vi-VN"));
        assert!(!sanitize_fingerprint_config(&mut android));

        // When language is "auto", do not fabricate "auto" into languages/accept_language/icu_locale.
        let mut auto_android = obj(json!({
            "navigator": {
                "platform": "Android",
                "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/159.0.0.0 Mobile Safari/537.36",
                "language": "auto"
            },
            "client_hints": { "mobile": true },
            "screen": { "width": 412, "height": 892, "color_gamut": "p3" }
        }));
        assert!(sanitize_fingerprint_config(&mut auto_android));
        assert_eq!(auto_android["navigator"]["vendor"], json!("Google Inc."));
        assert_eq!(auto_android["screen"]["color_gamut"], json!("p3"), "existing p3 preserved");
        assert!(auto_android["navigator"].get("languages").is_none());
        assert!(auto_android["navigator"].get("accept_language").is_none());
        assert!(auto_android.get("icu_locale").is_none());
        assert!(!sanitize_fingerprint_config(&mut auto_android));
    }

    #[test]
    fn sanitize_rounds_float32_dpr_and_preserves_clean_ratios() {
        let mut noisy = obj(json!({
            "screen": { "width": 424, "height": 942, "device_pixel_ratio": 2.549999952316284 }
        }));
        assert!(sanitize_fingerprint_config(&mut noisy));
        assert_eq!(noisy["screen"]["device_pixel_ratio"], json!(2.55));
        assert!(!sanitize_fingerprint_config(&mut noisy));

        for clean in [json!(1), json!(1.0625), json!(1.25), json!(1.5), json!(2), json!(2.625), json!(2.8125), json!(3)] {
            let mut cfg = obj(json!({
                "screen": { "width": 1920, "height": 1080, "device_pixel_ratio": clean.clone() }
            }));
            assert!(!sanitize_fingerprint_config(&mut cfg), "clean DPR {clean} must not mutate");
            assert_eq!(cfg["screen"]["device_pixel_ratio"], clean);
        }
    }

    #[test]
    fn sanitize_cleans_battery_infinity_and_parser_ignored_keys() {
        let mut cfg = obj(json!({
            "battery": {
                "charging": true,
                "level": 0.6,
                "charging_time": "Infinity",
                "discharging_time": "Infinity"
            },
            "connection": {
                "effective_type": "4g",
                "rtt_msec": 100,
                "save_data": false
            },
            "webgpu": {
                "limits": {
                    "maxTextureDimension2D": 16384,
                    "maxImmediateSize": null,
                    "maxInterStageShaderComponents": null,
                    "maxStorageBuffersInFragmentStage": 16,
                    "maxStorageTexturesInFragmentStage": 8,
                    "maxStorageBuffersInVertexStage": 16,
                    "maxStorageTexturesInVertexStage": 8,
                    "customNullLimit": null
                }
            }
        }));
        assert!(sanitize_fingerprint_config(&mut cfg));
        assert!(cfg["battery"]["charging_time"].is_null());
        assert!(cfg["battery"]["discharging_time"].is_null());
        assert!(cfg["connection"].get("save_data").is_none());
        assert_eq!(cfg["connection"]["rtt_msec"], json!(100));
        assert_eq!(cfg["webgpu"]["limits"], json!({ "maxTextureDimension2D": 16384 }));
        assert!(!sanitize_fingerprint_config(&mut cfg));
    }

    #[test]
    fn sanitize_clamps_non_laptop_touch_and_linux_webauthn_uvpa() {
        let mut desktop_gpu = obj(json!({
            "navigator": { "platform": "Windows", "max_touch_points": 10 },
            "battery": { "laptop": false },
            "webauthn": { "uvpa": true }
        }));
        assert!(sanitize_fingerprint_config(&mut desktop_gpu));
        assert_eq!(desktop_gpu["navigator"]["max_touch_points"], json!(0));
        assert_eq!(desktop_gpu["webauthn"]["uvpa"], json!(true), "Windows keeps uvpa");
        assert!(!sanitize_fingerprint_config(&mut desktop_gpu));

        // Laptop Windows keeps touch points.
        let mut laptop = obj(json!({
            "navigator": { "platform": "Windows", "max_touch_points": 10 },
            "battery": { "laptop": true }
        }));
        assert!(!sanitize_fingerprint_config(&mut laptop));
        assert_eq!(laptop["navigator"]["max_touch_points"], json!(10));

        // Desktop Linux forces webauthn.uvpa = false (whether true or absent).
        let mut linux_true = obj(json!({
            "navigator": { "platform": "Linux", "max_touch_points": 2 },
            "battery": { "laptop": false },
            "webauthn": { "uvpa": true }
        }));
        assert!(sanitize_fingerprint_config(&mut linux_true));
        assert_eq!(linux_true["webauthn"]["uvpa"], json!(false));
        assert_eq!(linux_true["navigator"]["max_touch_points"], json!(0));
        assert!(!sanitize_fingerprint_config(&mut linux_true));

        let mut linux_absent = obj(json!({
            "navigator": { "platform": "Linux x86_64" }
        }));
        assert!(sanitize_fingerprint_config(&mut linux_absent));
        assert_eq!(linux_absent["webauthn"]["uvpa"], json!(false));
        assert!(!sanitize_fingerprint_config(&mut linux_absent));
    }

    #[test]
    fn sanitize_enforces_os_insets_and_window_geometry() {
        // Win11 (pv=19.0.0) with 40px Win10 taskbar -> bumped to 48px, window clamped.
        let mut win11 = obj(json!({
            "navigator": { "platform": "Windows", "platform_version": "19.0.0" },
            "client_hints": { "platform_version": "19.0.0" },
            "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1040 },
            "window": { "outer_width": 1920, "outer_height": 1039, "inner_width": 1920, "inner_height": 952 }
        }));
        assert!(sanitize_fingerprint_config(&mut win11));
        assert_eq!(win11["screen"]["avail_height"], json!(1032));
        let want_oh = desktop_derived_outer_height(1032);
        assert_eq!(want_oh, 1028);
        assert_eq!(win11["window"]["outer_height"], json!(want_oh));
        assert_eq!(win11["window"]["inner_height"], json!(want_oh - 87));
        assert!(!sanitize_fingerprint_config(&mut win11));

        // Legacy `avail_height - 1` (823 on 824 / 815 on 816) overflows at 1.25x DPR and must clamp.
        let mut dpr125_overflow = obj(json!({
            "navigator": { "platform": "Windows", "platform_version": "10.0.0" },
            "client_hints": { "platform_version": "10.0.0" },
            "screen": { "width": 1536, "height": 864, "avail_width": 1536, "avail_height": 824, "device_pixel_ratio": 1.25 },
            "window": { "outer_width": 1536, "outer_height": 823, "inner_width": 1536, "inner_height": 736 }
        }));
        assert!(sanitize_fingerprint_config(&mut dpr125_overflow));
        assert_eq!(dpr125_overflow["window"]["outer_height"], json!(820));
        assert_eq!(dpr125_overflow["window"]["inner_height"], json!(733));
        assert!(!sanitize_fingerprint_config(&mut dpr125_overflow));

        // Existing `avail_height - 2` (822 on 824) already satisfies `<= avail_height - 2` and stays untouched.
        let mut safe_minus2 = obj(json!({
            "navigator": { "platform": "Windows", "platform_version": "10.0.0" },
            "client_hints": { "platform_version": "10.0.0" },
            "screen": { "width": 1536, "height": 864, "avail_width": 1536, "avail_height": 824, "device_pixel_ratio": 1.25 },
            "window": { "outer_width": 1536, "outer_height": 822, "inner_width": 1536, "inner_height": 735 }
        }));
        assert!(!sanitize_fingerprint_config(&mut safe_minus2));
        assert_eq!(safe_minus2["window"]["outer_height"], json!(822));

        // Win10 (pv=10.0.0) with 0px taskbar -> 40px inset.
        let mut win10 = obj(json!({
            "navigator": { "platform": "Windows", "platform_version": "10.0.0" },
            "client_hints": { "platform_version": "10.0.0" },
            "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1080 },
            "window": { "outer_width": 1920, "outer_height": 1080, "inner_width": 1920, "inner_height": 993 }
        }));
        assert!(sanitize_fingerprint_config(&mut win10));
        assert_eq!(win10["screen"]["avail_height"], json!(1040));
        assert!(win10["window"]["outer_height"].as_i64().unwrap() <= desktop_max_outer_height(1040));
        assert!(!sanitize_fingerprint_config(&mut win10));

        // Linux with 0px taskbar -> >= 28px inset.
        let mut linux = obj(json!({
            "navigator": { "platform": "Linux" },
            "screen": { "width": 1808, "height": 1017, "avail_width": 1808, "avail_height": 1017 },
            "window": { "outer_width": 1808, "outer_height": 1016, "inner_width": 1808, "inner_height": 929 },
            "webauthn": { "uvpa": false }
        }));
        assert!(sanitize_fingerprint_config(&mut linux));
        assert_eq!(linux["screen"]["avail_height"], json!(989));
        assert!(linux["window"]["outer_height"].as_i64().unwrap() <= desktop_max_outer_height(989));
        assert!(!sanitize_fingerprint_config(&mut linux));

        // macOS with 0px Dock inset -> keeps avail_top=37 and adds 60px Dock inset.
        let mut mac = obj(json!({
            "navigator": { "platform": "macOS" },
            "screen": { "width": 1470, "height": 956, "avail_width": 1470, "avail_height": 919, "avail_top": 37 },
            "window": { "outer_width": 1470, "outer_height": 918, "inner_width": 1470, "inner_height": 831 }
        }));
        assert!(sanitize_fingerprint_config(&mut mac));
        assert_eq!(mac["screen"]["avail_top"], json!(37));
        assert_eq!(mac["screen"]["avail_height"], json!(859));
        assert!(mac["screen"]["avail_top"].as_i64().unwrap() + mac["screen"]["avail_height"].as_i64().unwrap() < 956);
        assert!(mac["window"]["outer_height"].as_i64().unwrap() <= desktop_max_outer_height(859));
        assert!(!sanitize_fingerprint_config(&mut mac));

        // Clean macOS with existing Dock inset is untouched.
        let mut clean_mac = obj(json!({
            "navigator": { "platform": "macOS" },
            "screen": { "width": 1470, "height": 956, "avail_width": 1470, "avail_height": 859, "avail_top": 37 },
            "window": { "outer_width": 1470, "outer_height": 850, "inner_width": 1470, "inner_height": 763 }
        }));
        assert!(!sanitize_fingerprint_config(&mut clean_mac));

        // Mobile Android keeps avail_height == height and outer_height == avail_height.
        let mut android = obj(json!({
            "navigator": {
                "platform": "Android",
                "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/159.0.0.0 Mobile Safari/537.36",
                "vendor": "Google Inc.",
                "language": "auto"
            },
            "client_hints": {
                "mobile": true,
                "grease_brand": "Not/A)Brand",
                "grease_version": "8",
                "grease_full_version": "8.0.0.0"
            },
            "screen": { "width": 412, "height": 892, "avail_width": 412, "avail_height": 892, "color_gamut": "p3" },
            "window": { "outer_width": 412, "outer_height": 892, "inner_width": 412, "inner_height": 806 }
        }));
        assert!(!sanitize_fingerprint_config(&mut android));
        assert_eq!(android["screen"]["avail_height"], json!(892));
        assert_eq!(android["window"]["outer_height"], json!(892));
    }

    #[test]
    fn library_list_get_and_import_sanitize_payloads() {
        let _root = crate::store::test_root("fingerprints-sanitize").with_config();
        let dir = crate::store::fingerprints_dir().unwrap();

        // 1. Bare upstream JSON on disk (Win HD 5300 with 0/0 subgroups + save_data + Infinity).
        let bare_win = json!({
            "name": "win-hd5300",
            "navigator": { "platform": "Windows", "platform_version": "10.0.0" },
            "client_hints": { "platform_version": "10.0.0", "brand_version": "159" },
            "webgpu": {
                "subgroupMinSize": 0,
                "subgroupMaxSize": 0,
                "features": ["subgroups", "shader-f16"]
            },
            "connection": { "rtt_msec": 100, "save_data": false },
            "battery": { "charging_time": "Infinity" }
        });
        fs::write(dir.join("win-hd5300.json"), bare_win.to_string()).unwrap();

        // 2. Wrapped LibraryEntry on disk (Android Adreno with BC + S3TC + float32 DPR).
        let wrapped_android = LibraryEntry {
            id: "android-adreno".into(),
            label: "Android Adreno".into(),
            platform: "Android".into(),
            chrome: "159".into(),
            gpu: "Adreno 750".into(),
            tag_color: "#fb923c".into(),
            builtin: false,
            payload: json!({
                "name": "android-adreno",
                "navigator": {
                    "platform": "Android",
                    "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/159.0.0.0 Mobile Safari/537.36",
                    "language": "en-US"
                },
                "client_hints": { "mobile": true },
                "screen": { "width": 424, "height": 942, "device_pixel_ratio": 2.549999952316284 },
                "webgl": {
                    "renderer": "ANGLE (Qualcomm, Adreno (TM) 750, OpenGL ES 3.2)",
                    "extensions": ["WEBGL_compressed_texture_astc", "WEBGL_compressed_texture_s3tc"],
                    "extensions_v2": ["EXT_texture_compression_bptc"]
                },
                "webgpu": {
                    "vendor": "qualcomm",
                    "architecture": "adreno-7xx",
                    "features": ["texture-compression-astc", "texture-compression-bc"],
                    "limits": { "maxTextureDimension2D": 16384, "maxImmediateSize": null }
                }
            }),
        };
        fs::write(
            dir.join("android-adreno.json"),
            serde_json::to_string_pretty(&wrapped_android).unwrap(),
        )
        .unwrap();

        // 3. Imported Linux profile with uvpa: true and 0px panel inset.
        let imported_linux = import(
            &json!({
                "name": "Linux Import",
                "navigator": { "platform": "Linux" },
                "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1080 },
                "webauthn": { "uvpa": true }
            })
            .to_string(),
            Some("linux-import".into()),
        )
        .expect("import succeeds");
        assert_eq!(imported_linux.payload["webauthn"]["uvpa"], json!(false));
        assert_eq!(imported_linux.payload["screen"]["avail_height"], json!(1052));

        let listed = list_all().expect("list_all succeeds");
        assert_eq!(listed.len(), 3);

        let got_win = get("win-hd5300").unwrap().expect("win-hd5300 found");
        assert!(got_win.payload["webgpu"].get("subgroupMinSize").is_none());
        assert_eq!(got_win.payload["webgpu"]["features"], json!(["shader-f16"]));
        assert!(got_win.payload["connection"].get("save_data").is_none());
        assert!(got_win.payload["battery"]["charging_time"].is_null());

        let got_android = get("android-adreno").unwrap().expect("android-adreno found");
        assert_eq!(got_android.payload["screen"]["device_pixel_ratio"], json!(2.55));
        assert_eq!(got_android.payload["navigator"]["vendor"], json!("Google Inc."));
        assert_eq!(got_android.payload["client_hints"]["grease_brand"], json!("Not/A)Brand"));
        assert_eq!(got_android.payload["screen"]["color_gamut"], json!("srgb"));
        assert_eq!(got_android.payload["icu_locale"], json!("en-US"));
        assert_eq!(got_android.payload["webgpu"]["features"], json!(["texture-compression-astc"]));
        assert_eq!(got_android.payload["webgl"]["extensions"], json!(["WEBGL_compressed_texture_astc"]));
        assert_eq!(got_android.payload["webgl"]["extensions_v2"], json!([]));
        assert!(got_android.payload["webgpu"]["limits"].get("maxImmediateSize").is_none());
    }

    #[test]
    fn round13_retired_aliasing_meta_preservation_and_error_handling() {
        let _root = crate::store::test_root("fingerprints-round13").with_config();
        let dir = crate::store::fingerprints_dir().unwrap();

        // 1. Retired template id aliases cleanly to its successor via `get()`.
        let successor = json!({
            "name": "RX 6800",
            "navigator": { "platform": "Linux x86_64" },
            "webgl": { "renderer": "ANGLE (AMD, Radeon RX 6800, OpenGL 4.6)" }
        });
        fs::write(dir.join("linux-navi21.json"), successor.to_string()).unwrap();

        let aliased = get("linux-unknown-amdcedardr").unwrap().expect("retired alias resolves");
        assert_eq!(aliased.id, "linux-navi21");
        assert_eq!(aliased.label, "RX 6800");
        assert!(get("definitely-unknown-id").unwrap().is_none());

        // 2. Importing/sanitizing/cloning preserves custom `_meta.real_gpu` and `_meta.media_devices_custom`.
        let custom_profile = json!({
            "name": "   ",
            "_meta": {
                "real_gpu": true,
                "media_devices_custom": true
            },
            "navigator": { "platform": "Windows", "platform_version": "10.0.0", "max_touch_points": 5 },
            "battery": { "laptop": false },
            "media_devices": { "audio_input_count": 2, "audio_output_count": 1, "video_input_count": 0 }
        });
        let imported = import(&custom_profile.to_string(), Some("custom-meta-fp".into())).unwrap();
        assert_eq!(imported.label, "custom-meta-fp", "blank name falls back to id");
        assert_eq!(imported.payload["_meta"]["real_gpu"], json!(true));
        assert_eq!(imported.payload["_meta"]["media_devices_custom"], json!(true));
        assert_eq!(imported.payload["navigator"]["max_touch_points"], json!(0), "sanitizer still runs");
        assert_eq!(imported.payload["media_devices"]["audio_input_count"], json!(2));

        let mut cloned = imported.payload.as_object().unwrap().clone();
        assert!(!sanitize_fingerprint_config(&mut cloned), "idempotent");
        assert_eq!(cloned["_meta"]["real_gpu"], json!(true));
        assert_eq!(cloned["_meta"]["media_devices_custom"], json!(true));

        let reloaded = get("custom-meta-fp").unwrap().expect("reloaded");
        assert_eq!(reloaded.payload["_meta"]["real_gpu"], json!(true));
        assert_eq!(reloaded.payload["_meta"]["media_devices_custom"], json!(true));

        // 3. Error handling: non-object JSON, invalid id_hint, invalid delete id, and corrupt disk JSON skipped.
        for bad_json in ["null", "123", "[1, 2]", "\"str\"", "{not-json"] {
            assert!(import(bad_json, Some("bad".into())).is_err(), "{bad_json}");
        }
        for bad_id in ["../evil", "a/b", "a\\b", ".", "..", " leading", "bad\0id"] {
            assert!(import(r#"{"name":"ok"}"#, Some(bad_id.into())).is_err(), "{bad_id}");
            assert!(delete(bad_id).is_err(), "delete {bad_id}");
        }
        fs::write(dir.join("corrupt.json"), "{broken json").unwrap();
        let listed = list_all().unwrap();
        assert_eq!(listed.len(), 2, "corrupt.json skipped without breaking list_all");
    }

    #[test]
    fn stealth_audit_sanitizes_omitted_laptop_touch_inverted_subgroups_mali_bc_and_battery_contradictions() {
        // 1. Desktop battery without `laptop` key (standard desktop shape) still clamps max_touch_points to 0.
        let mut desktop_omitted_laptop = obj(json!({
            "navigator": { "platform": "Windows", "max_touch_points": 10 },
            "battery": { "charging": true, "level": 1.0, "charging_time": 0, "discharging_time": 3600 }
        }));
        assert!(sanitize_fingerprint_config(&mut desktop_omitted_laptop));
        assert_eq!(desktop_omitted_laptop["navigator"]["max_touch_points"], json!(0));
        assert!(desktop_omitted_laptop["battery"]["discharging_time"].is_null());
        assert!(!sanitize_fingerprint_config(&mut desktop_omitted_laptop), "idempotent");

        // 2. Discharging battery with non-null charging_time gets cleared.
        let mut discharging = obj(json!({
            "battery": { "charging": false, "level": 0.5, "charging_time": 1200, "discharging_time": 7200 }
        }));
        assert!(sanitize_fingerprint_config(&mut discharging));
        assert!(discharging["battery"]["charging_time"].is_null());
        assert_eq!(discharging["battery"]["discharging_time"], json!(7200));

        // 3. Inverted/non-pow2/half-missing subgroup sizes, subgroup-size-control without subgroups,
        //    and duplicate features/extensions are cleaned up.
        let mut malformed_gpu = obj(json!({
            "webgl": {
                "extensions": ["EXT_float_blend", "EXT_float_blend"],
                "extensions_v2": ["OVR_multiview2", "OVR_multiview2"]
            },
            "webgpu": {
                "subgroupMinSize": 64,
                "subgroupMaxSize": 32,
                "features": ["shader-f16", "shader-f16", "subgroups", "subgroup-size-control"]
            }
        }));
        assert!(sanitize_fingerprint_config(&mut malformed_gpu));
        assert!(malformed_gpu["webgpu"].get("subgroupMinSize").is_none());
        assert!(malformed_gpu["webgpu"].get("subgroupMaxSize").is_none());
        assert_eq!(malformed_gpu["webgpu"]["features"], json!(["shader-f16"]));
        assert_eq!(malformed_gpu["webgl"]["extensions"], json!(["EXT_float_blend"]));
        assert_eq!(malformed_gpu["webgl"]["extensions_v2"], json!(["OVR_multiview2"]));
        assert!(!sanitize_fingerprint_config(&mut malformed_gpu));

        // 4. Non-Adreno Android mobile GPU (ARM Mali) also strips desktop BC/S3TC/BPTC/RGTC.
        let mut mali = obj(json!({
            "navigator": {
                "platform": "Android",
                "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/159.0.0.0 Mobile Safari/537.36",
                "vendor": "Google Inc.",
                "language": "auto"
            },
            "client_hints": {
                "mobile": true,
                "grease_brand": "Not/A)Brand",
                "grease_version": "8",
                "grease_full_version": "8.0.0.0"
            },
            "screen": { "width": 412, "height": 892, "color_gamut": "srgb" },
            "webgl": {
                "vendor": "Google Inc. (ARM)",
                "renderer": "ANGLE (ARM, Mali-G68, OpenGL ES 3.2)",
                "extensions": ["WEBGL_compressed_texture_astc", "WEBGL_compressed_texture_s3tc"],
                "extensions_v2": ["EXT_texture_compression_rgtc"]
            },
            "webgpu": {
                "vendor": "arm",
                "architecture": "valhall",
                "subgroupMinSize": 16,
                "subgroupMaxSize": 16,
                "features": ["texture-compression-astc", "texture-compression-bc", "subgroup-size-control"]
            }
        }));
        assert!(sanitize_fingerprint_config(&mut mali));
        assert_eq!(mali["webgl"]["extensions"], json!(["WEBGL_compressed_texture_astc"]));
        assert_eq!(mali["webgl"]["extensions_v2"], json!([]));
        assert_eq!(mali["webgpu"]["features"], json!(["texture-compression-astc"]));
        assert!(!sanitize_fingerprint_config(&mut mali));
    }
}
