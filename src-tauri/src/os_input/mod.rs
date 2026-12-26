//! OS-level native input driver (`ControlMode`, `InputDriver`, 250 Hz kinematics,
//! Dhakal keyboard model, and Windows `SendInput` backend).
//!
//! Deliberately decoupled from `crate::cdp` and any `automation`-gated dependency
//! so `--no-default-features` compiles cleanly on all platforms.

pub mod keyboard;
pub mod kinematics;
#[cfg(windows)]
pub mod win32;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::OnceLock;

/// Boxed future alias for async trait methods without adding an `async-trait` dependency.
pub type DriverFuture<'a, T = ()> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Automation control transport mode.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlMode {
    /// CDP `Motion.*` domain (default for compatibility, headless, mobile, non-Windows).
    #[default]
    #[serde(alias = "MotionCdp", alias = "motionCdp", alias = "cdp")]
    MotionCdp,
    /// Native OS input (`SendInput` relative 250 Hz mouse + hardware scancode keyboard).
    #[serde(alias = "OsInput", alias = "osInput", alias = "win32")]
    OsInput,
    /// Automatically selects `OsInput` on visible Windows desktop sessions, else `MotionCdp`.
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
    pub fn resolve_for_session(self, is_windows: bool, is_headless: bool, is_mobile: bool, has_pid: bool) -> Self {
        match self {
            Self::MotionCdp => Self::MotionCdp,
            Self::OsInput => Self::OsInput,
            Self::Auto => {
                if is_windows && !is_headless && !is_mobile && has_pid {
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
            "os_input" | "os-input" | "osinput" | "os" | "win32" => Ok(Self::OsInput),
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

/// Global lock serializing `SetForegroundWindow` + `SendInput` across parallel
/// automation workers sharing the host desktop.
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

    fn reset<'a>(&'a self, target: WindowTarget) -> DriverFuture<'a>;
}

#[cfg(windows)]
pub use win32::Win32InputDriver as OsInputDriver;

#[cfg(not(windows))]
#[derive(Debug, Default, Clone, Copy)]
pub struct OsInputDriver;

#[cfg(not(windows))]
impl OsInputDriver {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(windows))]
impl InputDriver for OsInputDriver {
    fn move_to<'a>(
        &'a self,
        _target: WindowTarget,
        _x: f64,
        _y: f64,
        _target_width: Option<f64>,
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input requires Windows")) })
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
        Box::pin(async { Err(anyhow::anyhow!("os_input requires Windows")) })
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
        Box::pin(async { Err(anyhow::anyhow!("os_input requires Windows")) })
    }

    fn wheel<'a>(
        &'a self,
        _target: WindowTarget,
        _x: f64,
        _y: f64,
        _delta_x: f64,
        _delta_y: f64,
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input requires Windows")) })
    }

    fn type_text<'a>(&'a self, _target: WindowTarget, _text: &'a str) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input requires Windows")) })
    }

    fn press_key<'a>(
        &'a self,
        _target: WindowTarget,
        _key: &'a str,
        _modifiers: &'a [String],
    ) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input requires Windows")) })
    }

    fn reset<'a>(&'a self, _target: WindowTarget) -> DriverFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("os_input requires Windows")) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_mode_from_str_and_serde_aliases() {
        assert_eq!("motion_cdp".parse::<ControlMode>().unwrap(), ControlMode::MotionCdp);
        assert_eq!("cdp".parse::<ControlMode>().unwrap(), ControlMode::MotionCdp);
        assert_eq!("os_input".parse::<ControlMode>().unwrap(), ControlMode::OsInput);
        assert_eq!("win32".parse::<ControlMode>().unwrap(), ControlMode::OsInput);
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
    fn auto_resolves_to_os_input_only_on_visible_windows_desktop() {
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
}
