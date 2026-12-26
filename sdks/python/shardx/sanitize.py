"""Pre-launch / engine-boundary fingerprint sanitizer — parity port of
`sanitize_fingerprint_config()` in the desktop launcher and Node/Rust SDKs.

Guarantees that every profile reaching `chrome.exe` (including legacy saved
profiles, third-party imports, or raw upstream templates) satisfies all
anti-bot / Chromium 159 invariants without breaking idempotency.
"""
from __future__ import annotations

import math
from typing import Any, Optional

from .auto_resolve import align_speech_default_voice
from .languages import accept_language_header, chrome_languages
from .randomize import drop_windows11_webgpu_features, normalize_platform

# Margin subtracted from `screen.avail_height` when clamping desktop `window.outer_height`.
# Windows 1.25x host DPR DIP round-trip inflates non-maximized `outerHeight` by +1..+2 DIPs
# (`req % 4 in {0,3}` -> +2; `req % 4 in {1,2}` -> +1), so `avail_height - 2` guarantees
# `window.outerHeight <= screen.availHeight` across 1.0x..2.0x DPR for all `avail_height mod 4`.
DESKTOP_OUTER_HEIGHT_MARGIN = 2

# Desktop WebGPU compression prefix impossible on mobile Qualcomm Adreno GPUs.
ADRENO_DESKTOP_WEBGPU_PREFIX = "texture-compression-bc"

# Desktop WebGL compressed texture extensions impossible on mobile Qualcomm Adreno GPUs.
ADRENO_DESKTOP_WEBGL_EXTENSIONS: tuple[str, ...] = (
    "WEBGL_compressed_texture_s3tc",
    "WEBGL_compressed_texture_s3tc_srgb",
    "EXT_texture_compression_bptc",
    "EXT_texture_compression_rgtc",
)

# Default Chromium 159 GREASE brand/version backfilled on Android profiles that omit them.
ANDROID_GREASE_BRAND = "Not/A)Brand"
ANDROID_GREASE_VERSION = "8"
ANDROID_GREASE_FULL_VERSION = "8.0.0.0"

_INFINITY_STRINGS = frozenset({"infinity", "+infinity", "-infinity", "inf", "+inf", "-inf"})
_ADRENO_WEBGL_LOWER = frozenset(e.lower() for e in ADRENO_DESKTOP_WEBGL_EXTENSIONS)


def _as_finite_number(v: Any) -> Optional[float]:
    if isinstance(v, bool) or not isinstance(v, (int, float)):
        return None
    f = float(v)
    return f if math.isfinite(f) else None


def _as_int(v: Any) -> int:
    f = _as_finite_number(v)
    return int(f) if f is not None else 0


def _is_mobile_or_android(cfg: dict) -> bool:
    ch = cfg.get("client_hints")
    if isinstance(ch, dict):
        if ch.get("mobile") is True:
            return True
        if str(ch.get("platform") or "").strip().lower().startswith("android"):
            return True
    nav = cfg.get("navigator")
    if isinstance(nav, dict):
        if "android" in str(nav.get("user_agent") or "").lower():
            return True
        plat = nav.get("platform")
        if isinstance(plat, str) and normalize_platform(plat) == "Android":
            return True
    return False


def _is_linux_desktop(cfg: dict) -> bool:
    if _is_mobile_or_android(cfg):
        return False
    nav = cfg.get("navigator")
    if not isinstance(nav, dict):
        return False
    plat = nav.get("platform")
    if isinstance(plat, str) and normalize_platform(plat) == "Linux":
        return True
    ua = nav.get("user_agent")
    return isinstance(ua, str) and "x11; linux" in ua.lower()


def _is_windows_desktop(cfg: dict) -> bool:
    if _is_mobile_or_android(cfg):
        return False
    nav = cfg.get("navigator")
    if not isinstance(nav, dict):
        return False
    plat = nav.get("platform")
    if isinstance(plat, str) and normalize_platform(plat) == "Windows":
        return True
    ua = nav.get("user_agent")
    return isinstance(ua, str) and "windows nt" in ua.lower()


def _is_mac_desktop(cfg: dict) -> bool:
    if _is_mobile_or_android(cfg):
        return False
    nav = cfg.get("navigator")
    if not isinstance(nav, dict):
        return False
    plat = nav.get("platform")
    if isinstance(plat, str) and normalize_platform(plat) == "macOS":
        return True
    ua = nav.get("user_agent")
    return isinstance(ua, str) and "macintosh" in ua.lower()


