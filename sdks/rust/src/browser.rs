//! Browser launch + lifecycle. Spawns the ShardX engine with the same
//! spoofing flags the desktop launcher uses, plus pre-launch auto-resolve,
//! screen strategy, UDP probe, and the Widevine CDM from Google put into the
//! profile before the engine starts.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;

use crate::auto_resolve::{align_speech_default_voice, has_auto_fields, profile_os_name, resolve_auto_fields};
use crate::geo::GeoInfo;
use crate::host::host_os_name;
use crate::profile::{apply_real_gpu, config_claims_mobile, user_data_dir, Profile};
use crate::proxy::{parse_proxy, probe_proxy, proxy_tls_args, proxy_to_arg_tls, ParsedProxy, UdpReach};
use crate::randomize::normalize_platform;
use crate::runtime::{default_launcher_config_dir, Runtime};
use crate::sanitize::{sanitize_fingerprint_config, sanitize_fingerprint_config_for_host};
use crate::screen::{apply_screen_strategy, default_screen_mode_for, real_screen_window_size, ScreenStrategy};

/// Whether `tz` is a valid concrete IANA timezone safe for child process `TZ` env.
pub fn valid_iana_timezone(tz: &str) -> bool {
    let trimmed = tz.trim();
    if trimmed.is_empty() || trimmed.len() > 64 || trimmed.eq_ignore_ascii_case("auto") {
        return false;
    }
    if trimmed.contains("..") {
        return false;
    }
    if trimmed == "UTC" || trimmed == "GMT" {
        return true;
    }
    let mut parts = trimmed.split('/');
    let Some(first) = parts.next() else {
        return false;
    };
    if !first.starts_with(|c: char| c.is_ascii_alphabetic())
        || !first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
    {
        return false;
    }
    let mut count = 0usize;
    for seg in parts {
        if seg.is_empty()
            || seg == "."
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
        {
            return false;
        }
        count += 1;
    }
    count >= 1
}

/// Build the extra environment overrides for the spawned browser process.
/// When `config["timezone"]` is a valid concrete IANA timezone, adds `TZ=<tz>`
/// unless `user_env` explicitly supplies a `TZ` entry.
pub fn build_browser_env(
    config: &serde_json::Value,
    user_env: &[(String, String)],
) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(user_env.len() + 1);
    let caller_set_tz = user_env.iter().any(|(k, _)| k == "TZ");
    if !caller_set_tz {
        if let Some(tz) = config.get("timezone").and_then(|v| v.as_str()) {
            let trimmed = tz.trim();
            if valid_iana_timezone(trimmed) {
                out.push(("TZ".to_string(), trimmed.to_string()));
            }
        }
    }
    out.extend(user_env.iter().cloned());
    out
}

/// Deterministic non-zero 32-bit FNV-1a of `<id>::<slot>`.
fn noise_seed(id: &str, slot: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in format!("{id}::{slot}").bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    if h == 0 {
        1
    } else {
        h
    }
}

/// Add the default noise block when absent, then fill any seed-0 vector with a
/// stable per-profile value — without it every profile shares seed 0 and gets
/// an identical canvas/audio/WebGL fingerprint.
fn apply_noise_seeds(config: &mut serde_json::Value, id: &str) {
    let Some(obj) = config.as_object_mut() else {
        return;
    };
    obj.entry("noise").or_insert_with(|| {
        serde_json::json!({
            "canvas":       { "enabled": false, "seed": 0 },
            "webgl":        { "enabled": false, "seed": 0, "intensity": 0 },
            "audio":        { "enabled": false, "seed": 0 },
            "client_rects": { "enabled": false, "seed": 0, "max_offset": 0 },
            "sensors":      { "enabled": false, "seed": 0 },
            "fonts":        { "enabled": false, "seed": 0 }
        })
    });
    if let Some(noise) = obj.get_mut("noise").and_then(|n| n.as_object_mut()) {
        for (slot, block) in noise.iter_mut() {
            if let Some(b) = block.as_object_mut() {
                let needs = b
                    .get("seed")
                    .and_then(|v| v.as_u64())
                    .map(|n| n == 0)
                    .unwrap_or(true);
                if needs {
                    b.insert("seed".into(), serde_json::Value::from(noise_seed(id, slot)));
                }
            }
        }
    }
}

/// The profile config as the engine reads it, mirroring `engine_config()` in
/// `src-tauri/src/launch.rs`: strips `_meta`, omits `media_devices` on same-OS
/// desktop launches unless `_meta.media_devices_custom == true` (so Chromium
/// uses native OS enumeration), strips `ui_language` unless explicitly
/// `"profile"`, and runs [`sanitize_fingerprint_config`]. Returns a cloned
/// `Value` without mutating `config`.
pub fn engine_config(config: &serde_json::Value) -> serde_json::Value {
    engine_config_for_host(config, host_os_name())
}

