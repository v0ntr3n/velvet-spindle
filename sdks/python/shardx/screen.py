"""Screen strategies — three modes that match what the launcher does
in `clamp_screen_to_real_display` (`src-tauri/src/lib.rs`):

* `"profile"`     — keep whatever the fingerprint claims.
* `"cap_to_host"` — macOS default. Scale `screen.*` and `window.*` down
  if the host monitor is smaller than the FP claim; no-op on size otherwise.
* `"use_host"`    — Win/Linux default. Overwrite `screen.*` with the host
  display, keeping/deriving taskbar insets by profile OS.

Non-profile modes sync `device_pixel_ratio` to the host scale when readable,
and in every mode a window bigger than its screen is fitted (`fit_window_to_screen`).
"""
from __future__ import annotations

import math
from typing import Any, Optional, Tuple

from . import host as _host
from .runtime import _normalize_platform, config_claims_mobile


def apply_screen_strategy(config: dict, mode: str) -> bool:
    """Mutate `config` in place per `mode`. Unknown modes are no-ops. A phone keeps
    the handset's screen in every mode, as in the launcher (#131). Returns True
    when a non-profile mode had a real host screen size available."""
    if config_claims_mobile(config):
        return False
    # No host info — every mode degrades to no-op rather than risk a wrong write.
    host = None if mode == "profile" else _host.host_screen_size()
    scale_fn = None if mode == "profile" else getattr(_host, "host_screen_scale", None)
    host_scale = scale_fn() if callable(scale_fn) else None
    return apply_screen_strategy_with_host(config, mode, host, host_scale)


def apply_screen_strategy_with_host(
    config: dict,
    mode: str,
    host: Optional[Tuple[int, int]],
    host_scale: Optional[float] = None,
) -> bool:
    """Mutate `config` in place using explicit `(host_w, host_h)` and `host_scale`.
    Returns True when `mode != "profile"` and `host` was provided."""
    if config_claims_mobile(config):
        return False
    applied_host = mode != "profile" and host is not None
    if host is not None:
        host_w, host_h = host
        if mode == "cap_to_host":
            _cap_to_host(config, host_w, host_h)
        elif mode == "use_host":
            _use_host(config, host_w, host_h)
    if mode != "profile" and host_scale is not None and math.isfinite(host_scale) and host_scale > 0:
        scr = config.get("screen")
        if isinstance(scr, dict):
            scr["device_pixel_ratio"] = host_scale
    fill_window_from_screen(config)
    fit_window_to_screen(config)
    return applied_host


def _int(v: Any) -> int:
    try:
        return int(v or 0)
    except (TypeError, ValueError):
        return 0


_DESKTOP_OUTER_HEIGHT_MARGIN = 2


def fill_window_from_screen(config: dict) -> bool:
    """Derive a desktop `window` block from `screen` when `window` is missing or
    names no positive outer dimensions — mirrors `fill_window_from_screen` in
    `src-tauri/src/launch.rs`. Preserves extra keys such as `keep_focus`."""
    if config_claims_mobile(config):
        return False
    scr = config.get("screen")
    if not isinstance(scr, dict):
        return False
    w, h = _int(scr.get("width")), _int(scr.get("height"))
    if w <= 0 or h <= 0:
        return False
    existing = config.get("window")
    if isinstance(existing, dict) and _int(existing.get("outer_width")) > 0 and _int(existing.get("outer_height")) > 0:
        return False
    raw_aw, raw_ah = _int(scr.get("avail_width")), _int(scr.get("avail_height"))
    avail_w = max(1, min(raw_aw if raw_aw > 0 else w, w))
    avail_h = max(1, min(raw_ah if raw_ah > 0 else h, h))
    outer_h = max(avail_h - _DESKTOP_OUTER_HEIGHT_MARGIN, 1)
    win = existing if isinstance(existing, dict) else _win(config)
    win["outer_width"] = avail_w
    win["outer_height"] = outer_h
    win["inner_width"] = avail_w
    win["inner_height"] = max(outer_h - 87, 1)
    return True


def real_screen_window_size(config: dict) -> Optional[Tuple[int, int]]:
    """Fitted landscape window size for `--window-size=W,H` when `--shardx-real-screen`
    is passed. Uses `window.outer_width`/`outer_height`, falling back to
    `screen.avail_width` x `screen.avail_height - 2` (`_DESKTOP_OUTER_HEIGHT_MARGIN`)."""
    win = config.get("window")
    if isinstance(win, dict):
        ow, oh = _int(win.get("outer_width")), _int(win.get("outer_height"))
        if ow > 0 and oh > 0:
            return (ow, oh)
    scr = config.get("screen")
    if isinstance(scr, dict):
        w, h = _int(scr.get("width")), _int(scr.get("height"))
        raw_aw, raw_ah = _int(scr.get("avail_width")), _int(scr.get("avail_height"))
        aw = min(raw_aw, w) if (raw_aw > 0 and w > 0) else (raw_aw if raw_aw > 0 else w)
        ah = min(raw_ah, h) if (raw_ah > 0 and h > 0) else (raw_ah if raw_ah > 0 else h)
        if aw > 0 and ah > 0:
            return (aw, max(ah - _DESKTOP_OUTER_HEIGHT_MARGIN, 1))
    return None


