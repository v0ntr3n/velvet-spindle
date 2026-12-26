"""Cross-SDK parity & security regression tests for the Python SDK:
- Platform alias normalization ('Win32', 'MacIntel', 'Linux x86_64', 'Linux armv81')
- Unconditional Win10 WebGPU feature stripping in settle_platform_version_for_host
- align_speech_default_voice index-0 reorder + exact > primary > en-US + Android voices
- engine_config() stripping _meta & non-'profile' ui_language
- ShardX.launch(randomize=True) calling randomize_device_claims
- geo_check_via HTTPS fallback chain (ip-api.com -> ipapi.co -> ipwho.is)
- Windows CLDR IANA timezone detection (never 'SE Asia Standard Time' or forced 'UTC')
- host_locale_from stripping @modifier
- SOCKS5 BND.ADDR RFC1918/loopback/link-local replacement & ATYP=0x03 domain handling
- Fail-soft Widevine launcher auto-staging & GPU shader cache pre-warm
"""
import importlib.util
import json
import socket
import struct
import sys
import tempfile
import threading
import types
import unittest
from pathlib import Path

if "httpx" not in sys.modules:
    try:
        import httpx  # noqa: F401
    except ImportError:
        sys.modules["httpx"] = types.ModuleType("httpx")

if "patchright" not in sys.modules:
    _pw = types.ModuleType("patchright")
    _pw_async = types.ModuleType("patchright.async_api")
    _pw_async.Browser = object
    _pw_async.async_playwright = object
    sys.modules["patchright"] = _pw
    sys.modules["patchright.async_api"] = _pw_async

PKG = Path(__file__).resolve().parents[1] / "shardx"
_NS = "shardx_parity_fixes_test"
_pkg = types.ModuleType(_NS)
_pkg.__path__ = [str(PKG)]
sys.modules[_NS] = _pkg


