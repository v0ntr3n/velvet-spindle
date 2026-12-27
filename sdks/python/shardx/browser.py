"""Browser launch + lifecycle. Spawns the ShardX engine with the same
spoofing flags the desktop launcher uses, plus pre-launch:

  • resolve_auto_fields  — fill timezone/language/geolocation from a
    live geo lookup through the bound proxy.
  • apply_screen_strategy — cap to host monitor (macOS) or replace with
    the host monitor (Win/Linux), matching the launcher's
    `clamp_screen_to_real_display` / `--shardx-real-screen` switch.
  • probe_udp_reach      — decide QUIC + WebRTC policy from a live probe
    (SOCKS5 UDP_ASSOCIATE, HTTP bound UDP): QUIC on either family,
    WebRTC relay on IPv4 (#179).
  • probe_tls            — TLS to an HTTP proxy on the same port, its
    certificate checked by the ShardX roots; with `proxy_tls` auto the
    engine gets `https://` when it passed.
  • ensure_widevine      — the Widevine CDM from Google, put into the
    profile's user-data-dir before the engine starts.
"""
from __future__ import annotations

import base64
import copy
import json
import math
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Mapping, Optional, Sequence, Union

from .auto_resolve import align_speech_default_voice, has_auto_fields, profile_os_name, resolve_auto_fields
from .geo import GeoInfo
from .profile import Profile, apply_real_gpu, user_data_dir as _user_data_dir
from .engine_caps import checks_proxy_roots
from .proxy import ParsedProxy, UdpReach, parse_proxy, probe_proxy, proxy_tls_args
from .randomize import normalize_platform, settle_platform_version
from .runtime import (Runtime, adopt_library_fields, apply_apple_webgpu_features, apply_chrome_brand,
                      apply_engine_version, default_launcher_config_dir, wait_profile_released)
from .sanitize import sanitize_fingerprint_config
from .screen import apply_screen_strategy, default_mode_for, real_screen_window_size
from .widevine import ensure_widevine, harvest_widevine, install_widevine, seed_widevine_from_launcher

_IANA_TZ_RE = re.compile(r"^(?:UTC|GMT|[A-Za-z][A-Za-z0-9_+-]*(?:/[A-Za-z0-9_+-]+)+)$", re.ASCII)


def valid_iana_timezone(tz: object) -> bool:
    """Whether `tz` is a valid concrete IANA timezone safe for child process `TZ` env."""
    if not isinstance(tz, str):
        return False
    trimmed = tz.strip()
    if not trimmed or len(trimmed) > 64 or trimmed.lower() == "auto" or ".." in trimmed:
        return False
    return bool(_IANA_TZ_RE.match(trimmed))


def build_browser_env(
    config: dict,
    base_env: Optional[Mapping[str, str]] = None,
    user_env: Optional[Mapping[str, str]] = None,
) -> dict[str, str]:
    """Build the child browser process environment. When `config["timezone"]` is a
    valid concrete IANA timezone, sets `TZ=<tz>` so POSIX `localtime()` /
    `document.lastModified` agrees with ICU/V8 `getTimezoneOffset()`, unless the
    caller explicitly supplied `TZ` in `user_env`."""
    out = dict(os.environ if base_env is None else base_env)
    caller_set_tz = user_env is not None and "TZ" in user_env
    if not caller_set_tz:
        raw_tz = config.get("timezone")
        if isinstance(raw_tz, str) and valid_iana_timezone(raw_tz):
            out["TZ"] = raw_tz.strip()
    if user_env:
        out.update(user_env)
    return out


_NOISE_DEFAULT = {
    "canvas":       {"enabled": False, "seed": 0},
    "webgl":        {"enabled": False, "seed": 0, "intensity": 0},
    "audio":        {"enabled": False, "seed": 0},
    "client_rects": {"enabled": False, "seed": 0, "max_offset": 0},
    "sensors":      {"enabled": False, "seed": 0},
    "fonts":        {"enabled": False, "seed": 0},
}