def _is_adreno_gpu(cfg: dict) -> bool:
    gl = cfg.get("webgl")
    if isinstance(gl, dict):
        renderer = str(gl.get("renderer") or gl.get("unmasked_renderer") or "").lower()
        vendor = str(gl.get("vendor") or "").lower()
        if "adreno" in renderer or "qualcomm" in vendor:
            return True
    wgpu = cfg.get("webgpu")
    if isinstance(wgpu, dict):
        vendor = str(wgpu.get("vendor") or "").lower()
        arch = str(wgpu.get("architecture") or "").lower()
        if vendor == "qualcomm" or arch.startswith("adreno"):
            return True
    return False


def _is_desktop_battery_state(b: dict) -> bool:
    level = _as_finite_number(b.get("level"))
    ct = _as_finite_number(b.get("charging_time"))
    return b.get("charging") is True and level == 1.0 and ct == 0.0


def _is_non_laptop_desktop(cfg: dict) -> bool:
    if _is_mobile_or_android(cfg):
        return False
    if _is_mac_desktop(cfg):
        return True
    bat = cfg.get("battery")
    if not isinstance(bat, dict):
        return False
    if bat.get("laptop") is False:
        return True
    return bat.get("laptop") is not True and _is_desktop_battery_state(bat)


def _windows_major_version(cfg: dict) -> Optional[int]:
    ch = cfg.get("client_hints") if isinstance(cfg.get("client_hints"), dict) else {}
    nav = cfg.get("navigator") if isinstance(cfg.get("navigator"), dict) else {}
    for raw in (ch.get("platform_version"), nav.get("platform_version")):
        if isinstance(raw, str) and raw.strip():
            head = raw.strip().split(".", 1)[0]
            if head.isdigit():
                return int(head)
            return None
    return None


def windows_min_taskbar_height(cfg: dict) -> int:
    """Minimum Windows taskbar height: 48px on Windows 11 (major >= 13), 40px on Windows 10."""
    major = _windows_major_version(cfg)
    return 48 if (major is not None and major >= 13) else 40


def _is_desktop_adreno_webgl_ext(ext: Any) -> bool:
    if not isinstance(ext, str):
        return False
    lower = ext.lower()
    return lower.startswith("webgl_compressed_texture_s3tc") or lower in _ADRENO_WEBGL_LOWER


