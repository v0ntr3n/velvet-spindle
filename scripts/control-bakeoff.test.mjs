import { createServer } from "node:http";
import test from "node:test";
import assert from "node:assert/strict";

import {
  DEFAULT_SHARDX_BIN,
  KalmanPredictor,
  buildRecommendation,
  compareAgainstBaseline,
  computeFeatureVector,
  computeHumanLikenessScore,
  createLauncherApiClient,
  discoverShardxBinary,
  discoverStockChromeBinary,
  driveLauncherOsInput,
  evaluateCoalescedAndCadence,
  evaluateKalmanResiduals,
  evaluateKeyboard,
  evaluateKeystrokeDynamics,
  evaluateMvMz,
  evaluatePathGeometry,
  evaluatePdMv,
  evaluatePressure,
  evaluateScrollDynamics,
  evaluateTelemetry,
  evaluateTremorBand,
  evaluateVelocityProfile,
  formatMarkdownTable,
  formatRedFlagBreakdown,
  generateSigmaLognormalSteps,
  getShardxCandidates,
  parseArgs,
  segmentPointerStrokes,
} from "./control-bakeoff.mjs";

test("KalmanPredictor detects teleport jumps vs smooth human-like acceleration", () => {
  const kf = new KalmanPredictor();
  const s0 = kf.update(100, 100, 0);
  assert.equal(s0.initialized, false);
  const s1 = kf.update(105, 102, 4);
  assert.equal(s1.initialized, false);
  const s2 = kf.update(110, 104, 8);
  assert.equal(s2.initialized, true);
  assert.ok(s2.innovationPx < 10);

  // Sudden 500px teleport in 4ms yields huge innovation
  const jump = kf.update(610, 404, 12);
  assert.ok(jump.innovationPx > 400, `expected huge innovation, got ${jump.innovationPx}`);

  // Pause > 80ms starts a new gesture segment cleanly without false overshoot
  const pauseStart = kf.update(610, 404, 300);
  assert.equal(pauseStart.initialized, false);
  const pauseSecond = kf.update(614, 406, 304);
  assert.equal(pauseSecond.initialized, false);
  const pauseThird = kf.update(618, 408, 308);
  assert.equal(pauseThird.initialized, true);
  assert.ok(pauseThird.innovationPx < 5);
});

test("evaluateKalmanResiduals flags teleport, rigid linear velocity, and accepts curved 250Hz steps", () => {
  const teleportMoves = [
    { x: 100, y: 100, t: 0 },
    { x: 102, y: 100, t: 4 },
    { x: 104, y: 100, t: 8 },
    { x: 520, y: 310, t: 12 },
  ];
  const tpRes = evaluateKalmanResiduals(teleportMoves);
  assert.equal(tpRes.prNAnomaly, true);
  assert.equal(tpRes.reason, "teleport_jump");

  // Rigid constant-velocity straight line (vx=1000 px/s, vy=0, zero noise)
  const rigidMoves = Array.from({ length: 12 }, (_, i) => ({ x: 100 + i * 4, y: 200, t: i * 4 }));
  const rigidRes = evaluateKalmanResiduals(rigidMoves);
  assert.equal(rigidRes.prNAnomaly, true);
  assert.equal(rigidRes.reason, "rigid_constant_velocity");

  // Curved lognormal-like trajectory from generateSigmaLognormalSteps
  const steps = generateSigmaLognormalSteps(120, 140, 500, 320, 140);
  let cx = 120;
  let cy = 140;
  let ct = 0;
  const curvedMoves = [{ x: cx, y: cy, t: ct }];
  for (const s of steps) {
    cx += s.dx;
    cy += s.dy;
    ct += s.delayMs;
    curvedMoves.push({ x: cx, y: cy, t: ct });
  }
  const curvedRes = evaluateKalmanResiduals(curvedMoves);
  assert.equal(curvedRes.prNAnomaly, false, `unexpected prN anomaly: ${JSON.stringify(curvedRes)}`);
  assert.ok(curvedRes.meanInnovationPx > 0.05 && curvedRes.maxInnovationPx < 80);
});

test("evaluateMvMz catches zero-move clicks and Arm A1 per-click teleport resets", () => {
  // Zero move click
  const noMove = evaluateMvMz([{ type: "mousedown", x: 400, y: 200, t: 10 }]);
  assert.equal(noMove.mvMzCount, 1);
  assert.equal(noMove.zeroMoveClicks, 1);

  // Arm A1 bug: move to btn (via glide from 100->400? No, createPointer at 400 then tap -> 0 travel;
  // then createPointer at 500 then tap -> 1 teleport move at 500, 0 travel!)
  const a1Events = [
    { type: "pointermove", x: 400, y: 200, t: 10 },
    { type: "mousedown", x: 400, y: 200, t: 12 },
    { type: "pointermove", x: 500, y: 300, t: 50 },
    { type: "mousedown", x: 500, y: 300, t: 52 },
  ];
  const a1 = evaluateMvMz(a1Events);
  assert.equal(a1.totalClicks, 2);
  assert.equal(a1.zeroTravelClicks, 2);
  assert.equal(a1.mvMzCount, 2);

  // Healthy multi-step movement before each click
  const healthy = evaluateMvMz([
    { type: "pointermove", x: 100, y: 100, t: 0 },
    { type: "pointermove", x: 250, y: 150, t: 10 },
    { type: "pointermove", x: 400, y: 200, t: 20 },
    { type: "mousedown", x: 400, y: 200, t: 25 },
    { type: "pointermove", x: 450, y: 250, t: 40 },
    { type: "pointermove", x: 500, y: 300, t: 50 },
    { type: "mousedown", x: 500, y: 300, t: 55 },
  ]);
  assert.equal(healthy.mvMzCount, 0);
  assert.equal(healthy.mvMzRatio, 0);
});