def _noise_seed(profile_id: str, slot: str) -> int:
    """Deterministic non-zero 32-bit FNV-1a of `<id>::<slot>`."""
    h = 2166136261
    for b in f"{profile_id}::{slot}".encode():
        h = ((h ^ b) * 16777619) & 0xFFFFFFFF
    return h or 1


def apply_noise_seeds(config: dict, profile_id: str) -> None:
    """Add the default noise block when absent, then fill any seed-0 vector
    with a stable per-profile value — without it every profile would share
    seed 0 and produce an identical canvas/audio/WebGL fingerprint."""
    noise = config.get("noise")
    if not isinstance(noise, dict):
        noise = {k: dict(v) for k, v in _NOISE_DEFAULT.items()}
        config["noise"] = noise
    for slot, block in noise.items():
        if isinstance(block, dict) and not block.get("seed"):
            block["seed"] = _noise_seed(profile_id, slot)


def _current_host_os() -> str:
    if sys.platform == "win32":
        return "Windows"
    if sys.platform == "darwin":
        return "macOS"
    if sys.platform.startswith("linux"):
        return "Linux"
    return ""


def engine_config(config: dict, *, host_os: Optional[str] = None) -> dict:
    """The profile config as the engine reads it, mirroring `engine_config()` in
    `src-tauri/src/launch.rs`: strips `_meta`, omits `media_devices` on same-OS
    desktop launches unless `_meta.media_devices_custom` is True (so Chromium
    uses native OS enumeration), strips `ui_language` unless explicitly
    `"profile"`, and runs `sanitize_fingerprint_config()`. Returns a deep copy
    without mutating `config`."""
    raw = copy.deepcopy(config)
    meta = raw.get("_meta")
    media_devices_custom = isinstance(meta, dict) and meta.get("media_devices_custom") is True
    raw.pop("_meta", None)
    profile_os = profile_os_name(raw)
    norm_host_os = normalize_platform(host_os) if host_os is not None else _current_host_os()
    is_mobile = profile_os == "Android"
    if not is_mobile and profile_os and norm_host_os and profile_os == norm_host_os and not media_devices_custom:
        raw.pop("media_devices", None)
    if raw.get("ui_language") != "profile":
        raw.pop("ui_language", None)
    sanitize_fingerprint_config(raw, host_os=host_os)
    return raw


SHADER_CACHE_SUBDIRS: tuple[str, ...] = (
    "GPUPersistentCache",
    "Default/DawnWebGPUCache",
    "Default/DawnGraphiteCache",
    "Default/GPUCache",
)

SHADER_CACHE_META_FILE = "meta.json"


def _is_os_litter(name: str) -> bool:
    return name.startswith("._") or name in (".DS_Store", "Thumbs.db", "desktop.ini")


def _ignore_os_litter(_dir: str, names: list[str]) -> set[str]:
    return {n for n in names if _is_os_litter(n)}


def prewarm_gpu_shader_cache_from(
    cache_dir: Union[str, Path],
    udd: Union[str, Path],
    engine_version: str,
    engine_build: str,
) -> int:
    """Seed missing GPU/Dawn shader cache subdirs from `cache_dir` into `<udd>`
    when `meta.json` matches `(engine_version, engine_build)`. Never overwrites
    existing subdirs in `<udd>`. Returns the count of subdirs seeded (fail-soft)."""
    try:
        src_root = Path(cache_dir)
        udd_root = Path(udd)
        if not src_root.is_dir():
            return 0
        meta_path = src_root / SHADER_CACHE_META_FILE
        if not meta_path.is_file():
            return 0
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        if not isinstance(meta, dict):
            return 0
        if meta.get("engine_version") != engine_version or meta.get("engine_build") != engine_build:
            return 0
        seeded = 0
        for rel in SHADER_CACHE_SUBDIRS:
            parts = rel.split("/")
            src = src_root.joinpath(*parts)
            if not src.is_dir():
                continue
            dst = udd_root.joinpath(*parts)
            if dst.exists():
                continue
            try:
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copytree(src, dst, symlinks=False, ignore=_ignore_os_litter)
                seeded += 1
            except Exception:
                shutil.rmtree(dst, ignore_errors=True)
        return seeded
    except Exception:
        return 0


