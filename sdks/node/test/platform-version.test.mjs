// #147: a profile reports only an OS version Chrome itself can report.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  randomizePlatformVersion, randomizePlatformVersionForHost,
  settlePlatformVersion, settlePlatformVersionForHost,
  MACOS_PLATFORM_VERSIONS, WINDOWS_PLATFORM_VERSIONS,
  WINDOWS_11_FIRST_BUILD, WINDOWS11_WEBGPU_FEATURES,
  claimsWindows10, dropWindows11WebGpuFeatures,
  hostWindowsBuild, isWindows10HostBuild, parseWindowsReleaseBuild,
} from "../dist/randomize.js";

const M1 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M1, Unspecified Version)";
const M4 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M4 Pro, Unspecified Version)";
const M5 = "ANGLE (Apple, ANGLE Metal Renderer: Apple M5, Unspecified Version)";

const profile = (platform, version, renderer = "") => ({
  navigator: { platform, platform_version: version },
  client_hints: { platform_version: version },
  webgl: { renderer },
});
const pv = (c) => [c.navigator.platform_version, c.client_hints.platform_version];

test("Windows keeps what Chrome reports and moves the rest", () => {
  for (const [from, to] of [
    ["10.0.0", "10.0.0"], ["14.0.0", "14.0.0"], ["15.0.0", "15.0.0"], ["19.0.0", "19.0.0"],
    ["13.0.0", "19.0.0"], ["16.0.0", "19.0.0"], ["17.0.0", "19.0.0"], ["20.0.0", "19.0.0"],
    ["5.0.0", "10.0.0"], ["12.0.0", "10.0.0"], ["", "19.0.0"], ["x", "19.0.0"],
  ]) {
    const c = profile("Windows", from);
    assert.equal(settlePlatformVersionForHost(c, null), from !== to, from);
    assert.deepEqual(pv(c), [to, to], from);
  }
});

test("a Mac gets three parts and a version its chip runs", () => {
  for (const [from, gpu, to] of [
    ["15.6.1", M1, "15.6.1"], ["15.4", M1, "15.4.0"], ["26", M1, "26.0.0"],
    ["14.7", M1, "14.7.0"], ["14.7", M4, "15.8.2"], ["15.6.1", M4, "15.6.1"],
    ["15.6.1", M5, "26.7.2"], ["26.1", M5, "26.1.0"], ["10.15.7", M1, "26.7.2"],
    ["", M1, "26.7.2"], ["15.6.1.2", M1, "26.7.2"],
  ]) {
    const c = profile("macOS", from, gpu);
    settlePlatformVersion(c);
    assert.deepEqual(pv(c), [to, to], `${from} on ${gpu}`);
    assert.equal(settlePlatformVersion(c), false, `once: ${from}`);
  }
});

test("client_hints win and navigator is brought along", () => {
  const c = profile("Windows", "15.0.0");
  c.navigator.platform_version = "17.0.0";
  assert.equal(settlePlatformVersionForHost(c, null), true);
  assert.deepEqual(pv(c), ["15.0.0", "15.0.0"]);
});

test("Linux and phones are left alone", () => {
  assert.equal(settlePlatformVersion(profile("Linux", "6.8.0")), false);
  assert.equal(settlePlatformVersion(profile("Android", "16.0.0")), false);
});

test("every pool value is already settled, and an M5 draws 26 or later", () => {
  for (const v of WINDOWS_PLATFORM_VERSIONS) assert.equal(settlePlatformVersionForHost(profile("Windows", v), null), false, v);
  for (const v of MACOS_PLATFORM_VERSIONS) assert.equal(settlePlatformVersion(profile("macOS", v, M1)), false, v);
  for (let i = 0; i < 200; i++) {
    const c = profile("macOS", "", M5);
    randomizePlatformVersion(c);
    assert.ok(Number(pv(c)[0].split(".")[0]) >= 26, pv(c)[0]);
    assert.equal(settlePlatformVersion(c), false);
  }
});

// #229: Chrome on Windows 10 reports none of the features its D3D12 runtime lacks.
const ALL = ["subgroups", "subgroup-size-control", "texture-compression-unaligned", "atomic-vec2u-min-max", "shader-f16"];
const withFeatures = (version, platform = "Windows", features = ALL) =>
  ({ ...profile(platform, version, "ANGLE (NVIDIA)"), webgpu: { features: [...features] } });

test("Windows 10 reports none of the Windows 11 WebGPU features", () => {
  const ten = withFeatures("10.0.0");
  assert.equal(dropWindows11WebGpuFeatures(ten), true);
  assert.deepEqual(ten.webgpu.features, ["subgroups", "shader-f16"]);
  assert.equal(dropWindows11WebGpuFeatures(ten), false, "once");
  // Windows 11, an unreadable version (the engine's 11), another OS and a host-own list stay.
  for (const keep of [withFeatures("19.0.0"), withFeatures("15.0.0"), withFeatures(""),
                      withFeatures("10.0.0", "macOS"), withFeatures("10.0.0", "Windows", [])]) {
    const before = JSON.stringify(keep);
    assert.equal(dropWindows11WebGpuFeatures(keep), false);
    assert.equal(JSON.stringify(keep), before);
  }
});

