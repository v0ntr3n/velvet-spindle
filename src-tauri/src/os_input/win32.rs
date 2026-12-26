//! Windows native input driver (`SendInput` relative 250 Hz pointer +
//! `KEYEVENTF_SCANCODE` keyboard + discrete `±120` wheel).
//!
//! CRITICAL INVARIANT: Never uses `MOUSEEVENTF_ABSOLUTE`. Every pointer move is
//! dispatched via relative `MOUSEEVENTF_MOVE` with damped proportional closed-loop
//! `GetCursorPos` drift correction to prevent Kalman `prN` velocity spikes.

use super::keyboard::{
    lookup_named_scancode, lookup_scancode, plan_press_key, plan_type_text, KeyAction, KeySpec,
};
use super::kinematics::{generate_trajectory, SAMPLE_INTERVAL_MS};
use super::{os_input_lock, DriverFuture, InputDriver, MouseButton, WindowTarget};
use anyhow::{anyhow, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, VkKeyScanW, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClassNameW, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SetForegroundWindow, ShowWindow, GW_OWNER, SW_RESTORE, WHEEL_DELTA,
};

/// Standard Win32 discrete wheel detent (`120`).
pub const DISCRETE_WHEEL_DELTA: i32 = WHEEL_DELTA as i32;

/// Default proportional feedback gain for closed-loop `GetCursorPos` drift correction.
pub const DRIFT_PROPORTIONAL_GAIN: f64 = 0.35;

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
    if !delta.is_finite() || delta.abs() < 1.0 {
        return Vec::new();
    }
    let count = ((delta.abs() / DISCRETE_WHEEL_DELTA as f64).round() as usize)
        .max(1)
        .min(200);
    let raw_sign = if delta > 0.0 { 1 } else { -1 };
    let tick_val = DISCRETE_WHEEL_DELTA * if invert_sign { -raw_sign } else { raw_sign };
    vec![tick_val; count]
}

/// Resolved hardware scancode + extended flag for a Win32 `KEYBDINPUT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedKey {
    pub scancode: u16,
    pub extended: bool,
    pub shift: bool,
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
    // NEVER MOUSEEVENTF_ABSOLUTE.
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
        return Err(anyhow!("SendInput(KEYBOARD) failed"));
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

fn resolve_target_screen(target: &WindowTarget, css_x: f64, css_y: f64) -> Result<(HWND, i32, i32)> {
    let hwnd = find_browser_hwnd(target.pid)
        .ok_or_else(|| anyhow!("no visible Chrome_WidgetWin_1 window found for pid {}", target.pid))?;
    let _ = focus_hwnd(hwnd);
    let (ox, oy) = client_origin(hwnd)?;
    let (sx, sy) = css_to_screen_point(ox, oy, target, css_x, css_y);
    Ok((hwnd, sx, sy))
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

    let start = Instant::now();
    for (i, step) in steps.iter().enumerate() {
        let (cx, cy) = get_cursor_pos()?;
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

        let next_ms = ((i + 1) as u64) * SAMPLE_INTERVAL_MS;
        let target_t = Duration::from_millis(next_ms);
        while start.elapsed() < target_t {
            let rem = target_t.saturating_sub(start.elapsed());
            if rem > Duration::from_millis(2) {
                std::thread::sleep(Duration::from_millis(1));
            } else {
                std::hint::spin_loop();
            }
        }
    }

    // Small damped final settle steps (<= 5px per 4ms tick) if Windows pointer
    // acceleration left residual error > 1px.
    for _ in 0..10 {
        let (cx, cy) = get_cursor_pos()?;
        let (mx, my) = damped_settle_step(target_x - cx, target_y - cy, DRIFT_PROPORTIONAL_GAIN);
        if mx == 0 && my == 0 {
            break;
        }
        send_mouse_move_rel(mx, my)?;
        std::thread::sleep(Duration::from_millis(SAMPLE_INTERVAL_MS));
    }

    Ok(())
}

fn dispatch_key_actions_sync(actions: Vec<KeyAction>) -> Result<()> {
    for action in actions {
        if action.delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(action.delay_ms));
        }
        let (sc, ext) = if action.scancode != 0 {
            (action.scancode, action.extended)
        } else if let Some(resolved) = resolve_key_spec(&action.key) {
            (resolved.scancode, resolved.extended)
        } else {
            continue;
        };
        send_scan_key(sc, ext, action.is_up)?;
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
                move_closed_loop_sync(sx, sy, target_width)?;
                let (down_flag, up_flag) = button_flags(button);
                let count = clicks.clamp(1, 3);
                for c in 0..count {
                    send_mouse_input(0, 0, 0, down_flag)?;
                    let hold = 54 + ((next_seed() % 22) as u64);
                    std::thread::sleep(Duration::from_millis(hold));
                    send_mouse_input(0, 0, 0, up_flag)?;
                    if c + 1 < count {
                        let gap = 68 + ((next_seed() % 28) as u64);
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
                let hwnd = find_browser_hwnd(target.pid).ok_or_else(|| {
                    anyhow!("no visible Chrome_WidgetWin_1 window found for pid {}", target.pid)
                })?;
                let _ = focus_hwnd(hwnd);
                let (ox, oy) = client_origin(hwnd)?;
                let (sx0, sy0) = css_to_screen_point(ox, oy, &target, x0, y0);
                let (sx1, sy1) = css_to_screen_point(ox, oy, &target, x1, y1);
                move_closed_loop_sync(sx0, sy0, target_width)?;
                let (down_flag, up_flag) = button_flags(button);
                send_mouse_input(0, 0, 0, down_flag)?;
                std::thread::sleep(Duration::from_millis(45));
                let res = move_closed_loop_sync(sx1, sy1, target_width);
                std::thread::sleep(Duration::from_millis(35));
                let up_res = send_mouse_input(0, 0, 0, up_flag);
                res?;
                up_res
            })
            .await
            .map_err(|e| anyhow!("win32 drag task failed: {e}"))?
        })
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
                let y_ticks = discrete_wheel_ticks(delta_y, true);
                for tick in y_ticks {
                    send_mouse_input(0, 0, tick as u32, MOUSEEVENTF_WHEEL)?;
                    std::thread::sleep(Duration::from_millis(38));
                }
                let x_ticks = discrete_wheel_ticks(delta_x, false);
                for tick in x_ticks {
                    send_mouse_input(0, 0, tick as u32, MOUSEEVENTF_HWHEEL)?;
                    std::thread::sleep(Duration::from_millis(38));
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
                    anyhow!("no visible Chrome_WidgetWin_1 window found for pid {}", target.pid)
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
                    anyhow!("no visible Chrome_WidgetWin_1 window found for pid {}", target.pid)
                })?;
                let _ = focus_hwnd(hwnd);
                let actions = plan_press_key(&key_owned, &mods_owned, next_seed());
                dispatch_key_actions_sync(actions)
            })
            .await
            .map_err(|e| anyhow!("win32 press_key task failed: {e}"))?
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
    fn damped_drift_step_bounds_large_overshoot_without_kalman_spikes() {
        // Zero drift passes planned step straight through.
        let (dx, dy) = damped_drift_step(6, -4, 100, 100, 150, 80, 50, -20, 10, 20, 0.35);
        assert_eq!((dx, dy), (6, -4));

        // Large 120px overshoot is damped to a bounded <= 4px adjustment (never a spike!).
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
