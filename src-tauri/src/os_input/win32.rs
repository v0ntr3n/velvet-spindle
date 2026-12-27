//! Windows native input driver (`SendInput` relative 250 Hz pointer +
//! `KEYEVENTF_SCANCODE` keyboard with `KEYEVENTF_UNICODE` fallback for unmappable
//! non-ASCII chars + inertial discrete `±120` wheel).
//!
//! CRITICAL INVARIANT: Never uses `MOUSEEVENTF_ABSOLUTE`. Every pointer move is
//! dispatched via relative `MOUSEEVENTF_MOVE` with damped proportional closed-loop
//! `GetCursorPos` drift correction and a >80 px user-interference abort guard.

use super::keyboard::{
    lookup_named_scancode, lookup_scancode, plan_key_chord, plan_press_key, plan_type_text,
    KeyAction, KeySpec,
};
use super::kinematics::{
    click_micro_tremor, click_timing_ms, generate_drag_trajectory, generate_trajectory,
    scroll_schedule, TrajectoryStep, DISCRETE_WHEEL_DELTA as KINEMATICS_WHEEL_DELTA,
    SAMPLE_INTERVAL_MS,
};
use super::{os_input_lock, DriverFuture, InputDriver, MouseButton, WindowTarget};
use anyhow::{anyhow, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX,
};
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, VkKeyScanW, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SetForegroundWindow, ShowWindow, GW_OWNER, SW_RESTORE, WHEEL_DELTA,
};

#[link(name = "user32")]
extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
}

/// Standard Win32 discrete wheel detent (`120`).
pub const DISCRETE_WHEEL_DELTA: i32 = WHEEL_DELTA as i32;

/// Standard Windows 100% scaling baseline DPI (`96`).
pub const BASELINE_DPI: u32 = 96;

/// Default proportional feedback gain for closed-loop `GetCursorPos` drift correction.
pub const DRIFT_PROPORTIONAL_GAIN: f64 = 0.35;

/// Maximum unexpected cursor jump (px) between 4 ms ticks before assuming a human
/// operator grabbed the mouse and aborting cleanly instead of fighting them.
pub const USER_INTERFERENCE_THRESHOLD_PX: f64 = 80.0;

/// Maximum per-tick drift adjustment (pixels per 4 ms tick) to avoid Kalman `prN` spikes.
const MAX_DRIFT_CORR_PER_TICK: i32 = 4;

/// Maximum total per-tick displacement (pixels per 4 ms tick) along each axis.
const MAX_STEP_PER_TICK: i32 = 28;

/// Maximum per-tick displacement (pixels per 4 ms tick) during final micro-settle.
const MAX_SETTLE_STEP: i32 = 5;

static SEED_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_seed() -> u64 {
    let n = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ nanos
}

/// Converts a Win32 DPI value into a scale factor (`dpi / 96.0`), defaulting to `1.0`.
pub fn dpi_to_scale(dpi: u32) -> f64 {
    if dpi == 0 {
        1.0
    } else {
        (dpi as f64) / (BASELINE_DPI as f64)
    }
}

/// Queries per-window DPI via `GetDpiForWindow`, falling back to the monitor/desktop
/// device context (`GetDC` + `GetDeviceCaps(LOGPIXELSX)`) and finally `96` DPI.
fn window_dpi(hwnd: HWND) -> u32 {
    if !hwnd.is_null() {
        // SAFETY: `GetDpiForWindow` returns 0 safely for invalid handles.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi > 0 {
            return dpi;
        }
    }
    // SAFETY: `GetDC(null)` acquires the primary display DC; released below if non-null.
    let hdc = unsafe { GetDC(std::ptr::null_mut()) };
    if !hdc.is_null() {
        // SAFETY: `hdc` is a valid device context obtained from `GetDC`.
        let log_dpi = unsafe { GetDeviceCaps(hdc, LOGPIXELSX as i32) };
        // SAFETY: releases the primary display DC obtained from `GetDC(null)`.
        unsafe { ReleaseDC(std::ptr::null_mut(), hdc) };
        if log_dpi > 0 {
            return log_dpi as u32;
        }
    }
    BASELINE_DPI
}

/// Queries the effective DPI (`GetDpiForWindow` with monitor/desktop DC fallback)
/// for `pid`'s `Chrome_WidgetWin_1` browser window.
pub fn window_dpi_for_pid(pid: u32) -> u32 {
    let hwnd = find_browser_hwnd(pid).unwrap_or(std::ptr::null_mut());
    window_dpi(hwnd)
}

/// Returns the effective DPI scale factor (`>= 1.0`) for `pid`'s browser window.
pub fn window_dpi_scale_for_pid(pid: u32) -> f64 {
    dpi_to_scale(window_dpi_for_pid(pid))
}

/// Resolves the effective DPR from an optional caller-supplied value and a queried Win32 DPI.
pub fn resolve_effective_dpr(requested_dpr: Option<f64>, win_dpi: u32) -> f64 {
    match requested_dpr {
        Some(d) if d.is_finite() && d > 0.0 => d,
        _ => dpi_to_scale(win_dpi),
    }
}

