"""Host machine introspection — logical CPU count, physical RAM and the
primary monitor resolution. Mirrors `host_logical_cores`, `host_ram_gb`,
`host_ram_bucket_gb` in `src-tauri/src/lib.rs` and the screen probing
the launcher does via `tauri::WebviewWindow::primary_monitor`.

All probes are best-effort: an `OSError` / parse failure returns `None`
(or the documented fallback) instead of raising.
"""
from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
from typing import Optional, Tuple


def host_os_name() -> str:
    """Canonical host OS name (`"Windows" | "macOS" | "Linux" | ""`)."""
    if sys.platform == "win32":
        return "Windows"
    if sys.platform == "darwin":
        return "macOS"
    if sys.platform.startswith("linux"):
        return "Linux"
    return ""


def host_logical_cores() -> int:
    """Logical CPU count (SMT threads). Falls back to 8 if `os.cpu_count`
    returns `None` — same fallback the launcher uses."""
    n = os.cpu_count()
    return int(n) if n and n > 0 else 8


def host_ram_gb() -> Optional[int]:
    """Physical RAM in GiB, best-effort per OS. None on failure."""
    try:
        if sys.platform == "darwin":
            out = subprocess.check_output(
                ["sysctl", "-n", "hw.memsize"],
                stderr=subprocess.DEVNULL, timeout=2.0,
            ).decode().strip()
            return int(int(out) // (1024 ** 3))
        if sys.platform.startswith("linux"):
            with open("/proc/meminfo", "r", encoding="utf-8") as f:
                for line in f:
                    if line.startswith("MemTotal:"):
                        kb = int(line.split()[1])
                        return int(kb // (1024 * 1024))
            return None
        if sys.platform == "win32":
            # Prefer PowerShell + CIM — wmic is deprecated on recent Windows.
            ps = shutil.which("powershell") or shutil.which("pwsh")
            if not ps:
                return None
            out = subprocess.check_output(
                [ps, "-NoProfile", "-Command",
                 "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory"],
                stderr=subprocess.DEVNULL, timeout=4.0,
            ).decode().strip()
            return int(int(out) // (1024 ** 3))
    except (OSError, ValueError, subprocess.SubprocessError):
        return None
    return None


def host_ram_bucket_gb() -> int:
    """Round host RAM to Chrome's `deviceMemory` bucket {8, 16, 32};
    None → 16 (launcher default)."""
    gb = host_ram_gb()
    if gb is None:
        return 16
    if gb >= 32:
        return 32
    if gb >= 16:
        return 16
    return 8


# ---- Primary monitor (width, height) ----

_MAC_RES_RE = re.compile(r"Resolution:\s*(\d+)\s*x\s*(\d+)")
_XRANDR_CUR_RE = re.compile(r"^\s*(\d+)x(\d+)[^\n]*\*", re.MULTILINE)


def host_screen_size() -> Optional[Tuple[int, int]]:
    """Primary monitor (width, height) in CSS pixels, or None on failure."""
    try:
        if sys.platform == "darwin":
            return _mac_screen_size()
        if sys.platform == "win32":
            return _windows_screen_size()
        if sys.platform.startswith("linux"):
            return _linux_screen_size()
    except Exception:
        return None
    return None


def _mac_screen_size() -> Optional[Tuple[int, int]]:
    # `system_profiler SPDisplaysDataType` reports panel resolution
    # (not the post-Retina desktop bounds), which is what the launcher's
    # primary_monitor() returns once it divides by scale_factor.
    try:
        out = subprocess.check_output(
            ["system_profiler", "SPDisplaysDataType"],
            stderr=subprocess.DEVNULL, timeout=4.0,
        ).decode()
    except (OSError, subprocess.SubprocessError):
        return None
    best: Optional[Tuple[int, int]] = None
    for m in _MAC_RES_RE.finditer(out):
        w, h = int(m.group(1)), int(m.group(2))
        if best is None or (w * h) > (best[0] * best[1]):
            best = (w, h)
    return best


def _enable_windows_dpi_awareness() -> None:
    """Enable per-monitor v2 DPI awareness before querying Win32 metrics/DPI."""
    import ctypes
    user32 = ctypes.windll.user32  # type: ignore[attr-defined]
    try:
        fn = user32.SetProcessDpiAwarenessContext
        fn.argtypes = [ctypes.c_void_p]
        fn.restype = ctypes.c_bool
        if fn(ctypes.c_void_p(-4)):  # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
            return
    except Exception:
        pass
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(2)  # type: ignore[attr-defined]
        return
    except Exception:
        pass
    try:
        user32.SetProcessDPIAware()
    except Exception:
        pass


def _windows_dpi_scale() -> Optional[float]:
    try:
        import ctypes
        _enable_windows_dpi_awareness()
        user32 = ctypes.windll.user32  # type: ignore[attr-defined]
        dpi: Optional[float] = None
        if hasattr(user32, "GetDpiForSystem"):
            raw = float(user32.GetDpiForSystem())
            if raw > 0:
                dpi = raw
        if dpi is None:
            gdi32 = ctypes.windll.gdi32  # type: ignore[attr-defined]
            hdc = user32.GetDC(0)
            if hdc:
                try:
                    raw = float(gdi32.GetDeviceCaps(hdc, 88))  # LOGPIXELSX
                    if raw > 0:
                        dpi = raw
                finally:
                    user32.ReleaseDC(0, hdc)
        if dpi is not None:
            return _round_scale(dpi / 96.0)
    except Exception:
        pass
    return None


def _windows_screen_size() -> Optional[Tuple[int, int]]:
    try:
        import ctypes
        _enable_windows_dpi_awareness()
        user32 = ctypes.windll.user32   # type: ignore[attr-defined]
        phys_w = int(user32.GetSystemMetrics(0))  # SM_CXSCREEN
        phys_h = int(user32.GetSystemMetrics(1))  # SM_CYSCREEN
        if phys_w > 0 and phys_h > 0:
            scale = _windows_dpi_scale() or 1.0
            return (max(1, int(round(phys_w / scale))), max(1, int(round(phys_h / scale))))
    except Exception:
        return None
    return None


def _linux_screen_size() -> Optional[Tuple[int, int]]:
    try:
        out = subprocess.check_output(
            ["xrandr", "--query"],
            stderr=subprocess.DEVNULL, timeout=4.0,
        ).decode()
    except (OSError, subprocess.SubprocessError):
        return None
    m = _XRANDR_CUR_RE.search(out)
    if m:
        return (int(m.group(1)), int(m.group(2)))
    return None


_MAC_UI_RE = re.compile(r"UI Looks like:\s*(\d+)\s*x\s*(\d+)")
_XFT_DPI_RE = re.compile(r"^Xft\.dpi:\s*([0-9]+(?:\.[0-9]+)?)", re.MULTILINE)


def _round_scale(value: float) -> Optional[float]:
    if value <= 0 or value > 8:
        return None
    if value != value:  # NaN
        return None
    return round(value, 2)


def host_screen_scale() -> Optional[float]:
    """Primary monitor scale factor (CSS DPR), best-effort per OS, or None on failure."""
    try:
        if sys.platform == "darwin":
            return _mac_screen_scale()
        if sys.platform == "win32":
            return _windows_screen_scale()
        if sys.platform.startswith("linux"):
            return _linux_screen_scale()
    except Exception:
        return None
    return None


def _mac_screen_scale() -> Optional[float]:
    try:
        out = subprocess.check_output(
            ["system_profiler", "SPDisplaysDataType"],
            stderr=subprocess.DEVNULL, timeout=4.0,
        ).decode()
    except (OSError, subprocess.SubprocessError):
        return None
    res = _MAC_RES_RE.search(out)
    ui = _MAC_UI_RE.search(out)
    if res and ui:
        phys_w = int(res.group(1))
        ui_w = int(ui.group(1))
        if phys_w > 0 and ui_w > 0:
            return _round_scale(phys_w / ui_w)
    if re.search(r"Retina", out, re.IGNORECASE):
        return 2.0
    if res:
        return 1.0
    return None


def _windows_screen_scale() -> Optional[float]:
    s = _windows_dpi_scale()
    if s is not None:
        return s
    return 1.0 if _windows_screen_size() is not None else None


def _linux_screen_scale() -> Optional[float]:
    for key in ("GDK_SCALE", "QT_SCALE_FACTOR"):
        raw = os.environ.get(key)
        if raw:
            try:
                s = _round_scale(float(raw))
                if s is not None:
                    return s
            except ValueError:
                pass
    try:
        out = subprocess.check_output(
            ["xrdb", "-query"],
            stderr=subprocess.DEVNULL, timeout=2.0,
        ).decode()
        m = _XFT_DPI_RE.search(out)
        if m:
            s = _round_scale(float(m.group(1)) / 96.0)
            if s is not None:
                return s
    except (OSError, ValueError, subprocess.SubprocessError):
        pass
    return 1.0 if _linux_screen_size() is not None else None
