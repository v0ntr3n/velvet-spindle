"""Anti-bot parity tests for Python SDK: TZ env syncing, landscape --window-size,
fill_window_from_screen, real_gpu passthrough, create_profile defaults + macOS hw lookup,
desktop Linux webauthn.uvpa=False, proxy auto-resolve fail-closed, x86 core ceiling.

Run: python3 -m unittest discover -s sdks/python/tests (or pytest)."""
import copy
import importlib.util
import json
import sys
import tempfile
import types
import unittest
from pathlib import Path

if "httpx" not in sys.modules:
    try:
        import httpx  # noqa: F401
    except ImportError:
        sys.modules["httpx"] = types.ModuleType("httpx")

# Stub patchright if absent so tests run in bare stdlib environments.
if "patchright" not in sys.modules:
    _pw = types.ModuleType("patchright")
    _pw_async = types.ModuleType("patchright.async_api")
    _pw_async.Browser = object
    _pw_async.async_playwright = object
    sys.modules["patchright"] = _pw
    sys.modules["patchright.async_api"] = _pw_async

PKG = Path(__file__).resolve().parents[1] / "shardx"
_NS = "shardx_antibot_parity_test"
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
profile_mod = sys.modules[f"{_NS}.profile"]
proxy_mod = sys.modules[f"{_NS}.proxy"]
randomize_mod = sys.modules[f"{_NS}.randomize"]
runtime_mod = sys.modules[f"{_NS}.runtime"]
screen_mod = sys.modules[f"{_NS}.screen"]
geo_mod = sys.modules[f"{_NS}.geo"]