test("evaluateCoalescedAndCadence flags zero-dt bursts and rigid dt, passes natural jitter", () => {
  const zeroBurst = [
    { t: 10, coalescedCount: 0 },
    { t: 10, coalescedCount: 0 },
    { t: 10, coalescedCount: 0 },
    { t: 20, coalescedCount: 0 },
  ];
  const zb = evaluateCoalescedAndCadence(zeroBurst);
  assert.equal(zb.dvCi.anomaly, true);
  assert.equal(zb.dvCi.reason, "zero_dt_bursts");
  assert.equal(zb.coN.max, 0);

  const rigid = Array.from({ length: 8 }, (_, i) => ({ t: i * 8, coalescedCount: 1 }));
  const rg = evaluateCoalescedAndCadence(rigid);
  assert.equal(rg.dvCi.rigidConstantDt, true);
  assert.equal(rg.dvCi.anomaly, true);

  const natural = [
    { t: 0, coalescedCount: 1 },
    { t: 7.9, coalescedCount: 2 },
    { t: 16.4, coalescedCount: 2 },
    { t: 24.1, coalescedCount: 1 },
    { t: 32.8, coalescedCount: 3 },
  ];
  const nat = evaluateCoalescedAndCadence(natural);
  assert.equal(nat.dvCi.anomaly, false);
  assert.equal(nat.coN.max, 3);
  assert.ok(nat.coN.mean > 1);
});

test("evaluatePressure checks pointerdown pressure === 0.5 and pointermove pressure === 0", () => {
  const good = evaluatePressure([
    { type: "pointermove", pointerType: "mouse", pressure: 0 },
    { type: "pointerdown", pointerType: "mouse", pressure: 0.5 },
  ]);
  assert.equal(good.pointerDownHalfRatio, 1);
  assert.equal(good.pointerMoveZeroRatio, 1);
  assert.equal(good.pressureAnomaly, false);

  const bad = evaluatePressure([
    { type: "pointermove", pointerType: "mouse", pressure: 0 },
    { type: "pointerdown", pointerType: "mouse", pressure: 0 },
  ]);
  assert.equal(bad.pointerDownHalfRatio, 0);
  assert.equal(bad.pressureAnomaly, true);
});

test("evaluatePdMv detects pointerdown without prior pointermove inside target box", () => {
  const boxes = {
    btn: { left: 400, top: 160, right: 560, bottom: 210 },
    input: { left: 400, top: 250, right: 640, bottom: 290 },
  };
  const violation = evaluatePdMv([
    { type: "pointermove", x: 100, y: 100, targetId: "document" },
    { type: "pointerdown", x: 450, y: 185, targetId: "btn" },
  ], boxes);
  assert.equal(violation.pdMvViolations, 1);

  const clean = evaluatePdMv([
    { type: "pointermove", x: 440, y: 180, targetId: "btn" },
    { type: "pointerdown", x: 450, y: 185, targetId: "btn" },
    { type: "pointermove", x: 450, y: 270, targetId: "input" },
    { type: "pointerdown", x: 460, y: 270, targetId: "input" },
  ], boxes);
  assert.equal(clean.pdMvViolations, 0);
});

test("evaluateKeyboard flags nocode and itNoKey anomalies", () => {
  const bad = evaluateKeyboard([
    { type: "keydown", key: "a", code: "" },
    { type: "keyup", key: "a", code: "" },
    { type: "input", value: "ab" }, // no preceding keydown for second input
  ]);
  assert.equal(bad.nocodeCount, 2);
  assert.equal(bad.itNoKeyCount, 0); // first input had keydown

  const noKey = evaluateKeyboard([
    { type: "input", value: "hello" },
  ]);
  assert.equal(noKey.itNoKeyCount, 1);

  const good = evaluateKeyboard([
    { type: "keydown", key: "h", code: "KeyH" },
    { type: "input", value: "h" },
    { type: "keyup", key: "h", code: "KeyH" },
  ]);
  assert.equal(good.nocodeCount, 0);
  assert.equal(good.itNoKeyCount, 0);
});

