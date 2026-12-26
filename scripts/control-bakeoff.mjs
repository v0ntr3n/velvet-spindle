#!/usr/bin/env node
/**
 * Empirical Localhost Control Bakeoff (Milestone B)
 *
 * Benchmarks four ShardX control arms against a Stock Chrome control baseline
 * strictly over localhost (127.0.0.1:0) with zero external network calls:
 *
 *   - stock_chrome   : Stock Chrome baseline (Zero-CDP Win32 or Raw CDP)
 *   - runner_bug     : Arm A1 — ShardX + StealthCdp + Motion.createPointer(x,y) before every glideTo(x,y)
 *   - stealth_motion : Arm A2 — ShardX + StealthCdp + Motion.fromCdp + single off-target createPointer
 *   - raw_cdp_input  : Arm B  — ShardX + StealthCdp + raw Input.dispatchMouseEvent / dispatchKeyEvent
 *   - zero_cdp_win32 : Arm C  — ShardX WITHOUT --remote-debugging-port or --shardx-automation,
 *                               driven via Win32 relative 250 Hz SendInput + KEYEVENTF_SCANCODE + WHEEL +-120
 *
 * Usage:
 *   node scripts/control-bakeoff.mjs [--shardx <path>] [--stock-chrome <path>] [--json <out.json>] [--arms a1,a2,b,c,stock]
 */

import { spawn, spawnSync } from "node:child_process";
import { createServer } from "node:http";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

let _nodeSdkPromise = null;
async function loadNodeSdk() {
  if (!_nodeSdkPromise) {
    _nodeSdkPromise = import("../sdks/node/dist/index.js").catch((err) => {
      _nodeSdkPromise = null;
      throw new Error(
        `Unable to load ../sdks/node/dist/index.js (${err?.message || err}). Run: npm --prefix sdks/node run build`,
      );
    });
  }
  return _nodeSdkPromise;
}

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);
const REPO_ROOT = resolve(__dirname, "..");

export const DEFAULT_SHARDX_BIN =
  process.env.SHARDX_BIN ||
  "C:\\Users\\Tranv\\Downloads\\ShardBrowser-Full-win-x64\\runtime\\ShardX-Windows\\chrome.exe";
export const DEFAULT_STOCK_CHROME_BIN =
  process.env.STOCK_CHROME_BIN ||
  "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";

const TEST_PHRASE = "hello shardx";

// ---------------------------------------------------------------------------
// Pure Telemetry Evaluators & KalmanPredictor (exported for unit tests)
// ---------------------------------------------------------------------------

/**
 * 2-state constant-velocity Kalman filter per axis ([pos, vel]) used to
 * measure pointer trajectory innovation / residual norms (`prN`).
 */
export class KalmanPredictor {
  /**
   * @param {{ processAccelVar?: number, measurementVar?: number }} [opts]
   */
  constructor(opts = {}) {
    this.qAccel = opts.processAccelVar ?? 2500.0; // px^2 / s^4
    this.rMeas = opts.measurementVar ?? 1.5;     // px^2
    this.initialized = false;
    this.velInitialized = false;
    this.lastT = 0;
    // State [x, vx, y, vy]
    this.x = 0;
    this.vx = 0;
    this.y = 0;
    this.vy = 0;
    // 2x2 covariance shared structure per axis: [p00, p01, p11]
    this.px = [10, 0, 100];
    this.py = [10, 0, 100];
  }

  /**
   * Feed one pointer sample `(x, y, tMs)`.
   * @returns {{ initialized: boolean, innovationPx: number, normalizedResidual: number, predictedX: number, predictedY: number, dtMs: number }}
   */
  update(x, y, tMs) {
    if (!this.initialized) {
      this.initialized = true;
      this.x = x;
      this.y = y;
      this.vx = 0;
      this.vy = 0;
      this.lastT = tMs;
      return {
        initialized: false,
        innovationPx: 0,
        normalizedResidual: 0,
        predictedX: x,
        predictedY: y,
        dtMs: 0,
      };
    }

    const rawDtMs = tMs - this.lastT;
    this.lastT = tMs;
    const dt = Math.min(0.25, Math.max(0.0005, rawDtMs / 1000));

    // A pause > 80ms (between clicks/typing) starts a new gesture segment; reset
    // velocity tracking so stale velocity from the previous gesture is not
    // extrapolated across idle time.
    if (rawDtMs > 80) {
      this.velInitialized = false;
      this.x = x;
      this.y = y;
      this.vx = 0;
      this.vy = 0;
      return {
        initialized: false,
        innovationPx: 0,
        normalizedResidual: 0,
        predictedX: x,
        predictedY: y,
        dtMs: rawDtMs,
      };
    }

    // Two-point velocity initialization on the second sample so constant-velocity
    // lines settle immediately without artificial startup lag.
    if (!this.velInitialized) {
      this.velInitialized = true;
      this.vx = (x - this.x) / dt;
      this.vy = (y - this.y) / dt;
      this.x = x;
      this.y = y;
      return {
        initialized: false,
        innovationPx: 0,
        normalizedResidual: 0,
        predictedX: x,
        predictedY: y,
        dtMs: rawDtMs,
      };
    }

    const dt2 = dt * dt;
    const dt3 = dt2 * dt;
    const dt4 = dt3 * dt;

    const q00 = 0.25 * dt4 * this.qAccel + 1e-4;
    const q01 = 0.5 * dt3 * this.qAccel;
    const q11 = dt2 * this.qAccel + 1e-3;

    const stepAxis = (pos, vel, cov, meas) => {
      const predPos = pos + vel * dt;
      const predVel = vel;
      const p00 = cov[0] + 2 * dt * cov[1] + dt2 * cov[2] + q00;
      const p01 = cov[1] + dt * cov[2] + q01;
      const p11 = cov[2] + q11;

      const innov = meas - predPos;
      const s = p00 + this.rMeas;
      const k0 = p00 / s;
      const k1 = p01 / s;

      const newPos = predPos + k0 * innov;
      const newVel = predVel + k1 * innov;
      const np00 = (1 - k0) * p00;
      const np01 = (1 - k0) * p01;
      const np11 = p11 - k1 * p01;
      return { predPos, innov, s, nextPos: newPos, nextVel: newVel, nextCov: [np00, np01, np11] };
    };

    const rx = stepAxis(this.x, this.vx, this.px, x);
    const ry = stepAxis(this.y, this.vy, this.py, y);

    this.x = rx.nextPos;
    this.vx = rx.nextVel;
    this.px = rx.nextCov;
    this.y = ry.nextPos;
    this.vy = ry.nextVel;
    this.py = ry.nextCov;

    const innovationPx = Math.hypot(rx.innov, ry.innov);
    const normalizedResidual = Math.sqrt((rx.innov * rx.innov) / rx.s + (ry.innov * ry.innov) / ry.s);
    return {
      initialized: true,
      innovationPx,
      normalizedResidual,
      predictedX: rx.predPos,
      predictedY: ry.predPos,
      dtMs: rawDtMs,
    };
  }
}

function round3(n) {
  return Math.round(n * 1000) / 1000;
}

/**
 * Evaluate `prN` (KalmanPredictor innovation/residual norms) across pointer trajectory samples.
 * @param {Array<{ x: number, y: number, t: number }>} pointerMoves
 */
export function evaluateKalmanResiduals(pointerMoves) {
  if (!Array.isArray(pointerMoves) || pointerMoves.length === 0) {
    return {
      sampleCount: 0,
      innovationCount: 0,
      meanInnovationPx: 0,
      maxInnovationPx: 0,
      p95InnovationPx: 0,
      meanNormalizedResidual: 0,
      maxNormalizedResidual: 0,
      zeroInnovationRatio: 1,
      prN: 0,
      prNAnomaly: true,
      reason: "no_pointer_samples",
    };
  }

  const kf = new KalmanPredictor();
  const innovations = [];
  const norms = [];
  let zeroCount = 0;

  for (const pt of pointerMoves) {
    const res = kf.update(Number(pt.x) || 0, Number(pt.y) || 0, Number(pt.t) || 0);
    if (!res.initialized) continue;
    innovations.push(res.innovationPx);
    norms.push(res.normalizedResidual);
    if (res.innovationPx < 0.02) zeroCount += 1;
  }

  if (innovations.length === 0) {
    return {
      sampleCount: pointerMoves.length,
      innovationCount: 0,
      meanInnovationPx: 0,
      maxInnovationPx: 0,
      p95InnovationPx: 0,
      meanNormalizedResidual: 0,
      maxNormalizedResidual: 0,
      zeroInnovationRatio: 1,
      prN: 0,
      prNAnomaly: true,
      reason: "insufficient_samples",
    };
  }

  const sortedInnov = [...innovations].sort((a, b) => a - b);
  const meanInnovationPx = innovations.reduce((a, b) => a + b, 0) / innovations.length;
  const maxInnovationPx = sortedInnov[sortedInnov.length - 1];
  const p95InnovationPx = sortedInnov[Math.min(sortedInnov.length - 1, Math.floor(sortedInnov.length * 0.95))];
  const meanNormalizedResidual = norms.reduce((a, b) => a + b, 0) / norms.length;
  const maxNormalizedResidual = Math.max(...norms);
  const zeroInnovationRatio = zeroCount / innovations.length;

  // Flags either teleport jumps (> 80px innovation), insufficient trajectory samples,
  // or rigid zero-innovation linear sweeps.
  let reason = null;
  if (maxInnovationPx > 80) reason = "teleport_jump";
  else if (innovations.length < 3) reason = "too_few_transitions";
  else if (meanInnovationPx < 0.05 && zeroInnovationRatio > 0.7) reason = "rigid_constant_velocity";

  return {
    sampleCount: pointerMoves.length,
    innovationCount: innovations.length,
    meanInnovationPx: round3(meanInnovationPx),
    maxInnovationPx: round3(maxInnovationPx),
    p95InnovationPx: round3(p95InnovationPx),
    meanNormalizedResidual: round3(meanNormalizedResidual),
    maxNormalizedResidual: round3(maxNormalizedResidual),
    zeroInnovationRatio: round3(zeroInnovationRatio),
    prN: round3(meanNormalizedResidual),
    prNAnomaly: reason !== null,
    reason,
  };
}