test("a new Windows version takes the WebGPU features that go with it", () => {
  for (let i = 0; i < 200; i++) {
    const c = withFeatures("19.0.0");
    randomizePlatformVersion(c);
    assert.equal(c.webgpu.features.length, claimsWindows10(c) ? 2 : 5, pv(c)[0]);
  }
});

test("Windows 10 host build detection and clamping (Issue #6)", () => {
  assert.equal(WINDOWS_11_FIRST_BUILD, 22000);
  assert.deepEqual(WINDOWS11_WEBGPU_FEATURES, [
    "subgroup-size-control", "texture-compression-unaligned", "atomic-vec2u-min-max",
  ]);
  assert.equal(parseWindowsReleaseBuild("10.0.19045"), 19045);
  assert.equal(parseWindowsReleaseBuild("10.0.22631"), 22631);
  assert.equal(parseWindowsReleaseBuild("10.0.26100"), 26100);
  assert.equal(parseWindowsReleaseBuild("10.0.0"), null);
  assert.equal(parseWindowsReleaseBuild("6.8.0-45-generic"), null);
  assert.equal(parseWindowsReleaseBuild("not-a-version"), null);

  assert.equal(isWindows10HostBuild(19045), true);
  assert.equal(isWindows10HostBuild(21999), true);
  assert.equal(isWindows10HostBuild(22000), false);
  assert.equal(isWindows10HostBuild(22631), false);
  assert.equal(isWindows10HostBuild(26100), false);
  assert.equal(isWindows10HostBuild(0), false);
  assert.equal(isWindows10HostBuild(-1), false);
  assert.equal(isWindows10HostBuild(null), false);
  assert.equal(isWindows10HostBuild(undefined), false);

  if (process.platform !== "win32") {
    assert.equal(hostWindowsBuild(), null);
  }

  // On a Win10 host (19045), randomize ALWAYS picks 10.0.0 and strips Win11 WebGPU features.
  for (let i = 0; i < 100; i++) {
    const c = withFeatures("19.0.0");
    randomizePlatformVersionForHost(c, 19045);
    assert.deepEqual(pv(c), ["10.0.0", "10.0.0"]);
    assert.deepEqual(c.webgpu.features, ["subgroups", "shader-f16"]);
  }

  // Non-Windows profiles are untouched by Win10 host clamping.
  const mac = withFeatures("15.8.2", "macOS");
  randomizePlatformVersionForHost(mac, 19045);
  assert.notEqual(pv(mac)[0], "10.0.0");
  assert.equal(mac.webgpu.features.length, 5);
  assert.equal(settlePlatformVersionForHost(withFeatures("15.8.2", "macOS"), 19045), false);
  assert.equal(settlePlatformVersionForHost(profile("Linux", "6.8.0"), 19045), false);
  assert.equal(settlePlatformVersionForHost(profile("Android", "16.0.0"), 19045), false);

  // settlePlatformVersionForHost clamps Win11 versions on Win10 host and is idempotent.
  for (const from of ["15.0.0", "19.0.0", "13.0.0", ""]) {
    const c = withFeatures(from);
    assert.equal(settlePlatformVersionForHost(c, 19045), true, from);
    assert.deepEqual(pv(c), ["10.0.0", "10.0.0"], from);
    assert.deepEqual(c.webgpu.features, ["subgroups", "shader-f16"], from);
    assert.equal(settlePlatformVersionForHost(c, 19045), false, `idempotent: ${from}`);
  }
  // Already 10.0.0 on Win10 host still strips stale Win11 WebGPU features.
  const stale = withFeatures("10.0.0");
  assert.equal(settlePlatformVersionForHost(stale, 19045), true);
  assert.deepEqual(stale.webgpu.features, ["subgroups", "shader-f16"]);
  assert.equal(settlePlatformVersionForHost(stale, 19045), false);

  // On Win11 (26100) and non-Windows (null), Win11 versions & features stay intact.
  for (const build of [26100, null]) {
    const seen = new Set();
    for (let i = 0; i < 200; i++) {
      const c = withFeatures("19.0.0");
      randomizePlatformVersionForHost(c, build);
      seen.add(pv(c)[0]);
      assert.equal(c.webgpu.features.length, claimsWindows10(c) ? 2 : 5);
    }
    assert.ok(seen.has("19.0.0"), `expected 19.0.0 for build=${build}`);
    assert.ok(seen.has("10.0.0"), `expected 10.0.0 for build=${build}`);

    for (const ver of ["15.0.0", "19.0.0"]) {
      const c = withFeatures(ver);
      assert.equal(settlePlatformVersionForHost(c, build), false);
      assert.deepEqual(pv(c), [ver, ver]);
      assert.equal(c.webgpu.features.length, 5);
    }
  }
});