/// Aborts cleanly if the observed OS cursor `(actual_x, actual_y)` jumped more than
/// [`USER_INTERFERENCE_THRESHOLD_PX`] (80 px) away from `(expected_x, expected_y)`
/// between 4 ms trajectory ticks.
pub fn check_user_interference(
    expected_x: i32,
    expected_y: i32,
    actual_x: i32,
    actual_y: i32,
) -> Result<()> {
    let dx = (actual_x - expected_x) as f64;
    let dy = (actual_y - expected_y) as f64;
    let jump = dx.hypot(dy);
    if jump > USER_INTERFERENCE_THRESHOLD_PX {
        return Err(anyhow!(
            "user interference detected: cursor jumped {jump:.1}px (threshold {:.0}px) from expected ({expected_x}, {expected_y}) to ({actual_x}, {actual_y}); aborting trajectory",
            USER_INTERFERENCE_THRESHOLD_PX
        ));
    }
    Ok(())
}

/// Damped proportional closed-loop drift correction for one 4 ms trajectory tick.
///
/// Compares remaining distance `(target - cur)` against `rem_planned` (which
/// includes the current `planned_dx`/`planned_dy`), applies proportional gain
/// `~0.35` distributed over remaining ticks, clamps the correction to
/// `[-4, 4]` px, and bounds total step displacement to `[-28, 28]` px so no
/// single 4 ms tick spikes velocity under Windows pointer acceleration.
#[allow(clippy::too_many_arguments)]
pub fn damped_drift_step(
    planned_dx: i32,
    planned_dy: i32,
    cur_x: i32,
    cur_y: i32,
    target_x: i32,
    target_y: i32,
    rem_planned_x: i32,
    rem_planned_y: i32,
    step_index: usize,
    total_steps: usize,
    gain: f64,
) -> (i32, i32) {
    let rem_steps = total_steps.saturating_sub(step_index).max(1);
    let (corr_x, corr_y) = if total_steps >= 6 && step_index >= total_steps / 3 {
        let drift_x = (target_x - cur_x) - rem_planned_x;
        let drift_y = (target_y - cur_y) - rem_planned_y;
        let divisor = (rem_steps as f64).min(4.0);
        let cx = ((drift_x as f64) * gain / divisor)
            .round()
            .clamp(-(MAX_DRIFT_CORR_PER_TICK as f64), MAX_DRIFT_CORR_PER_TICK as f64)
            as i32;
        let cy = ((drift_y as f64) * gain / divisor)
            .round()
            .clamp(-(MAX_DRIFT_CORR_PER_TICK as f64), MAX_DRIFT_CORR_PER_TICK as f64)
            as i32;
        (cx, cy)
    } else {
        (0, 0)
    };

    let dx = (planned_dx + corr_x).clamp(-MAX_STEP_PER_TICK, MAX_STEP_PER_TICK);
    let dy = (planned_dy + corr_y).clamp(-MAX_STEP_PER_TICK, MAX_STEP_PER_TICK);
    (dx, dy)
}

/// Small damped proportional micro-settle step for residual cursor error `err = target - cur`.
pub fn damped_settle_step(err_x: i32, err_y: i32, gain: f64) -> (i32, i32) {
    if err_x.abs() <= 1 && err_y.abs() <= 1 {
        return (0, 0);
    }
    let step_axis = |err: i32| -> i32 {
        if err.abs() <= 1 {
            return 0;
        }
        let scaled = ((err as f64) * gain).round() as i32;
        let bounded = scaled.clamp(-MAX_SETTLE_STEP, MAX_SETTLE_STEP);
        if bounded == 0 {
            err.signum()
        } else {
            bounded
        }
    };
    (step_axis(err_x), step_axis(err_y))
}

/// Converts a continuous scroll delta into discrete `±120` (`WHEEL_DELTA`) ticks.
///
/// When `invert_sign` is `true` (vertical `MOUSEEVENTF_WHEEL`), positive CSS
/// `deltaY` (scroll down) emits `-120` ticks; when `false` (`MOUSEEVENTF_HWHEEL`),
/// positive CSS `deltaX` (scroll right) emits `+120` ticks.
pub fn discrete_wheel_ticks(delta: f64, invert_sign: bool) -> Vec<i32> {
    const _: () = assert!(DISCRETE_WHEEL_DELTA == KINEMATICS_WHEEL_DELTA);
    scroll_schedule(delta, invert_sign, 0)
        .into_iter()
        .map(|s| s.delta)
        .collect()
}

/// Resolved hardware scancode + extended flag for a Win32 `KEYBDINPUT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedKey {
    pub scancode: u16,
    pub extended: bool,
    pub shift: bool,
}

/// Hardware scancode vs Unicode fallback dispatch plan for a single key event.
///
/// `Scancode` (`KEYEVENTF_SCANCODE`) is ALWAYS used for ASCII and named keys.
/// `Unicode` (`KEYEVENTF_UNICODE`) is used ONLY when `VkKeyScanW` returns `-1`
/// (e.g. Vietnamese diacritics, CJK characters, emoji).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyDispatchMode {
    Scancode { scancode: u16, extended: bool },
    Unicode { utf16_units: Vec<u16> },
}

fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PageUp, PageDown, End, Home, Arrows
            | 0x2D
            | 0x2E // Insert, Delete
            | 0x5B
            | 0x5C // Left/Right Win
            | 0x5D // ContextMenu
            | 0x6F // Numpad Divide
            | 0xA3 // Right Control
            | 0xA5 // Right Alt
    )
}

/// Resolves a [`KeySpec`] to Win32 hardware `(scancode, extended, shift)` via
/// `VkKeyScanW` + `MapVirtualKeyW`, falling back to US-QWERTY Set-1 tables.
pub fn resolve_key_spec(spec: &KeySpec) -> Option<ResolvedKey> {
    match spec {
        KeySpec::Named(name) => {
            let (sc, ext, shift) = lookup_named_scancode(name)?;
            Some(ResolvedKey {
                scancode: sc,
                extended: ext,
                shift,
            })
        }
        KeySpec::Char(ch) => {
            let code_unit = *ch as u32;
            if code_unit <= u16::MAX as u32 {
                // SAFETY: `VkKeyScanW` takes any UTF-16 code unit and returns -1 or VK + shift flags.
                let vk_info = unsafe { VkKeyScanW(code_unit as u16) };
                if vk_info != -1 {
                    let vk = (vk_info as u16) & 0x00FF;
                    let shift = ((vk_info as u16) & 0x0100) != 0;
                    // SAFETY: `MapVirtualKeyW` maps VK to Set-1 scan code on the active layout.
                    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
                    if scan != 0 {
                        return Some(ResolvedKey {
                            scancode: scan,
                            extended: is_extended_vk(vk),
                            shift,
                        });
                    }
                }
            }
            let (sc, ext, shift) = lookup_scancode(spec)?;
            Some(ResolvedKey {
                scancode: sc,
                extended: ext,
                shift,
            })
        }
    }
}

/// Resolves a [`KeySpec`] to either hardware `KEYEVENTF_SCANCODE` or
/// `KEYEVENTF_UNICODE` fallback (strictly ONLY when `VkKeyScanW` returns `-1`
/// for non-ASCII / Vietnamese / CJK / non-BMP characters).
pub fn resolve_key_dispatch(spec: &KeySpec) -> Option<KeyDispatchMode> {
    if let Some(resolved) = resolve_key_spec(spec) {
        if resolved.scancode != 0 {
            return Some(KeyDispatchMode::Scancode {
                scancode: resolved.scancode,
                extended: resolved.extended,
            });
        }
    }
    match spec {
        KeySpec::Char(ch) => {
            let mut buf = [0u16; 2];
            let units = ch.encode_utf16(&mut buf).to_vec();
            if units.is_empty() {
                None
            } else {
                Some(KeyDispatchMode::Unicode { utf16_units: units })
            }
        }
        KeySpec::Named(_) => None,
    }
}

/// Maps CSS viewport `(css_x, css_y)` to screen `(x, y)` given `ClientToScreen(0, 0)`.
pub fn css_to_screen_point(
    client_origin_x: i32,
    client_origin_y: i32,
    target: &WindowTarget,
    css_x: f64,
    css_y: f64,
) -> (i32, i32) {
    let dpr = if target.dpr.is_finite() && target.dpr > 0.0 {
        target.dpr
    } else {
        1.0
    };
    let sx = client_origin_x + (target.viewport_offset_x + css_x * dpr).round() as i32;
    let sy = client_origin_y + (target.viewport_offset_y + css_y * dpr).round() as i32;
    (sx, sy)
}

/// Finds the visible, non-minimized, unowned `Chrome_WidgetWin_1` window for `pid`.
pub fn find_browser_hwnd(pid: u32) -> Option<HWND> {
    if pid == 0 {
        return None;
    }
    struct Search {
        pid: u32,
        found: HWND,
        chrome_class: [u16; 18],
    }

    let mut target_class = [0u16; 18];
    for (i, u) in "Chrome_WidgetWin_1".encode_utf16().take(18).enumerate() {
        target_class[i] = u;
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `Search` on the stack for the duration of `EnumWindows`.
        let search = unsafe { &mut *(lparam as *mut Search) };
        let mut owner_pid = 0u32;
        // SAFETY: `hwnd` is a valid window handle supplied by `EnumWindows`.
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
            let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
            if len != search.chrome_class.len() as i32
                || class_buf[..len as usize] != search.chrome_class[..]
            {
                return 1;
            }
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return 1;
            }
            if (rect.right - rect.left) < 100 || (rect.bottom - rect.top) < 100 {
                return 1;
            }
            search.found = hwnd;
            0
        }
    }

    let mut state = Search {
        pid,
        found: std::ptr::null_mut(),
        chrome_class: target_class,
    };
    // SAFETY: `state` lives for the entire synchronous `EnumWindows` call.
    unsafe {
        EnumWindows(Some(enum_proc), &mut state as *mut Search as LPARAM);
    }
    if state.found.is_null() {
        None
    } else {
        Some(state.found)
    }
}

