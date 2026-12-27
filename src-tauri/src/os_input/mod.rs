//! OS-level native input driver (`ControlMode`, `InputDriver`, 250 Hz kinematics,
//! Dhakal keyboard model, Windows `SendInput` backend, and Linux `uinput`/`ydotool`/`xdotool` backend).
//!
//! Deliberately decoupled from `crate::cdp` and any `automation`-gated dependency
//! so `--no-default-features` compiles cleanly on all platforms.

pub mod keyboard;
pub mod kinematics;
#[cfg(any(target_os = "linux", test))]
pub mod linux;
#[cfg(windows)]
pub mod win32;

#[cfg(test)]
mod anti_detect_tests;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::OnceLock;

/// Boxed future alias for async trait methods without adding an `async-trait` dependency.
pub type DriverFuture<'a, T = ()> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Name of the active native OS input backend compiled for this target.
pub fn backend_name() -> &'static str {
    #[cfg(windows)]
    {
        "win32"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        "unsupported"
    }
}

/// Returns `true` when the native OS input backend is available on the current host.
pub fn is_available() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        linux::is_available()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

/// Automation control transport mode.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlMode {
    /// CDP `Motion.*` domain (default for compatibility, headless, mobile, unsupported OS).
    #[default]
    #[serde(alias = "MotionCdp", alias = "motionCdp", alias = "cdp")]
    MotionCdp,
    /// Native OS input (250 Hz relative mouse + hardware scancode keyboard).
    #[serde(alias = "OsInput", alias = "osInput", alias = "win32", alias = "linux")]
    OsInput,
    /// Automatically selects `OsInput` on visible supported desktop sessions, else `MotionCdp`.
    #[serde(alias = "Auto")]
    Auto,
}

impl ControlMode {
    /// Reads `SHARDX_CONTROL_MODE` if set and valid.
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var("SHARDX_CONTROL_MODE").ok()?;
        raw.parse().ok()
    }

    /// Resolves `Auto` into a concrete mode given runtime capabilities.
    pub fn resolve_for_session(
        self,
        is_supported_os: bool,
        is_headless: bool,
        is_mobile: bool,
        has_pid: bool,
    ) -> Self {
        match self {
            Self::MotionCdp => Self::MotionCdp,
            Self::OsInput => Self::OsInput,
            Self::Auto => {
                if is_supported_os && !is_headless && !is_mobile && has_pid {
                    Self::OsInput
                } else {
                    Self::MotionCdp
                }
            }
        }
    }
}

impl FromStr for ControlMode {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "motion_cdp" | "motion-cdp" | "motioncdp" | "motion" | "cdp" => Ok(Self::MotionCdp),
            "os_input" | "os-input" | "osinput" | "os" | "win32" | "linux" => Ok(Self::OsInput),
            "auto" => Ok(Self::Auto),
            other => Err(anyhow::anyhow!(
                "unknown ControlMode \"{other}\" (expected motion_cdp, os_input, or auto)"
            )),
        }
    }
}

/// Mouse button selector for `InputDriver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Browser window/viewport geometry context used by OS input drivers to map
/// CSS viewport `(x, y)` coordinates onto physical screen coordinates without
/// depending on `crate::cdp`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowTarget {
    pub pid: u32,
    pub viewport_offset_x: f64,
    pub viewport_offset_y: f64,
    pub dpr: f64,
}

impl WindowTarget {
    pub fn new(pid: u32, viewport_offset_x: f64, viewport_offset_y: f64, dpr: f64) -> Self {
        Self {
            pid,
            viewport_offset_x,
            viewport_offset_y,
            dpr: if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 },
        }
    }
}