/**
 * Evaluate `mv.mz`: clicks / mousedown events with 0 preceding move events
 * or < 1px travel distance since page start or previous click.
 *
 * @param {Array<{ type: string, t?: number, x?: number, y?: number, targetId?: string }>} events
 */
export function evaluateMvMz(events) {
  let totalClicks = 0;
  let zeroMoveClicks = 0;
  let zeroTravelClicks = 0;
  let mvMzCount = 0;

  let movesSinceLastAction = 0;
  let travelSinceLastAction = 0;
  let lastMoveX = null;
  let lastMoveY = null;

  const list = Array.isArray(events) ? events : [];
  for (const ev of list) {
    if (ev.type === "pointermove" || ev.type === "mousemove") {
      const x = Number(ev.x ?? ev.clientX ?? 0);
      const y = Number(ev.y ?? ev.clientY ?? 0);
      if (lastMoveX !== null && lastMoveY !== null) {
        travelSinceLastAction += Math.hypot(x - lastMoveX, y - lastMoveY);
      }
      lastMoveX = x;
      lastMoveY = y;
      movesSinceLastAction += 1;
    } else if (ev.type === "mousedown") {
      totalClicks += 1;
      const noMoves = movesSinceLastAction === 0;
      const noTravel = travelSinceLastAction < 1.0;
      if (noMoves) zeroMoveClicks += 1;
      if (noTravel) zeroTravelClicks += 1;
      if (noMoves || noTravel) mvMzCount += 1;
      // Reset segment counters & anchor so subsequent teleport clicks (e.g. Arm A1)
      // require actual multi-sample travel (>= 1px) before the next click.
      movesSinceLastAction = 0;
      travelSinceLastAction = 0;
      lastMoveX = null;
      lastMoveY = null;
    }
  }

  return {
    totalClicks,
    zeroMoveClicks,
    zeroTravelClicks,
    mvMzCount,
    mvMzRatio: totalClicks > 0 ? round3(mvMzCount / totalClicks) : 0,
  };
}

/**
 * Evaluate `coN` (`getCoalescedEvents().length` distribution) and `dv.ci`
 * (inter-event `dt` cadence / device-interval anomalies).
 *
 * @param {Array<{ t: number, x?: number, y?: number, coalescedCount?: number, coalesced?: Array<{ t: number }> }>} pointerMoves
 */
export function evaluateCoalescedAndCadence(pointerMoves) {
  const moves = Array.isArray(pointerMoves) ? pointerMoves : [];
  if (moves.length === 0) {
    return {
      eventCount: 0,
      coN: { min: 0, max: 0, mean: 0, zeroRatio: 1, multiRatio: 0 },
      dvCi: {
        dtCount: 0,
        meanDtMs: 0,
        stdDtMs: 0,
        cvDt: 0,
        zeroDtCount: 0,
        zeroDtRatio: 1,
        rigidConstantDt: false,
        anomaly: true,
        reason: "no_pointer_moves",
      },
    };
  }

  const coCounts = moves.map((m) => {
    if (typeof m.coalescedCount === "number") return m.coalescedCount;
    if (Array.isArray(m.coalesced)) return m.coalesced.length;
    return 0;
  });

  const minCo = Math.min(...coCounts);
  const maxCo = Math.max(...coCounts);
  const meanCo = coCounts.reduce((a, b) => a + b, 0) / coCounts.length;
  const zeroCo = coCounts.filter((c) => c === 0).length;
  const multiCo = coCounts.filter((c) => c >= 2).length;

  const dts = [];
  for (let i = 1; i < moves.length; i += 1) {
    const dt = Number(moves[i].t) - Number(moves[i - 1].t);
    if (Number.isFinite(dt)) dts.push(dt);
  }

  if (dts.length === 0) {
    return {
      eventCount: moves.length,
      coN: {
        min: minCo,
        max: maxCo,
        mean: round3(meanCo),
        zeroRatio: round3(zeroCo / coCounts.length),
        multiRatio: round3(multiCo / coCounts.length),
      },
      dvCi: {
        dtCount: 0,
        meanDtMs: 0,
        stdDtMs: 0,
        cvDt: 0,
        zeroDtCount: 0,
        zeroDtRatio: 1,
        rigidConstantDt: false,
        anomaly: true,
        reason: "insufficient_moves",
      },
    };
  }

  const meanDt = dts.reduce((a, b) => a + b, 0) / dts.length;
  const variance = dts.reduce((acc, d) => acc + (d - meanDt) * (d - meanDt), 0) / dts.length;
  const stdDt = Math.sqrt(variance);
  const cvDt = meanDt > 0 ? stdDt / meanDt : 0;
  const zeroDtCount = dts.filter((d) => d <= 0.05).length;
  const zeroDtRatio = zeroDtCount / dts.length;
  const rigidConstantDt = dts.length >= 5 && stdDt < 0.05;

  let reason = null;
  if (moves.length < 3) reason = "too_few_moves";
  else if (zeroDtRatio > 0.25) reason = "zero_dt_bursts";
  else if (rigidConstantDt) reason = "rigid_constant_dt";

  return {
    eventCount: moves.length,
    coN: {
      min: minCo,
      max: maxCo,
      mean: round3(meanCo),
      zeroRatio: round3(zeroCo / coCounts.length),
      multiRatio: round3(multiCo / coCounts.length),
    },
    dvCi: {
      dtCount: dts.length,
      meanDtMs: round3(meanDt),
      stdDtMs: round3(stdDt),
      cvDt: round3(cvDt),
      zeroDtCount,
      zeroDtRatio: round3(zeroDtRatio),
      rigidConstantDt,
      anomaly: reason !== null,
      reason,
    },
  };
}

/**
 * Evaluate `pressure===0.5`: fraction of mouse `pointerdown` events reporting
 * `pressure === 0.5` and `pointermove` events reporting `pressure === 0`.
 *
 * @param {Array<{ type: string, pointerType?: string, pressure?: number }>} events
 */
export function evaluatePressure(events) {
  let pointerDownCount = 0;
  let pointerDownHalfCount = 0;
  let pointerMoveCount = 0;
  let pointerMoveZeroCount = 0;

  for (const ev of Array.isArray(events) ? events : []) {
    const pType = ev.pointerType ?? "mouse";
    if (pType !== "mouse") continue;
    if (ev.type === "pointerdown") {
      pointerDownCount += 1;
      if (typeof ev.pressure === "number" && Math.abs(ev.pressure - 0.5) < 1e-6) {
        pointerDownHalfCount += 1;
      }
    } else if (ev.type === "pointermove") {
      pointerMoveCount += 1;
      if (typeof ev.pressure === "number" && Math.abs(ev.pressure) < 1e-6) {
        pointerMoveZeroCount += 1;
      }
    }
  }

  const pointerDownHalfRatio = pointerDownCount > 0 ? pointerDownHalfCount / pointerDownCount : 0;
  const pointerMoveZeroRatio = pointerMoveCount > 0 ? pointerMoveZeroCount / pointerMoveCount : 0;
  return {
    pointerDownCount,
    pointerDownHalfCount,
    pointerDownHalfRatio: round3(pointerDownHalfRatio),
    pointerMoveCount,
    pointerMoveZeroCount,
    pointerMoveZeroRatio: round3(pointerMoveZeroRatio),
    pressureAnomaly: pointerDownCount > 0 && pointerDownHalfRatio < 1.0,
  };
}

function pointInBox(x, y, box) {
  if (!box) return false;
  return x >= box.left - 0.5 && x <= box.right + 0.5 && y >= box.top - 0.5 && y <= box.bottom + 0.5;
}

/**
 * Evaluate `pd.mv`: `pointerdown` events without a preceding `pointermove`
 * inside the target's bounding box since page start or previous `pointerdown`.
 *
 * @param {Array<{ type: string, x?: number, y?: number, clientX?: number, clientY?: number, targetId?: string }>} events
 * @param {Record<string, { left: number, top: number, right: number, bottom: number }>} targetBoxes
 */
export function evaluatePdMv(events, targetBoxes = {}) {
  let pointerDownCount = 0;
  let pdMvViolations = 0;
  const enteredTargets = new Set();

  for (const ev of Array.isArray(events) ? events : []) {
    const x = Number(ev.x ?? ev.clientX ?? 0);
    const y = Number(ev.y ?? ev.clientY ?? 0);
    if (ev.type === "pointermove") {
      for (const [id, box] of Object.entries(targetBoxes)) {
        if (pointInBox(x, y, box)) enteredTargets.add(id);
      }
      if (ev.targetId && ev.targetId !== "document") {
        enteredTargets.add(ev.targetId);
      }
    } else if (ev.type === "pointerdown") {
      pointerDownCount += 1;
      let matchedId = ev.targetId && targetBoxes[ev.targetId] ? ev.targetId : null;
      if (!matchedId) {
        for (const [id, box] of Object.entries(targetBoxes)) {
          if (pointInBox(x, y, box)) {
            matchedId = id;
            break;
          }
        }
      }
      const hadPriorMoveInside = matchedId ? enteredTargets.has(matchedId) : enteredTargets.size > 0;
      if (!hadPriorMoveInside) pdMvViolations += 1;
      // Clear target entry state after click so a second teleported click onto another element must re-enter.
      enteredTargets.clear();
    }
  }

  return {
    pointerDownCount,
    pdMvViolations,
    pdMvRatio: pointerDownCount > 0 ? round3(pdMvViolations / pointerDownCount) : 0,
  };
}

/**
 * Evaluate `nocode` (`keydown`/`keyup` with `e.code === ""`) and `itNoKey`
 * (`input` value changes without a preceding `keydown`).
 *
 * @param {Array<{ type: string, code?: string, key?: string, value?: string }>} events
 */
