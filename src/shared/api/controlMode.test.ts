// node --test: control mode normalization, status classification, mock capability builder,
// and automation palette schema (`npm run test:unit`).
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  CONTROL_MODES,
  buildMockControlCapabilities,
  controlStatusKind,
  isControlMode,
  normalizeControlMode,
  normalizeStepControlMode,
  osInputBackendForPlatform,
} from "./controlMode.ts";
import { CONTROL_MODE_BLOCK_KINDS, CONTROL_MODE_PARAM, PALETTE } from "../../entities/automation/model/palette.ts";

const ROOT = fileURLToPath(new URL("../../../", import.meta.url));

test("normalizeControlMode accepts canonical values, Rust FromStr aliases, and falls back cleanly", () => {
  assert.deepEqual(CONTROL_MODES, ["auto", "os_input", "motion_cdp"]);
  assert.equal(isControlMode("auto"), true);
  assert.equal(isControlMode("os_input"), true);
  assert.equal(isControlMode("motion_cdp"), true);
  assert.equal(isControlMode("invalid"), false);
  assert.equal(isControlMode(null), false);

  assert.equal(normalizeControlMode("auto"), "auto");
  assert.equal(normalizeControlMode("  OS_INPUT  "), "os_input");
  assert.equal(normalizeControlMode("os-input"), "os_input");
  assert.equal(normalizeControlMode("win32"), "os_input");
  assert.equal(normalizeControlMode("motion-cdp"), "motion_cdp");
  assert.equal(normalizeControlMode("cdp"), "motion_cdp");
  assert.equal(normalizeControlMode("", "motion_cdp"), "motion_cdp");
  assert.equal(normalizeControlMode(undefined), "auto");
  assert.equal(normalizeControlMode(null), "auto");
  assert.equal(normalizeControlMode("bogus", "os_input"), "os_input");
});

test("normalizeStepControlMode treats blank or unknown values as inherit default", () => {
  assert.equal(normalizeStepControlMode(undefined), "");
  assert.equal(normalizeStepControlMode(null), "");
  assert.equal(normalizeStepControlMode(""), "");
  assert.equal(normalizeStepControlMode("   "), "");
  assert.equal(normalizeStepControlMode("unknown"), "");
  assert.equal(normalizeStepControlMode("auto"), "auto");
  assert.equal(normalizeStepControlMode("os_input"), "os_input");
  assert.equal(normalizeStepControlMode("motion_cdp"), "motion_cdp");
});

test("controlStatusKind classifies zero-CDP, OS input, Motion CDP, and offline states", () => {
  const base = {
    profile_id: "p1",
    running: true,
    pid: 1234,
    cdp_enabled: false,
    cdp_ws_url: null,
    bus_connected: true,
    bus_rpc_v2: true,
    os_input_available: true,
    os_input_backend: "win32",
    recommended_mode: "os_input" as const,
  };
  assert.equal(controlStatusKind(base), "zero_cdp");
  assert.equal(controlStatusKind({ ...base, cdp_enabled: true, cdp_ws_url: "ws://127.0.0.1:9222/mock" }), "os_input");
  assert.equal(controlStatusKind({ ...base, bus_rpc_v2: false }), "os_input");
  assert.equal(controlStatusKind({ ...base, cdp_enabled: true, os_input_available: false, recommended_mode: "motion_cdp" }), "motion_cdp");
  assert.equal(controlStatusKind({ ...base, running: false, pid: null }), "offline");
  assert.equal(controlStatusKind(null), "offline");
});

