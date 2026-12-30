use std::fs;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct WindowInfo {
    pub pid: u32,
    pub hwnd_hex: String,
    pub title: String,
    pub client_width: u32,
    pub client_height: u32,
    pub window_width: u32,
    pub window_height: u32,
    pub screen_x: i32,
    pub screen_y: i32,
    pub dpr: f64,
    pub css_width: u32,
    pub css_height: u32,
    pub minimized: bool,
}

#[derive(Debug, Clone)]
pub struct CaptureOptions {
    pub max_width: Option<u32>,
    pub grid: bool,
    pub grid_step_css: u32,
    pub save_path: Option<PathBuf>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            max_width: Some(1280),
            grid: false,
            grid_step_css: 100,
            save_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureResult {
    pub info: WindowInfo,
    pub image_width: u32,
    pub image_height: u32,
    pub scale_from_css: f64,
    #[serde(skip_serializing)]
    pub png_base64: String,
    pub saved_path: Option<String>,
    pub capture_method: String,
}

/// Bilinear downscale of an RGB24 buffer to at most `max_width` preserving aspect ratio.
pub fn downscale_rgb(src: &[u8], src_w: u32, src_h: u32, max_width: u32) -> (Vec<u8>, u32, u32) {
    if src_w == 0 || src_h == 0 || max_width == 0 || src_w <= max_width {
        return (src.to_vec(), src_w, src_h);
    }
    let dst_w = max_width;
    let dst_h = ((src_h as f64) * (dst_w as f64) / (src_w as f64))
        .round()
        .max(1.0) as u32;
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 3];

    let x_ratio = (src_w as f64) / (dst_w as f64);
    let y_ratio = (src_h as f64) / (dst_h as f64);

