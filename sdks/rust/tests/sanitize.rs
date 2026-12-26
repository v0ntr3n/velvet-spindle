//! Comprehensive integration tests for `sanitize_fingerprint_config()`,
//! `engine_config()` sanitization parity, Win10/Win11 taskbar & window geometry
//! clamping, and full 60-entry `ANDROID_TTS_VOICES` catalog parity in Rust SDK.

use std::collections::HashSet;

use serde_json::json;
use shardx::{
    align_speech_default_voice, align_speech_default_voice_for_host,
    apply_screen_strategy_with_host, engine_config, sanitize_fingerprint_config, ScreenStrategy,
    ANDROID_TTS_VOICES, DESKTOP_OUTER_HEIGHT_MARGIN,
};

#[test]
fn webgpu_zero_subgroups_null_limits_and_rdna2_fix() {
    let mut hd5300 = json!({
        "navigator": { "platform": "Windows", "platform_version": "10.0.0" },
        "client_hints": { "platform_version": "10.0.0" },
        "webgpu": {
            "vendor": "intel",
            "architecture": "gen-8",
            "subgroupMinSize": 0,
            "subgroupMaxSize": 0,
            "features": ["depth-clip-control", "subgroups", "subgroup-size-control", "shader-f16"],
            "limits": {
                "maxTextureDimension2D": 16384,
                "maxImmediateSize": null,
                "maxInterStageShaderComponents": null
            }
        }
    });
    assert!(sanitize_fingerprint_config(&mut hd5300));
    assert!(hd5300["webgpu"].get("subgroupMinSize").is_none());
    assert!(hd5300["webgpu"].get("subgroupMaxSize").is_none());
    assert_eq!(hd5300["webgpu"]["features"], json!(["depth-clip-control", "shader-f16"]));
    assert_eq!(hd5300["webgpu"]["limits"], json!({ "maxTextureDimension2D": 16384 }));
    assert!(!sanitize_fingerprint_config(&mut hd5300), "idempotent");

    let mut rdna2 = json!({
        "navigator": { "platform": "Windows", "platform_version": "19.0.0" },
        "webgpu": {
            "vendor": "amd",
            "architecture": "rdna-2",
            "subgroupMinSize": 64,
            "subgroupMaxSize": 64,
            "features": ["subgroups"]
        }
    });
    assert!(sanitize_fingerprint_config(&mut rdna2));
    assert_eq!(rdna2["webgpu"]["subgroupMinSize"], 32);
    assert_eq!(rdna2["webgpu"]["subgroupMaxSize"], 64);
    assert!(!sanitize_fingerprint_config(&mut rdna2), "idempotent");

    let mut gcn = json!({
        "navigator": { "platform": "Windows", "platform_version": "19.0.0" },
        "webgpu": {
            "vendor": "amd",
            "architecture": "gcn-5",
            "subgroupMinSize": 64,
            "subgroupMaxSize": 64,
            "features": ["subgroups"]
        }
    });
    assert!(!sanitize_fingerprint_config(&mut gcn));
    assert_eq!(gcn["webgpu"]["subgroupMinSize"], 64);
}