test("computeFeatureVector formats fl==[260,200,0] and evaluateTelemetry aggregates clean report", () => {
  const fl = computeFeatureVector({
    domTimingMs: 2.6,
    cdpRt: { detected: true },
    mvMz: { mvMzCount: 0 },
    pdMv: { pdMvViolations: 0 },
    keyboard: { nocodeCount: 0, itNoKeyCount: 0 },
    cadence: { dvCi: { anomaly: false } },
    kalman: { prNAnomaly: false },
    pressure: { pressureAnomaly: false },
  }, 1.0);
  assert.deepEqual(fl, [260, 200, 0]);

  const steps = generateSigmaLognormalSteps(100, 100, 480, 193, 160);
  let x = 100;
  let y = 100;
  let t = 0;
  const events = [{ type: "pointermove", x, y, t, pressure: 0, pointerType: "mouse", coalescedCount: 1, targetId: "document" }];
  for (let i = 0; i < steps.length; i += 1) {
    x += steps[i].dx;
    y += steps[i].dy;
    // Slight realistic clock jitter around 4ms
    t += steps[i].delayMs + (i % 3 === 0 ? 0.4 : -0.2);
    events.push({
      type: "pointermove",
      x,
      y,
      t,
      pressure: 0,
      pointerType: "mouse",
      coalescedCount: i % 2 === 0 ? 2 : 1,
      targetId: x >= 400 ? "btn" : "document",
    });
  }
  events.push({ type: "pointerdown", x: 480, y: 193, t: t + 8, pressure: 0.5, pointerType: "mouse", targetId: "btn" });
  events.push({ type: "mousedown", x: 480, y: 193, t: t + 8, targetId: "btn" });
  events.push({ type: "keydown", key: "h", code: "KeyH", t: t + 20 });
  events.push({ type: "input", value: "h", t: t + 22 });
  events.push({ type: "keyup", key: "h", code: "KeyH", t: t + 75 });

  const metrics = evaluateTelemetry({
    cdpRt: { detected: false, stackGetterTriggered: false, consoleDebugTriggered: false },
    domTimingMs: 1.05,
    targetBoxes: { btn: { left: 420, top: 170, right: 580, bottom: 216 } },
    buttonClicks: 1,
    inputValue: "h",
    scrollTop: 120,
    events,
  }, 1.0);

  assert.equal(metrics.fl[1], 0);
  assert.equal(metrics.fl[2], 0);
  const md = formatMarkdownTable([{ arm: "zero_cdp_win32", label: "C: zero_cdp_win32", metrics }]);
  assert.match(md, /C: zero_cdp_win32/);
  const rec = buildRecommendation([{ arm: "zero_cdp_win32", label: "C: zero_cdp_win32", metrics }]);
  assert.match(rec, /Recommendation/);
});

test("generateSigmaLognormalSteps preserves exact integer displacement sum", () => {
  const steps = generateSigmaLognormalSteps(55, 92, 613, 441, 140);
  assert.ok(steps.length >= 20);
  const sumDx = steps.reduce((a, s) => a + s.dx, 0);
  const sumDy = steps.reduce((a, s) => a + s.dy, 0);
  assert.equal(sumDx, 613 - 55);
  assert.equal(sumDy, 441 - 92);
  assert.ok(steps.every((s) => s.delayMs === 4));
});

// ---------------------------------------------------------------------------
// Portable Binary Discovery & CLI Parsing Tests
// ---------------------------------------------------------------------------

test("discoverShardxBinary honors SHARDX_BIN and cross-platform runtime layouts without hardcoded user", () => {
  // Explicit SHARDX_BIN override wins immediately
  assert.equal(
    discoverShardxBinary({
      env: { SHARDX_BIN: "/opt/custom/shardx" },
      platform: "linux",
      exists: () => false,
    }),
    "/opt/custom/shardx",
  );

  // Windows: prefers LOCALAPPDATA shardx-launcher runtime, falls back to Downloads bundle
  const winEnv = {
    LOCALAPPDATA: "C:\\Users\\Alice\\AppData\\Local",
    APPDATA: "C:\\Users\\Alice\\AppData\\Roaming",
    USERPROFILE: "C:\\Users\\Alice",
  };
  const winCandidates = getShardxCandidates({ env: winEnv, platform: "win32", homeDir: "C:\\Users\\Alice" });
  assert.ok(winCandidates.every((p) => !p.includes("Tranv")), "must not hardcode developer username");
  assert.equal(
    discoverShardxBinary({
      env: winEnv,
      platform: "win32",
      homeDir: "C:\\Users\\Alice",
      exists: (p) => p.endsWith("ShardBrowser-Full-win-x64\\runtime\\ShardX-Windows\\chrome.exe"),
    }),
    "C:\\Users\\Alice\\Downloads\\ShardBrowser-Full-win-x64\\runtime\\ShardX-Windows\\chrome.exe",
  );
  assert.equal(
    discoverShardxBinary({
      env: winEnv,
      platform: "win32",
      homeDir: "C:\\Users\\Alice",
      exists: (p) => p.includes("AppData\\Local\\shardx-launcher\\runtime"),
    }),
    "C:\\Users\\Alice\\AppData\\Local\\shardx-launcher\\runtime\\ShardX-Windows\\chrome.exe",
  );

  // Linux: $HOME/.local/share/shardx-launcher/runtime/ShardX-Linux/chrome
  assert.equal(
    discoverShardxBinary({
      env: { HOME: "/home/alice" },
      platform: "linux",
      homeDir: "/home/alice",
      exists: (p) => p === "/home/alice/.local/share/shardx-launcher/runtime/ShardX-Linux/chrome",
    }),
    "/home/alice/.local/share/shardx-launcher/runtime/ShardX-Linux/chrome",
  );

  // macOS: Application Support runtime
  assert.equal(
    discoverShardxBinary({
      env: { HOME: "/Users/alice" },
      platform: "darwin",
      homeDir: "/Users/alice",
      exists: () => false,
    }),
    "/Users/alice/Library/Application Support/shardx-launcher/runtime/ShardX-Mac-arm64/ShardX.app/Contents/MacOS/ShardX",
  );

  // Backward-compatible exported constant is always a non-empty string
  assert.equal(typeof DEFAULT_SHARDX_BIN, "string");
  assert.ok(DEFAULT_SHARDX_BIN.length > 0);

  // Stock Chrome cross-platform discovery
  assert.equal(
    discoverStockChromeBinary({
      env: {},
      platform: "linux",
      exists: (p) => p === "/usr/bin/chromium",
    }),
    "/usr/bin/chromium",
  );
});