test("buildMockControlCapabilities mirrors desktop, mobile, CDP, and stopped states", () => {
  assert.equal(osInputBackendForPlatform("Windows"), "win32");
  assert.equal(osInputBackendForPlatform("Linux"), "linux");
  assert.equal(osInputBackendForPlatform("macOS"), "unsupported");

  const stopped = buildMockControlCapabilities({ profileId: "p1", running: undefined, hostPlatform: "Windows" });
  assert.equal(stopped.running, false);
  assert.equal(stopped.pid, null);
  assert.equal(stopped.os_input_available, true);
  assert.equal(stopped.os_input_backend, "win32");
  assert.equal(stopped.recommended_mode, "motion_cdp");
  assert.equal(controlStatusKind(stopped), "offline");

  const zeroCdp = buildMockControlCapabilities({ profileId: "p1", running: { pid: 48210 }, hostPlatform: "Windows" });
  assert.equal(zeroCdp.running, true);
  assert.equal(zeroCdp.cdp_enabled, false);
  assert.equal(zeroCdp.cdp_ws_url, null);
  assert.equal(zeroCdp.bus_connected, true);
  assert.equal(zeroCdp.bus_rpc_v2, true);
  assert.equal(zeroCdp.recommended_mode, "os_input");
  assert.equal(controlStatusKind(zeroCdp), "zero_cdp");

  const withCdp = buildMockControlCapabilities({ profileId: "p1", running: { pid: 48210, cdp: true }, hostPlatform: "Linux" });
  assert.equal(withCdp.cdp_enabled, true);
  assert.equal(withCdp.os_input_backend, "linux");
  assert.match(withCdp.cdp_ws_url ?? "", /^ws:\/\/127\.0\.0\.1:\d+\//);
  assert.equal(controlStatusKind(withCdp), "os_input");

  const macos = buildMockControlCapabilities({ profileId: "p1", running: { pid: 48210, cdp: true }, hostPlatform: "macOS" });
  assert.equal(macos.os_input_available, false);
  assert.equal(macos.os_input_backend, "unsupported");
  assert.equal(macos.recommended_mode, "motion_cdp");
  assert.equal(controlStatusKind(macos), "motion_cdp");

  const mobile = buildMockControlCapabilities({ profileId: "p1", running: { pid: 48210, cdp: true }, hostPlatform: "Windows", isMobile: true });
  assert.equal(mobile.recommended_mode, "motion_cdp");
  assert.equal(controlStatusKind(mobile), "motion_cdp");
});

test("interactive desktop blocks in PALETTE expose the controlMode override param with all 3 locales", () => {
  const byKind = new Map(PALETTE.flatMap((c) => c.blocks).map((b) => [b.kind, b]));
  for (const kind of CONTROL_MODE_BLOCK_KINDS) {
    const spec = byKind.get(kind);
    assert.ok(spec, `missing block spec for ${kind}`);
    const prm = spec.params.find((p) => p.name === "controlMode");
    assert.ok(prm, `missing controlMode param on ${kind}`);
    assert.equal(prm.kind, "select");
    assert.deepEqual(prm.options, ["", "auto", "os_input", "motion_cdp"]);
    assert.equal(prm.default, undefined);
    assert.deepEqual(prm.optionLabels, CONTROL_MODE_PARAM.optionLabels);
  }

  for (const lang of ["en", "ru", "zh"]) {
    const dict = JSON.parse(readFileSync(join(ROOT, `src/shared/i18n/locales/${lang}.json`), "utf8")) as Record<string, string>;
    assert.ok(dict[CONTROL_MODE_PARAM.label], `${lang}: missing ${CONTROL_MODE_PARAM.label}`);
    for (const key of Object.values(CONTROL_MODE_PARAM.optionLabels ?? {})) {
      assert.ok(dict[key], `${lang}: missing ${key}`);
    }
  }
});

test("dev mock wires get_control_capabilities, bus_rpc_call, and default_control_mode", () => {
  const handlersSrc = readFileSync(join(ROOT, "src/dev/mock/handlers.ts"), "utf8");
  assert.match(handlersSrc, /get_control_capabilities\s*:/);
  assert.match(handlersSrc, /bus_rpc_call\s*:/);
  assert.match(handlersSrc, /default_control_mode/);
});