/// Returns `(client_width, client_height)` for `pid`'s `Chrome_WidgetWin_1` window.
pub fn client_rect_size(pid: u32) -> Result<(i32, i32)> {
    let hwnd = find_browser_hwnd(pid)
        .ok_or_else(|| anyhow!("no visible Chrome_WidgetWin_1 window found for pid {pid}"))?;
    let mut cr = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `hwnd` is a live window handle and `cr` is stack-allocated.
    let ok = unsafe { GetClientRect(hwnd, &mut cr) };
    if ok == 0 {
        return Err(anyhow!("GetClientRect failed for pid {pid}"));
    }
    Ok((cr.right - cr.left, cr.bottom - cr.top))
}

fn focus_hwnd(hwnd: HWND) -> bool {
    // SAFETY: Win32 window activation sequence on a validated `HWND`.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd) != 0 {
            return true;
        }
        let fg = GetForegroundWindow();
        let fg_thread = if !fg.is_null() {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        } else {
            0
        };
        let cur_thread = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != cur_thread {
            AttachThreadInput(cur_thread, fg_thread, 1);
            SetForegroundWindow(hwnd);
            BringWindowToTop(hwnd);
            AttachThreadInput(cur_thread, fg_thread, 0);
        }
        GetForegroundWindow() == hwnd
    }
}

fn get_cursor_pos() -> Result<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `pt` is a valid stack `POINT`.
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return Err(anyhow!("GetCursorPos failed"));
    }
    Ok((pt.x, pt.y))
}

fn client_origin(hwnd: HWND) -> Result<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `pt` is a valid stack `POINT` and `hwnd` is a live window handle.
    if unsafe { ClientToScreen(hwnd, &mut pt) } == 0 {
        return Err(anyhow!("ClientToScreen failed"));
    }
    Ok((pt.x, pt.y))
}

fn send_mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> Result<()> {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: single valid `INPUT` struct of size `size_of::<INPUT>()`.
    let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
    if sent != 1 {
        return Err(anyhow!("SendInput(MOUSE) failed"));
    }
    Ok(())
}

fn send_mouse_move_rel(dx: i32, dy: i32) -> Result<()> {
    if dx == 0 && dy == 0 {
        return Ok(());
    }
    send_mouse_input(dx, dy, 0, MOUSEEVENTF_MOVE)
}

fn send_scan_key(scancode: u16, extended: bool, is_up: bool) -> Result<()> {
    if scancode == 0 {
        return Ok(());
    }
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if is_up {
        flags |= KEYEVENTF_KEYUP;
    }
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: scancode,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: single valid `INPUT` struct of size `size_of::<INPUT>()`.
    let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
    if sent != 1 {
        return Err(anyhow!("SendInput(KEYBOARD_SCANCODE) failed"));
    }
    Ok(())
}

fn send_unicode_key(utf16_units: &[u16], is_up: bool) -> Result<()> {
    let mut flags = KEYEVENTF_UNICODE;
    if is_up {
        flags |= KEYEVENTF_KEYUP;
    }
    for &unit in utf16_units {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // SAFETY: single valid `INPUT` struct of size `size_of::<INPUT>()`.
        let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
        if sent != 1 {
            return Err(anyhow!("SendInput(KEYBOARD_UNICODE) failed"));
        }
    }
    Ok(())
}

fn button_flags(button: MouseButton) -> (u32, u32) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

fn resolve_target_with_dpi(target: &WindowTarget, hwnd: HWND) -> WindowTarget {
    let dpr = resolve_effective_dpr(
        if target.dpr.is_finite() && target.dpr > 0.0 {
            Some(target.dpr)
        } else {
            None
        },
        window_dpi(hwnd),
    );
    WindowTarget::new(target.pid, target.viewport_offset_x, target.viewport_offset_y, dpr)
}

fn resolve_target_screen(target: &WindowTarget, css_x: f64, css_y: f64) -> Result<(HWND, i32, i32)> {
    let hwnd = find_browser_hwnd(target.pid)
        .ok_or_else(|| anyhow!("no visible Chrome_WidgetWin_1 window found for pid {}", target.pid))?;
    let _ = focus_hwnd(hwnd);
    let (ox, oy) = client_origin(hwnd)?;
    let eff_target = resolve_target_with_dpi(target, hwnd);
    let (sx, sy) = css_to_screen_point(ox, oy, &eff_target, css_x, css_y);
    Ok((hwnd, sx, sy))
}

fn wait_until(start: Instant, target_t: Duration) {
    while start.elapsed() < target_t {
        let rem = target_t.saturating_sub(start.elapsed());
        if rem > Duration::from_millis(2) {
            std::thread::sleep(Duration::from_millis(1));
        } else {
            std::hint::spin_loop();
        }
    }
}

