//! Cross-SDK parity & security regression tests for the Rust SDK:
//! - Platform alias normalization (`Win32`, `MacIntel`, `Linux x86_64`, `Linux armv81`)
//! - Unconditional Win10 WebGPU feature stripping in `settle_platform_version_for_host`
//! - `align_speech_default_voice` index-0 reorder + exact > primary > en-US + Android voices
//! - `engine_config` stripping `_meta` & non-`"profile"` `ui_language`
//! - Windows CLDR IANA timezone mapping + `host_locale_from` `@modifier` strip
//! - `is_reachable_relay_ip` RFC1918 / loopback / link-local / ULA / v4-mapped checks
//! - Fail-soft Widevine launcher auto-staging & GPU shader cache pre-warm
//! - `--shardx-camera` default & `.camera(false)` opt-out, `--disable-features=WebGPUService`, no `--remote-allow-origins=*`

use std::net::IpAddr;
use std::path::Path;

use serde_json::json;
use shardx::{
    align_speech_default_voice, build_launch_args, claims_windows10, default_screen_mode_for,
    engine_config, engine_config_for_host, host_locale_from, host_screen_scale, host_screen_size,
    is_reachable_relay_ip, normalize_platform, prewarm_gpu_shader_cache,
    prewarm_gpu_shader_cache_from, randomize_device_claims, randomize_hardware,
    randomize_platform_version_for_host, seed_widevine_from_launcher,
    settle_platform_version_for_host, valid_iana_timezone, windows_tz_to_iana,
    BuildLaunchArgsInput, LaunchOptions, Profile, ScreenStrategy, WebRtcMode,
    WINDOWS11_WEBGPU_FEATURES,
};

fn tmp_dir(prefix: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "{prefix}-{}-{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn platform_alias_normalization_and_unconditional_win10_webgpu_strip() {
    assert_eq!(normalize_platform("Win32"), "Windows");
    assert_eq!(normalize_platform("Win64"), "Windows");
    assert_eq!(normalize_platform("MacIntel"), "macOS");
    assert_eq!(normalize_platform("darwin"), "macOS");
    assert_eq!(normalize_platform("Linux x86_64"), "Linux");
    assert_eq!(normalize_platform("X11"), "Linux");
    assert_eq!(normalize_platform("Linux armv81"), "Android");
    assert_eq!(normalize_platform("Plan 9"), "");

    assert_eq!(default_screen_mode_for("MacIntel"), ScreenStrategy::CapToHost);
    assert_eq!(default_screen_mode_for("Win32"), ScreenStrategy::UseHost);
    assert_eq!(default_screen_mode_for("Linux x86_64"), ScreenStrategy::UseHost);
    assert_eq!(default_screen_mode_for("Linux armv81"), ScreenStrategy::Profile);

    // Win32 profile settles and strips Win11 WebGPU features even on a Win11 host (26100).
    let mut win32 = json!({
        "navigator": { "platform": "Win32", "platform_version": "10.0.0" },
        "client_hints": { "platform_version": "10.0.0" },
        "webgpu": { "features": ["subgroups", WINDOWS11_WEBGPU_FEATURES[0], WINDOWS11_WEBGPU_FEATURES[1], WINDOWS11_WEBGPU_FEATURES[2]] }
    });
    assert!(claims_windows10(&win32));
    assert!(settle_platform_version_for_host(&mut win32, Some(26100)));
    assert_eq!(win32["webgpu"]["features"], json!(["subgroups"]));
    assert!(!settle_platform_version_for_host(&mut win32, Some(26100)));

    // Unconditional drop on None host build (macOS/Linux host running Win10 profile).
    let mut win10_on_unix = json!({
        "navigator": { "platform": "Windows", "platform_version": "5.0.0" },
        "client_hints": { "platform_version": "5.0.0" },
        "webgpu": { "features": ["depth-clip-control", "subgroup-size-control", "atomic-vec2u-min-max"] }
    });
    assert!(settle_platform_version_for_host(&mut win10_on_unix, None));
    assert_eq!(win10_on_unix["navigator"]["platform_version"], "10.0.0");
    assert_eq!(win10_on_unix["webgpu"]["features"], json!(["depth-clip-control"]));

    // MacIntel chip-gated settling + hardware + device claims.
    let mut mac_intel = json!({
        "_meta": { "gpu_preset_id": "mac-m4-mbp14" },
        "navigator": { "platform": "MacIntel", "platform_version": "14.7" },
        "client_hints": { "platform_version": "14.7" },
        "webgl": { "renderer": "ANGLE (Apple, ANGLE Metal Renderer: Apple M4, Unspecified Version)" },
        "connection": { "rtt_msec": 0 }
    });
    assert!(settle_platform_version_for_host(&mut mac_intel, None));
    assert_eq!(mac_intel["navigator"]["platform_version"], "15.8.2");
    randomize_hardware(&mut mac_intel, None);
    assert_eq!(mac_intel["navigator"]["hardware_concurrency"], 10);
    randomize_device_claims(&mut mac_intel);
    assert!(matches!(mac_intel["audio"]["sample_rate"].as_u64(), Some(44100 | 48000)));

    // Linux x86_64 randomize_platform_version + randomize_device_claims.
    let mut linux_alias = json!({
        "navigator": { "platform": "Linux x86_64" },
        "client_hints": {},
        "connection": { "rtt_msec": 0 }
    });
    randomize_platform_version_for_host(&mut linux_alias, None);
    assert!(linux_alias["navigator"]["platform_version"]
        .as_str()
        .is_some_and(|v| v.contains('.')));
    randomize_device_claims(&mut linux_alias);
    assert_eq!(linux_alias["webauthn"]["uvpa"], json!(false));
    assert!(matches!(linux_alias["connection"]["rtt_msec"].as_u64(), Some(50 | 100 | 150)));
}