class AntiBotParityTest(unittest.TestCase):
    def test_valid_iana_timezone_and_build_browser_env(self):
        for ok in ("America/Chicago", "Asia/Ho_Chi_Minh", "America/Argentina/Buenos_Aires", "Etc/GMT+5", "UTC", "GMT"):
            self.assertTrue(browser_mod.valid_iana_timezone(ok), ok)
        for bad in ("", "  ", "auto", "AUTO", "EST", "../etc/passwd", "/America/Chicago", "America/", "America/New York", None, 42):
            self.assertFalse(browser_mod.valid_iana_timezone(bad), repr(bad))

        env = browser_mod.build_browser_env({"timezone": "America/Chicago"}, base_env={"PATH": "/usr/bin", "TZ": "UTC"})
        self.assertEqual(env["TZ"], "America/Chicago")

        custom = browser_mod.build_browser_env(
            {"timezone": "America/Chicago"},
            base_env={"TZ": "UTC"},
            user_env={"TZ": "Europe/London"},
        )
        self.assertEqual(custom["TZ"], "Europe/London")

        auto_env = browser_mod.build_browser_env({"timezone": "auto"}, base_env={"TZ": "UTC"})
        self.assertEqual(auto_env["TZ"], "UTC")

        invalid_env = browser_mod.build_browser_env({"timezone": "not a tz"}, base_env={})
        self.assertNotIn("TZ", invalid_env)

    def test_fill_window_and_real_screen_window_size(self):
        cfg = {
            "navigator": {"platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)"},
            "screen": {"width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1080},
            "window": {"keep_focus": True},
        }
        self.assertTrue(screen_mod.fill_window_from_screen(cfg))
        self.assertEqual(cfg["window"], {
            "keep_focus": True,
            "outer_width": 1920,
            "outer_height": 1078,
            "inner_width": 1920,
            "inner_height": 991,
        })
        self.assertFalse(screen_mod.fill_window_from_screen(cfg))
        self.assertEqual(screen_mod.real_screen_window_size(cfg), (1920, 1078))
        self.assertEqual(
            screen_mod.real_screen_window_size({"screen": {"width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1040}}),
            (1920, 1038),
        )
        self.assertTrue(screen_mod.apply_screen_strategy_with_host(copy.deepcopy(cfg), "use_host", (1920, 1080), 1.0))
        self.assertFalse(screen_mod.apply_screen_strategy_with_host(copy.deepcopy(cfg), "use_host", None, None))
        self.assertFalse(screen_mod.apply_screen_strategy_with_host(copy.deepcopy(cfg), "profile", (1920, 1080), 1.0))

    def test_build_launch_args_and_real_gpu(self):
        win = profile_mod.Profile({
            "navigator": {"platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"},
            "screen": {"width": 1920, "height": 1080, "avail_width": 1920, "avail_height": 1032},
            "window": {"outer_width": 1920, "outer_height": 1031, "inner_width": 1920, "inner_height": 944},
            "webgl": {"vendor": "Google Inc. (NVIDIA)", "renderer": "ANGLE (NVIDIA)"},
            "webgpu": {"vendor": "nvidia", "limits": {"maxBufferSize": 1024}},
        }, id="p1")

        argv = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=True,
            use_real_gpu=False,
            x11=True,
        )
        self.assertIn("--shardx-real-screen", argv)
        self.assertIn("--window-size=1920,1031", argv)
        self.assertIn("--ozone-platform=x11", argv)
        self.assertIn("--hide-crash-restore-bubble", argv)
        self.assertNotIn("--restore-last-session", argv)
        self.assertNotIn("--disable-features=WebGPUService", argv)
        self.assertNotIn("--disable-features=WebGPU", argv)
        self.assertIn("--shardx-camera", argv)

        # Extra args override avoids duplicate --window-size / --ozone-platform.
        custom = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=True,
            use_real_gpu=False,
            x11=True,
            extra_args=["--window-size=1280,720", "--ozone-platform=wayland"],
        )
        self.assertEqual(len([a for a in custom if a.startswith("--window-size")]), 1)
        self.assertEqual(len([a for a in custom if a.startswith("--ozone-platform")]), 1)

        # use_real_screen=False omits --shardx-real-screen and --window-size.
        no_host = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            x11=False,
        )
        self.assertNotIn("--shardx-real-screen", no_host)
        self.assertFalse(any(a.startswith("--window-size") for a in no_host))
        self.assertNotIn("--ozone-platform=x11", no_host)

        # use_real_gpu strips webgl/webgpu, sets _meta.real_gpu, and skips --disable-features=WebGPUService.
        win.use_real_gpu()
        self.assertTrue(win.uses_real_gpu)
        self.assertNotIn("webgl", win.config)
        self.assertNotIn("webgpu", win.config)
        self.assertFalse(win.has_webgpu)
        rg_argv = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=True,
        )
        self.assertNotIn("--disable-features=WebGPUService", rg_argv)
        self.assertNotIn("--disable-features=WebGPU", rg_argv)

        # Without real_gpu, a Windows profile lacking webgpu gets --disable-features=WebGPUService.
        no_gpu_win = profile_mod.Profile({"navigator": {"platform": "Windows"}}, id="p2")
        disabled_wgpu = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=no_gpu_win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            cdp=False,
        )
        self.assertIn("--disable-features=WebGPUService", disabled_wgpu)
        self.assertNotIn("--disable-features=WebGPU", disabled_wgpu)
        self.assertNotIn("--remote-debugging-port=0", disabled_wgpu)
        self.assertNotIn("--shardx-automation", disabled_wgpu)

        cdp_argv = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=no_gpu_win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            cdp=True,
            camera=False,
        )
        self.assertIn("--remote-debugging-port=0", cdp_argv)
        self.assertNotIn("--remote-allow-origins=*", cdp_argv)
        self.assertIn("--shardx-automation", cdp_argv)
        self.assertNotIn("--shardx-camera", cdp_argv)

        # Operator extra_args `--disable-features=...` merges WebGPUService instead of clobbering it.
        merged_argv = browser_mod.build_launch_args(
            binary_path="/bin/chrome",
            profile=no_gpu_win,
            fp_file="/tmp/fp.json",
            udd="/tmp/udd",
            use_real_screen=False,
            use_real_gpu=False,
            extra_args=["--disable-features=TranslateUI"],
        )
        self.assertEqual(
            [a for a in merged_argv if a.startswith("--disable-features=")],
            ["--disable-features=TranslateUI,WebGPUService"],
        )
        self.assertNotIn("--hide-crash-restore-bubble", cdp_argv)

    def test_adopt_library_fields_forces_linux_webauthn_uvpa_false(self):
        lib = Path(tempfile.mkdtemp(prefix="shardx-uvpa-"))
        linux = {"navigator": {"platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)"}, "webauthn": {"uvpa": True}}
        runtime_mod.adopt_library_fields(linux, lib)
        self.assertIs(linux["webauthn"]["uvpa"], False)

        linux_bare = {"navigator": {"platform": "Linux"}}
        runtime_mod.adopt_library_fields(linux_bare, lib)
        self.assertEqual(linux_bare["webauthn"], {"uvpa": False})

        win = {"navigator": {"platform": "Windows"}, "webauthn": {"uvpa": True}}
        runtime_mod.adopt_library_fields(win, lib)
        self.assertIs(win["webauthn"]["uvpa"], True)

        phone = {
            "navigator": {"platform": "Linux armv81", "user_agent": "Mozilla/5.0 (Linux; Android 14; K) Mobile"},
            "client_hints": {"mobile": True},
            "webauthn": {"uvpa": True},
        }
        runtime_mod.adopt_library_fields(phone, lib)
        self.assertIs(phone["webauthn"]["uvpa"], True)

    def test_resolve_auto_fields_proxy_fails_closed_without_direct_fallback(self):
        calls = []
        cfg = {
            "timezone": "auto",
            "icu_locale": "pl-PL",
            "navigator": {"language": "auto"},
            "geolocation": {"mode": "auto"},
        }
        proxy = proxy_mod.parse_proxy("http://127.0.0.1:9999")

        def failing_lookup(p):
            calls.append(p)
            raise RuntimeError("proxy down")

        geo = auto_resolve.resolve_auto_fields(cfg, proxy, geo_lookup=failing_lookup)
        self.assertIsNone(geo)
        self.assertEqual(calls, [proxy], "must NOT fall back to direct lookup (None)")
        self.assertEqual(cfg["timezone"], "UTC")
        self.assertEqual(cfg["navigator"]["language"], "en-US")
        self.assertEqual(cfg["icu_locale"], "en-US")
        self.assertNotIn("geolocation", cfg)

        # Prime meridian / equator coords with a single zero coordinate are kept.
        eq_cfg = {"timezone": "auto", "navigator": {"language": "auto"}, "geolocation": {"mode": "auto"}}
        auto_resolve.resolve_auto_fields(
            eq_cfg,
            proxy,
            geo_lookup=lambda _p: geo_mod.GeoInfo(
                ip="1.2.3.4", country="UK", country_code="GB", region="", city="London",
                isp="", timezone="Europe/London", latitude=51.5, longitude=0.0, provider="mock",
            ),
        )
        self.assertEqual(eq_cfg["geolocation"], {"mode": "manual", "latitude": 51.5, "longitude": 0.0, "accuracy": 50.0})

    def test_x86_cores_clamped_to_host_and_macos_preset_lookup(self):
        for host in (4, 5, 6, 8, 12, 16, 24, 32, 64):
            for _ in range(100):
                c = randomize_mod.x86_cores_for(host)
                self.assertTrue(4 <= c <= host, (host, c))
        for host in (1, 2, 3):
            for _ in range(20):
                self.assertEqual(randomize_mod.x86_cores_for(host), 4)

        mac_cfg = {
            "_meta": {"gpu_preset_id": "mac-m4-mbp14"},
            "navigator": {"platform": "macOS", "hardware_concurrency": 99, "device_memory": 99},
        }
        randomize_mod.randomize_hardware(mac_cfg, profile_id="deadbeef0123456789abcdef01234567")
        self.assertEqual(mac_cfg["navigator"]["hardware_concurrency"], 10)
        self.assertIn(mac_cfg["navigator"]["device_memory"], (16, 32))

    def test_create_profile_defaults_and_macos_hw_and_real_gpu(self):
        root = Path(tempfile.mkdtemp(prefix="shardx-create-"))
        cache_dir = root / "cache"
        profiles_dir = root / "profiles"
        fp_dir = cache_dir / "fingerprints"
        fp_dir.mkdir(parents=True, exist_ok=True)
        (fp_dir / "mac-m4-mbp14.json").write_text(json.dumps({
            "name": "mac-m4-mbp14",
            "timezone": "Europe/Warsaw",
            "icu_locale": "pl-PL",
            "navigator": {
                "platform": "macOS",
                "language": "pl-PL",
                "accept_language": "pl-PL,pl;q=0.9",
                "languages": ["pl-PL", "pl"],
                "hardware_concurrency": 99,
                "device_memory": 99,
            },
            "webgl": {"vendor": "Google Inc. (Apple)", "renderer": "ANGLE (Apple, ANGLE Metal Renderer: Apple M4, Unspecified Version)"},
            "webgpu": {"vendor": "apple", "limits": {"maxBufferSize": 1024}},
        }), encoding="utf-8")

        sdk = sdk_mod.ShardX(cache_dir=str(cache_dir), profiles_dir=str(profiles_dir))
        sdk.runtime.install = lambda force=False: None
        p = sdk.create_profile("mac-m4-mbp14", real_gpu=True)

        self.assertEqual(p.config["timezone"], "auto")
        self.assertIsNone(p.config["icu_locale"])
        self.assertEqual(p.config["geolocation"], {"mode": "auto"})
        self.assertEqual(p.config["navigator"]["language"], "auto")
        self.assertNotIn("accept_language", p.config["navigator"])
        self.assertNotIn("languages", p.config["navigator"])
        self.assertEqual(p.config["_meta"]["gpu_preset_id"], "mac-m4-mbp14")
        self.assertEqual(p.config["navigator"]["hardware_concurrency"], 10)
        self.assertIn(p.config["navigator"]["device_memory"], (16, 32))
        self.assertTrue(p.uses_real_gpu)
        self.assertNotIn("webgl", p.config)
        self.assertNotIn("webgpu", p.config)


if __name__ == "__main__":
    unittest.main()