def prewarm_gpu_shader_cache(
    udd: Union[str, Path],
    engine_version: str,
    engine_build: str,
    cache_dirs: Sequence[Union[str, Path]],
) -> int:
    """Fail-soft pre-warm from the first matching GPU shader cache dir."""
    for d in cache_dirs:
        n = prewarm_gpu_shader_cache_from(d, udd, engine_version, engine_build)
        if n > 0:
            return n
    return 0


def _format_device_scale_factor(config: dict) -> Optional[str]:
    """Format `screen.device_pixel_ratio` cleanly (e.g. `1`, `1.25`, `2`, `2.8125`) when finite and > 0."""
    scr = config.get("screen")
    if not isinstance(scr, dict):
        return None
    raw = scr.get("device_pixel_ratio")
    if isinstance(raw, bool) or not isinstance(raw, (int, float)):
        return None
    dpr = float(raw)
    if not math.isfinite(dpr) or dpr <= 0.0:
        return None
    s = f"{dpr:.6f}".rstrip("0").rstrip(".")
    if not s or s in ("0", "-0"):
        return str(dpr)
    return s


def build_launch_args(
    *,
    binary_path: Union[str, Path],
    profile: Profile,
    fp_file: Union[str, Path],
    udd: Union[str, Path],
    use_real_screen: bool,
    use_real_gpu: bool,
    cdp: bool = False,
    zero_cdp: bool = False,
    headless: Union[bool, str] = False,
    lean: bool = False,
    android_media: bool = False,
    hide_profile_name: bool = False,
    camera: bool = True,
    proxy_arg: Optional[str] = None,
    proxy_tls_flags: Optional[Sequence[str]] = None,
    quic_enabled: bool = False,
    webrtc_mode: str = "auto",
    webrtc_public_ip: Optional[str] = None,
    x11: bool = False,
    extra_args: Optional[Sequence[str]] = None,
    bus_port: Optional[int] = None,
    bus_token: Optional[str] = None,
    sync_profile: Optional[str] = None,
) -> list[str]:
    """Pure launch-flag builder mirroring `command_line` in `src-tauri/src/launch.rs`."""
    extra = list(extra_args) if extra_args else []
    argv: list[str] = [
        str(binary_path),
        f"--fingerprint-profile={fp_file}",
        f"--user-data-dir={udd}",
        "--no-first-run",
    ]
    # A Linux profile keeps navigator.gpu and answers the adapter request
    # with nothing, as Chrome on Linux does; real_gpu keeps host WebGPU enabled.
    # Chromium 159 honors `--disable-features=WebGPUService` (makes requestAdapter()
    # return null while preserving WebGL).
    disable_webgpu = not use_real_gpu and not profile.has_webgpu and not profile.claims_linux_desktop
    if camera:
        argv.append("--shardx-camera")
    if android_media and profile.claims_mobile:
        argv.append("--shardx-android-media")
    enable_cdp = bool(cdp) and not bool(zero_cdp)
    if hide_profile_name:
        argv.append("--shardx-hide-profile-name")
    if not headless and not enable_cdp:
        argv.append("--hide-crash-restore-bubble")
    # Engine-side real-screen switch only fires when host screen size was resolved
    # under use_host, and is paired with explicit landscape --window-size so
    # Chromium does not fall back to a portrait default window.
    if use_real_screen:
        argv.append("--shardx-real-screen")
        if not any(a.startswith("--window-size") for a in extra):
            win_size = real_screen_window_size(profile.config)
            if win_size is not None:
                argv.append(f"--window-size={win_size[0]},{win_size[1]}")
    # Keep JS devicePixelRatio, ResizeObserver devicePixelContentBoxSize, and
    # HTTP Accept-CH: DPR / Sec-CH-DPR consistent with the profile's DPR.
    if not any(
        a == "--force-device-scale-factor" or a.startswith("--force-device-scale-factor=")
        for a in extra
    ):
        dpr = _format_device_scale_factor(profile.config)
        if dpr is not None:
            argv.append(f"--force-device-scale-factor={dpr}")
    if proxy_arg:
        argv.append(f"--proxy-server={proxy_arg}")
        if proxy_tls_flags:
            argv += list(proxy_tls_flags)
        argv.append("--enable-quic" if quic_enabled else "--disable-quic")
    if webrtc_mode == "block":
        argv += ["--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
                 "--shardx-webrtc-policy=block"]
    elif webrtc_mode == "tcp_only":
        argv += ["--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
                 "--shardx-webrtc-policy=tcp_only"]
        # `webrtc_public_ip` is intentionally ignored: emitting `--shardx-webrtc-public-ip`
        # causes fabricated `srflx` ICE candidates for `.invalid` STUN hosts.
        _ = webrtc_public_ip
    if enable_cdp:
        # Gates the Motion domain, which every synthesised click and
        # keystroke goes through. `--remote-allow-origins=*` is intentionally
        # omitted so web pages cannot connect cross-origin to the ephemeral CDP
        # port while local CDP clients (no Origin header) still connect cleanly.
        argv += [
            "--remote-debugging-port=0",
            "--shardx-automation",
        ]
    if not isinstance(bus_port, bool) and isinstance(bus_port, int) and 1 <= bus_port <= 65535:
        argv.append(f"--shardx-bus=127.0.0.1:{bus_port}")
        argv.append(f"--shardx-bus-token={bus_token or ''}")
        argv.append(f"--shardx-sync-profile={sync_profile or profile.id}")
    # "light": headless in one process (about
    # half the memory; a page crash closes the browser). lean: a window
    # without the spare tab process, Gemini and preloaded popups.
    if headless:
        argv.append("--headless=new")
        if headless == "light":
            argv.append("--shardx-light")
    elif lean:
        argv.append("--shardx-lean")
    # Pin X11 (XWayland under Wayland) when DISPLAY is set on Linux, matching launch.rs.
    if x11 and not any(a.startswith("--ozone-platform") for a in extra):
        argv.append("--ozone-platform=x11")
    if extra:
        argv += extra
    # Merge WebGPUService into the final --disable-features=... switch so
    # operator extra_args cannot override it (Chromium honors only the last one).
    if disable_webgpu:
        _merge_disable_feature(argv, "WebGPUService")
    return argv