#[test]
fn align_speech_default_voice_reorders_index_0_and_populates_android() {
    let mk_voices = || {
        json!([
            { "name": "Microsoft Irina - Russian (Russia)", "lang": "ru-RU", "local_service": true, "is_default": true },
            { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": false },
            { "name": "Google US English", "lang": "en-US", "local_service": false, "is_default": false },
            { "name": "Google UK English Female", "lang": "en-GB", "local_service": false, "is_default": false },
            { "name": "Google français", "lang": "fr-FR", "local_service": false, "is_default": false }
        ])
    };

    // Exact BCP-47 match moves to index 0 (en-GB beats en-US).
    let mut en_gb = json!({ "navigator": { "language": "en-GB" }, "speech": { "voices": mk_voices() } });
    assert!(align_speech_default_voice(&mut en_gb));
    assert_eq!(en_gb["speech"]["voices"][0]["lang"], "en-GB");
    assert_eq!(en_gb["speech"]["voices"][0]["is_default"], true);
    assert!(en_gb["speech"]["voices"]
        .as_array()
        .unwrap()
        .iter()
        .skip(1)
        .all(|v| v["is_default"] == false));
    assert!(!align_speech_default_voice(&mut en_gb), "idempotent once aligned");

    // Primary language prefix fallback (en-AU -> en-US at index 0).
    let mut en_au = json!({ "navigator": { "language": "en-AU" }, "speech": { "voices": mk_voices() } });
    assert!(align_speech_default_voice(&mut en_au));
    assert_eq!(en_au["speech"]["voices"][0]["lang"], "en-US");

    // Unsupported locale falls back to en-US (never leaves ru-RU / de-DE default).
    let mut vi = json!({ "navigator": { "language": "vi-VN" }, "speech": { "voices": mk_voices() } });
    assert!(align_speech_default_voice(&mut vi));
    assert_eq!(vi["speech"]["voices"][0]["lang"], "en-US");

    // Empty defaults still aligns index 0.
    let mut no_def = json!({
        "navigator": { "language": "fr-FR" },
        "speech": { "voices": [
            { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": false },
            { "name": "Google français", "lang": "fr-FR", "local_service": false, "is_default": false }
        ] }
    });
    assert!(align_speech_default_voice(&mut no_def));
    assert_eq!(no_def["speech"]["voices"][0]["lang"], "fr-FR");
    assert_eq!(no_def["speech"]["voices"][0]["is_default"], true);

    // Android profile with absent speech gets locale-matched voices at index 0 (never as_IN).
    let mut android = json!({
        "navigator": { "language": "vi-VN", "user_agent": "Mozilla/5.0 (Linux; Android 14; Pixel 8)" },
        "client_hints": { "mobile": true, "platform": "Android" }
    });
    assert!(align_speech_default_voice(&mut android));
    let voices = android["speech"]["voices"].as_array().unwrap();
    assert!(voices.len() >= 2);
    assert_eq!(voices[0]["lang"], "vi-VN");
    assert_eq!(voices[0]["is_default"], true);
    assert_eq!(voices[0]["local_service"], true);
}

#[test]
fn engine_config_strips_meta_and_non_profile_ui_language() {
    let src = json!({
        "name": "p1",
        "_meta": { "gpu_preset_id": "win-rtx4060", "real_gpu": true },
        "ui_language": "host",
        "navigator": { "platform": "Windows" }
    });
    let out = engine_config(&src);
    assert!(out.get("_meta").is_none());
    assert!(out.get("ui_language").is_none());
    assert_eq!(src["_meta"]["gpu_preset_id"], "win-rtx4060");

    let opt_in = engine_config(&json!({ "name": "p2", "_meta": { "x": 1 }, "ui_language": "profile" }));
    assert!(opt_in.get("_meta").is_none());
    assert_eq!(opt_in["ui_language"], "profile");
}

#[test]
fn windows_tz_to_iana_and_host_locale_modifier_strip() {
    assert_eq!(windows_tz_to_iana("SE Asia Standard Time", None), Some("Asia/Bangkok"));
    assert_eq!(windows_tz_to_iana("SE Asia Standard Time", Some("US")), Some("Asia/Bangkok"));
    assert_eq!(windows_tz_to_iana("SE Asia Standard Time", Some("VN")), Some("Asia/Ho_Chi_Minh"));
    assert_eq!(windows_tz_to_iana("Eastern Standard Time", None), Some("America/New_York"));
    assert_eq!(windows_tz_to_iana("UTC", None), Some("UTC"));
    assert_eq!(windows_tz_to_iana("Not A Real Zone", None), None);
    for z in ["SE Asia Standard Time", "Pacific Standard Time", "GMT Standard Time", "Tokyo Standard Time"] {
        let iana = windows_tz_to_iana(z, None).unwrap();
        assert!(valid_iana_timezone(iana), "{z} -> {iana}");
    }

    assert_eq!(
        host_locale_from(|k| (k == "LANG").then(|| "sr_RS@latin".to_string())),
        Some("sr-RS".to_string())
    );
    assert_eq!(
        host_locale_from(|k| (k == "LC_ALL").then(|| "de_DE.UTF-8@euro".to_string())),
        Some("de-DE".to_string())
    );
    assert_eq!(
        host_locale_from(|k| (k == "LC_MESSAGES").then(|| "ca_ES@valencia".to_string())),
        Some("ca-ES".to_string())
    );
    assert_eq!(
        host_locale_from(|k| (k == "LANG").then(|| "C.UTF-8".to_string())),
        None
    );
}

#[test]
fn reachable_relay_ip_rejects_private_loopback_link_local() {
    for bad in [
        "0.0.0.0",
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.1.5",
        "169.254.1.1",
        "::",
        "::1",
        "fc00::1",
        "fe80::1",
        "::ffff:10.0.0.1",
    ] {
        let ip: IpAddr = bad.parse().unwrap();
        assert!(!is_reachable_relay_ip(ip), "{bad}");
    }
    for ok in ["203.0.113.5", "172.15.0.1", "172.32.0.1", "2001:4860:4864:5:8000::1"] {
        let ip: IpAddr = ok.parse().unwrap();
        assert!(is_reachable_relay_ip(ip), "{ok}");
    }
}

#[test]
fn camera_flag_webgpu_service_and_no_remote_allow_origins() {
    let win = Profile::new(json!({ "navigator": { "platform": "Windows" } }), Some("p1".into()));
    let default_opts = LaunchOptions { cdp: true, ..Default::default() };
    let args = build_launch_args(&BuildLaunchArgsInput {
        profile: &win,
        fp_file: Path::new("/tmp/fp.json"),
        udd: Path::new("/tmp/udd"),
        opts: &default_opts,
        use_real_screen: false,
        use_real_gpu: false,
        proxy_arg: None,
        proxy_tls_flags: &[],
        quic_enabled: false,
        webrtc_mode: WebRtcMode::Auto,
        webrtc_public_ip: None,
        x11: false,
    });
    assert!(args.iter().any(|a| a == "--shardx-camera"));
    assert!(args.iter().any(|a| a == "--disable-features=WebGPUService"));
    assert!(!args.iter().any(|a| a == "--disable-features=WebGPU"));
    assert!(args.iter().any(|a| a == "--remote-debugging-port=0"));
    assert!(!args.iter().any(|a| a == "--remote-allow-origins=*"));

    let opt_out = LaunchOptions::default().camera(false);
    let args2 = build_launch_args(&BuildLaunchArgsInput {
        profile: &win,
        fp_file: Path::new("/tmp/fp.json"),
        udd: Path::new("/tmp/udd"),
        opts: &opt_out,
        use_real_screen: false,
        use_real_gpu: false,
        proxy_arg: None,
        proxy_tls_flags: &[],
        quic_enabled: false,
        webrtc_mode: WebRtcMode::Auto,
        webrtc_public_ip: None,
        x11: false,
    });
    assert!(!args2.iter().any(|a| a == "--shardx-camera"));

    let merged_opts = LaunchOptions {
        extra_args: vec!["--disable-features=TranslateUI".into()],
        ..Default::default()
    };
    let merged = build_launch_args(&BuildLaunchArgsInput {
        profile: &win,
        fp_file: Path::new("/tmp/fp.json"),
        udd: Path::new("/tmp/udd"),
        opts: &merged_opts,
        use_real_screen: false,
        use_real_gpu: false,
        proxy_arg: None,
        proxy_tls_flags: &[],
        quic_enabled: false,
        webrtc_mode: WebRtcMode::Auto,
        webrtc_public_ip: None,
        x11: false,
    });
    let df: Vec<&String> = merged.iter().filter(|a| a.starts_with("--disable-features=")).collect();
    assert_eq!(df, vec!["--disable-features=TranslateUI,WebGPUService"]);
}

#[test]
fn widevine_launcher_seed_and_gpu_shader_cache_prewarm() {
    let root = tmp_dir("shardx-rs-cache-seed");
    let sdk_wv = root.join("sdk").join("widevine-cdm");
    let launcher_wv = root.join("launcher").join("widevine-cdm");

    assert_eq!(seed_widevine_from_launcher(&sdk_wv, Some(&launcher_wv)), None);
    std::fs::create_dir_all(&launcher_wv).unwrap();
    std::fs::write(launcher_wv.join("manifest.json"), r#"{"version":"4.10.2891.0"}"#).unwrap();
    std::fs::write(launcher_wv.join("cdm.bin"), "payload").unwrap();
    assert_eq!(
        seed_widevine_from_launcher(&sdk_wv, Some(&launcher_wv)),
        Some("4.10.2891.0".to_string())
    );
    assert_eq!(std::fs::read_to_string(sdk_wv.join("cdm.bin")).unwrap(), "payload");
    assert_eq!(seed_widevine_from_launcher(&sdk_wv, Some(&launcher_wv)), None);

    let shader_cache = root.join("launcher").join("gpu-shader-cache");
    std::fs::create_dir_all(shader_cache.join("Default").join("DawnWebGPUCache")).unwrap();
    std::fs::create_dir_all(shader_cache.join("GPUPersistentCache")).unwrap();
    std::fs::write(
        shader_cache.join("meta.json"),
        r#"{"engine_version":"159.0.8154.58","engine_build":"b1"}"#,
    )
    .unwrap();
    std::fs::write(shader_cache.join("Default").join("DawnWebGPUCache").join("blob.bin"), "shader-1").unwrap();
    std::fs::write(shader_cache.join("GPUPersistentCache").join("blob.bin"), "shader-2").unwrap();

    let udd = root.join("udd");
    std::fs::create_dir_all(udd.join("GPUPersistentCache")).unwrap();
    std::fs::write(udd.join("GPUPersistentCache").join("existing.bin"), "keep-me").unwrap();

    assert_eq!(prewarm_gpu_shader_cache_from(&shader_cache, &udd, "159.0.8154.58", "b2"), 0);
    assert_eq!(
        prewarm_gpu_shader_cache(&udd, "159.0.8154.58", "b1", &[root.join("missing"), shader_cache]),
        1
    );
    assert_eq!(
        std::fs::read_to_string(udd.join("Default").join("DawnWebGPUCache").join("blob.bin")).unwrap(),
        "shader-1"
    );
    assert_eq!(
        std::fs::read_to_string(udd.join("GPUPersistentCache").join("existing.bin")).unwrap(),
        "keep-me"
    );
    assert!(!udd.join("GPUPersistentCache").join("blob.bin").exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn build_launch_args_never_emits_webrtc_public_ip() {
    let win = Profile::new(json!({ "navigator": { "platform": "Windows" } }), Some("webrtc-1".into()));
    let opts = LaunchOptions {
        webrtc: Some(WebRtcMode::TcpOnly),
        webrtc_public_ip: Some("203.0.113.42".into()),
        ..Default::default()
    };
    let args = build_launch_args(&BuildLaunchArgsInput {
        profile: &win,
        fp_file: Path::new("/tmp/fp.json"),
        udd: Path::new("/tmp/udd"),
        opts: &opts,
        use_real_screen: false,
        use_real_gpu: false,
        proxy_arg: Some("socks5://127.0.0.1:1080"),
        proxy_tls_flags: &[],
        quic_enabled: false,
        webrtc_mode: WebRtcMode::TcpOnly,
        webrtc_public_ip: Some("203.0.113.42"),
        x11: false,
    });
    assert!(args.iter().any(|a| a == "--force-webrtc-ip-handling-policy=disable_non_proxied_udp"));
    assert!(args.iter().any(|a| a == "--shardx-webrtc-policy=tcp_only"));
    assert!(args.iter().any(|a| a == "--disable-quic"));
    assert!(!args.iter().any(|a| a.starts_with("--shardx-webrtc-public-ip")));
}

#[test]
fn build_launch_args_force_device_scale_factor_and_override() {
    let opts = LaunchOptions::default();
    for (dpr, expected) in [
        (json!(1), "--force-device-scale-factor=1"),
        (json!(2.0), "--force-device-scale-factor=2"),
        (json!(1.25), "--force-device-scale-factor=1.25"),
        (json!(2.8125), "--force-device-scale-factor=2.8125"),
    ] {
        let p = Profile::new(
            json!({
                "navigator": { "platform": "Windows" },
                "screen": { "width": 1920, "height": 1080, "device_pixel_ratio": dpr }
            }),
            Some("dpr".into()),
        );
        let args = build_launch_args(&BuildLaunchArgsInput {
            profile: &p,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &opts,
            use_real_screen: false,
            use_real_gpu: false,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: false,
        });
        assert!(args.iter().any(|a| a == expected), "expected {expected} in {args:?}");
    }

    // Invalid or missing DPR omits the flag.
    for screen in [
        json!({ "width": 1920, "height": 1080 }),
        json!({ "width": 1920, "height": 1080, "device_pixel_ratio": 0 }),
        json!({ "width": 1920, "height": 1080, "device_pixel_ratio": -1.25 }),
    ] {
        let p = Profile::new(
            json!({ "navigator": { "platform": "Windows" }, "screen": screen }),
            Some("dpr-bad".into()),
        );
        let args = build_launch_args(&BuildLaunchArgsInput {
            profile: &p,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &opts,
            use_real_screen: false,
            use_real_gpu: false,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: false,
        });
        assert!(!args.iter().any(|a| a.starts_with("--force-device-scale-factor")));
    }

    // Explicit extra_args override prevents duplicate flag.
    let p = Profile::new(
        json!({
            "navigator": { "platform": "macOS" },
            "screen": { "width": 1710, "height": 1112, "device_pixel_ratio": 2 }
        }),
        Some("dpr-override".into()),
    );
    for extra in [
        vec!["--force-device-scale-factor=1.5".to_string()],
        vec!["--force-device-scale-factor".to_string(), "1.5".to_string()],
    ] {
        let ov_opts = LaunchOptions { extra_args: extra, ..Default::default() };
        let args = build_launch_args(&BuildLaunchArgsInput {
            profile: &p,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &ov_opts,
            use_real_screen: false,
            use_real_gpu: false,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: false,
        });
        let matches = args
            .iter()
            .filter(|a| *a == "--force-device-scale-factor" || a.starts_with("--force-device-scale-factor="))
            .count();
        assert_eq!(matches, 1);
        assert!(!args.iter().any(|a| a == "--force-device-scale-factor=2"));
    }
}

#[test]
fn engine_config_same_os_media_devices_omission() {
    let md = json!({ "audio_input_count": 1, "audio_output_count": 1, "video_input_count": 1 });

    // Same-OS desktop without _meta.media_devices_custom omits media_devices without mutating source.
    let win_same = json!({ "navigator": { "platform": "Win32" }, "media_devices": md });
    let win_out = engine_config_for_host(&win_same, "Windows");
    assert!(win_out.get("media_devices").is_none());
    assert_eq!(win_same["media_devices"], md);

    // Same-OS desktop with _meta.media_devices_custom: true preserves media_devices.
    let win_custom = json!({
        "_meta": { "media_devices_custom": true },
        "navigator": { "platform": "Windows" },
        "media_devices": md
    });
    let win_custom_out = engine_config_for_host(&win_custom, "Windows");
    assert!(win_custom_out.get("_meta").is_none());
    assert_eq!(win_custom_out["media_devices"], md);

    // Cross-OS desktop preserves media_devices; same-OS macOS omits it.
    let mac_profile = json!({ "navigator": { "platform": "MacIntel" }, "media_devices": md });
    assert_eq!(engine_config_for_host(&mac_profile, "Windows")["media_devices"], md);
    assert!(engine_config_for_host(&mac_profile, "macOS").get("media_devices").is_none());

    // Mobile/Android preserves media_devices.
    let android = json!({
        "navigator": { "platform": "Linux armv81", "user_agent": "Mozilla/5.0 (Linux; Android 14; Pixel 8)" },
        "client_hints": { "mobile": true, "platform": "Android" },
        "media_devices": md
    });
    assert_eq!(engine_config_for_host(&android, "Linux")["media_devices"], md);
    assert_eq!(engine_config_for_host(&android, "Windows")["media_devices"], md);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_host_screen_size_and_scale() {
    let scale = host_screen_scale().expect("host_screen_scale on Windows");
    let (w, h) = host_screen_size().expect("host_screen_size on Windows");
    println!("RUST_LIVE_HOST: {w}x{h} @ {scale}");
    assert!(scale.is_finite() && scale > 0.0, "scale={scale}");
    assert!(w > 0 && h > 0, "size={w}x{h}");
}

#[test]
fn build_launch_args_wires_bus_port_token_and_sync_profile() {
    let p = Profile::new(json!({ "navigator": { "platform": "Windows" } }), Some("prof-123".into()));
    let full_opts = LaunchOptions {
        bus_port: Some(41234),
        bus_token: Some("secret-tok".into()),
        sync_profile: Some("sync-alias".into()),
        ..Default::default()
    };
    let full = build_launch_args(&BuildLaunchArgsInput {
        profile: &p,
        fp_file: Path::new("/tmp/fp.json"),
        udd: Path::new("/tmp/udd"),
        opts: &full_opts,
        use_real_screen: false,
        use_real_gpu: false,
        proxy_arg: None,
        proxy_tls_flags: &[],
        quic_enabled: false,
        webrtc_mode: WebRtcMode::Auto,
        webrtc_public_ip: None,
        x11: false,
    });
    assert!(full.iter().any(|a| a == "--shardx-bus=127.0.0.1:41234"));
    assert!(full.iter().any(|a| a == "--shardx-bus-token=secret-tok"));
    assert!(full.iter().any(|a| a == "--shardx-sync-profile=sync-alias"));

    let default_opts = LaunchOptions {
        bus_port: Some(65535),
        bus_token: None,
        sync_profile: Some(String::new()),
        ..Default::default()
    };
    let defaults = build_launch_args(&BuildLaunchArgsInput {
        profile: &p,
        fp_file: Path::new("/tmp/fp.json"),
        udd: Path::new("/tmp/udd"),
        opts: &default_opts,
        use_real_screen: false,
        use_real_gpu: false,
        proxy_arg: None,
        proxy_tls_flags: &[],
        quic_enabled: false,
        webrtc_mode: WebRtcMode::Auto,
        webrtc_public_ip: None,
        x11: false,
    });
    assert!(defaults.iter().any(|a| a == "--shardx-bus=127.0.0.1:65535"));
    assert!(defaults.iter().any(|a| a == "--shardx-bus-token="));
    assert!(defaults.iter().any(|a| a == "--shardx-sync-profile=prof-123"));

    for bad_port in [None, Some(0)] {
        let bad_opts = LaunchOptions {
            bus_port: bad_port,
            bus_token: Some("tok".into()),
            sync_profile: Some("sp".into()),
            ..Default::default()
        };
        let args = build_launch_args(&BuildLaunchArgsInput {
            profile: &p,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &bad_opts,
            use_real_screen: false,
            use_real_gpu: false,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: false,
        });
        assert!(!args.iter().any(|a| a.starts_with("--shardx-bus")));
        assert!(!args.iter().any(|a| a.starts_with("--shardx-sync-profile")));
    }
}

#[test]
fn engine_config_and_sanitize_edge_cases_parity() {
    let md = json!({ "audio_input_count": 2, "audio_output_count": 1, "video_input_count": 1 });

    for val in [json!(false), json!("true"), json!(1), json!(null)] {
        let out = engine_config_for_host(
            &json!({
                "_meta": { "media_devices_custom": val },
                "ui_language": "PROFILE",
                "navigator": { "platform": "Win32", "language": "en-US" },
                "media_devices": md,
            }),
            "Windows",
        );
        assert!(out.get("media_devices").is_none(), "val={val}");
        assert!(out.get("ui_language").is_none());
        assert!(out.get("_meta").is_none());
    }

    let tablet = engine_config_for_host(
        &json!({
            "client_hints": { "mobile": true },
            "ui_language": "profile",
            "navigator": { "language": "auto" },
            "media_devices": md,
            "speech": { "voices": [] },
        }),
        "Linux",
    );
    assert_eq!(tablet["media_devices"], md);
    assert_eq!(tablet["ui_language"], "profile");
    assert_eq!(tablet["navigator"]["language"], "auto");
    let voices = tablet["speech"]["voices"].as_array().unwrap();
    assert_eq!(voices.len(), 60);
    assert_eq!(voices[0]["lang"], "en-US");
    assert_eq!(voices[0]["is_default"], true);

    let legacy_speech = json!({
        "navigator": { "platform": "Win32", "language": "iw-IL" },
        "speech": {
            "voices": [
                { "name": "Google Deutsch", "lang": "de-DE", "local_service": false, "is_default": true },
                { "name": "Hebrew Voice", "lang": "he-IL", "local_service": true, "is_default": true },
                { "name": "Google US English", "lang": "en-US", "local_service": false, "is_default": false }
            ]
        }
    });
    let aligned = engine_config_for_host(&legacy_speech, "Windows");
    assert_eq!(aligned["speech"]["voices"][0]["lang"], "he-IL");
    assert_eq!(aligned["speech"]["voices"][0]["is_default"], true);
    assert_eq!(aligned["speech"]["voices"][1]["is_default"], false);
    assert_eq!(aligned["speech"]["voices"][2]["is_default"], false);
    assert_eq!(engine_config_for_host(&aligned, "Windows"), aligned);
}

#[test]
fn build_launch_args_parity_across_all_seven_flags() {
    let win = Profile::new(
        json!({
            "navigator": { "platform": "Windows" },
            "screen": { "device_pixel_ratio": 1.25 }
        }),
        Some("prof-r29".into()),
    );
    let opts = LaunchOptions {
        bus_port: Some(9123),
        bus_token: Some("tok-9123".into()),
        sync_profile: Some("sync-9123".into()),
        extra_args: vec!["--disable-features=TranslateUI".into()],
        ..Default::default()
    };
    let args = build_launch_args(&BuildLaunchArgsInput {
        profile: &win,
        fp_file: Path::new("/tmp/fp.json"),
        udd: Path::new("/tmp/udd"),
        opts: &opts,
        use_real_screen: false,
        use_real_gpu: false,
        proxy_arg: None,
        proxy_tls_flags: &[],
        quic_enabled: false,
        webrtc_mode: WebRtcMode::Auto,
        webrtc_public_ip: None,
        x11: true,
    });
    assert!(args.iter().any(|a| a == "--no-first-run"));
    assert!(args.iter().any(|a| a == "--shardx-bus=127.0.0.1:9123"));
    assert!(args.iter().any(|a| a == "--shardx-bus-token=tok-9123"));
    assert!(args.iter().any(|a| a == "--shardx-sync-profile=sync-9123"));
    assert!(args.iter().any(|a| a == "--force-device-scale-factor=1.25"));
    assert!(args.iter().any(|a| a == "--ozone-platform=x11"));
    assert_eq!(
        args.last().map(String::as_str),
        Some("--disable-features=TranslateUI,WebGPUService")
    );

    let webgpu_prof = Profile::new(
        json!({
            "navigator": { "platform": "Windows" },
            "webgpu": { "limits": { "maxBufferSize": 1024 } },
            "screen": { "device_pixel_ratio": 2.0 }
        }),
        Some("prof-wgpu".into()),
    );
    let opts2 = LaunchOptions {
        extra_args: vec!["--ozone-platform=wayland".into()],
        ..Default::default()
    };
    let args2 = build_launch_args(&BuildLaunchArgsInput {
        profile: &webgpu_prof,
        fp_file: Path::new("/tmp/fp.json"),
        udd: Path::new("/tmp/udd"),
        opts: &opts2,
        use_real_screen: false,
        use_real_gpu: false,
        proxy_arg: None,
        proxy_tls_flags: &[],
        quic_enabled: false,
        webrtc_mode: WebRtcMode::Auto,
        webrtc_public_ip: None,
        x11: true,
    });
    assert!(args2.iter().any(|a| a == "--no-first-run"));
    assert!(args2.iter().any(|a| a == "--force-device-scale-factor=2"));
    assert!(!args2.iter().any(|a| a == "--ozone-platform=x11"));
    assert!(args2.iter().any(|a| a == "--ozone-platform=wayland"));
    assert!(!args2.iter().any(|a| a.contains("WebGPUService")));
}
