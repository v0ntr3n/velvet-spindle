//! Linux native input driver and pure-Rust EV_KEY / uinput / ydotool / xdotool planners.
//!
//! Uses the exact same 250 Hz Sigma-Lognormal kinematics and Dhakal keyboard timing
//! as the Win32 backend. At runtime on Linux, prefers `/dev/uinput` relative
//! `EV_REL`/`EV_KEY`/`REL_WHEEL` events when writable, falling back cleanly to
//! `ydotool` (Wayland/X11) or `xdotool` (X11 XTest) with zero extra C build dependencies.
//!
//! Pure-Rust scancode tables, binary event encoders, and command planners are compiled
//! on all platforms under `#[cfg(any(target_os = "linux", test))]` so they are continuously
//! unit-tested on Windows and macOS too.

use super::keyboard::{lookup_named_scancode, KeyAction, KeySpec};
use super::kinematics::DISCRETE_WHEEL_DELTA;
use super::MouseButton;

// Linux `input-event-codes.h` constants.
pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;

pub const SYN_REPORT: u16 = 0x00;

pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;

// Linux `EV_KEY` codes for extended/special keys (differ from PS/2 Set-1 extended codes).
pub const KEY_KPENTER: u16 = 96;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_HOME: u16 = 102;
pub const KEY_UP: u16 = 103;
pub const KEY_PAGEUP: u16 = 104;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_END: u16 = 107;
pub const KEY_DOWN: u16 = 108;
pub const KEY_PAGEDOWN: u16 = 109;
pub const KEY_INSERT: u16 = 110;
pub const KEY_DELETE: u16 = 111;
pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;
pub const KEY_COMPOSE: u16 = 127;

/// Available Linux native input backend priority order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxBackend {
    /// Direct `/dev/uinput` virtual input device (`EV_REL`/`EV_KEY`/`REL_WHEEL`).
    Uinput,
    /// `ydotool` daemon client (Wayland & X11).
    Ydotool,
    /// `xdotool` (X11 XTest).
    Xdotool,
}

impl LinuxBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Uinput => "uinput",
            Self::Ydotool => "ydotool",
            Self::Xdotool => "xdotool",
        }
    }
}

/// Selects the highest-priority Linux backend from probed environment capabilities:
/// `/dev/uinput` (writable) > `ydotool` > `xdotool`.
pub fn select_backend(
    uinput_writable: bool,
    has_ydotool: bool,
    has_xdotool: bool,
) -> Option<LinuxBackend> {
    if uinput_writable {
        Some(LinuxBackend::Uinput)
    } else if has_ydotool {
        Some(LinuxBackend::Ydotool)
    } else if has_xdotool {
        Some(LinuxBackend::Xdotool)
    } else {
        None
    }
}

/// Platform-independent representation of a Linux `struct input_event` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxInputEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl LinuxInputEvent {
    pub const fn new(kind: u16, code: u16, value: i32) -> Self {
        Self { kind, code, value }
    }

    pub const fn syn_report() -> Self {
        Self {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        }
    }
}

/// Encodes a [`LinuxInputEvent`] into the 24-byte 64-bit little-endian Linux
/// `struct input_event` wire format (`tv_sec: i64 = 0`, `tv_usec: i64 = 0`,
/// `type: u16`, `code: u16`, `value: i32`).
pub fn encode_uinput_event_bytes_64(ev: LinuxInputEvent) -> [u8; 24] {
    let mut buf = [0u8; 24];
    buf[16..18].copy_from_slice(&ev.kind.to_le_bytes());
    buf[18..20].copy_from_slice(&ev.code.to_le_bytes());
    buf[20..24].copy_from_slice(&ev.value.to_le_bytes());
    buf
}

/// Translates a PS/2 Set-1 `(scancode, extended)` pair into a Linux `EV_KEY` code.
pub fn set1_to_linux_keycode(scancode: u16, extended: bool) -> Option<u16> {
    if scancode == 0 {
        return None;
    }
    if !extended {
        // Non-extended Set-1 codes `0x01..=0x58` map 1:1 to Linux `KEY_*` constants.
        match scancode {
            0x01..=0x58 => Some(scancode),
            _ => None,
        }
    } else {
        match scancode {
            0x1C => Some(KEY_KPENTER),
            0x1D => Some(KEY_RIGHTCTRL),
            0x38 => Some(KEY_RIGHTALT),
            0x47 => Some(KEY_HOME),
            0x48 => Some(KEY_UP),
            0x49 => Some(KEY_PAGEUP),
            0x4B => Some(KEY_LEFT),
            0x4D => Some(KEY_RIGHT),
            0x4F => Some(KEY_END),
            0x50 => Some(KEY_DOWN),
            0x51 => Some(KEY_PAGEDOWN),
            0x52 => Some(KEY_INSERT),
            0x53 => Some(KEY_DELETE),
            0x5B => Some(KEY_LEFTMETA),
            0x5C => Some(KEY_RIGHTMETA),
            0x5D => Some(KEY_COMPOSE),
            _ => None,
        }
    }
}