def _merge_disable_feature(argv: list[str], feature: str) -> None:
    prefix = "--disable-features="
    for i in range(len(argv) - 1, -1, -1):
        if argv[i].startswith(prefix):
            existing = [s.strip() for s in argv[i][len(prefix):].split(",") if s.strip()]
            if feature not in existing:
                existing.append(feature)
            argv[i] = prefix + ",".join(existing)
            return
    argv.append(prefix + feature)


def _close_over_cdp(ws_url: str, timeout: float = 2.0) -> bool:
    """Ask the browser to quit with CDP `Browser.close`, the way the launcher
    closes a profile: it writes out what pages saved and exits, where a signal
    on Windows ends it on the spot (#130). One masked text frame over a plain
    socket, so no WebSocket package is needed. True when the request went out."""
    u = urllib.parse.urlparse(ws_url)
    try:
        with socket.create_connection((u.hostname, u.port), timeout=timeout) as s:
            key = base64.b64encode(os.urandom(16)).decode()
            s.sendall(
                f"GET {u.path} HTTP/1.1\r\nHost: {u.hostname}:{u.port}\r\nUpgrade: websocket\r\n"
                f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode()
            )
            if not s.recv(1024).startswith(b"HTTP/1.1 101"):
                return False
            payload = b'{"id":1,"method":"Browser.close"}'
            mask = os.urandom(4)
            s.sendall(bytes([0x81, 0x80 | len(payload)]) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))
            return True
    except OSError:
        return False