test("parseArgs supports --shardx, --arms launcher_os_input/d, and Launcher API flags", () => {
  const parsed = parseArgs([
    "--shardx", "/tmp/shardx",
    "--stock-chrome", "/tmp/chrome",
    "--arms", "a1,a2,b,c,stock,launcher_os_input",
    "--api-url", "http://127.0.0.1:45555",
    "--api-token", "jwt-secret",
    "--profile-id", "prof-42",
    "--json", "out.json",
  ]);
  assert.equal(parsed.shardx, "/tmp/shardx");
  assert.equal(parsed.stockChrome, "/tmp/chrome");
  assert.deepEqual(parsed.arms, ["a1", "a2", "b", "c", "stock", "launcher_os_input"]);
  assert.equal(parsed.apiUrl, "http://127.0.0.1:45555");
  assert.equal(parsed.apiToken, "jwt-secret");
  assert.equal(parsed.profileId, "prof-42");
  assert.equal(parsed.jsonOut, "out.json");

  const shorthand = parseArgs(["--arms", "stock,d"]);
  assert.deepEqual(shorthand.arms, ["stock", "launcher_os_input"]);
});

// ---------------------------------------------------------------------------
// Next-Gen Behavioral Telemetry Evaluator Unit Tests
// ---------------------------------------------------------------------------

function synthesizeHumanStroke(x0, y0, x1, y1, startT = 0, targetWidth = 120) {
  const steps = generateSigmaLognormalSteps(x0, y0, x1, y1, targetWidth);
  let x = x0;
  let y = y0;
  let t = startT;
  const pts = [{ x, y, t }];
  for (const s of steps) {
    x += s.dx;
    y += s.dy;
    t += s.delayMs;
    pts.push({ x, y, t });
  }
  return pts;
}

test("evaluateVelocityProfile accepts Sigma-Lognormal human stroke and catches linear & symmetric bots", () => {
  const human = synthesizeHumanStroke(120, 140, 560, 340, 0, 140);
  const humanRes = evaluateVelocityProfile(human);
  assert.equal(humanRes.strokeCount, 1);
  assert.equal(humanRes.anomaly, false, `unexpected velocity anomaly: ${JSON.stringify(humanRes)}`);
  assert.equal(humanRes.isHumanLikePeak, true);
  assert.ok(humanRes.peakVelocityTimeRatio >= 0.25 && humanRes.peakVelocityTimeRatio <= 0.48);
  assert.ok(humanRes.constantVelocityStreakRatio < 0.25);
  assert.ok(humanRes.jerkSmoothness > 0.3);

  // Bot trap 1: constant-velocity linear mouse sweep
  const linearBot = Array.from({ length: 40 }, (_, i) => ({
    x: 100 + i * 10,
    y: 150 + i * 5,
    t: i * 4,
  }));
  const linearRes = evaluateVelocityProfile(linearBot);
  assert.equal(linearRes.anomaly, true);
  assert.equal(linearRes.reason, "constant_velocity_bot");
  assert.ok(linearRes.constantVelocityStreakRatio >= 0.9);
  assert.ok(linearRes.peakToMeanRatio < 1.05);

  // Bot trap 2: perfectly symmetric ease-in-out cubic spline (peak at exactly 0.50)
  const symBot = Array.from({ length: 61 }, (_, i) => {
    const u = i / 60;
    const s = 3 * u * u - 2 * u * u * u;
    return { x: 100 + 400 * s, y: 150 + 200 * s, t: i * 4 };
  });
  const symRes = evaluateVelocityProfile(symBot);
  assert.equal(symRes.anomaly, true);
  assert.equal(symRes.isHumanLikePeak, false);
  assert.ok(Math.abs(symRes.peakVelocityTimeRatio - 0.5) < 0.03);

  // Coalesced sub-sample expansion + multi-stroke segmentation
  const stroke2 = synthesizeHumanStroke(560, 340, 220, 480, 1000, 120);
  const wrapped = [
    ...human.map((p) => ({ x: p.x, y: p.y, t: p.t, coalesced: [p] })),
    ...stroke2.map((p) => ({ x: p.x, y: p.y, t: p.t, coalesced: [p] })),
  ];
  assert.equal(segmentPointerStrokes(wrapped).length, 2);
  assert.equal(evaluateVelocityProfile(wrapped).strokeCount, 2);
});

