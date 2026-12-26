"""#147: a profile reports only an OS version Chrome itself can report.

Run: python3 -m unittest discover -s sdks/python/tests (or pytest)."""
import importlib.util
import json
import sys
import types
import unittest
from pathlib import Path

# randomize.py imports `.host`; give it a package with a stand-in for that.
_PKG = "shardx_pv_test"
_pkg = types.ModuleType(_PKG)
_pkg.__path__ = []
_host = types.ModuleType(f"{_PKG}.host")
_host.host_logical_cores = lambda: 8
_host.host_ram_bucket_gb = lambda: 16
sys.modules[_PKG] = _pkg
sys.modules[f"{_PKG}.host"] = _host
RANDOMIZE_PY = Path(__file__).resolve().parents[1] / "shardx" / "randomize.py"
_spec = importlib.util.spec_from_file_location(f"{_PKG}.randomize", RANDOMIZE_PY)
rz = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = rz
_spec.loader.exec_module(rz)

M1 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M1, Unspecified Version)"
M4 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M4 Pro, Unspecified Version)"
M5 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M5, Unspecified Version)"


def profile(platform, version, renderer=""):
    return {"navigator": {"platform": platform, "platform_version": version},
            "client_hints": {"platform_version": version},
            "webgl": {"renderer": renderer}}


def pv(cfg):
    return cfg["navigator"]["platform_version"], cfg["client_hints"]["platform_version"]


class PlatformVersionTest(unittest.TestCase):
    def test_windows_keeps_what_chrome_reports_and_moves_the_rest(self):
        for old, new in (("10.0.0", "10.0.0"), ("14.0.0", "14.0.0"), ("15.0.0", "15.0.0"),
                         ("19.0.0", "19.0.0"), ("13.0.0", "19.0.0"), ("16.0.0", "19.0.0"),
                         ("17.0.0", "19.0.0"), ("20.0.0", "19.0.0"), ("5.0.0", "10.0.0"),
                         ("12.0.0", "10.0.0"), ("", "19.0.0"), ("x", "19.0.0")):
            cfg = profile("Windows", old)
            self.assertEqual(rz.settle_platform_version_for_host(cfg, None), old != new, old)
            self.assertEqual(pv(cfg), (new, new), old)

    def test_mac_gets_three_parts_and_a_version_its_chip_runs(self):
        for old, gpu, new in (("15.6.1", M1, "15.6.1"), ("15.4", M1, "15.4.0"), ("26", M1, "26.0.0"),
                              ("14.7", M1, "14.7.0"), ("14.7", M4, "15.8.2"), ("15.6.1", M4, "15.6.1"),
                              ("15.6.1", M5, "26.7.2"), ("26.1", M5, "26.1.0"), ("10.15.7", M1, "26.7.2"),
                              ("", M1, "26.7.2"), ("15.6.1.2", M1, "26.7.2")):
            cfg = profile("macOS", old, gpu)
            rz.settle_platform_version(cfg)
            self.assertEqual(pv(cfg), (new, new), (old, gpu))
            self.assertFalse(rz.settle_platform_version(cfg), (old, "once"))

    def test_client_hints_win_and_navigator_is_brought_along(self):
        cfg = profile("Windows", "15.0.0")
        cfg["navigator"]["platform_version"] = "17.0.0"
        self.assertTrue(rz.settle_platform_version_for_host(cfg, None))
        self.assertEqual(pv(cfg), ("15.0.0", "15.0.0"))

    def test_linux_and_phones_are_left_alone(self):
        self.assertFalse(rz.settle_platform_version(profile("Linux", "6.8.0")))
        self.assertFalse(rz.settle_platform_version(profile("Android", "16.0.0")))

    def test_every_pool_value_is_already_settled(self):
        for v in rz.WINDOWS_PLATFORM_VERSIONS:
            self.assertFalse(rz.settle_platform_version_for_host(profile("Windows", v), None), v)
        for v in rz.MACOS_PLATFORM_VERSIONS:
            self.assertFalse(rz.settle_platform_version(profile("macOS", v, M1)), v)
        for _ in range(200):
            cfg = profile("macOS", "", M5)
            rz.randomize_platform_version(cfg)
            self.assertGreaterEqual(int(pv(cfg)[0].split(".")[0]), 26, pv(cfg))
            self.assertFalse(rz.settle_platform_version(cfg))


ALL = ["subgroups", "subgroup-size-control", "texture-compression-unaligned", "atomic-vec2u-min-max", "shader-f16"]


def with_features(version, platform="Windows", features=None):
    cfg = profile(platform, version, "ANGLE (NVIDIA)")
    cfg["webgpu"] = {"features": list(ALL if features is None else features)}
    return cfg


class Windows11WebGpuFeaturesTest(unittest.TestCase):
    """#229: Chrome on Windows 10 reports none of the features its D3D12 runtime lacks."""

    def test_windows_10_reports_none_of_the_windows_11_webgpu_features(self):
        ten = with_features("10.0.0")
        self.assertTrue(rz.drop_windows11_webgpu_features(ten))
        self.assertEqual(ten["webgpu"]["features"], ["subgroups", "shader-f16"])
        self.assertFalse(rz.drop_windows11_webgpu_features(ten), "once")
        # Windows 11, an unreadable version (the engine's 11), another OS and a host-own list stay.
        for keep in (with_features("19.0.0"), with_features("15.0.0"), with_features(""),
                     with_features("10.0.0", "macOS"), with_features("10.0.0", features=[])):
            before = json.dumps(keep)
            self.assertFalse(rz.drop_windows11_webgpu_features(keep))
            self.assertEqual(json.dumps(keep), before)

    def test_a_new_windows_version_takes_the_features_that_go_with_it(self):
        for _ in range(200):
            cfg = with_features("19.0.0")
            rz.randomize_platform_version(cfg)
            want = 2 if rz.claims_windows10(cfg) else 5
            self.assertEqual(len(cfg["webgpu"]["features"]), want, pv(cfg))