@dataclass
class BrowserSession:
    pid: int
    user_data_dir: Path
    cdp_url: Optional[str]
    process: subprocess.Popen = field(repr=False)
    proxy_udp_ms: Optional[float] = None
    quic_enabled: bool = False
    webrtc_mode: str = "auto"
    geo: Optional[GeoInfo] = None
    # TLS to the proxy: the engine got `https://`.
    proxy_tls: bool = False
    zero_cdp: bool = False
    _stopped: bool = field(default=False, repr=False)

    def stop(self, timeout: float = 5.0) -> None:
        """Closes the browser and returns once it has let go of the profile."""
        if self._stopped:
            return
        self._stopped = True
        try:
            self._end(timeout)
        finally:
            # Chromium started elevated on Windows restarts itself without admin rights, so the
            # browser holding the profile is not always our process (as the launcher's watch_lock).
            wait_profile_released(self.user_data_dir, timeout)

    def _end(self, timeout: float) -> None:
        try:
            # A session with CDP is closed the way the launcher closes it; the
            # signals below are what is left when that is not possible.
            if self.cdp_url and _close_over_cdp(self.cdp_url):
                try:
                    self.process.wait(timeout=timeout)
                    return
                except subprocess.TimeoutExpired:
                    pass
            if self.process.poll() is not None:
                return
            if sys.platform == "win32":
                self.process.terminate()
            else:
                self.process.send_signal(signal.SIGTERM)
            try:
                self.process.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                if self.process.poll() is None:
                    self.process.kill()
                try:
                    self.process.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass
        except (ProcessLookupError, OSError):
            pass

    def __enter__(self) -> "BrowserSession":
        return self

    def __exit__(self, *exc) -> None:
        self.stop()