export function evaluateKeyboard(events) {
  let keyEventCount = 0;
  let nocodeCount = 0;
  let inputEventCount = 0;
  let itNoKeyCount = 0;
  let sawKeydownSinceLastInput = false;
  let lastInputVal = "";

  for (const ev of Array.isArray(events) ? events : []) {
    if (ev.type === "keydown" || ev.type === "keyup") {
      keyEventCount += 1;
      if (typeof ev.code !== "string" || ev.code.trim() === "") {
        nocodeCount += 1;
      }
      if (ev.type === "keydown") {
        sawKeydownSinceLastInput = true;
      }
    } else if (ev.type === "input") {
      inputEventCount += 1;
      const val = typeof ev.value === "string" ? ev.value : "";
      const changed = val !== lastInputVal;
      if (changed && !sawKeydownSinceLastInput) {
        itNoKeyCount += 1;
      }
      lastInputVal = val;
      sawKeydownSinceLastInput = false;
    }
  }

  return {
    keyEventCount,
    nocodeCount,
    nocodeRatio: keyEventCount > 0 ? round3(nocodeCount / keyEventCount) : 0,
    inputEventCount,
    itNoKeyCount,
    itNoKeyRatio: inputEventCount > 0 ? round3(itNoKeyCount / inputEventCount) : 0,
  };
}

/**
 * Compute normalized `fl` feature/leak vector `[domTimingPct, cdpRtScore, inputAnomalyCount]`.
 * Reference format `fl==[260,200,0]` corresponds to `[2.6x domTiming, cdp.rt detected, 0 input anomalies]`.
 */
export function computeFeatureVector(metrics, baselineDomTimingMs = 0) {
  const domMs = Number(metrics.domTimingMs) || 0;
  const domRatio = baselineDomTimingMs > 0 ? domMs / baselineDomTimingMs : 1.0;
  const domComponent = Math.round(domRatio * 100);
  const cdpRtComponent = metrics.cdpRt?.detected ? 200 : 0;
  const inputAnomalyCount =
    (metrics.mvMz?.mvMzCount ?? 0) +
    (metrics.pdMv?.pdMvViolations ?? 0) +
    (metrics.keyboard?.nocodeCount ?? 0) +
    (metrics.keyboard?.itNoKeyCount ?? 0) +
    (metrics.cadence?.dvCi?.anomaly ? 1 : 0) +
    (metrics.kalman?.prNAnomaly ? 1 : 0) +
    (metrics.pressure?.pressureAnomaly ? 1 : 0);

  return [domComponent, cdpRtComponent, inputAnomalyCount];
}

/**
 * Aggregate raw page telemetry payload into all bakeoff metrics.
 */
export function evaluateTelemetry(rawReport, baselineDomTimingMs = 0) {
  const events = Array.isArray(rawReport?.events) ? rawReport.events : [];
  const pointerMoves = events.filter((e) => e.type === "pointermove");
  const targetBoxes = rawReport?.targetBoxes ?? {};

  const mvMz = evaluateMvMz(events);
  const cadence = evaluateCoalescedAndCadence(pointerMoves);
  const kalman = evaluateKalmanResiduals(pointerMoves);
  const pressure = evaluatePressure(events);
  const pdMv = evaluatePdMv(events, targetBoxes);
  const keyboard = evaluateKeyboard(events);
  const cdpRt = {
    detected: Boolean(rawReport?.cdpRt?.detected),
    stackGetterTriggered: Boolean(rawReport?.cdpRt?.stackGetterTriggered),
    consoleDebugTriggered: Boolean(rawReport?.cdpRt?.consoleDebugTriggered),
  };
  const domTimingMs = round3(Number(rawReport?.domTimingMs ?? 0));
  const domTimingRatio = baselineDomTimingMs > 0 ? round3(domTimingMs / baselineDomTimingMs) : 1.0;

  const metrics = {
    mvMz,
    cadence,
    kalman,
    pressure,
    pdMv,
    keyboard,
    cdpRt,
    domTimingMs,
    domTimingRatio,
    buttonClicks: Number(rawReport?.buttonClicks ?? 0),
    inputValue: String(rawReport?.inputValue ?? ""),
    scrollTop: Number(rawReport?.scrollTop ?? 0),
    wheelCount: events.filter((e) => e.type === "wheel").length,
  };

  metrics.fl = computeFeatureVector(metrics, baselineDomTimingMs);
  return metrics;
}

// ---------------------------------------------------------------------------
// Sigma-Lognormal / Fitts-like 250 Hz Trajectory Generator (shared kinematics)
// ---------------------------------------------------------------------------

/**
 * Deterministic 250 Hz (`4ms`) Fitts-law + minimum-jerk/lognormal-like trajectory
 * producing integer relative `(dx, dy)` steps whose sum equals `(round(endX - startX), round(endY - startY))`.
 */
export function generateSigmaLognormalSteps(startX, startY, endX, endY, targetWidth = 100) {
  const totalDx = Math.round(endX - startX);
  const totalDy = Math.round(endY - startY);
  const dist = Math.hypot(totalDx, totalDy);
  if (dist < 1) return [];

  const w = Math.max(8, Number(targetWidth) || 100);
  const durationMs = Math.min(1200, Math.max(120, 110 + 135 * Math.log2(dist / w + 1)));
  const steps = Math.max(8, Math.round(durationMs / 4));

  // Perpendicular unit vector for subtle physiological arc (asymmetrical bow)
  const ux = totalDx / dist;
  const uy = totalDy / dist;
  const px = -uy;
  const py = ux;
  const arcAmp = Math.min(18, Math.max(-18, ((dist % 17) - 8) * 0.65 + (dist > 160 ? 5 : 2)));

  const out = [];
  let accX = 0;
  let accY = 0;

  for (let i = 1; i <= steps; i += 1) {
    const u = i / steps;
    // Asymmetric lognormal-like progress warp: slightly faster acceleration, longer deceleration tail
    const warped = Math.pow(u, 0.88);
    const s = 10 * Math.pow(warped, 3) - 15 * Math.pow(warped, 4) + 6 * Math.pow(warped, 5);
    const bow = Math.sin(Math.PI * u) * arcAmp;

    const targetX = totalDx * s + px * bow;
    const targetY = totalDy * s + py * bow;

    const ix = i === steps ? totalDx - accX : Math.round(targetX - accX);
    const iy = i === steps ? totalDy - accY : Math.round(targetY - accY);
    accX += ix;
    accY += iy;

    out.push({ dx: ix, dy: iy, delayMs: 4 });
  }

  return out;
}

// ---------------------------------------------------------------------------
// Formatting & Empirical Recommendation
// ---------------------------------------------------------------------------

export function formatMarkdownTable(results) {
  const headers = [
    "Arm",
    "Target Verified",
    "mv.mz",
    "coN (mean/max)",
    "dv.ci (mean/std ms)",
    "prN (kalman)",
    "pressure===0.5",
    "pd.mv",
    "nocode",
    "itNoKey",
    "cdp.rt",
    "domTiming (ms)",
    "fl",
  ];

  const rows = results.map((r) => {
    if (r.error) {
      return [
        r.label,
        `ERR: ${r.error}`,
        "-", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-",
      ];
    }
    const m = r.metrics;
    const verified =
      m.buttonClicks >= 1 && m.inputValue === TEST_PHRASE && m.scrollTop > 0
        ? "PASS"
        : `PARTIAL(btn=${m.buttonClicks},in=${JSON.stringify(m.inputValue)},scr=${Math.round(m.scrollTop)})`;
    return [
      r.label,
      verified,
      `${m.mvMz.mvMzCount}/${m.mvMz.totalClicks} (${m.mvMz.mvMzRatio})`,
      `${m.cadence.coN.mean}/${m.cadence.coN.max}`,
      `${m.cadence.dvCi.meanDtMs}/${m.cadence.dvCi.stdDtMs}${m.cadence.dvCi.anomaly ? " !" : ""}`,
      `${m.kalman.prN} (max=${m.kalman.maxInnovationPx}px${m.kalman.prNAnomaly ? " !" : ""})`,
      `${m.pressure.pointerDownHalfCount}/${m.pressure.pointerDownCount} (${m.pressure.pointerDownHalfRatio})`,
      `${m.pdMv.pdMvViolations}/${m.pdMv.pointerDownCount}`,
      `${m.keyboard.nocodeCount}/${m.keyboard.keyEventCount}`,
      `${m.keyboard.itNoKeyCount}/${m.keyboard.inputEventCount}`,
      m.cdpRt.detected ? "DETECTED" : "clean",
      `${m.domTimingMs} (${m.domTimingRatio}x)`,
      `[${m.fl.join(",")}]`,
    ];
  });

  const sep = headers.map(() => "---");
  const fmtRow = (cols) => `| ${cols.join(" | ")} |`;
  return [fmtRow(headers), fmtRow(sep), ...rows.map(fmtRow)].join("\n");
}