class Windows10HostClampingTest(unittest.TestCase):
    """Issue #6: Windows 10 host build detection and clamping."""

    def test_parse_and_predicate(self):
        self.assertEqual(rz.WINDOWS_11_FIRST_BUILD, 22000)
        self.assertEqual(
            rz.WINDOWS11_WEBGPU_FEATURES,
            ("subgroup-size-control", "texture-compression-unaligned", "atomic-vec2u-min-max"),
        )
        self.assertEqual(rz.parse_windows_version_build("10.0.19045"), 19045)
        self.assertEqual(rz.parse_windows_version_build("10.0.22631"), 22631)
        self.assertEqual(rz.parse_windows_version_build("10.0.26100"), 26100)
        self.assertIsNone(rz.parse_windows_version_build("10.0.0"))
        self.assertIsNone(rz.parse_windows_version_build("6.8.0-45-generic"))
        self.assertIsNone(rz.parse_windows_version_build("not-a-version"))

        self.assertTrue(rz.is_windows_10_host_build(19045))
        self.assertTrue(rz.is_windows_10_host_build(21999))
        self.assertFalse(rz.is_windows_10_host_build(22000))
        self.assertFalse(rz.is_windows_10_host_build(22631))
        self.assertFalse(rz.is_windows_10_host_build(26100))
        self.assertFalse(rz.is_windows_10_host_build(0))
        self.assertFalse(rz.is_windows_10_host_build(-1))
        self.assertFalse(rz.is_windows_10_host_build(None))
        self.assertFalse(rz.is_windows_10_host_build(True))

        if sys.platform != "win32":
            self.assertIsNone(rz.host_windows_build())

    def test_win10_host_clamps_randomize_and_settle_idempotently(self):
        for _ in range(100):
            cfg = with_features("19.0.0")
            rz.randomize_platform_version_for_host(cfg, 19045)
            self.assertEqual(pv(cfg), ("10.0.0", "10.0.0"))
            self.assertEqual(cfg["webgpu"]["features"], ["subgroups", "shader-f16"])

        # Injectable parameter on randomize_platform_version works identically.
        cfg_inj = with_features("19.0.0")
        rz.randomize_platform_version(cfg_inj, host_windows_build=19045)
        self.assertEqual(pv(cfg_inj), ("10.0.0", "10.0.0"))
        self.assertEqual(cfg_inj["webgpu"]["features"], ["subgroups", "shader-f16"])

        # Non-Windows profiles are untouched on a Win10 host.
        mac = with_features("15.8.2", "macOS")
        rz.randomize_platform_version_for_host(mac, 19045)
        self.assertNotEqual(pv(mac)[0], "10.0.0")
        self.assertEqual(len(mac["webgpu"]["features"]), 5)
        self.assertFalse(rz.settle_platform_version_for_host(with_features("15.8.2", "macOS"), 19045))
        self.assertFalse(rz.settle_platform_version_for_host(profile("Linux", "6.8.0"), 19045))
        self.assertFalse(rz.settle_platform_version_for_host(profile("Android", "16.0.0"), 19045))

        for old in ("15.0.0", "19.0.0", "13.0.0", ""):
            cfg = with_features(old)
            self.assertTrue(rz.settle_platform_version_for_host(cfg, 19045), old)
            self.assertEqual(pv(cfg), ("10.0.0", "10.0.0"), old)
            self.assertEqual(cfg["webgpu"]["features"], ["subgroups", "shader-f16"], old)
            self.assertFalse(rz.settle_platform_version_for_host(cfg, 19045), f"idempotent: {old}")

        # Already 10.0.0 on Win10 host still strips stale Win11 WebGPU features.
        stale = with_features("10.0.0")
        self.assertTrue(rz.settle_platform_version_for_host(stale, 19045))
        self.assertEqual(stale["webgpu"]["features"], ["subgroups", "shader-f16"])
        self.assertFalse(rz.settle_platform_version_for_host(stale, 19045))

    def test_win11_and_non_windows_hosts_preserve_win11_versions_and_features(self):
        for build in (26100, None):
            seen = set()
            for _ in range(200):
                cfg = with_features("19.0.0")
                rz.randomize_platform_version_for_host(cfg, build)
                seen.add(pv(cfg)[0])
                want = 2 if rz.claims_windows10(cfg) else 5
                self.assertEqual(len(cfg["webgpu"]["features"]), want, (build, pv(cfg)))
            self.assertIn("19.0.0", seen, build)
            self.assertIn("10.0.0", seen, build)

            for ver in ("15.0.0", "19.0.0"):
                cfg = with_features(ver)
                self.assertFalse(rz.settle_platform_version_for_host(cfg, build), (build, ver))
                self.assertEqual(pv(cfg), (ver, ver))
                self.assertEqual(len(cfg["webgpu"]["features"]), 5)


if __name__ == "__main__":
    unittest.main()
