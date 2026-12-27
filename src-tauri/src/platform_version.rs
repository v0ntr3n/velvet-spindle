//! `platform_version`: the OS version a profile reports in Sec-CH-UA-Platform-Version and
//! `userAgentData.platformVersion`. Only values Chrome itself can report (#147).

use serde_json::{Map, Value};

// Chrome writes major.minor.patch, never two parts. Current releases as of 2026-11
// (support.apple.com/100100); Sonoma ends at 14.8.9.
pub(crate) const MACOS_PLATFORM_VERSIONS: &[&str] = &[
    "14.8.8", "14.8.9",
    "15.7.9", "15.8.1", "15.8.2", "15.8.2",
    "26.6.1", "26.6.2", "26.7.1", "26.7.2", "26.7.2", "26.7.2",
    "27.0.1", "27.2.0", "27.2.0", "27.2.0",
];

// Chrome reports the UniversalApiContract: 10 on Win10 2004+, 15 on Win11 22H2/23H2,
// 19 on 24H2/25H2. 13 and 16-18 exist only on Insider builds.
pub(crate) const WINDOWS_PLATFORM_VERSIONS: &[&str] = &[
    "10.0.0", "10.0.0", "10.0.0", "10.0.0", "10.0.0",
    "15.0.0",
    "19.0.0", "19.0.0", "19.0.0", "19.0.0", "19.0.0", "19.0.0", "19.0.0",
];

// Chrome on Linux reports an empty version, and the engine since build 4 says so itself.
// A value is still written so an older engine does not pass on the host's own.
pub(crate) const LINUX_PLATFORM_VERSIONS: &[&str] = &[
    "5.15.0", "6.1.0", "6.5.0",
    "6.6.0", "6.8.0", "6.10.0", "6.11.0", "6.12.0",
    "6.14.0", "6.15.0", "6.16.0",
];

/// What a version that cannot stand becomes on a Mac, and on an M4 claiming 14.x.
const MACOS_SETTLED: &str = "26.7.2";
const MACOS_SETTLED_M4: &str = "15.8.2";

/// Android majors Chrome 158 runs on (10 and up); raise the top when a new Android ships.
const ANDROID_MAJORS: std::ops::RangeInclusive<u32> = 10..=17;

/// A version Chrome on Android reports: the release as "<major>.0.0".
pub(crate) fn is_android_release(version: &str) -> bool {
    let mut parts = version.trim().split('.');
    let major = parts
        .next()
        .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|p| p.parse::<u32>().ok());
    major.is_some_and(|m| ANDROID_MAJORS.contains(&m))
        && parts.next() == Some("0")
        && parts.next() == Some("0")
        && parts.next().is_none()
}