fn execute_trajectory_closed_loop_sync(
    steps: &[TrajectoryStep],
    target_x: i32,
    target_y: i32,
) -> Result<()> {
    if steps.is_empty() {
        return Ok(());
    }

    // Suffix sums for remaining planned displacement at step `i`.
    let n = steps.len();
    let mut rem_x = vec![0i32; n];
    let mut rem_y = vec![0i32; n];
    let mut sx = 0i32;
    let mut sy = 0i32;
    for i in (0..n).rev() {
        sx += steps[i].dx;
        sy += steps[i].dy;
        rem_x[i] = sx;
        rem_y[i] = sy;
    }

    let (mut prev_cx, mut prev_cy) = get_cursor_pos()?;
    let mut last_dx = 0i32;
    let mut last_dy = 0i32;
    let start = Instant::now();

    for (i, step) in steps.iter().enumerate() {
        let (cx, cy) = get_cursor_pos()?;
        if i > 0 {
            check_user_interference(prev_cx + last_dx, prev_cy + last_dy, cx, cy)?;
        }
        let (dx, dy) = damped_drift_step(
            step.dx,
            step.dy,
            cx,
            cy,
            target_x,
            target_y,
            rem_x[i],
            rem_y[i],
            i,
            n,
            DRIFT_PROPORTIONAL_GAIN,
        );
        send_mouse_move_rel(dx, dy)?;
        prev_cx = cx;
        prev_cy = cy;
        last_dx = dx;
        last_dy = dy;

        let next_ms = ((i + 1) as u64) * SAMPLE_INTERVAL_MS;
        wait_until(start, Duration::from_millis(next_ms));
    }

    Ok(())
}

/// Performs damped micro-settle steps (<= 5px per 4ms tick, with user-interference
/// protection) followed by a realistic hover dwell before clicking or dragging.
fn hover_settle_sync(target_x: i32, target_y: i32, pre_dwell_ms: u64) -> Result<()> {
    let (mut prev_cx, mut prev_cy) = get_cursor_pos()?;
    let mut last_dx = 0i32;
    let mut last_dy = 0i32;

    for tick in 0..10 {
        let (cx, cy) = get_cursor_pos()?;
        if tick > 0 {
            check_user_interference(prev_cx + last_dx, prev_cy + last_dy, cx, cy)?;
        }
        let (mx, my) = damped_settle_step(target_x - cx, target_y - cy, DRIFT_PROPORTIONAL_GAIN);
        if mx == 0 && my == 0 {
            break;
        }
        send_mouse_move_rel(mx, my)?;
        prev_cx = cx;
        prev_cy = cy;
        last_dx = mx;
        last_dy = my;
        std::thread::sleep(Duration::from_millis(SAMPLE_INTERVAL_MS));
    }

    if pre_dwell_ms > 0 {
        std::thread::sleep(Duration::from_millis(pre_dwell_ms));
    }
    Ok(())
}

fn move_closed_loop_sync(target_x: i32, target_y: i32, target_width: Option<f64>) -> Result<()> {
    let (cur_x, cur_y) = get_cursor_pos()?;
    let width = target_width.unwrap_or(64.0);
    let steps = generate_trajectory(
        cur_x as f64,
        cur_y as f64,
        target_x as f64,
        target_y as f64,
        width,
        next_seed(),
    );
    execute_trajectory_closed_loop_sync(&steps, target_x, target_y)?;
    hover_settle_sync(target_x, target_y, 0)
}

fn drag_closed_loop_sync(target_x: i32, target_y: i32, target_width: Option<f64>) -> Result<()> {
    let (cur_x, cur_y) = get_cursor_pos()?;
    let width = target_width.unwrap_or(64.0);
    let steps = generate_drag_trajectory(
        cur_x as f64,
        cur_y as f64,
        target_x as f64,
        target_y as f64,
        width,
        next_seed(),
    );
    execute_trajectory_closed_loop_sync(&steps, target_x, target_y)?;
    hover_settle_sync(target_x, target_y, 0)
}

fn dispatch_key_actions_sync(actions: Vec<KeyAction>) -> Result<()> {
    for action in actions {
        if action.delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(action.delay_ms));
        }
        if action.scancode != 0 {
            send_scan_key(action.scancode, action.extended, action.is_up)?;
        } else if let Some(mode) = resolve_key_dispatch(&action.key) {
            match mode {
                KeyDispatchMode::Scancode { scancode, extended } => {
                    send_scan_key(scancode, extended, action.is_up)?;
                }
                KeyDispatchMode::Unicode { utf16_units } => {
                    send_unicode_key(&utf16_units, action.is_up)?;
                }
            }
        }
    }
    Ok(())
}

/// Native Win32 `InputDriver` implementation using `SendInput`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32InputDriver;

impl Win32InputDriver {
    pub fn new() -> Self {
        Self
    }

