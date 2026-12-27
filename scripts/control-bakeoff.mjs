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
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, posix as posixPath, resolve, win32 as win32Path } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);
const REPO_ROOT = resolve(__dirname, "..");

function resolveWorktreeMainRepoRoot(repoRoot) {
  const dotGit = join(repoRoot, ".git");
  try {
    if (!existsSync(dotGit) || !statSync(dotGit).isFile()) return null;
    const raw = readFileSync(dotGit, "utf8");
    const match = raw.match(/^\s*gitdir:\s*(.+?)\s*$/m);
    if (!match) return null;
    const gitDir = resolve(repoRoot, match[1]);
    const normalized = gitDir.replace(/\\/g, "/");
    const wtIdx = normalized.lastIndexOf("/.git/worktrees/");
    if (wtIdx <= 0) return null;
    return resolve(gitDir.slice(0, wtIdx));
  } catch {
    return null;
  }
}

let _nodeSdkPromise = null;
async function loadNodeSdk() {
  if (!_nodeSdkPromise) {
    _nodeSdkPromise = (async () => {
      const candidates = [];
      if (process.env.SHARDX_NODE_SDK && process.env.SHARDX_NODE_SDK.trim()) {
        candidates.push(resolve(process.env.SHARDX_NODE_SDK.trim()));
      }
      candidates.push(join(REPO_ROOT, "sdks", "node", "dist", "index.js"));
      const mainRoot = resolveWorktreeMainRepoRoot(REPO_ROOT);
      if (mainRoot && mainRoot !== REPO_ROOT) {
        candidates.push(join(mainRoot, "sdks", "node", "dist", "index.js"));
      }
      let lastErr = null;
      for (const candidate of candidates) {
        if (!existsSync(candidate)) continue;
        try {
          return await import(pathToFileURL(candidate).href);
        } catch (err) {
          lastErr = err;
        }
      }
      try {
        return await import("../sdks/node/dist/index.js");
      } catch (err) {
        lastErr = lastErr || err;
        _nodeSdkPromise = null;
        throw new Error(
          `Unable to load ../sdks/node/dist/index.js (${lastErr?.message || lastErr}). Run: npm --prefix sdks/node run build`,
        );
      }
    })();
  }
  return _nodeSdkPromise;
}

// ---------------------------------------------------------------------------
// Cross-Platform Portable Binary Discovery
// ---------------------------------------------------------------------------

/**
 * Return ordered candidate paths for the ShardX engine binary on a given OS.
 * @param {{ env?: Record<string, string | undefined>, platform?: string, homeDir?: string }} [opts]
 * @returns {string[]}
 */
export function getShardxCandidates(opts = {}) {
  const env = opts.env ?? process.env;
  const platform = opts.platform ?? process.platform;
  const home = opts.homeDir ?? homedir();
  const candidates = [];

  if (env.SHARDX_BIN && env.SHARDX_BIN.trim()) {
    candidates.push(env.SHARDX_BIN.trim());
  }

  if (platform === "win32") {
    const userProfile = env.USERPROFILE || home;
    const localAppData = env.LOCALAPPDATA || win32Path.join(userProfile, "AppData", "Local");
    const appData = env.APPDATA || win32Path.join(userProfile, "AppData", "Roaming");
    candidates.push(
      win32Path.join(localAppData, "shardx-launcher", "runtime", "ShardX-Windows", "chrome.exe"),
      win32Path.join(appData, "shardx-launcher", "runtime", "ShardX-Windows", "chrome.exe"),
      win32Path.join(localAppData, "shardx-sdk", "ShardX-Windows", "chrome.exe"),
      win32Path.join(userProfile, "Downloads", "ShardBrowser-Full-win-x64", "runtime", "ShardX-Windows", "chrome.exe"),
      win32Path.join(userProfile, "Downloads", "ShardX-Windows", "chrome.exe"),
    );
  } else if (platform === "darwin") {
    const userHome = env.HOME || home;
    candidates.push(
      posixPath.join(
        userHome,
        "Library",
        "Application Support",
        "shardx-launcher",
        "runtime",
        "ShardX-Mac-arm64",
        "ShardX.app",
        "Contents",
        "MacOS",
        "ShardX",
      ),
      posixPath.join(
        userHome,
        "Library",
        "Application Support",
        "shardx-sdk",
        "ShardX-Mac-arm64",
        "ShardX.app",
        "Contents",
        "MacOS",
        "ShardX",
      ),
    );
  } else {
    const userHome = env.HOME || home;
    const xdgData = env.XDG_DATA_HOME || posixPath.join(userHome, ".local", "share");
    const xdgConfig = env.XDG_CONFIG_HOME || posixPath.join(userHome, ".config");
    const xdgCache = env.XDG_CACHE_HOME || posixPath.join(userHome, ".cache");
    candidates.push(
      posixPath.join(xdgData, "shardx-launcher", "runtime", "ShardX-Linux", "chrome"),
      posixPath.join(userHome, ".local", "share", "shardx-launcher", "runtime", "ShardX-Linux", "chrome"),
      posixPath.join(xdgConfig, "shardx-launcher", "runtime", "ShardX-Linux", "chrome"),
      posixPath.join(xdgCache, "shardx-sdk", "ShardX-Linux", "chrome"),
    );
  }

  return [...new Set(candidates)];
}

/**
 * Auto-discover the ShardX binary across env override and standard OS locations.
 * Honors explicit `SHARDX_BIN` immediately; otherwise returns the first existing
 * candidate path, falling back to the primary platform runtime path.
 * @param {{ env?: Record<string, string | undefined>, platform?: string, homeDir?: string, exists?: (p: string) => boolean }} [opts]
 * @returns {string}
 */
export function discoverShardxBinary(opts = {}) {
  const env = opts.env ?? process.env;
  if (env.SHARDX_BIN && env.SHARDX_BIN.trim()) {
    return env.SHARDX_BIN.trim();
  }
  const exists = opts.exists ?? existsSync;
  const candidates = getShardxCandidates(opts);
  for (const candidate of candidates) {
    try {
      if (exists(candidate)) return candidate;
    } catch {
      // ignore fs permission errors during discovery
    }
  }
  return candidates[0] ?? "";
}

/**
 * Return ordered candidate paths for Stock Google Chrome / Chromium on a given OS.
 * @param {{ env?: Record<string, string | undefined>, platform?: string, homeDir?: string }} [opts]
 * @returns {string[]}
 */
export function getStockChromeCandidates(opts = {}) {
  const env = opts.env ?? process.env;
  const platform = opts.platform ?? process.platform;
  const home = opts.homeDir ?? homedir();
  const candidates = [];

  if (env.STOCK_CHROME_BIN && env.STOCK_CHROME_BIN.trim()) {
    candidates.push(env.STOCK_CHROME_BIN.trim());
  }

  if (platform === "win32") {
    const programFiles = env.PROGRAMFILES || "C:\\Program Files";
    const programFilesX86 = env["PROGRAMFILES(X86)"] || "C:\\Program Files (x86)";
    const userProfile = env.USERPROFILE || home;
    const localAppData = env.LOCALAPPDATA || win32Path.join(userProfile, "AppData", "Local");
    candidates.push(
      win32Path.join(programFiles, "Google", "Chrome", "Application", "chrome.exe"),
      win32Path.join(programFilesX86, "Google", "Chrome", "Application", "chrome.exe"),
      win32Path.join(localAppData, "Google", "Chrome", "Application", "chrome.exe"),
    );
  } else if (platform === "darwin") {
    candidates.push(
      "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
      posixPath.join(env.HOME || home, "Applications", "Google Chrome.app", "Contents", "MacOS", "Google Chrome"),
    );
  } else {
    candidates.push(
      "/usr/bin/google-chrome",
      "/usr/bin/google-chrome-stable",
      "/usr/bin/chromium",
      "/usr/bin/chromium-browser",
    );
  }

  return [...new Set(candidates)];
}

/**
 * Auto-discover the Stock Chrome binary across env override and standard OS locations.
 * @param {{ env?: Record<string, string | undefined>, platform?: string, homeDir?: string, exists?: (p: string) => boolean }} [opts]
 * @returns {string}
 */
export function discoverStockChromeBinary(opts = {}) {
  const env = opts.env ?? process.env;
  if (env.STOCK_CHROME_BIN && env.STOCK_CHROME_BIN.trim()) {
    return env.STOCK_CHROME_BIN.trim();
  }
  const exists = opts.exists ?? existsSync;
  const candidates = getStockChromeCandidates(opts);
  for (const candidate of candidates) {
    try {
      if (exists(candidate)) return candidate;
    } catch {
      // ignore fs permission errors during discovery
    }
  }
  return candidates[0] ?? "";
}

export const DEFAULT_SHARDX_BIN = discoverShardxBinary();
export const DEFAULT_STOCK_CHROME_BIN = discoverStockChromeBinary();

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

function round1(n) {
  return Number.isFinite(n) ? Math.round(n * 10) / 10 : 0;
}

function round3(n) {
  return Number.isFinite(n) ? Math.round(n * 1000) / 1000 : 0;
}

function round4(n) {
  return Number.isFinite(n) ? Math.round(n * 10000) / 10000 : 0;
}

function clamp(v, lo, hi) {
  return Math.min(Math.max(v, lo), hi);
}

function meanOf(arr) {
  if (!arr.length) return 0;
  return arr.reduce((a, b) => a + b, 0) / arr.length;
}

function stdOf(arr, m = meanOf(arr)) {
  if (!arr.length) return 0;
  const v = arr.reduce((acc, x) => acc + (x - m) * (x - m), 0) / arr.length;
  return Math.sqrt(Math.max(0, v));
}

function shannonEntropyBits(counts) {
  let total = 0;
  for (const c of counts) {
    if (c > 0) total += c;
  }
  if (total <= 0) return 0;
  let h = 0;
  for (const c of counts) {
    if (c <= 0) continue;
    const p = c / total;
    h -= p * Math.log2(p);
  }
  return h;
}

/**
 * Expand high-resolution `coalesced` sub-samples (when present) and split
 * pointer samples into contiguous strokes separated by idle pauses.
 *
 * @param {Array<{ x: number, y: number, t: number, coalesced?: Array<{ x: number, y: number, t: number }> }>} pointerMoves
 * @param {{ pauseThresholdMs?: number, minPoints?: number, minChordPx?: number, minDurationMs?: number, expandCoalesced?: boolean }} [opts]
 */
export function segmentPointerStrokes(pointerMoves, opts = {}) {
  const pauseThresholdMs = opts.pauseThresholdMs ?? 80;
  const minPoints = opts.minPoints ?? 4;
  const minChordPx = opts.minChordPx ?? 10;
  const minDurationMs = opts.minDurationMs ?? 0;
  const expandCoalesced = opts.expandCoalesced ?? true;

  const raw = Array.isArray(pointerMoves) ? pointerMoves : [];
  const points = [];

  for (const m of raw) {
    if (!m || typeof m !== "object") continue;
    if (expandCoalesced && Array.isArray(m.coalesced) && m.coalesced.length > 0) {
      const sub = m.coalesced
        .map((c) => ({ x: Number(c?.x), y: Number(c?.y), t: Number(c?.t) }))
        .filter((c) => Number.isFinite(c.x) && Number.isFinite(c.y) && Number.isFinite(c.t))
        .sort((a, b) => a.t - b.t);
      if (sub.length > 0) {
        for (const c of sub) points.push(c);
        continue;
      }
    }
    const x = Number(m.x ?? m.clientX);
    const y = Number(m.y ?? m.clientY);
    const t = Number(m.t ?? m.timeStamp);
    if (Number.isFinite(x) && Number.isFinite(y) && Number.isFinite(t)) {
      points.push({ x, y, t });
    }
  }

  if (points.length === 0) return [];

  // Deduplicate identical timestamps / ignore out-of-order regressions within stream
  const clean = [points[0]];
  for (let i = 1; i < points.length; i += 1) {
    const pt = points[i];
    const prev = clean[clean.length - 1];
    if (pt.t < prev.t) continue;
    if (pt.t - prev.t <= 1e-6) {
      clean[clean.length - 1] = pt;
    } else {
      clean.push(pt);
    }
  }

  const strokes = [];
  let cur = [clean[0]];
  for (let i = 1; i < clean.length; i += 1) {
    const dt = clean[i].t - clean[i - 1].t;
    if (dt > pauseThresholdMs) {
      strokes.push(cur);
      cur = [clean[i]];
    } else {
      cur.push(clean[i]);
    }
  }
  if (cur.length > 0) strokes.push(cur);

  return strokes.filter((s) => {
    if (s.length < minPoints) return false;
    const dur = s[s.length - 1].t - s[0].t;
    if (dur <= 0 || dur < minDurationMs) return false;
    const chord = Math.hypot(s[s.length - 1].x - s[0].x, s[s.length - 1].y - s[0].y);
    return chord >= minChordPx;
  });
}

