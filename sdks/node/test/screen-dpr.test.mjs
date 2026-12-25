import { test } from "node:test";
import assert from "node:assert/strict";
import { applyScreenStrategyWithHost } from "../dist/screen.js";

test("use_host preserves Windows taskbar inset and syncs DPR to host scale", () => {
  const cfg = {
    navigator: { platform: "Windows", user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
    screen: { width: 2048, height: 1280, avail_width: 2048, avail_height: 1232, device_pixel_ratio: 1.25 },
    window: { outer_width: 2048, outer_height: 1231, inner_width: 2048, inner_height: 1144 },
  };
  applyScreenStrategyWithHost(cfg, "use_host", [1920, 1080], 1);
  assert.equal(cfg.screen.width, 1920);
  assert.equal(cfg.screen.height, 1080);
  assert.equal(cfg.screen.avail_width, 1920);
  assert.equal(cfg.screen.avail_height, 1032);
  assert.equal(cfg.screen.device_pixel_ratio, 1);
  assert.equal(cfg.window.outer_height, 1031);
});

test("use_host defaults Windows taskbar inset to 40 when profile omits avail_height", () => {
  const cfg = {
    navigator: { platform: "Windows", user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
    screen: { width: 1920, height: 1080, device_pixel_ratio: 1.25 },
  };
  applyScreenStrategyWithHost(cfg, "use_host", [1920, 1080], 1);
  assert.equal(cfg.screen.avail_height, 1040);
  assert.equal(cfg.screen.device_pixel_ratio, 1);
});

test("use_host leaves Linux desktop without taskbar inset and syncs DPR", () => {
  const cfg = {
    navigator: { platform: "Linux", user_agent: "Mozilla/5.0 (X11; Linux x86_64)" },
    screen: { width: 1808, height: 1017, avail_width: 1808, avail_height: 1017, device_pixel_ratio: 1.0625 },
  };
  applyScreenStrategyWithHost(cfg, "use_host", [1440, 900], 1);
  assert.equal(cfg.screen.width, 1440);
  assert.equal(cfg.screen.height, 900);
  assert.equal(cfg.screen.avail_height, 900);
  assert.equal(cfg.screen.device_pixel_ratio, 1);
});

test("cap_to_host keeps screen dimensions on larger host while syncing DPR", () => {
  const cfg = {
    navigator: { platform: "macOS", user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" },
    screen: { width: 1440, height: 900, avail_width: 1440, avail_height: 875, device_pixel_ratio: 2 },
    window: { outer_width: 1440, outer_height: 874, inner_width: 1440, inner_height: 787 },
  };
  applyScreenStrategyWithHost(cfg, "cap_to_host", [2560, 1440], 1);
  assert.equal(cfg.screen.width, 1440);
  assert.equal(cfg.screen.height, 900);
  assert.equal(cfg.screen.avail_height, 875);
  assert.equal(cfg.screen.device_pixel_ratio, 1);
});

test("profile mode keeps screen and DPR untouched", () => {
  const cfg = {
    navigator: { platform: "Windows", user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
    screen: { width: 2048, height: 1280, avail_width: 2048, avail_height: 1232, device_pixel_ratio: 1.25 },
    window: { outer_width: 2048, outer_height: 1231, inner_width: 2048, inner_height: 1144 },
  };
  const before = structuredClone(cfg);
  applyScreenStrategyWithHost(cfg, "profile", [1920, 1080], 1);
  assert.deepEqual(cfg, before);
});

test("mobile profile keeps screen and DPR untouched in use_host and cap_to_host", () => {
  const cfg = {
    navigator: {
      platform: "Linux armv81",
      user_agent: "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 Chrome/158.0.0.0 Mobile Safari/537.36",
    },
    client_hints: { mobile: true, platform: "Android" },
    screen: { width: 412, height: 892, avail_width: 412, avail_height: 892, device_pixel_ratio: 3.5 },
    window: { outer_width: 412, outer_height: 892, inner_width: 412, inner_height: 806 },
  };
  const before = structuredClone(cfg);
  applyScreenStrategyWithHost(cfg, "use_host", [1920, 1080], 1);
  applyScreenStrategyWithHost(cfg, "cap_to_host", [1920, 1080], 1);
  assert.deepEqual(cfg, before);
});