test("evaluatePathGeometry distinguishes curved human arcs (>1.005) from 1.000 straight-line bots", () => {
  const human = synthesizeHumanStroke(100, 120, 520, 340, 0, 140);
  const humanGeo = evaluatePathGeometry(human);
  assert.equal(humanGeo.anomaly, false, `unexpected geometry anomaly: ${JSON.stringify(humanGeo)}`);
  assert.equal(humanGeo.isStraightLineBot, false);
  assert.ok(humanGeo.straightnessEfficiency > 1.005, `expected >1.005, got ${humanGeo.straightnessEfficiency}`);
  assert.ok(humanGeo.curvatureEntropy > 0.5);
  assert.ok(humanGeo.curvatureSignChanges > 0);

  // Straight-line bot
  const straightBot = Array.from({ length: 50 }, (_, i) => ({
    x: 100 + i * 8,
    y: 120 + i * 4,
    t: i * 4,
  }));
  const botGeo = evaluatePathGeometry(straightBot);
  assert.equal(botGeo.anomaly, true);
  assert.equal(botGeo.isStraightLineBot, true);
  assert.equal(botGeo.reason, "straight_line_bot");
  assert.equal(botGeo.straightnessEfficiency, 1);
  assert.equal(botGeo.curvatureEntropy, 0);
  assert.equal(botGeo.curvatureSignChanges, 0);
});

test("evaluateTremorBand detects 8-14 Hz physiological tremor and rejects noiseless/straight/short strokes", () => {
  // Human curved stroke >= 150ms with 10.5 Hz physiological hand tremor
  const human = synthesizeHumanStroke(100, 120, 540, 340, 0, 120);
  const humanTremor = evaluateTremorBand(human);
  assert.equal(humanTremor.eligibleStrokeCount, 1);
  assert.equal(humanTremor.hasPhysiologicalTremor, true, `unexpected tremor miss: ${JSON.stringify(humanTremor)}`);
  assert.equal(humanTremor.anomaly, false);
  assert.ok(humanTremor.tremorEnergyRatio > 0.25);
  assert.ok(humanTremor.dominantFreqHz >= 8 && humanTremor.dominantFreqHz <= 14);

  // Straight-line bot >= 150ms -> zero lateral residual
  const straightBot = Array.from({ length: 65 }, (_, i) => ({
    x: 100 + i * 6,
    y: 120 + i * 3,
    t: i * 4,
  }));
  const straightTremor = evaluateTremorBand(straightBot);
  assert.equal(straightTremor.eligibleStrokeCount, 1);
  assert.equal(straightTremor.hasPhysiologicalTremor, false);
  assert.equal(straightTremor.anomaly, true);
  assert.equal(straightTremor.reason, "zero_lateral_residual");
  assert.equal(straightTremor.tremorEnergyRatio, 0);

  // Smooth noiseless parabolic arc >= 150ms (zero 8-14 Hz tremor energy after quadratic detrend)
  const noiselessArc = Array.from({ length: 75 }, (_, i) => {
    const u = i / 74;
    return { x: 100 + 400 * u, y: 200 + 20 * 4 * u * (1 - u), t: i * 4 };
  });
  const arcTremor = evaluateTremorBand(noiselessArc);
  assert.equal(arcTremor.hasPhysiologicalTremor, false);
  assert.equal(arcTremor.anomaly, true);
  assert.equal(arcTremor.reason, "zero_lateral_residual");

  // Short stroke < 150ms is excluded from tremor band eligibility
  const shortStroke = Array.from({ length: 20 }, (_, i) => ({
    x: 100 + i * 5,
    y: 120 + Math.sin(i) * 2,
    t: i * 4, // 76ms total
  }));
  const shortTremor = evaluateTremorBand(shortStroke);
  assert.equal(shortTremor.eligibleStrokeCount, 0);
  assert.equal(shortTremor.reason, "no_eligible_strokes_ge_150ms");
});