/// Same as [`engine_config`] with an explicit `host_os` for deterministic
/// same-OS vs cross-OS `media_devices` and speech voice behavior.
pub fn engine_config_for_host(config: &serde_json::Value, host_os: &str) -> serde_json::Value {
    let mut raw = config.clone();
    let media_devices_custom = raw
        .get("_meta")
        .and_then(|m| m.get("media_devices_custom"))
        .and_then(|v| v.as_bool())
        == Some(true);
    let profile_os = profile_os_name(&raw);
    let norm_host_os = normalize_platform(host_os);
    let is_mobile = config_claims_mobile(&raw) || profile_os == "Android";
    if let Some(obj) = raw.as_object_mut() {
        obj.remove("_meta");
        if !is_mobile
            && !profile_os.is_empty()
            && !norm_host_os.is_empty()
            && profile_os == norm_host_os
            && !media_devices_custom
        {
            obj.remove("media_devices");
        }
        if obj.get("ui_language").and_then(|v| v.as_str()) != Some("profile") {
            obj.remove("ui_language");
        }
    }
    sanitize_fingerprint_config_for_host(&mut raw, host_os);
    raw
}

/// Chromium/Dawn GPU shader cache directories relative to `<udd>`, matching `gpu_caps.rs`.
pub const SHADER_CACHE_SUBDIRS: &[&str] = &[
    "GPUPersistentCache",
    "Default/DawnWebGPUCache",
    "Default/DawnGraphiteCache",
    "Default/GPUCache",
];

pub const SHADER_CACHE_META_FILE: &str = "meta.json";

fn is_os_litter(name: &std::ffi::OsStr) -> bool {
    let n = name.to_string_lossy();
    n.starts_with("._") || matches!(n.as_ref(), ".DS_Store" | "Thumbs.db" | "desktop.ini")
}

fn copy_shader_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        if is_os_litter(&entry.file_name()) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_shader_tree(&from, &to)?;
        } else if ty.is_symlink() {
            let target = std::fs::read_link(&from)?;
            let resolved = if target.is_absolute() {
                target
            } else {
                from.parent().unwrap_or(src).join(target)
            };
            if resolved.is_dir() {
                copy_shader_tree(&resolved, &to)?;
            } else if resolved.is_file() {
                std::fs::copy(&resolved, &to)?;
            }
        } else if ty.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Seed missing GPU/Dawn shader cache subdirs from `cache_dir` into `<udd>`
/// when `meta.json` matches `(engine_version, engine_build)`. Never overwrites
/// existing subdirs in `<udd>`. Returns the count of subdirs seeded (fail-soft).
pub fn prewarm_gpu_shader_cache_from(
    cache_dir: &Path,
    udd: &Path,
    engine_version: &str,
    engine_build: &str,
) -> usize {
    if !cache_dir.is_dir() {
        return 0;
    }
    let Ok(meta_text) = std::fs::read_to_string(cache_dir.join(SHADER_CACHE_META_FILE)) else {
        return 0;
    };
    let Ok(meta) = serde_json::from_str::<serde_json::Value>(&meta_text) else {
        return 0;
    };
    let meta_ver = meta.get("engine_version").and_then(|v| v.as_str()).unwrap_or("");
    let meta_build = meta.get("engine_build").and_then(|v| v.as_str()).unwrap_or("");
    if meta_ver != engine_version || meta_build != engine_build {
        return 0;
    }
    let mut seeded = 0usize;
    for rel in SHADER_CACHE_SUBDIRS {
        let src = rel.split('/').fold(cache_dir.to_path_buf(), |p, seg| p.join(seg));
        if !src.is_dir() {
            continue;
        }
        let dst = rel.split('/').fold(udd.to_path_buf(), |p, seg| p.join(seg));
        if dst.exists() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                continue;
            }
        }
        if copy_shader_tree(&src, &dst).is_ok() {
            seeded += 1;
        } else {
            let _ = std::fs::remove_dir_all(&dst);
        }
    }
    seeded
}