/// Looks up the Linux `(EV_KEY code, needs_shift)` for a single character.
pub fn lookup_linux_char_keycode(ch: char) -> Option<(u16, bool)> {
    let (sc, ext, shift) = super::keyboard::lookup_char_scancode(ch)?;
    let linux_code = set1_to_linux_keycode(sc, ext)?;
    Some((linux_code, shift))
}

/// Looks up the Linux `(EV_KEY code, needs_shift)` for a DOM/WebDriver key name.
pub fn lookup_linux_named_keycode(name: &str) -> Option<(u16, bool)> {
    let (sc, ext, shift) = lookup_named_scancode(name)?;
    let linux_code = set1_to_linux_keycode(sc, ext)?;
    Some((linux_code, shift))
}

/// Looks up the Linux `(EV_KEY code, needs_shift)` for a [`KeySpec`].
pub fn lookup_linux_keycode(spec: &KeySpec) -> Option<(u16, bool)> {
    match spec {
        KeySpec::Char(ch) => lookup_linux_char_keycode(*ch),
        KeySpec::Named(name) => lookup_linux_named_keycode(name),
    }
}

/// Maps a [`MouseButton`] to its Linux `BTN_*` code.
pub const fn linux_button_code(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => BTN_LEFT,
        MouseButton::Right => BTN_RIGHT,
        MouseButton::Middle => BTN_MIDDLE,
    }
}

/// Plans relative `EV_REL` + `SYN_REPORT` uinput events for a single pointer delta.
pub fn plan_uinput_rel_move(dx: i32, dy: i32) -> Vec<LinuxInputEvent> {
    if dx == 0 && dy == 0 {
        return Vec::new();
    }
    let mut evs = Vec::with_capacity(3);
    if dx != 0 {
        evs.push(LinuxInputEvent::new(EV_REL, REL_X, dx));
    }
    if dy != 0 {
        evs.push(LinuxInputEvent::new(EV_REL, REL_Y, dy));
    }
    evs.push(LinuxInputEvent::syn_report());
    evs
}

/// Plans `EV_KEY` + `SYN_REPORT` uinput events for a mouse button press or release.
pub fn plan_uinput_button(button: MouseButton, is_down: bool) -> Vec<LinuxInputEvent> {
    vec![
        LinuxInputEvent::new(EV_KEY, linux_button_code(button), i32::from(is_down)),
        LinuxInputEvent::syn_report(),
    ]
}

/// Plans `EV_REL` (`REL_WHEEL` or `REL_HWHEEL`) + `SYN_REPORT` for one discrete `±120` tick.
pub fn plan_uinput_wheel(delta: i32, horizontal: bool) -> Vec<LinuxInputEvent> {
    if delta == 0 {
        return Vec::new();
    }
    let detents = {
        let q = delta / DISCRETE_WHEEL_DELTA;
        if q == 0 {
            delta.signum()
        } else {
            q
        }
    };
    let axis = if horizontal { REL_HWHEEL } else { REL_WHEEL };
    vec![
        LinuxInputEvent::new(EV_REL, axis, detents),
        LinuxInputEvent::syn_report(),
    ]
}

/// Plans `EV_KEY` + `SYN_REPORT` for a scheduled [`KeyAction`].
pub fn plan_uinput_key_action(action: &KeyAction) -> Option<Vec<LinuxInputEvent>> {
    let code = if action.scancode != 0 {
        set1_to_linux_keycode(action.scancode, action.extended)
    } else {
        lookup_linux_keycode(&action.key).map(|(c, _)| c)
    }?;
    Some(vec![
        LinuxInputEvent::new(EV_KEY, code, i32::from(!action.is_up)),
        LinuxInputEvent::syn_report(),
    ])
}

/// Planned subprocess invocation for `ydotool` / `xdotool` fallback backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommandPlan {
    pub program: String,
    pub args: Vec<String>,
}

/// Plans a relative `ydotool mousemove` command (never absolute).
pub fn plan_ydotool_rel_move(dx: i32, dy: i32) -> Option<ShellCommandPlan> {
    if dx == 0 && dy == 0 {
        return None;
    }
    Some(ShellCommandPlan {
        program: "ydotool".to_string(),
        args: vec![
            "mousemove".to_string(),
            "-x".to_string(),
            dx.to_string(),
            "-y".to_string(),
            dy.to_string(),
        ],
    })
}

/// Plans a `ydotool click` press (`0x40|btn`) or release (`0x80|btn`) command.
pub fn plan_ydotool_button(button: MouseButton, is_down: bool) -> ShellCommandPlan {
    let btn_bits: u8 = match button {
        MouseButton::Left => 0x00,
        MouseButton::Right => 0x01,
        MouseButton::Middle => 0x02,
    };
    let mask: u8 = if is_down { 0x40 } else { 0x80 };
    ShellCommandPlan {
        program: "ydotool".to_string(),
        args: vec!["click".to_string(), format!("0x{:02X}", mask | btn_bits)],
    }
}

/// Plans a `ydotool key <code>:<1|0>` command.
pub fn plan_ydotool_key(linux_keycode: u16, is_up: bool) -> ShellCommandPlan {
    let state = if is_up { 0 } else { 1 };
    ShellCommandPlan {
        program: "ydotool".to_string(),
        args: vec!["key".to_string(), format!("{linux_keycode}:{state}")],
    }
}