    for dy in 0..dst_h {
        let sy = (dy as f64 + 0.5) * y_ratio - 0.5;
        let y0 = sy.floor().clamp(0.0, (src_h - 1) as f64) as u32;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = (sy - y0 as f64).clamp(0.0, 1.0);

        for dx in 0..dst_w {
            let sx = (dx as f64 + 0.5) * x_ratio - 0.5;
            let x0 = sx.floor().clamp(0.0, (src_w - 1) as f64) as u32;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = (sx - x0 as f64).clamp(0.0, 1.0);

            let i00 = ((y0 * src_w + x0) as usize) * 3;
            let i10 = ((y0 * src_w + x1) as usize) * 3;
            let i01 = ((y1 * src_w + x0) as usize) * 3;
            let i11 = ((y1 * src_w + x1) as usize) * 3;
            let out_i = ((dy * dst_w + dx) as usize) * 3;

            for c in 0..3 {
                let top = src[i00 + c] as f64 * (1.0 - fx) + src[i10 + c] as f64 * fx;
                let bot = src[i01 + c] as f64 * (1.0 - fx) + src[i11 + c] as f64 * fx;
                dst[out_i + c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    (dst, dst_w, dst_h)
}

fn blend_pixel(rgb: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let idx = ((y as u32 * w + x as u32) as usize) * 3;
    let inv = 1.0 - alpha;
    rgb[idx] = (rgb[idx] as f32 * inv + color[0] as f32 * alpha).round() as u8;
    rgb[idx + 1] = (rgb[idx + 1] as f32 * inv + color[1] as f32 * alpha).round() as u8;
    rgb[idx + 2] = (rgb[idx + 2] as f32 * inv + color[2] as f32 * alpha).round() as u8;
}

fn glyph_3x5(ch: char) -> [u8; 5] {
    match ch {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        _ => [0; 5],
    }
}

fn draw_label(rgb: &mut [u8], w: u32, h: u32, x0: i32, y0: i32, text: &str, fg: [u8; 3]) {
    let label_w = (text.len() as i32) * 4 + 1;
    for py in -1..6 {
        for px in -1..label_w {
            blend_pixel(rgb, w, h, x0 + px, y0 + py, [15, 20, 28], 0.80);
        }
    }
    for (ci, ch) in text.chars().enumerate() {
        let rows = glyph_3x5(ch);
        let cx = x0 + (ci as i32) * 4;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..3 {
                if (bits >> (2 - rx)) & 1 == 1 {
                    blend_pixel(rgb, w, h, cx + rx, y0 + ry as i32, fg, 1.0);
                }
            }
        }
    }
}

/// Overlays a semi-transparent CSS coordinate grid (`step_css` spacing) with top/left labels.
pub fn draw_css_grid(rgb: &mut [u8], img_w: u32, img_h: u32, css_w: u32, css_h: u32, step_css: u32) {
    if img_w == 0 || img_h == 0 || css_w == 0 || css_h == 0 {
        return;
    }
    let step = step_css.clamp(25, 500);
    let line_color = [0u8, 220u8, 255u8];
    let label_color = [255u8, 235u8, 120u8];

    let mut cx = step;
    while cx < css_w {
        let px = ((cx as f64) * (img_w as f64) / (css_w as f64)).round() as i32;
        for py in 0..(img_h as i32) {
            let alpha = if py % 4 < 2 { 0.42 } else { 0.16 };
            blend_pixel(rgb, img_w, img_h, px, py, line_color, alpha);
        }
        draw_label(rgb, img_w, img_h, px + 2, 2, &cx.to_string(), label_color);
        cx += step;
    }

    let mut cy = step;
    while cy < css_h {
        let py = ((cy as f64) * (img_h as f64) / (css_h as f64)).round() as i32;
        for px in 0..(img_w as i32) {
            let alpha = if px % 4 < 2 { 0.42 } else { 0.16 };
            blend_pixel(rgb, img_w, img_h, px, py, line_color, alpha);
        }
        draw_label(rgb, img_w, img_h, 2, py + 2, &cy.to_string(), label_color);
        cy += step;
    }
}

/// Encodes an RGB24 buffer as a standard PNG byte vector.
pub fn encode_rgb_to_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        bail!("cannot encode empty image ({width}x{height})");
    }
    let expected = (width as usize) * (height as usize) * 3;
    if rgb.len() != expected {
        bail!(
            "RGB buffer length mismatch: got {}, expected {expected} for {width}x{height}",
            rgb.len()
        );
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().context("PNG header write failed")?;
        writer
            .write_image_data(rgb)
            .context("PNG pixel write failed")?;
    }
    Ok(out)
}

fn finalize_capture(
    info: WindowInfo,
    raw_rgb: Vec<u8>,
    raw_w: u32,
    raw_h: u32,
    opts: &CaptureOptions,
    capture_method: &str,
) -> Result<CaptureResult> {
    let (mut rgb, img_w, img_h) = match opts.max_width {
        Some(max_w) if max_w > 0 => downscale_rgb(&raw_rgb, raw_w, raw_h, max_w),
        _ => (raw_rgb, raw_w, raw_h),
    };
    if opts.grid {
        draw_css_grid(&mut rgb, img_w, img_h, info.css_width, info.css_height, opts.grid_step_css);
    }
    let png_bytes = encode_rgb_to_png(&rgb, img_w, img_h)?;
    let saved_path = if let Some(path) = opts.save_path.as_ref() {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create dir {}", parent.display()))?;
            }
        }
        fs::write(path, &png_bytes)
            .with_context(|| format!("failed to save screenshot to {}", path.display()))?;
        Some(path.display().to_string())
    } else {
        None
    };

    let scale_from_css = if info.css_width > 0 {
        (img_w as f64) / (info.css_width as f64)
    } else {
        1.0
    };

    Ok(CaptureResult {
        info,
        image_width: img_w,
        image_height: img_h,
        scale_from_css: (scale_from_css * 1000.0).round() / 1000.0,
        png_base64: BASE64_STD.encode(&png_bytes),
        saved_path,
        capture_method: capture_method.to_string(),
    })
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, GetDeviceCaps, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, LOGPIXELSX, SRCCOPY,
    };
    use windows_sys::Win32::Storage::Xps::PrintWindow;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetClientRect, GetWindow, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, GW_OWNER, PW_RENDERFULLCONTENT,
    };

    const PW_CLIENTONLY: u32 = 0x0000_0001;

    struct WindowDcGuard {
        hwnd: HWND,
        dc: HDC,
    }
    impl Drop for WindowDcGuard {
        fn drop(&mut self) {
            if !self.dc.is_null() {
                // SAFETY: `self.dc` was obtained from `GetDC(self.hwnd)`.
                unsafe {
                    ReleaseDC(self.hwnd, self.dc);
                }
            }
        }
    }

    struct MemDcGuard(HDC);
    impl Drop for MemDcGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created via `CreateCompatibleDC`.
                unsafe {
                    DeleteDC(self.0);
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created via `CreateCompatibleBitmap`.
                unsafe {
                    DeleteObject(self.0 as HGDIOBJ);
                }
            }
        }
    }

    fn find_browser_hwnd(pid: u32) -> Option<HWND> {
        if pid == 0 {
            return None;
        }
        struct Search {
            pid: u32,
            chrome_hwnd: HWND,
            fallback_hwnd: HWND,
            fallback_area: i64,
        }

        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: `lparam` points to stack `Search` for the duration of `EnumWindows`.
            let search = unsafe { &mut *(lparam as *mut Search) };
            let mut owner_pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut owner_pid);
                if owner_pid != search.pid {
                    return 1;
                }
                if IsWindowVisible(hwnd) == 0 {
                    return 1;
                }
                if !GetWindow(hwnd, GW_OWNER).is_null() {
                    return 1;
                }
                let mut class_buf = [0u16; 64];
                let class_len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
                let class_name = String::from_utf16_lossy(&class_buf[..class_len.max(0) as usize]);
                if class_name == "Chrome_WidgetWin_1" {
                    search.chrome_hwnd = hwnd;
                    return 0;
                }
                let mut rect: RECT = std::mem::zeroed();
                if GetWindowRect(hwnd, &mut rect) != 0 {
                    let area = (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
                    if area > search.fallback_area {
                        search.fallback_area = area;
                        search.fallback_hwnd = hwnd;
                    }
                }
            }
            1
        }

        let mut search = Search {
            pid,
            chrome_hwnd: std::ptr::null_mut(),
            fallback_hwnd: std::ptr::null_mut(),
            fallback_area: 0,
        };
        // SAFETY: `enum_proc` only accesses stack `search` during synchronous `EnumWindows`.
        unsafe {
            EnumWindows(Some(enum_proc), &mut search as *mut Search as LPARAM);
        }
        if !search.chrome_hwnd.is_null() {
            Some(search.chrome_hwnd)
        } else if !search.fallback_hwnd.is_null() {
            Some(search.fallback_hwnd)
        } else {
            None
        }
    }

    fn read_window_info(pid: u32, hwnd: HWND) -> Result<WindowInfo> {
        let mut title_buf = [0u16; 512];
        let mut client_rect: RECT = unsafe { std::mem::zeroed() };
        let mut win_rect: RECT = unsafe { std::mem::zeroed() };
        let mut origin = POINT { x: 0, y: 0 };

        let (title, minimized, dpi) = unsafe {
            let tlen = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
            let title = String::from_utf16_lossy(&title_buf[..tlen.max(0) as usize]);
            if GetClientRect(hwnd, &mut client_rect) == 0 {
                bail!("GetClientRect failed for hwnd 0x{:x}", hwnd as usize);
            }
            if GetWindowRect(hwnd, &mut win_rect) == 0 {
                bail!("GetWindowRect failed for hwnd 0x{:x}", hwnd as usize);
            }
            let _ = ClientToScreen(hwnd, &mut origin);
            let minimized = IsIconic(hwnd) != 0;
            let mut dpi = GetDpiForWindow(hwnd);
            if dpi == 0 {
                let screen_dc = GetDC(std::ptr::null_mut());
                if !screen_dc.is_null() {
                    let gdi_dpi = GetDeviceCaps(screen_dc, LOGPIXELSX as i32);
                    ReleaseDC(std::ptr::null_mut(), screen_dc);
                    if gdi_dpi > 0 {
                        dpi = gdi_dpi as u32;
                    }
                }
            }
            if dpi == 0 {
                dpi = 96;
            }
            (title, minimized, dpi)
        };

        let client_w = (client_rect.right - client_rect.left).max(0) as u32;
        let client_h = (client_rect.bottom - client_rect.top).max(0) as u32;
        let win_w = (win_rect.right - win_rect.left).max(0) as u32;
        let win_h = (win_rect.bottom - win_rect.top).max(0) as u32;
        let dpr = ((dpi as f64) / 96.0 * 100.0).round() / 100.0;
        let css_w = ((client_w as f64) / dpr).round().max(0.0) as u32;
        let css_h = ((client_h as f64) / dpr).round().max(0.0) as u32;

        Ok(WindowInfo {
            pid,
            hwnd_hex: format!("0x{:x}", hwnd as usize),
            title,
            client_width: client_w,
            client_height: client_h,
            window_width: win_w,
            window_height: win_h,
            screen_x: origin.x,
            screen_y: origin.y,
            dpr,
            css_width: css_w,
            css_height: css_h,
            minimized,
        })
    }

    pub fn get_window_info(pid: u32) -> Result<WindowInfo> {
        let hwnd = find_browser_hwnd(pid)
            .ok_or_else(|| anyhow::anyhow!("no visible browser window found for pid {pid}"))?;
        read_window_info(pid, hwnd)
    }

    fn bgra_to_rgb(bgra: &[u8]) -> (Vec<u8>, bool) {
        let mut rgb = Vec::with_capacity((bgra.len() / 4) * 3);
        let mut non_zero = false;
        for px in bgra.as_chunks::<4>().0 {
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                non_zero = true;
            }
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
        (rgb, non_zero)
    }

    pub fn capture_window(pid: u32, opts: &CaptureOptions) -> Result<CaptureResult> {
        let hwnd = find_browser_hwnd(pid)
            .ok_or_else(|| anyhow::anyhow!("no visible browser window found for pid {pid}"))?;
        let info = read_window_info(pid, hwnd)?;
        if info.minimized {
            bail!(
                "browser window for pid {pid} is minimized; restore it before calling window_screenshot"
            );
        }
        let w = info.client_width;
        let h = info.client_height;
        if w == 0 || h == 0 {
            bail!("browser window client area is empty ({w}x{h}) for pid {pid}");
        }

        let (rgb, method) = unsafe {
            let win_dc_raw = GetDC(hwnd);
            if win_dc_raw.is_null() {
                bail!("GetDC failed for hwnd {}", info.hwnd_hex);
            }
            let win_dc = WindowDcGuard {
                hwnd,
                dc: win_dc_raw,
            };
            let mem_dc_raw = CreateCompatibleDC(win_dc.dc);
            if mem_dc_raw.is_null() {
                bail!("CreateCompatibleDC failed");
            }
            let mem_dc = MemDcGuard(mem_dc_raw);
            let bmp_raw = CreateCompatibleBitmap(win_dc.dc, w as i32, h as i32);
            if bmp_raw.is_null() {
                bail!("CreateCompatibleBitmap failed for {w}x{h}");
            }
            let bmp = BitmapGuard(bmp_raw);
            let old_obj = SelectObject(mem_dc.0, bmp.0 as HGDIOBJ);

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed(); 1],
            };
            let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];

            let read_bits = |dc: HDC, bm: HBITMAP, buf: &mut [u8], bi: &mut BITMAPINFO| -> bool {
                GetDIBits(dc, bm, 0, h, buf.as_mut_ptr() as *mut _, bi, DIB_RGB_COLORS) != 0
            };

            let mut chosen: Option<(Vec<u8>, &'static str)> = None;

            if PrintWindow(hwnd, mem_dc.0, PW_RENDERFULLCONTENT | PW_CLIENTONLY) != 0
                && read_bits(mem_dc.0, bmp.0, &mut bgra, &mut bmi)
            {
                let (rgb, ok) = bgra_to_rgb(&bgra);
                if ok {
                    chosen = Some((rgb, "printwindow_renderfull_client"));
                }
            }

            if chosen.is_none()
                && PrintWindow(hwnd, mem_dc.0, PW_RENDERFULLCONTENT) != 0
                && read_bits(mem_dc.0, bmp.0, &mut bgra, &mut bmi)
            {
                let (rgb, ok) = bgra_to_rgb(&bgra);
                if ok {
                    chosen = Some((rgb, "printwindow_renderfull"));
                }
            }

            if chosen.is_none()
                && BitBlt(mem_dc.0, 0, 0, w as i32, h as i32, win_dc.dc, 0, 0, SRCCOPY) != 0
                && read_bits(mem_dc.0, bmp.0, &mut bgra, &mut bmi)
            {
                let (rgb, ok) = bgra_to_rgb(&bgra);
                if ok {
                    chosen = Some((rgb, "bitblt_client"));
                }
            }

            SelectObject(mem_dc.0, old_obj);
            chosen.ok_or_else(|| {
                anyhow::anyhow!(
                    "failed to capture non-blank pixels from window {} (pid {pid})",
                    info.hwnd_hex
                )
            })?
        };

        finalize_capture(info, rgb, w, h, opts, method)
    }

    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::process::Command;

    fn find_window_id(pid: u32) -> Result<String> {
        let out = Command::new("xdotool")
            .args(["search", "--pid", &pid.to_string(), "--onlyvisible"])
            .output()
            .context("xdotool is required for Linux window capture")?;
        if !out.status.success() {
            bail!("xdotool search failed for pid {pid}");
        }
        let wid = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .last()
            .ok_or_else(|| anyhow::anyhow!("no visible X11 window found for pid {pid}"))?
            .to_string();
        Ok(wid)
    }

    pub fn get_window_info(pid: u32) -> Result<WindowInfo> {
        let wid = find_window_id(pid)?;
        let title = Command::new("xdotool")
            .args(["getwindowname", &wid])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let geom = Command::new("xdotool")
            .args(["getwindowgeometry", "--shell", &wid])
            .output()
            .context("xdotool getwindowgeometry failed")?;
        let text = String::from_utf8_lossy(&geom.stdout);
        let parse_key = |k: &str| -> i32 {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{k}=")))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0)
        };
        let w = parse_key("WIDTH").max(0) as u32;
        let h = parse_key("HEIGHT").max(0) as u32;
        let x = parse_key("X");
        let y = parse_key("Y");
        Ok(WindowInfo {
            pid,
            hwnd_hex: wid,
            title,
            client_width: w,
            client_height: h,
            window_width: w,
            window_height: h,
            screen_x: x,
            screen_y: y,
            dpr: 1.0,
            css_width: w,
            css_height: h,
            minimized: false,
        })
    }

    pub fn capture_window(pid: u32, opts: &CaptureOptions) -> Result<CaptureResult> {
        let info = get_window_info(pid)?;
        let out = Command::new("import")
            .args(["-window", &info.hwnd_hex, "png:-"])
            .output()
            .context("ImageMagick 'import' is required for Linux X11 window_screenshot")?;
        if !out.status.success() || out.stdout.is_empty() {
            bail!(
                "failed to capture X11 window {}: {}",
                info.hwnd_hex,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let decoder = png::Decoder::new(std::io::Cursor::new(&out.stdout));
        let mut reader = decoder.read_info().context("failed to decode PNG from import")?;
        let mut buf = vec![0; reader.output_buffer_size()];
        let img = reader.next_frame(&mut buf).context("failed to read PNG frame")?;
        let rgb = match img.color_type {
            png::ColorType::Rgb => buf[..img.buffer_size()].to_vec(),
            png::ColorType::Rgba => buf[..img.buffer_size()]
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|c| [c[0], c[1], c[2]])
                .collect(),
            other => bail!("unsupported PNG color type from import: {other:?}"),
        };
        finalize_capture(info, rgb, img.width, img.height, opts, "x11_import")
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use super::*;

    pub fn get_window_info(_pid: u32) -> Result<WindowInfo> {
        bail!("window_info is currently supported on Windows and Linux X11")
    }

    pub fn capture_window(_pid: u32, _opts: &CaptureOptions) -> Result<CaptureResult> {
        bail!("window_screenshot is currently supported on Windows and Linux X11")
    }
}

pub fn get_window_info(pid: u32) -> Result<WindowInfo> {
    platform::get_window_info(pid)
}

pub fn capture_window(pid: u32, opts: &CaptureOptions) -> Result<CaptureResult> {
    platform::capture_window(pid, opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_preserves_aspect_ratio_and_skips_smaller() {
        let src = vec![100u8; 400 * 200 * 3];
        let (out, w, h) = downscale_rgb(&src, 400, 200, 200);
        assert_eq!((w, h), (200, 100));
        assert_eq!(out.len(), 200 * 100 * 3);
        assert_eq!(out[0], 100);

        let (same, sw, sh) = downscale_rgb(&src, 400, 200, 800);
        assert_eq!((sw, sh), (400, 200));
        assert_eq!(same.len(), src.len());
    }

    #[test]
    fn draw_css_grid_and_encode_png_roundtrip() {
        let mut rgb = vec![240u8; 320 * 240 * 3];
        draw_css_grid(&mut rgb, 320, 240, 320, 240, 100);
        // Line at x=100 should differ from uniform 240 background.
        let idx = ((50 * 320 + 100) as usize) * 3;
        assert_ne!(&rgb[idx..idx + 3], &[240, 240, 240]);

        let png_bytes = encode_rgb_to_png(&rgb, 320, 240).unwrap();
        assert_eq!(&png_bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

        let decoder = png::Decoder::new(std::io::Cursor::new(&png_bytes));
        let reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().width, 320);
        assert_eq!(reader.info().height, 240);
    }

    #[test]
    fn finalize_capture_returns_valid_base64_and_scale() {
        let info = WindowInfo {
            pid: 99,
            hwnd_hex: "0x1234".into(),
            title: "Test".into(),
            client_width: 1000,
            client_height: 500,
            window_width: 1016,
            window_height: 540,
            screen_x: 0,
            screen_y: 0,
            dpr: 1.25,
            css_width: 800,
            css_height: 400,
            minimized: false,
        };
        let raw = vec![128u8; 1000 * 500 * 3];
        let opts = CaptureOptions {
            max_width: Some(500),
            grid: true,
            grid_step_css: 100,
            save_path: None,
        };
        let res = finalize_capture(info, raw, 1000, 500, &opts, "test").unwrap();
        assert_eq!(res.image_width, 500);
        assert_eq!(res.image_height, 250);
        assert_eq!(res.scale_from_css, 0.625);
        let decoded = BASE64_STD.decode(&res.png_base64).unwrap();
        assert_eq!(&decoded[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }
}