    fn execute_drag(
        target: WindowTarget,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        button: MouseButton,
        target_width: Option<f64>,
    ) -> Result<()> {
        let hwnd = find_browser_hwnd(target.pid).ok_or_else(|| {
            anyhow!(
                "no visible Chrome_WidgetWin_1 window found for pid {}",
                target.pid
            )
        })?;
        let _ = focus_hwnd(hwnd);
        let (ox, oy) = client_origin(hwnd)?;
        let eff_target = resolve_target_with_dpi(&target, hwnd);
        let (sx0, sy0) = css_to_screen_point(ox, oy, &eff_target, x0, y0);
        let (sx1, sy1) = css_to_screen_point(ox, oy, &eff_target, x1, y1);

        let seed = next_seed();
        let (pre_dwell_ms, _, _) = click_timing_ms(seed, 1);

        // Move ballistically to drag start and settle.
        let (cur_x, cur_y) = get_cursor_pos()?;
        let approach = generate_trajectory(
            cur_x as f64,
            cur_y as f64,
            sx0 as f64,
            sy0 as f64,
            target_width.unwrap_or(64.0),
            next_seed(),
        );
        execute_trajectory_closed_loop_sync(&approach, sx0, sy0)?;
        hover_settle_sync(sx0, sy0, pre_dwell_ms)?;

        let (down_flag, up_flag) = button_flags(button);
        send_mouse_input(0, 0, 0, down_flag)?;
        let press_settle_ms = 36 + (next_seed() % 28);
        std::thread::sleep(Duration::from_millis(press_settle_ms));

        let drag_res = drag_closed_loop_sync(sx1, sy1, target_width);
        let release_settle_ms = 26 + (next_seed() % 28);
        std::thread::sleep(Duration::from_millis(release_settle_ms));
        // Always release the button even if user interference aborted the drag.
        let up_res = send_mouse_input(0, 0, 0, up_flag);
        drag_res?;
        up_res
    }
}