/// Plans a `ydotool mousemove -w` wheel detent command.
pub fn plan_ydotool_wheel(delta: i32, horizontal: bool) -> Option<ShellCommandPlan> {
    if delta == 0 {
        return None;
    }
    let detents = {
        let q = delta / DISCRETE_WHEEL_DELTA;
        if q == 0 {
            delta.signum()
        } else {
            q
        }
    };
    let (wx, wy) = if horizontal { (detents, 0) } else { (0, detents) };
    Some(ShellCommandPlan {
        program: "ydotool".to_string(),
        args: vec![
            "mousemove".to_string(),
            "-w".to_string(),
            "--".to_string(),
            wx.to_string(),
            wy.to_string(),
        ],
    })
}

/// Maps a [`KeySpec`] to an X11 keysym name suitable for `xdotool keydown`/`keyup`,
/// using `UXXXX` Unicode keysyms for non-ASCII characters (Vietnamese, CJK, etc.).
pub fn lookup_x11_keysym(spec: &KeySpec) -> Option<String> {
    match spec {
        KeySpec::Named(name) => {
            let sym = match name.trim().to_ascii_lowercase().as_str() {
                "escape" | "esc" => "Escape",
                "backspace" | "bksp" => "BackSpace",
                "tab" => "Tab",
                "enter" | "return" => "Return",
                "numpadenter" => "KP_Enter",
                "control" | "ctrl" | "controlleft" => "Control_L",
                "controlright" => "Control_R",
                "shift" | "shiftleft" => "Shift_L",
                "shiftright" => "Shift_R",
                "alt" | "altleft" => "Alt_L",
                "altright" => "Alt_R",
                "meta" | "metaleft" | "win" | "super" | "os" | "command" | "cmd" => "Super_L",
                "metaright" => "Super_R",
                "space" | "spacebar" => "space",
                "capslock" => "Caps_Lock",
                "home" => "Home",
                "end" => "End",
                "pageup" | "pgup" => "Page_Up",
                "pagedown" | "pgdn" => "Page_Down",
                "insert" | "ins" => "Insert",
                "delete" | "del" => "Delete",
                "arrowup" | "up" => "Up",
                "arrowdown" | "down" => "Down",
                "arrowleft" | "left" => "Left",
                "arrowright" | "right" => "Right",
                "contextmenu" => "Menu",
                "f1" => "F1",
                "f2" => "F2",
                "f3" => "F3",
                "f4" => "F4",
                "f5" => "F5",
                "f6" => "F6",
                "f7" => "F7",
                "f8" => "F8",
                "f9" => "F9",
                "f10" => "F10",
                "f11" => "F11",
                "f12" => "F12",
                other if other.chars().count() == 1 => {
                    return lookup_x11_keysym(&KeySpec::Char(other.chars().next().unwrap()));
                }
                _ => return None,
            };
            Some(sym.to_string())
        }
        KeySpec::Char(ch) => {
            let sym = match *ch {
                'a'..='z' | 'A'..='Z' | '0'..='9' => return Some(ch.to_string()),
                ' ' => "space",
                '\n' | '\r' => "Return",
                '\t' => "Tab",
                '!' => "exclam",
                '"' => "quotedbl",
                '#' => "numbersign",
                '$' => "dollar",
                '%' => "percent",
                '&' => "ampersand",
                '\'' => "apostrophe",
                '(' => "parenleft",
                ')' => "parenright",
                '*' => "asterisk",
                '+' => "plus",
                ',' => "comma",
                '-' => "minus",
                '.' => "period",
                '/' => "slash",
                ':' => "colon",
                ';' => "semicolon",
                '<' => "less",
                '=' => "equal",
                '>' => "greater",
                '?' => "question",
                '@' => "at",
                '[' => "bracketleft",
                '\\' => "backslash",
                ']' => "bracketright",
                '^' => "asciicircum",
                '_' => "underscore",
                '`' => "grave",
                '{' => "braceleft",
                '|' => "bar",
                '}' => "braceright",
                '~' => "asciitilde",
                other => return Some(format!("U{:04X}", other as u32)),
            };
            Some(sym.to_string())
        }
    }
}

/// Plans a relative `xdotool mousemove_relative` command.
pub fn plan_xdotool_rel_move(dx: i32, dy: i32) -> Option<ShellCommandPlan> {
    if dx == 0 && dy == 0 {
        return None;
    }
    Some(ShellCommandPlan {
        program: "xdotool".to_string(),
        args: vec![
            "mousemove_relative".to_string(),
            "--".to_string(),
            dx.to_string(),
            dy.to_string(),
        ],
    })
}

/// Plans an `xdotool mousedown`/`mouseup` command (`1`=left, `2`=middle, `3`=right).
pub fn plan_xdotool_button(button: MouseButton, is_down: bool) -> ShellCommandPlan {
    let verb = if is_down { "mousedown" } else { "mouseup" };
    let num = match button {
        MouseButton::Left => "1",
        MouseButton::Middle => "2",
        MouseButton::Right => "3",
    };
    ShellCommandPlan {
        program: "xdotool".to_string(),
        args: vec![verb.to_string(), num.to_string()],
    }
}