/// Fail-soft pre-warm from the first matching GPU shader cache dir.
pub fn prewarm_gpu_shader_cache(
    udd: &Path,
    engine_version: &str,
    engine_build: &str,
    cache_dirs: &[PathBuf],
) -> usize {
    for dir in cache_dirs {
        let n = prewarm_gpu_shader_cache_from(dir, udd, engine_version, engine_build);
        if n > 0 {
            return n;
        }
    }
    0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum WebRtcMode {
    #[default]
    Auto,
    Block,
    TcpOnly,
}

pub struct LaunchOptions {
    pub proxy: Option<String>,
    pub cdp: bool,
    /// Launch in Zero-CDP mode: omits `--remote-debugging-port` and `--shardx-automation`
    /// (even when `cdp: true` is set) while keeping `--shardx-bus` if `bus_port` is configured.
    pub zero_cdp: bool,
    pub headless: bool,
    /// With `headless`: one process, about half the memory (a page crash closes the browser).
    pub light: bool,
    /// A window without the browser's idle pages (spare tab process, Gemini, preloaded popups).
    pub lean: bool,
    pub extra_args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub webrtc: Option<WebRtcMode>,
    pub webrtc_public_ip: Option<String>,
    /// Override the UDP-probe auto-decision for QUIC.
    pub quic: Option<bool>,
    /// TLS to an HTTP proxy (same port, `https://` to the engine): None = when the TLS check
    /// passes, `Some(true)` = always (the engine refuses a bad certificate itself), `Some(false)` =
    /// never. An engine without the ShardX proxy roots (158.0.8127.36) gets no TLS either way: a
    /// warning for `Some(true)`. An `https://` proxy is always TLS.
    pub proxy_tls: Option<bool>,
    /// Defaults to `CapToHost` on macOS, `UseHost` on Win/Linux. A phone always keeps its own screen.
    pub screen_mode: Option<ScreenStrategy>,
    pub probe_timeout_ms: Option<u64>,
    /// Custom user-data-dir root. Defaults to `<profiles_root>/<id>/`.
    pub user_data_dir: Option<PathBuf>,
    /// When picking a random profile, filter by `navigator.platform` substring.
    pub platform: Option<String>,
    /// Re-pick hardware_concurrency / device_memory / platform_version.
    pub randomize: bool,
    /// Claim the protected-video support a phone has. Mobile profiles only.
    pub android_media: bool,
    /// No profile name in the address bar and the window title.
    pub hide_profile_name: bool,
    /// Virtual camera switch (`--shardx-camera`). Enabled by default matching the launcher; set `false` (or `.camera(false)`) to opt out.
    pub camera: bool,
    /// Pass through the host's real GPU (strip spoofed webgl/webgpu and keep WebGPU enabled).
    pub real_gpu: bool,
    /// Loopback sync-bus port (`1..=65535`) emitted as `--shardx-bus=127.0.0.1:<port>`.
    pub bus_port: Option<u16>,
    /// Shared secret token emitted as `--shardx-bus-token=<token>` when `bus_port` is set.
    pub bus_token: Option<String>,
    /// Sync profile identifier emitted as `--shardx-sync-profile=<id>` when `bus_port` is set (defaults to `profile.id`).
    pub sync_profile: Option<String>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            proxy: None,
            cdp: false,
            zero_cdp: false,
            headless: false,
            light: false,
            lean: false,
            extra_args: Vec::new(),
            env: Vec::new(),
            webrtc: None,
            webrtc_public_ip: None,
            quic: None,
            proxy_tls: None,
            screen_mode: None,
            probe_timeout_ms: None,
            user_data_dir: None,
            platform: None,
            randomize: false,
            android_media: false,
            hide_profile_name: false,
            camera: true,
            real_gpu: false,
            bus_port: None,
            bus_token: None,
            sync_profile: None,
        }
    }
}

impl LaunchOptions {
    /// Enable or disable the virtual camera switch (`--shardx-camera`, enabled by default).
    pub fn camera(mut self, enabled: bool) -> Self {
        self.camera = enabled;
        self
    }

    /// Enable or disable Zero-CDP mode (omits `--remote-debugging-port` and `--shardx-automation`
    /// while preserving `--shardx-bus` when `bus_port` is configured).
    pub fn zero_cdp(mut self, enabled: bool) -> Self {
        self.zero_cdp = enabled;
        self
    }
}

/// Inputs to the pure [`build_launch_args`] command-line builder.
pub struct BuildLaunchArgsInput<'a> {
    pub profile: &'a Profile,
    pub fp_file: &'a Path,
    pub udd: &'a Path,
    pub opts: &'a LaunchOptions,
    pub use_real_screen: bool,
    pub use_real_gpu: bool,
    pub proxy_arg: Option<&'a str>,
    pub proxy_tls_flags: &'a [String],
    pub quic_enabled: bool,
    pub webrtc_mode: WebRtcMode,
    pub webrtc_public_ip: Option<&'a str>,
    pub x11: bool,
}

/// Merge a feature into the final `--disable-features=...` switch so operator
/// `extra_args` cannot clobber `--disable-features=WebGPUService` (Chromium
/// honors only the last `--disable-features` flag).
fn merge_disable_feature(argv: &mut Vec<String>, feature: &str) {
    const PREFIX: &str = "--disable-features=";
    if let Some(arg) = argv.iter_mut().rev().find(|a| a.starts_with(PREFIX)) {
        let mut features: Vec<&str> = arg[PREFIX.len()..]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !features.contains(&feature) {
            features.push(feature);
        }
        *arg = format!("{PREFIX}{}", features.join(","));
    } else {
        argv.push(format!("{PREFIX}{feature}"));
    }
}

/// Format `screen.device_pixel_ratio` cleanly (e.g. `1`, `1.25`, `2`, `2.8125`) when finite and > 0.
fn format_device_scale_factor(config: &serde_json::Value) -> Option<String> {
    let dpr = config
        .pointer("/screen/device_pixel_ratio")
        .and_then(|v| v.as_f64())?;
    if !dpr.is_finite() || dpr <= 0.0 {
        return None;
    }
    let formatted = format!("{dpr:.6}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "0" || trimmed == "-0" {
        Some(dpr.to_string())
    } else {
        Some(trimmed.to_string())
    }
}