fn platform_of(payload: &Map<String, Value>) -> &'static str {
    if crate::space::profile::claims_mobile(payload) {
        return "Android";
    }
    let mut saw_explicit_platform = false;
    for (block, key) in [("navigator", "platform"), ("client_hints", "platform")] {
        let raw = payload
            .get(block)
            .and_then(|n| n.get(key))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if !raw.is_empty() {
            saw_explicit_platform = true;
        }
        match crate::space::templates::os_of(raw).as_str() {
            "Windows" => return "Windows",
            "macOS" => return "macOS",
            "Linux" => return "Linux",
            "Android" => return "Android",
            _ => {}
        }
    }
    if saw_explicit_platform {
        return "";
    }
    // Only when both platform fields are absent/blank, recover OS from platform_value or UA
    // so a Win10 host never fails to clamp a Windows profile lacking `navigator.platform`.
    if let Some(pv) = payload
        .get("navigator")
        .and_then(|n| n.get("platform_value"))
        .and_then(|v| v.as_str())
    {
        match crate::space::templates::os_of(pv).as_str() {
            "Windows" => return "Windows",
            "macOS" => return "macOS",
            "Linux" => return "Linux",
            "Android" => return "Android",
            _ => {}
        }
    }
    let ua = payload
        .get("navigator")
        .and_then(|n| n.get("user_agent"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ua.contains("windows") {
        "Windows"
    } else if ua.contains("macintosh") || ua.contains("mac os x") {
        "macOS"
    } else if ua.contains("x11; linux") || ua.contains("linux x86_64") || ua.contains("linux aarch64") {
        "Linux"
    } else {
        ""
    }
}

/// The first macOS major the claimed Apple chip shipped with: M4 came with 15, M5 with 26.
fn mac_first_major(payload: &Map<String, Value>) -> u32 {
    let renderer = payload
        .get("webgl")
        .and_then(|w| w.get("renderer").or_else(|| w.get("unmasked_renderer")))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let generation: Option<u32> = renderer
        .match_indices("Apple M")
        .find_map(|(i, _)| {
            let rest = &renderer[i + 7..];
            let digits = rest.split(|c: char| !c.is_ascii_digit()).next()?;
            if digits.is_empty() {
                None
            } else {
                digits.parse::<u32>().ok()
            }
        });
    match generation {
        Some(g) if g >= 5 => 26,
        Some(4) => 15,
        _ => 0,
    }
}

fn major_of(version: &str) -> Option<u32> {
    let head = version.trim().split('.').next()?;
    if head.is_empty() || !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    head.parse().ok()
}

fn write(payload: &mut Map<String, Value>, version: &str) -> bool {
    let mut changed = false;
    for key in ["navigator", "client_hints"] {
        let Some(obj) = payload.get_mut(key).and_then(|v| v.as_object_mut()) else { continue };
        if obj.get("platform_version").and_then(|v| v.as_str()) != Some(version) {
            obj.insert("platform_version".into(), Value::String(version.into()));
            changed = true;
        }
    }
    changed
}

/// WebGPU features Chrome on Windows 10 never reports: its in-box D3D12 has no SM 6.6 and no OPTIONS8 (#229).
pub(crate) const WINDOWS11_WEBGPU_FEATURES: &[&str] =
    &["subgroup-size-control", "texture-compression-unaligned", "atomic-vec2u-min-max"];

/// The version the engine reads: client_hints over navigator, the first non-empty (trimmed).
fn current_version(payload: &Map<String, Value>) -> String {
    ["client_hints", "navigator"]
        .iter()
        .filter_map(|k| payload.get(*k)?.get("platform_version")?.as_str())
        .map(str::trim)
        .find(|v| !v.is_empty())
        .unwrap_or("")
        .to_string()
}

/// A Windows profile whose version reads as 10; an unreadable one counts as 11, as in the engine.
pub(crate) fn claims_windows10(payload: &Map<String, Value>) -> bool {
    platform_of(payload) == "Windows" && major_of(&current_version(payload)).is_some_and(|m| m < 13)
}

/// A Windows 10 profile's `webgpu.features` without `WINDOWS11_WEBGPU_FEATURES`; whether it changed.
pub(crate) fn drop_windows11_webgpu_features(payload: &mut Map<String, Value>) -> bool {
    if !claims_windows10(payload) {
        return false;
    }
    let Some(list) = payload.get_mut("webgpu").and_then(|w| w.get_mut("features")).and_then(|f| f.as_array_mut()) else {
        return false;
    };
    let before = list.len();
    list.retain(|v| !v.as_str().is_some_and(|s| WINDOWS11_WEBGPU_FEATURES.contains(&s)));
    list.len() != before
}

/// First Windows 11 build number (Windows 11 21H2). Builds below this are Windows 10 (or older)
/// and lack Windows 11 fonts/emoji glyphs and D3D12 SM 6.6 / OPTIONS8 WebGPU features (#6).
const WINDOWS_11_FIRST_BUILD: u32 = 22000;

/// True when `build` identifies a Windows 10 (or earlier) host that cannot credibly claim
/// Windows 11 without failing OS glyph/font and D3D12 WebGPU probes.
pub(crate) fn is_windows_10_host_build(build: Option<u32>) -> bool {
    matches!(build, Some(b) if b > 0 && b < WINDOWS_11_FIRST_BUILD)
}

/// True host Windows build number (e.g. `19045` on Windows 10 22H2, `22631`/`26100` on Windows 11),
/// cached for the lifetime of the process. Uses `ntdll!RtlGetVersion` so unmanifested binaries
/// always see the true build number rather than `GetVersionExW`'s compatibility lie.
#[cfg(target_os = "windows")]
pub(crate) fn host_windows_build() -> Option<u32> {
    use std::mem::{align_of, offset_of, size_of};
    use std::sync::OnceLock;

    /// Win32 `OSVERSIONINFOW` / `RTL_OSVERSIONINFOW` layout (276 bytes on x86/x64/ARM64).
    #[repr(C)]
    #[allow(clippy::upper_case_acronyms, non_camel_case_types, non_snake_case, dead_code)]
    struct OSVERSIONINFOW {
        dwOSVersionInfoSize: u32,
        dwMajorVersion: u32,
        dwMinorVersion: u32,
        dwBuildNumber: u32,
        dwPlatformId: u32,
        szCSDVersion: [u16; 128],
    }

    const _: () = {
        assert!(size_of::<OSVERSIONINFOW>() == 276);
        assert!(align_of::<OSVERSIONINFOW>() == 4);
        assert!(offset_of!(OSVERSIONINFOW, dwOSVersionInfoSize) == 0);
        assert!(offset_of!(OSVERSIONINFOW, dwBuildNumber) == 12);
        assert!(offset_of!(OSVERSIONINFOW, szCSDVersion) == 20);
    };

    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(lp_version_information: *mut OSVERSIONINFOW) -> i32;
    }

    static BUILD: OnceLock<Option<u32>> = OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            dwMajorVersion: 0,
            dwMinorVersion: 0,
            dwBuildNumber: 0,
            dwPlatformId: 0,
            szCSDVersion: [0; 128],
        };
        // SAFETY: `info` is a valid, properly aligned `OSVERSIONINFOW` with `dwOSVersionInfoSize`
        // set to its exact byte size; `ntdll!RtlGetVersion` writes only within this struct.
        let status = unsafe { RtlGetVersion(&mut info) };
        (status == 0 && info.dwBuildNumber > 0).then_some(info.dwBuildNumber)
    })
}