/// Plans an `xdotool click <4|5|6|7>` wheel detent command.
pub fn plan_xdotool_wheel(delta: i32, horizontal: bool) -> Option<ShellCommandPlan> {
    if delta == 0 {
        return None;
    }
    let button = match (horizontal, delta > 0) {
        (false, true) => "4",  // Scroll up
        (false, false) => "5", // Scroll down
        (true, false) => "6",  // Scroll left
        (true, true) => "7",   // Scroll right
    };
    Some(ShellCommandPlan {
        program: "xdotool".to_string(),
        args: vec!["click".to_string(), button.to_string()],
    })
}

/// Plans an `xdotool keydown`/`keyup` command.
pub fn plan_xdotool_key(spec: &KeySpec, is_up: bool) -> Option<ShellCommandPlan> {
    let sym = lookup_x11_keysym(spec)?;
    let verb = if is_up { "keyup" } else { "keydown" };
    Some(ShellCommandPlan {
        program: "xdotool".to_string(),
        args: vec![verb.to_string(), sym],
    })
}

/// Plans an `xdotool` window focus command for `pid`.
pub fn plan_xdotool_focus_pid(pid: u32) -> ShellCommandPlan {
    ShellCommandPlan {
        program: "xdotool".to_string(),
        args: vec![
            "search".to_string(),
            "--onlyvisible".to_string(),
            "--pid".to_string(),
            pid.to_string(),
            "windowactivate".to_string(),
            "--sync".to_string(),
        ],
    }
}

// ============================================================================
// Linux Runtime Driver (`#[cfg(target_os = "linux")]`)
// ============================================================================

#[cfg(target_os = "linux")]
mod runtime {
    use super::*;
    use crate::os_input::keyboard::{plan_key_chord, plan_press_key, plan_type_text};
    use crate::os_input::kinematics::{
        click_micro_tremor, click_timing_ms, generate_drag_trajectory, generate_trajectory,
        scroll_schedule, TrajectoryStep, SAMPLE_INTERVAL_MS,
    };
    use crate::os_input::{os_input_lock, DriverFuture, InputDriver, WindowTarget};
    use anyhow::{anyhow, Result};
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::unix::io::AsRawFd;
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    const UINPUT_PATH: &str = "/dev/uinput";
    const UI_SET_EVBIT: libc::Ioctl = 0x4004_5564 as libc::Ioctl;
    const UI_SET_KEYBIT: libc::Ioctl = 0x4004_5565 as libc::Ioctl;
    const UI_SET_RELBIT: libc::Ioctl = 0x4004_5566 as libc::Ioctl;
    const UI_DEV_CREATE: libc::Ioctl = 0x5501 as libc::Ioctl;
    const UI_DEV_DESTROY: libc::Ioctl = 0x5502 as libc::Ioctl;

    const BUS_USB: u16 = 0x03;

    #[repr(C)]
    struct UinputUserDev {
        name: [u8; 80],
        id_bustype: u16,
        id_vendor: u16,
        id_product: u16,
        id_version: u16,
        ff_effects_max: u32,
        absmax: [i32; 64],
        absmin: [i32; 64],
        absfuzz: [i32; 64],
        absflat: [i32; 64],
    }

    #[repr(C)]
    struct RawInputEvent {
        tv_sec: libc::time_t,
        tv_usec: libc::suseconds_t,
        type_: u16,
        code: u16,
        value: i32,
    }

    static SEED_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn next_seed() -> u64 {
        let n = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ nanos
    }

    fn command_in_path(bin: &str) -> bool {
        let Some(paths) = std::env::var_os("PATH") else {
            return false;
        };
        std::env::split_paths(&paths).any(|dir| {
            let candidate = dir.join(bin);
            candidate.is_file()
        })
    }

    fn uinput_is_writable() -> bool {
        if !Path::new(UINPUT_PATH).exists() {
            return false;
        }
        OpenOptions::new().write(true).open(UINPUT_PATH).is_ok()
    }

    /// Probes Linux host capabilities and selects the preferred available backend.
    pub fn detect_backend() -> Option<LinuxBackend> {
        select_backend(
            uinput_is_writable(),
            command_in_path("ydotool"),
            command_in_path("xdotool"),
        )
    }

    /// Returns `true` when at least one Linux OS-input backend is usable.
    pub fn is_available() -> bool {
        detect_backend().is_some()
    }

    struct UinputDevice {
        file: File,
    }

    impl UinputDevice {
        fn create() -> Result<Self> {
            let mut file = OpenOptions::new()
                .write(true)
                .open(UINPUT_PATH)
                .map_err(|e| anyhow!("failed to open {UINPUT_PATH}: {e}"))?;
            let fd = file.as_raw_fd();

            // SAFETY: Valid uinput file descriptor and standard Linux uinput ioctl requests.
            unsafe {
                if libc::ioctl(fd, UI_SET_EVBIT, EV_SYN as libc::c_int) < 0
                    || libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_int) < 0
                    || libc::ioctl(fd, UI_SET_EVBIT, EV_REL as libc::c_int) < 0
                {
                    return Err(anyhow!("uinput UI_SET_EVBIT failed"));
                }
                for rel in [REL_X, REL_Y, REL_WHEEL, REL_HWHEEL] {
                    if libc::ioctl(fd, UI_SET_RELBIT, rel as libc::c_int) < 0 {
                        return Err(anyhow!("uinput UI_SET_RELBIT({rel}) failed"));
                    }
                }
                for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                    if libc::ioctl(fd, UI_SET_KEYBIT, btn as libc::c_int) < 0 {
                        return Err(anyhow!("uinput UI_SET_KEYBIT(btn {btn}) failed"));
                    }
                }
                for key in 1u16..=127u16 {
                    let _ = libc::ioctl(fd, UI_SET_KEYBIT, key as libc::c_int);
                }
            }