/// Pure launch-flag builder mirroring `command_line` in `src-tauri/src/launch.rs`.
pub fn build_launch_args(input: &BuildLaunchArgsInput<'_>) -> Vec<String> {
    let profile = input.profile;
    let opts = input.opts;
    let mut argv: Vec<String> = vec![
        format!("--fingerprint-profile={}", input.fp_file.display()),
        format!("--user-data-dir={}", input.udd.display()),
        "--no-first-run".into(),
    ];
    let disable_webgpu = !input.use_real_gpu && !profile.has_webgpu() && !profile.claims_linux_desktop();
    if opts.camera {
        argv.push("--shardx-camera".into());
    }
    if opts.android_media && profile.claims_mobile() {
        argv.push("--shardx-android-media".into());
    }
    let enable_cdp = opts.cdp && !opts.zero_cdp;
    if opts.hide_profile_name {
        argv.push("--shardx-hide-profile-name".into());
    }
    if !opts.headless && !enable_cdp {
        argv.push("--hide-crash-restore-bubble".into());
    }
    // Engine-side real-screen switch only fires when host screen size was resolved
    // under UseHost, and is paired with explicit landscape --window-size so
    // Chromium does not fall back to a portrait default window.
    if input.use_real_screen {
        argv.push("--shardx-real-screen".into());
        if !opts.extra_args.iter().any(|a| a.starts_with("--window-size")) {
            if let Some((w, h)) = real_screen_window_size(&profile.config) {
                argv.push(format!("--window-size={w},{h}"));
            }
        }
    }
    // Keep JS devicePixelRatio, ResizeObserver devicePixelContentBoxSize, and
    // HTTP Accept-CH: DPR / Sec-CH-DPR consistent with the profile's DPR.
    if !opts
        .extra_args
        .iter()
        .any(|a| a == "--force-device-scale-factor" || a.starts_with("--force-device-scale-factor="))
    {
        if let Some(dpr) = format_device_scale_factor(&profile.config) {
            argv.push(format!("--force-device-scale-factor={dpr}"));
        }
    }
    if let Some(proxy_arg) = input.proxy_arg {
        argv.push(format!("--proxy-server={proxy_arg}"));
        argv.extend(input.proxy_tls_flags.iter().cloned());
        argv.push(if input.quic_enabled { "--enable-quic" } else { "--disable-quic" }.into());
    }
    match input.webrtc_mode {
        WebRtcMode::Block => {
            argv.push("--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into());
            argv.push("--shardx-webrtc-policy=block".into());
        }
        WebRtcMode::TcpOnly => {
            argv.push("--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into());
            argv.push("--shardx-webrtc-policy=tcp_only".into());
            // `input.webrtc_public_ip` is intentionally ignored: emitting `--shardx-webrtc-public-ip`
            // causes fabricated `srflx` ICE candidates for `.invalid` STUN hosts.
            let _ = input.webrtc_public_ip;
        }
        WebRtcMode::Auto => {}
    }
    if enable_cdp {
        argv.push("--remote-debugging-port=0".into());
        // Gates the Motion domain, which every synthesised click and
        // keystroke goes through. `--remote-allow-origins=*` is intentionally
        // omitted so web pages cannot connect cross-origin to the ephemeral
        // CDP port while local CDP clients (no Origin header) connect cleanly.
        argv.push("--shardx-automation".into());
    }
    if let Some(port) = opts.bus_port.filter(|&p| p > 0) {
        argv.push(format!("--shardx-bus=127.0.0.1:{port}"));
        argv.push(format!(
            "--shardx-bus-token={}",
            opts.bus_token.as_deref().unwrap_or("")
        ));
        let sync_id = opts
            .sync_profile
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&profile.id);
        argv.push(format!("--shardx-sync-profile={sync_id}"));
    }
    if opts.headless {
        argv.push("--headless=new".into());
        if opts.light {
            argv.push("--shardx-light".into());
        }
    } else if opts.lean {
        argv.push("--shardx-lean".into());
    }
    // Pin X11 (XWayland under Wayland) when DISPLAY is set on Linux, matching launch.rs.
    if input.x11 && !opts.extra_args.iter().any(|a| a.starts_with("--ozone-platform")) {
        argv.push("--ozone-platform=x11".into());
    }
    argv.extend(opts.extra_args.iter().cloned());
    // A profile claiming desktop Linux keeps navigator.gpu and answers the
    // adapter request with nothing, which is what Chrome on Linux does;
    // real_gpu keeps real host WebGPU enabled.
    // Chromium 159 honors `--disable-features=WebGPUService` (makes
    // requestAdapter() return null while preserving WebGL). Merged after
    // `extra_args` so an operator `--disable-features=...` flag never overrides it.
    if disable_webgpu {
        merge_disable_feature(&mut argv, "WebGPUService");
    }
    argv
}

/// A running engine process + the decisions made at launch.
pub struct BrowserSession {
    pub pid: u32,
    pub user_data_dir: PathBuf,
    pub cdp_url: Option<String>,
    pub proxy_udp_ms: Option<u128>,
    /// TLS to the proxy: the engine got `https://`.
    pub proxy_tls: bool,
    pub quic_enabled: bool,
    pub webrtc_mode: WebRtcMode,
    pub geo: Option<GeoInfo>,
    /// Whether this session was launched in Zero-CDP mode.
    pub zero_cdp: bool,
    child: Option<Child>,
    stopped: bool,
}

impl BrowserSession {
    /// Close the engine and return once it has let go of the profile. Idempotent. A session with
    /// CDP is closed the way the launcher closes it, with `Browser.close`; then SIGTERM on Unix;
    /// a kill is the last resort.
    pub async fn stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        let Some(mut child) = self.child.take() else { return Ok(()) };
        let mut gone = false;
        if let Some(ws) = &self.cdp_url {
            gone = close_over_cdp(ws).await && exits_within(&mut child, Duration::from_secs(5)).await;
        }
        #[cfg(unix)]
        if !gone {
            // SAFETY: a plain signal to our own child's pid.
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            gone = exits_within(&mut child, Duration::from_secs(5)).await;
        }
        if !gone {
            let _ = child.kill();
        }
        // Reap so we don't leave a zombie.
        tokio::task::spawn_blocking(move || {
            let _ = child.wait();
        })
        .await
        .ok();
        // Chromium started elevated on Windows restarts itself without admin rights, so the
        // browser holding the profile is not always our process (as the launcher's watch_lock).
        crate::runtime::wait_profile_released_async(&self.user_data_dir, Duration::from_secs(5)).await;
        Ok(())
    }
}

