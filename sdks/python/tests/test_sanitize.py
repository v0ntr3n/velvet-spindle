"""Comprehensive unit tests for sanitize_fingerprint_config(), engine_config()
sanitization parity, Win10/Win11 taskbar & window geometry clamping, and full
60-entry Android TTS voice catalog parity in the Python SDK.

Run: PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 python -m pytest sdks/python/tests"""
import importlib.util
import sys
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
_NS = "shardx_sanitize_test"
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
    "auto_resolve", "randomize", "runtime", "profile", "sanitize", "screen",
    "widevine", "motion", "stealth_cdp", "browser",
):
    _load(_m)

init_spec = importlib.util.spec_from_file_location(f"{_NS}.__init__", PKG / "__init__.py")
sdk_mod = importlib.util.module_from_spec(init_spec)
sys.modules[init_spec.name] = sdk_mod
init_spec.loader.exec_module(sdk_mod)

auto_resolve = sys.modules[f"{_NS}.auto_resolve"]
browser_mod = sys.modules[f"{_NS}.browser"]
sanitize_mod = sys.modules[f"{_NS}.sanitize"]
screen_mod = sys.modules[f"{_NS}.screen"]


class SanitizeFingerprintTest(unittest.TestCase):
    def test_webgpu_zero_subgroups_null_limits_and_rdna2_fix(self):
        hd5300 = {
            "navigator": {"platform": "Windows", "platform_version": "10.0.0"},
            "client_hints": {"platform_version": "10.0.0"},
            "webgpu": {
                "vendor": "intel",
                "architecture": "gen-8",
                "subgroupMinSize": 0,
                "subgroupMaxSize": 0,
                "features": ["depth-clip-control", "subgroups", "subgroup-size-control", "shader-f16"],
                "limits": {
                    "maxTextureDimension2D": 16384,
                    "maxImmediateSize": None,
                    "maxInterStageShaderComponents": None,
                },
            },
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(hd5300))
        self.assertNotIn("subgroupMinSize", hd5300["webgpu"])
        self.assertNotIn("subgroupMaxSize", hd5300["webgpu"])
        self.assertEqual(hd5300["webgpu"]["features"], ["depth-clip-control", "shader-f16"])
        self.assertEqual(hd5300["webgpu"]["limits"], {"maxTextureDimension2D": 16384})
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(hd5300))

        rdna2 = {
            "navigator": {"platform": "Windows", "platform_version": "19.0.0"},
            "webgpu": {
                "vendor": "amd",
                "architecture": "rdna-2",
                "subgroupMinSize": 64,
                "subgroupMaxSize": 64,
                "features": ["subgroups"],
            },
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(rdna2))
        self.assertEqual(rdna2["webgpu"]["subgroupMinSize"], 32)
        self.assertEqual(rdna2["webgpu"]["subgroupMaxSize"], 64)
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(rdna2))

        gcn = {
            "navigator": {"platform": "Windows", "platform_version": "19.0.0"},
            "webgpu": {
                "vendor": "amd",
                "architecture": "gcn-5",
                "subgroupMinSize": 64,
                "subgroupMaxSize": 64,
                "features": ["subgroups"],
            },
        }
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(gcn))
        self.assertEqual(gcn["webgpu"]["subgroupMinSize"], 64)

    def test_mobile_adreno_desktop_compression_strip_phone_and_tablet(self):
        for is_tablet in (False, True):
            adreno = {
                "navigator": {
                    "platform": "Android",
                    "user_agent": (
                        "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Safari/537.36"
                        if is_tablet else
                        "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/159.0.0.0 Mobile Safari/537.36"
                    ),
                    "vendor": "Google Inc.",
                    "language": "en-US",
                    "languages": ["en-US", "en"],
                    "accept_language": "en-US,en;q=0.9",
                },
                "icu_locale": "en-US",
                "client_hints": {
                    "mobile": not is_tablet,
                    "grease_brand": "Not/A)Brand",
                    "grease_version": "8",
                    "grease_full_version": "8.0.0.0",
                },
                "webgl": {
                    "vendor": "Google Inc. (Qualcomm)",
                    "renderer": "ANGLE (Qualcomm, Adreno (TM) 750, OpenGL ES 3.2)",
                    "extensions": [
                        "WEBGL_compressed_texture_astc",
                        "WEBGL_compressed_texture_etc",
                        "WEBGL_compressed_texture_etc1",
                        "WEBGL_compressed_texture_s3tc",
                        "WEBGL_compressed_texture_s3tc_srgb",
                        "EXT_texture_compression_bptc",
                        "EXT_texture_compression_rgtc",
                    ],
                    "extensions_v2": [
                        "WEBGL_compressed_texture_astc",
                        "WEBGL_compressed_texture_s3tc",
                        "WEBGL_compressed_texture_s3tc_srgb",
                        "EXT_texture_compression_bptc",
                        "EXT_texture_compression_rgtc",
                    ],
                },
                "webgpu": {
                    "vendor": "qualcomm",
                    "architecture": "adreno-7xx",
                    "features": [
                        "texture-compression-astc",
                        "texture-compression-astc-sliced-3d",
                        "texture-compression-etc2",
                        "texture-compression-bc",
                        "texture-compression-bc-sliced-3d",
                    ],
                },
            }
            self.assertTrue(sanitize_mod.sanitize_fingerprint_config(adreno))
            self.assertEqual(
                adreno["webgpu"]["features"],
                ["texture-compression-astc", "texture-compression-astc-sliced-3d", "texture-compression-etc2"],
            )
            self.assertEqual(
                adreno["webgl"]["extensions"],
                ["WEBGL_compressed_texture_astc", "WEBGL_compressed_texture_etc", "WEBGL_compressed_texture_etc1"],
            )
            self.assertEqual(adreno["webgl"]["extensions_v2"], ["WEBGL_compressed_texture_astc"])
            self.assertFalse(sanitize_mod.sanitize_fingerprint_config(adreno))

        desktop = {
            "navigator": {"platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"},
            "webgl": {
                "vendor": "Google Inc. (NVIDIA)",
                "renderer": "ANGLE (NVIDIA, RTX 4060)",
                "extensions": ["WEBGL_compressed_texture_s3tc", "EXT_texture_compression_bptc", "EXT_texture_compression_rgtc"],
            },
            "webgpu": {"vendor": "nvidia", "features": ["texture-compression-bc", "texture-compression-bc-sliced-3d"]},
        }
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(desktop))
        self.assertEqual(len(desktop["webgpu"]["features"]), 2)
        self.assertEqual(len(desktop["webgl"]["extensions"]), 3)

    def test_android_metadata_backfill_float32_dpr_battery_and_connection(self):
        android = {
            "navigator": {
                "platform": "Android",
                "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/159.0.0.0 Mobile Safari/537.36",
                "language": "vi-VN",
                "max_touch_points": 5,
            },
            "client_hints": {"mobile": True, "platform_version": "15.0.0"},
            "screen": {
                "width": 424, "height": 942, "avail_width": 424, "avail_height": 942,
                "device_pixel_ratio": 2.549999952316284,
            },
            "window": {"outer_width": 424, "outer_height": 942, "inner_width": 424, "inner_height": 850},
            "battery": {"charging": True, "level": 1, "charging_time": "Infinity", "discharging_time": "Infinity"},
            "connection": {"effective_type": "4g", "rtt_msec": 100, "save_data": False},
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(android))
        self.assertEqual(android["navigator"]["vendor"], "Google Inc.")
        self.assertEqual(android["client_hints"]["grease_brand"], "Not/A)Brand")
        self.assertEqual(android["client_hints"]["grease_version"], "8")
        self.assertEqual(android["client_hints"]["grease_full_version"], "8.0.0.0")
        self.assertEqual(android["screen"]["color_gamut"], "srgb")
        self.assertEqual(android["screen"]["device_pixel_ratio"], 2.55)
        self.assertEqual(android["navigator"]["languages"], ["vi-VN", "vi", "fr-FR", "fr", "en-US", "en"])
        self.assertEqual(
            android["navigator"]["accept_language"],
            "vi-VN,vi;q=0.9,fr-FR;q=0.8,fr;q=0.7,en-US;q=0.6,en;q=0.5",
        )
        self.assertEqual(android["icu_locale"], "vi-VN")
        self.assertIsNone(android["battery"]["charging_time"])
        self.assertIsNone(android["battery"]["discharging_time"])
        self.assertNotIn("save_data", android["connection"])
        self.assertEqual(android["navigator"]["max_touch_points"], 5)
        self.assertEqual(android["screen"]["avail_height"], 942)
        self.assertEqual(len(android["speech"]["voices"]), 60)
        self.assertEqual(android["speech"]["voices"][0]["lang"], "vi-VN")
        self.assertIs(android["speech"]["voices"][0]["is_default"], True)
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(android))

        exact_dpr = {"screen": {"width": 1808, "height": 1017, "avail_width": 1808, "avail_height": 985, "device_pixel_ratio": 1.0625}}
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(exact_dpr))
        self.assertEqual(exact_dpr["screen"]["device_pixel_ratio"], 1.0625)

        raw_auto = {
            "navigator": {"platform": "Android", "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Mobile", "language": "auto"},
            "client_hints": {"mobile": True},
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(raw_auto))
        self.assertEqual(raw_auto["navigator"]["language"], "auto")
        self.assertEqual(raw_auto["navigator"]["languages"], ["en-US", "en"])
        self.assertEqual(raw_auto["navigator"]["accept_language"], "en-US,en;q=0.9")
        self.assertEqual(raw_auto["icu_locale"], "en-US")
        self.assertEqual(len(raw_auto["speech"]["voices"]), 60)
        self.assertEqual(raw_auto["speech"]["voices"][0]["lang"], "en-US")
        self.assertIs(raw_auto["speech"]["voices"][0]["is_default"], True)

    def test_non_laptop_touch_and_linux_webauthn(self):
        non_laptop = {"navigator": {"platform": "Windows", "max_touch_points": 10}, "battery": {"laptop": False}}
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(non_laptop))
        self.assertEqual(non_laptop["navigator"]["max_touch_points"], 0)

        rtx5090 = {
            "navigator": {"platform": "Windows", "max_touch_points": 10},
            "battery": {"charging": True, "level": 1, "charging_time": 0, "discharging_time": "Infinity"},
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(rtx5090))
        self.assertEqual(rtx5090["navigator"]["max_touch_points"], 0)
        self.assertIsNone(rtx5090["battery"]["discharging_time"])

        laptop = {"navigator": {"platform": "Windows", "max_touch_points": 10}, "battery": {"laptop": True}}
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(laptop))
        self.assertEqual(laptop["navigator"]["max_touch_points"], 10)

        linux = {
            "navigator": {"platform": "Linux x86_64", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)"},
            "webauthn": {"uvpa": True},
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(linux))
        self.assertIs(linux["webauthn"]["uvpa"], False)
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(linux))

    def test_taskbar_dock_insets_and_window_geometry_clamp(self):
        margin = sanitize_mod.DESKTOP_OUTER_HEIGHT_MARGIN
        win11 = {
            "navigator": {"platform": "Windows", "platform_version": "19.0.0"},
            "client_hints": {"platform_version": "19.0.0"},
            "screen": {"width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1040, "avail_top": 0},
            "window": {"outer_width": 1920, "outer_height": 1039, "inner_width": 1920, "inner_height": 952},
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(win11))
        self.assertEqual(win11["screen"]["avail_height"], 1032)
        self.assertLessEqual(win11["window"]["outer_height"], win11["screen"]["avail_height"])
        self.assertEqual(win11["window"]["outer_height"], 1032 - margin)
        self.assertEqual(win11["window"]["inner_height"], win11["window"]["outer_height"] - 87)
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(win11))

        win10 = {
            "navigator": {"platform": "Windows", "platform_version": "10.0.0"},
            "client_hints": {"platform_version": "10.0.0"},
            "screen": {"width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1080},
            "window": {"outer_width": 2000, "outer_height": 1080, "inner_width": 2000, "inner_height": 993},
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(win10))
        self.assertEqual(win10["screen"]["avail_height"], 1040)
        self.assertEqual(win10["window"]["outer_width"], 1920)
        self.assertEqual(win10["window"]["outer_height"], 1040 - margin)
        self.assertEqual(win10["window"]["inner_width"], 1920)
        self.assertEqual(win10["window"]["inner_height"], win10["window"]["outer_height"] - 87)

        win11_host = {
            "navigator": {"platform": "Windows", "platform_version": "19.0.0"},
            "client_hints": {"platform_version": "19.0.0"},
            "screen": {"width": 1920, "height": 1080},
        }
        screen_mod.apply_screen_strategy_with_host(win11_host, "use_host", (1920, 1080), 1.0)
        self.assertEqual(win11_host["screen"]["avail_height"], 1032)

        mac = {
            "navigator": {"platform": "macOS", "user_agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)"},
            "screen": {"width": 1440, "height": 900, "avail_width": 1440, "avail_height": 874, "avail_top": 26},
            "window": {"outer_width": 1440, "outer_height": 873, "inner_width": 1440, "inner_height": 786},
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(mac))
        self.assertGreaterEqual(mac["screen"]["avail_top"], 24)
        self.assertLess(mac["screen"]["avail_top"] + mac["screen"]["avail_height"], mac["screen"]["height"])
        self.assertLessEqual(mac["window"]["outer_height"], mac["screen"]["avail_height"])

        linux_zero = {
            "navigator": {"platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)"},
            "webauthn": {"uvpa": False},
            "screen": {"width": 1808, "height": 1017, "avail_width": 1808, "avail_height": 1017},
            "window": {"outer_width": 1808, "outer_height": 1016, "inner_width": 1808, "inner_height": 929},
        }
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(linux_zero))
        self.assertEqual(linux_zero["screen"]["avail_height"], 985)
        self.assertLessEqual(linux_zero["window"]["outer_height"], linux_zero["screen"]["avail_height"])

        # Windows 1.25x DPR mod-4 regression (#73): avail_height=816 (0 mod 4) with outer_height=815
        # (3 mod 4 -> +2 DIP -> 817 > 816) clamps to 814 (2 mod 4 -> +1 DIP -> 815 <= 816).
        win_125_dpr = {
            "navigator": {"platform": "Windows", "platform_version": "19.0.0"},
            "client_hints": {"platform_version": "19.0.0"},
            "screen": {"width": 1536, "height": 864, "avail_width": 1536, "avail_height": 816, "device_pixel_ratio": 1.25},
            "window": {"outer_width": 1536, "outer_height": 815, "inner_width": 1536, "inner_height": 728},
        }
        self.assertEqual(sanitize_mod.DESKTOP_OUTER_HEIGHT_MARGIN, 2)
        self.assertTrue(sanitize_mod.sanitize_fingerprint_config(win_125_dpr))
        self.assertEqual(win_125_dpr["window"]["outer_height"], 814)
        self.assertEqual(win_125_dpr["window"]["inner_height"], 727)
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(win_125_dpr))

        linux_gnome = {
            "navigator": {"platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)"},
            "webauthn": {"uvpa": False},
            "screen": {"width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1053, "avail_top": 27},
            "window": {"outer_width": 1920, "outer_height": 1051, "inner_width": 1920, "inner_height": 964},
        }
        self.assertFalse(sanitize_mod.sanitize_fingerprint_config(linux_gnome))

    def test_android_60_voice_catalog_parity(self):
        self.assertEqual(len(auto_resolve.ANDROID_TTS_VOICES), 60)
        self.assertEqual(auto_resolve.ANDROID_TTS_VOICES[0], ("English United States", "en-US"))
        self.assertEqual(len({lang for _, lang in auto_resolve.ANDROID_TTS_VOICES}), 60)
        self.assertEqual(len(sdk_mod.ANDROID_TTS_VOICES), 60)

        vi = {
            "navigator": {"language": "vi-VN", "user_agent": "Mozilla/5.0 (Linux; Android 14; Pixel 8)"},
            "client_hints": {"mobile": True},
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(vi))
        voices = vi["speech"]["voices"]
        self.assertEqual(len(voices), 60)
        self.assertEqual(voices[0]["lang"], "vi-VN")
        self.assertEqual(voices[0]["name"], "Vietnamese Vietnam")
        self.assertIs(voices[0]["is_default"], True)
        self.assertTrue(all(v["is_default"] is False and v["local_service"] is True for v in voices[1:]))
        self.assertFalse(auto_resolve.align_speech_default_voice(vi))

        for raw_tag, expected in (("iw-IL", "he-IL"), ("in-ID", "id-ID"), ("tl-PH", "fil-PH")):
            p = {"navigator": {"language": raw_tag, "platform": "Android"}}
            self.assertTrue(auto_resolve.align_speech_default_voice(p), raw_tag)
            self.assertEqual(len(p["speech"]["voices"]), 60)
            self.assertEqual(p["speech"]["voices"][0]["lang"], expected, raw_tag)
            self.assertIs(p["speech"]["voices"][0]["is_default"], True)

        es419 = {"navigator": {"language": "es-419", "platform": "Android"}}
        self.assertTrue(auto_resolve.align_speech_default_voice(es419))
        self.assertEqual(es419["speech"]["voices"][0]["lang"], "es-US")

        unknown = {"navigator": {"language": "fo-FO", "platform": "Android"}}
        self.assertTrue(auto_resolve.align_speech_default_voice(unknown))
        self.assertEqual(len(unknown["speech"]["voices"]), 60)
        self.assertEqual(unknown["speech"]["voices"][0]["lang"], "en-US")
        self.assertIs(unknown["speech"]["voices"][0]["is_default"], True)

    def test_engine_config_sanitizes_without_mutating_source(self):
        src = {
            "name": "dirty-profile",
            "_meta": {"gpu_preset_id": "win-hd5300"},
            "ui_language": "host",
            "navigator": {"platform": "Windows", "platform_version": "19.0.0", "max_touch_points": 10},
            "client_hints": {"platform_version": "19.0.0"},
            "screen": {
                "width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1040,
                "device_pixel_ratio": 2.549999952316284,
            },
            "window": {"outer_width": 1920, "outer_height": 1039, "inner_width": 1920, "inner_height": 952},
            "battery": {"laptop": False, "discharging_time": "Infinity"},
            "connection": {"rtt_msec": 50, "save_data": False},
            "webgpu": {
                "vendor": "intel",
                "architecture": "gen-8",
                "subgroupMinSize": 0,
                "subgroupMaxSize": 0,
                "features": ["subgroups", "subgroup-size-control", "depth-clip-control"],
                "limits": {"maxTextureDimension2D": 16384, "maxImmediateSize": None},
            },
        }
        out = browser_mod.engine_config(src)
        self.assertNotIn("_meta", out)
        self.assertNotIn("ui_language", out)
        self.assertEqual(out["navigator"]["max_touch_points"], 0)
        self.assertEqual(out["screen"]["avail_height"], 1032)
        self.assertEqual(out["screen"]["device_pixel_ratio"], 2.55)
        self.assertLessEqual(out["window"]["outer_height"], out["screen"]["avail_height"])
        self.assertIsNone(out["battery"]["discharging_time"])
        self.assertNotIn("save_data", out["connection"])
        self.assertNotIn("subgroupMinSize", out["webgpu"])
        self.assertEqual(out["webgpu"]["features"], ["depth-clip-control"])
        self.assertEqual(out["webgpu"]["limits"], {"maxTextureDimension2D": 16384})

        # Source dict untouched.
        self.assertEqual(src["_meta"]["gpu_preset_id"], "win-hd5300")
        self.assertEqual(src["navigator"]["max_touch_points"], 10)
        self.assertEqual(src["screen"]["avail_height"], 1040)
        self.assertEqual(src["webgpu"]["subgroupMinSize"], 0)
        self.assertIs(src["connection"]["save_data"], False)

    def test_macos_remote_voice_block_promotion_and_same_os_canonical_order(self):
        # Cross-OS (macOS on Windows host): Samantha [en-US] already at index 0 (local_service: True),
        # but Google Deutsch [de-DE] sits first in the local_service: False remote block (#81).
        mac_en = {
            "navigator": {"platform": "macOS", "language": "en-US"},
            "speech": {
                "voices": [
                    {"name": "Samantha", "lang": "en-US", "local_service": True, "is_default": True},
                    {"name": "Anna", "lang": "de-DE", "local_service": True, "is_default": False},
                    {"name": "Google Deutsch", "lang": "de-DE", "local_service": False, "is_default": False},
                    {"name": "Google US English", "lang": "en-US", "local_service": False, "is_default": False},
                    {"name": "Google français", "lang": "fr-FR", "local_service": False, "is_default": False},
                ],
            },
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(mac_en, host_os="Windows"))
        voices = mac_en["speech"]["voices"]
        self.assertEqual(voices[0]["name"], "Samantha")
        self.assertIs(voices[0]["is_default"], True)
        self.assertEqual(voices[2]["name"], "Google US English")
        self.assertIs(voices[2]["local_service"], False)
        self.assertIs(voices[2]["is_default"], False)
        self.assertTrue(all(v["is_default"] is False for v in voices[1:]))
        self.assertFalse(auto_resolve.align_speech_default_voice(mac_en, host_os="Windows"))

        # Unmatched remote locale (vi-VN) on cross-OS promotes en-US fallback to first remote slot.
        mac_vi = {
            "navigator": {"platform": "macOS", "language": "vi-VN"},
            "speech": {
                "voices": [
                    {"name": "Linh", "lang": "vi-VN", "local_service": True, "is_default": True},
                    {"name": "Google Deutsch", "lang": "de-DE", "local_service": False, "is_default": False},
                    {"name": "Google US English", "lang": "en-US", "local_service": False, "is_default": False},
                ],
            },
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(mac_vi, host_os="Windows"))
        self.assertEqual(mac_vi["speech"]["voices"][0]["name"], "Linh")
        self.assertIs(mac_vi["speech"]["voices"][0]["is_default"], True)
        self.assertEqual(mac_vi["speech"]["voices"][1]["name"], "Google US English")
        self.assertIs(mac_vi["speech"]["voices"][1]["is_default"], False)
        self.assertFalse(auto_resolve.align_speech_default_voice(mac_vi, host_os="Windows"))

        # Same-OS (Windows profile on Windows host) with local_service=True at index 0:
        # restores canonical Chrome remote Google voice order (Google Deutsch first, Google US English second, ...).
        win_same_os = {
            "navigator": {"platform": "Win32", "language": "ja-JP"},
            "speech": {
                "voices": [
                    {"name": "Microsoft Ayumi - Japanese (Japan)", "lang": "ja-JP", "local_service": True, "is_default": True},
                    {"name": "Microsoft Haruka - Japanese (Japan)", "lang": "ja-JP", "local_service": True, "is_default": False},
                    {"name": "Google 日本語", "lang": "ja-JP", "local_service": False, "is_default": False},
                    {"name": "Google\u00a0普通话（中国大陆）", "lang": "zh-CN", "local_service": False, "is_default": False},
                    {"name": "Google US English", "lang": "en-US", "local_service": False, "is_default": False},
                    {"name": "Google Deutsch", "lang": "de-DE", "local_service": False, "is_default": False},
                    {"name": "Google UK English Female", "lang": "en-GB", "local_service": False, "is_default": False},
                ],
            },
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(win_same_os, host_os="Windows"))
        self.assertEqual(win_same_os["speech"]["voices"][0]["name"], "Microsoft Ayumi - Japanese (Japan)")
        self.assertIs(win_same_os["speech"]["voices"][0]["is_default"], True)
        self.assertEqual(
            [v["name"] for v in win_same_os["speech"]["voices"][2:]],
            [
                "Google Deutsch",
                "Google US English",
                "Google UK English Female",
                "Google 日本語",
                "Google\u00a0普通话（中国大陆）",
            ],
        )
        self.assertTrue(all(v["is_default"] is False for v in win_same_os["speech"]["voices"][1:]))
        self.assertFalse(auto_resolve.align_speech_default_voice(win_same_os, host_os="Windows"))

        # Same-OS (macOS on macOS) restores canonical remote Google order.
        self.assertTrue(auto_resolve.align_speech_default_voice(mac_en, host_os="macOS"))
        self.assertEqual(
            [v["name"] for v in mac_en["speech"]["voices"][2:]],
            ["Google Deutsch", "Google US English", "Google français"],
        )
        self.assertFalse(auto_resolve.align_speech_default_voice(mac_en, host_os="macOS"))

        # Same-OS desktop with local voices whose locales don't match navigator.language
        # MUST keep a local_service=True voice strictly at index 0 AND canonically sort
        # remote Google voices at i > 0 (never promote Google US English to index 0).
        win_ja_en = {
            "navigator": {"platform": "Win32", "language": "en-US"},
            "speech": {
                "voices": [
                    {"name": "Microsoft Ayumi - Japanese (Japan)", "lang": "ja-JP", "local_service": True, "is_default": True},
                    {"name": "Microsoft Haruka - Japanese (Japan)", "lang": "ja-JP", "local_service": True, "is_default": False},
                    {"name": "Google 日本語", "lang": "ja-JP", "local_service": False, "is_default": False},
                    {"name": "Google US English", "lang": "en-US", "local_service": False, "is_default": False},
                    {"name": "Google Deutsch", "lang": "de-DE", "local_service": False, "is_default": False},
                ],
            },
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(win_ja_en, host_os="Windows"))
        self.assertIs(win_ja_en["speech"]["voices"][0]["local_service"], True)
        self.assertEqual(win_ja_en["speech"]["voices"][0]["name"], "Microsoft Ayumi - Japanese (Japan)")
        self.assertIs(win_ja_en["speech"]["voices"][0]["is_default"], True)
        self.assertEqual(
            [v["name"] for v in win_ja_en["speech"]["voices"][2:]],
            ["Google Deutsch", "Google US English", "Google 日本語"],
        )
        self.assertTrue(all(v["is_default"] is False for v in win_ja_en["speech"]["voices"][1:]))
        self.assertFalse(auto_resolve.align_speech_default_voice(win_ja_en, host_os="Windows"))

        # Same-OS desktop where voices[0] was remote while a local voice exists later:
        # moves local voice to index 0 and sorts remaining remote voices canonically.
        win_local_later = {
            "navigator": {"platform": "Win32", "language": "fr-FR"},
            "speech": {
                "voices": [
                    {"name": "Google français", "lang": "fr-FR", "local_service": False, "is_default": True},
                    {"name": "Google US English", "lang": "en-US", "local_service": False, "is_default": False},
                    {"name": "Google Deutsch", "lang": "de-DE", "local_service": False, "is_default": False},
                    {"name": "Microsoft Haruka - Japanese (Japan)", "lang": "ja-JP", "local_service": True, "is_default": False},
                ],
            },
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(win_local_later, host_os="Windows"))
        self.assertIs(win_local_later["speech"]["voices"][0]["local_service"], True)
        self.assertEqual(win_local_later["speech"]["voices"][0]["name"], "Microsoft Haruka - Japanese (Japan)")
        self.assertEqual(
            [v["name"] for v in win_local_later["speech"]["voices"][1:]],
            ["Google Deutsch", "Google US English", "Google français"],
        )
        self.assertFalse(auto_resolve.align_speech_default_voice(win_local_later, host_os="Windows"))

        # Same-OS desktop with ONLY remote voices (has_local=False, e.g. Linux desktop):
        # promotes matched locale to index 0 AND unconditionally sorts remaining remotes (i > 0) canonically.
        linux_remote = {
            "navigator": {"platform": "Linux x86_64", "language": "fr-FR"},
            "speech": {
                "voices": [
                    {"name": "Google 日本語", "lang": "ja-JP", "local_service": False, "is_default": True},
                    {"name": "Google US English", "lang": "en-US", "local_service": False, "is_default": False},
                    {"name": "Google français", "lang": "fr-FR", "local_service": False, "is_default": False},
                    {"name": "Google Deutsch", "lang": "de-DE", "local_service": False, "is_default": False},
                ],
            },
        }
        self.assertTrue(auto_resolve.align_speech_default_voice(linux_remote, host_os="Linux"))
        self.assertEqual(linux_remote["speech"]["voices"][0]["name"], "Google français")
        self.assertIs(linux_remote["speech"]["voices"][0]["is_default"], True)
        self.assertEqual(
            [v["name"] for v in linux_remote["speech"]["voices"][1:]],
            ["Google Deutsch", "Google US English", "Google 日本語"],
        )
        self.assertFalse(auto_resolve.align_speech_default_voice(linux_remote, host_os="Linux"))


if __name__ == "__main__":
    unittest.main()