#[test]
fn mobile_adreno_desktop_compression_strip_phone_and_tablet() {
    for is_tablet in [false, true] {
        let ua = if is_tablet {
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Safari/537.36"
        } else {
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Mobile Safari/537.36"
        };
        let mut adreno = json!({
            "navigator": {
                "platform": "Android",
                "user_agent": ua,
                "vendor": "Google Inc.",
                "language": "en-US",
                "languages": ["en-US", "en"],
                "accept_language": "en-US,en;q=0.9"
            },
            "icu_locale": "en-US",
            "client_hints": {
                "mobile": !is_tablet,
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
                "features": [
                    "texture-compression-astc",
                    "texture-compression-astc-sliced-3d",
                    "texture-compression-etc2",
                    "texture-compression-bc",
                    "texture-compression-bc-sliced-3d"
                ]
            }
        });
        assert!(sanitize_fingerprint_config(&mut adreno));
        assert_eq!(
            adreno["webgpu"]["features"],
            json!([
                "texture-compression-astc",
                "texture-compression-astc-sliced-3d",
                "texture-compression-etc2"
            ])
        );
        assert_eq!(
            adreno["webgl"]["extensions"],
            json!([
                "WEBGL_compressed_texture_astc",
                "WEBGL_compressed_texture_etc",
                "WEBGL_compressed_texture_etc1"
            ])
        );
        assert_eq!(adreno["webgl"]["extensions_v2"], json!(["WEBGL_compressed_texture_astc"]));
        assert!(!sanitize_fingerprint_config(&mut adreno), "idempotent");
    }

    let mut desktop = json!({
        "navigator": { "platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
        "webgl": {
            "vendor": "Google Inc. (NVIDIA)",
            "renderer": "ANGLE (NVIDIA, RTX 4060)",
            "extensions": ["WEBGL_compressed_texture_s3tc", "EXT_texture_compression_bptc", "EXT_texture_compression_rgtc"]
        },
        "webgpu": {
            "vendor": "nvidia",
            "features": ["texture-compression-bc", "texture-compression-bc-sliced-3d"]
        }
    });
    assert!(!sanitize_fingerprint_config(&mut desktop));
    assert_eq!(desktop["webgpu"]["features"].as_array().unwrap().len(), 2);
    assert_eq!(desktop["webgl"]["extensions"].as_array().unwrap().len(), 3);
}

#[test]
fn android_metadata_backfill_float32_dpr_battery_and_connection() {
    let mut android = json!({
        "navigator": {
            "platform": "Android",
            "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/159.0.0.0 Mobile Safari/537.36",
            "language": "vi-VN",
            "max_touch_points": 5
        },
        "client_hints": { "mobile": true, "platform_version": "15.0.0" },
        "screen": {
            "width": 424,
            "height": 942,
            "avail_width": 424,
            "avail_height": 942,
            "device_pixel_ratio": 2.549999952316284
        },
        "window": { "outer_width": 424, "outer_height": 942, "inner_width": 424, "inner_height": 850 },
        "battery": { "charging": true, "level": 1, "charging_time": "Infinity", "discharging_time": "Infinity" },
        "connection": { "effective_type": "4g", "rtt_msec": 100, "save_data": false }
    });
    assert!(sanitize_fingerprint_config(&mut android));
    assert_eq!(android["navigator"]["vendor"], "Google Inc.");
    assert_eq!(android["client_hints"]["grease_brand"], "Not/A)Brand");
    assert_eq!(android["client_hints"]["grease_version"], "8");
    assert_eq!(android["client_hints"]["grease_full_version"], "8.0.0.0");
    assert_eq!(android["screen"]["color_gamut"], "srgb");
    assert_eq!(android["screen"]["device_pixel_ratio"], json!(2.55));
    assert_eq!(android["navigator"]["languages"], json!(["vi-VN", "vi", "fr-FR", "fr", "en-US", "en"]));
    assert_eq!(
        android["navigator"]["accept_language"],
        "vi-VN,vi;q=0.9,fr-FR;q=0.8,fr;q=0.7,en-US;q=0.6,en;q=0.5"
    );
    assert_eq!(android["icu_locale"], "vi-VN");
    assert!(android["battery"]["charging_time"].is_null());
    assert!(android["battery"]["discharging_time"].is_null());
    assert!(android["connection"].get("save_data").is_none());
    assert_eq!(android["navigator"]["max_touch_points"], 5);
    assert_eq!(android["screen"]["avail_height"], 942);
    assert_eq!(android["speech"]["voices"].as_array().unwrap().len(), 60);
    assert_eq!(android["speech"]["voices"][0]["lang"], "vi-VN");
    assert_eq!(android["speech"]["voices"][0]["is_default"], true);
    assert!(!sanitize_fingerprint_config(&mut android), "idempotent");

    let mut exact_dpr = json!({
        "screen": { "width": 1808, "height": 1017, "avail_width": 1808, "avail_height": 985, "device_pixel_ratio": 1.0625 }
    });
    assert!(!sanitize_fingerprint_config(&mut exact_dpr));
    assert_eq!(exact_dpr["screen"]["device_pixel_ratio"], json!(1.0625));

    let mut raw_auto = json!({
        "navigator": { "platform": "Android", "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Mobile", "language": "auto" },
        "client_hints": { "mobile": true }
    });
    assert!(sanitize_fingerprint_config(&mut raw_auto));
    assert_eq!(raw_auto["navigator"]["language"], "auto");
    assert_eq!(raw_auto["navigator"]["languages"], json!(["en-US", "en"]));
    assert_eq!(raw_auto["navigator"]["accept_language"], "en-US,en;q=0.9");
    assert_eq!(raw_auto["icu_locale"], "en-US");
    assert_eq!(raw_auto["speech"]["voices"].as_array().unwrap().len(), 60);
    assert_eq!(raw_auto["speech"]["voices"][0]["lang"], "en-US");
    assert_eq!(raw_auto["speech"]["voices"][0]["is_default"], true);
}

#[test]
fn non_laptop_touch_and_linux_webauthn() {
    let mut non_laptop = json!({
        "navigator": { "platform": "Windows", "max_touch_points": 10 },
        "battery": { "laptop": false }
    });
    assert!(sanitize_fingerprint_config(&mut non_laptop));
    assert_eq!(non_laptop["navigator"]["max_touch_points"], 0);

    let mut rtx5090 = json!({
        "navigator": { "platform": "Windows", "max_touch_points": 10 },
        "battery": { "charging": true, "level": 1, "charging_time": 0, "discharging_time": "Infinity" }
    });
    assert!(sanitize_fingerprint_config(&mut rtx5090));
    assert_eq!(rtx5090["navigator"]["max_touch_points"], 0);
    assert!(rtx5090["battery"]["discharging_time"].is_null());

    let mut laptop = json!({
        "navigator": { "platform": "Windows", "max_touch_points": 10 },
        "battery": { "laptop": true }
    });
    assert!(!sanitize_fingerprint_config(&mut laptop));
    assert_eq!(laptop["navigator"]["max_touch_points"], 10);

    let mut linux = json!({
        "navigator": { "platform": "Linux x86_64", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)" },
        "webauthn": { "uvpa": true }
    });
    assert!(sanitize_fingerprint_config(&mut linux));
    assert_eq!(linux["webauthn"]["uvpa"], json!(false));
    assert!(!sanitize_fingerprint_config(&mut linux));
}

#[test]
fn taskbar_dock_insets_and_window_geometry_clamp() {
    let mut win11 = json!({
        "navigator": { "platform": "Windows", "platform_version": "19.0.0" },
        "client_hints": { "platform_version": "19.0.0" },
        "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1040, "avail_top": 0 },
        "window": { "outer_width": 1920, "outer_height": 1039, "inner_width": 1920, "inner_height": 952 }
    });
    assert!(sanitize_fingerprint_config(&mut win11));
    assert_eq!(win11["screen"]["avail_height"], 1032);
    assert!(win11["window"]["outer_height"].as_i64().unwrap() <= win11["screen"]["avail_height"].as_i64().unwrap());
    assert_eq!(win11["window"]["outer_height"], 1032 - DESKTOP_OUTER_HEIGHT_MARGIN);
    assert_eq!(
        win11["window"]["inner_height"],
        win11["window"]["outer_height"].as_i64().unwrap() - 87
    );
    assert!(!sanitize_fingerprint_config(&mut win11), "idempotent");

    let mut win10 = json!({
        "navigator": { "platform": "Windows", "platform_version": "10.0.0" },
        "client_hints": { "platform_version": "10.0.0" },
        "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1080 },
        "window": { "outer_width": 2000, "outer_height": 1080, "inner_width": 2000, "inner_height": 993 }
    });
    assert!(sanitize_fingerprint_config(&mut win10));
    assert_eq!(win10["screen"]["avail_height"], 1040);
    assert_eq!(win10["window"]["outer_width"], 1920);
    assert_eq!(win10["window"]["outer_height"], 1040 - DESKTOP_OUTER_HEIGHT_MARGIN);
    assert_eq!(win10["window"]["inner_width"], 1920);
    assert_eq!(
        win10["window"]["inner_height"],
        win10["window"]["outer_height"].as_i64().unwrap() - 87
    );

    let mut win11_host = json!({
        "navigator": { "platform": "Windows", "platform_version": "19.0.0" },
        "client_hints": { "platform_version": "19.0.0" },
        "screen": { "width": 1920, "height": 1080 }
    });
    apply_screen_strategy_with_host(&mut win11_host, ScreenStrategy::UseHost, Some((1920, 1080)), Some(1.0));
    assert_eq!(win11_host["screen"]["avail_height"], 1032);

    let mut mac = json!({
        "navigator": { "platform": "macOS", "user_agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" },
        "screen": { "width": 1440, "height": 900, "avail_width": 1440, "avail_height": 874, "avail_top": 26 },
        "window": { "outer_width": 1440, "outer_height": 873, "inner_width": 1440, "inner_height": 786 }
    });
    assert!(sanitize_fingerprint_config(&mut mac));
    assert!(mac["screen"]["avail_top"].as_i64().unwrap() >= 24);
    assert!(
        mac["screen"]["avail_top"].as_i64().unwrap() + mac["screen"]["avail_height"].as_i64().unwrap()
            < mac["screen"]["height"].as_i64().unwrap()
    );
    assert!(mac["window"]["outer_height"].as_i64().unwrap() <= mac["screen"]["avail_height"].as_i64().unwrap());

    let mut linux_zero = json!({
        "navigator": { "platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)" },
        "webauthn": { "uvpa": false },
        "screen": { "width": 1808, "height": 1017, "avail_width": 1808, "avail_height": 1017 },
        "window": { "outer_width": 1808, "outer_height": 1016, "inner_width": 1808, "inner_height": 929 }
    });
    assert!(sanitize_fingerprint_config(&mut linux_zero));
    assert_eq!(linux_zero["screen"]["avail_height"], 985);
    assert!(linux_zero["window"]["outer_height"].as_i64().unwrap() <= linux_zero["screen"]["avail_height"].as_i64().unwrap());

    // Windows 1.25x DPR mod-4 regression (#73): avail_height=816 (0 mod 4) with outer_height=815
    // (3 mod 4 -> +2 DIP -> 817 > 816) clamps to 814 (2 mod 4 -> +1 DIP -> 815 <= 816).
    let mut win_125_dpr = json!({
        "navigator": { "platform": "Windows", "platform_version": "19.0.0" },
        "client_hints": { "platform_version": "19.0.0" },
        "screen": { "width": 1536, "height": 864, "avail_width": 1536, "avail_height": 816, "device_pixel_ratio": 1.25 },
        "window": { "outer_width": 1536, "outer_height": 815, "inner_width": 1536, "inner_height": 728 }
    });
    assert_eq!(DESKTOP_OUTER_HEIGHT_MARGIN, 2);
    assert!(sanitize_fingerprint_config(&mut win_125_dpr));
    assert_eq!(win_125_dpr["window"]["outer_height"], 814);
    assert_eq!(win_125_dpr["window"]["inner_height"], 727);
    assert!(!sanitize_fingerprint_config(&mut win_125_dpr), "idempotent");

    let mut linux_gnome = json!({
        "navigator": { "platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)" },
        "webauthn": { "uvpa": false },
        "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1053, "avail_top": 27 },
        "window": { "outer_width": 1920, "outer_height": 1051, "inner_width": 1920, "inner_height": 964 }
    });
    assert!(!sanitize_fingerprint_config(&mut linux_gnome));
}

#[test]
fn android_60_voice_catalog_parity() {
    assert_eq!(ANDROID_TTS_VOICES.len(), 60);
    assert_eq!(ANDROID_TTS_VOICES[0], ("English United States", "en-US"));
    let unique_langs: HashSet<&str> = ANDROID_TTS_VOICES.iter().map(|&(_, l)| l).collect();
    assert_eq!(unique_langs.len(), 60);

    let mut vi = json!({
        "navigator": { "language": "vi-VN", "user_agent": "Mozilla/5.0 (Linux; Android 14; Pixel 8)" },
        "client_hints": { "mobile": true }
    });
    assert!(align_speech_default_voice(&mut vi));
    let voices = vi["speech"]["voices"].as_array().unwrap();
    assert_eq!(voices.len(), 60);
    assert_eq!(voices[0]["lang"], "vi-VN");
    assert_eq!(voices[0]["name"], "Vietnamese Vietnam");
    assert_eq!(voices[0]["is_default"], true);
    assert!(voices[1..]
        .iter()
        .all(|v| v["is_default"] == false && v["local_service"] == true));
    assert!(!align_speech_default_voice(&mut vi), "idempotent");

    for (raw_tag, expected) in [("iw-IL", "he-IL"), ("in-ID", "id-ID"), ("tl-PH", "fil-PH")] {
        let mut p = json!({ "navigator": { "language": raw_tag, "platform": "Android" } });
        assert!(align_speech_default_voice(&mut p), "{raw_tag}");
        let vs = p["speech"]["voices"].as_array().unwrap();
        assert_eq!(vs.len(), 60);
        assert_eq!(vs[0]["lang"], expected, "{raw_tag}");
        assert_eq!(vs[0]["is_default"], true);
    }

    let mut es419 = json!({ "navigator": { "language": "es-419", "platform": "Android" } });
    assert!(align_speech_default_voice(&mut es419));
    assert_eq!(es419["speech"]["voices"][0]["lang"], "es-US");

    let mut unknown = json!({ "navigator": { "language": "fo-FO", "platform": "Android" } });
    assert!(align_speech_default_voice(&mut unknown));
    let uvs = unknown["speech"]["voices"].as_array().unwrap();
    assert_eq!(uvs.len(), 60);
    assert_eq!(uvs[0]["lang"], "en-US");
    assert_eq!(uvs[0]["is_default"], true);
}

#[test]
fn engine_config_sanitizes_without_mutating_source() {
    let src = json!({
        "name": "dirty-profile",
        "_meta": { "gpu_preset_id": "win-hd5300" },
        "ui_language": "host",
        "navigator": { "platform": "Windows", "platform_version": "19.0.0", "max_touch_points": 10 },
        "client_hints": { "platform_version": "19.0.0" },
        "screen": {
            "width": 1920,
            "height": 1080,
            "avail_width": 1920,
            "avail_height": 1040,
            "device_pixel_ratio": 2.549999952316284
        },
        "window": { "outer_width": 1920, "outer_height": 1039, "inner_width": 1920, "inner_height": 952 },
        "battery": { "laptop": false, "discharging_time": "Infinity" },
        "connection": { "rtt_msec": 50, "save_data": false },
        "webgpu": {
            "vendor": "intel",
            "architecture": "gen-8",
            "subgroupMinSize": 0,
            "subgroupMaxSize": 0,
            "features": ["subgroups", "subgroup-size-control", "depth-clip-control"],
            "limits": { "maxTextureDimension2D": 16384, "maxImmediateSize": null }
        }
    });
    let out = engine_config(&src);
    assert!(out.get("_meta").is_none());
    assert!(out.get("ui_language").is_none());
    assert_eq!(out["navigator"]["max_touch_points"], 0);
    assert_eq!(out["screen"]["avail_height"], 1032);
    assert_eq!(out["screen"]["device_pixel_ratio"], json!(2.55));
    assert!(out["window"]["outer_height"].as_i64().unwrap() <= out["screen"]["avail_height"].as_i64().unwrap());
    assert!(out["battery"]["discharging_time"].is_null());
    assert!(out["connection"].get("save_data").is_none());
    assert!(out["webgpu"].get("subgroupMinSize").is_none());
    assert_eq!(out["webgpu"]["features"], json!(["depth-clip-control"]));
    assert_eq!(out["webgpu"]["limits"], json!({ "maxTextureDimension2D": 16384 }));

    // Source Value untouched.
    assert_eq!(src["_meta"]["gpu_preset_id"], "win-hd5300");
    assert_eq!(src["navigator"]["max_touch_points"], 10);
    assert_eq!(src["screen"]["avail_height"], 1040);
    assert_eq!(src["webgpu"]["subgroupMinSize"], 0);
    assert_eq!(src["connection"]["save_data"], json!(false));
}

#[test]
fn macos_remote_voice_block_promotion_and_same_os_canonical_order() {
    // Cross-OS (macOS on Windows host): Samantha [en-US] already at index 0 (local_service: true),
    // but Google Deutsch [de-DE] sits first in the local_service: false remote block (#81).
    let mut mac_en = json!({
        "navigator": { "platform": "macOS", "language": "en-US" },
        "speech": {
            "voices": [
                { "name": "Samantha", "lang": "en-US", "local_service": true, "is_default": true },
                { "name": "Anna", "lang": "de-DE", "local_service": true, "is_default": false },
                { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": false },
                { "name": "Google US English", "lang": "en-US", "local_service": false, "is_default": false },
                { "name": "Google français", "lang": "fr-FR", "local_service": false, "is_default": false }
            ]
        }
    });
    assert!(align_speech_default_voice_for_host(&mut mac_en, "Windows"));
    {
        let voices = mac_en["speech"]["voices"].as_array().unwrap();
        assert_eq!(voices[0]["name"], "Samantha");
        assert_eq!(voices[0]["is_default"], true);
        assert_eq!(voices[2]["name"], "Google US English");
        assert_eq!(voices[2]["local_service"], false);
        assert_eq!(voices[2]["is_default"], false);
        assert!(voices[1..].iter().all(|v| v["is_default"] == false));
    }
    assert!(!align_speech_default_voice_for_host(&mut mac_en, "Windows"), "idempotent");

    // Unmatched remote locale (vi-VN) on cross-OS promotes en-US fallback to first remote slot.
    let mut mac_vi = json!({
        "navigator": { "platform": "macOS", "language": "vi-VN" },
        "speech": {
            "voices": [
                { "name": "Linh", "lang": "vi-VN", "local_service": true, "is_default": true },
                { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": false },
                { "name": "Google US English", "lang": "en-US", "local_service": false, "is_default": false }
            ]
        }
    });
    assert!(align_speech_default_voice_for_host(&mut mac_vi, "Windows"));
    assert_eq!(mac_vi["speech"]["voices"][0]["name"], "Linh");
    assert_eq!(mac_vi["speech"]["voices"][0]["is_default"], true);
    assert_eq!(mac_vi["speech"]["voices"][1]["name"], "Google US English");
    assert_eq!(mac_vi["speech"]["voices"][1]["is_default"], false);
    assert!(!align_speech_default_voice_for_host(&mut mac_vi, "Windows"), "idempotent");

    // Same-OS (Windows profile on Windows host) with local_service: true at index 0:
    // restores canonical Chrome remote Google voice order (Google Deutsch first, Google US English second, ...).
    let mut win_same_os = json!({
        "navigator": { "platform": "Win32", "language": "ja-JP" },
        "speech": {
            "voices": [
                { "name": "Microsoft Ayumi - Japanese (Japan)", "lang": "ja-JP", "local_service": true, "is_default": true },
                { "name": "Microsoft Haruka - Japanese (Japan)", "lang": "ja-JP", "local_service": true, "is_default": false },
                { "name": "Google 日本語", "lang": "ja-JP", "local_service": false, "is_default": false },
                { "name": "Google\u{00a0}普通话（中国大陆）", "lang": "zh-CN", "local_service": false, "is_default": false },
                { "name": "Google US English", "lang": "en-US", "local_service": false, "is_default": false },
                { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": false },
                { "name": "Google UK English Female", "lang": "en-GB", "local_service": false, "is_default": false }
            ]
        }
    });
    assert!(align_speech_default_voice_for_host(&mut win_same_os, "Windows"));
    {
        let voices = win_same_os["speech"]["voices"].as_array().unwrap();
        assert_eq!(voices[0]["name"], "Microsoft Ayumi - Japanese (Japan)");
        assert_eq!(voices[0]["is_default"], true);
        let remote_names: Vec<&str> = voices[2..]
            .iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            remote_names,
            vec![
                "Google Deutsch",
                "Google US English",
                "Google UK English Female",
                "Google 日本語",
                "Google\u{00a0}普通话（中国大陆）",
            ]
        );
        assert!(voices[1..].iter().all(|v| v["is_default"] == false));
    }
    assert!(!align_speech_default_voice_for_host(&mut win_same_os, "Windows"), "idempotent once canonical");

    // Same-OS (macOS on macOS) restores canonical order instead of promoting Google US English ahead of Google Deutsch.
    assert!(align_speech_default_voice_for_host(&mut mac_en, "macOS"));
    let mac_remotes: Vec<&str> = mac_en["speech"]["voices"].as_array().unwrap()[2..]
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(mac_remotes, vec!["Google Deutsch", "Google US English", "Google français"]);
    assert!(!align_speech_default_voice_for_host(&mut mac_en, "macOS"), "idempotent on same-OS macOS");

    // Same-OS desktop with local voices whose locales don't match navigator.language
    // MUST keep a local_service: true voice strictly at index 0 AND canonically sort
    // remote Google voices at i > 0 (never promote Google US English to index 0).
    let mut win_ja_en = json!({
        "navigator": { "platform": "Win32", "language": "en-US" },
        "speech": {
            "voices": [
                { "name": "Microsoft Ayumi - Japanese (Japan)", "lang": "ja-JP", "local_service": true, "is_default": true },
                { "name": "Microsoft Haruka - Japanese (Japan)", "lang": "ja-JP", "local_service": true, "is_default": false },
                { "name": "Google 日本語", "lang": "ja-JP", "local_service": false, "is_default": false },
                { "name": "Google US English", "lang": "en-US", "local_service": false, "is_default": false },
                { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": false }
            ]
        }
    });
    assert!(align_speech_default_voice_for_host(&mut win_ja_en, "Windows"));
    {
        let voices = win_ja_en["speech"]["voices"].as_array().unwrap();
        assert_eq!(voices[0]["local_service"], true);
        assert_eq!(voices[0]["name"], "Microsoft Ayumi - Japanese (Japan)");
        assert_eq!(voices[0]["is_default"], true);
        let remote_names: Vec<&str> = voices[2..].iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(remote_names, vec!["Google Deutsch", "Google US English", "Google 日本語"]);
        assert!(voices[1..].iter().all(|v| v["is_default"] == false));
    }
    assert!(!align_speech_default_voice_for_host(&mut win_ja_en, "Windows"), "idempotent");

    // Same-OS desktop where voices[0] was remote while a local voice exists later:
    // moves local voice to index 0 and sorts remaining remote voices canonically.
    let mut win_local_later = json!({
        "navigator": { "platform": "Win32", "language": "fr-FR" },
        "speech": {
            "voices": [
                { "name": "Google français", "lang": "fr-FR", "local_service": false, "is_default": true },
                { "name": "Google US English", "lang": "en-US", "local_service": false, "is_default": false },
                { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": false },
                { "name": "Microsoft Haruka - Japanese (Japan)", "lang": "ja-JP", "local_service": true, "is_default": false }
            ]
        }
    });
    assert!(align_speech_default_voice_for_host(&mut win_local_later, "Windows"));
    {
        let voices = win_local_later["speech"]["voices"].as_array().unwrap();
        assert_eq!(voices[0]["local_service"], true);
        assert_eq!(voices[0]["name"], "Microsoft Haruka - Japanese (Japan)");
        let remote_names: Vec<&str> = voices[1..].iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(remote_names, vec!["Google Deutsch", "Google US English", "Google français"]);
    }
    assert!(!align_speech_default_voice_for_host(&mut win_local_later, "Windows"), "idempotent");

    // Same-OS desktop with ONLY remote voices (has_local == false, e.g. Linux desktop):
    // promotes matched locale to index 0 AND unconditionally sorts remaining remotes (i > 0) canonically.
    let mut linux_remote = json!({
        "navigator": { "platform": "Linux x86_64", "language": "fr-FR" },
        "speech": {
            "voices": [
                { "name": "Google 日本語", "lang": "ja-JP", "local_service": false, "is_default": true },
                { "name": "Google US English", "lang": "en-US", "local_service": false, "is_default": false },
                { "name": "Google français", "lang": "fr-FR", "local_service": false, "is_default": false },
                { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": false }
            ]
        }
    });
    assert!(align_speech_default_voice_for_host(&mut linux_remote, "Linux"));
    {
        let voices = linux_remote["speech"]["voices"].as_array().unwrap();
        assert_eq!(voices[0]["name"], "Google français");
        assert_eq!(voices[0]["is_default"], true);
        let remote_names: Vec<&str> = voices[1..].iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(remote_names, vec!["Google Deutsch", "Google US English", "Google 日本語"]);
    }
    assert!(!align_speech_default_voice_for_host(&mut linux_remote, "Linux"), "idempotent");
}