/// Global lock serializing foreground activation + OS input injection across
/// parallel automation workers sharing the host desktop.
pub fn os_input_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Abstraction over page input drivers (`MotionCdp` vs native `OsInput`).
pub trait InputDriver: Send + Sync {
    fn move_to<'a>(
        &'a self,
        target: WindowTarget,
        x: f64,
        y: f64,
        target_width: Option<f64>,
    ) -> DriverFuture<'a>;

    fn click<'a>(
        &'a self,
        target: WindowTarget,
        x: f64,
        y: f64,
        button: MouseButton,
        clicks: u32,
        target_width: Option<f64>,
    ) -> DriverFuture<'a>;

    #[allow(clippy::too_many_arguments)]
    fn drag<'a>(
        &'a self,
        target: WindowTarget,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        button: MouseButton,
        target_width: Option<f64>,
    ) -> DriverFuture<'a>;

    /// Humanized drag from `(from_x, from_y)` to `(to_x, to_y)` using `button`.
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
    ) -> DriverFuture<'a>;

    fn type_text<'a>(&'a self, target: WindowTarget, text: &'a str) -> DriverFuture<'a>;

    fn press_key<'a>(
        &'a self,
        target: WindowTarget,
        key: &'a str,
        modifiers: &'a [String],
    ) -> DriverFuture<'a>;

    /// Presses a key chord with realistic modifier lead-in and release trail-out,
    /// delegating directly to `press_key` when `modifiers.is_empty()`.
    fn press_key_chord<'a>(
        &'a self,
        target: WindowTarget,
        key: &'a str,
        modifiers: &'a [String],
    ) -> DriverFuture<'a> {
        if modifiers.is_empty() {
            self.press_key(target, key, &[])
        } else {
            self.press_key(target, key, modifiers)
        }
    }

    fn reset<'a>(&'a self, target: WindowTarget) -> DriverFuture<'a>;
}

#[cfg(windows)]
pub use win32::Win32InputDriver as OsInputDriver;

#[cfg(target_os = "linux")]
pub use linux::LinuxOsInputDriver as OsInputDriver;

#[cfg(not(any(windows, target_os = "linux")))]
#[derive(Debug, Default, Clone, Copy)]
pub struct OsInputDriver;

#[cfg(not(any(windows, target_os = "linux")))]
impl OsInputDriver {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
impl InputDriver for OsInputDriver {
    fn move_to<'a>(
        &'a self,
        _target: WindowTarget,
        _x: f64,
        _y: f64,
        _target_width: Option<f64>,
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
    }