/// Asks the browser to quit with CDP `Browser.close`: it writes out what pages saved and
/// exits, where a kill can lose the last of it (#130). One masked text frame over a plain
/// socket. True when the request went out.
pub(crate) async fn close_over_cdp(ws_url: &str) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Some(rest) = ws_url.strip_prefix("ws://") else { return false };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let talk = async {
        let mut sock = tokio::net::TcpStream::connect(host).await.ok()?;
        let hello = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: c2hhcmR4LXNkay1jbG9zZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        sock.write_all(hello.as_bytes()).await.ok()?;
        let mut buf = [0u8; 1024];
        let n = sock.read(&mut buf).await.ok()?;
        if !buf[..n].starts_with(b"HTTP/1.1 101") {
            return None;
        }
        let payload = br#"{"id":1,"method":"Browser.close"}"#;
        let mask = [0x5a, 0x17, 0xc3, 0x8e];
        let mut frame = vec![0x81, 0x80 | payload.len() as u8];
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        sock.write_all(&frame).await.ok()
    };
    matches!(tokio::time::timeout(Duration::from_secs(2), talk).await, Ok(Some(())))
}

/// Whether `child` exits within `limit`, polled rather than waited on, so it is still ours.
async fn exits_within(child: &mut Child, limit: Duration) -> bool {
    let until = std::time::Instant::now() + limit;
    loop {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        if !self.stopped {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
            }
        }
    }
}

pub struct Browser {
    runtime: Arc<Runtime>,
}

impl Browser {
    pub fn new(runtime: Arc<Runtime>) -> Self {
        Self { runtime }
    }