test("evaluateKeystrokeDynamics accepts human typing and catches 50ms bot, missing code, and broken pairing", () => {
  // Human-like typing of "hello shardx" with varied hold & right-skewed IKI + full code/keyCode
  const phrase = "hello shardx";
  const holds = [64, 88, 57, 102, 71, 118, 63, 94, 79, 109, 61, 85];
  const ikis = [110, 145, 95, 190, 128, 265, 108, 162, 134, 235, 119];
  const humanKeys = [];
  let t = 100;
  for (let i = 0; i < phrase.length; i += 1) {
    const ch = phrase[i];
    const code = ch === " " ? "Space" : `Key${ch.toUpperCase()}`;
    const keyCode = ch === " " ? 32 : ch.toUpperCase().charCodeAt(0);
    humanKeys.push({ type: "keydown", t, key: ch, code, keyCode, isTrusted: true });
    humanKeys.push({ type: "keyup", t: t + holds[i], key: ch, code, keyCode, isTrusted: true });
    if (i < ikis.length) t += ikis[i];
  }
  const humanRes = evaluateKeystrokeDynamics(humanKeys);
  assert.equal(humanRes.anomaly, false, `unexpected keystroke anomaly: ${JSON.stringify(humanRes)}`);
  assert.equal(humanRes.pairingIntegrityRatio, 1);
  assert.equal(humanRes.codeCompleteness, 1);
  assert.equal(humanRes.keyCodeCompleteness, 1);
  assert.ok(humanRes.holdMeanMs >= 50 && humanRes.holdMeanMs <= 130);
  assert.ok(humanRes.holdStdMs > 10);
  assert.ok(humanRes.ikiEntropyBits >= 2.0);
  assert.ok(humanRes.ikiSkewness > 0);

  // Bot trap 1: zero-variance 50ms typing bot (fixed 50ms hold, fixed 100ms IKI)
  const fixedBot = [];
  for (let i = 0; i < 10; i += 1) {
    const down = i * 100;
    fixedBot.push({ type: "keydown", t: down, key: "a", code: "KeyA", keyCode: 65, isTrusted: true });
    fixedBot.push({ type: "keyup", t: down + 50, key: "a", code: "KeyA", keyCode: 65, isTrusted: true });
  }
  const fixedRes = evaluateKeystrokeDynamics(fixedBot);
  assert.equal(fixedRes.anomaly, true);
  assert.equal(fixedRes.holdStdMs, 0);
  assert.equal(fixedRes.ikiStdMs, 0);
  assert.equal(fixedRes.ikiEntropyBits, 0);
  assert.ok(fixedRes.reasons.includes("zero_variance_hold"));
  assert.ok(fixedRes.reasons.includes("robotic_fixed_iki"));

  // Bot trap 2: missing KeyboardEvent.code, missing keyCode=0, and broken keydown/keyup pairing
  const brokenBot = [
    { type: "keydown", t: 0, key: "h", code: "", keyCode: 0, isTrusted: true },
    { type: "keydown", t: 40, key: "i", code: "", keyCode: 0, isTrusted: true },
    { type: "keyup", t: 42, key: "i", code: "", keyCode: 0, isTrusted: true },
  ];
  const brokenRes = evaluateKeystrokeDynamics(brokenBot);
  assert.equal(brokenRes.anomaly, true);
  assert.equal(brokenRes.codeCompleteness, 0);
  assert.equal(brokenRes.keyCodeCompleteness, 0);
  assert.equal(brokenRes.unmatchedKeydowns, 1);
  assert.ok(brokenRes.reasons.includes("missing_key_code"));
  assert.ok(brokenRes.reasons.includes("missing_legacy_keycode"));
  assert.ok(brokenRes.reasons.includes("broken_key_pairing"));
});

test("evaluateScrollDynamics validates discrete detents, non-uniform cadence, and isTrusted", () => {
  // Human discrete wheel scroll (100px Windows detents, varied inter-event cadence, isTrusted=true)
  const humanScroll = [
    { type: "wheel", t: 100, deltaX: 0, deltaY: 100, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: 152, deltaX: 0, deltaY: 100, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: 233, deltaX: 0, deltaY: 100, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: 281, deltaX: 0, deltaY: 120, deltaMode: 0, isTrusted: true },
  ];
  const humanRes = evaluateScrollDynamics(humanScroll);
  assert.equal(humanRes.anomaly, false, `unexpected scroll anomaly: ${JSON.stringify(humanRes)}`);
  assert.equal(humanRes.discreteDetentRatio, 1);
  assert.equal(humanRes.trustedRatio, 1);
  assert.equal(humanRes.uniformCadence, false);
  assert.ok(humanRes.stdDtMs > 10);

  // Bot trap 1: fixed-cadence robotic wheel loop (exact 40ms intervals)
  const fixedWheelBot = [
    { type: "wheel", t: 0, deltaX: 0, deltaY: 120, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: 40, deltaX: 0, deltaY: 120, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: 80, deltaX: 0, deltaY: 120, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: 120, deltaX: 0, deltaY: 120, deltaMode: 0, isTrusted: true },
  ];
  const fixedRes = evaluateScrollDynamics(fixedWheelBot);
  assert.equal(fixedRes.anomaly, true);
  assert.equal(fixedRes.uniformCadence, true);
  assert.ok(fixedRes.reasons.includes("uniform_scroll_cadence"));

  // Bot trap 2: non-detent synthetic delta (240px) + untrusted synthetic dispatchEvent
  const fakeWheel = [
    { type: "wheel", t: 10, deltaX: 0, deltaY: 240, deltaMode: 0, isTrusted: false },
    { type: "wheel", t: 75, deltaX: 0, deltaY: 37.5, deltaMode: 0, isTrusted: false },
  ];
  const fakeRes = evaluateScrollDynamics(fakeWheel);
  assert.equal(fakeRes.anomaly, true);
  assert.equal(fakeRes.discreteDetentRatio, 0);
  assert.equal(fakeRes.trustedRatio, 0);
  assert.ok(fakeRes.reasons.includes("untrusted_wheel_event"));
  assert.ok(fakeRes.reasons.includes("non_detent_scroll_magnitude"));
});