export function buildRecommendation(results) {
  const byId = Object.fromEntries(results.map((r) => [r.arm, r]));
  const lines = [];
  const a1 = byId.runner_bug?.metrics;
  const a2 = byId.stealth_motion?.metrics;
  const b = byId.raw_cdp_input?.metrics;
  const c = byId.zero_cdp_win32?.metrics;

  if (a1) {
    lines.push(
      `- **A1 (runner_bug)** exposes the pre-fix \`runner.rs\` defect: repeated \`Motion.createPointer(x,y)\` teleports yield \`mv.mz=${a1.mvMz.mvMzCount}/${a1.mvMz.totalClicks}\`, \`pd.mv=${a1.pdMv.pdMvViolations}\`, \`fl=[${a1.fl.join(",")}]\`.`,
    );
  }
  if (a2) {
    lines.push(
      `- **A2 (stealth_motion)** keeps \`cdp.rt=${a2.cdpRt.detected ? "DETECTED" : "clean"}\` and \`domTiming=${a2.domTimingMs}ms (${a2.domTimingRatio}x)\` via \`StealthCdp\` + single off-target \`createPointer\`, giving \`mv.mz=${a2.mvMz.mvMzCount}/${a2.mvMz.totalClicks}\`, \`pd.mv=${a2.pdMv.pdMvViolations}\`, \`fl=[${a2.fl.join(",")}]\`.`,
    );
  }
  if (b) {
    lines.push(
      `- **B (raw_cdp_input)** uses raw \`Input.dispatch*\`: \`mv.mz=${b.mvMz.mvMzCount}/${b.mvMz.totalClicks}\`, \`pd.mv=${b.pdMv.pdMvViolations}\`, \`nocode=${b.keyboard.nocodeCount}\`, \`fl=[${b.fl.join(",")}]\`.`,
    );
  }
  if (c) {
    lines.push(
      `- **C (zero_cdp_win32)** eliminates CDP entirely (\`--remote-debugging-port\` and \`--shardx-automation\` omitted): \`cdp.rt=${c.cdpRt.detected ? "DETECTED" : "clean"}\`, \`domTiming=${c.domTimingMs}ms (${c.domTimingRatio}x)\`, \`mv.mz=${c.mvMz.mvMzCount}/${c.mvMz.totalClicks}\`, \`coN.mean=${c.cadence.coN.mean}\`, \`nocode=${c.keyboard.nocodeCount}\`, \`fl=[${c.fl.join(",")}]\`.`,
    );
  }

  // Pick empirically lowest-leak ShardX arm (lowest anomaly count fl[2], tie-breaker clean cdp.rt, lowest domTimingRatio, highest coN.mean)
  const shardArms = [byId.zero_cdp_win32, byId.stealth_motion, byId.raw_cdp_input, byId.runner_bug]
    .filter((r) => r && !r.error && r.metrics);
  shardArms.sort((x, y) => {
    const ax = x.metrics.fl[2] - y.metrics.fl[2];
    if (ax !== 0) return ax;
    const cx = x.metrics.fl[1] - y.metrics.fl[1];
    if (cx !== 0) return cx;
    const dx = x.metrics.domTimingRatio - y.metrics.domTimingRatio;
    if (Math.abs(dx) > 0.05) return dx;
    return y.metrics.cadence.coN.mean - x.metrics.cadence.coN.mean;
  });

  if (shardArms.length > 0) {
    const best = shardArms[0];
    lines.push(
      `- **Recommendation**: Adopt **${best.label}** as primary desktop interactive driver (\`fl=[${best.metrics.fl.join(",")}]\`) — Tier 1 (\`os_input\` Win32 250 Hz relative \`SendInput\` + \`KEYEVENTF_SCANCODE\`) for zero-CDP Windows desktop sessions, paired with **A2 (stealth_motion)** for headless / cross-OS / background CDP sessions and Tier 2 (\`sync_bus\` v2) for zero-CDP DOM/navigation orchestration.`,
    );
  }
  return lines.join("\n");
}

// ---------------------------------------------------------------------------
// Localhost Test Page & Harness Server (127.0.0.1:0)
// ---------------------------------------------------------------------------

function buildTestHtml(runId) {
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>ShardX Control Bakeoff (${runId})</title>
<style>
  * { box-sizing: border-box; }
  html, body { margin: 0; padding: 0; font-family: system-ui, sans-serif; background: #10141c; color: #e8eef7; }
  .stage { position: relative; width: 100vw; height: 100vh; }
  #btn {
    position: absolute; left: 420px; top: 170px; width: 160px; height: 46px;
    border-radius: 8px; border: 1px solid #4c7dff; background: #224499; color: #fff;
    font-size: 15px; cursor: pointer;
  }
  #input {
    position: absolute; left: 420px; top: 260px; width: 240px; height: 40px;
    border-radius: 6px; border: 1px solid #4c7dff; background: #182030; color: #fff;
    padding: 0 10px; font-size: 15px;
  }
  #scroller {
    position: absolute; left: 420px; top: 340px; width: 320px; height: 180px;
    overflow-y: auto; border: 1px solid #3c4d6e; background: #141a26; padding: 12px;
  }
  .tall { height: 1400px; background: linear-gradient(180deg, #1a2436, #283a58); padding: 12px; }
  #status { position: absolute; left: 24px; top: 20px; font-size: 13px; color: #9db0d0; }
</style>
</head>
<body>
<div class="stage">
  <div id="status">Run: ${runId}</div>
  <button id="btn" type="button">Click Target</button>
  <input id="input" type="text" placeholder="Type phrase here" autocomplete="off" />
  <div id="scroller" tabindex="0"><div class="tall">Scroll Area</div></div>
</div>
<script>
(() => {
  const RUN_ID = ${JSON.stringify(runId)};

  // 1. cdp.rt probe (Runtime.enable / Performance.enable Error.stack + console.debug getter probe)
  function probeCdpRuntime() {
    let stackGetterTriggered = false;
    let consoleDebugTriggered = false;
    try {
      const err1 = new Error("cdp-probe-1");
      Object.defineProperty(err1, "stack", {
        configurable: true,
        get() { stackGetterTriggered = true; return ""; },
      });
      console.debug(err1);
    } catch (_) {}
    try {
      const err2 = new Error("cdp-probe-2");
      let hits = 0;
      Object.defineProperty(err2, "stack", {
        configurable: true,
        get() { hits += 1; consoleDebugTriggered = true; return "probe"; },
      });
      console.log("%o", err2);
      if (hits > 0) consoleDebugTriggered = true;
    } catch (_) {}
    return {
      detected: stackGetterTriggered || consoleDebugTriggered,
      stackGetterTriggered,
      consoleDebugTriggered,
    };
  }

  // 2. domTiming 10,000-node DOM create/append/query/remove loop (1 warmup + median of 3 runs)
  function runDomTimingOnce(n) {
    const root = document.createElement("div");
    root.style.display = "none";
    document.body.appendChild(root);
    const t0 = performance.now();
    for (let i = 0; i < n; i += 1) {
      const d = document.createElement("div");
      d.className = "bakeoff-node";
      d.textContent = String(i);
      root.appendChild(d);
    }
    const count = root.querySelectorAll(".bakeoff-node").length;
    while (root.firstChild) root.removeChild(root.firstChild);
    const dt = performance.now() - t0;
    root.remove();
    return { dt, count };
  }

  function runDomTiming() {
    runDomTimingOnce(1000); // JIT warmup
    const samples = [];
    let count = 0;
    for (let r = 0; r < 3; r += 1) {
      const res = runDomTimingOnce(10000);
      samples.push(res.dt);
      count = res.count;
    }
    samples.sort((a, b) => a - b);
    return { dt: samples[1], count };
  }

  const cdpRt = probeCdpRuntime();
  const domBench = runDomTiming();

  const btn = document.getElementById("btn");
  const inp = document.getElementById("input");
  const scr = document.getElementById("scroller");
  const events = [];
  let buttonClicks = 0;

  btn.addEventListener("click", () => { buttonClicks += 1; });

  function targetIdOf(el) {
    if (!el || !el.id) return "document";
    if (el.id === "btn" || el.id === "input" || el.id === "scroller") return el.id;
    if (el.closest && el.closest("#scroller")) return "scroller";
    return el.id;
  }

  for (const type of ["pointermove", "pointerdown", "pointerup", "mousemove", "mousedown", "mouseup", "click"]) {
    document.addEventListener(type, (e) => {
      const rec = {
        type,
        t: e.timeStamp,
        x: e.clientX,
        y: e.clientY,
        targetId: targetIdOf(e.target),
        isTrusted: e.isTrusted,
      };
      if (type.startsWith("pointer")) {
        rec.pointerType = e.pointerType;
        rec.pressure = e.pressure;
        rec.buttons = e.buttons;
        if (type === "pointermove" && typeof e.getCoalescedEvents === "function") {
          const coal = e.getCoalescedEvents();
          rec.coalescedCount = coal.length;
        }
      }
      events.push(rec);
    }, { capture: true, passive: true });
  }

  for (const type of ["keydown", "keyup"]) {
    document.addEventListener(type, (e) => {
      events.push({
        type,
        t: e.timeStamp,
        key: e.key,
        code: e.code,
        keyCode: e.keyCode,
        location: e.location,
        repeat: e.repeat,
        isTrusted: e.isTrusted,
        targetId: targetIdOf(e.target),
      });
    }, { capture: true, passive: true });
  }

  inp.addEventListener("input", (e) => {
    events.push({
      type: "input",
      t: e.timeStamp,
      value: inp.value,
      inputType: e.inputType || "",
      isTrusted: e.isTrusted,
      targetId: "input",
    });
  }, { capture: true, passive: true });

  scr.addEventListener("wheel", (e) => {
    events.push({
      type: "wheel",
      t: e.timeStamp,
      x: e.clientX,
      y: e.clientY,
      deltaX: e.deltaX,
      deltaY: e.deltaY,
      deltaMode: e.deltaMode,
      isTrusted: e.isTrusted,
      targetId: "scroller",
    });
  }, { capture: true, passive: true });

  function rectOf(el) {
    const r = el.getBoundingClientRect();
    return {
      left: r.left, top: r.top, right: r.right, bottom: r.bottom,
      width: r.width, height: r.height,
      cx: r.left + r.width / 2, cy: r.top + r.height / 2,
    };
  }

  window.addEventListener("load", async () => {
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    const targetBoxes = {
      btn: rectOf(btn),
      input: rectOf(inp),
      scroller: rectOf(scr),
    };
    await fetch("/coords?run=" + encodeURIComponent(RUN_ID), {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        runId: RUN_ID,
        screenX: window.screenX,
        screenY: window.screenY,
        outerWidth: window.outerWidth,
        outerHeight: window.outerHeight,
        innerWidth: window.innerWidth,
        innerHeight: window.innerHeight,
        devicePixelRatio: window.devicePixelRatio,
        targets: targetBoxes,
      }),
    });

    // Long-poll until the external controller finishes driving actions
    await fetch("/wait-done?run=" + encodeURIComponent(RUN_ID));

    await fetch("/report?run=" + encodeURIComponent(RUN_ID), {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        runId: RUN_ID,
        cdpRt,
        domTimingMs: domBench.dt,
        domNodeCount: domBench.count,
        targetBoxes,
        buttonClicks,
        inputValue: inp.value,
        scrollTop: scr.scrollTop,
        events,
      }),
    });
  });
})();
</script>
</body>
</html>`;
}

function startLocalhostServer() {
  const runs = new Map();
  const getRun = (runId) => {
    if (!runs.has(runId)) {
      let resolveCoords, resolveReport, resolveDone;
      const coordsPromise = new Promise((r) => { resolveCoords = r; });
      const reportPromise = new Promise((r) => { resolveReport = r; });
      const donePromise = new Promise((r) => { resolveDone = r; });
      runs.set(runId, {
        coordsPromise, resolveCoords,
        reportPromise, resolveReport,
        donePromise, resolveDone,
      });
    }
    return runs.get(runId);
  };

  const server = createServer((req, res) => {
    const url = new URL(req.url || "/", "http://127.0.0.1");
    const runId = url.searchParams.get("run") || "default";

    if (req.method === "GET" && url.pathname === "/") {
      res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" });
      res.end(buildTestHtml(runId));
      return;
    }

    if (req.method === "POST" && url.pathname === "/coords") {
      const chunks = [];
      req.on("data", (c) => chunks.push(c));
      req.on("end", () => {
        try {
          const data = JSON.parse(Buffer.concat(chunks).toString("utf8"));
          getRun(runId).resolveCoords(data);
          res.writeHead(200, { "content-type": "application/json" });
          res.end('{"ok":true}');
        } catch (err) {
          res.writeHead(400);
          res.end(String(err));
        }
      });
      return;
    }

    if (req.method === "GET" && url.pathname === "/wait-done") {
      const state = getRun(runId);
      state.donePromise.then(() => {
        if (!res.writableEnded) {
          res.writeHead(200, { "content-type": "application/json", "cache-control": "no-store" });
          res.end('{"done":true}');
        }
      });
      return;
    }

    if (req.method === "POST" && url.pathname === "/report") {
      const chunks = [];
      req.on("data", (c) => chunks.push(c));
      req.on("end", () => {
        try {
          const data = JSON.parse(Buffer.concat(chunks).toString("utf8"));
          getRun(runId).resolveReport(data);
          res.writeHead(200, { "content-type": "application/json" });
          res.end('{"ok":true}');
        } catch (err) {
          res.writeHead(400);
          res.end(String(err));
        }
      });
      return;
    }

    res.writeHead(404);
    res.end("not found");
  });

  return new Promise((resolveStart, rejectStart) => {
    server.once("error", rejectStart);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolveStart({
        server,
        baseUrl: `http://127.0.0.1:${addr.port}`,
        getRun,
        close: () => new Promise((r) => server.close(() => r())),
      });
    });
  });
}