            let mut dev = UinputUserDev {
                name: [0u8; 80],
                id_bustype: BUS_USB,
                id_vendor: 0x046D,
                id_product: 0xC52B,
                id_version: 1,
                ff_effects_max: 0,
                absmax: [0; 64],
                absmin: [0; 64],
                absfuzz: [0; 64],
                absflat: [0; 64],
            };
            let label = b"USB Optical Mouse & Keyboard";
            dev.name[..label.len()].copy_from_slice(label);

            // SAFETY: `UinputUserDev` is `#[repr(C)]` POD matching kernel `uinput_user_dev`.
            let dev_bytes = unsafe {
                std::slice::from_raw_parts(
                    (&dev as *const UinputUserDev).cast::<u8>(),
                    std::mem::size_of::<UinputUserDev>(),
                )
            };
            file.write_all(dev_bytes)
                .map_err(|e| anyhow!("failed writing uinput_user_dev: {e}"))?;

            // SAFETY: `fd` has been configured with `uinput_user_dev`.
            if unsafe { libc::ioctl(fd, UI_DEV_CREATE) } < 0 {
                return Err(anyhow!("uinput UI_DEV_CREATE failed"));
            }
            // Allow kernel/udev brief moment to attach the new input device.
            std::thread::sleep(Duration::from_millis(40));
            Ok(Self { file })
        }

        fn emit(&mut self, events: &[LinuxInputEvent]) -> Result<()> {
            for ev in events {
                let raw = RawInputEvent {
                    tv_sec: 0,
                    tv_usec: 0,
                    type_: ev.kind,
                    code: ev.code,
                    value: ev.value,
                };
                // SAFETY: `RawInputEvent` is `#[repr(C)]` POD matching Linux `struct input_event`.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        (&raw as *const RawInputEvent).cast::<u8>(),
                        std::mem::size_of::<RawInputEvent>(),
                    )
                };
                self.file
                    .write_all(bytes)
                    .map_err(|e| anyhow!("uinput write failed: {e}"))?;
            }
            Ok(())
        }
    }

    impl Drop for UinputDevice {
        fn drop(&mut self) {
            // SAFETY: Destroying our own created virtual uinput device fd.
            unsafe {
                let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
            }
        }
    }

    fn run_plan(plan: &ShellCommandPlan) -> Result<()> {
        let status = Command::new(&plan.program)
            .args(&plan.args)
            .status()
            .map_err(|e| anyhow!("failed to spawn {}: {e}", plan.program))?;
        if !status.success() {
            return Err(anyhow!(
                "{} exited with status {status}",
                plan.program
            ));
        }
        Ok(())
    }

    fn query_xdotool_cursor() -> Option<(i32, i32)> {
        let out = Command::new("xdotool")
            .args(["getmouselocation", "--shell"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut x = None;
        let mut y = None;
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("X=") {
                x = v.trim().parse::<i32>().ok();
            } else if let Some(v) = line.strip_prefix("Y=") {
                y = v.trim().parse::<i32>().ok();
            }
        }
        Some((x?, y?))
    }

    fn query_xdotool_window_origin(pid: u32) -> Option<(i32, i32)> {
        if pid == 0 {
            return None;
        }
        let search = Command::new("xdotool")
            .args(["search", "--onlyvisible", "--pid", &pid.to_string()])
            .output()
            .ok()?;
        if !search.status.success() {
            return None;
        }
        let win_id = String::from_utf8_lossy(&search.stdout)
            .lines()
            .next()?
            .trim()
            .to_string();
        if win_id.is_empty() {
            return None;
        }
        let geom = Command::new("xdotool")
            .args(["getwindowgeometry", "--shell", &win_id])
            .output()
            .ok()?;
        if !geom.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&geom.stdout);
        let mut x = None;
        let mut y = None;
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("X=") {
                x = v.trim().parse::<i32>().ok();
            } else if let Some(v) = line.strip_prefix("Y=") {
                y = v.trim().parse::<i32>().ok();
            }
        }
        Some((x?, y?))
    }

    fn focus_window_best_effort(pid: u32) {
        if pid != 0 && command_in_path("xdotool") {
            let _ = run_plan(&plan_xdotool_focus_pid(pid));
        }
    }

    fn resolve_screen_target(target: &WindowTarget, css_x: f64, css_y: f64) -> (f64, f64) {
        let (ox, oy) = query_xdotool_window_origin(target.pid).unwrap_or((0, 0));
        let dpr = if target.dpr.is_finite() && target.dpr > 0.0 {
            target.dpr
        } else {
            1.0
        };
        (
            (ox as f64) + target.viewport_offset_x + css_x * dpr,
            (oy as f64) + target.viewport_offset_y + css_y * dpr,
        )
    }

    enum ActiveTransport {
        Uinput(UinputDevice),
        Ydotool,
        Xdotool,
    }

    impl ActiveTransport {
        fn open() -> Result<Self> {
            match detect_backend() {
                Some(LinuxBackend::Uinput) => Ok(Self::Uinput(UinputDevice::create()?)),
                Some(LinuxBackend::Ydotool) => Ok(Self::Ydotool),
                Some(LinuxBackend::Xdotool) => Ok(Self::Xdotool),
                None => Err(anyhow!(
                    "no Linux os_input backend available (need writable /dev/uinput, ydotool, or xdotool)"
                )),
            }
        }

        fn rel_move(&mut self, dx: i32, dy: i32) -> Result<()> {
            if dx == 0 && dy == 0 {
                return Ok(());
            }
            match self {
                Self::Uinput(dev) => dev.emit(&plan_uinput_rel_move(dx, dy)),
                Self::Ydotool => {
                    if let Some(plan) = plan_ydotool_rel_move(dx, dy) {
                        run_plan(&plan)?;
                    }
                    Ok(())
                }
                Self::Xdotool => {
                    if let Some(plan) = plan_xdotool_rel_move(dx, dy) {
                        run_plan(&plan)?;
                    }
                    Ok(())
                }
            }
        }

        fn button(&mut self, button: MouseButton, is_down: bool) -> Result<()> {
            match self {
                Self::Uinput(dev) => dev.emit(&plan_uinput_button(button, is_down)),
                Self::Ydotool => run_plan(&plan_ydotool_button(button, is_down)),
                Self::Xdotool => run_plan(&plan_xdotool_button(button, is_down)),
            }
        }

        fn wheel_tick(&mut self, delta: i32, horizontal: bool) -> Result<()> {
            match self {
                Self::Uinput(dev) => dev.emit(&plan_uinput_wheel(delta, horizontal)),
                Self::Ydotool => {
                    if let Some(plan) = plan_ydotool_wheel(delta, horizontal) {
                        run_plan(&plan)?;
                    }
                    Ok(())
                }
                Self::Xdotool => {
                    if let Some(plan) = plan_xdotool_wheel(delta, horizontal) {
                        run_plan(&plan)?;
                    }
                    Ok(())
                }
            }
        }

        fn key_action(&mut self, action: &KeyAction) -> Result<()> {
            match self {
                Self::Uinput(dev) => {
                    if let Some(evs) = plan_uinput_key_action(action) {
                        dev.emit(&evs)?;
                    }
                    Ok(())
                }
                Self::Ydotool => {
                    let code = if action.scancode != 0 {
                        set1_to_linux_keycode(action.scancode, action.extended)
                    } else {
                        lookup_linux_keycode(&action.key).map(|(c, _)| c)
                    };
                    if let Some(c) = code {
                        run_plan(&plan_ydotool_key(c, action.is_up))?;
                    }
                    Ok(())
                }
                Self::Xdotool => {
                    if let Some(plan) = plan_xdotool_key(&action.key, action.is_up) {
                        run_plan(&plan)?;
                    }
                    Ok(())
                }
            }
        }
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

    fn execute_steps(transport: &mut ActiveTransport, steps: &[TrajectoryStep]) -> Result<()> {
        let start = Instant::now();
        for (i, step) in steps.iter().enumerate() {
            transport.rel_move(step.dx, step.dy)?;
            let next_ms = ((i + 1) as u64) * SAMPLE_INTERVAL_MS;
            wait_until(start, Duration::from_millis(next_ms));
        }
        Ok(())
    }

    fn dispatch_key_actions(transport: &mut ActiveTransport, actions: Vec<KeyAction>) -> Result<()> {
        for action in actions {
            if action.delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(action.delay_ms));
            }
            transport.key_action(&action)?;
        }
        Ok(())
    }

    /// Native Linux `InputDriver` using `/dev/uinput` (preferred), `ydotool`, or `xdotool`.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct LinuxOsInputDriver;

    impl LinuxOsInputDriver {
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
            focus_window_best_effort(target.pid);
            let mut transport = ActiveTransport::open()?;
            let (sx0, sy0) = resolve_screen_target(&target, x0, y0);
            let (sx1, sy1) = resolve_screen_target(&target, x1, y1);
            let (cur_x, cur_y) = query_xdotool_cursor()
                .map(|(x, y)| (x as f64, y as f64))
                .unwrap_or((0.0, 0.0));

            let (pre_dwell_ms, _, _) = click_timing_ms(next_seed(), 1);
            let approach = generate_trajectory(
                cur_x,
                cur_y,
                sx0,
                sy0,
                target_width.unwrap_or(64.0),
                next_seed(),
            );
            execute_steps(&mut transport, &approach)?;
            std::thread::sleep(Duration::from_millis(pre_dwell_ms));

            transport.button(button, true)?;
            std::thread::sleep(Duration::from_millis(36 + (next_seed() % 28)));

            let drag_steps = generate_drag_trajectory(
                sx0,
                sy0,
                sx1,
                sy1,
                target_width.unwrap_or(64.0),
                next_seed(),
            );
            let drag_res = execute_steps(&mut transport, &drag_steps);
            std::thread::sleep(Duration::from_millis(26 + (next_seed() % 28)));
            let up_res = transport.button(button, false);
            drag_res?;
            up_res
        }
    }

    impl InputDriver for LinuxOsInputDriver {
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
                    focus_window_best_effort(target.pid);
                    let mut transport = ActiveTransport::open()?;
                    let (sx, sy) = resolve_screen_target(&target, x, y);
                    let (cur_x, cur_y) = query_xdotool_cursor()
                        .map(|(cx, cy)| (cx as f64, cy as f64))
                        .unwrap_or((0.0, 0.0));
                    let steps = generate_trajectory(
                        cur_x,
                        cur_y,
                        sx,
                        sy,
                        target_width.unwrap_or(64.0),
                        next_seed(),
                    );
                    execute_steps(&mut transport, &steps)
                })
                .await
                .map_err(|e| anyhow!("linux move_to task failed: {e}"))?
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
                    focus_window_best_effort(target.pid);
                    let mut transport = ActiveTransport::open()?;
                    let (sx, sy) = resolve_screen_target(&target, x, y);
                    let (cur_x, cur_y) = query_xdotool_cursor()
                        .map(|(cx, cy)| (cx as f64, cy as f64))
                        .unwrap_or((0.0, 0.0));

                    let count = clicks.clamp(1, 3);
                    let (pre_dwell_ms, base_hold_ms, gaps) = click_timing_ms(next_seed(), count);
                    let steps = generate_trajectory(
                        cur_x,
                        cur_y,
                        sx,
                        sy,
                        target_width.unwrap_or(64.0),
                        next_seed(),
                    );
                    execute_steps(&mut transport, &steps)?;
                    std::thread::sleep(Duration::from_millis(pre_dwell_ms));

                    for c in 0..count {
                        if c > 0 {
                            let (tx, ty) = click_micro_tremor(next_seed());
                            transport.rel_move(tx, ty)?;
                        }
                        transport.button(button, true)?;
                        let hold = if c == 0 {
                            base_hold_ms
                        } else {
                            let jitter = (next_seed() % 17) as i64 - 8;
                            (base_hold_ms as i64 + jitter).clamp(48, 118) as u64
                        };
                        std::thread::sleep(Duration::from_millis(hold));
                        transport.button(button, false)?;
                        if let Some(&gap) = gaps.get(c as usize) {
                            std::thread::sleep(Duration::from_millis(gap));
                        }
                    }
                    Ok(())
                })
                .await
                .map_err(|e| anyhow!("linux click task failed: {e}"))?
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
                .map_err(|e| anyhow!("linux drag task failed: {e}"))?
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
                    focus_window_best_effort(target.pid);
                    let mut transport = ActiveTransport::open()?;
                    let (sx, sy) = resolve_screen_target(&target, x, y);
                    let (cur_x, cur_y) = query_xdotool_cursor()
                        .map(|(cx, cy)| (cx as f64, cy as f64))
                        .unwrap_or((0.0, 0.0));
                    let steps = generate_trajectory(cur_x, cur_y, sx, sy, 64.0, next_seed());
                    execute_steps(&mut transport, &steps)?;

                    let y_steps = scroll_schedule(delta_y, true, next_seed());
                    for (idx, step) in y_steps.iter().enumerate() {
                        transport.wheel_tick(step.delta, false)?;
                        if idx + 1 < y_steps.len() {
                            std::thread::sleep(Duration::from_millis(step.delay_ms));
                        }
                    }
                    let x_steps = scroll_schedule(delta_x, false, next_seed());
                    for (idx, step) in x_steps.iter().enumerate() {
                        transport.wheel_tick(step.delta, true)?;
                        if idx + 1 < x_steps.len() {
                            std::thread::sleep(Duration::from_millis(step.delay_ms));
                        }
                    }
                    Ok(())
                })
                .await
                .map_err(|e| anyhow!("linux wheel task failed: {e}"))?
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
                    focus_window_best_effort(target.pid);
                    let mut transport = ActiveTransport::open()?;
                    let actions = plan_type_text(&owned, next_seed());
                    dispatch_key_actions(&mut transport, actions)
                })
                .await
                .map_err(|e| anyhow!("linux type_text task failed: {e}"))?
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
                    focus_window_best_effort(target.pid);
                    let mut transport = ActiveTransport::open()?;
                    let actions = plan_press_key(&key_owned, &mods_owned, next_seed());
                    dispatch_key_actions(&mut transport, actions)
                })
                .await
                .map_err(|e| anyhow!("linux press_key task failed: {e}"))?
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
                    focus_window_best_effort(target.pid);
                    let mut transport = ActiveTransport::open()?;
                    let actions = plan_key_chord(&key_owned, &mods_owned, next_seed());
                    dispatch_key_actions(&mut transport, actions)
                })
                .await
                .map_err(|e| anyhow!("linux press_key_chord task failed: {e}"))?
            })
        }

        fn reset<'a>(&'a self, _target: WindowTarget) -> DriverFuture<'a> {
            Box::pin(async { Ok(()) })
        }
    }
}