test("computeHumanLikenessScore and compareAgainstBaseline separate human telemetry from bot traps", () => {
  // Build full clean human-like telemetry report
  const stroke = synthesizeHumanStroke(100, 100, 480, 193, 0, 160);
  const humanEvents = stroke.map((pt, i) => ({
    type: "pointermove",
    x: pt.x,
    y: pt.y,
    t: pt.t + (i % 3 === 0 ? 0.35 : -0.15),
    pressure: 0,
    pointerType: "mouse",
    coalescedCount: i % 2 === 0 ? 2 : 1,
    coalesced: [pt],
    targetId: pt.x >= 420 ? "btn" : "document",
    isTrusted: true,
  }));
  const endT = humanEvents[humanEvents.length - 1].t;
  humanEvents.push({ type: "pointerdown", x: 480, y: 193, t: endT + 10, pressure: 0.5, pointerType: "mouse", targetId: "btn", isTrusted: true });
  humanEvents.push({ type: "mousedown", x: 480, y: 193, t: endT + 10, targetId: "btn", isTrusted: true });

  const phrase = "hello shardx";
  const holds = [64, 88, 57, 102, 71, 118, 63, 94, 79, 109, 61, 85];
  const ikis = [110, 145, 95, 190, 128, 265, 108, 162, 134, 235, 119];
  let kt = endT + 120;
  let typed = "";
  for (let i = 0; i < phrase.length; i += 1) {
    const ch = phrase[i];
    const code = ch === " " ? "Space" : `Key${ch.toUpperCase()}`;
    const keyCode = ch === " " ? 32 : ch.toUpperCase().charCodeAt(0);
    typed += ch;
    humanEvents.push({ type: "keydown", t: kt, key: ch, code, keyCode, isTrusted: true });
    humanEvents.push({ type: "input", t: kt + 4, value: typed, isTrusted: true });
    humanEvents.push({ type: "keyup", t: kt + holds[i], key: ch, code, keyCode, isTrusted: true });
    if (i < ikis.length) kt += ikis[i];
  }
  humanEvents.push(
    { type: "wheel", t: kt + 200, deltaX: 0, deltaY: 100, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: kt + 253, deltaX: 0, deltaY: 100, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: kt + 334, deltaX: 0, deltaY: 100, deltaMode: 0, isTrusted: true },
    { type: "wheel", t: kt + 382, deltaX: 0, deltaY: 100, deltaMode: 0, isTrusted: true },
  );

  const stockMetrics = evaluateTelemetry({
    cdpRt: { detected: false, stackGetterTriggered: false, consoleDebugTriggered: false },
    domTimingMs: 25.0,
    targetBoxes: { btn: { left: 420, top: 170, right: 580, bottom: 216 } },
    buttonClicks: 1,
    inputValue: phrase,
    scrollTop: 400,
    events: humanEvents,
  }, 25.0);
  assert.ok(stockMetrics.humanLikeness.score >= 92, `expected >= 92, got ${JSON.stringify(stockMetrics.humanLikeness)}`);
  assert.equal(stockMetrics.humanLikeness.grade, "HUMAN_LIKE");
  assert.equal(stockMetrics.humanLikeness.redFlagCount, 0);

  // Build adversarial bot report (zero-move click + missing code + fixed 50ms typing + straight constant-v mouse + fixed non-detent scroll + cdp.rt)
  const botEvents = [
    ...Array.from({ length: 15 }, (_, i) => ({
      type: "pointermove",
      x: 100 + i * 10,
      y: 100,
      t: i * 4,
      pressure: 0,
      pointerType: "mouse",
      coalescedCount: 0,
      targetId: "document",
      isTrusted: true,
    })),
    { type: "pointerdown", x: 480, y: 193, t: 200, pressure: 0, pointerType: "mouse", targetId: "btn", isTrusted: true },
    { type: "mousedown", x: 480, y: 193, t: 200, targetId: "btn", isTrusted: true },
    ...Array.from({ length: 6 }, (_, i) => ([
      { type: "keydown", t: 300 + i * 50, key: "a", code: "", keyCode: 0, isTrusted: true },
      { type: "keyup", t: 300 + i * 50 + 5, key: "a", code: "", keyCode: 0, isTrusted: true },
    ])).flat(),
    { type: "wheel", t: 900, deltaX: 0, deltaY: 240, deltaMode: 0, isTrusted: false },
    { type: "wheel", t: 940, deltaX: 0, deltaY: 240, deltaMode: 0, isTrusted: false },
    { type: "wheel", t: 980, deltaX: 0, deltaY: 240, deltaMode: 0, isTrusted: false },
  ];
  const botMetrics = evaluateTelemetry({
    cdpRt: { detected: true, stackGetterTriggered: true, consoleDebugTriggered: true },
    domTimingMs: 65.0,
    targetBoxes: { btn: { left: 420, top: 170, right: 580, bottom: 216 } },
    buttonClicks: 1,
    inputValue: "aaaaaa",
    scrollTop: 240,
    events: botEvents,
  }, 25.0);
  const directScore = computeHumanLikenessScore(botMetrics);
  assert.equal(directScore.score, botMetrics.humanLikeness.score);
  assert.ok(botMetrics.humanLikeness.score < 30, `expected <30 bot score, got ${botMetrics.humanLikeness.score}`);
  assert.equal(botMetrics.humanLikeness.grade, "BOT");
  const flagCodes = new Set(botMetrics.humanLikeness.redFlags.map((f) => f.code));
  assert.ok(flagCodes.has("cdp_runtime_leak"));
  assert.ok(flagCodes.has("pointerdown_without_entry"));
  assert.ok(flagCodes.has("invalid_pointer_pressure"));
  assert.ok(flagCodes.has("missing_keyboard_code"));
  assert.ok(flagCodes.has("robotic_fixed_iki"));
  assert.ok(flagCodes.has("non_detent_scroll"));
  assert.ok(flagCodes.has("untrusted_wheel_event"));

  const compared = compareAgainstBaseline([
    { arm: "stock_chrome", label: "Stock Chrome (Win32)", metrics: stockMetrics },
    { arm: "raw_cdp_input", label: "B: raw_cdp_input", metrics: botMetrics },
  ]);
  assert.equal(compared[0].baselineComparison.scoreDelta, 0);
  assert.ok(compared[1].baselineComparison.scoreDelta < -60);
  assert.ok(compared[1].baselineComparison.extraRedFlagCount >= 7);

  const md = formatMarkdownTable(compared);
  assert.match(md, /HUMAN_LIKE/);
  assert.match(md, /BOT/);
  const redMd = formatRedFlagBreakdown(compared);
  assert.match(redMd, /cdp_runtime_leak/);
  assert.match(redMd, /0 red flags/);
});