def fit_window_to_screen(config: dict) -> bool:
    """A window bigger than its screen's work area shrinks to fit (#215), as the launcher's
    `fit_window_to_screen`: outer within avail, inner within outer, the browser's chrome kept."""
    if config_claims_mobile(config):
        return False
    scr, win = config.get("screen"), config.get("window")
    if not isinstance(scr, dict) or not isinstance(win, dict):
        return False
    w, h = _int(scr.get("width")), _int(scr.get("height"))
    ow, oh = _int(win.get("outer_width")), _int(win.get("outer_height"))
    if w <= 0 or h <= 0 or ow <= 0 or oh <= 0:
        return False
    aw = min(a if (a := _int(scr.get("avail_width"))) > 0 else w, w)
    ah = min(a if (a := _int(scr.get("avail_height"))) > 0 else h, h)
    iw, ih = _int(win.get("inner_width")), _int(win.get("inner_height"))
    # A side that does not fit takes the size the launcher derives for it (avail_height - 2
    # avoids Windows 1.25x DPR +2 DIP round-trip overflow when avail_height % 4 == 0).
    max_oh = max(ah - _DESKTOP_OUTER_HEIGHT_MARGIN, 1)
    fit_ow = min(ow, aw)
    fit_oh = max_oh if oh > max_oh else oh

    def inner(i: int, outer: int, fitted: int) -> int:
        if i <= 0:
            return i
        shrunk = fitted - max(outer - i, 0) if fitted < outer else i
        return min(max(shrunk, 1), fitted)

    fit_iw, fit_ih = inner(iw, ow, fit_ow), inner(ih, oh, fit_oh)
    if (fit_ow, fit_oh, fit_iw, fit_ih) == (ow, oh, iw, ih):
        return False
    win["outer_width"], win["outer_height"] = fit_ow, fit_oh
    if iw > 0:
        win["inner_width"] = fit_iw
    if ih > 0:
        win["inner_height"] = fit_ih
    return True


def _scr(config: dict) -> dict:
    s = config.get("screen")
    if not isinstance(s, dict):
        s = {}
        config["screen"] = s
    return s


def _win(config: dict) -> dict:
    w = config.get("window")
    if not isinstance(w, dict):
        w = {}
        config["window"] = w
    return w


def _cap_to_host(config: dict, host_w: int, host_h: int) -> None:
    scr = config.get("screen")
    if not isinstance(scr, dict):
        return
    fp_w = int(scr.get("width") or 0)
    fp_h = int(scr.get("height") or 0)
    if fp_w <= 0 or fp_h <= 0:
        return
    if host_w >= fp_w and host_h >= fp_h:
        return  # host >= FP → keep curated FP screen (mac default)

    # Scale proportionally; keep aspect-ratio.
    ratio = min(host_w / fp_w, host_h / fp_h)
    new_w = max(1, int(round(fp_w * ratio)))
    new_h = max(1, int(round(fp_h * ratio)))

    fp_aw = int(scr.get("avail_width") or fp_w)
    fp_ah = int(scr.get("avail_height") or fp_h)
    new_aw = max(1, int(round(fp_aw * ratio)))
    new_ah = max(1, int(round(fp_ah * ratio)))

    scr["width"]  = new_w
    scr["height"] = new_h
    scr["avail_width"]  = new_aw
    scr["avail_height"] = new_ah

    win = config.get("window")
    if isinstance(win, dict):
        for k in ("outer_width", "inner_width"):
            v = win.get(k)
            if isinstance(v, (int, float)) and v > 0:
                win[k] = max(1, int(round(v * ratio)))
        for k in ("outer_height", "inner_height"):
            v = win.get(k)
            if isinstance(v, (int, float)) and v > 0:
                win[k] = max(1, int(round(v * ratio)))


def _windows_default_taskbar_height(config: dict) -> int:
    ch = config.get("client_hints") if isinstance(config.get("client_hints"), dict) else {}
    nav = config.get("navigator") if isinstance(config.get("navigator"), dict) else {}
    for raw in (ch.get("platform_version"), nav.get("platform_version")):
        if isinstance(raw, str) and raw.strip():
            head = raw.strip().split(".", 1)[0]
            if head.isdigit():
                return 48 if int(head) >= 13 else 40
            break
    return 40


def _use_host(config: dict, host_w: int, host_h: int) -> None:
    scr = _scr(config)
    fp_w = _int(scr.get("width"))
    fp_h = _int(scr.get("height"))
    fp_aw = _int(scr.get("avail_width"))
    fp_ah = _int(scr.get("avail_height"))
    inset_w = max(0, fp_w - fp_aw) if fp_w > 0 and fp_aw > 0 else 0
    inset_h = max(0, fp_h - fp_ah) if fp_h > 0 and fp_ah > 0 else 0
    nav = config.get("navigator")
    platform = str(nav.get("platform") or "") if isinstance(nav, dict) else ""
    if inset_h == 0 and platform.lower().startswith("win"):
        inset_h = _windows_default_taskbar_height(config)
    avail_w = max(1, host_w - inset_w)
    avail_h = max(1, host_h - inset_h)

    scr["width"]  = host_w
    scr["height"] = host_h
    scr["avail_width"]  = avail_w
    scr["avail_height"] = avail_h

    win = _win(config)
    outer_h = max(1, avail_h - _DESKTOP_OUTER_HEIGHT_MARGIN)
    win["outer_width"]  = avail_w
    win["outer_height"] = outer_h
    win["inner_width"]  = avail_w
    win["inner_height"] = max(1, outer_h - 87)


def default_mode_for(platform: str, mobile: bool = False) -> str:
    """Map `navigator.platform` to the launcher's default screen mode. A phone is
    "profile" whatever its platform says: an imported one can say plain "Linux"."""
    if mobile:
        return "profile"
    os_name = _normalize_platform(platform)
    if os_name == "macOS":
        return "cap_to_host"
    if os_name in ("Windows", "Linux"):
        return "use_host"
    return "profile"