#[cfg(target_os = "linux")]
pub use runtime::{detect_backend, is_available, LinuxOsInputDriver};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os_input::keyboard::plan_key_chord;

    #[test]
    fn backend_selection_prefers_uinput_then_ydotool_then_xdotool() {
        assert_eq!(select_backend(true, true, true), Some(LinuxBackend::Uinput));
        assert_eq!(select_backend(false, true, true), Some(LinuxBackend::Ydotool));
        assert_eq!(select_backend(false, false, true), Some(LinuxBackend::Xdotool));
        assert_eq!(select_backend(false, false, false), None);
        assert_eq!(LinuxBackend::Uinput.as_str(), "uinput");
        assert_eq!(LinuxBackend::Ydotool.as_str(), "ydotool");
        assert_eq!(LinuxBackend::Xdotool.as_str(), "xdotool");
    }

    #[test]
    fn uinput_event_planners_and_64bit_wire_encoding() {
        assert!(plan_uinput_rel_move(0, 0).is_empty());
        let mv = plan_uinput_rel_move(5, -3);
        assert_eq!(
            mv,
            vec![
                LinuxInputEvent::new(EV_REL, REL_X, 5),
                LinuxInputEvent::new(EV_REL, REL_Y, -3),
                LinuxInputEvent::syn_report(),
            ]
        );
        let wire = encode_uinput_event_bytes_64(mv[0]);
        assert_eq!(u16::from_le_bytes([wire[16], wire[17]]), EV_REL);
        assert_eq!(u16::from_le_bytes([wire[18], wire[19]]), REL_X);
        assert_eq!(i32::from_le_bytes([wire[20], wire[21], wire[22], wire[23]]), 5);

        assert_eq!(
            plan_uinput_button(MouseButton::Right, true),
            vec![
                LinuxInputEvent::new(EV_KEY, BTN_RIGHT, 1),
                LinuxInputEvent::syn_report(),
            ]
        );
        assert_eq!(
            plan_uinput_wheel(-120, false),
            vec![
                LinuxInputEvent::new(EV_REL, REL_WHEEL, -1),
                LinuxInputEvent::syn_report(),
            ]
        );
        assert_eq!(
            plan_uinput_wheel(120, true),
            vec![
                LinuxInputEvent::new(EV_REL, REL_HWHEEL, 1),
                LinuxInputEvent::syn_report(),
            ]
        );

        let chord = plan_key_chord("ArrowDown", &["Control".into()], 9);
        let mapped: Vec<Vec<LinuxInputEvent>> = chord
            .iter()
            .map(|a| plan_uinput_key_action(a).expect("mapped linux keycode"))
            .collect();
        assert_eq!(mapped[0][0], LinuxInputEvent::new(EV_KEY, 29, 1)); // KEY_LEFTCTRL down
        assert_eq!(mapped[1][0], LinuxInputEvent::new(EV_KEY, KEY_DOWN, 1));
        assert_eq!(mapped[2][0], LinuxInputEvent::new(EV_KEY, KEY_DOWN, 0));
        assert_eq!(mapped[3][0], LinuxInputEvent::new(EV_KEY, 29, 0));
    }

    #[test]
    fn ydotool_and_xdotool_command_planners_emit_relative_moves_and_keysyms() {
        assert!(plan_ydotool_rel_move(0, 0).is_none());
        let ym = plan_ydotool_rel_move(-4, 7).unwrap();
        assert_eq!(ym.program, "ydotool");
        assert_eq!(ym.args, vec!["mousemove", "-x", "-4", "-y", "7"]);
        assert_eq!(
            plan_ydotool_button(MouseButton::Left, true).args,
            vec!["click", "0x40"]
        );
        assert_eq!(
            plan_ydotool_button(MouseButton::Right, false).args,
            vec!["click", "0x81"]
        );
        assert_eq!(plan_ydotool_key(KEY_DELETE, false).args, vec!["key", "111:1"]);
        assert_eq!(plan_ydotool_key(KEY_DELETE, true).args, vec!["key", "111:0"]);
        assert_eq!(
            plan_ydotool_wheel(-120, false).unwrap().args,
            vec!["mousemove", "-w", "--", "0", "-1"]
        );

        assert!(plan_xdotool_rel_move(0, 0).is_none());
        let xm = plan_xdotool_rel_move(3, -9).unwrap();
        assert_eq!(xm.program, "xdotool");
        assert_eq!(xm.args, vec!["mousemove_relative", "--", "3", "-9"]);
        assert_eq!(
            plan_xdotool_button(MouseButton::Middle, true).args,
            vec!["mousedown", "2"]
        );
        assert_eq!(plan_xdotool_wheel(-120, false).unwrap().args, vec!["click", "5"]);
        assert_eq!(plan_xdotool_wheel(120, true).unwrap().args, vec!["click", "7"]);
        assert_eq!(
            plan_xdotool_key(&KeySpec::Named("Control".into()), false)
                .unwrap()
                .args,
            vec!["keydown", "Control_L"]
        );
        assert_eq!(
            plan_xdotool_key(&KeySpec::Char('ệ'), false).unwrap().args,
            vec!["keydown", "U1EC7"]
        );
        assert_eq!(
            plan_xdotool_focus_pid(4242).args,
            vec![
                "search",
                "--onlyvisible",
                "--pid",
                "4242",
                "windowactivate",
                "--sync"
            ]
        );
    }
}
