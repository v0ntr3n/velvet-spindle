import test from "node:test";
import assert from "node:assert/strict";

import {
  KalmanPredictor,
  buildRecommendation,
  computeFeatureVector,
  evaluateCoalescedAndCadence,
  evaluateKalmanResiduals,
  evaluateKeyboard,
  evaluateMvMz,
  evaluatePdMv,
  evaluatePressure,
  evaluateTelemetry,
  formatMarkdownTable,
  generateSigmaLognormalSteps,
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