function smoothSeries(vals) {
  const n = vals.length;
  if (n < 3) return [...vals];
  if (n >= 7) {
    const out = new Array(n);
    for (let i = 0; i < n; i += 1) {
      const v0 = vals[Math.max(0, i - 2)];
      const v1 = vals[Math.max(0, i - 1)];
      const v2 = vals[i];
      const v3 = vals[Math.min(n - 1, i + 1)];
      const v4 = vals[Math.min(n - 1, i + 2)];
      out[i] = 0.1 * v0 + 0.2 * v1 + 0.4 * v2 + 0.2 * v3 + 0.1 * v4;
    }
    return out;
  }
  const out = new Array(n);
  for (let i = 0; i < n; i += 1) {
    const prev = vals[Math.max(0, i - 1)];
    const curr = vals[i];
    const next = vals[Math.min(n - 1, i + 1)];
    out[i] = 0.25 * prev + 0.5 * curr + 0.25 * next;
  }
  return out;
}

function detrendQuadratic(ys) {
  const n = ys.length;
  if (n < 3) return ys.map(() => 0);
  // Least-squares fit y(u) = c0 + c1*u + c2*u^2 on u in [0, 1]
  let s0 = 0; let s1 = 0; let s2 = 0; let s3 = 0; let s4 = 0;
  let b0 = 0; let b1 = 0; let b2 = 0;
  for (let i = 0; i < n; i += 1) {
    const u = i / (n - 1);
    const u2 = u * u;
    const y = ys[i];
    s0 += 1;
    s1 += u;
    s2 += u2;
    s3 += u2 * u;
    s4 += u2 * u2;
    b0 += y;
    b1 += u * y;
    b2 += u2 * y;
  }
  // Solve 3x3 symmetric normal equations via Gaussian elimination with pivoting
  const A = [
    [s0, s1, s2, b0],
    [s1, s2, s3, b1],
    [s2, s3, s4, b2],
  ];
  for (let col = 0; col < 3; col += 1) {
    let pivotRow = col;
    for (let r = col + 1; r < 3; r += 1) {
      if (Math.abs(A[r][col]) > Math.abs(A[pivotRow][col])) pivotRow = r;
    }
    if (Math.abs(A[pivotRow][col]) < 1e-12) {
      const m = meanOf(ys);
      return ys.map((y) => y - m);
    }
    if (pivotRow !== col) {
      const tmp = A[col];
      A[col] = A[pivotRow];
      A[pivotRow] = tmp;
    }
    const pivot = A[col][col];
    for (let r = col + 1; r < 3; r += 1) {
      const f = A[r][col] / pivot;
      for (let c = col; c < 4; c += 1) A[r][c] -= f * A[col][c];
    }
  }
  const c2 = A[2][3] / A[2][2];
  const c1 = (A[1][3] - A[1][2] * c2) / A[1][1];
  const c0 = (A[0][3] - A[0][1] * c1 - A[0][2] * c2) / A[0][0];

  const residuals = new Array(n);
  for (let i = 0; i < n; i += 1) {
    const u = i / (n - 1);
    residuals[i] = ys[i] - (c0 + c1 * u + c2 * u * u);
  }
  return residuals;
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
 * Evaluate pointer velocity profile across strokes:
 * - `peakVelocityTimeRatio`: normalized time of peak speed (human Sigma-Lognormal ~0.25-0.48;
 *   symmetric cubic/sine splines or flat constant-velocity bots center around ~0.50).
 * - `jerkSmoothness` & `logDimensionlessJerk`: Hogan-Sternad dimensionless jerk smoothness.
 * - `constantVelocityStreakRatio`: longest consecutive run of constant-speed segments / total pairs.
 *
 * @param {Array<{ x: number, y: number, t: number, coalesced?: Array<{ x: number, y: number, t: number }> }>} pointerMoves
 */
export function evaluateVelocityProfile(pointerMoves) {
  const strokes = segmentPointerStrokes(pointerMoves, { minPoints: 4, minChordPx: 10 });
  if (strokes.length === 0) {
    return {
      strokeCount: 0,
      peakVelocityTimeRatio: 0,
      peakToMeanRatio: 0,
      constantVelocityStreakRatio: 1,
      dimensionlessJerk: 0,
      logDimensionlessJerk: 0,
      jerkSmoothness: 0,
      isHumanLikePeak: false,
      anomaly: true,
      reason: "no_strokes",
    };
  }

  const peakRatios = [];
  const peakToMeans = [];
  const constStreaks = [];
  const djs = [];
  const smoothnesses = [];

  for (const stroke of strokes) {
    const t0 = stroke[0].t;
    const duration = stroke[stroke.length - 1].t - t0;
    if (duration <= 0) continue;

    const speeds = [];
    const tMids = [];
    const dtSecs = [];
    // Accumulate micro-intervals (< 2ms, e.g. sub-ms coalesced bursts) before differentiating
    // so speed and jerk are evaluated at physiological temporal granularity.
    let segStartIdx = 0;
    for (let i = 1; i < stroke.length; i += 1) {
      const dtMs = stroke[i].t - stroke[segStartIdx].t;
      if (dtMs < 2.0 && i < stroke.length - 1) continue;
      if (dtMs <= 0.05) {
        segStartIdx = i;
        continue;
      }
      const ds = Math.hypot(stroke[i].x - stroke[segStartIdx].x, stroke[i].y - stroke[segStartIdx].y);
      speeds.push((ds / dtMs) * 1000);
      tMids.push((stroke[i].t + stroke[segStartIdx].t) * 0.5);
      dtSecs.push(dtMs / 1000);
      segStartIdx = i;
    }
    if (speeds.length < 3) continue;

    // Constant-velocity streak ratio on raw moving segments
    const movingSpeeds = speeds.filter((v) => v > 1);
    let maxConstRun = 0;
    let curRun = 0;
    for (let i = 1; i < movingSpeeds.length; i += 1) {
      const prev = movingSpeeds[i - 1];
      const curr = movingSpeeds[i];
      const tol = Math.max(1e-6, 0.025 * Math.max(prev, curr));
      if (Math.abs(curr - prev) <= tol) {
        curRun += 1;
        if (curRun > maxConstRun) maxConstRun = curRun;
      } else {
        curRun = 0;
      }
    }
    const streakRatio = movingSpeeds.length >= 2 ? maxConstRun / (movingSpeeds.length - 1) : 1;
    constStreaks.push(streakRatio);

    const smoothV = smoothSeries(speeds);
    const vMax = Math.max(...smoothV);
    const vMean = meanOf(smoothV);
    const p2m = vMean > 1e-6 ? vMax / vMean : 0;
    peakToMeans.push(p2m);

    // Average normalized time across the peak plateau (>= 97% of vMax),
    // which naturally places flat constant-velocity profiles at ~0.50.
    let peakTSum = 0;
    let peakCount = 0;
    for (let i = 0; i < smoothV.length; i += 1) {
      if (vMax > 0 && smoothV[i] >= vMax * 0.97) {
        peakTSum += (tMids[i] - t0) / duration;
        peakCount += 1;
      }
    }
    const peakRatio = peakCount > 0 ? peakTSum / peakCount : 0.5;
    peakRatios.push(peakRatio);

    // Dimensionless jerk on smoothed velocity profile
    const accels = [];
    const accelTimes = [];
    for (let i = 1; i < smoothV.length; i += 1) {
      const dt = Math.max(1e-4, (tMids[i] - tMids[i - 1]) / 1000);
      accels.push((smoothV[i] - smoothV[i - 1]) / dt);
      accelTimes.push((tMids[i] + tMids[i - 1]) * 0.5);
    }
    let isj = 0;
    for (let i = 1; i < accels.length; i += 1) {
      const dt = Math.max(1e-4, (accelTimes[i] - accelTimes[i - 1]) / 1000);
      const jerk = (accels[i] - accels[i - 1]) / dt;
      isj += jerk * jerk * dt;
    }
    const durSec = duration / 1000;
    const dj = vMax > 1e-6 ? ((durSec ** 3) / (vMax * vMax)) * isj : 0;
    djs.push(dj);

    // Zero jerk = flat/linear robotic sweep; very high DJ = erratic teleport/jitter.
    let smoothness = 0;
    if (dj >= 1.0) {
      const ldlj = -Math.log(dj);
      smoothness = clamp(1 - Math.max(0, -ldlj - 4.5) / 14, 0, 1);
    }
    smoothnesses.push(smoothness);
  }

  if (peakRatios.length === 0) {
    return {
      strokeCount: 0,
      peakVelocityTimeRatio: 0,
      peakToMeanRatio: 0,
      constantVelocityStreakRatio: 1,
      dimensionlessJerk: 0,
      logDimensionlessJerk: 0,
      jerkSmoothness: 0,
      isHumanLikePeak: false,
      anomaly: true,
      reason: "insufficient_velocity_samples",
    };
  }

  const peakVelocityTimeRatio = meanOf(peakRatios);
  const peakToMeanRatio = meanOf(peakToMeans);
  const constantVelocityStreakRatio = meanOf(constStreaks);
  const dimensionlessJerk = meanOf(djs);
  const logDimensionlessJerk = dimensionlessJerk > 1e-9 ? -Math.log(dimensionlessJerk) : 0;
  const jerkSmoothness = meanOf(smoothnesses);
  const isHumanLikePeak =
    peakVelocityTimeRatio >= 0.22 &&
    peakVelocityTimeRatio <= 0.485 &&
    peakToMeanRatio >= 1.2;

  let reason = null;
  if (constantVelocityStreakRatio >= 0.55) reason = "constant_velocity_bot";
  else if (peakToMeanRatio < 1.15) reason = "flat_velocity_profile";
  else if (peakVelocityTimeRatio < 0.18 || peakVelocityTimeRatio > 0.495) reason = "symmetric_or_late_peak";
  else if (dimensionlessJerk < 1.0) reason = "zero_jerk_linear_bot";
  else if (jerkSmoothness < 0.15) reason = "excessive_jerk";

  return {
    strokeCount: peakRatios.length,
    peakVelocityTimeRatio: round3(peakVelocityTimeRatio),
    peakToMeanRatio: round3(peakToMeanRatio),
    constantVelocityStreakRatio: round3(constantVelocityStreakRatio),
    dimensionlessJerk: round3(dimensionlessJerk),
    logDimensionlessJerk: round3(logDimensionlessJerk),
    jerkSmoothness: round3(jerkSmoothness),
    isHumanLikePeak,
    anomaly: reason !== null,
    reason,
  };
}

/**
 * Evaluate pointer path geometry across strokes:
 * - `straightnessEfficiency`: actual arc length / chord length (>1.005 for real curved
 *   human strokes vs 1.000 for straight-line bots).
 * - `curvatureSignChanges`, `curvatureSignChangeRate`, and `curvatureEntropy` (Shannon bits)
 *   computed over discrete turning angles along moving steps.
 *
 * @param {Array<{ x: number, y: number, t: number, coalesced?: Array<{ x: number, y: number, t: number }> }>} pointerMoves
 */
export function evaluatePathGeometry(pointerMoves) {
  const strokes = segmentPointerStrokes(pointerMoves, { minPoints: 4, minChordPx: 15 });
  if (strokes.length === 0) {
    return {
      strokeCount: 0,
      straightnessEfficiency: 1,
      straightnessRatio: 1,
      maxLateralDeviationPx: 0,
      curvatureSignChanges: 0,
      curvatureSignChangeRate: 0,
      curvatureEntropy: 0,
      isStraightLineBot: true,
      anomaly: true,
      reason: "no_strokes",
    };
  }

  const efficiencies = [];
  const maxLats = [];
  const signChangeRates = [];
  let totalSignChanges = 0;
  const entropies = [];

  // 11 symmetric turning-angle bins (radians) distinguishing straight lines from curved paths
  const binEdges = [-0.6, -0.35, -0.15, -0.05, -0.005, 0.005, 0.05, 0.15, 0.35, 0.6];
  const binIndex = (angle) => {
    for (let b = 0; b < binEdges.length; b += 1) {
      if (angle < binEdges[b]) return b;
    }
    return binEdges.length;
  };

  for (const stroke of strokes) {
    const p0 = stroke[0];
    const pN = stroke[stroke.length - 1];
    const chord = Math.hypot(pN.x - p0.x, pN.y - p0.y);
    if (chord < 15) continue;

    let arc = 0;
    const ux = (pN.x - p0.x) / chord;
    const uy = (pN.y - p0.y) / chord;
    const px = -uy;
    const py = ux;

    let maxLat = 0;
    const stepVecs = [];
    for (let i = 1; i < stroke.length; i += 1) {
      const dx = stroke[i].x - stroke[i - 1].x;
      const dy = stroke[i].y - stroke[i - 1].y;
      const ds = Math.hypot(dx, dy);
      arc += ds;
      if (ds >= 0.25) stepVecs.push({ dx, dy });

      const lat = Math.abs((stroke[i].x - p0.x) * px + (stroke[i].y - p0.y) * py);
      if (lat > maxLat) maxLat = lat;
    }

    efficiencies.push(arc / chord);
    maxLats.push(maxLat);

    const angles = [];
    for (let i = 1; i < stepVecs.length; i += 1) {
      const a = stepVecs[i - 1];
      const b = stepVecs[i];
      const cross = a.dx * b.dy - a.dy * b.dx;
      const dot = a.dx * b.dx + a.dy * b.dy;
      angles.push(Math.atan2(cross, dot));
    }

    let signChanges = 0;
    let prevSign = 0;
    const binCounts = new Array(binEdges.length + 1).fill(0);
    for (const ang of angles) {
      binCounts[binIndex(ang)] += 1;
      const s = Math.abs(ang) < 1e-4 ? 0 : ang > 0 ? 1 : -1;
      if (s !== 0) {
        if (prevSign !== 0 && s !== prevSign) signChanges += 1;
        prevSign = s;
      }
    }
    totalSignChanges += signChanges;
    signChangeRates.push(angles.length >= 2 ? signChanges / (angles.length - 1) : 0);
    entropies.push(shannonEntropyBits(binCounts));
  }

  if (efficiencies.length === 0) {
    return {
      strokeCount: 0,
      straightnessEfficiency: 1,
      straightnessRatio: 1,
      maxLateralDeviationPx: 0,
      curvatureSignChanges: 0,
      curvatureSignChangeRate: 0,
      curvatureEntropy: 0,
      isStraightLineBot: true,
      anomaly: true,
      reason: "no_strokes",
    };
  }

  const straightnessEfficiency = meanOf(efficiencies);
  const maxLateralDeviationPx = meanOf(maxLats);
  const curvatureSignChangeRate = meanOf(signChangeRates);
  const curvatureEntropy = meanOf(entropies);
  const isStraightLineBot = straightnessEfficiency <= 1.003 && maxLateralDeviationPx < 1.5;

  let reason = null;
  if (isStraightLineBot) reason = "straight_line_bot";
  else if (straightnessEfficiency <= 1.005) reason = "low_path_curvature";
  else if (curvatureEntropy < 0.25) reason = "zero_curvature_entropy";

  return {
    strokeCount: efficiencies.length,
    straightnessEfficiency: round4(straightnessEfficiency),
    straightnessRatio: round4(straightnessEfficiency),
    maxLateralDeviationPx: round3(maxLateralDeviationPx),
    curvatureSignChanges: totalSignChanges,
    curvatureSignChangeRate: round3(curvatureSignChangeRate),
    curvatureEntropy: round3(curvatureEntropy),
    isStraightLineBot,
    anomaly: reason !== null,
    reason,
  };
}

/**
 * Evaluate physiological hand tremor in the 8-14 Hz band via discrete DFT on
 * quadratically detrended lateral residuals for strokes >= 150ms.
 *
 * @param {Array<{ x: number, y: number, t: number, coalesced?: Array<{ x: number, y: number, t: number }> }>} pointerMoves
 */
export function evaluateTremorBand(pointerMoves) {
  const strokes = segmentPointerStrokes(pointerMoves, {
    minPoints: 8,
    minChordPx: 15,
    minDurationMs: 150,
  });

  if (strokes.length === 0) {
    return {
      eligibleStrokeCount: 0,
      tremorEnergyRatio: 0,
      dominantFreqHz: 0,
      residualRmsPx: 0,
      hasPhysiologicalTremor: false,
      anomaly: true,
      reason: "no_eligible_strokes_ge_150ms",
    };
  }

  const energyRatios = [];
  const domFreqs = [];
  const rmsList = [];

  for (const stroke of strokes) {
    const p0 = stroke[0];
    const pN = stroke[stroke.length - 1];
    const t0 = p0.t;
    const durationMs = pN.t - t0;
    const chord = Math.hypot(pN.x - p0.x, pN.y - p0.y);
    if (durationMs < 150 || chord < 15) continue;

    const ux = (pN.x - p0.x) / chord;
    const uy = (pN.y - p0.y) / chord;
    const px = -uy;
    const py = ux;

    const ts = stroke.map((p) => p.t - t0);
    const lats = stroke.map((p) => (p.x - p0.x) * px + (p.y - p0.y) * py);

    const rawDts = [];
    for (let i = 1; i < ts.length; i += 1) {
      const d = ts[i] - ts[i - 1];
      if (d > 0.1) rawDts.push(d);
    }
    rawDts.sort((a, b) => a - b);
    const medianDt = rawDts.length > 0 ? rawDts[Math.floor(rawDts.length / 2)] : 8;
    // Uniform resampling step: 4..10ms (100..250 Hz -> Nyquist 50..125 Hz >> 14 Hz)
    const dtMs = clamp(Math.round(medianDt), 4, 10);
    const fs = 1000 / dtMs;
    const nSamples = Math.min(400, Math.floor(durationMs / dtMs) + 1);
    if (nSamples < 16) continue;

    // Linear interpolation onto uniform time grid
    const uniformLat = new Array(nSamples);
    let cursor = 0;
    for (let i = 0; i < nSamples; i += 1) {
      const targetT = Math.min(durationMs, i * dtMs);
      while (cursor + 1 < ts.length - 1 && ts[cursor + 1] < targetT) {
        cursor += 1;
      }
      const tA = ts[cursor];
      const tB = ts[cursor + 1] ?? tA;
      const span = tB - tA;
      if (span <= 1e-6) {
        uniformLat[i] = lats[cursor];
      } else {
        const alpha = clamp((targetT - tA) / span, 0, 1);
        uniformLat[i] = lats[cursor] + alpha * (lats[cursor + 1] - lats[cursor]);
      }
    }

    // Quadratically detrend macroscopic bow so low-frequency arc doesn't drown 8-14 Hz tremor
    const residual = detrendQuadratic(uniformLat);
    const rms = Math.sqrt(meanOf(residual.map((r) => r * r)));
    rmsList.push(rms);

    if (rms < 1e-4) {
      energyRatios.push(0);
      domFreqs.push(0);
      continue;
    }

    // Hann window + zero-pad to ~1 Hz bin resolution for clean 8-14 Hz spectral estimation
    const nFft = Math.max(nSamples, Math.min(512, Math.round(fs)));
    const windowed = new Array(nFft).fill(0);
    for (let i = 0; i < nSamples; i += 1) {
      const w = 0.5 * (1 - Math.cos((2 * Math.PI * i) / (nSamples - 1)));
      windowed[i] = residual[i] * w;
    }

    const half = Math.floor(nFft / 2);
    let tremorEnergy = 0;
    let totalAcEnergy = 0;
    let bestPower = -1;
    let bestFreq = 0;

    for (let k = 1; k <= half; k += 1) {
      const freq = (k * fs) / nFft;
      if (freq > fs / 2) break;
      let re = 0;
      let im = 0;
      const omega = (-2 * Math.PI * k) / nFft;
      for (let n = 0; n < nSamples; n += 1) {
        const ang = omega * n;
        re += windowed[n] * Math.cos(ang);
        im += windowed[n] * Math.sin(ang);
      }
      const power = re * re + im * im;
      if (freq >= 1.0 && freq <= Math.min(45.0, fs / 2)) {
        totalAcEnergy += power;
        if (power > bestPower) {
          bestPower = power;
          bestFreq = freq;
        }
      }
      if (freq >= 8.0 && freq <= 14.0) {
        tremorEnergy += power;
      }
    }

    energyRatios.push(totalAcEnergy > 1e-12 ? tremorEnergy / totalAcEnergy : 0);
    domFreqs.push(bestFreq);
  }

  if (energyRatios.length === 0) {
    return {
      eligibleStrokeCount: 0,
      tremorEnergyRatio: 0,
      dominantFreqHz: 0,
      residualRmsPx: 0,
      hasPhysiologicalTremor: false,
      anomaly: true,
      reason: "no_eligible_strokes_ge_150ms",
    };
  }

  const tremorEnergyRatio = meanOf(energyRatios);
  const dominantFreqHz = meanOf(domFreqs);
  const residualRmsPx = meanOf(rmsList);
  const hasPhysiologicalTremor = residualRmsPx >= 0.06 && tremorEnergyRatio >= 0.14;

  let reason = null;
  if (residualRmsPx < 0.05) reason = "zero_lateral_residual";
  else if (tremorEnergyRatio < 0.14) reason = "weak_tremor_band_energy";

  return {
    eligibleStrokeCount: energyRatios.length,
    tremorEnergyRatio: round3(tremorEnergyRatio),
    dominantFreqHz: round3(dominantFreqHz),
    residualRmsPx: round3(residualRmsPx),
    hasPhysiologicalTremor,
    anomaly: reason !== null,
    reason,
  };
}

/**
 * Evaluate rich keystroke dynamics across `keydown`/`keyup` events:
 * - Hold duration mean/std (human ~50-130ms, non-zero variance)
 * - Inter-keystroke interval (IKI) & flight mean/std/skewness
 * - Shannon entropy of 15ms-binned IKIs (catches fixed-sleep typing bots)
 * - `keydown`/`keyup` pairing integrity + `code`/`keyCode` completeness + `isTrusted`
 *
 * @param {Array<{ type: string, t?: number, key?: string, code?: string, keyCode?: number, repeat?: boolean, isTrusted?: boolean }>} keyEvents
 */
export function evaluateKeystrokeDynamics(keyEvents) {
  const raw = Array.isArray(keyEvents) ? keyEvents : [];
  const keys = raw.filter((e) => e && (e.type === "keydown" || e.type === "keyup"));

  if (keys.length === 0) {
    return {
      totalKeyEvents: 0,
      keydownCount: 0,
      keyupCount: 0,
      pairedCount: 0,
      unmatchedKeydowns: 0,
      unmatchedKeyups: 0,
      pairingIntegrityRatio: 0,
      codeCompleteness: 0,
      keyCodeCompleteness: 0,
      trustedRatio: 0,
      holdCount: 0,
      holdMeanMs: 0,
      holdStdMs: 0,
      holdMinMs: 0,
      holdMaxMs: 0,
      ikiCount: 0,
      ikiMeanMs: 0,
      ikiStdMs: 0,
      ikiSkewness: 0,
      ikiEntropyBits: 0,
      flightMeanMs: 0,
      flightStdMs: 0,
      rolloverCount: 0,
      anomaly: true,
      reasons: ["no_key_events"],
      reason: "no_key_events",
    };
  }

  let keydownCount = 0;
  let keyupCount = 0;
  let codePresent = 0;
  let keyCodePresent = 0;
  let trustedCount = 0;

  const openByKey = new Map();
  const keydownTimes = [];
  const holdDurations = [];
  const flightTimes = [];
  let lastKeyupTime = null;
  let pairedCount = 0;
  let unmatchedKeyups = 0;
  let rolloverCount = 0;

  for (const ev of keys) {
    if (typeof ev.code === "string" && ev.code.trim() !== "") codePresent += 1;
    if (typeof ev.keyCode === "number" && Number.isFinite(ev.keyCode) && ev.keyCode > 0) keyCodePresent += 1;
    if (ev.isTrusted !== false) trustedCount += 1;

    const t = Number(ev.t ?? ev.timeStamp);
    const keyId = (typeof ev.code === "string" && ev.code.trim()) ||
      (typeof ev.key === "string" && ev.key) ||
      (typeof ev.keyCode === "number" ? `kc:${ev.keyCode}` : "unknown");

    if (ev.type === "keydown") {
      if (ev.repeat === true) continue;
      keydownCount += 1;
      if (Number.isFinite(t)) {
        keydownTimes.push(t);
        if (lastKeyupTime !== null) {
          const flight = t - lastKeyupTime;
          if (flight < 5000) {
            flightTimes.push(flight);
            if (flight < 0) rolloverCount += 1;
          }
        }
        // Also detect rollover if another key is still held down
        if (openByKey.size > 0) {
          let hasOtherOpen = false;
          for (const [k, q] of openByKey.entries()) {
            if (k !== keyId && q.length > 0) {
              hasOtherOpen = true;
              break;
            }
          }
          if (hasOtherOpen && lastKeyupTime === null) rolloverCount += 1;
        }
        if (!openByKey.has(keyId)) openByKey.set(keyId, []);
        openByKey.get(keyId).push(t);
      }
    } else if (ev.type === "keyup") {
      keyupCount += 1;
      const queue = openByKey.get(keyId);
      if (queue && queue.length > 0) {
        const downT = queue.shift();
        pairedCount += 1;
        if (Number.isFinite(t) && Number.isFinite(downT)) {
          const hold = t - downT;
          if (hold >= 0 && hold < 5000) holdDurations.push(hold);
          lastKeyupTime = t;
        }
      } else {
        unmatchedKeyups += 1;
        if (Number.isFinite(t)) lastKeyupTime = t;
      }
    }
  }

  let unmatchedKeydowns = 0;
  for (const q of openByKey.values()) unmatchedKeydowns += q.length;

  const denomPairs = Math.max(keydownCount, keyupCount);
  const pairingIntegrityRatio = denomPairs > 0 ? pairedCount / denomPairs : 0;
  const codeCompleteness = codePresent / keys.length;
  const keyCodeCompleteness = keyCodePresent / keys.length;
  const trustedRatio = trustedCount / keys.length;

  const holdMeanMs = meanOf(holdDurations);
  const holdStdMs = stdOf(holdDurations, holdMeanMs);
  const holdMinMs = holdDurations.length > 0 ? Math.min(...holdDurations) : 0;
  const holdMaxMs = holdDurations.length > 0 ? Math.max(...holdDurations) : 0;

  const ikis = [];
  for (let i = 1; i < keydownTimes.length; i += 1) {
    const dt = keydownTimes[i] - keydownTimes[i - 1];
    if (Number.isFinite(dt) && dt >= 0 && dt < 5000) ikis.push(dt);
  }

  const ikiMeanMs = meanOf(ikis);
  const ikiStdMs = stdOf(ikis, ikiMeanMs);
  let ikiSkewness = 0;
  if (ikis.length >= 3 && ikiStdMs > 1e-6) {
    const m3 = ikis.reduce((acc, v) => acc + ((v - ikiMeanMs) ** 3), 0) / ikis.length;
    ikiSkewness = m3 / (ikiStdMs ** 3);
  }

  // Shannon entropy of 15ms-binned IKIs catches fixed-sleep typing bots cleanly
  const ikiBins = new Map();
  for (const dt of ikis) {
    const bin = Math.floor(dt / 15);
    ikiBins.set(bin, (ikiBins.get(bin) ?? 0) + 1);
  }
  const ikiEntropyBits = shannonEntropyBits([...ikiBins.values()]);

  const flightMeanMs = meanOf(flightTimes);
  const flightStdMs = stdOf(flightTimes, flightMeanMs);

  const reasons = [];
  if (codeCompleteness < 1.0) reasons.push("missing_key_code");
  if (keyCodeCompleteness < 1.0) reasons.push("missing_legacy_keycode");
  if (pairingIntegrityRatio < 0.9) reasons.push("broken_key_pairing");
  if (trustedRatio < 1.0) reasons.push("untrusted_key_events");
  if (holdDurations.length >= 2 && (holdMeanMs < 15 || holdMeanMs > 400)) {
    reasons.push("unnatural_hold_duration");
  }
  if (holdDurations.length >= 4 && holdStdMs < 2.0) {
    reasons.push("zero_variance_hold");
  }
  if (ikis.length >= 4 && (ikiStdMs < 3.0 || ikiEntropyBits < 1.0)) {
    reasons.push("robotic_fixed_iki");
  }

  return {
    totalKeyEvents: keys.length,
    keydownCount,
    keyupCount,
    pairedCount,
    unmatchedKeydowns,
    unmatchedKeyups,
    pairingIntegrityRatio: round3(pairingIntegrityRatio),
    codeCompleteness: round3(codeCompleteness),
    keyCodeCompleteness: round3(keyCodeCompleteness),
    trustedRatio: round3(trustedRatio),
    holdCount: holdDurations.length,
    holdMeanMs: round3(holdMeanMs),
    holdStdMs: round3(holdStdMs),
    holdMinMs: round3(holdMinMs),
    holdMaxMs: round3(holdMaxMs),
    ikiCount: ikis.length,
    ikiMeanMs: round3(ikiMeanMs),
    ikiStdMs: round3(ikiStdMs),
    ikiSkewness: round3(ikiSkewness),
    ikiEntropyBits: round3(ikiEntropyBits),
    flightMeanMs: round3(flightMeanMs),
    flightStdMs: round3(flightStdMs),
    rolloverCount,
    anomaly: reasons.length > 0,
    reasons,
    reason: reasons[0] ?? null,
  };
}

/**
 * Evaluate mouse-wheel scroll dynamics:
 * - Discrete detent magnitudes (±100 or ±120 px/delta, or ±3 lines in deltaMode=1)
 * - Non-uniform inter-event cadence (catches robotic fixed-interval scroll loops)
 * - `isTrusted === true`
 *
 * @param {Array<{ type?: string, t?: number, deltaX?: number, deltaY?: number, deltaMode?: number, isTrusted?: boolean }>} wheelEvents
 */
export function evaluateScrollDynamics(wheelEvents) {
  const raw = Array.isArray(wheelEvents) ? wheelEvents : [];
  const wheels = raw.filter(
    (e) => e && (e.type === "wheel" || (e.type === undefined && (e.deltaY !== undefined || e.deltaX !== undefined))),
  );

  if (wheels.length === 0) {
    return {
      wheelCount: 0,
      discreteDetentCount: 0,
      discreteDetentRatio: 0,
      uniqueMagnitudes: [],
      meanMagnitude: 0,
      trustedCount: 0,
      trustedRatio: 0,
      dtCount: 0,
      meanDtMs: 0,
      stdDtMs: 0,
      cvDt: 0,
      uniformCadence: false,
      anomaly: true,
      reasons: ["no_wheel_events"],
      reason: "no_wheel_events",
    };
  }

  let discreteDetentCount = 0;
  let trustedCount = 0;
  const magnitudes = [];

  for (const ev of wheels) {
    const dx = Math.abs(Number(ev.deltaX) || 0);
    const dy = Math.abs(Number(ev.deltaY) || 0);
    const mag = Math.max(dx, dy);
    magnitudes.push(round3(mag));
    const deltaMode = Number(ev.deltaMode) || 0;
    const isDiscretePx = Math.abs(mag - 100) <= 2 || Math.abs(mag - 120) <= 2;
    const isDiscreteLine = deltaMode === 1 && Math.abs(mag - 3) <= 0.5;
    if (isDiscretePx || isDiscreteLine) discreteDetentCount += 1;
    if (ev.isTrusted === true) trustedCount += 1;
  }

  const dts = [];
  for (let i = 1; i < wheels.length; i += 1) {
    const dt = Number(wheels[i].t ?? wheels[i].timeStamp) - Number(wheels[i - 1].t ?? wheels[i - 1].timeStamp);
    if (Number.isFinite(dt) && dt >= 0 && dt < 2000) dts.push(dt);
  }

  const meanDtMs = meanOf(dts);
  const stdDtMs = stdOf(dts, meanDtMs);
  const cvDt = meanDtMs > 1e-6 ? stdDtMs / meanDtMs : 0;
  const hasZeroDtBurst = dts.some((d) => d <= 1.0);
  const uniformCadence = dts.length >= 2 && (stdDtMs < 2.5 || cvDt < 0.04);

  const discreteDetentRatio = discreteDetentCount / wheels.length;
  const trustedRatio = trustedCount / wheels.length;

  const reasons = [];
  if (trustedRatio < 1.0) reasons.push("untrusted_wheel_event");
  if (discreteDetentRatio < 1.0) reasons.push("non_detent_scroll_magnitude");
  if (hasZeroDtBurst) reasons.push("zero_dt_scroll_burst");
  else if (uniformCadence) reasons.push("uniform_scroll_cadence");

  return {
    wheelCount: wheels.length,
    discreteDetentCount,
    discreteDetentRatio: round3(discreteDetentRatio),
    uniqueMagnitudes: [...new Set(magnitudes)].sort((a, b) => a - b),
    meanMagnitude: round3(meanOf(magnitudes)),
    trustedCount,
    trustedRatio: round3(trustedRatio),
    dtCount: dts.length,
    meanDtMs: round3(meanDtMs),
    stdDtMs: round3(stdDtMs),
    cvDt: round3(cvDt),
    uniformCadence,
    anomaly: reasons.length > 0,
    reasons,
    reason: reasons[0] ?? null,
  };
}

/**
 * Compute Composite Human-Likeness Score (0-100) + explicit red-flag breakdown
 * synthesizing all legacy + next-gen adversarial behavioral signals.
 *
 * @param {object} metrics
 */
export function computeHumanLikenessScore(metrics) {
  const redFlags = [];
  const breakdown = {};
  const addFlag = (code, severity, detail) => {
    redFlags.push({ code, severity, detail });
  };

  // 1. Runtime & DOM Stealth (15 pts)
  let runtimePts = 0;
  if (!metrics.cdpRt?.detected) {
    runtimePts += 10;
  } else {
    addFlag("cdp_runtime_leak", "critical", "cdp.rt V8 Error.stack/console.debug getter triggered");
  }
  const domRatio = Number(metrics.domTimingRatio ?? 1);
  if (domRatio <= 1.5) {
    runtimePts += 5;
  } else if (domRatio <= 2.2) {
    runtimePts += 3;
    addFlag("dom_timing_elevated", "low", `domTiming ${domRatio}x vs baseline`);
  } else {
    addFlag("dom_timing_overhead", "medium", `domTiming ${domRatio}x vs baseline`);
  }
  breakdown.runtimeStealth = round1(runtimePts);

  // 2. Click Entry Integrity (20 pts: mv.mz 8 + pd.mv 7 + pressure 5)
  let clickPts = 0;
  const mvMz = metrics.mvMz;
  if (mvMz && mvMz.totalClicks > 0) {
    if (mvMz.mvMzCount === 0) {
      clickPts += 8;
    } else {
      clickPts += 8 * Math.max(0, 1 - mvMz.mvMzRatio);
      addFlag("zero_move_click", "critical", `mv.mz=${mvMz.mvMzCount}/${mvMz.totalClicks}`);
    }
  } else {
    addFlag("no_clicks_recorded", "medium", "mv.mz totalClicks=0");
  }

  const pdMv = metrics.pdMv;
  if (pdMv && pdMv.pointerDownCount > 0) {
    if (pdMv.pdMvViolations === 0) {
      clickPts += 7;
    } else {
      clickPts += 7 * Math.max(0, 1 - pdMv.pdMvRatio);
      addFlag("pointerdown_without_entry", "critical", `pd.mv=${pdMv.pdMvViolations}/${pdMv.pointerDownCount}`);
    }
  }

  const pressure = metrics.pressure;
  if (pressure && pressure.pointerDownCount > 0) {
    if (!pressure.pressureAnomaly) {
      clickPts += 5;
    } else {
      addFlag("invalid_pointer_pressure", "high", `pointerdown pressure===0.5 ratio=${pressure.pointerDownHalfRatio}`);
    }
  }
  breakdown.clickIntegrity = round1(clickPts);

  // 3. Pointer Transport & Predictability (15 pts: dv.ci 6 + coN 2 + prN 7)
  let transportPts = 0;
  const cadence = metrics.cadence;
  if (cadence && !cadence.dvCi?.anomaly) {
    transportPts += 6;
  } else {
    addFlag("pointer_cadence_anomaly", "high", `dv.ci=${cadence?.dvCi?.reason ?? "missing"}`);
  }
  if (cadence && cadence.coN?.mean >= 1.0) {
    transportPts += 2;
  } else if (cadence && cadence.coN?.max >= 1) {
    transportPts += 1;
  } else {
    addFlag("no_coalesced_events", "medium", `coN mean=${cadence?.coN?.mean ?? 0}`);
  }
  const kalman = metrics.kalman;
  if (kalman && !kalman.prNAnomaly) {
    transportPts += 7;
  } else {
    addFlag("kalman_residual_anomaly", "high", `prN=${kalman?.reason ?? "missing"} (max=${kalman?.maxInnovationPx ?? 0}px)`);
  }
  breakdown.pointerTransport = round1(transportPts);

  // 4. Pointer Velocity Profile (15 pts)
  let velPts = 0;
  const vel = metrics.velocityProfile;
  if (vel && vel.strokeCount > 0) {
    if (vel.constantVelocityStreakRatio < 0.55 && vel.peakToMeanRatio >= 1.15 && vel.dimensionlessJerk >= 1.0) {
      velPts += 8 * clamp(vel.jerkSmoothness / 0.45, 0.4, 1);
    } else {
      addFlag("robotic_velocity_profile", "high", `vel=${vel.reason} (streak=${vel.constantVelocityStreakRatio}, p2m=${vel.peakToMeanRatio})`);
    }
    if (vel.peakVelocityTimeRatio >= 0.20 && vel.peakVelocityTimeRatio <= 0.485) {
      velPts += 7;
    } else if (vel.peakVelocityTimeRatio >= 0.15 && vel.peakVelocityTimeRatio <= 0.54) {
      velPts += 3.5;
      addFlag("non_lognormal_peak_ratio", "medium", `peakVelocityTimeRatio=${vel.peakVelocityTimeRatio}`);
    } else {
      addFlag("non_lognormal_peak_ratio", "high", `peakVelocityTimeRatio=${vel.peakVelocityTimeRatio}`);
    }
  } else {
    addFlag("missing_velocity_strokes", "high", "no multi-sample pointer strokes");
  }
  breakdown.velocityProfile = round1(velPts);

  // 5. Pointer Path Geometry (10 pts)
  let pathPts = 0;
  const path = metrics.pathGeometry;
  if (path && path.strokeCount > 0) {
    if (path.straightnessEfficiency > 1.005) {
      pathPts += 6;
    } else if (path.straightnessEfficiency > 1.002) {
      pathPts += 3;
      addFlag("low_path_curvature", "medium", `straightnessEfficiency=${path.straightnessEfficiency}`);
    } else {
      addFlag("straight_line_path", "high", `straightnessEfficiency=${path.straightnessEfficiency}`);
    }
    if (path.curvatureEntropy >= 0.5) {
      pathPts += 4;
    } else if (path.curvatureEntropy >= 0.2) {
      pathPts += 2;
      addFlag("low_curvature_entropy", "low", `curvatureEntropy=${path.curvatureEntropy} bits`);
    } else {
      addFlag("zero_curvature_entropy", "medium", `curvatureEntropy=${path.curvatureEntropy} bits`);
    }
  } else {
    addFlag("missing_path_strokes", "high", "no strokes >= 15px");
  }
  breakdown.pathGeometry = round1(pathPts);

  // 6. Physiological Tremor Band 8-14 Hz (5 pts)
  let tremorPts = 0;
  const tremor = metrics.tremorBand;
  if (tremor && tremor.eligibleStrokeCount > 0) {
    if (tremor.hasPhysiologicalTremor) {
      tremorPts += 5;
    } else if (tremor.residualRmsPx >= 0.05 && tremor.tremorEnergyRatio >= 0.08) {
      tremorPts += 2.5;
      addFlag("weak_tremor_band", "low", `8-14Hz ratio=${tremor.tremorEnergyRatio}, rms=${tremor.residualRmsPx}px`);
    } else {
      addFlag("missing_tremor_band", "medium", `${tremor.reason} (ratio=${tremor.tremorEnergyRatio}, rms=${tremor.residualRmsPx}px)`);
    }
  } else {
    addFlag("no_tremor_eligible_strokes", "low", "no strokes >= 150ms");
  }
  breakdown.tremorBand = round1(tremorPts);

  // 7. Keystroke Dynamics (12 pts)
  let keyPts = 0;
  const kd = metrics.keystrokeDynamics;
  const kb = metrics.keyboard;
  if (kd && kd.totalKeyEvents > 0) {
    let integrity = 6;
    if (kd.codeCompleteness < 1.0) {
      integrity -= 2.5;
      addFlag("missing_keyboard_code", "critical", `codeCompleteness=${kd.codeCompleteness}`);
    }
    if (kd.keyCodeCompleteness < 1.0) {
      integrity -= 1.5;
      addFlag("missing_legacy_keycode", "high", `keyCodeCompleteness=${kd.keyCodeCompleteness}`);
    }
    if (kb && kb.itNoKeyCount > 0) {
      integrity -= 1.5;
      addFlag("input_without_keydown", "critical", `itNoKey=${kb.itNoKeyCount}/${kb.inputEventCount}`);
    }
    if (kd.pairingIntegrityRatio < 0.9) {
      integrity -= 1.5;
      addFlag("broken_key_pairing", "high", `pairingIntegrity=${kd.pairingIntegrityRatio}`);
    }
    if (kd.trustedRatio < 1.0) {
      integrity -= 2.0;
      addFlag("untrusted_key_events", "critical", `trustedRatio=${kd.trustedRatio}`);
    }
    keyPts += Math.max(0, integrity);

    const holdOk =
      kd.holdCount > 0 &&
      kd.holdMeanMs >= 25 &&
      kd.holdMeanMs <= 250 &&
      (kd.holdCount < 4 || kd.holdStdMs >= 2.0);
    if (holdOk) {
      keyPts += 3;
    } else {
      addFlag("robotic_key_hold", "high", `hold=${kd.holdMeanMs}±${kd.holdStdMs}ms (n=${kd.holdCount})`);
    }

    const ikiOk = kd.ikiCount < 4 || (kd.ikiStdMs >= 3.0 && kd.ikiEntropyBits >= 1.0);
    if (kd.ikiCount > 0 && ikiOk) {
      keyPts += 3;
    } else if (kd.ikiCount === 0 && kd.holdCount === 1) {
      keyPts += 1.5;
    } else {
      addFlag("robotic_fixed_iki", "high", `iki=${kd.ikiMeanMs}±${kd.ikiStdMs}ms, H=${kd.ikiEntropyBits} bits`);
    }
  } else {
    addFlag("no_keystroke_events", "high", "0 keyboard events captured");
  }
  breakdown.keystrokeDynamics = round1(keyPts);

  // 8. Scroll Dynamics (8 pts)
  let scrollPts = 0;
  const scroll = metrics.scrollDynamics;
  if (scroll && scroll.wheelCount > 0) {
    if (scroll.discreteDetentRatio >= 0.95) {
      scrollPts += 3;
    } else {
      addFlag("non_detent_scroll", "medium", `discreteDetentRatio=${scroll.discreteDetentRatio} (mags=${scroll.uniqueMagnitudes.join(",")})`);
    }
    if (scroll.trustedRatio === 1.0) {
      scrollPts += 2;
    } else {
      addFlag("untrusted_wheel_event", "critical", `wheel trustedRatio=${scroll.trustedRatio}`);
    }
    if (!scroll.uniformCadence && scroll.dtCount >= 2 && !scroll.reasons.includes("zero_dt_scroll_burst")) {
      scrollPts += 3;
    } else if (scroll.wheelCount >= 1 && scroll.dtCount < 2 && !scroll.reasons.includes("zero_dt_scroll_burst")) {
      scrollPts += 1.5;
    } else {
      addFlag("uniform_scroll_cadence", "medium", `wheel dt=${scroll.meanDtMs}±${scroll.stdDtMs}ms (cv=${scroll.cvDt})`);
    }
  } else {
    addFlag("no_scroll_events", "medium", "0 wheel events captured");
  }
  breakdown.scrollDynamics = round1(scrollPts);

  const totalScore = round1(
    clamp(
      runtimePts + clickPts + transportPts + velPts + pathPts + tremorPts + keyPts + scrollPts,
      0,
      100,
    ),
  );

  let grade = "BOT";
  if (totalScore >= 88 && !redFlags.some((f) => f.severity === "critical")) grade = "HUMAN_LIKE";
  else if (totalScore >= 70 && !redFlags.some((f) => f.severity === "critical")) grade = "BORDERLINE";
  else if (totalScore >= 50) grade = "SUSPICIOUS";

  return {
    score: totalScore,
    maxScore: 100,
    grade,
    breakdown,
    redFlags,
    redFlagCount: redFlags.length,
    criticalFlagCount: redFlags.filter((f) => f.severity === "critical").length,
  };
}

/**
 * Compare every evaluated arm against the Stock Chrome baseline arm,
 * attaching `baselineComparison` delta & extra red flags to each entry.
 *
 * @param {Array<{ arm: string, label: string, metrics?: object, error?: string }>} results
 * @param {string} [baselineArm="stock_chrome"]
 */
export function compareAgainstBaseline(results, baselineArm = "stock_chrome") {
  const baseline = results.find((r) => r.arm === baselineArm && !r.error && r.metrics);
  if (!baseline) {
    return results.map((r) => ({ ...r, baselineComparison: null }));
  }
  const bm = baseline.metrics;
  const baseFlags = new Set((bm.humanLikeness?.redFlags ?? []).map((f) => f.code));
  const baseScore = bm.humanLikeness?.score ?? 0;

  return results.map((r) => {
    if (r.error || !r.metrics) return { ...r, baselineComparison: null };
    const m = r.metrics;
    const armFlags = m.humanLikeness?.redFlags ?? [];
    const extraRedFlags = armFlags.filter((f) => !baseFlags.has(f.code));
    const scoreDelta = round1((m.humanLikeness?.score ?? 0) - baseScore);
    const domRatio = bm.domTimingMs > 0 ? round3(m.domTimingMs / bm.domTimingMs) : 1;

    return {
      ...r,
      baselineComparison: {
        baselineArm,
        baselineScore: baseScore,
        scoreDelta,
        domTimingRatio: domRatio,
        extraRedFlags,
        extraRedFlagCount: extraRedFlags.length,
        signalDeltas: {
          peakVelocityTimeRatio: round3((m.velocityProfile?.peakVelocityTimeRatio ?? 0) - (bm.velocityProfile?.peakVelocityTimeRatio ?? 0)),
          straightnessEfficiency: round4((m.pathGeometry?.straightnessEfficiency ?? 1) - (bm.pathGeometry?.straightnessEfficiency ?? 1)),
          tremorEnergyRatio: round3((m.tremorBand?.tremorEnergyRatio ?? 0) - (bm.tremorBand?.tremorEnergyRatio ?? 0)),
          ikiEntropyBits: round3((m.keystrokeDynamics?.ikiEntropyBits ?? 0) - (bm.keystrokeDynamics?.ikiEntropyBits ?? 0)),
          holdMeanMs: round3((m.keystrokeDynamics?.holdMeanMs ?? 0) - (bm.keystrokeDynamics?.holdMeanMs ?? 0)),
          discreteDetentRatio: round3((m.scrollDynamics?.discreteDetentRatio ?? 0) - (bm.scrollDynamics?.discreteDetentRatio ?? 0)),
          coNMean: round3((m.cadence?.coN?.mean ?? 0) - (bm.cadence?.coN?.mean ?? 0)),
          prN: round3((m.kalman?.prN ?? 0) - (bm.kalman?.prN ?? 0)),
        },
      },
    };
  });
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
 * Aggregate raw page telemetry payload into all legacy + next-gen bakeoff metrics.
 */
export function evaluateTelemetry(rawReport, baselineDomTimingMs = 0) {
  const events = Array.isArray(rawReport?.events) ? rawReport.events : [];
  const pointerMoves = events.filter((e) => e.type === "pointermove");
  const keyEvents = events.filter((e) => e.type === "keydown" || e.type === "keyup");
  const wheelEvents = events.filter((e) => e.type === "wheel");
  const targetBoxes = rawReport?.targetBoxes ?? {};

  const mvMz = evaluateMvMz(events);
  const cadence = evaluateCoalescedAndCadence(pointerMoves);
  const kalman = evaluateKalmanResiduals(pointerMoves);
  const pressure = evaluatePressure(events);
  const pdMv = evaluatePdMv(events, targetBoxes);
  const keyboard = evaluateKeyboard(events);
  const velocityProfile = evaluateVelocityProfile(pointerMoves);
  const pathGeometry = evaluatePathGeometry(pointerMoves);
  const tremorBand = evaluateTremorBand(pointerMoves);
  const keystrokeDynamics = evaluateKeystrokeDynamics(keyEvents);
  const scrollDynamics = evaluateScrollDynamics(wheelEvents);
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
    velocityProfile,
    pathGeometry,
    tremorBand,
    keystrokeDynamics,
    scrollDynamics,
    cdpRt,
    domTimingMs,
    domTimingRatio,
    buttonClicks: Number(rawReport?.buttonClicks ?? 0),
    inputValue: String(rawReport?.inputValue ?? ""),
    scrollTop: Number(rawReport?.scrollTop ?? 0),
    wheelCount: wheelEvents.length,
  };

  metrics.fl = computeFeatureVector(metrics, baselineDomTimingMs);
  metrics.humanLikeness = computeHumanLikenessScore(metrics);
  return metrics;
}

// ---------------------------------------------------------------------------
// Sigma-Lognormal / Fitts-like 250 Hz Trajectory Generator (shared kinematics)
// ---------------------------------------------------------------------------

/**
 * Deterministic 250 Hz (`4ms`) Fitts-law + Sigma-Lognormal trajectory with
 * physiological lateral bow and 8-14 Hz micro-tremor, producing integer relative
 * `(dx, dy)` steps whose sum equals `(round(endX - startX), round(endY - startY))`.
 */
export function generateSigmaLognormalSteps(startX, startY, endX, endY, targetWidth = 100) {
  const totalDx = Math.round(endX - startX);
  const totalDy = Math.round(endY - startY);
  const dist = Math.hypot(totalDx, totalDy);
  if (dist < 1) return [];

  const w = Math.max(8, Number(targetWidth) || 100);
  const durationMs = Math.min(1200, Math.max(180, 150 + 160 * Math.log2(dist / w + 1)));
  const steps = Math.max(16, Math.round(durationMs / 4));

  // Perpendicular unit vector for subtle physiological arc + 8-14 Hz micro-tremor
  const ux = totalDx / dist;
  const uy = totalDy / dist;
  const px = -uy;
  const py = ux;
  const arcSign = (Math.abs(totalDx + totalDy) % 2 === 0) ? 1 : -1;
  const arcAmp = arcSign * clamp(dist * 0.045, 5, 18);
  const tremorAmp = dist >= 25 ? 0.85 : 0;
  const tremorFreqHz = 10.5;
  const tremorPhase = ((Math.abs(totalDx * 7 + totalDy * 13) % 360) * Math.PI) / 180;

  const out = [];
  let accX = 0;
  let accY = 0;

  for (let i = 1; i <= steps; i += 1) {
    const u = i / steps;
    // Asymmetric Sigma-Lognormal-like warp: smooth ramp, early peak (~0.38-0.42), longer deceleration tail
    const warped = Math.pow(u, 0.80);
    const s = i === steps
      ? 1
      : 10 * Math.pow(warped, 3) - 15 * Math.pow(warped, 4) + 6 * Math.pow(warped, 5);
    const env = Math.sin(Math.PI * u);
    const tSec = i * 0.004;
    const tremor = i === steps ? 0 : Math.sin(2 * Math.PI * tremorFreqHz * tSec + tremorPhase) * tremorAmp * env;
    const lateral = i === steps ? 0 : env * arcAmp + tremor;

    const targetX = totalDx * s + px * lateral;
    const targetY = totalDy * s + py * lateral;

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
    "Verified",
    "Score",
    "Δ Base",
    "mv.mz",
    "coN",
    "dv.ci (ms)",
    "prN",
    "velPeak",
    "pathEff",
    "tremor(8-14Hz)",
    "key(hold/H)",
    "scroll",
    "cdp.rt",
    "domTiming",
    "fl",
  ];

  const rows = results.map((r) => {
    if (r.error) {
      return [
        r.label,
        `ERR: ${r.error}`,
        "-", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-",
      ];
    }
    const m = r.metrics;
    const verified =
      m.buttonClicks >= 1 && m.inputValue === TEST_PHRASE && m.scrollTop > 0
        ? "PASS"
        : `PARTIAL(btn=${m.buttonClicks},in=${JSON.stringify(m.inputValue)},scr=${Math.round(m.scrollTop)})`;
    const score = m.humanLikeness ? `${m.humanLikeness.score}/100 (${m.humanLikeness.grade})` : "-";
    const delta = r.baselineComparison
      ? `${r.baselineComparison.scoreDelta >= 0 ? "+" : ""}${r.baselineComparison.scoreDelta}`
      : "-";
    const vel = m.velocityProfile
      ? `${m.velocityProfile.peakVelocityTimeRatio}${m.velocityProfile.anomaly ? " !" : ""}`
      : "-";
    const path = m.pathGeometry
      ? `${m.pathGeometry.straightnessEfficiency} (H=${m.pathGeometry.curvatureEntropy})`
      : "-";
    const tremor = m.tremorBand
      ? `${m.tremorBand.tremorEnergyRatio} (${m.tremorBand.dominantFreqHz}Hz)`
      : "-";
    const keyDyn = m.keystrokeDynamics
      ? `${m.keystrokeDynamics.holdMeanMs}±${m.keystrokeDynamics.holdStdMs}ms / H=${m.keystrokeDynamics.ikiEntropyBits}`
      : "-";
    const scroll = m.scrollDynamics
      ? `det=${m.scrollDynamics.discreteDetentRatio} n=${m.scrollDynamics.wheelCount}${m.scrollDynamics.anomaly ? " !" : ""}`
      : "-";
    return [
      r.label,
      verified,
      score,
      delta,
      `${m.mvMz.mvMzCount}/${m.mvMz.totalClicks}`,
      `${m.cadence.coN.mean}/${m.cadence.coN.max}`,
      `${m.cadence.dvCi.meanDtMs}/${m.cadence.dvCi.stdDtMs}${m.cadence.dvCi.anomaly ? " !" : ""}`,
      `${m.kalman.prN}${m.kalman.prNAnomaly ? " !" : ""}`,
      vel,
      path,
      tremor,
      keyDyn,
      scroll,
      m.cdpRt.detected ? "DETECTED" : "clean",
      `${m.domTimingMs}ms (${m.domTimingRatio}x)`,
      `[${m.fl.join(",")}]`,
    ];
  });

  const sep = headers.map(() => "---");
  const fmtRow = (cols) => `| ${cols.join(" | ")} |`;
  return [fmtRow(headers), fmtRow(sep), ...rows.map(fmtRow)].join("\n");
}

export function formatRedFlagBreakdown(results) {
  const lines = [];
  for (const r of results) {
    if (r.error) {
      lines.push(`- **${r.label}**: ERROR (${r.error})`);
      continue;
    }
    const hl = r.metrics?.humanLikeness;
    const cmp = r.baselineComparison;
    const scoreStr = hl ? `${hl.score}/100 [${hl.grade}]` : "n/a";
    const deltaStr = cmp
      ? ` (Δ vs ${cmp.baselineArm}: ${cmp.scoreDelta >= 0 ? "+" : ""}${cmp.scoreDelta} pts, +${cmp.extraRedFlagCount} extra flags)`
      : "";
    if (!hl || hl.redFlags.length === 0) {
      lines.push(`- **${r.label}** — **${scoreStr}**${deltaStr}: 0 red flags (clean across all behavioral & runtime detectors).`);
    } else {
      const flagList = hl.redFlags
        .map((f) => `\`[${f.severity}] ${f.code}\` (${f.detail})`)
        .join("; ");
      lines.push(`- **${r.label}** — **${scoreStr}**${deltaStr}: ${hl.redFlags.length} red flag(s): ${flagList}`);
    }
  }
  return lines.join("\n");
}

export function buildRecommendation(results) {
  const byId = Object.fromEntries(results.map((r) => [r.arm, r]));
  const lines = [];
  const a1 = byId.runner_bug?.metrics;
  const a2 = byId.stealth_motion?.metrics;
  const b = byId.raw_cdp_input?.metrics;
  const c = byId.zero_cdp_win32?.metrics;
  const d = byId.launcher_os_input?.metrics;

  if (a1) {
    lines.push(
      `- **A1 (runner_bug)** exposes the pre-fix \`runner.rs\` defect: repeated \`Motion.createPointer(x,y)\` teleports yield \`score=${a1.humanLikeness?.score}/100\`, \`mv.mz=${a1.mvMz.mvMzCount}/${a1.mvMz.totalClicks}\`, \`pd.mv=${a1.pdMv.pdMvViolations}\`, \`fl=[${a1.fl.join(",")}]\`.`,
    );
  }
  if (a2) {
    lines.push(
      `- **A2 (stealth_motion)** keeps \`cdp.rt=${a2.cdpRt.detected ? "DETECTED" : "clean"}\` and \`domTiming=${a2.domTimingMs}ms (${a2.domTimingRatio}x)\` via \`StealthCdp\` + single off-target \`createPointer\`, giving \`score=${a2.humanLikeness?.score}/100\`, \`mv.mz=${a2.mvMz.mvMzCount}/${a2.mvMz.totalClicks}\`, \`velPeak=${a2.velocityProfile?.peakVelocityTimeRatio}\`, \`pathEff=${a2.pathGeometry?.straightnessEfficiency}\`, \`fl=[${a2.fl.join(",")}]\`.`,
    );
  }
  if (b) {
    lines.push(
      `- **B (raw_cdp_input)** uses raw \`Input.dispatch*\`: \`score=${b.humanLikeness?.score}/100\`, \`mv.mz=${b.mvMz.mvMzCount}/${b.mvMz.totalClicks}\`, \`pd.mv=${b.pdMv.pdMvViolations}\`, \`nocode=${b.keyboard.nocodeCount}\`, \`ikiH=${b.keystrokeDynamics?.ikiEntropyBits}\`, \`fl=[${b.fl.join(",")}]\`.`,
    );
  }
  if (c) {
    lines.push(
      `- **C (zero_cdp_win32)** eliminates CDP entirely (\`--remote-debugging-port\` and \`--shardx-automation\` omitted): \`score=${c.humanLikeness?.score}/100\`, \`cdp.rt=${c.cdpRt.detected ? "DETECTED" : "clean"}\`, \`domTiming=${c.domTimingMs}ms (${c.domTimingRatio}x)\`, \`mv.mz=${c.mvMz.mvMzCount}/${c.mvMz.totalClicks}\`, \`velPeak=${c.velocityProfile?.peakVelocityTimeRatio}\`, \`pathEff=${c.pathGeometry?.straightnessEfficiency}\`, \`tremor=${c.tremorBand?.tremorEnergyRatio}\`, \`fl=[${c.fl.join(",")}]\`.`,
    );
  }
  if (d) {
    lines.push(
      `- **D (launcher_os_input)** drives the live Launcher Rust \`os_input\` HTTP API (\`/profiles/:id/input/*\`): \`score=${d.humanLikeness?.score}/100\`, \`cdp.rt=${d.cdpRt.detected ? "DETECTED" : "clean"}\`, \`mv.mz=${d.mvMz.mvMzCount}/${d.mvMz.totalClicks}\`, \`velPeak=${d.velocityProfile?.peakVelocityTimeRatio}\`, \`pathEff=${d.pathGeometry?.straightnessEfficiency}\`, \`tremor=${d.tremorBand?.tremorEnergyRatio}\`, \`fl=[${d.fl.join(",")}]\`.`,
    );
  }

  // Pick empirically highest human-likeness ShardX arm (tie-breaker lowest fl[2], clean cdp.rt, lowest domTimingRatio)
  const shardArms = [byId.launcher_os_input, byId.zero_cdp_win32, byId.stealth_motion, byId.raw_cdp_input, byId.runner_bug]
    .filter((r) => r && !r.error && r.metrics);
  shardArms.sort((x, y) => {
    const sx = (y.metrics.humanLikeness?.score ?? 0) - (x.metrics.humanLikeness?.score ?? 0);
    if (Math.abs(sx) > 0.5) return sx;
    const ax = x.metrics.fl[2] - y.metrics.fl[2];
    if (ax !== 0) return ax;
    const cx = x.metrics.fl[1] - y.metrics.fl[1];
    if (cx !== 0) return cx;
    return x.metrics.domTimingRatio - y.metrics.domTimingRatio;
  });

  if (shardArms.length > 0) {
    const best = shardArms[0];
    lines.push(
      `- **Recommendation**: Adopt **${best.label}** as primary desktop interactive driver (\`score=${best.metrics.humanLikeness?.score}/100\`, \`fl=[${best.metrics.fl.join(",")}]\`) — Tier 1 (\`os_input\` Win32 250 Hz relative \`SendInput\` + \`KEYEVENTF_SCANCODE\`) for zero-CDP Windows desktop sessions, paired with **A2 (stealth_motion)** for headless / cross-OS / background CDP sessions and Tier 2 (\`sync_bus\` v2) for zero-CDP DOM/navigation orchestration.`,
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
        movementX: typeof e.movementX === "number" ? e.movementX : 0,
        movementY: typeof e.movementY === "number" ? e.movementY : 0,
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
          if (coal.length > 0) {
            rec.coalesced = coal.map((c) => ({
              t: Math.round(c.timeStamp * 100) / 100,
              x: Math.round(c.clientX * 100) / 100,
              y: Math.round(c.clientY * 100) / 100,
            }));
          }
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

  document.addEventListener("wheel", (e) => {
    events.push({
      type: "wheel",
      t: e.timeStamp,
      x: e.clientX,
      y: e.clientY,
      deltaX: e.deltaX,
      deltaY: e.deltaY,
      deltaMode: e.deltaMode,
      isTrusted: e.isTrusted,
      targetId: targetIdOf(e.target),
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
        close: () =>
          new Promise((r) => {
            if (typeof server.closeAllConnections === "function") {
              server.closeAllConnections();
            }
            server.close(() => r());
          }),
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
        int n = dxs.Length;
        int[] remX = new int[n];
        int[] remY = new int[n];
        int sx = 0, sy = 0;
        for (int i = n - 1; i >= 0; i--) {
            sx += dxs[i];
            sy += dys[i];
            remX[i] = sx;
            remY[i] = sy;
        }

        var sw = System.Diagnostics.Stopwatch.StartNew();
        for (int i = 0; i < n; i++) {
            int stepDx = dxs[i];
            int stepDy = dys[i];
            // Damped proportional closed-loop drift correction (mirrors os_input/win32.rs::damped_drift_step)
            if (n >= 6 && i >= n / 3) {
                POINT cur;
                GetCursorPos(out cur);
                int remSteps = Math.Max(1, n - i);
                int driftX = (targetX - cur.X) - remX[i];
                int driftY = (targetY - cur.Y) - remY[i];
                double divisor = Math.Min(4.0, (double)remSteps);
                int corrX = Math.Max(-4, Math.Min(4, (int)Math.Round(driftX * 0.35 / divisor)));
                int corrY = Math.Max(-4, Math.Min(4, (int)Math.Round(driftY * 0.35 / divisor)));
                stepDx += corrX;
                stepDy += corrY;
            }
            stepDx = Math.Max(-24, Math.Min(24, stepDx));
            stepDy = Math.Max(-24, Math.Min(24, stepDy));
            SendMouseMoveRel(stepDx, stepDy);
            long nextMs = (long)(i + 1) * intervalMs;
            while (sw.ElapsedMilliseconds < nextMs) {
                long rem = nextMs - sw.ElapsedMilliseconds;
                if (rem > 2) Thread.Sleep(1);
                else Thread.SpinWait(50);
            }
        }
        // Damped micro-settle if mouse acceleration left >1px residual (<= 5px per 4ms tick)
        for (int k = 0; k < 10; k++) {
            POINT cur;
            GetCursorPos(out cur);
            int errX = targetX - cur.X;
            int errY = targetY - cur.Y;
            if (Math.Abs(errX) <= 1 && Math.Abs(errY) <= 1) break;
            int mx = Math.Max(-5, Math.Min(5, (int)Math.Round(errX * 0.35)));
            int my = Math.Max(-5, Math.Min(5, (int)Math.Round(errY * 0.35)));
            if (mx == 0 && Math.Abs(errX) > 1) mx = Math.Sign(errX);
            if (my == 0 && Math.Abs(errY) > 1) my = Math.Sign(errY);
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

    public static void WheelTicks(int ticks, int deltaPerTick, int[] delaysMs) {
        int[] fallbackDelays = new int[] { 46, 73, 52, 91, 61, 84 };
        for (int i = 0; i < ticks; i++) {
            INPUT[] w = new INPUT[1];
            w[0].type = INPUT_MOUSE;
            w[0].U.mi.dwFlags = MOUSEEVENTF_WHEEL;
            w[0].U.mi.mouseData = unchecked((uint)deltaPerTick);
            SendInput(1, w, Marshal.SizeOf(typeof(INPUT)));
            if (i + 1 < ticks) {
                int pause = (delaysMs != null && i < delaysMs.Length && delaysMs[i] > 0)
                    ? delaysMs[i]
                    : fallbackDelays[i % fallbackDelays.Length];
                Thread.Sleep(pause);
            }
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
        int[] holdProfile = new int[] { 68, 84, 59, 96, 73, 112, 64, 91, 77, 105, 62, 88 };
        int[] flightProfile = new int[] { 54, 79, 46, 118, 63, 148, 51, 89, 71, 134, 58, 95 };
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
                Thread.Sleep(20 + (i % 9));
            }
            SendScanKey(scan, ext, false);
            int holdMs = holdProfile[i % holdProfile.Length] + ((ch * 7 + i * 5) % 15);
            Thread.Sleep(holdMs);
            SendScanKey(scan, ext, true);
            if (needShift) {
                Thread.Sleep(15 + (i % 7));
                SendScanKey(shiftScan, false, true);
            }
            if (i + 1 < text.Length) {
                int flightMs = flightProfile[i % flightProfile.Length] + (ch == ' ' ? 38 : 0);
                Thread.Sleep(flightMs);
            }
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
                $delays = if ($cmd.PSObject.Properties.Name -contains "delaysMs" -and $cmd.delaysMs) { [int[]]$cmd.delaysMs } else { $null }
                [Win32Driver]::WheelTicks([int]$cmd.ticks, [int]$cmd.delta, $delays)
                [Console]::Out.WriteLine('{"ok":true}')
            }
            "quit" {
                [Win32Driver]::Shutdown()
                [Console]::Out.WriteLine('{"ok":true}')
                [Console]::Out.Flush()
                exit 0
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
    try {
      await Promise.race([this.call({ op: "quit" }), sleep(1500)]);
    } catch {}
    try { this.proc.stdin?.end(); } catch {}
    if (this.proc?.pid) killProcessTree(this.proc.pid);
    try { this.proc.kill("SIGKILL"); } catch {}
    this.closed = true;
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

    // Ensure starting cursor is inside the viewport and off-target (>= 50px from #btn)
    const btnScreen = toScreen(coords.targets.btn.cx, coords.targets.btn.cy);
    let cur = await win32.call({ op: "cursor" });
    const inViewport =
      cur.x >= viewportLeft + 10 &&
      cur.x <= viewportLeft + coords.innerWidth * scaleX - 10 &&
      cur.y >= viewportTop + 10 &&
      cur.y <= viewportTop + coords.innerHeight * scaleY - 10;
    if (!inViewport || Math.hypot(btnScreen.x - cur.x, btnScreen.y - cur.y) < 50) {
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
        await sleep(100);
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

    // 3. Move + Wheel #scroller (discrete +-120 ticks with non-uniform human cadence)
    await moveToCss(coords.targets.scroller);
    await sleep(50);
    await win32.call({ op: "wheel", ticks: 4, delta: -120, delaysMs: [52, 81, 46, 94] });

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
// Arm D: Live Launcher HTTP API (`os_input` engine over localhost HTTP)
// ---------------------------------------------------------------------------

/**
 * Create a lightweight HTTP client for the ShardBrowser Launcher local API
 * (`GET /profiles/:id/control`, `POST /profiles/:id/input/{move,click,type,key,scroll}`,
 * `POST /profiles/:id/bus/rpc`, `POST /profiles/:id/start`).
 *
 * @param {{ apiUrl: string, apiToken?: string, fetchImpl?: typeof fetch }} opts
 */
export function createLauncherApiClient({ apiUrl, apiToken = "", fetchImpl = fetch }) {
  const base = String(apiUrl || "").replace(/\/+$/, "");
  if (!base) throw new Error("createLauncherApiClient requires a non-empty apiUrl");

  const request = async (method, path, body) => {
    const headers = { accept: "application/json" };
    if (apiToken) headers.authorization = `Bearer ${apiToken}`;
    const init = { method, headers };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    const res = await fetchImpl(`${base}${path}`, init);
    const text = await res.text();
    let parsed = null;
    try {
      parsed = text ? JSON.parse(text) : null;
    } catch {
      parsed = text;
    }
    if (!res.ok) {
      const detail =
        typeof parsed === "object" && parsed !== null
          ? parsed?.error?.message || parsed?.error || JSON.stringify(parsed)
          : String(parsed || res.statusText);
      throw new Error(`Launcher API ${method} ${path} failed (${res.status}): ${detail}`);
    }
    return parsed;
  };

  const enc = (id) => encodeURIComponent(id);
  return {
    baseUrl: base,
    getControl: (profileId) => request("GET", `/profiles/${enc(profileId)}/control`),
    startProfile: (profileId, body = {}) => request("POST", `/profiles/${enc(profileId)}/start`, body),
    busRpc: (profileId, body) => request("POST", `/profiles/${enc(profileId)}/bus/rpc`, body),
    inputMove: (profileId, body) => request("POST", `/profiles/${enc(profileId)}/input/move`, body),
    inputClick: (profileId, body) => request("POST", `/profiles/${enc(profileId)}/input/click`, body),
    inputType: (profileId, body) => request("POST", `/profiles/${enc(profileId)}/input/type`, body),
    inputKey: (profileId, body) => request("POST", `/profiles/${enc(profileId)}/input/key`, body),
    inputScroll: (profileId, body) => request("POST", `/profiles/${enc(profileId)}/input/scroll`, body),
  };
}

/**
 * Drive the localhost bakeoff trap page exclusively through the Launcher
 * HTTP API `/profiles/:id/input/{move,click,type,scroll}` endpoints.
 */
export async function driveLauncherOsInput(client, profileId, coords, opts = {}) {
  const pause = opts.sleepFn ?? sleep;
  const dpr = Number(coords?.devicePixelRatio) > 0 ? Number(coords.devicePixelRatio) : 1;
  const viewport_offset_x = Number.isFinite(opts.viewportOffsetX)
    ? opts.viewportOffsetX
    : Math.max(0, Math.round(((coords?.outerWidth || coords?.innerWidth || 0) - (coords?.innerWidth || 0)) / 2)) * dpr;
  const viewport_offset_y = Number.isFinite(opts.viewportOffsetY)
    ? opts.viewportOffsetY
    : Math.max(0, Math.round((coords?.outerHeight || coords?.innerHeight || 0) - (coords?.innerHeight || 0))) * dpr;
  const geom = { viewport_offset_x, viewport_offset_y, dpr };

  // 0. Start off-target so the first click glides over a genuine trajectory
  const { ox, oy } = offTargetOrigin(coords);
  await client.inputMove(profileId, { x: ox, y: oy, target_width: 80, ...geom });
  await pause(45);

  // 1. Move + Click #btn
  const btn = coords.targets.btn;
  await client.inputMove(profileId, { x: btn.cx, y: btn.cy, target_width: btn.width, ...geom });
  await client.inputClick(profileId, {
    x: btn.cx,
    y: btn.cy,
    button: "left",
    click_count: 1,
    target_width: btn.width,
    ...geom,
  });
  await pause(90);

  // 2. Move + Click #input + Type phrase
  const inp = coords.targets.input;
  await client.inputMove(profileId, { x: inp.cx, y: inp.cy, target_width: inp.width, ...geom });
  await client.inputClick(profileId, {
    x: inp.cx,
    y: inp.cy,
    button: "left",
    click_count: 1,
    target_width: inp.width,
    ...geom,
  });
  await pause(80);
  await client.inputType(profileId, { text: TEST_PHRASE });
  await pause(90);

  // 3. Move to #scroller + 4 discrete single-detent scroll ticks with varied cadence
  const scr = coords.targets.scroller;
  await client.inputMove(profileId, { x: scr.cx, y: scr.cy, target_width: scr.width, ...geom });
  await pause(55);
  const wheelDelays = [52, 79, 47];
  for (let i = 0; i < 4; i += 1) {
    await client.inputScroll(profileId, {
      x: scr.cx,
      y: scr.cy,
      dx: 0,
      dy: 120,
      ...geom,
    });
    if (i < wheelDelays.length) await pause(wheelDelays[i]);
  }
}

async function runLauncherOsInputArm({ apiUrl, apiToken, profileId, urlBase, serverCtx }) {
  if (!apiUrl || !profileId) {
    throw new Error(
      "missing_launcher_api_config (pass --api-url, --api-token, --profile-id or set SHARDX_API_URL, SHARDX_API_TOKEN, SHARDX_PROFILE_ID)",
    );
  }
  const client = createLauncherApiClient({ apiUrl, apiToken });
  const runId = `launcher_os_input-${Date.now()}`;
  const runState = serverCtx.getRun(runId);
  const targetUrl = `${urlBase}/?run=${encodeURIComponent(runId)}`;

  let control = await client.getControl(profileId);
  if (!control?.running) {
    await client.startProfile(profileId, { zero_cdp: true, control_mode: "os_input" });
    await sleep(1200);
    control = await client.getControl(profileId);
  }
  if (control?.os_input_available === false) {
    throw new Error(`os_input unavailable on Launcher host (backend=${control?.os_input_backend ?? "unknown"})`);
  }

  // Navigate to localhost trap page via Zero-CDP Bus v2 first, else StealthCdp one-shot, else OS address bar
  if (control?.bus_rpc_v2) {
    await client.busRpc(profileId, {
      method: "nav.goto",
      params: { url: targetUrl },
      timeout_ms: 15000,
    });
  } else if (control?.cdp_ws_url) {
    const { StealthCdp } = await loadNodeSdk();
    const cdp = await StealthCdp.connect(control.cdp_ws_url, { timeoutMs: 15000 });
    try {
      await cdp.navigate(targetUrl);
    } finally {
      try { await cdp.close(); } catch {}
    }
  } else {
    await client.inputKey(profileId, { key: "l", modifiers: ["Control"] });
    await sleep(90);
    await client.inputType(profileId, { text: targetUrl });
    await sleep(60);
    await client.inputKey(profileId, { key: "Enter", modifiers: [] });
  }

  const coords = await Promise.race([
    runState.coordsPromise,
    sleep(20000).then(() => { throw new Error("launcher_os_input: timed out waiting for /coords"); }),
  ]);

  await driveLauncherOsInput(client, profileId, coords);
  await sleep(220);
  runState.resolveDone();

  const report = await Promise.race([
    runState.reportPromise,
    sleep(10000).then(() => { throw new Error("launcher_os_input: timed out waiting for /report"); }),
  ]);
  return {
    arm: "launcher_os_input",
    label: "D: launcher_os_input",
    report,
    controlInfo: control,
  };
}

// ---------------------------------------------------------------------------
// CLI Runner
// ---------------------------------------------------------------------------

function normalizeArmToken(tok) {
  const s = String(tok || "").trim().toLowerCase();
  if (s === "d" || s === "os_input" || s === "launcher-os-input" || s === "launcher_os_input") {
    return "launcher_os_input";
  }
  return s;
}

export function parseArgs(argv) {
  const opts = {
    help: false,
    shardx: DEFAULT_SHARDX_BIN,
    stockChrome: DEFAULT_STOCK_CHROME_BIN,
    jsonOut: null,
    arms: ["stock", "a1", "a2", "b", "c"],
    apiUrl: process.env.SHARDX_API_URL || "",
    apiToken: process.env.SHARDX_API_TOKEN || "",
    profileId: process.env.SHARDX_PROFILE_ID || "",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === "--help" || a === "-h") opts.help = true;
    else if (a === "--shardx" && argv[i + 1]) opts.shardx = argv[++i];
    else if (a === "--stock-chrome" && argv[i + 1]) opts.stockChrome = argv[++i];
    else if (a === "--json" && argv[i + 1]) opts.jsonOut = argv[++i];
    else if (a === "--api-url" && argv[i + 1]) opts.apiUrl = argv[++i];
    else if (a === "--api-token" && argv[i + 1]) opts.apiToken = argv[++i];
    else if (a === "--profile-id" && argv[i + 1]) opts.profileId = argv[++i];
    else if (a === "--arms" && argv[i + 1]) {
      opts.arms = argv[++i].split(",").map(normalizeArmToken).filter(Boolean);
    }
  }
  return opts;
}

function printHelp() {
  console.log(`Usage: node scripts/control-bakeoff.mjs [options]

Options:
  --shardx <path>        Path to ShardX binary (default: SHARDX_BIN or auto-discovered)
  --stock-chrome <path>  Path to Stock Chrome binary (default: STOCK_CHROME_BIN or auto-discovered)
  --arms <list>          Comma-separated arms: stock,a1,a2,b,c,launcher_os_input (default: stock,a1,a2,b,c)
  --api-url <url>        Launcher HTTP API base URL for launcher_os_input (or SHARDX_API_URL)
  --api-token <token>    Launcher Bearer JWT token for launcher_os_input (or SHARDX_API_TOKEN)
  --profile-id <id>      Launcher profile ID for launcher_os_input (or SHARDX_PROFILE_ID)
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
      requiresBinary: "stock",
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
      requiresBinary: "shardx",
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
      requiresBinary: "shardx",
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
      requiresBinary: "shardx",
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
      requiresBinary: "shardx",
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
    {
      key: "launcher_os_input",
      arm: "launcher_os_input",
      label: "D: launcher_os_input",
      requiresBinary: null,
      run: () => runLauncherOsInputArm({
        apiUrl: opts.apiUrl,
        apiToken: opts.apiToken,
        profileId: opts.profileId,
        urlBase: serverCtx.baseUrl,
        serverCtx,
      }),
    },
  ];

  try {
    for (const spec of specs) {
      if (!opts.arms.includes(spec.key)) continue;
      if ((spec.requiresBinary === "stock" && !existsSync(opts.stockChrome)) ||
          (spec.requiresBinary === "shardx" && !existsSync(opts.shardx))) {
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

    const evaluatedRaw = rawResults.map((r) => {
      if (r.error) return r;
      return {
        arm: r.arm,
        label: r.label,
        metrics: evaluateTelemetry(r.report, baselineDomTimingMs),
      };
    });
    const evaluated = compareAgainstBaseline(evaluatedRaw, "stock_chrome");

    const markdown = formatMarkdownTable(evaluated);
    const redFlagsMd = formatRedFlagBreakdown(evaluated);
    const recommendation = buildRecommendation(evaluated);

    console.log("\n### Localhost Control Bakeoff Results\n");
    console.log(markdown);
    console.log("\n### Red-Flag Breakdown vs Stock Chrome Baseline\n");
    console.log(redFlagsMd);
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
        redFlagBreakdown: redFlagsMd,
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