// ---------------------------------------------------------------------------
// Persistent PowerShell Win32 Input Worker (Zero-CDP Arm C & Stock Baseline)
// ---------------------------------------------------------------------------

const WIN32_WORKER_SCRIPT = String.raw`
$ErrorActionPreference = "Stop"
$code = @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class Win32Driver {
    [StructLayout(LayoutKind.Sequential)]
    public struct POINT { public int X; public int Y; }

    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }

    [StructLayout(LayoutKind.Sequential)]
    public struct INPUT {
        public uint type;
        public InputUnion U;
    }

    [StructLayout(LayoutKind.Explicit)]
    public struct InputUnion {
        [FieldOffset(0)] public MOUSEINPUT mi;
        [FieldOffset(0)] public KEYBDINPUT ki;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSEINPUT {
        public int dx;
        public int dy;
        public uint mouseData;
        public uint dwFlags;
        public uint time;
        public IntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct KEYBDINPUT {
        public ushort wVk;
        public ushort wScan;
        public uint dwFlags;
        public uint time;
        public IntPtr dwExtraInfo;
    }

    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr dpiContext);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr hWnd, uint uCmd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr hWnd, StringBuilder lpClassName, int nMaxCount);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT lpRect);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hWnd, ref POINT lpPoint);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool fAttach);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT lpPoint);
    [DllImport("user32.dll")] public static extern uint SendInput(uint nInputs, INPUT[] pInputs, int cbSize);
    [DllImport("user32.dll")] public static extern short VkKeyScanW(char ch);
    [DllImport("user32.dll")] public static extern uint MapVirtualKeyW(uint uCode, uint uMapType);
    [DllImport("winmm.dll")] public static extern uint timeBeginPeriod(uint uPeriod);
    [DllImport("winmm.dll")] public static extern uint timeEndPeriod(uint uPeriod);

    private const uint INPUT_MOUSE = 0;
    private const uint INPUT_KEYBOARD = 1;
    private const uint MOUSEEVENTF_MOVE = 0x0001;
    private const uint MOUSEEVENTF_LEFTDOWN = 0x0002;
    private const uint MOUSEEVENTF_LEFTUP = 0x0004;
    private const uint MOUSEEVENTF_WHEEL = 0x0800;
    private const uint KEYEVENTF_EXTENDEDKEY = 0x0001;
    private const uint KEYEVENTF_KEYUP = 0x0002;
    private const uint KEYEVENTF_SCANCODE = 0x0008;
    private const uint GW_OWNER = 4;
    private const int SW_RESTORE = 9;
    private const uint MAPVK_VK_TO_VSC = 0;

    public static void InitDpi() {
        try { timeBeginPeriod(1); } catch {}
        try {
            if (!SetProcessDpiAwarenessContext((IntPtr)(-4))) {
                SetProcessDPIAware();
            }
        } catch {
            try { SetProcessDPIAware(); } catch {}
        }
    }

    public static void Shutdown() {
        try { timeEndPeriod(1); } catch {}
    }

    public static IntPtr FindBrowserWindow(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((hWnd, lParam) => {
            uint winPid = 0;
            GetWindowThreadProcessId(hWnd, out winPid);
            if (winPid != pid) return true;
            if (!IsWindowVisible(hWnd)) return true;
            if (GetWindow(hWnd, GW_OWNER) != IntPtr.Zero) return true;
            var sb = new StringBuilder(128);
            GetClassNameW(hWnd, sb, sb.Capacity);
            if (sb.ToString() != "Chrome_WidgetWin_1") return true;
            RECT r;
            if (!GetWindowRect(hWnd, out r)) return true;
            if ((r.Right - r.Left) < 200 || (r.Bottom - r.Top) < 200) return true;
            found = hWnd;
            return false;
        }, IntPtr.Zero);
        return found;
    }

    public static bool FocusWindow(IntPtr hWnd) {
        if (IsIconic(hWnd)) ShowWindow(hWnd, SW_RESTORE);
        if (SetForegroundWindow(hWnd)) return true;
        IntPtr fg = GetForegroundWindow();
        uint dummy;
        uint fgThread = fg != IntPtr.Zero ? GetWindowThreadProcessId(fg, out dummy) : 0;
        uint curThread = GetCurrentThreadId();
        if (fgThread != 0 && fgThread != curThread) {
            AttachThreadInput(curThread, fgThread, true);
            SetForegroundWindow(hWnd);
            BringWindowToTop(hWnd);
            AttachThreadInput(curThread, fgThread, false);
        }
        return GetForegroundWindow() == hWnd;
    }

    public static int[] GetClientMetrics(IntPtr hWnd) {
        RECT cr;
        GetClientRect(hWnd, out cr);
        POINT pt = new POINT { X = 0, Y = 0 };
        ClientToScreen(hWnd, ref pt);
        uint dpi = 96;
        try { dpi = GetDpiForWindow(hWnd); } catch {}
        return new int[] { pt.X, pt.Y, cr.Right - cr.Left, cr.Bottom - cr.Top, (int)dpi };
    }

    public static int[] CursorPos() {
        POINT p;
        GetCursorPos(out p);
        return new int[] { p.X, p.Y };
    }

    private static void SendMouseMoveRel(int dx, int dy) {
        if (dx == 0 && dy == 0) return;
        INPUT[] inp = new INPUT[1];
        inp[0].type = INPUT_MOUSE;
        inp[0].U.mi.dx = dx;
        inp[0].U.mi.dy = dy;
        inp[0].U.mi.dwFlags = MOUSEEVENTF_MOVE; // NEVER MOUSEEVENTF_ABSOLUTE
        SendInput(1, inp, Marshal.SizeOf(typeof(INPUT)));
    }

    public static int[] MoveClosedLoop(int targetX, int targetY, int[] dxs, int[] dys, int intervalMs) {
        var sw = System.Diagnostics.Stopwatch.StartNew();
        for (int i = 0; i < dxs.Length; i++) {
            int stepDx = dxs[i];
            int stepDy = dys[i];
            // Smooth closed-loop drift feedback across the second half of the trajectory
            if (i > dxs.Length / 2) {
                POINT cur;
                GetCursorPos(out cur);
                int remSteps = dxs.Length - i;
                int plannedRemX = 0, plannedRemY = 0;
                for (int j = i; j < dxs.Length; j++) {
                    plannedRemX += dxs[j];
                    plannedRemY += dys[j];
                }
                int driftX = (targetX - cur.X) - plannedRemX;
                int driftY = (targetY - cur.Y) - plannedRemY;
                stepDx += (int)Math.Round((double)driftX / Math.Max(2, remSteps));
                stepDy += (int)Math.Round((double)driftY / Math.Max(2, remSteps));
            }
            SendMouseMoveRel(stepDx, stepDy);
            long nextMs = (long)(i + 1) * intervalMs;
            while (sw.ElapsedMilliseconds < nextMs) {
                long rem = nextMs - sw.ElapsedMilliseconds;
                if (rem > 2) Thread.Sleep(1);
                else Thread.SpinWait(50);
            }
        }
        // Gentle closed-loop micro-settle if mouse acceleration left >1px residual
        for (int k = 0; k < 6; k++) {
            POINT cur;
            GetCursorPos(out cur);
            int errX = targetX - cur.X;
            int errY = targetY - cur.Y;
            if (Math.Abs(errX) <= 1 && Math.Abs(errY) <= 1) break;
            int mx = Math.Max(-8, Math.Min(8, (int)Math.Round(errX * 0.55)));
            int my = Math.Max(-8, Math.Min(8, (int)Math.Round(errY * 0.55)));
            if (mx == 0 && errX != 0) mx = Math.Sign(errX);
            if (my == 0 && errY != 0) my = Math.Sign(errY);
            SendMouseMoveRel(mx, my);
            Thread.Sleep(4);
        }
        POINT endPt;
        GetCursorPos(out endPt);
        return new int[] { endPt.X, endPt.Y };
    }

    public static void ClickLeft(int holdMs) {
        INPUT[] down = new INPUT[1];
        down[0].type = INPUT_MOUSE;
        down[0].U.mi.dwFlags = MOUSEEVENTF_LEFTDOWN;
        SendInput(1, down, Marshal.SizeOf(typeof(INPUT)));
        Thread.Sleep(holdMs);
        INPUT[] up = new INPUT[1];
        up[0].type = INPUT_MOUSE;
        up[0].U.mi.dwFlags = MOUSEEVENTF_LEFTUP;
        SendInput(1, up, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void WheelTicks(int ticks, int deltaPerTick) {
        for (int i = 0; i < ticks; i++) {
            INPUT[] w = new INPUT[1];
            w[0].type = INPUT_MOUSE;
            w[0].U.mi.dwFlags = MOUSEEVENTF_WHEEL;
            w[0].U.mi.mouseData = unchecked((uint)deltaPerTick);
            SendInput(1, w, Marshal.SizeOf(typeof(INPUT)));
            Thread.Sleep(42);
        }
    }

    private static bool IsExtendedVk(ushort vk) {
        return vk == 0x21 || vk == 0x22 || vk == 0x23 || vk == 0x24 ||
               vk == 0x25 || vk == 0x26 || vk == 0x27 || vk == 0x28 ||
               vk == 0x2D || vk == 0x2E || vk == 0x5B || vk == 0x5C ||
               vk == 0xA3 || vk == 0xA5 || vk == 0x6F;
    }

    private static void SendScanKey(ushort scan, bool ext, bool up) {
        INPUT[] k = new INPUT[1];
        k[0].type = INPUT_KEYBOARD;
        k[0].U.ki.wVk = 0;
        k[0].U.ki.wScan = scan;
        k[0].U.ki.dwFlags = KEYEVENTF_SCANCODE | (ext ? KEYEVENTF_EXTENDEDKEY : 0u) | (up ? KEYEVENTF_KEYUP : 0u);
        SendInput(1, k, Marshal.SizeOf(typeof(INPUT)));
    }

    public static void TypeText(string text) {
        ushort shiftScan = (ushort)MapVirtualKeyW(0x10, MAPVK_VK_TO_VSC);
        for (int i = 0; i < text.Length; i++) {
            char ch = text[i];
            short vkInfo = VkKeyScanW(ch);
            if (vkInfo == -1) continue;
            ushort vk = (ushort)(vkInfo & 0xFF);
            bool needShift = (vkInfo & 0x100) != 0;
            ushort scan = (ushort)MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
            bool ext = IsExtendedVk(vk);
            if (needShift) {
                SendScanKey(shiftScan, false, false);
                Thread.Sleep(18);
            }
            SendScanKey(scan, ext, false);
            Thread.Sleep(48 + ((i * 13) % 24));
            SendScanKey(scan, ext, true);
            if (needShift) {
                Thread.Sleep(16);
                SendScanKey(shiftScan, false, true);
            }
            Thread.Sleep(38 + ((i * 19) % 35));
        }
    }
}
"@
Add-Type -TypeDefinition $code -Language CSharp
[Win32Driver]::InitDpi()
[Console]::Out.WriteLine('{"ready":true}')
[Console]::Out.Flush()

while (($line = [Console]::In.ReadLine()) -ne $null) {
    if ([string]::IsNullOrWhiteSpace($line)) { continue }
    try {
        $cmd = $line | ConvertFrom-Json
        switch ($cmd.op) {
            "focus" {
                $hwnd = [IntPtr]::Zero
                for ($i = 0; $i -lt 50; $i++) {
                    $hwnd = [Win32Driver]::FindBrowserWindow([uint32]$cmd.pid)
                    if ($hwnd -ne [IntPtr]::Zero) { break }
                    Start-Sleep -Milliseconds 100
                }
                if ($hwnd -eq [IntPtr]::Zero) {
                    throw "Could not find Chrome_WidgetWin_1 for pid $($cmd.pid)"
                }
                $ok = [Win32Driver]::FocusWindow($hwnd)
                Start-Sleep -Milliseconds 120
                $m = [Win32Driver]::GetClientMetrics($hwnd)
                $cur = [Win32Driver]::CursorPos()
                $res = @{ ok = $true; focused = $ok; hwnd = $hwnd.ToInt64(); clientX = $m[0]; clientY = $m[1]; clientW = $m[2]; clientH = $m[3]; dpi = $m[4]; cursorX = $cur[0]; cursorY = $cur[1] }
                [Console]::Out.WriteLine(($res | ConvertTo-Json -Compress))
            }
            "cursor" {
                $cur = [Win32Driver]::CursorPos()
                [Console]::Out.WriteLine((@{ ok = $true; x = $cur[0]; y = $cur[1] } | ConvertTo-Json -Compress))
            }
            "move" {
                $dxs = [int[]]$cmd.dxs
                $dys = [int[]]$cmd.dys
                $end = [Win32Driver]::MoveClosedLoop([int]$cmd.tx, [int]$cmd.ty, $dxs, $dys, [int]$cmd.intervalMs)
                [Console]::Out.WriteLine((@{ ok = $true; x = $end[0]; y = $end[1] } | ConvertTo-Json -Compress))
            }
            "click" {
                [Win32Driver]::ClickLeft([int]$cmd.holdMs)
                [Console]::Out.WriteLine('{"ok":true}')
            }
            "type" {
                [Win32Driver]::TypeText([string]$cmd.text)
                [Console]::Out.WriteLine('{"ok":true}')
            }
            "wheel" {
                [Win32Driver]::WheelTicks([int]$cmd.ticks, [int]$cmd.delta)
                [Console]::Out.WriteLine('{"ok":true}')
            }
            "quit" {
                [Win32Driver]::Shutdown()
                [Console]::Out.WriteLine('{"ok":true}')
                break
            }
            default {
                throw "Unknown op: $($cmd.op)"
            }
        }
    } catch {
        $err = @{ ok = $false; error = $_.Exception.Message } | ConvertTo-Json -Compress
        [Console]::Out.WriteLine($err)
    }
    [Console]::Out.Flush()
}
`;