/// True host Windows build number; always `None` on non-Windows hosts.
#[cfg(not(target_os = "windows"))]
pub(crate) fn host_windows_build() -> Option<u32> {
    None
}

/// Write a random platform_version into navigator + client_hints for a given host Windows build;
/// unknown platforms left alone. On a Windows 10 host (`0 < build < 22000`), desktop Windows
/// profiles are clamped to `"10.0.0"` and lose `WINDOWS11_WEBGPU_FEATURES`.
/// A Windows 10 pick on any host also loses the WebGPU features only Windows 11 reports.
pub(crate) fn randomize_platform_version_for_host(
    payload: &mut Map<String, Value>,
    host_win_build: Option<u32>,
) {
    let pool: Vec<&str> = match platform_of(payload) {
        "macOS" => {
            let first = mac_first_major(payload);
            MACOS_PLATFORM_VERSIONS
                .iter()
                .copied()
                .filter(|v| major_of(v).unwrap_or(0) >= first)
                .collect()
        }
        "Windows" => {
            if is_windows_10_host_build(host_win_build) {
                write(payload, "10.0.0");
                drop_windows11_webgpu_features(payload);
                return;
            }
            WINDOWS_PLATFORM_VERSIONS.to_vec()
        }
        "Linux" => LINUX_PLATFORM_VERSIONS.to_vec(),
        _ => return,
    };
    if pool.is_empty() {
        return;
    }
    let pick = pool[(uuid::Uuid::new_v4().as_bytes()[0] as usize) % pool.len()];
    write(payload, pick);
    drop_windows11_webgpu_features(payload);
}

/// Write a random platform_version into navigator + client_hints; unknown platforms left alone.
/// A Windows 10 pick also loses the WebGPU features only Windows 11 reports.
pub(crate) fn randomize_platform_version(payload: &mut Map<String, Value>) {
    randomize_platform_version_for_host(payload, host_windows_build());
}

fn settled_windows(version: &str) -> &str {
    let v = version.trim();
    if matches!(v, "10.0.0" | "14.0.0" | "15.0.0" | "19.0.0") {
        return v;
    }
    // The engine counts an unreadable version as Windows 11, and picks its fonts by that.
    match major_of(v) {
        Some(m) if m < 13 => "10.0.0",
        _ => "19.0.0",
    }
}

fn settled_macos(version: &str, first_major: u32) -> String {
    let v = version.trim();
    let parts: Option<Vec<u32>> = v
        .split('.')
        .map(|p| {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                p.parse().ok()
            }
        })
        .collect();
    let Some(mut parts) = parts.filter(|p| (1..=3).contains(&p.len()) && p[0] >= 12) else {
        return MACOS_SETTLED.into();
    };
    // Apple jumped directly from macOS 15 (Sequoia) to macOS 26 (Tahoe); 16..=25 never shipped.
    if (16..=25).contains(&parts[0]) {
        return MACOS_SETTLED.into();
    }
    if parts[0] < first_major {
        return if first_major >= 26 { MACOS_SETTLED } else { MACOS_SETTLED_M4 }.into();
    }
    parts.resize(3, 0);
    format!("{}.{}.{}", parts[0], parts[1], parts[2])
}