    pub async fn launch(&self, mut profile: Profile, opts: LaunchOptions) -> Result<BrowserSession> {
        self.runtime.install(false).await?;

        let parsed: Option<ParsedProxy> = match &opts.proxy {
            Some(u) => Some(parse_proxy(u)?),
            None => None,
        };

        // ---- pre-launch: UDP probe + TLS choice, auto-resolve, screen strategy ----
        // QUIC takes a relay of either family; WebRTC through it needs IPv4 (#179).
        // SOCKS5 relays UDP by UDP_ASSOCIATE, an HTTP proxy by bound UDP, in TLS or not.
        let mut reach = UdpReach::default();
        let mut use_tls = false;
        let mut route: Option<ParsedProxy> = parsed.clone();
        if let Some(p) = &parsed {
            let ms = opts.probe_timeout_ms.unwrap_or(6000);
            let sticky = self.runtime.proxy_tls_sticky_path();
            // An engine without the ShardX proxy roots refuses https:// to our proxy: plain for it.
            let engine_tls = crate::engine_caps::checks_proxy_roots(&self.runtime.binary_path());
            let probe = probe_proxy(p, opts.proxy_tls, ms, false, Some(&sticky), engine_tls).await;
            if let Some(e) = &probe.tls_error {
                if probe.tls || opts.proxy_tls == Some(true) {
                    eprintln!("[shardx] TLS to proxy {}: {e}", p.host);
                }
            }
            if let Some(e) = probe.udp_error.as_ref().filter(|e| Some(*e) != probe.tls_error.as_ref()) {
                eprintln!("[shardx] UDP probe failed for proxy {}: {e}", p.host);
            }
            reach = probe.udp;
            use_tls = probe.tls;
            // With TLS the SDK's own requests (geo, Widevine) go to the proxy over TLS too.
            if use_tls {
                route = Some(p.via_tls(&sticky));
            }
        }

        let mut geo: Option<GeoInfo> = None;
        if has_auto_fields(&profile.config) {
            geo = resolve_auto_fields(&mut profile.config, route.as_ref()).await;
        }

        // A phone keeps its own screen whatever the option says, as in the launcher (#131).
        let mode = if profile.claims_mobile() {
            ScreenStrategy::Profile
        } else {
            opts.screen_mode.unwrap_or_else(|| default_screen_mode_for(&profile.platform()))
        };
        let applied_host = apply_screen_strategy(&mut profile.config, mode);
        let use_real_screen = mode == ScreenStrategy::UseHost && applied_host;

        let proxy_udp_ms = reach.ms();
        let quic_enabled = opts.quic.unwrap_or(parsed.is_some() && reach.quic());
        let mut webrtc_mode = opts.webrtc.unwrap_or(WebRtcMode::Auto);
        if webrtc_mode == WebRtcMode::Auto && parsed.is_some() && !reach.webrtc() {
            webrtc_mode = WebRtcMode::TcpOnly;
        }

        // ---- profile + udd ----
        let udd = user_data_dir(&self.runtime, &profile.id, opts.user_data_dir.as_deref())?;
        eprintln!("[shardx] profile '{}' → {}", profile.id, udd.display());
        // Keep the spoofed Chrome version coherent with the installed engine,
        // regardless of where the profile config came from (library / file / value).
        let (grease_brand, grease_version) = self.runtime.grease();
        let android = self.runtime.claimed_chromium_version(&profile.platform(), profile.claims_mobile());
        crate::profile::apply_engine_version(
            &mut profile.config,
            &self.runtime.chromium_version(),
            grease_brand.as_deref(),
            grease_version.as_deref(),
            self.runtime.tls().as_ref(),
            android.as_deref(),
        );
        crate::profile::adopt_library_fields(&mut profile.config, &self.runtime.fingerprints_dir());
        crate::profile::apply_apple_webgpu_features(&mut profile.config);
        crate::randomize::settle_platform_version(&mut profile.config);
        if profile.claims_mobile() {
            crate::profile::apply_chrome_brand(&mut profile.config);
        }
        let use_real_gpu = opts.real_gpu || profile.uses_real_gpu();
        if use_real_gpu {
            apply_real_gpu(&mut profile.config);
        }
        align_speech_default_voice(&mut profile.config);
        apply_noise_seeds(&mut profile.config, &profile.id);
        sanitize_fingerprint_config(&mut profile.config);
        let fp_file = udd.join("fingerprint.json");
        std::fs::write(&fp_file, serde_json::to_string(&engine_config(&profile.config))?)?;

        // Widevine from Google before the first start, through this profile's proxy:
        // Chrome ships with its CDM and this engine does not. Fail-soft seed from
        // the launcher's shared cache first if present.
        let cdm = self.runtime.widevine_cache_dir();
        let launcher_cdm = default_launcher_config_dir().map(|d| d.join("widevine-cdm"));
        crate::widevine::seed_widevine_from_launcher(&cdm, launcher_cdm.as_deref());
        crate::widevine::ensure_widevine(&cdm, &self.runtime.chromium_version(), route.as_ref()).await;
        // Keep a newer CDM the engine fetched for itself, then hand the cached one to this profile.
        if let Err(e) = crate::widevine::harvest_widevine(&cdm, &udd) {
            eprintln!("[shardx] Widevine harvest skipped: {e:#}");
        }
        let widevine_installed = match crate::widevine::install_widevine(&cdm, &udd) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[shardx] Widevine not put in place: {e:#}");
                None
            }
        };
        if widevine_installed.is_none() {
            if let Some(ref l_cdm) = launcher_cdm {
                let _ = crate::widevine::install_widevine(l_cdm, &udd);
            }
        }
        // Fail-soft GPU/Dawn shader cache pre-warm if harvested by SDK or launcher.
        let mut shader_dirs = vec![self.runtime.gpu_shader_cache_dir()];
        if let Some(l_dir) = default_launcher_config_dir() {
            shader_dirs.push(l_dir.join("gpu-shader-cache"));
        }
        prewarm_gpu_shader_cache(
            &udd,
            &self.runtime.chromium_version(),
            &self.runtime.engine_build(),
            &shader_dirs,
        );

        let proxy_arg = route.as_ref().map(|p| proxy_to_arg_tls(p, use_tls));
        let proxy_tls_flags = if route.is_some() && use_tls {
            proxy_tls_args(&self.runtime.proxy_tls_sticky_path())?
        } else {
            Vec::new()
        };
        let spawn_env = build_browser_env(&profile.config, &opts.env);
        let has_display = spawn_env
            .iter()
            .rev()
            .find(|(k, _)| k == "DISPLAY")
            .map(|(_, v)| !v.is_empty())
            .unwrap_or_else(|| std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()));
        let x11 = cfg!(target_os = "linux") && has_display;

        let enable_cdp = opts.cdp && !opts.zero_cdp;
        if enable_cdp {
            let marker = udd.join("DevToolsActivePort");
            let _ = std::fs::remove_file(&marker);
        }

        let argv = build_launch_args(&BuildLaunchArgsInput {
            profile: &profile,
            fp_file: &fp_file,
            udd: &udd,
            opts: &opts,
            use_real_screen,
            use_real_gpu,
            proxy_arg: proxy_arg.as_deref(),
            proxy_tls_flags: &proxy_tls_flags,
            quic_enabled,
            webrtc_mode,
            webrtc_public_ip: None,
            x11,
        });

        let mut cmd = Command::new(self.runtime.binary_path());
        cmd.args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in &spawn_env {
            cmd.env(k, v);
        }
        let child = cmd.spawn()?;
        let pid = child.id();

        let cdp_url = if enable_cdp {
            read_cdp_endpoint(&udd, 15_000).await
        } else {
            None
        };

        Ok(BrowserSession {
            pid,
            user_data_dir: udd,
            cdp_url,
            proxy_udp_ms,
            proxy_tls: use_tls,
            quic_enabled,
            webrtc_mode,
            geo,
            zero_cdp: opts.zero_cdp,
            child: Some(child),
            stopped: false,
        })
    }
}