class Win32Worker {
  constructor(proc) {
    this.proc = proc;
    this.queue = [];
    this.buf = "";
    this.closed = false;

    proc.stdout.setEncoding("utf8");
    proc.stdout.on("data", (chunk) => {
      this.buf += chunk;
      let idx;
      while ((idx = this.buf.indexOf("\n")) >= 0) {
        const line = this.buf.slice(0, idx).trim();
        this.buf = this.buf.slice(idx + 1);
        if (!line) continue;
        const waiter = this.queue.shift();
        if (waiter) {
          try {
            waiter.resolve(JSON.parse(line));
          } catch (e) {
            waiter.reject(new Error(`Win32 worker bad JSON (${line}): ${e.message}`));
          }
        }
      }
    });

    proc.on("exit", (code) => {
      this.closed = true;
      while (this.queue.length > 0) {
        this.queue.shift().reject(new Error(`Win32 worker exited with code ${code}`));
      }
    });
  }

  static async start() {
    const ps = spawn("powershell.exe", ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", WIN32_WORKER_SCRIPT], {
      stdio: ["pipe", "pipe", "pipe"],
    });
    let stderr = "";
    ps.stderr.on("data", (d) => { stderr += d.toString("utf8"); });
    const worker = new Win32Worker(ps);
    const ready = await new Promise((resolveReady, rejectReady) => {
      const timer = setTimeout(() => rejectReady(new Error(`Win32 worker startup timed out. stderr=${stderr}`)), 20000);
      worker.queue.push({
        resolve: (msg) => { clearTimeout(timer); resolveReady(msg); },
        reject: (err) => { clearTimeout(timer); rejectReady(err); },
      });
    });
    if (!ready?.ready) throw new Error("Win32 worker failed to report ready");
    return worker;
  }

  call(payload) {
    if (this.closed) return Promise.reject(new Error("Win32 worker closed"));
    return new Promise((resolveCall, rejectCall) => {
      const timer = setTimeout(() => rejectCall(new Error(`Win32 op ${payload.op} timed out`)), 20000);
      this.queue.push({
        resolve: (msg) => {
          clearTimeout(timer);
          if (!msg.ok) rejectCall(new Error(msg.error || `Win32 op ${payload.op} failed`));
          else resolveCall(msg);
        },
        reject: (err) => { clearTimeout(timer); rejectCall(err); },
      });
      this.proc.stdin.write(JSON.stringify(payload) + "\n");
    });
  }

  async close() {
    if (this.closed) return;
    try { await this.call({ op: "quit" }); } catch {}
    try { this.proc.kill(); } catch {}
  }
}

// ---------------------------------------------------------------------------
// Browser Launch & Cleanup Helpers
// ---------------------------------------------------------------------------