impl InputDriver for Win32InputDriver {
    fn move_to<'a>(
        &'a self,
        target: WindowTarget,
        x: f64,
        y: f64,
        target_width: Option<f64>,
    ) -> DriverFuture<'a> {
        Box::pin(async move {
            let _guard = os_input_lock().lock().await;
            tokio::task::spawn_blocking(move || {
                let (_hwnd, sx, sy) = resolve_target_screen(&target, x, y)?;
                move_closed_loop_sync(sx, sy, target_width)
            })
            .await
            .map_err(|e| anyhow!("win32 move_to task failed: {e}"))?
        })
    }

    fn click<'a>(
        &'a self,
        target: WindowTarget,
        x: f64,
        y: f64,
        button: MouseButton,
        clicks: u32,
        target_width: Option<f64>,
    ) -> DriverFuture<'a> {
        Box::pin(async move {
            let _guard = os_input_lock().lock().await;
            tokio::task::spawn_blocking(move || {
                let (_hwnd, sx, sy) = resolve_target_screen(&target, x, y)?;
                let count = clicks.clamp(1, 3);
                let seed = next_seed();
                let (pre_dwell_ms, base_hold_ms, gaps) = click_timing_ms(seed, count);

                let (cur_x, cur_y) = get_cursor_pos()?;
                let steps = generate_trajectory(
                    cur_x as f64,
                    cur_y as f64,
                    sx as f64,
                    sy as f64,
                    target_width.unwrap_or(64.0),
                    next_seed(),
                );
                execute_trajectory_closed_loop_sync(&steps, sx, sy)?;
                hover_settle_sync(sx, sy, pre_dwell_ms)?;

                let (down_flag, up_flag) = button_flags(button);
                for c in 0..count {
                    if c > 0 {
                        let (tx, ty) = click_micro_tremor(next_seed());
                        send_mouse_move_rel(tx, ty)?;
                    }
                    send_mouse_input(0, 0, 0, down_flag)?;
                    let hold = if c == 0 {
                        base_hold_ms
                    } else {
                        let jitter = (next_seed() % 17) as i64 - 8;
                        (base_hold_ms as i64 + jitter).clamp(48, 118) as u64
                    };
                    std::thread::sleep(Duration::from_millis(hold));
                    send_mouse_input(0, 0, 0, up_flag)?;
                    if let Some(&gap) = gaps.get(c as usize) {
                        std::thread::sleep(Duration::from_millis(gap));
                    }
                }
                Ok(())
            })
            .await
            .map_err(|e| anyhow!("win32 click task failed: {e}"))?
        })
    }

    fn drag<'a>(
        &'a self,
        target: WindowTarget,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        button: MouseButton,
        target_width: Option<f64>,
    ) -> DriverFuture<'a> {
        Box::pin(async move {
            let _guard = os_input_lock().lock().await;
            tokio::task::spawn_blocking(move || {
                Self::execute_drag(target, x0, y0, x1, y1, button, target_width)
            })
            .await
            .map_err(|e| anyhow!("win32 drag task failed: {e}"))?
        })
    }

    fn drag_to<'a>(
        &'a self,
        target: WindowTarget,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        button: MouseButton,
    ) -> DriverFuture<'a> {
        self.drag(target, from_x, from_y, to_x, to_y, button, None)
    }

    fn wheel<'a>(
        &'a self,
        target: WindowTarget,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    ) -> DriverFuture<'a> {
        Box::pin(async move {
            let _guard = os_input_lock().lock().await;
            tokio::task::spawn_blocking(move || {
                let (_hwnd, sx, sy) = resolve_target_screen(&target, x, y)?;
                move_closed_loop_sync(sx, sy, None)?;
                let y_steps = scroll_schedule(delta_y, true, next_seed());
                for (idx, step) in y_steps.iter().enumerate() {
                    send_mouse_input(0, 0, step.delta as u32, MOUSEEVENTF_WHEEL)?;
                    if idx + 1 < y_steps.len() {
                        std::thread::sleep(Duration::from_millis(step.delay_ms));
                    }
                }
                let x_steps = scroll_schedule(delta_x, false, next_seed());
                for (idx, step) in x_steps.iter().enumerate() {
                    send_mouse_input(0, 0, step.delta as u32, MOUSEEVENTF_HWHEEL)?;
                    if idx + 1 < x_steps.len() {
                        std::thread::sleep(Duration::from_millis(step.delay_ms));
                    }
                }
                Ok(())
            })
            .await
            .map_err(|e| anyhow!("win32 wheel task failed: {e}"))?
        })
    }

    fn type_text<'a>(&'a self, target: WindowTarget, text: &'a str) -> DriverFuture<'a> {
        let owned = text.to_string();
        Box::pin(async move {
            if owned.is_empty() {
                return Ok(());
            }
            let _guard = os_input_lock().lock().await;
            tokio::task::spawn_blocking(move || {
                let hwnd = find_browser_hwnd(target.pid).ok_or_else(|| {
                    anyhow!(
                        "no visible Chrome_WidgetWin_1 window found for pid {}",
                        target.pid
                    )
                })?;
                let _ = focus_hwnd(hwnd);
                let actions = plan_type_text(&owned, next_seed());
                dispatch_key_actions_sync(actions)
            })
            .await
            .map_err(|e| anyhow!("win32 type_text task failed: {e}"))?
        })
    }

    fn press_key<'a>(
        &'a self,
        target: WindowTarget,
        key: &'a str,
        modifiers: &'a [String],
    ) -> DriverFuture<'a> {
        let key_owned = key.to_string();
        let mods_owned = modifiers.to_vec();
        Box::pin(async move {
            let _guard = os_input_lock().lock().await;
            tokio::task::spawn_blocking(move || {
                let hwnd = find_browser_hwnd(target.pid).ok_or_else(|| {
                    anyhow!(
                        "no visible Chrome_WidgetWin_1 window found for pid {}",
                        target.pid
                    )
                })?;
                let _ = focus_hwnd(hwnd);
                let actions = plan_press_key(&key_owned, &mods_owned, next_seed());
                dispatch_key_actions_sync(actions)
            })
            .await
            .map_err(|e| anyhow!("win32 press_key task failed: {e}"))?
        })
    }

    fn press_key_chord<'a>(
        &'a self,
        target: WindowTarget,
        key: &'a str,
        modifiers: &'a [String],
    ) -> DriverFuture<'a> {
        if modifiers.is_empty() {
            return self.press_key(target, key, &[]);
        }
        let key_owned = key.to_string();
        let mods_owned = modifiers.to_vec();
        Box::pin(async move {
            let _guard = os_input_lock().lock().await;
            tokio::task::spawn_blocking(move || {
                let hwnd = find_browser_hwnd(target.pid).ok_or_else(|| {
                    anyhow!(
                        "no visible Chrome_WidgetWin_1 window found for pid {}",
                        target.pid
                    )
                })?;
                let _ = focus_hwnd(hwnd);
                let actions = plan_key_chord(&key_owned, &mods_owned, next_seed());
                dispatch_key_actions_sync(actions)
            })
            .await
            .map_err(|e| anyhow!("win32 press_key_chord task failed: {e}"))?
        })
    }

    fn reset<'a>(&'a self, _target: WindowTarget) -> DriverFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discrete_wheel_ticks_emit_exact_120_detents() {
        assert!(discrete_wheel_ticks(0.0, true).is_empty());
        assert!(discrete_wheel_ticks(0.5, true).is_empty());
        assert_eq!(discrete_wheel_ticks(240.0, true), vec![-120, -120]);
        assert_eq!(discrete_wheel_ticks(-240.0, true), vec![120, 120]);
        assert_eq!(discrete_wheel_ticks(40.0, true), vec![-120]);
        assert_eq!(discrete_wheel_ticks(120.0, false), vec![120]);
        assert_eq!(discrete_wheel_ticks(-120.0, false), vec![-120]);
    }

    #[test]
    fn resolve_key_spec_maps_chars_and_extended_keys() {
        let a = resolve_key_spec(&KeySpec::Char('a')).expect("char a");
        assert_ne!(a.scancode, 0);
        assert!(!a.extended);
        assert!(!a.shift);

        let upper_a = resolve_key_spec(&KeySpec::Char('A')).expect("char A");
        assert_eq!(upper_a.scancode, a.scancode);
        assert!(upper_a.shift);

        let enter = resolve_key_spec(&KeySpec::Named("Enter".into())).expect("Enter");
        assert_eq!(enter.scancode, 0x1C);
        assert!(!enter.extended);

        let down = resolve_key_spec(&KeySpec::Named("ArrowDown".into())).expect("ArrowDown");
        assert_eq!(down.scancode, 0x50);
        assert!(down.extended);

        let del = resolve_key_spec(&KeySpec::Named("Delete".into())).expect("Delete");
        assert_eq!(del.scancode, 0x53);
        assert!(del.extended);

        let ctrl = resolve_key_spec(&KeySpec::Named("Control".into())).expect("Control");
        assert_eq!(ctrl.scancode, 0x1D);
        assert!(!ctrl.extended);
    }

    #[test]
    fn resolve_key_dispatch_uses_scancode_for_ascii_and_unicode_fallback_for_non_ascii() {
        for ch in ['a', 'Z', '0', '!', '/', ' '] {
            assert!(
                matches!(
                    resolve_key_dispatch(&KeySpec::Char(ch)),
                    Some(KeyDispatchMode::Scancode { scancode, .. }) if scancode != 0
                ),
                "expected hardware scancode for ASCII '{ch}'"
            );
        }
        assert!(matches!(
            resolve_key_dispatch(&KeySpec::Named("Enter".into())),
            Some(KeyDispatchMode::Scancode { scancode: 0x1C, extended: false })
        ));

        // Vietnamese, CJK, and non-BMP emoji fall back to KEYEVENTF_UNICODE UTF-16 units.
        assert_eq!(
            resolve_key_dispatch(&KeySpec::Char('ệ')),
            Some(KeyDispatchMode::Unicode {
                utf16_units: vec![0x1EC7]
            })
        );
        assert_eq!(
            resolve_key_dispatch(&KeySpec::Char('中')),
            Some(KeyDispatchMode::Unicode {
                utf16_units: vec![0x4E2D]
            })
        );
        assert_eq!(
            resolve_key_dispatch(&KeySpec::Char('🚀')),
            Some(KeyDispatchMode::Unicode {
                utf16_units: vec![0xD83D, 0xDE80]
            })
        );
    }

    #[test]
    fn dpi_helpers_convert_standard_scales_and_fallbacks() {
        assert!((dpi_to_scale(0) - 1.0).abs() < 1e-9);
        assert!((dpi_to_scale(96) - 1.0).abs() < 1e-9);
        assert!((dpi_to_scale(120) - 1.25).abs() < 1e-9);
        assert!((dpi_to_scale(144) - 1.5).abs() < 1e-9);
        assert!((dpi_to_scale(192) - 2.0).abs() < 1e-9);

        assert!((resolve_effective_dpr(Some(1.75), 144) - 1.75).abs() < 1e-9);
        assert!((resolve_effective_dpr(None, 144) - 1.5).abs() < 1e-9);
        assert!((resolve_effective_dpr(Some(0.0), 120) - 1.25).abs() < 1e-9);
        assert!((resolve_effective_dpr(Some(f64::NAN), 192) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn user_interference_guard_triggers_strictly_above_80px() {
        assert!(check_user_interference(100, 100, 100, 100).is_ok());
        assert!(check_user_interference(100, 100, 180, 100).is_ok());
        assert!(check_user_interference(100, 100, 156, 156).is_ok()); // ~79.2px

        let err_axis = check_user_interference(100, 100, 181, 100).unwrap_err();
        assert!(err_axis.to_string().contains("user interference"));

        let err_diag = check_user_interference(100, 100, 160, 160).unwrap_err(); // ~84.85px
        assert!(err_diag.to_string().contains("user interference"));
    }

    #[test]
    fn damped_drift_step_bounds_large_overshoot_without_kalman_spikes() {
        let (dx, dy) = damped_drift_step(6, -4, 100, 100, 150, 80, 50, -20, 10, 20, 0.35);
        assert_eq!((dx, dy), (6, -4));

        let (dx, dy) = damped_drift_step(5, 3, 220, 100, 150, 80, 50, -20, 12, 20, 0.35);
        assert!((dx - 5).abs() <= MAX_DRIFT_CORR_PER_TICK, "dx={dx}");
        assert!((dy - 3).abs() <= MAX_DRIFT_CORR_PER_TICK, "dy={dy}");
        assert!(dx.abs() <= MAX_STEP_PER_TICK && dy.abs() <= MAX_STEP_PER_TICK);
    }

    #[test]
    fn damped_settle_step_converges_smoothly_within_1px() {
        let mut cur_x = 0;
        let mut cur_y = 0;
        let target_x = 24;
        let target_y = -19;
        for _ in 0..20 {
            let (mx, my) = damped_settle_step(target_x - cur_x, target_y - cur_y, 0.35);
            assert!(mx.abs() <= MAX_SETTLE_STEP && my.abs() <= MAX_SETTLE_STEP);
            if mx == 0 && my == 0 {
                break;
            }
            cur_x += mx;
            cur_y += my;
        }
        assert!((target_x - cur_x).abs() <= 1);
        assert!((target_y - cur_y).abs() <= 1);
    }

    #[test]
    fn css_to_screen_point_applies_offset_and_dpr() {
        let t = WindowTarget::new(1234, 8.0, 87.0, 1.5);
        assert_eq!(css_to_screen_point(100, 50, &t, 200.0, 100.0), (408, 287));
    }
}
