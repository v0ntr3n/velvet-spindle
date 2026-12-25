"""Tests for DPR syncing and profile-OS taskbar inset in Python SDK screen strategies.

Run: python3 -m unittest discover -s sdks/python/tests -p 'test_screen_dpr.py'."""
import copy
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

PKG = Path(__file__).resolve().parents[1] / "shardx"
pkg = types.ModuleType("shardx_dpr_test")
pkg.__path__ = [str(PKG)]
sys.modules["shardx_dpr_test"] = pkg


def _load(name):
    spec = importlib.util.spec_from_file_location(f"shardx_dpr_test.{name}", PKG / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


_load("host")
_load("runtime")
screen = _load("screen")


class ScreenDprTest(unittest.TestCase):
    def test_use_host_preserves_windows_taskbar_and_syncs_dpr(self):
        cfg = {
            "navigator": {"platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"},
            "screen": {"width": 2048, "height": 1280, "avail_width": 2048, "avail_height": 1232, "device_pixel_ratio": 1.25},
            "window": {"outer_width": 2048, "outer_height": 1231, "inner_width": 2048, "inner_height": 1144},
        }
        screen.apply_screen_strategy_with_host(cfg, "use_host", (1920, 1080), 1.0)
        self.assertEqual(cfg["screen"]["width"], 1920)
        self.assertEqual(cfg["screen"]["height"], 1080)
        self.assertEqual(cfg["screen"]["avail_height"], 1032)
        self.assertEqual(cfg["screen"]["device_pixel_ratio"], 1.0)
        self.assertEqual(cfg["window"]["outer_height"], 1031)

    def test_use_host_defaults_windows_taskbar_to_40_when_absent(self):
        cfg = {
            "navigator": {"platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"},
            "screen": {"width": 1920, "height": 1080, "device_pixel_ratio": 1.25},
        }
        screen.apply_screen_strategy_with_host(cfg, "use_host", (1920, 1080), 1.0)
        self.assertEqual(cfg["screen"]["avail_height"], 1040)
        self.assertEqual(cfg["screen"]["device_pixel_ratio"], 1.0)

    def test_use_host_leaves_linux_without_taskbar_and_syncs_dpr(self):
        cfg = {
            "navigator": {"platform": "Linux", "user_agent": "Mozilla/5.0 (X11; Linux x86_64)"},
            "screen": {"width": 1808, "height": 1017, "avail_width": 1808, "avail_height": 1017, "device_pixel_ratio": 1.0625},
        }
        screen.apply_screen_strategy_with_host(cfg, "use_host", (1440, 900), 1.0)
        self.assertEqual(cfg["screen"]["width"], 1440)
        self.assertEqual(cfg["screen"]["height"], 900)
        self.assertEqual(cfg["screen"]["avail_height"], 900)
        self.assertEqual(cfg["screen"]["device_pixel_ratio"], 1.0)

    def test_cap_to_host_syncs_dpr_without_shrinking_when_host_is_larger(self):
        cfg = {
            "navigator": {"platform": "macOS", "user_agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)"},
            "screen": {"width": 1440, "height": 900, "avail_width": 1440, "avail_height": 875, "device_pixel_ratio": 2.0},
            "window": {"outer_width": 1440, "outer_height": 874, "inner_width": 1440, "inner_height": 787},
        }
        screen.apply_screen_strategy_with_host(cfg, "cap_to_host", (2560, 1440), 1.0)
        self.assertEqual(cfg["screen"]["width"], 1440)
        self.assertEqual(cfg["screen"]["height"], 900)
        self.assertEqual(cfg["screen"]["avail_height"], 875)
        self.assertEqual(cfg["screen"]["device_pixel_ratio"], 1.0)

    def test_profile_mode_keeps_screen_and_dpr_untouched(self):
        cfg = {
            "navigator": {"platform": "Windows", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"},
            "screen": {"width": 2048, "height": 1280, "avail_width": 2048, "avail_height": 1232, "device_pixel_ratio": 1.25},
            "window": {"outer_width": 2048, "outer_height": 1231, "inner_width": 2048, "inner_height": 1144},
        }
        before = copy.deepcopy(cfg)
        screen.apply_screen_strategy_with_host(cfg, "profile", (1920, 1080), 1.0)
        self.assertEqual(cfg, before)

    def test_mobile_keeps_screen_and_dpr_untouched(self):
        cfg = {
            "navigator": {"platform": "Linux armv81", "user_agent": "Mozilla/5.0 (Linux; Android 10; K) Chrome/158.0.0.0 Mobile"},
            "client_hints": {"mobile": True, "platform": "Android"},
            "screen": {"width": 412, "height": 892, "avail_width": 412, "avail_height": 892, "device_pixel_ratio": 3.5},
            "window": {"outer_width": 412, "outer_height": 892, "inner_width": 412, "inner_height": 806},
        }
        before = copy.deepcopy(cfg)
        screen.apply_screen_strategy_with_host(cfg, "use_host", (1920, 1080), 1.0)
        screen.apply_screen_strategy_with_host(cfg, "cap_to_host", (1920, 1080), 1.0)
        self.assertEqual(cfg, before)


if __name__ == "__main__":
    unittest.main()