/// A Windows or macOS platform_version Chrome could not report, replaced by the nearest one it
/// can, in navigator and client_hints alike. On a Windows 10 host (`0 < build < 22000`), desktop
/// Windows profiles claiming Windows 11 (major >= 13) are clamped to `"10.0.0"`. Any Windows
/// profile claiming Windows 10 (on any host) loses `WINDOWS11_WEBGPU_FEATURES`. Deterministic,
/// so it is safe on every start.
pub(crate) fn settle_platform_version_for_host(
    payload: &mut Map<String, Value>,
    host_win_build: Option<u32>,
) -> bool {
    let current = current_version(payload);
    let os = platform_of(payload);
    let is_windows = os == "Windows";
    let win10_host = is_windows_10_host_build(host_win_build);
    let mut settled = match os {
        "Windows" => settled_windows(&current).to_string(),
        "macOS" => settled_macos(&current, mac_first_major(payload)),
        _ => return false,
    };
    if is_windows && win10_host && major_of(&settled).is_none_or(|m| m >= 13) {
        settled = "10.0.0".to_string();
    }
    let mut changed = write(payload, &settled);
    changed |= drop_windows11_webgpu_features(payload);
    changed
}

/// A Windows or macOS platform_version Chrome could not report, replaced by the nearest one it
/// can, in navigator and client_hints alike. Deterministic, so it is safe on every start.
pub(crate) fn settle_platform_version(payload: &mut Map<String, Value>) -> bool {
    settle_platform_version_for_host(payload, host_windows_build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn profile(platform: &str, version: &str, renderer: &str) -> Map<String, Value> {
        json!({
            "navigator": { "platform": platform, "platform_version": version },
            "client_hints": { "platform_version": version },
            "webgl": { "renderer": renderer },
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    fn pv(p: &Map<String, Value>) -> (String, String) {
        let get = |k: &str| p[k]["platform_version"].as_str().unwrap_or("").to_string();
        (get("navigator"), get("client_hints"))
    }

    #[test]
    fn windows_keeps_what_chrome_reports_and_moves_the_rest() {
        for (from, to) in [
            ("10.0.0", "10.0.0"), ("14.0.0", "14.0.0"), ("15.0.0", "15.0.0"), ("19.0.0", "19.0.0"),
            ("13.0.0", "19.0.0"), ("16.0.0", "19.0.0"), ("17.0.0", "19.0.0"), ("20.0.0", "19.0.0"),
            ("5.0.0", "10.0.0"), ("12.0.0", "10.0.0"), ("", "19.0.0"), ("x", "19.0.0"),
        ] {
            let mut p = profile("Windows", from, "ANGLE (NVIDIA)");
            assert_eq!(settle_platform_version_for_host(&mut p, None), from != to, "{from}");
            assert_eq!(pv(&p), (to.into(), to.into()), "{from}");
        }
    }

    #[test]
    fn mac_gets_three_parts_and_a_version_its_chip_runs() {
        let m1 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M1, Unspecified Version)";
        let m4 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M4 Pro, Unspecified Version)";
        let m5 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M5, Unspecified Version)";
        for (from, gpu, to) in [
            ("15.6.1", m1, "15.6.1"), ("15.4", m1, "15.4.0"), ("26", m1, "26.0.0"),
            ("14.7", m1, "14.7.0"), ("14.7", m4, "15.8.2"), ("15.6.1", m4, "15.6.1"),
            ("15.6.1", m5, "26.7.2"), ("26.1", m5, "26.1.0"), ("10.15.7", m1, "26.7.2"),
            ("", m1, "26.7.2"), ("15.6.1.2", m1, "26.7.2"),
        ] {
            let mut p = profile("macOS", from, gpu);
            settle_platform_version(&mut p);
            assert_eq!(pv(&p), (to.into(), to.into()), "{from} on {gpu}");
            assert!(!settle_platform_version(&mut p), "once: {from}");
        }
    }

    #[test]
    fn client_hints_win_and_navigator_is_brought_along() {
        let mut p = profile("Windows", "15.0.0", "");
        p["navigator"]["platform_version"] = json!("17.0.0");
        assert!(settle_platform_version_for_host(&mut p, None));
        assert_eq!(pv(&p), ("15.0.0".into(), "15.0.0".into()));
    }

    #[test]
    fn linux_and_phones_are_left_alone() {
        let mut linux = profile("Linux", "6.8.0", "");
        let mut phone = profile("Android", "16.0.0", "");
        assert!(!settle_platform_version(&mut linux));
        assert!(!settle_platform_version(&mut phone));
        assert_eq!(pv(&linux).0, "6.8.0");
    }

    #[test]
    fn every_pool_value_is_already_settled() {
        let m5 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M5, Unspecified Version)";
        for v in WINDOWS_PLATFORM_VERSIONS {
            assert!(!settle_platform_version_for_host(&mut profile("Windows", v, ""), None), "{v}");
        }
        for v in MACOS_PLATFORM_VERSIONS {
            assert!(!settle_platform_version(&mut profile("macOS", v, "Apple M1")), "{v}");
        }
        for _ in 0..200 {
            let mut p = profile("macOS", "", m5);
            randomize_platform_version(&mut p);
            assert!(major_of(&pv(&p).0).unwrap() >= 26, "{:?}", pv(&p));
            assert!(!settle_platform_version(&mut p));
        }
    }

    fn with_features(version: &str) -> Map<String, Value> {
        let mut p = profile("Windows", version, "ANGLE (NVIDIA)");
        p.insert("webgpu".into(), json!({ "features": ["subgroups", "subgroup-size-control", "texture-compression-unaligned",
            "atomic-vec2u-min-max", "shader-f16"] }));
        p
    }

    fn with_features_for_platform(platform: &str, version: &str, renderer: &str) -> Map<String, Value> {
        let mut p = profile(platform, version, renderer);
        p.insert("webgpu".into(), json!({ "features": ["subgroups", "subgroup-size-control", "texture-compression-unaligned",
            "atomic-vec2u-min-max", "shader-f16"] }));
        p
    }

    #[test]
    fn windows_10_reports_none_of_the_windows_11_webgpu_features() {
        let mut ten = with_features("10.0.0");
        assert!(drop_windows11_webgpu_features(&mut ten));
        assert_eq!(ten["webgpu"]["features"], json!(["subgroups", "shader-f16"]));
        assert!(!drop_windows11_webgpu_features(&mut ten), "once");
        // Windows 11, an unreadable version (the engine's 11), another OS and a host-own list stay.
        let mut mac = with_features("10.0.0");
        mac["navigator"]["platform"] = json!("macOS");
        let mut host = profile("Windows", "10.0.0", "");
        host.insert("webgpu".into(), json!({ "features": [] }));
        for mut keep in [with_features("19.0.0"), with_features("15.0.0"), with_features(""), mac, host] {
            let before = keep.clone();
            assert!(!drop_windows11_webgpu_features(&mut keep));
            assert_eq!(keep, before);
        }
    }

    #[test]
    fn a_new_windows_version_takes_the_features_that_go_with_it() {
        for _ in 0..200 {
            let mut p = with_features("19.0.0");
            randomize_platform_version(&mut p);
            let n = p["webgpu"]["features"].as_array().unwrap().len();
            assert_eq!(n, if claims_windows10(&p) { 2 } else { 5 }, "{:?}", pv(&p));
        }
    }

    #[test]
    fn android_releases_are_major_dot_zero_dot_zero() {
        for v in ["10.0.0", "14.0.0", "16.0.0", "17.0.0"] {
            assert!(is_android_release(v), "{v}");
        }
        // A Mac's, a Linux kernel's, an Android older than Chrome supports, other shapes.
        for v in ["15.7.1", "26.1.0", "6.8.0", "9.0.0", "19.0.0", "16.0", "16", "", "16.0.0.0"] {
            assert!(!is_android_release(v), "{v}");
        }
    }

    #[test]
    fn windows_10_host_build_classification() {
        assert!(!is_windows_10_host_build(None));
        assert!(!is_windows_10_host_build(Some(0)));
        for win10 in [1, 10240, 18363, 19044, 19045, 20348, 21999] {
            assert!(is_windows_10_host_build(Some(win10)), "{win10}");
        }
        for win11 in [22000, 22621, 22631, 26100, 26200] {
            assert!(!is_windows_10_host_build(Some(win11)), "{win11}");
        }
        #[cfg(not(target_os = "windows"))]
        assert_eq!(host_windows_build(), None);
    }

    #[test]
    fn win10_host_randomize_always_picks_windows_10_and_strips_win11_webgpu_features() {
        for _ in 0..100 {
            let mut p = with_features("19.0.0");
            randomize_platform_version_for_host(&mut p, Some(19045));
            assert_eq!(pv(&p), ("10.0.0".into(), "10.0.0".into()));
            assert_eq!(p["webgpu"]["features"], json!(["subgroups", "shader-f16"]));
        }

        // Non-Windows profiles remain unaffected on a Windows 10 host.
        let mut mac = with_features_for_platform("macOS", "15.8.2", "Apple M1");
        randomize_platform_version_for_host(&mut mac, Some(19045));
        assert!(MACOS_PLATFORM_VERSIONS.contains(&pv(&mac).1.as_str()), "{:?}", pv(&mac));
        assert_eq!(mac["webgpu"]["features"].as_array().unwrap().len(), 5);

        let mut linux = with_features_for_platform("Linux", "6.8.0", "Mesa Intel");
        randomize_platform_version_for_host(&mut linux, Some(19045));
        assert!(LINUX_PLATFORM_VERSIONS.contains(&pv(&linux).1.as_str()), "{:?}", pv(&linux));
        assert_eq!(linux["webgpu"]["features"].as_array().unwrap().len(), 5);

        let mut android = with_features_for_platform("Android", "16.0.0", "Adreno");
        let android_before = android.clone();
        randomize_platform_version_for_host(&mut android, Some(19045));
        assert_eq!(android, android_before);
    }

    #[test]
    fn win10_host_settle_clamps_windows_11_versions_and_strips_webgpu_features() {
        for from in ["13.0.0", "14.0.0", "15.0.0", "17.0.0", "19.0.0", "", "x"] {
            let mut p = with_features(from);
            assert!(settle_platform_version_for_host(&mut p, Some(19045)), "{from}");
            assert_eq!(pv(&p), ("10.0.0".into(), "10.0.0".into()), "{from}");
            assert_eq!(p["webgpu"]["features"], json!(["subgroups", "shader-f16"]), "{from}");
            assert!(!settle_platform_version_for_host(&mut p, Some(19045)), "idempotent: {from}");
        }

        // Already "10.0.0" with stale Win11 WebGPU features still gets cleaned up once.
        let mut stale = with_features("10.0.0");
        assert!(settle_platform_version_for_host(&mut stale, Some(19045)));
        assert_eq!(pv(&stale), ("10.0.0".into(), "10.0.0".into()));
        assert_eq!(stale["webgpu"]["features"], json!(["subgroups", "shader-f16"]));
        assert!(!settle_platform_version_for_host(&mut stale, Some(19045)), "idempotent");

        // Non-Windows profiles (macOS, Linux, Android) are never clamped on a Windows 10 host.
        for mut other in [
            with_features_for_platform("macOS", "15.8.2", "Apple M1"),
            with_features_for_platform("Linux", "6.8.0", "Mesa Intel"),
            with_features_for_platform("Android", "16.0.0", "Adreno"),
        ] {
            let before = other.clone();
            assert!(!settle_platform_version_for_host(&mut other, Some(19045)));
            assert_eq!(other, before);
        }
    }

    #[test]
    fn win11_and_non_windows_hosts_allow_windows_11_versions_and_features() {
        for host in [Some(22000), Some(22631), Some(26100), None] {
            for v in ["15.0.0", "19.0.0"] {
                let mut p = with_features(v);
                let before = p.clone();
                assert!(!settle_platform_version_for_host(&mut p, host), "{host:?} {v}");
                assert_eq!(p, before, "{host:?} {v}");
            }

            let mut insider = with_features("13.0.0");
            assert!(settle_platform_version_for_host(&mut insider, host), "{host:?}");
            assert_eq!(pv(&insider), ("19.0.0".into(), "19.0.0".into()), "{host:?}");
            assert_eq!(insider["webgpu"]["features"].as_array().unwrap().len(), 5, "{host:?}");
            assert!(!settle_platform_version_for_host(&mut insider, host), "idempotent: {host:?}");

            let mut saw_win10 = false;
            let mut saw_win11 = false;
            for _ in 0..200 {
                let mut p = with_features("19.0.0");
                randomize_platform_version_for_host(&mut p, host);
                let chosen = pv(&p).1;
                assert!(WINDOWS_PLATFORM_VERSIONS.contains(&chosen.as_str()), "{host:?} {chosen}");
                let n = p["webgpu"]["features"].as_array().unwrap().len();
                if chosen == "10.0.0" {
                    saw_win10 = true;
                    assert_eq!(n, 2, "{host:?} {chosen}");
                } else {
                    saw_win11 = true;
                    assert_eq!(n, 5, "{host:?} {chosen}");
                }
            }
            assert!(saw_win10 && saw_win11, "{host:?}: saw_win10={saw_win10} saw_win11={saw_win11}");
        }
    }

    #[test]
    fn win10_profiles_lose_win11_webgpu_features_on_win11_and_non_windows_hosts() {
        for host in [Some(22631), Some(26100), None] {
            for from in ["10.0.0", "5.0.0", "12.0.0"] {
                let mut p = with_features(from);
                assert!(settle_platform_version_for_host(&mut p, host), "{host:?} {from}");
                assert_eq!(pv(&p), ("10.0.0".into(), "10.0.0".into()), "{host:?} {from}");
                assert_eq!(
                    p["webgpu"]["features"],
                    json!(["subgroups", "shader-f16"]),
                    "{host:?} {from}"
                );
                assert!(!settle_platform_version_for_host(&mut p, host), "idempotent: {host:?} {from}");
            }
        }
    }

    #[test]
    fn navigator_platform_js_aliases_are_normalized() {
        // Win32 / Win64 aliases normalize to Windows across settle, randomize, and Win10 WebGPU stripping.
        for alias in ["Win32", "Win64", "win32"] {
            let mut ten = with_features_for_platform(alias, "10.0.0", "ANGLE (NVIDIA)");
            assert!(claims_windows10(&ten), "{alias}");
            assert!(settle_platform_version_for_host(&mut ten, Some(22631)), "{alias}");
            assert_eq!(ten["webgpu"]["features"], json!(["subgroups", "shader-f16"]), "{alias}");

            let mut clamped = with_features_for_platform(alias, "19.0.0", "ANGLE (NVIDIA)");
            assert!(settle_platform_version_for_host(&mut clamped, Some(19045)), "{alias}");
            assert_eq!(pv(&clamped), ("10.0.0".into(), "10.0.0".into()), "{alias}");
            assert_eq!(clamped["webgpu"]["features"], json!(["subgroups", "shader-f16"]), "{alias}");

            let mut rand_p = with_features_for_platform(alias, "19.0.0", "ANGLE (NVIDIA)");
            randomize_platform_version_for_host(&mut rand_p, Some(19045));
            assert_eq!(pv(&rand_p), ("10.0.0".into(), "10.0.0".into()), "{alias}");
            assert_eq!(rand_p["webgpu"]["features"], json!(["subgroups", "shader-f16"]), "{alias}");
        }

        // MacIntel / Darwin aliases normalize to macOS.
        for alias in ["MacIntel", "Darwin"] {
            let mut mac = profile(alias, "14.7", "ANGLE (Apple, Apple M4 Pro)");
            assert!(settle_platform_version_for_host(&mut mac, None), "{alias}");
            assert_eq!(pv(&mac), ("15.8.2".into(), "15.8.2".into()), "{alias}");
        }

        // Linux x86_64 randomizes from Linux pool and is untouched by settle.
        let mut lin = profile("Linux x86_64", "6.8.0", "Mesa Intel");
        assert!(!settle_platform_version_for_host(&mut lin, Some(19045)));
        randomize_platform_version_for_host(&mut lin, Some(19045));
        assert!(LINUX_PLATFORM_VERSIONS.contains(&pv(&lin).1.as_str()));

        // Android phone reporting "Linux armv8l" stays untouched.
        let mut phone = profile("Linux armv8l", "16.0.0", "Adreno");
        let before = phone.clone();
        randomize_platform_version_for_host(&mut phone, Some(19045));
        assert_eq!(phone, before);
        assert!(!settle_platform_version_for_host(&mut phone, Some(19045)));
    }

    #[test]
    fn round12_whitespace_malformed_chip_generation_and_non_desktop_edge_cases() {
        // 1. Whitespace-padded and whitespace-only platform_version handling on Windows & macOS.
        let mut win_ws = profile("Windows", "  10.0.0  ", "ANGLE (NVIDIA)");
        assert!(claims_windows10(&win_ws));
        assert!(settle_platform_version_for_host(&mut win_ws, None));
        assert_eq!(pv(&win_ws), ("10.0.0".into(), "10.0.0".into()));
        assert!(!settle_platform_version_for_host(&mut win_ws, None));

        // Blank client_hints.platform_version falls through to navigator.platform_version.
        let mut win_blank_ch = profile("Windows", "   ", "ANGLE (NVIDIA)");
        win_blank_ch["navigator"]["platform_version"] = json!("15.0.0");
        assert!(settle_platform_version_for_host(&mut win_blank_ch, None));
        assert_eq!(pv(&win_blank_ch), ("15.0.0".into(), "15.0.0".into()));

        // Malformed "+10.0.0" / "+15.6.1" / "15.+6.1" / "15..1" do not slip past digit validation.
        let mut win_plus = profile("Windows", "+10.0.0", "ANGLE (NVIDIA)");
        assert!(settle_platform_version_for_host(&mut win_plus, None));
        assert_eq!(pv(&win_plus), ("19.0.0".into(), "19.0.0".into()));

        let mut mac_ws = profile("macOS", " 15.6.1 ", "Apple M4");
        assert!(settle_platform_version_for_host(&mut mac_ws, None));
        assert_eq!(pv(&mac_ws), ("15.6.1".into(), "15.6.1".into()));

        for bad_mac in ["+15.6.1", "15.+6.1", "15..1", "15.6.1.", "v15.6.1"] {
            let mut m = profile("macOS", bad_mac, "Apple M1");
            assert!(settle_platform_version_for_host(&mut m, None), "{bad_mac}");
            assert_eq!(pv(&m), ("26.7.2".into(), "26.7.2".into()), "{bad_mac}");
        }

        // 2. Mac chip generations M1-M5 including prefix trap ("Apple Metal" / "Apple Motion" before "Apple M5")
        //    and fallback to `webgl.unmasked_renderer`.
        for (renderer, from, want) in [
            ("ANGLE (Apple, Apple M1)", "14.7", "14.7.0"),
            ("ANGLE (Apple, Apple M2 Max)", "14.7", "14.7.0"),
            ("ANGLE (Apple, Apple M3 Pro)", "14.7", "14.7.0"),
            ("ANGLE (Apple, Apple M4)", "14.7", "15.8.2"),
            ("ANGLE (Apple, Apple Metal Renderer: Apple M5)", "15.8.2", "26.7.2"),
        ] {
            let mut mac = profile("macOS", from, renderer);
            settle_platform_version_for_host(&mut mac, None);
            assert_eq!(pv(&mac).0, want, "{renderer} from {from}");
        }
        let mut unmasked_m5 = json!({
            "navigator": { "platform": "MacIntel", "platform_version": "15.8.2" },
            "client_hints": { "platform_version": "15.8.2" },
            "webgl": { "unmasked_renderer": "Apple M5 Pro" }
        })
        .as_object()
        .cloned()
        .unwrap();
        assert!(settle_platform_version_for_host(&mut unmasked_m5, None));
        assert_eq!(pv(&unmasked_m5).0, "26.7.2");

        // 3. client_hints.platform fallback when navigator.platform is absent.
        let mut ch_only_win = json!({
            "navigator": { "platform_version": "13.0.0" },
            "client_hints": { "platform": "Windows", "platform_version": "13.0.0" }
        })
        .as_object()
        .cloned()
        .unwrap();
        assert!(settle_platform_version_for_host(&mut ch_only_win, None));
        assert_eq!(pv(&ch_only_win), ("19.0.0".into(), "19.0.0".into()));

        // 4. Non-desktop platforms (iPhone, iPad, CrOS, Android) are left completely untouched.
        for non_desktop in ["iPhone", "iPad", "CrOS", "Android"] {
            let mut p = profile(non_desktop, "17.4.1", "");
            let before = p.clone();
            assert!(!settle_platform_version_for_host(&mut p, Some(19045)), "{non_desktop}");
            assert_eq!(p, before, "{non_desktop}");
            randomize_platform_version_for_host(&mut p, Some(19045));
            assert_eq!(p, before, "{non_desktop} randomize");
        }
    }

    #[test]
    fn stealth_audit_platform_fallback_impossible_macos_and_non_string_pv() {
        // 1. Missing navigator.platform + client_hints.platform recovers via platform_value or UA
        //    so a Win10 host still clamps Windows 11 claims and strips Win11 WebGPU features.
        let mut by_pv = json!({
            "navigator": { "platform_value": "Win32", "platform_version": "19.0.0" },
            "client_hints": { "platform_version": "19.0.0" },
            "webgpu": { "features": ["subgroups", "subgroup-size-control", "shader-f16"] }
        })
        .as_object()
        .cloned()
        .unwrap();
        assert!(settle_platform_version_for_host(&mut by_pv, Some(19045)));
        assert_eq!(pv(&by_pv), ("10.0.0".into(), "10.0.0".into()));
        assert_eq!(by_pv["webgpu"]["features"], json!(["subgroups", "shader-f16"]));

        let mut by_ua = json!({
            "navigator": {
                "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/159.0.0.0",
                "platform_version": "15.0.0"
            },
            "client_hints": { "platform_version": "15.0.0" },
            "webgpu": { "features": ["subgroups", "atomic-vec2u-min-max"] }
        })
        .as_object()
        .cloned()
        .unwrap();
        assert!(settle_platform_version_for_host(&mut by_ua, Some(19045)));
        assert_eq!(pv(&by_ua), ("10.0.0".into(), "10.0.0".into()));
        assert_eq!(by_ua["webgpu"]["features"], json!(["subgroups"]));

        // 2. Non-existent macOS majors 16..=25 settle cleanly to MACOS_SETTLED (26.7.2).
        for impossible in ["16.0.0", "17.4.1", "20.1.0", "25.9.9"] {
            let mut m = profile("macOS", impossible, "ANGLE (Apple, Apple M3)");
            assert!(settle_platform_version(&mut m), "{impossible}");
            assert_eq!(pv(&m), ("26.7.2".into(), "26.7.2".into()), "{impossible}");
            assert!(!settle_platform_version(&mut m), "idempotent: {impossible}");
        }

        // 3. Non-string platform_version (null / integer) is overwritten cleanly.
        let mut non_str = json!({
            "navigator": { "platform": "Windows", "platform_version": 19 },
            "client_hints": { "platform_version": null }
        })
        .as_object()
        .cloned()
        .unwrap();
        assert!(settle_platform_version_for_host(&mut non_str, Some(19045)));
        assert_eq!(pv(&non_str), ("10.0.0".into(), "10.0.0".into()));
    }
}
