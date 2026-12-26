//! Host machine introspection — logical CPU count, physical RAM, primary
//! monitor resolution. Mirrors `host_logical_cores` / `host_ram_gb` /
//! `host_ram_bucket_gb` in the launcher. All probes are best-effort.

use std::process::Command;

/// Primary monitor size in CSS pixels.
pub type Size = (u32, u32);

/// Canonical host OS name (`"Windows" | "macOS" | "Linux" | ""`).
pub fn host_os_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        ""
    }
}

/// Logical CPU count (SMT threads). Falls back to 8.
pub fn host_logical_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8)
}

fn cmd_out(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Physical RAM in GiB, best-effort per OS. `None` on failure.
#[allow(clippy::needless_return)]
pub fn host_ram_gb() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let out = cmd_out("sysctl", &["-n", "hw.memsize"])?;
        let bytes: u64 = out.trim().parse().ok()?;
        if bytes == 0 {
            return None;
        }
        return Some(bytes / (1024 * 1024 * 1024));
    }
    #[cfg(target_os = "linux")]
    {
        let txt = std::fs::read_to_string("/proc/meminfo").ok()?;
        for line in txt.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                if kb == 0 {
                    return None;
                }
                return Some(kb / (1024 * 1024));
            }
        }
        return None;
    }
    #[cfg(target_os = "windows")]
    {
        let out = cmd_out(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory",
            ],
        )?;
        let bytes: u64 = out.trim().parse().ok()?;
        if bytes == 0 {
            return None;
        }
        return Some(bytes / (1024 * 1024 * 1024));
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

/// Round host RAM to Chrome's deviceMemory bucket {8,16,32}; `None` → 16.
pub fn host_ram_bucket_gb() -> u64 {
    match host_ram_gb() {
        None => 16,
        Some(gb) if gb >= 32 => 32,
        Some(gb) if gb >= 16 => 16,
        Some(_) => 8,
    }
}