async function createLocalShardxProfileFile(udd) {
  const {
    Profile,
    alignSpeechDefaultVoice,
    applyRealGpu,
    engineConfig,
    sanitizeFingerprintConfig,
  } = await loadNodeSdk();
  const fpPath = join(REPO_ROOT, "fingerprints", "win-amd-00001638.json");
  const raw = JSON.parse(readFileSync(fpPath, "utf8"));
  const profile = new Profile(raw, "bakeoff-win");
  const cfg = profile.config;
  cfg.timezone = "UTC";
  cfg.icu_locale = "en-US";
  cfg.navigator.language = "en-US";
  cfg.navigator.languages = ["en-US", "en"];
  cfg.navigator.accept_language = "en-US,en;q=0.9";
  cfg.geolocation = { mode: "disabled" };
  cfg.screen = {
    ...(cfg.screen || {}),
    width: 1100,
    height: 760,
    avail_width: 1100,
    avail_height: 760,
    device_pixel_ratio: 1,
  };
  cfg.window = {
    outer_width: 1100,
    outer_height: 760,
    inner_width: 1084,
    inner_height: 673,
  };
  applyRealGpu(cfg);
  alignSpeechDefaultVoice(cfg);
  sanitizeFingerprintConfig(cfg);
  const outPath = join(udd, "fingerprint.json");
  writeFileSync(outPath, JSON.stringify(engineConfig(cfg)));
  return outPath;
}

async function waitDevToolsUrl(udd, timeoutMs = 15000) {
  const marker = join(udd, "DevToolsActivePort");
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(marker)) {
      try {
        const firstLine = readFileSync(marker, "utf8").split(/\r?\n/)[0].trim();
        const port = parseInt(firstLine, 10);
        if (Number.isInteger(port) && port > 0) {
          const r = await fetch(`http://127.0.0.1:${port}/json/version`);
          if (r.ok) {
            const j = await r.json();
            if (j.webSocketDebuggerUrl) return j.webSocketDebuggerUrl;
          }
        }
      } catch {
        // retry until socket ready
      }
    }
    await new Promise((r) => setTimeout(r, 80));
  }
  throw new Error(`Timed out waiting for DevToolsActivePort in ${udd}`);
}

export function killProcessTree(pid) {
  if (!pid) return;
  try {
    if (process.platform === "win32") {
      spawnSync("taskkill", ["/PID", String(pid), "/T", "/F"], {
        stdio: "ignore",
        windowsHide: true,
      });
    } else {
      try {
        process.kill(-pid, "SIGKILL");
      } catch {
        process.kill(pid, "SIGKILL");
      }
    }
  } catch {
    // Process may already have exited.
  }
}

async function killChildAndCleanup(child, udd, activeTempDirs) {
  if (child && child.exitCode === null && child.signalCode === null) {
    try { child.kill("SIGTERM"); } catch {}
    await new Promise((r) => {
      const t = setTimeout(r, 2500);
      child.once("exit", () => { clearTimeout(t); r(); });
    });
    if (child.exitCode === null && child.signalCode === null) {
      killProcessTree(child.pid);
      try { child.kill("SIGKILL"); } catch {}
      await new Promise((r) => setTimeout(r, 400));
    }
  }
  for (let i = 0; i < 10; i += 1) {
    try {
      if (existsSync(udd)) {
        rmSync(udd, { recursive: true, force: true });
      }
      break;
    } catch {
      await new Promise((r) => setTimeout(r, 250));
    }
  }
  if (activeTempDirs) activeTempDirs.delete(udd);
}

function offTargetOrigin(coords) {
  const vw = Math.max(200, coords.innerWidth || 1084);
  const vh = Math.max(200, coords.innerHeight || 673);
  const btn = coords.targets.btn;
  let ox = Math.round(vw * 0.12);
  let oy = Math.round(vh * 0.12);
  if (Math.hypot(btn.cx - ox, btn.cy - oy) < 40) {
    ox = Math.round(vw * 0.85);
    oy = Math.round(vh * 0.85);
  }
  return { ox, oy };
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

// ---------------------------------------------------------------------------
// Arm Runners
// ---------------------------------------------------------------------------

async function runCdpArm({ arm, label, binPath, isShardX, urlBase, serverCtx, activeChildren, activeTempDirs, drive }) {
  const runId = `${arm}-${Date.now()}`;
  const udd = mkdtempSync(join(tmpdir(), `bakeoff-${arm}-`));
  activeTempDirs.add(udd);
  const runState = serverCtx.getRun(runId);

  const args = [
    `--user-data-dir=${udd}`,
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-fre",
    "--no-service-autorun",
    "--disable-sync",
    "--remote-debugging-port=0",
    "--window-size=1100,760",
    "--window-position=80,50",
  ];
  if (isShardX) {
    const fpFile = await createLocalShardxProfileFile(udd);
    args.unshift(`--fingerprint-profile=${fpFile}`);
    args.push("--force-device-scale-factor=1");
    if (arm === "runner_bug" || arm === "stealth_motion") {
      args.push("--shardx-automation");
    }
  }
  args.push("about:blank");

  const child = spawn(binPath, args, { stdio: "ignore" });
  activeChildren.add(child);
  let cdp = null;
  try {
    const { StealthCdp } = await loadNodeSdk();
    const wsUrl = await waitDevToolsUrl(udd, 15000);
    cdp = await StealthCdp.connect(wsUrl, { timeoutMs: 15000 });
    await cdp.navigate(`${urlBase}/?run=${encodeURIComponent(runId)}`);

    const coords = await Promise.race([
      runState.coordsPromise,
      sleep(15000).then(() => { throw new Error(`${arm}: timed out waiting for /coords`); }),
    ]);

    await drive(cdp, coords);
    await sleep(200);
    runState.resolveDone();

    const report = await Promise.race([
      runState.reportPromise,
      sleep(10000).then(() => { throw new Error(`${arm}: timed out waiting for /report`); }),
    ]);
    return { arm, label, report };
  } finally {
    if (cdp) {
      try { await cdp.close(); } catch {}
    }
    activeChildren.delete(child);
    await killChildAndCleanup(child, udd, activeTempDirs);
  }
}

async function runWin32Arm({ arm, label, binPath, isShardX, urlBase, serverCtx, activeChildren, activeTempDirs, win32 }) {
  const runId = `${arm}-${Date.now()}`;
  const udd = mkdtempSync(join(tmpdir(), `bakeoff-${arm}-`));
  activeTempDirs.add(udd);
  const runState = serverCtx.getRun(runId);

  const args = [
    `--user-data-dir=${udd}`,
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-fre",
    "--no-service-autorun",
    "--disable-sync",
    "--window-size=1100,760",
    "--window-position=80,50",
  ];
  if (isShardX) {
    const fpFile = await createLocalShardxProfileFile(udd);
    args.unshift(`--fingerprint-profile=${fpFile}`);
    args.push("--force-device-scale-factor=1");
  }
  // Explicitly NO --remote-debugging-port and NO --shardx-automation!
  args.push(`${urlBase}/?run=${encodeURIComponent(runId)}`);

  const child = spawn(binPath, args, { stdio: "ignore" });
  activeChildren.add(child);
  try {
    const coords = await Promise.race([
      runState.coordsPromise,
      sleep(15000).then(() => { throw new Error(`${arm}: timed out waiting for /coords`); }),
    ]);

    const geom = await win32.call({ op: "focus", pid: child.pid });
    const dpr = Number(coords.devicePixelRatio) || 1;
    // Scale CSS coords -> physical client coords using actual clientW / innerWidth ratio
    const scaleX = coords.innerWidth > 0 ? geom.clientW / coords.innerWidth : dpr;
    const scaleY = scaleX;
    const viewportLeft = geom.clientX + Math.round((geom.clientW - coords.innerWidth * scaleX) / 2);
    const viewportTop = geom.clientY + (geom.clientH - Math.round(coords.innerHeight * scaleY));

    const toScreen = (cssX, cssY) => ({
      x: Math.round(viewportLeft + cssX * scaleX),
      y: Math.round(viewportTop + cssY * scaleY),
    });

    // Ensure starting cursor is off-target (>= 40px from #btn)
    const btnScreen = toScreen(coords.targets.btn.cx, coords.targets.btn.cy);
    let cur = await win32.call({ op: "cursor" });
    if (Math.hypot(btnScreen.x - cur.x, btnScreen.y - cur.y) < 50) {
      const off = offTargetOrigin(coords);
      const offScreen = toScreen(off.ox, off.oy);
      const initSteps = generateSigmaLognormalSteps(cur.x, cur.y, offScreen.x, offScreen.y, 80);
      if (initSteps.length > 0) {
        cur = await win32.call({
          op: "move",
          tx: offScreen.x,
          ty: offScreen.y,
          dxs: initSteps.map((s) => s.dx),
          dys: initSteps.map((s) => s.dy),
          intervalMs: 4,
        });
      }
    }

    const moveToCss = async (target) => {
      const dest = toScreen(target.cx, target.cy);
      const curPos = await win32.call({ op: "cursor" });
      const steps = generateSigmaLognormalSteps(curPos.x, curPos.y, dest.x, dest.y, target.width * scaleX);
      if (steps.length > 0) {
        await win32.call({
          op: "move",
          tx: dest.x,
          ty: dest.y,
          dxs: steps.map((s) => s.dx),
          dys: steps.map((s) => s.dy),
          intervalMs: 4,
        });
      }
    };

    // 1. Move + Click #btn
    await moveToCss(coords.targets.btn);
    await win32.call({ op: "click", holdMs: 65 });
    await sleep(90);

    // 2. Move + Click #input + Type via KEYEVENTF_SCANCODE
    await moveToCss(coords.targets.input);
    await win32.call({ op: "click", holdMs: 58 });
    await sleep(80);
    await win32.call({ op: "type", text: TEST_PHRASE });
    await sleep(90);

    // 3. Move + Wheel #scroller (discrete +-120 ticks)
    await moveToCss(coords.targets.scroller);
    await sleep(50);
    await win32.call({ op: "wheel", ticks: 2, delta: -120 });

    await sleep(220);
    runState.resolveDone();

    const report = await Promise.race([
      runState.reportPromise,
      sleep(10000).then(() => { throw new Error(`${arm}: timed out waiting for /report`); }),
    ]);
    return { arm, label, report };
  } finally {
    activeChildren.delete(child);
    await killChildAndCleanup(child, udd, activeTempDirs);
  }
}

async function driveArmA1(cdp, coords) {
  const { Motion } = await loadNodeSdk();
  const motion = Motion.fromCdp(cdp);
  // Pre-fix runner.rs bug: Motion.createPointer(x, y) BEFORE every Motion.glideTo(x, y)
  await motion.createPointer(coords.targets.btn.cx, coords.targets.btn.cy);
  await motion.glideTo(coords.targets.btn.cx, coords.targets.btn.cy, coords.targets.btn.width);
  await motion.tap();

  await motion.createPointer(coords.targets.input.cx, coords.targets.input.cy);
  await motion.glideTo(coords.targets.input.cx, coords.targets.input.cy, coords.targets.input.width);
  await motion.tap();
  await motion.enterText(TEST_PHRASE, false);

  await motion.createPointer(coords.targets.scroller.cx, coords.targets.scroller.cy);
  await motion.glideTo(coords.targets.scroller.cx, coords.targets.scroller.cy, coords.targets.scroller.width);
  await motion.wheel(240);
}

async function driveArmA2(cdp, coords) {
  const { Motion } = await loadNodeSdk();
  const motion = Motion.fromCdp(cdp);
  const { ox, oy } = offTargetOrigin(coords);
  await motion.createPointer(ox, oy);

  await motion.glideTo(coords.targets.btn.cx, coords.targets.btn.cy, coords.targets.btn.width);
  await motion.tap();

  await motion.glideTo(coords.targets.input.cx, coords.targets.input.cy, coords.targets.input.width);
  await motion.tap();
  await motion.enterText(TEST_PHRASE, false);

  await motion.glideTo(coords.targets.scroller.cx, coords.targets.scroller.cy, coords.targets.scroller.width);
  await motion.wheel(240);
}

async function driveArmB(cdp, coords) {
  const clickRaw = async (t) => {
    await cdp.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: t.cx, y: t.cy, button: "none", clickCount: 0 });
    await cdp.send("Input.dispatchMouseEvent", { type: "mousePressed", x: t.cx, y: t.cy, button: "left", clickCount: 1, buttons: 1 });
    await sleep(40);
    await cdp.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: t.cx, y: t.cy, button: "left", clickCount: 1, buttons: 0 });
  };

  await clickRaw(coords.targets.btn);
  await sleep(60);
  await clickRaw(coords.targets.input);
  await sleep(60);

  for (const ch of TEST_PHRASE) {
    await cdp.send("Input.dispatchKeyEvent", { type: "keyDown", text: ch, unmodifiedText: ch, key: ch });
    await cdp.send("Input.dispatchKeyEvent", { type: "keyUp", key: ch });
    await sleep(30);
  }

  await cdp.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: coords.targets.scroller.cx, y: coords.targets.scroller.cy, button: "none" });
  await cdp.send("Input.dispatchMouseEvent", {
    type: "mouseWheel",
    x: coords.targets.scroller.cx,
    y: coords.targets.scroller.cy,
    deltaX: 0,
    deltaY: 240,
  });
}