async fn read_cdp_endpoint(udd: &std::path::Path, timeout_ms: u64) -> Option<String> {
    let marker = udd.join("DevToolsActivePort");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let client = reqwest::Client::new();
    while tokio::time::Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&marker) {
            if let Some(first) = text.lines().next() {
                if let Ok(port) = first.trim().parse::<u16>() {
                    if let Ok(resp) = client
                        .get(format!("http://127.0.0.1:{port}/json/version"))
                        .send()
                        .await
                    {
                        if resp.status().is_success() {
                            if let Ok(v) = resp.json::<serde_json::Value>().await {
                                if let Some(ws) =
                                    v.get("webSocketDebuggerUrl").and_then(|x| x.as_str())
                                {
                                    return Some(ws.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

#[cfg(test)]
mod close_over_cdp_tests {
    use super::close_over_cdp;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// #130: a CDP session is stopped with Browser.close, the way the launcher closes a profile.
    #[tokio::test]
    async fn browser_close_goes_out_as_one_masked_frame_after_the_upgrade() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut c, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = c.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"GET /devtools/browser/x HTTP/1.1\r\n"));
            c.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
            let n = c.read(&mut buf).await.unwrap();
            let (len, mask) = ((buf[1] & 0x7f) as usize, [buf[2], buf[3], buf[4], buf[5]]);
            assert_eq!(n, 6 + len);
            buf[6..6 + len].iter().enumerate().map(|(i, b)| b ^ mask[i % 4]).collect::<Vec<u8>>()
        });
        assert!(close_over_cdp(&format!("ws://127.0.0.1:{port}/devtools/browser/x")).await);
        let payload: serde_json::Value = serde_json::from_slice(&server.await.unwrap()).unwrap();
        assert_eq!(payload, serde_json::json!({ "id": 1, "method": "Browser.close" }));
    }

    #[tokio::test]
    async fn nothing_listening_is_a_no() {
        assert!(!close_over_cdp("ws://127.0.0.1:1/devtools/browser/x").await);
    }
}

#[cfg(all(test, unix))]
mod stop_tests {
    use super::*;
    use crate::runtime::profile_dir_tests::{lock, profile, sleeper, this_host, tmp};
    use crate::runtime::profile_in_use;

    /// #176: our process exits at once; the browser it handed over to (Windows run elevated)
    /// holds the profile longer, and stop returns only once it is gone.
    #[tokio::test]
    async fn stop_returns_once_the_browser_holding_the_profile_is_gone() {
        let t = tmp();
        let d = profile(&t.0);
        let ours = Command::new("sleep").arg("30").spawn().unwrap();
        lock(&d, &this_host(), sleeper(0.8));
        let mut sess = BrowserSession {
            pid: ours.id(),
            user_data_dir: d.clone(),
            cdp_url: None,
            proxy_udp_ms: None,
            proxy_tls: false,
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            geo: None,
            zero_cdp: false,
            child: Some(ours),
            stopped: false,
        };
        let at = std::time::Instant::now();
        sess.stop().await.unwrap();
        assert!(!profile_in_use(&d));
        assert!(at.elapsed() > Duration::from_millis(400));
    }
}

#[cfg(test)]
mod antibot_launch_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn valid_iana_timezone_and_build_browser_env() {
        for ok in [
            "America/Chicago",
            "Asia/Ho_Chi_Minh",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+5",
            "UTC",
            "GMT",
        ] {
            assert!(valid_iana_timezone(ok), "{ok}");
        }
        for bad in ["", "  ", "auto", "AUTO", "EST", "../etc/passwd", "/America/Chicago", "America/", "America/New York"] {
            assert!(!valid_iana_timezone(bad), "{bad}");
        }

        let env = build_browser_env(&json!({ "timezone": "America/Chicago" }), &[]);
        assert_eq!(env, vec![("TZ".into(), "America/Chicago".into())]);

        let custom = build_browser_env(
            &json!({ "timezone": "America/Chicago" }),
            &[("TZ".into(), "Europe/London".into())],
        );
        assert_eq!(custom, vec![("TZ".into(), "Europe/London".into())]);

        assert!(build_browser_env(&json!({ "timezone": "auto" }), &[]).is_empty());
        assert!(build_browser_env(&json!({ "timezone": "not a tz" }), &[]).is_empty());
    }

    #[test]
    fn build_launch_args_pairs_real_screen_with_window_size_x11_real_gpu_and_no_restore_session() {
        let mut win = Profile::new(
            json!({
                "navigator": { "platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
                "screen": { "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1032 },
                "window": { "outer_width": 1920, "outer_height": 1031, "inner_width": 1920, "inner_height": 944 },
                "webgl": { "vendor": "Google Inc. (NVIDIA)", "renderer": "ANGLE (NVIDIA)" },
                "webgpu": { "vendor": "nvidia", "limits": { "maxBufferSize": 1024 } }
            }),
            Some("p1".into()),
        );
        let opts = LaunchOptions::default();
        let args = build_launch_args(&BuildLaunchArgsInput {
            profile: &win,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &opts,
            use_real_screen: true,
            use_real_gpu: false,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: true,
        });
        assert!(args.iter().any(|a| a == "--shardx-real-screen"));
        assert!(args.iter().any(|a| a == "--window-size=1920,1031"));
        assert!(args.iter().any(|a| a == "--ozone-platform=x11"));
        assert!(args.iter().any(|a| a == "--hide-crash-restore-bubble"));
        assert!(!args.iter().any(|a| a == "--restore-last-session"));
        assert!(!args.iter().any(|a| a == "--disable-features=WebGPUService"));
        assert!(!args.iter().any(|a| a == "--disable-features=WebGPU"));
        assert!(args.iter().any(|a| a == "--shardx-camera"));

        // Caller extra_args override avoids duplicate --window-size / --ozone-platform.
        let custom_opts = LaunchOptions {
            extra_args: vec!["--window-size=1280,720".into(), "--ozone-platform=wayland".into()],
            ..Default::default()
        };
        let custom = build_launch_args(&BuildLaunchArgsInput {
            profile: &win,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &custom_opts,
            use_real_screen: true,
            use_real_gpu: false,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: true,
        });
        assert_eq!(custom.iter().filter(|a| a.starts_with("--window-size")).count(), 1);
        assert_eq!(custom.iter().filter(|a| a.starts_with("--ozone-platform")).count(), 1);

        // use_real_screen=false omits --shardx-real-screen and --window-size.
        let no_host = build_launch_args(&BuildLaunchArgsInput {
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
            x11: false,
        });
        assert!(!no_host.iter().any(|a| a == "--shardx-real-screen"));
        assert!(!no_host.iter().any(|a| a.starts_with("--window-size")));
        assert!(!no_host.iter().any(|a| a == "--ozone-platform=x11"));

        // use_real_gpu strips webgl/webgpu, sets _meta.real_gpu, and skips --disable-features=WebGPUService.
        win.use_real_gpu();
        assert!(win.uses_real_gpu());
        assert!(win.config.get("webgl").is_none());
        assert!(win.config.get("webgpu").is_none());
        assert!(!win.has_webgpu());
        let rg = build_launch_args(&BuildLaunchArgsInput {
            profile: &win,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &opts,
            use_real_screen: false,
            use_real_gpu: true,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: false,
        });
        assert!(!rg.iter().any(|a| a == "--disable-features=WebGPUService"));
        assert!(!rg.iter().any(|a| a == "--disable-features=WebGPU"));

        // Without real_gpu, a Windows profile lacking webgpu disables WebGPU via WebGPUService.
        let no_gpu = Profile::new(json!({ "navigator": { "platform": "Windows" } }), Some("p2".into()));
        let disabled = build_launch_args(&BuildLaunchArgsInput {
            profile: &no_gpu,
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
        assert!(disabled.iter().any(|a| a == "--disable-features=WebGPUService"));
        assert!(!disabled.iter().any(|a| a == "--disable-features=WebGPU"));
        assert!(!disabled.iter().any(|a| a == "--remote-debugging-port=0"));
        assert!(!disabled.iter().any(|a| a == "--shardx-automation"));

        let cdp_opts = LaunchOptions { cdp: true, ..Default::default() }.camera(false);
        let cdp_args = build_launch_args(&BuildLaunchArgsInput {
            profile: &no_gpu,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &cdp_opts,
            use_real_screen: false,
            use_real_gpu: false,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: false,
        });
        assert!(cdp_args.iter().any(|a| a == "--remote-debugging-port=0"));
        assert!(!cdp_args.iter().any(|a| a == "--remote-allow-origins=*"));
        assert!(cdp_args.iter().any(|a| a == "--shardx-automation"));
        assert!(!cdp_args.iter().any(|a| a == "--shardx-camera"));
        assert!(!cdp_args.iter().any(|a| a == "--hide-crash-restore-bubble"));

        // zero_cdp=true suppresses CDP flags even if cdp=true, while preserving --shardx-bus flags.
        let zero_opts = LaunchOptions {
            cdp: true,
            zero_cdp: true,
            bus_port: Some(45123),
            bus_token: Some("tok-v2".into()),
            sync_profile: Some("sync-rs".into()),
            ..Default::default()
        };
        let zero_args = build_launch_args(&BuildLaunchArgsInput {
            profile: &no_gpu,
            fp_file: Path::new("/tmp/fp.json"),
            udd: Path::new("/tmp/udd"),
            opts: &zero_opts,
            use_real_screen: false,
            use_real_gpu: false,
            proxy_arg: None,
            proxy_tls_flags: &[],
            quic_enabled: false,
            webrtc_mode: WebRtcMode::Auto,
            webrtc_public_ip: None,
            x11: false,
        });
        assert!(!zero_args.iter().any(|a| a == "--remote-debugging-port=0"));
        assert!(!zero_args.iter().any(|a| a == "--shardx-automation"));
        assert!(zero_args.iter().any(|a| a == "--hide-crash-restore-bubble"));
        assert!(zero_args.iter().any(|a| a == "--shardx-bus=127.0.0.1:45123"));
        assert!(zero_args.iter().any(|a| a == "--shardx-bus-token=tok-v2"));
        assert!(zero_args.iter().any(|a| a == "--shardx-sync-profile=sync-rs"));
    }
}