/// Primary monitor `(width, height)`, or `None` on failure.
#[allow(clippy::needless_return)]
pub fn host_screen_size() -> Option<Size> {
    #[cfg(target_os = "macos")]
    {
        let out = cmd_out("system_profiler", &["SPDisplaysDataType"])?;
        let mut best: Option<Size> = None;
        for line in out.lines() {
            if let Some(idx) = line.find("Resolution:") {
                let rest = &line[idx + "Resolution:".len()..];
                let nums: Vec<u32> = rest
                    .split(|c: char| !c.is_ascii_digit())
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse().ok())
                    .collect();
                if nums.len() >= 2 {
                    let (w, h) = (nums[0], nums[1]);
                    if best.map(|(bw, bh)| w * h > bw * bh).unwrap_or(true) {
                        best = Some((w, h));
                    }
                }
            }
        }
        return best;
    }
    #[cfg(target_os = "windows")]
    {
        return win_dpi::screen_size_css();
    }
    #[cfg(target_os = "linux")]
    {
        let out = cmd_out("xrandr", &["--query"])?;
        for line in out.lines() {
            if line.contains('*') {
                let token = line.split_whitespace().find(|t| t.contains('x'))?;
                return parse_wxh(token);
            }
        }
        return None;
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

#[allow(dead_code)]
fn parse_wxh(s: &str) -> Option<Size> {
    let s = s.trim();
    let (w, rest) = s.split_once('x')?;
    let h: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    Some((w.trim().parse().ok()?, h.parse().ok()?))
}

#[allow(dead_code)]
fn round_scale(v: f64) -> Option<f64> {
    if !v.is_finite() || v <= 0.0 || v > 8.0 {
        return None;
    }
    Some((v * 100.0).round() / 100.0)
}

/// Primary monitor scale factor (CSS DPR), best-effort per OS, or `None` on failure.
#[allow(clippy::needless_return)]
pub fn host_screen_scale() -> Option<f64> {
    #[cfg(target_os = "macos")]
    {
        let out = cmd_out("system_profiler", &["SPDisplaysDataType"])?;
        let mut phys_w: Option<u32> = None;
        let mut ui_w: Option<u32> = None;
        for line in out.lines() {
            if phys_w.is_none() {
                if let Some(idx) = line.find("Resolution:") {
                    phys_w = line[idx + "Resolution:".len()..]
                        .split(|c: char| !c.is_ascii_digit())
                        .find(|s| !s.is_empty())
                        .and_then(|s| s.parse().ok());
                }
            }
            if ui_w.is_none() {
                if let Some(idx) = line.find("UI Looks like:") {
                    ui_w = line[idx + "UI Looks like:".len()..]
                        .split(|c: char| !c.is_ascii_digit())
                        .find(|s| !s.is_empty())
                        .and_then(|s| s.parse().ok());
                }
            }
        }
        if let (Some(pw), Some(uw)) = (phys_w, ui_w) {
            if pw > 0 && uw > 0 {
                return round_scale(pw as f64 / uw as f64);
            }
        }
        if out.to_ascii_lowercase().contains("retina") {
            return Some(2.0);
        }
        return phys_w.map(|_| 1.0);
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(s) = win_dpi::dpi_scale() {
            return Some(s);
        }
        return win_dpi::screen_size_css().map(|_| 1.0);
    }
    #[cfg(target_os = "linux")]
    {
        for key in ["GDK_SCALE", "QT_SCALE_FACTOR"] {
            if let Ok(raw) = std::env::var(key) {
                if let Ok(v) = raw.trim().parse::<f64>() {
                    if let Some(s) = round_scale(v) {
                        return Some(s);
                    }
                }
            }
        }
        if let Some(out) = cmd_out("xrdb", &["-query"]) {
            for line in out.lines() {
                if let Some(rest) = line.strip_prefix("Xft.dpi:") {
                    if let Ok(dpi) = rest.trim().parse::<f64>() {
                        if let Some(s) = round_scale(dpi / 96.0) {
                            return Some(s);
                        }
                    }
                }
            }
        }
        return host_screen_size().map(|_| 1.0);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

#[cfg(target_os = "windows")]
mod win_dpi {
    use std::ffi::c_void;
    use std::sync::Once;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleA(lp_module_name: *const u8) -> *mut c_void;
        fn LoadLibraryA(lp_lib_file_name: *const u8) -> *mut c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
    }

    #[link(name = "user32")]
    extern "system" {
        fn SetProcessDPIAware() -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn GetDC(h_wnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(h_wnd: *mut c_void, h_dc: *mut c_void) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn GetDeviceCaps(hdc: *mut c_void, index: i32) -> i32;
    }

    const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;
    const PROCESS_PER_MONITOR_DPI_AWARE: i32 = 2;
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const LOGPIXELSX: i32 = 88;

    fn enable_dpi_awareness() {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            // SAFETY: NUL-terminated ASCII module/symbol names; function pointer signatures
            // match Win32 `SetProcessDpiAwarenessContext`, `SetProcessDpiAwareness`, and
            // `SetProcessDPIAware`.
            unsafe {
                let user32 = GetModuleHandleA(b"user32.dll\0".as_ptr());
                if !user32.is_null() {
                    let p = GetProcAddress(user32, b"SetProcessDpiAwarenessContext\0".as_ptr());
                    if !p.is_null() {
                        let f = std::mem::transmute::<*const c_void, extern "system" fn(*mut c_void) -> i32>(p);
                        if f(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 as *mut c_void) != 0 {
                            return;
                        }
                    }
                }
                let shcore = LoadLibraryA(b"shcore.dll\0".as_ptr());
                if !shcore.is_null() {
                    let p = GetProcAddress(shcore, b"SetProcessDpiAwareness\0".as_ptr());
                    let ok = if !p.is_null() {
                        let f = std::mem::transmute::<*const c_void, extern "system" fn(i32) -> i32>(p);
                        f(PROCESS_PER_MONITOR_DPI_AWARE) == 0
                    } else {
                        false
                    };
                    let _ = FreeLibrary(shcore);
                    if ok {
                        return;
                    }
                }
                let _ = SetProcessDPIAware();
            }
        });
    }

    pub fn dpi_scale() -> Option<f64> {
        enable_dpi_awareness();
        // SAFETY: Win32 `GetDpiForSystem` / `GetDC` / `GetDeviceCaps` / `ReleaseDC` called with
        // valid handles and matched signatures.
        unsafe {
            let user32 = GetModuleHandleA(b"user32.dll\0".as_ptr());
            if !user32.is_null() {
                let p = GetProcAddress(user32, b"GetDpiForSystem\0".as_ptr());
                if !p.is_null() {
                    let f = std::mem::transmute::<*const c_void, extern "system" fn() -> u32>(p);
                    let dpi = f();
                    if dpi > 0 {
                        if let Some(s) = super::round_scale(dpi as f64 / 96.0) {
                            return Some(s);
                        }
                    }
                }
            }
            let hdc = GetDC(std::ptr::null_mut());
            if !hdc.is_null() {
                let dpi = GetDeviceCaps(hdc, LOGPIXELSX);
                let _ = ReleaseDC(std::ptr::null_mut(), hdc);
                if dpi > 0 {
                    return super::round_scale(dpi as f64 / 96.0);
                }
            }
        }
        None
    }

    pub fn screen_size_css() -> Option<super::Size> {
        enable_dpi_awareness();
        // SAFETY: `GetSystemMetrics` accepts integer metric constants with no pointer preconditions.
        let (phys_w, phys_h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        if phys_w <= 0 || phys_h <= 0 {
            return None;
        }
        let scale = dpi_scale().unwrap_or(1.0);
        let css_w = ((phys_w as f64 / scale).round() as i64).max(1) as u32;
        let css_h = ((phys_h as f64 / scale).round() as i64).max(1) as u32;
        Some((css_w, css_h))
    }
}