// ---------------------------------------------------------------------------
// Arm D (`launcher_os_input`) HTTP API Client & Driver Loopback Tests
// ---------------------------------------------------------------------------

test("createLauncherApiClient and driveLauncherOsInput call exact /profiles/:id/input/* endpoints with Bearer auth", async () => {
  const recorded = [];
  const server = createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const rawBody = Buffer.concat(chunks).toString("utf8");
      const body = rawBody ? JSON.parse(rawBody) : null;
      recorded.push({
        method: req.method,
        url: req.url,
        auth: req.headers.authorization,
        body,
      });
      if (req.url === "/profiles/prof-err/input/move") {
        res.writeHead(409, { "content-type": "application/json" });
        res.end(JSON.stringify({ ok: false, error: { code: "NOT_RUNNING", message: "profile stopped" } }));
        return;
      }
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ ok: true }));
    });
  });

  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  try {
    const { port } = server.address();
    const client = createLauncherApiClient({
      apiUrl: `http://127.0.0.1:${port}/`,
      apiToken: "test-jwt-123",
    });

    const coords = {
      outerWidth: 1100,
      outerHeight: 760,
      innerWidth: 1084,
      innerHeight: 673,
      devicePixelRatio: 1,
      targets: {
        btn: { cx: 500, cy: 193, width: 160 },
        input: { cx: 540, cy: 280, width: 240 },
        scroller: { cx: 580, cy: 430, width: 320 },
      },
    };

    await driveLauncherOsInput(client, "prof-1", coords, { sleepFn: async () => {} });

    assert.ok(recorded.every((r) => r.auth === "Bearer test-jwt-123"));
    const paths = recorded.map((r) => `${r.method} ${r.url}`);
    assert.deepEqual(paths, [
      "POST /profiles/prof-1/input/move",
      "POST /profiles/prof-1/input/move",
      "POST /profiles/prof-1/input/click",
      "POST /profiles/prof-1/input/move",
      "POST /profiles/prof-1/input/click",
      "POST /profiles/prof-1/input/type",
      "POST /profiles/prof-1/input/move",
      "POST /profiles/prof-1/input/scroll",
      "POST /profiles/prof-1/input/scroll",
      "POST /profiles/prof-1/input/scroll",
      "POST /profiles/prof-1/input/scroll",
    ]);

    // Verify exact shared API contract fields
    const firstClick = recorded[2].body;
    assert.equal(firstClick.x, 500);
    assert.equal(firstClick.y, 193);
    assert.equal(firstClick.button, "left");
    assert.equal(firstClick.click_count, 1);
    assert.equal(firstClick.target_width, 160);
    assert.equal(firstClick.viewport_offset_x, 8);
    assert.equal(firstClick.viewport_offset_y, 87);
    assert.equal(firstClick.dpr, 1);

    const typeReq = recorded[5].body;
    assert.equal(typeReq.text, "hello shardx");

    const scrollReq = recorded[7].body;
    assert.equal(scrollReq.dx, 0);
    assert.equal(scrollReq.dy, 120);

    // Non-2xx status surfaces structured Launcher error
    await assert.rejects(
      () => client.inputMove("prof-err", { x: 10, y: 20 }),
      /409.*profile stopped/,
    );
  } finally {
    await new Promise((r) => server.close(r));
  }
});