// ---------------------------------------------------------------------------
// CLI Runner
// ---------------------------------------------------------------------------

function parseArgs(argv) {
  const opts = {
    help: false,
    shardx: DEFAULT_SHARDX_BIN,
    stockChrome: DEFAULT_STOCK_CHROME_BIN,
    jsonOut: null,
    arms: ["stock", "a1", "a2", "b", "c"],
  };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === "--help" || a === "-h") opts.help = true;
    else if (a === "--shardx" && argv[i + 1]) opts.shardx = argv[++i];
    else if (a === "--stock-chrome" && argv[i + 1]) opts.stockChrome = argv[++i];
    else if (a === "--json" && argv[i + 1]) opts.jsonOut = argv[++i];
    else if (a === "--arms" && argv[i + 1]) {
      opts.arms = argv[++i].split(",").map((s) => s.trim().toLowerCase()).filter(Boolean);
    }
  }
  return opts;
}

function printHelp() {
  console.log(`Usage: node scripts/control-bakeoff.mjs [options]

Options:
  --shardx <path>        Path to ShardX binary (default: SHARDX_BIN or installed ShardX)
  --stock-chrome <path>  Path to Stock Chrome binary (default: STOCK_CHROME_BIN or installed Chrome)
  --arms <list>          Comma-separated arms: stock,a1,a2,b,c (default: all)
  --json <out.json>      Write structured JSON report to <out.json>
  -h, --help             Show this help message
`);
}

export async function runBakeoff(argv = process.argv.slice(2)) {
  const opts = parseArgs(argv);
  if (opts.help) {
    printHelp();
    return [];
  }
  const serverCtx = await startLocalhostServer();
  const activeChildren = new Set();
  const activeTempDirs = new Set();
  const needsWin32 = opts.arms.includes("stock") || opts.arms.includes("c");
  const win32 = needsWin32 ? await Win32Worker.start() : null;

  const cleanupSignal = async () => {
    for (const child of activeChildren) {
      killProcessTree(child.pid);
      try { child.kill("SIGKILL"); } catch {}
    }
    activeChildren.clear();
    if (win32) {
      if (win32.proc?.pid) killProcessTree(win32.proc.pid);
      await win32.close();
    }
    await serverCtx.close();
    for (const dir of [...activeTempDirs]) {
      for (let i = 0; i < 6; i += 1) {
        try {
          if (existsSync(dir)) rmSync(dir, { recursive: true, force: true });
          activeTempDirs.delete(dir);
          break;
        } catch {
          await sleep(150);
        }
      }
    }
  };
  const onSig = () => { void cleanupSignal().finally(() => process.exit(1)); };
  process.once("SIGINT", onSig);
  process.once("SIGTERM", onSig);

  const rawResults = [];
  const specs = [
    {
      key: "stock",
      arm: "stock_chrome",
      label: "Stock Chrome (Win32)",
      run: () => runWin32Arm({
        arm: "stock_chrome",
        label: "Stock Chrome (Win32)",
        binPath: opts.stockChrome,
        isShardX: false,
        urlBase: serverCtx.baseUrl,
        serverCtx,
        activeChildren,
        activeTempDirs,
        win32,
      }),
    },
    {
      key: "a1",
      arm: "runner_bug",
      label: "A1: runner_bug",
      run: () => runCdpArm({
        arm: "runner_bug",
        label: "A1: runner_bug",
        binPath: opts.shardx,
        isShardX: true,
        urlBase: serverCtx.baseUrl,
        serverCtx,
        activeChildren,
        activeTempDirs,
        drive: driveArmA1,
      }),
    },
    {
      key: "a2",
      arm: "stealth_motion",
      label: "A2: stealth_motion",
      run: () => runCdpArm({
        arm: "stealth_motion",
        label: "A2: stealth_motion",
        binPath: opts.shardx,
        isShardX: true,
        urlBase: serverCtx.baseUrl,
        serverCtx,
        activeChildren,
        activeTempDirs,
        drive: driveArmA2,
      }),
    },
    {
      key: "b",
      arm: "raw_cdp_input",
      label: "B: raw_cdp_input",
      run: () => runCdpArm({
        arm: "raw_cdp_input",
        label: "B: raw_cdp_input",
        binPath: opts.shardx,
        isShardX: true,
        urlBase: serverCtx.baseUrl,
        serverCtx,
        activeChildren,
        activeTempDirs,
        drive: driveArmB,
      }),
    },
    {
      key: "c",
      arm: "zero_cdp_win32",
      label: "C: zero_cdp_win32",
      run: () => runWin32Arm({
        arm: "zero_cdp_win32",
        label: "C: zero_cdp_win32",
        binPath: opts.shardx,
        isShardX: true,
        urlBase: serverCtx.baseUrl,
        serverCtx,
        activeChildren,
        activeTempDirs,
        win32,
      }),
    },
  ];

  try {
    for (const spec of specs) {
      if (!opts.arms.includes(spec.key)) continue;
      if ((spec.key === "stock" && !existsSync(opts.stockChrome)) ||
          (spec.key !== "stock" && !existsSync(opts.shardx))) {
        rawResults.push({ arm: spec.arm, label: spec.label, error: "binary_not_found" });
        continue;
      }
      try {
        const res = await spec.run();
        rawResults.push(res);
      } catch (err) {
        rawResults.push({ arm: spec.arm, label: spec.label, error: err instanceof Error ? err.message : String(err) });
      }
    }

    const stockReport = rawResults.find((r) => r.arm === "stock_chrome" && r.report)?.report;
    const baselineDomTimingMs = Number(stockReport?.domTimingMs ?? 0);

    const evaluated = rawResults.map((r) => {
      if (r.error) return r;
      return {
        arm: r.arm,
        label: r.label,
        metrics: evaluateTelemetry(r.report, baselineDomTimingMs),
      };
    });

    const markdown = formatMarkdownTable(evaluated);
    const recommendation = buildRecommendation(evaluated);

    console.log("\n### Localhost Control Bakeoff Results\n");
    console.log(markdown);
    console.log("\n### Empirical Findings & Recommendation\n");
    console.log(recommendation);

    if (opts.jsonOut) {
      const payload = {
        timestamp: new Date().toISOString(),
        localhostOnly: true,
        shardxBin: opts.shardx,
        stockChromeBin: opts.stockChrome,
        baselineDomTimingMs,
        results: evaluated,
        recommendation,
      };
      writeFileSync(resolve(opts.jsonOut), JSON.stringify(payload, null, 2));
      console.log(`\nWrote JSON report to ${resolve(opts.jsonOut)}`);
    }

    return evaluated;
  } finally {
    process.removeListener("SIGINT", onSig);
    process.removeListener("SIGTERM", onSig);
    for (const child of activeChildren) {
      killProcessTree(child.pid);
    }
    activeChildren.clear();
    if (win32) await win32.close();
    await serverCtx.close();
    for (const dir of [...activeTempDirs]) {
      try {
        if (existsSync(dir)) rmSync(dir, { recursive: true, force: true });
      } catch {}
      activeTempDirs.delete(dir);
    }
  }
}

const isMain =
  Boolean(process.argv[1]) &&
  import.meta.url === pathToFileURL(resolve(process.argv[1])).href;

if (isMain) {
  runBakeoff().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