    fn click<'a>(
        &'a self,
        _target: WindowTarget,
        _x: f64,
        _y: f64,
        _button: MouseButton,
        _clicks: u32,
        _target_width: Option<f64>,
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
    }

    fn drag<'a>(
        &'a self,
        _target: WindowTarget,
        _x0: f64,
        _y0: f64,
        _x1: f64,
        _y1: f64,
        _button: MouseButton,
        _target_width: Option<f64>,
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
    }

    fn drag_to<'a>(
        &'a self,
        _target: WindowTarget,
        _from_x: f64,
        _from_y: f64,
        _to_x: f64,
        _to_y: f64,
        _button: MouseButton,
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
    }

    fn wheel<'a>(
        &'a self,
        _target: WindowTarget,
        _x: f64,
        _y: f64,
        _delta_x: f64,
        _delta_y: f64,
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
    }

    fn type_text<'a>(&'a self, _target: WindowTarget, _text: &'a str) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
    }

    fn press_key<'a>(
        &'a self,
        _target: WindowTarget,
        _key: &'a str,
        _modifiers: &'a [String],
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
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
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
    }

    fn reset<'a>(&'a self, _target: WindowTarget) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input is unsupported on this platform")) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_mode_serializes_as_snake_case_and_parses_aliases() {
        assert_eq!(serde_json::to_string(&ControlMode::Auto).unwrap(), "\"auto\"");
        assert_eq!(
            serde_json::to_string(&ControlMode::OsInput).unwrap(),
            "\"os_input\""
        );
        assert_eq!(
            serde_json::to_string(&ControlMode::MotionCdp).unwrap(),
            "\"motion_cdp\""
        );

        assert_eq!("motion_cdp".parse::<ControlMode>().unwrap(), ControlMode::MotionCdp);
        assert_eq!("cdp".parse::<ControlMode>().unwrap(), ControlMode::MotionCdp);
        assert_eq!("os_input".parse::<ControlMode>().unwrap(), ControlMode::OsInput);
        assert_eq!("win32".parse::<ControlMode>().unwrap(), ControlMode::OsInput);
        assert_eq!("linux".parse::<ControlMode>().unwrap(), ControlMode::OsInput);
        assert_eq!("auto".parse::<ControlMode>().unwrap(), ControlMode::Auto);
        assert!("bogus".parse::<ControlMode>().is_err());

        assert_eq!(
            serde_json::from_str::<ControlMode>("\"osInput\"").unwrap(),
            ControlMode::OsInput
        );
        assert_eq!(
            serde_json::from_str::<ControlMode>("\"MotionCdp\"").unwrap(),
            ControlMode::MotionCdp
        );
        assert_eq!(
            serde_json::from_str::<ControlMode>("\"Auto\"").unwrap(),
            ControlMode::Auto
        );
    }

    #[test]
    fn backend_name_and_availability_match_platform() {
        #[cfg(windows)]
        {
            assert_eq!(backend_name(), "win32");
            assert!(is_available());
        }
        #[cfg(target_os = "linux")]
        {
            assert_eq!(backend_name(), "linux");
            let _ = is_available();
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            assert_eq!(backend_name(), "unsupported");
            assert!(!is_available());
        }
    }

    #[test]
    fn auto_resolves_to_os_input_only_on_visible_supported_desktop() {
        assert_eq!(
            ControlMode::Auto.resolve_for_session(true, false, false, true),
            ControlMode::OsInput
        );
        assert_eq!(
            ControlMode::Auto.resolve_for_session(false, false, false, true),
            ControlMode::MotionCdp
        );
        assert_eq!(
            ControlMode::Auto.resolve_for_session(true, true, false, true),
            ControlMode::MotionCdp
        );
        assert_eq!(
            ControlMode::Auto.resolve_for_session(true, false, true, true),
            ControlMode::MotionCdp
        );
        assert_eq!(
            ControlMode::Auto.resolve_for_session(true, false, false, false),
            ControlMode::MotionCdp
        );
    }

    #[tokio::test]
    async fn input_driver_default_drag_to_and_press_key_chord_delegate_cleanly() {
        use std::sync::Mutex;

        #[derive(Default)]
        struct RecordingDriver {
            calls: Mutex<Vec<String>>,
        }

        impl InputDriver for RecordingDriver {
            fn move_to<'a>(
                &'a self,
                _target: WindowTarget,
                x: f64,
                y: f64,
                _target_width: Option<f64>,
            ) -> DriverFuture<'a> {
                self.calls.lock().unwrap().push(format!("move:{x},{y}"));
                Box::pin(async { Ok(()) })
            }

            fn click<'a>(
                &'a self,
                _target: WindowTarget,
                _x: f64,
                _y: f64,
                _button: MouseButton,
                _clicks: u32,
                _target_width: Option<f64>,
            ) -> DriverFuture<'a> {
                Box::pin(async { Ok(()) })
            }

            fn drag<'a>(
                &'a self,
                _target: WindowTarget,
                x0: f64,
                y0: f64,
                x1: f64,
                y1: f64,
                button: MouseButton,
                target_width: Option<f64>,
            ) -> DriverFuture<'a> {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("drag:{x0},{y0}->{x1},{y1}:{button:?}:{target_width:?}"));
                Box::pin(async { Ok(()) })
            }

            fn wheel<'a>(
                &'a self,
                _target: WindowTarget,
                _x: f64,
                _y: f64,
                _delta_x: f64,
                _delta_y: f64,
            ) -> DriverFuture<'a> {
                Box::pin(async { Ok(()) })
            }

            fn type_text<'a>(&'a self, _target: WindowTarget, _text: &'a str) -> DriverFuture<'a> {
                Box::pin(async { Ok(()) })
            }

            fn press_key<'a>(
                &'a self,
                _target: WindowTarget,
                key: &'a str,
                modifiers: &'a [String],
            ) -> DriverFuture<'a> {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("press_key:{key}:{modifiers:?}"));
                Box::pin(async { Ok(()) })
            }

            fn reset<'a>(&'a self, _target: WindowTarget) -> DriverFuture<'a> {
                Box::pin(async { Ok(()) })
            }
        }

        let rec = RecordingDriver::default();
        let dyn_driver: &dyn InputDriver = &rec;
        let target = WindowTarget::new(0, 0.0, 0.0, 1.0);

        dyn_driver
            .drag_to(target, 10.0, 20.0, 110.0, 220.0, MouseButton::Left)
            .await
            .unwrap();
        dyn_driver.press_key_chord(target, "Enter", &[]).await.unwrap();
        let mods = vec!["Control".to_string()];
        dyn_driver.press_key_chord(target, "a", &mods).await.unwrap();

        let calls = rec.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![
                "drag:10,20->110,220:Left:None",
                "press_key:Enter:[]",
                "press_key:a:[\"Control\"]",
            ]
        );

        // OsInputDriver is object-safe and fails cleanly on invalid pid 0 without mutating desktop.
        let os_driver = OsInputDriver::new();
        let os_dyn: &dyn InputDriver = &os_driver;
        assert!(os_dyn.press_key_chord(target, "Enter", &[]).await.is_err());
        assert!(os_dyn
            .drag_to(target, 10.0, 20.0, 50.0, 60.0, MouseButton::Left)
            .await
            .is_err());
    }
}