class Browser:
    """Resolves the engine binary + assembles the launch command line."""

    def __init__(self, runtime: Runtime):
        self.runtime = runtime

    def launch(
        self,
        profile: Profile,
        *,
        proxy: Optional[str] = None,
        cdp: bool = False,
        zero_cdp: bool = False,
        headless: Union[bool, str] = False,   # True | False | "light"
        lean: bool = False,                    # a window without the browser's idle pages
        extra_args: Optional[list[str]] = None,
        android_media: bool = False,
        hide_profile_name: bool = False,       # no name in the address bar / window title
        camera: bool = True,                   # virtual camera (--shardx-camera); False opts out
        real_gpu: bool = False,                # pass through real host GPU (strip webgl/webgpu)
        env: Optional[dict[str, str]] = None,
        webrtc: str = "auto",                  # "auto" | "block" | "tcp_only"
        webrtc_public_ip: Optional[str] = None,
        quic: Optional[bool] = None,           # None = auto-decide from UDP probe
        proxy_tls: Optional[bool] = None,      # HTTP proxy: None = TLS when the check passes and the engine can
        screen_mode: Optional[str] = None,     # "profile" | "cap_to_host" | "use_host"
        probe_timeout: float = 6.0,
        user_data_dir: Optional[str | Path] = None,
        bus_port: Optional[int] = None,
        bus_token: Optional[str] = None,
        sync_profile: Optional[str] = None,
    ) -> BrowserSession:
        # Auto-install on first use (high-level ShardX.launch already does
        # this; the call is here too so low-level Browser.launch users
        # don't have to remember).
        if headless not in (True, False, "light"):
            raise ValueError(f'headless must be True, False or "light", not {headless!r}')
        self.runtime.install()

        parsed: Optional[ParsedProxy] = parse_proxy(proxy) if proxy else None

        # ---- pre-launch: UDP probe + TLS choice, auto-resolve, screen strategy ------
        # SOCKS5 relays UDP by UDP_ASSOCIATE, an HTTP proxy by bound UDP, in TLS or not.
        reach = UdpReach()
        use_tls = False
        route: Optional[ParsedProxy] = parsed
        if parsed is not None:
            sticky = self.runtime.proxy_tls_sticky_path
            # An engine without the ShardX proxy roots refuses https:// to our proxy: plain for it.
            engine_tls = checks_proxy_roots(self.runtime.binary_path)
            reach, use_tls, tls = probe_proxy(parsed, proxy_tls, probe_timeout, sticky, engine_tls=engine_tls)
            if tls is not None and tls.error and (use_tls or proxy_tls):
                print(f"[shardx] TLS to proxy {parsed.host}: {tls.error}", file=sys.stderr, flush=True)
            if reach.error and not (tls is not None and reach.error == tls.error):
                print(f"[shardx] UDP probe failed for proxy {parsed.host}: {reach.error}", file=sys.stderr, flush=True)
            # With TLS the SDK's own requests (geo, Widevine) go to the proxy over TLS too.
            if use_tls:
                route = parsed.via_tls(sticky)

        geo: Optional[GeoInfo] = None
        if has_auto_fields(profile.config):
            geo = resolve_auto_fields(profile.config, route)

        # A phone keeps its own screen whatever the option says, as in the launcher (#131).
        mode = "profile" if profile.claims_mobile else (screen_mode or default_mode_for(profile.platform))
        applied_host = apply_screen_strategy(profile.config, mode)
        use_real_screen = mode == "use_host" and applied_host
        proxy_udp_ms: Optional[float] = reach.ms
        quic_enabled = quic if quic is not None else (parsed is not None and reach.quic)
        webrtc_mode = webrtc
        if webrtc_mode == "auto" and parsed is not None and not reach.webrtc:
            webrtc_mode = "tcp_only"

        # ---- profile + udd ---------------------------------------------
        udd_base = Path(user_data_dir).resolve() if user_data_dir else None
        udd = _user_data_dir(self.runtime, profile.id, base=udd_base)
        print(f"[shardx] profile '{profile.id}' → {udd}", flush=True)
        # Keep the spoofed Chrome version coherent with the installed engine,
        # regardless of where the profile config came from (library / file / dict).
        apply_engine_version(
            profile.config,
            self.runtime.chromium_version,
            self.runtime.grease_brand,
            self.runtime.grease_version,
            self.runtime.tls,
            self.runtime.claimed_chromium_version(profile.platform, profile.claims_mobile),
        )
        adopt_library_fields(profile.config, self.runtime.fingerprints_dir)
        apply_apple_webgpu_features(profile.config)
        settle_platform_version(profile.config)
        if profile.claims_mobile:
            apply_chrome_brand(profile.config)
        use_real_gpu = bool(real_gpu) or profile.uses_real_gpu
        if use_real_gpu:
            apply_real_gpu(profile.config)
        align_speech_default_voice(profile.config)
        apply_noise_seeds(profile.config, profile.id)
        sanitize_fingerprint_config(profile.config)
        fp_file = udd / "fingerprint.json"
        fp_file.write_text(json.dumps(engine_config(profile.config)), encoding="utf-8")

        # Widevine from Google before the first start, through this profile's proxy:
        # Chrome ships with its CDM and this engine does not. Fail-soft seed from
        # the launcher's shared cache first if present.
        cdm = self.runtime.widevine_cache_dir
        launcher_cdm = default_launcher_config_dir() / "widevine-cdm"
        seed_widevine_from_launcher(cdm, launcher_cdm)
        ensure_widevine(cdm, self.runtime.chromium_version, route)
        # Keep a newer CDM the engine fetched for itself, then hand the cached one to this profile.
        try:
            harvest_widevine(cdm, udd)
        except Exception as e:
            print(f"[shardx] Widevine harvest skipped: {e}", file=sys.stderr, flush=True)
        widevine_installed = None
        try:
            widevine_installed = install_widevine(cdm, udd)
        except Exception as e:
            print(f"[shardx] Widevine not put in place: {e}", file=sys.stderr, flush=True)
        if widevine_installed is None:
            try:
                install_widevine(launcher_cdm, udd)
            except Exception:
                pass
        # Fail-soft GPU/Dawn shader cache pre-warm if harvested by SDK or launcher.
        prewarm_gpu_shader_cache(
            udd,
            self.runtime.chromium_version,
            self.runtime.engine_build,
            (self.runtime.gpu_shader_cache_dir, default_launcher_config_dir() / "gpu-shader-cache"),
        )

        proc_env = build_browser_env(profile.config, os.environ, env)
        x11 = sys.platform.startswith("linux") and bool(proc_env.get("DISPLAY"))
        enable_cdp = bool(cdp) and not bool(zero_cdp)
        if enable_cdp:
            (udd / "DevToolsActivePort").unlink(missing_ok=True)

        argv = build_launch_args(
            binary_path=self.runtime.binary_path,
            profile=profile,
            fp_file=fp_file,
            udd=udd,
            use_real_screen=use_real_screen,
            use_real_gpu=use_real_gpu,
            cdp=cdp,
            zero_cdp=zero_cdp,
            headless=headless,
            lean=lean,
            android_media=android_media,
            hide_profile_name=hide_profile_name,
            camera=camera,
            proxy_arg=route.to_arg() if parsed is not None and route is not None else None,
            proxy_tls_flags=proxy_tls_args(self.runtime.proxy_tls_sticky_path) if (parsed is not None and use_tls) else None,
            quic_enabled=quic_enabled,
            webrtc_mode=webrtc_mode,
            x11=x11,
            extra_args=extra_args,
            bus_port=bus_port,
            bus_token=bus_token,
            sync_profile=sync_profile,
        )

        try:
            proc = subprocess.Popen(
                argv,
                env=proc_env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                start_new_session=(sys.platform != "win32"),
            )
        except OSError as exc:
            raise RuntimeError(
                f"Failed to launch ShardX browser binary {self.runtime.binary_path}: {exc}"
            ) from exc

        try:
            cdp_url = _read_cdp_endpoint(udd, timeout=15.0, proc=proc) if enable_cdp else None
        except BaseException:
            try:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        try:
                            proc.wait(timeout=2.0)
                        except subprocess.TimeoutExpired:
                            pass
            except OSError:
                pass
            wait_profile_released(udd, 5.0)
            raise

        return BrowserSession(
            pid=proc.pid,
            user_data_dir=udd,
            cdp_url=cdp_url,
            process=proc,
            proxy_udp_ms=proxy_udp_ms,
            proxy_tls=use_tls,
            quic_enabled=quic_enabled,
            webrtc_mode=webrtc_mode,
            geo=geo,
            zero_cdp=bool(zero_cdp),
        )


def _read_cdp_endpoint(
    udd: Path,
    timeout: float,
    proc: Optional[subprocess.Popen] = None,
) -> Optional[str]:
    deadline = time.monotonic() + timeout
    marker = udd / "DevToolsActivePort"
    while time.monotonic() < deadline:
        if marker.exists():
            try:
                port = int(marker.read_text(encoding="utf-8").splitlines()[0].strip())
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/version", timeout=2.0) as r:
                    data = json.loads(r.read())
                    return data.get("webSocketDebuggerUrl")
            except Exception:
                pass
        if proc is not None and proc.poll() is not None:
            return None
        time.sleep(0.1)
    return None