def _load(name):
    spec = importlib.util.spec_from_file_location(f"{_NS}.{name}", PKG / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


for _m in (
    "host", "languages", "proxy_tls", "engine_caps", "proxy", "geo",
    "auto_resolve", "randomize", "runtime", "profile", "sanitize", "screen", "widevine",
    "motion", "stealth_cdp", "browser",
):
    _load(_m)

init_spec = importlib.util.spec_from_file_location(f"{_NS}.__init__", PKG / "__init__.py")
sdk_mod = importlib.util.module_from_spec(init_spec)
sys.modules[init_spec.name] = sdk_mod
init_spec.loader.exec_module(sdk_mod)

auto_resolve = sys.modules[f"{_NS}.auto_resolve"]
browser_mod = sys.modules[f"{_NS}.browser"]
geo_mod = sys.modules[f"{_NS}.geo"]
host_mod = sys.modules[f"{_NS}.host"]
profile_mod = sys.modules[f"{_NS}.profile"]
proxy_mod = sys.modules[f"{_NS}.proxy"]
randomize_mod = sys.modules[f"{_NS}.randomize"]
runtime_mod = sys.modules[f"{_NS}.runtime"]
screen_mod = sys.modules[f"{_NS}.screen"]
widevine_mod = sys.modules[f"{_NS}.widevine"]


class SdkParityFixesTest(unittest.TestCase):
    def test_platform_alias_normalization_and_unconditional_win10_webgpu_strip(self):
        self.assertEqual(randomize_mod.normalize_platform("Win32"), "Windows")
        self.assertEqual(randomize_mod.normalize_platform("MacIntel"), "macOS")
        self.assertEqual(randomize_mod.normalize_platform("Linux x86_64"), "Linux")
        self.assertEqual(randomize_mod.normalize_platform("Linux armv81"), "Android")
        self.assertEqual(randomize_mod.normalize_platform("Plan 9"), "")

        self.assertEqual(screen_mod.default_mode_for("MacIntel"), "cap_to_host")
        self.assertEqual(screen_mod.default_mode_for("Win32"), "use_host")
        self.assertEqual(screen_mod.default_mode_for("Linux x86_64"), "use_host")
        self.assertEqual(screen_mod.default_mode_for("Linux armv81"), "profile")

        # Win32 profile settles and strips Win11 WebGPU features even on non-Win10 host.
        win32 = {
            "navigator": {"platform": "Win32", "platform_version": "10.0.0"},
            "client_hints": {"platform_version": "10.0.0"},
            "webgpu": {"features": ["subgroups", *randomize_mod.WINDOWS11_WEBGPU_FEATURES]},
        }
        self.assertTrue(randomize_mod.claims_windows10(win32))
        self.assertTrue(runtime_mod._claims_windows10(win32))
        self.assertTrue(randomize_mod.settle_platform_version_for_host(win32, 26100))
        self.assertEqual(win32["webgpu"]["features"], ["subgroups"])
        self.assertFalse(randomize_mod.settle_platform_version_for_host(win32, 26100))

        # Unconditional drop on None host build (e.g. macOS/Linux host running Win10 profile).
        win10_on_unix = {
            "navigator": {"platform": "Windows", "platform_version": "5.0.0"},
            "client_hints": {"platform_version": "5.0.0"},
            "webgpu": {"features": ["depth-clip-control", "subgroup-size-control", "atomic-vec2u-min-max"]},
        }
        self.assertTrue(randomize_mod.settle_platform_version_for_host(win10_on_unix, None))
        self.assertEqual(win10_on_unix["navigator"]["platform_version"], "10.0.0")
        self.assertEqual(win10_on_unix["webgpu"]["features"], ["depth-clip-control"])

        # MacIntel + Linux x86_64 aliases across randomize + runtime.claimed_chromium_version.
        mac_intel = {
            "_meta": {"gpu_preset_id": "mac-m4-mbp14"},
            "navigator": {"platform": "MacIntel", "platform_version": "14.7"},
            "client_hints": {"platform_version": "14.7"},
            "webgl": {"renderer": "ANGLE (Apple, ANGLE Metal Renderer: Apple M4, Unspecified Version)"},
            "connection": {"rtt_msec": 0},
        }
        self.assertTrue(randomize_mod.settle_platform_version_for_host(mac_intel, None))
        self.assertEqual(mac_intel["navigator"]["platform_version"], "15.8.2")
        randomize_mod.randomize_hardware(mac_intel)
        self.assertEqual(mac_intel["navigator"]["hardware_concurrency"], 10)
        randomize_mod.randomize_device_claims(mac_intel)
        self.assertIn(mac_intel["audio"]["sample_rate"], (44100, 48000))

        linux_alias = {"navigator": {"platform": "Linux x86_64"}, "client_hints": {}, "connection": {"rtt_msec": 0}}
        randomize_mod.randomize_platform_version_for_host(linux_alias, None)
        self.assertIn(".", linux_alias["navigator"]["platform_version"])
        randomize_mod.randomize_device_claims(linux_alias)
        self.assertIs(linux_alias["webauthn"]["uvpa"], False)

        rt = runtime_mod.Runtime(cache_dir=tempfile.mkdtemp(prefix="shardx-rt-norm-"))
        rt._desktop_versions = {"Windows": "159.0.8154.59", "macOS": "159.0.8154.59", "Linux": "159.0.8154.58"}
        self.assertEqual(rt.claimed_chromium_version("Win32", False), "159.0.8154.59")
        self.assertEqual(rt.claimed_chromium_version("MacIntel", False), "159.0.8154.59")
        self.assertEqual(rt.claimed_chromium_version("Linux x86_64", False), "159.0.8154.58")

    def test_align_speech_default_voice_index0_and_android(self):
        def mk_voices():
            return [
                {"name": "Microsoft Irina - Russian (Russia)", "lang": "ru-RU", "local_service": True, "is_default": True},
                {"name": "Google Deutsch", "lang": "de-DE", "local_service": False, "is_default": False},
                {"name": "Google US English", "lang": "en-US", "local_service": False, "is_default": False},
                {"name": "Google UK English Female", "lang": "en-GB", "local_service": False, "is_default": False},
                {"name": "Google français", "lang": "fr-FR", "local_service": False, "is_default": False},
            ]

        en_gb = {"navigator": {"language": "en-GB"}, "speech": {"voices": mk_voices()}}
        self.assertTrue(auto_resolve.align_speech_default_voice(en_gb))
        self.assertEqual(en_gb["speech"]["voices"][0]["lang"], "en-GB")
        self.assertIs(en_gb["speech"]["voices"][0]["is_default"], True)
        self.assertTrue(all(v["is_default"] is False for v in en_gb["speech"]["voices"][1:]))
        self.assertFalse(auto_resolve.align_speech_default_voice(en_gb))

        # Primary prefix fallback (en-AU -> en-US at index 0).
        en_au = {"navigator": {"language": "en-AU"}, "speech": {"voices": mk_voices()}}
        self.assertTrue(auto_resolve.align_speech_default_voice(en_au))
        self.assertEqual(en_au["speech"]["voices"][0]["lang"], "en-US")

        # Unsupported locale falls back to en-US (never leaves ru-RU / de-DE default).
        vi = {"navigator": {"language": "vi-VN"}, "speech": {"voices": mk_voices()}}
        self.assertTrue(auto_resolve.align_speech_default_voice(vi))
        self.assertEqual(vi["speech"]["voices"][0]["lang"], "en-US")

        # Empty defaults still aligns index 0.
        no_def = {
            "navigator": {"language": "fr-FR"},
            "speech": {"voices": [{**v, "is_default": False} for v in mk_voices()]},
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(no_def))
        self.assertEqual(no_def["speech"]["voices"][0]["lang"], "fr-FR")

        # Android profile without speech.voices gets locale-matched voices at index 0.
        android = {
            "navigator": {"language": "vi-VN", "user_agent": "Mozilla/5.0 (Linux; Android 14; Pixel 8)"},
            "client_hints": {"mobile": True, "platform": "Android"},
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(android))
        self.assertEqual(android["speech"]["voices"][0]["lang"], "vi-VN")
        self.assertIs(android["speech"]["voices"][0]["is_default"], True)
        self.assertIs(android["speech"]["voices"][0]["local_service"], True)

    def test_engine_config_strips_meta_and_ui_language(self):
        src = {
            "name": "p1",
            "_meta": {"gpu_preset_id": "win-rtx4060", "real_gpu": True},
            "ui_language": "host",
            "navigator": {"platform": "Windows"},
        }
        out = browser_mod.engine_config(src)
        self.assertNotIn("_meta", out)
        self.assertNotIn("ui_language", out)
        self.assertEqual(src["_meta"]["gpu_preset_id"], "win-rtx4060")

        opt_in = browser_mod.engine_config({"name": "p2", "_meta": {"x": 1}, "ui_language": "profile"})
        self.assertNotIn("_meta", opt_in)
        self.assertEqual(opt_in["ui_language"], "profile")

    def test_launch_randomize_wires_randomize_device_claims(self):
        root = Path(tempfile.mkdtemp(prefix="shardx-py-launch-rand-"))
        sdk = sdk_mod.ShardX(cache_dir=str(root / "cache"), profiles_dir=str(root / "profiles"))
        sdk.runtime.install = lambda force=False: None
        captured = {}

        def fake_launch(profile, **kwargs):
            captured["config"] = profile.config
            return object()

        sdk._browser.launch = fake_launch
        p = profile_mod.Profile({
            "navigator": {"platform": "Linux x86_64", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)"},
            "audio": {"sample_rate": 12345},
            "webauthn": {"uvpa": True},
            "connection": {"rtt_msec": 999},
        }, id="lin-1")
        sdk.launch(p, randomize=True)
        self.assertIn(captured["config"]["audio"]["sample_rate"], (44100, 48000))
        self.assertIs(captured["config"]["webauthn"]["uvpa"], False)
        self.assertIn(captured["config"]["connection"]["rtt_msec"], (50, 100, 150))

    def test_geo_check_via_https_fallbacks(self):
        self.assertEqual(geo_mod.provider_chain("ip-api.com"), ["ip-api.com", "ipapi.co", "ipwho.is"])
        seen = []

        def fake_fetch(url, _proxy):
            seen.append(url)
            if "ip-api.com" in url:
                return {"status": "fail", "message": "quota"}
            if "ipapi.co" in url:
                return {"error": True, "reason": "RateLimited"}
            return {
                "success": True,
                "ip": "198.51.100.7",
                "country": "Germany",
                "country_code": "DE",
                "region": "Berlin",
                "city": "Berlin",
                "connection": {"isp": "ExampleNet"},
                "timezone": {"id": "Europe/Berlin"},
                "latitude": 52.52,
                "longitude": 13.4,
            }

        info = geo_mod.geo_check_via(None, "ip-api.com", _fetch=fake_fetch)
        self.assertEqual(len(seen), 3)
        self.assertEqual(info.provider, "ipwho.is")
        self.assertEqual(info.ip, "198.51.100.7")
        self.assertEqual(info.timezone, "Europe/Berlin")

    def test_windows_tz_to_iana_and_host_locale_modifier_strip(self):
        self.assertEqual(auto_resolve.windows_tz_to_iana("SE Asia Standard Time"), "Asia/Bangkok")
        self.assertEqual(auto_resolve.windows_tz_to_iana("SE Asia Standard Time", "US"), "Asia/Bangkok")
        self.assertEqual(auto_resolve.windows_tz_to_iana("SE Asia Standard Time", "VN"), "Asia/Ho_Chi_Minh")
        self.assertEqual(auto_resolve.windows_tz_to_iana("Eastern Standard Time"), "America/New_York")
        self.assertEqual(auto_resolve.windows_tz_to_iana("UTC"), "UTC")
        self.assertIsNone(auto_resolve.windows_tz_to_iana("Not A Real Windows Zone"))
        if sys.platform == "win32":
            host_tz = auto_resolve._host_timezone()
            self.assertIsNotNone(host_tz)
            self.assertTrue(browser_mod.valid_iana_timezone(host_tz), repr(host_tz))
            self.assertNotIn("Standard Time", host_tz)

        self.assertEqual(auto_resolve.host_locale_from({"LANG": "sr_RS@latin"}), "sr-RS")
        self.assertEqual(auto_resolve.host_locale_from({"LC_ALL": "de_DE.UTF-8@euro"}), "de-DE")
        self.assertEqual(auto_resolve.host_locale_from({"LC_MESSAGES": "ca_ES@valencia"}), "ca-ES")
        self.assertIsNone(auto_resolve.host_locale_from({"LANG": "C.UTF-8"}))

    def test_socks5_bnd_addr_rfc1918_and_atyp03(self):
        for bad in ("0.0.0.0", "127.0.0.1", "10.0.0.1", "172.16.0.1", "172.31.255.254",
                    "192.168.1.5", "169.254.1.1", "::", "::1", "fc00::1", "fe80::1", "::ffff:10.0.0.1"):
            self.assertFalse(proxy_mod.is_reachable_relay_ip(bad), bad)
        for ok in ("203.0.113.5", "172.15.0.1", "172.32.0.1", "2001:4860:4864:5:8000::1"):
            self.assertTrue(proxy_mod.is_reachable_relay_ip(ok), ok)

        self.assertEqual(proxy_mod.resolve_socks5_bind_host(0x01, bytes([10, 0, 0, 5]), "203.0.113.9"), "203.0.113.9")
        self.assertEqual(proxy_mod.resolve_socks5_bind_host(0x01, bytes([198, 51, 100, 4]), "203.0.113.9"), "198.51.100.4")
        self.assertEqual(
            proxy_mod.resolve_socks5_bind_host(0x03, b"relay.example", "203.0.113.9", lookup=lambda _h: ["10.0.0.2", "198.51.100.8"]),
            "198.51.100.8",
        )
        self.assertEqual(
            proxy_mod.resolve_socks5_bind_host(0x03, b"internal.local", "203.0.113.9", lookup=lambda _h: ["192.168.0.5"]),
            "203.0.113.9",
        )

        # Live loopback SOCKS5 server returning RFC1918 10.0.0.99 (ATYP=0x01) and ATYP=0x03 "10.0.0.99"
        magic = b"\x21\x12\xa4\x42"
        for reply_head in (
            bytes([0x05, 0x00, 0x00, 0x01, 10, 0, 0, 99]),
            bytes([0x05, 0x00, 0x00, 0x03, 9]) + b"10.0.0.99",
        ):
            relay = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            relay.bind(("127.0.0.1", 0))
            relay_port = relay.getsockname()[1]
            stop = threading.Event()

            def udp_loop():
                relay.settimeout(0.2)
                while not stop.is_set():
                    try:
                        d, from_addr = relay.recvfrom(2048)
                    except OSError:
                        continue
                    txn = d[18:30]
                    relay.sendto(d[:10] + b"\x01\x01\x00\x00" + magic + txn, from_addr)

            srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            srv.bind(("127.0.0.1", 0))
            srv.listen(1)
            srv_port = srv.getsockname()[1]

            def tcp_loop():
                try:
                    c, _ = srv.accept()
                except OSError:
                    return
                with c:
                    c.recv(16)
                    c.sendall(b"\x05\x00")
                    c.recv(16)
                    c.sendall(reply_head + struct.pack("!H", relay_port))
                    while not stop.is_set():
                        c.settimeout(0.2)
                        try:
                            if not c.recv(16):
                                break
                        except socket.timeout:
                            continue
                        except OSError:
                            break

            t_udp = threading.Thread(target=udp_loop, daemon=True)
            t_tcp = threading.Thread(target=tcp_loop, daemon=True)
            t_udp.start()
            t_tcp.start()
            try:
                p = proxy_mod.ParsedProxy("socks5", "127.0.0.1", srv_port, None, None)
                reach = proxy_mod.probe_udp_reach(p, timeout=3.0, both=False)
                self.assertTrue(reach.webrtc)
                self.assertTrue(reach.quic)
            finally:
                stop.set()
                srv.close()
                relay.close()
                t_udp.join(timeout=2.0)
                t_tcp.join(timeout=2.0)

    def test_widevine_launcher_seed_and_gpu_shader_cache_prewarm(self):
        root = Path(tempfile.mkdtemp(prefix="shardx-py-cache-seed-"))
        sdk_wv = root / "sdk" / "widevine-cdm"
        launcher_wv = root / "launcher" / "widevine-cdm"

        self.assertIsNone(widevine_mod.seed_widevine_from_launcher(sdk_wv, launcher_wv))
        launcher_wv.mkdir(parents=True)
        (launcher_wv / "manifest.json").write_text(json.dumps({"version": "4.10.2891.0"}), encoding="utf-8")
        (launcher_wv / "cdm.bin").write_text("payload", encoding="utf-8")
        self.assertEqual(widevine_mod.seed_widevine_from_launcher(sdk_wv, launcher_wv), "4.10.2891.0")
        self.assertEqual((sdk_wv / "cdm.bin").read_text(encoding="utf-8"), "payload")
        self.assertIsNone(widevine_mod.seed_widevine_from_launcher(sdk_wv, launcher_wv))

        shader_cache = root / "launcher" / "gpu-shader-cache"
        (shader_cache / "Default" / "DawnWebGPUCache").mkdir(parents=True)
        (shader_cache / "GPUPersistentCache").mkdir(parents=True)
        (shader_cache / "meta.json").write_text(
            json.dumps({"engine_version": "159.0.8154.58", "engine_build": "b1"}),
            encoding="utf-8",
        )
        (shader_cache / "Default" / "DawnWebGPUCache" / "blob.bin").write_text("shader-1", encoding="utf-8")
        (shader_cache / "GPUPersistentCache" / "blob.bin").write_text("shader-2", encoding="utf-8")

        udd = root / "udd"
        (udd / "GPUPersistentCache").mkdir(parents=True)
        (udd / "GPUPersistentCache" / "existing.bin").write_text("keep-me", encoding="utf-8")

        self.assertEqual(browser_mod.prewarm_gpu_shader_cache_from(shader_cache, udd, "159.0.8154.58", "b2"), 0)
        self.assertEqual(
            browser_mod.prewarm_gpu_shader_cache(udd, "159.0.8154.58", "b1", (root / "missing", shader_cache)),
            1,
        )
        self.assertEqual((udd / "Default" / "DawnWebGPUCache" / "blob.bin").read_text(encoding="utf-8"), "shader-1")
        self.assertEqual((udd / "GPUPersistentCache" / "existing.bin").read_text(encoding="utf-8"), "keep-me")
        self.assertFalse((udd / "GPUPersistentCache" / "blob.bin").exists())

    def test_build_launch_args_never_emits_webrtc_public_ip(self):
        win = profile_mod.Profile({"navigator": {"platform": "Windows"}}, id="webrtc-1")
        argv = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            proxy_arg="socks5://127.0.0.1:1080",
            quic_enabled=False,
            webrtc_mode="tcp_only",
            webrtc_public_ip="203.0.113.42",
        )
        self.assertIn("--force-webrtc-ip-handling-policy=disable_non_proxied_udp", argv)
        self.assertIn("--shardx-webrtc-policy=tcp_only", argv)
        self.assertIn("--disable-quic", argv)
        self.assertFalse(any(a.startswith("--shardx-webrtc-public-ip") for a in argv))

    def test_build_launch_args_force_device_scale_factor_and_override(self):
        for dpr, expected in (
            (1, "--force-device-scale-factor=1"),
            (2.0, "--force-device-scale-factor=2"),
            (1.25, "--force-device-scale-factor=1.25"),
            (2.8125, "--force-device-scale-factor=2.8125"),
        ):
            p = profile_mod.Profile(
                {"navigator": {"platform": "Windows"}, "screen": {"width": 1920, "height": 1080, "device_pixel_ratio": dpr}},
                id=f"dpr-{dpr}",
            )
            argv = browser_mod.build_launch_args(
                binary_path="/bin/chrome",
                profile=p,
                fp_file="/tmp/fp.json",
                udd="/tmp/udd",
                use_real_screen=False,
                use_real_gpu=False,
            )
            self.assertIn(expected, argv)

        # Invalid/missing/bool DPR omits the flag.
        for bad in (0, -1.25, float("nan"), float("inf"), True, None):
            scr = {"width": 1920, "height": 1080} if bad is None else {"width": 1920, "height": 1080, "device_pixel_ratio": bad}
            p = profile_mod.Profile({"navigator": {"platform": "Windows"}, "screen": scr}, id="dpr-bad")
            argv = browser_mod.build_launch_args(
                binary_path="/bin/chrome",
                profile=p,
                fp_file="/tmp/fp.json",
                udd="/tmp/udd",
                use_real_screen=False,
                use_real_gpu=False,
            )
            self.assertFalse(any(a.startswith("--force-device-scale-factor") for a in argv), repr(bad))

        # Explicit extra_args override prevents duplicate flag.
        p = profile_mod.Profile(
            {"navigator": {"platform": "macOS"}, "screen": {"width": 1710, "height": 1112, "device_pixel_ratio": 2}},
            id="dpr-override",
        )
        for extra in (["--force-device-scale-factor=1.5"], ["--force-device-scale-factor", "1.5"]):
            argv = browser_mod.build_launch_args(
                binary_path="/bin/chrome",
                profile=p,
                fp_file="/tmp/fp.json",
                udd="/tmp/udd",
                use_real_screen=False,
                use_real_gpu=False,
                extra_args=extra,
            )
            matches = [a for a in argv if a == "--force-device-scale-factor" or a.startswith("--force-device-scale-factor=")]
            self.assertEqual(len(matches), 1)
            self.assertNotIn("--force-device-scale-factor=2", argv)

    def test_engine_config_same_os_media_devices_omission(self):
        md = {"audio_input_count": 1, "audio_output_count": 1, "video_input_count": 1}

        # Same-OS desktop without _meta.media_devices_custom omits media_devices without mutating source.
        win_same = {"navigator": {"platform": "Win32"}, "media_devices": dict(md)}
        win_out = browser_mod.engine_config(win_same, host_os="Windows")
        self.assertNotIn("media_devices", win_out)
        self.assertEqual(win_same["media_devices"], md)

        # Same-OS desktop with _meta.media_devices_custom=True preserves media_devices.
        win_custom = {"_meta": {"media_devices_custom": True}, "navigator": {"platform": "Windows"}, "media_devices": dict(md)}
        win_custom_out = browser_mod.engine_config(win_custom, host_os="Windows")
        self.assertNotIn("_meta", win_custom_out)
        self.assertEqual(win_custom_out["media_devices"], md)

        # Cross-OS desktop preserves media_devices; same-OS macOS omits it.
        mac_profile = {"navigator": {"platform": "MacIntel"}, "media_devices": dict(md)}
        self.assertEqual(browser_mod.engine_config(mac_profile, host_os="Windows")["media_devices"], md)
        self.assertNotIn("media_devices", browser_mod.engine_config(mac_profile, host_os="macOS"))

        # Mobile/Android preserves media_devices.
        android = {
            "navigator": {"platform": "Linux armv81", "user_agent": "Mozilla/5.0 (Linux; Android 14; Pixel 8)"},
            "client_hints": {"mobile": True, "platform": "Android"},
            "media_devices": dict(md),
        }
        self.assertEqual(browser_mod.engine_config(android, host_os="Linux")["media_devices"], md)
        self.assertEqual(browser_mod.engine_config(android, host_os="Windows")["media_devices"], md)

    def test_windows_host_screen_size_and_scale(self):
        if sys.platform != "win32":
            return
        scale = host_mod.host_screen_scale()
        size = host_mod.host_screen_size()
        self.assertIsNotNone(scale)
        self.assertGreater(scale, 0.0)
        self.assertIsNotNone(size)
        self.assertGreater(size[0], 0)
        self.assertGreater(size[1], 0)

    def test_build_launch_args_bus_port_token_and_sync_profile(self):
        p = profile_mod.Profile({"navigator": {"platform": "Windows"}}, id="prof-123")
        full = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=p,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            bus_port=41234,
            bus_token="secret-tok",
            sync_profile="sync-alias",
        )
        self.assertIn("--shardx-bus=127.0.0.1:41234", full)
        self.assertIn("--shardx-bus-token=secret-tok", full)
        self.assertIn("--shardx-sync-profile=sync-alias", full)

        defaults = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=p,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            bus_port=65535,
            bus_token=None,
            sync_profile="",
        )
        self.assertIn("--shardx-bus=127.0.0.1:65535", defaults)
        self.assertIn("--shardx-bus-token=", defaults)
        self.assertIn("--shardx-sync-profile=prof-123", defaults)

        for bad_port in (True, False, 0, -1, 65536, None):
            argv = browser_mod.build_launch_args(
                binary_path="/bin/chrome",
                profile=p,
                fp_file="/tmp/fp.json",
                udd="/tmp/udd",
                use_real_screen=False,
                use_real_gpu=False,
                bus_port=bad_port,
                bus_token="tok",
                sync_profile="sp",
            )
            self.assertFalse(any(a.startswith("--shardx-bus") for a in argv), repr(bad_port))
            self.assertFalse(any(a.startswith("--shardx-sync-profile") for a in argv), repr(bad_port))

    def test_engine_config_and_sanitize_edge_cases_parity(self):
        md = {"audio_input_count": 2, "audio_output_count": 1, "video_input_count": 1}

        for val in (False, "true", 1, None):
            out = browser_mod.engine_config({
                "_meta": {"media_devices_custom": val},
                "ui_language": "PROFILE",
                "navigator": {"platform": "Win32", "language": "en-US"},
                "media_devices": dict(md),
            }, host_os="Windows")
            self.assertNotIn("media_devices", out, repr(val))
            self.assertNotIn("ui_language", out)
            self.assertNotIn("_meta", out)

        tablet = browser_mod.engine_config({
            "client_hints": {"mobile": True},
            "ui_language": "profile",
            "navigator": {"language": "auto"},
            "media_devices": dict(md),
            "speech": {"voices": []},
        }, host_os="Linux")
        self.assertEqual(tablet["media_devices"], md)
        self.assertEqual(tablet["ui_language"], "profile")
        self.assertEqual(tablet["navigator"]["language"], "auto")
        self.assertEqual(len(tablet["speech"]["voices"]), 60)
        self.assertEqual(tablet["speech"]["voices"][0]["lang"], "en-US")
        self.assertIs(tablet["speech"]["voices"][0]["is_default"], True)

        legacy_speech = {
            "navigator": {"platform": "Win32", "language": "iw-IL"},
            "speech": {
                "voices": [
                    {"name": "Google Deutsch", "lang": "de-DE", "local_service": False, "is_default": True},
                    {"name": "Hebrew Voice", "lang": "he-IL", "local_service": True, "is_default": True},
                    {"name": "Google US English", "lang": "en-US", "local_service": False, "is_default": False},
                ],
            },
        }
        aligned = browser_mod.engine_config(legacy_speech, host_os="Windows")
        self.assertEqual(aligned["speech"]["voices"][0]["lang"], "he-IL")
        self.assertIs(aligned["speech"]["voices"][0]["is_default"], True)
        self.assertIs(aligned["speech"]["voices"][1]["is_default"], False)
        self.assertIs(aligned["speech"]["voices"][2]["is_default"], False)
        self.assertEqual(browser_mod.engine_config(aligned, host_os="Windows"), aligned)

    def test_build_launch_args_parity_across_all_seven_flags(self):
        win = profile_mod.Profile({
            "navigator": {"platform": "Windows"},
            "screen": {"device_pixel_ratio": 1.25},
        }, id="prof-r29")
        args = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            x11=True,
            bus_port=9123,
            bus_token="tok-9123",
            sync_profile="sync-9123",
            extra_args=["--disable-features=TranslateUI"],
        )
        self.assertIn("--no-first-run", args)
        self.assertIn("--shardx-bus=127.0.0.1:9123", args)
        self.assertIn("--shardx-bus-token=tok-9123", args)
        self.assertIn("--shardx-sync-profile=sync-9123", args)
        self.assertIn("--force-device-scale-factor=1.25", args)
        self.assertIn("--ozone-platform=x11", args)
        self.assertEqual(args[-1], "--disable-features=TranslateUI,WebGPUService")

        webgpu_prof = profile_mod.Profile({
            "navigator": {"platform": "Windows"},
            "webgpu": {"limits": {"maxBufferSize": 1024}},
            "screen": {"device_pixel_ratio": 2.0},
        }, id="prof-wgpu")
        args2 = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=webgpu_prof,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            x11=True,
            extra_args=["--ozone-platform=wayland"],
        )
        self.assertIn("--no-first-run", args2)
        self.assertIn("--force-device-scale-factor=2", args2)
        self.assertNotIn("--ozone-platform=x11", args2)
        self.assertIn("--ozone-platform=wayland", args2)
        self.assertFalse(any("WebGPUService" in a for a in args2))


if __name__ == "__main__":
    unittest.main()