def sanitize_fingerprint_config(config: dict, *, host_os: Optional[str] = None) -> bool:
    """Mutate `config` in place to enforce all fingerprint integrity invariants.
    Idempotent: returns True if any field was modified, False otherwise."""
    if not isinstance(config, dict):
        return False
    changed = False
    mobile = _is_mobile_or_android(config)

    # 1. WebGPU: strip null limits, remove 0/0 subgroups (+ subgroup features), fix RDNA-2 (64,64)->(32,64),
    #    and strip Win11-only WebGPU features on Win10 profiles.
    wgpu = config.get("webgpu")
    if isinstance(wgpu, dict):
        limits = wgpu.get("limits")
        if isinstance(limits, dict):
            null_keys = [k for k, v in limits.items() if v is None]
            for k in null_keys:
                del limits[k]
                changed = True

        min_sg = _as_finite_number(wgpu.get("subgroupMinSize"))
        max_sg = _as_finite_number(wgpu.get("subgroupMaxSize"))
        if (min_sg is not None and min_sg <= 0) or (max_sg is not None and max_sg <= 0):
            if "subgroupMinSize" in wgpu:
                del wgpu["subgroupMinSize"]
                changed = True
            if "subgroupMaxSize" in wgpu:
                del wgpu["subgroupMaxSize"]
                changed = True
            feats = wgpu.get("features")
            if isinstance(feats, list):
                kept = [f for f in feats if f not in ("subgroups", "subgroup-size-control")]
                if len(kept) != len(feats):
                    feats[:] = kept
                    changed = True
        elif (
            isinstance(wgpu.get("architecture"), str)
            and wgpu["architecture"].lower() == "rdna-2"
            and min_sg == 64
            and max_sg == 64
        ):
            wgpu["subgroupMinSize"] = 32
            changed = True

    if drop_windows11_webgpu_features(config):
        changed = True

    # 2. Mobile Adreno: strip desktop WebGPU BC compression and desktop WebGL S3TC/BPTC/RGTC extensions.
    if mobile and _is_adreno_gpu(config):
        if isinstance(wgpu, dict) and isinstance(wgpu.get("features"), list):
            feats = wgpu["features"]
            kept = [
                f for f in feats
                if not (isinstance(f, str) and f.lower().startswith(ADRENO_DESKTOP_WEBGPU_PREFIX))
            ]
            if len(kept) != len(feats):
                feats[:] = kept
                changed = True
        gl = config.get("webgl")
        if isinstance(gl, dict):
            for key in ("extensions", "extensions_v2"):
                exts = gl.get(key)
                if isinstance(exts, list):
                    kept = [e for e in exts if not _is_desktop_adreno_webgl_ext(e)]
                    if len(kept) != len(exts):
                        exts[:] = kept
                        changed = True

    # 3. Mobile Android required metadata backfill: navigator.vendor, client_hints.grease_*,
    #    screen.color_gamut, navigator.languages / accept_language / icu_locale, and 60-voice speech.
    if mobile:
        nav = config.get("navigator")
        if not isinstance(nav, dict):
            nav = {}
            config["navigator"] = nav
        if not isinstance(nav.get("vendor"), str) or not nav["vendor"].strip():
            nav["vendor"] = "Google Inc."
            changed = True

        ch = config.get("client_hints")
        if not isinstance(ch, dict):
            ch = {}
            config["client_hints"] = ch
        if not isinstance(ch.get("grease_brand"), str) or not ch["grease_brand"].strip():
            ch["grease_brand"] = ANDROID_GREASE_BRAND
            changed = True
        if not isinstance(ch.get("grease_version"), str) or not ch["grease_version"].strip():
            ch["grease_version"] = ANDROID_GREASE_VERSION
            changed = True
        if not isinstance(ch.get("grease_full_version"), str) or not ch["grease_full_version"].strip():
            gv = str(ch["grease_version"]).strip() or ANDROID_GREASE_VERSION
            ch["grease_full_version"] = gv if "." in gv else f"{gv}.0.0.0"
            changed = True

        scr = config.get("screen")
        if isinstance(scr, dict) and (not isinstance(scr.get("color_gamut"), str) or not scr["color_gamut"].strip()):
            scr["color_gamut"] = "srgb"
            changed = True

        raw_lang = nav.get("language").strip() if isinstance(nav.get("language"), str) else ""
        if not raw_lang:
            nav["language"] = "en-US"
            effective_lang = "en-US"
            changed = True
        elif raw_lang.lower() == "auto":
            # Keep "auto" sentinel intact for pre-resolve callers while backfilling concrete defaults.
            effective_lang = "en-US"
        else:
            effective_lang = raw_lang

        langs = chrome_languages(effective_lang)
        if not isinstance(nav.get("languages"), list) or len(nav["languages"]) == 0:
            nav["languages"] = langs
            changed = True
        if not isinstance(nav.get("accept_language"), str) or not nav["accept_language"].strip():
            basis = nav["languages"] if (isinstance(nav.get("languages"), list) and all(isinstance(x, str) for x in nav["languages"])) else langs
            nav["accept_language"] = accept_language_header(basis)
            changed = True
        if not isinstance(config.get("icu_locale"), str) or not config["icu_locale"].strip():
            config["icu_locale"] = effective_lang
            changed = True

        speech = config.get("speech")
        has_voices = isinstance(speech, dict) and isinstance(speech.get("voices"), list) and len(speech["voices"]) > 0
        if not has_voices:
            if raw_lang.lower() == "auto":
                nav["language"] = effective_lang
                try:
                    if align_speech_default_voice(config, host_os=host_os):
                        changed = True
                finally:
                    nav["language"] = raw_lang
            elif align_speech_default_voice(config, host_os=host_os):
                changed = True

    # Align speech voices whenever concrete navigator.language + voices exist.
    if align_speech_default_voice(config, host_os=host_os):
        changed = True

    # 4. Float32 DPR noise rounding (e.g. 2.549999952316284 -> 2.55; preserves exact 1.0625 / 2.625).
    scr = config.get("screen")
    if isinstance(scr, dict):
        dpr = _as_finite_number(scr.get("device_pixel_ratio"))
        if dpr is not None and dpr > 0:
            rounded = round(dpr, 4)
            if abs(rounded - dpr) > 1e-12:
                scr["device_pixel_ratio"] = int(rounded) if rounded.is_integer() else rounded
                changed = True

    # 5. Battery "Infinity" string cleanup & ignored connection.save_data strip.
    bat = config.get("battery")
    if isinstance(bat, dict):
        for key in ("charging_time", "discharging_time"):
            val = bat.get(key)
            if isinstance(val, str) and val.strip().lower() in _INFINITY_STRINGS:
                bat[key] = None
                changed = True
            elif isinstance(val, float) and not math.isfinite(val):
                bat[key] = None
                changed = True

    conn = config.get("connection")
    if isinstance(conn, dict) and "save_data" in conn:
        del conn["save_data"]
        changed = True

    # 6. Clamp navigator.max_touch_points = 0 on non-laptop desktop profiles.
    nav = config.get("navigator")
    if isinstance(nav, dict) and _is_non_laptop_desktop(config):
        mtp = _as_finite_number(nav.get("max_touch_points"))
        if mtp is not None and mtp > 0:
            nav["max_touch_points"] = 0
            changed = True

    # 7. Enforce webauthn.uvpa = False on Linux desktop profiles.
    if _is_linux_desktop(config):
        wa = config.get("webauthn")
        if not isinstance(wa, dict):
            wa = {}
            config["webauthn"] = wa
        if wa.get("uvpa") is not False:
            wa["uvpa"] = False
            changed = True

    # 8. Enforce OS taskbar/Dock insets and window.outer_* <= screen.avail_* geometry invariants.
    if isinstance(scr, dict):
        w = _as_int(scr.get("width"))
        h = _as_int(scr.get("height"))
        if w > 0 and h > 0:
            raw_aw = _as_int(scr.get("avail_width"))
            aw = min(raw_aw, w) if raw_aw > 0 else w
            if raw_aw > w or ("avail_width" in scr and raw_aw <= 0):
                scr["avail_width"] = aw
                changed = True

            avail_top = _as_int(scr.get("avail_top"))
            if avail_top < 0 or avail_top >= h:
                avail_top = 0
                scr["avail_top"] = 0
                changed = True

            raw_ah = _as_int(scr.get("avail_height"))
            ah = min(raw_ah, h) if raw_ah > 0 else h
            if raw_ah > h or ("avail_height" in scr and raw_ah <= 0):
                scr["avail_height"] = ah
                changed = True

            if not mobile:
                if _is_windows_desktop(config):
                    min_taskbar = windows_min_taskbar_height(config)
                    if h - ah < min_taskbar:
                        ah = max(1, h - min_taskbar)
                        scr["avail_height"] = ah
                        if "avail_width" not in scr:
                            scr["avail_width"] = aw
                        changed = True
                elif _is_mac_desktop(config):
                    if avail_top < 24:
                        avail_top = 25
                        scr["avail_top"] = avail_top
                        changed = True
                    if avail_top + ah >= h:
                        ah = max(1, h - avail_top - 56)
                        scr["avail_height"] = ah
                        if "avail_width" not in scr:
                            scr["avail_width"] = aw
                        changed = True
                elif _is_linux_desktop(config):
                    if h - ah < 24:
                        ah = max(1, h - 32)
                        scr["avail_height"] = ah
                        if "avail_width" not in scr:
                            scr["avail_width"] = aw
                        changed = True

            win = config.get("window")
            if isinstance(win, dict):
                ow = _as_int(win.get("outer_width"))
                oh = _as_int(win.get("outer_height"))
                if ow > 0 and oh > 0:
                    max_outer_h = ah if mobile else max(1, ah - DESKTOP_OUTER_HEIGHT_MARGIN)
                    fit_ow = min(ow, aw)
                    fit_oh = min(oh, max_outer_h)
                    iw = _as_int(win.get("inner_width"))
                    ih = _as_int(win.get("inner_height"))

                    def _clamp_inner(inner: int, outer: int, fitted: int) -> int:
                        if inner <= 0:
                            return inner
                        shrunk = fitted - max(outer - inner, 0) if fitted < outer else inner
                        return min(max(shrunk, 1), fitted)

                    fit_iw = _clamp_inner(iw, ow, fit_ow)
                    fit_ih = _clamp_inner(ih, oh, fit_oh)
                    if fit_ow != ow:
                        win["outer_width"] = fit_ow
                        changed = True
                    if fit_oh != oh:
                        win["outer_height"] = fit_oh
                        changed = True
                    if iw > 0 and fit_iw != iw:
                        win["inner_width"] = fit_iw
                        changed = True
                    if ih > 0 and fit_ih != ih:
                        win["inner_height"] = fit_ih
                        changed = True

    return changed
