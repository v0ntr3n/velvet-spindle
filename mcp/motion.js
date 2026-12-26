// Per-page Motion session cache, viewport-clamped off-target pointer init,
// and stealth CDP method guard for the ShardX MCP server.

const FORBIDDEN_STEALTH_METHODS = new Set([
  "Runtime.enable",
  "Performance.enable",
  "Log.enable",
]);

function clamp(v, lo, hi) {
  return Math.min(Math.max(v, lo), hi);
}

/**
 * Guard a CDP session against commands that trigger anti-bot detection
 * (e.g. persistent Runtime.enable or Target.setAutoAttach waitForDebuggerOnStart).
 */
export function guardStealthCdpSession(session) {
  if (!session || typeof session.send !== "function") {
    throw new TypeError("CDP session must expose send()");
  }
  if (session.__shardxStealthGuarded) return session;
  const rawSend = session.send.bind(session);
  const guarded = {
    send(method, params) {
      if (FORBIDDEN_STEALTH_METHODS.has(method)) {
        return Promise.reject(
          new Error(`refusing stealth-unsafe CDP command: ${method}`),
        );
      }
      if (
        method === "Target.setAutoAttach" &&
        params &&
        params.waitForDebuggerOnStart === true
      ) {
        return Promise.reject(
          new Error(
            "refusing stealth-unsafe CDP command: Target.setAutoAttach(waitForDebuggerOnStart=true)",
          ),
        );
      }
      return rawSend(method, params);
    },
    detach:
      typeof session.detach === "function"
        ? session.detach.bind(session)
        : async () => {},
    __shardxStealthGuarded: true,
  };
  return guarded;
}

/**
 * Query viewport bounds over CDP Page.getLayoutMetrics (zero JS eval in page),
 * falling back to page.viewportSize() or the provided fallback.
 */
export async function getViewportSize(
  session,
  page,
  fallback = { vw: 1280, vh: 800 },
) {
  if (session && typeof session.send === "function") {
    try {
      const m = await session.send("Page.getLayoutMetrics", {});
      const v =
        m?.cssVisualViewport ??
        m?.visualViewport ??
        m?.cssLayoutViewport ??
        m?.layoutViewport;
      if (v && typeof v === "object") {
        const vw = Number(v.clientWidth);
        const vh = Number(v.clientHeight);
        if (Number.isFinite(vw) && vw > 0 && Number.isFinite(vh) && vh > 0) {
          return { vw, vh };
        }
      }
    } catch {
      // Fall through to page viewport or default bounds.
    }
  }
  if (page && typeof page.viewportSize === "function") {
    try {
      const vp = page.viewportSize();
      if (
        vp &&
        Number.isFinite(vp.width) &&
        vp.width > 0 &&
        Number.isFinite(vp.height) &&
        vp.height > 0
      ) {
        return { vw: vp.width, vh: vp.height };
      }
    } catch {
      // Fall through to fallback.
    }
  }
  return { ...fallback };
}

/**
 * Pick an integer pointer origin strictly inside [1, maxX] x [1, maxY]
 * that stays at least 40px away from `target` when `target` is known.
 */
export function pickOffTarget(target, vw = 1280, vh = 800) {
  const w = Number.isFinite(vw) && vw > 0 ? vw : 1280;
  const h = Number.isFinite(vh) && vh > 0 ? vh : 800;
  const maxX = Math.max(Math.floor(w) - 1, 1);
  const maxY = Math.max(Math.floor(h) - 1, 1);
  const clampPt = (px, py) => ({
    x: clamp(Math.round(px), 1, maxX),
    y: clamp(Math.round(py), 1, maxY),
  });

  const ox1 = clampPt(w * 0.15, h * 0.8);
  const tx = target?.x;
  const ty = target?.y;
  if (
    typeof tx !== "number" ||
    typeof ty !== "number" ||
    !Number.isFinite(tx) ||
    !Number.isFinite(ty)
  ) {
    return ox1;
  }

  const distOk = (pt) => Math.hypot(tx - pt.x, ty - pt.y) >= 40;
  if (distOk(ox1)) return ox1;

  const ox2 = clampPt(w * 0.85, h * 0.18);
  if (distOk(ox2)) return ox2;

  const corners = [
    { x: 1, y: 1 },
    { x: maxX, y: 1 },
    { x: 1, y: maxY },
    { x: maxX, y: maxY },
  ];
  let best = ox1;
  let bestDist = -1;
  for (const c of corners) {
    const d = Math.hypot(tx - c.x, ty - c.y);
    if (d > bestDist) {
      bestDist = d;
      best = c;
    }
  }
  return best;
}

/**
 * Retrieve or create the per-(profileId, page) Motion session entry.
 * Scoped per Page so tab switches preserve each tab's session and pointer state
 * without leaking CDP sessions or emitting duplicate Motion.createPointer calls.
 */
export async function getMotionEntry(motionMap, profileId, page) {
  if (!page || (typeof page.isClosed === "function" && page.isClosed())) {
    throw new Error("cannot acquire Motion session for a closed page");
  }
  let byPage = motionMap.get(profileId);
  if (!(byPage instanceof Map)) {
    byPage = new Map();
    motionMap.set(profileId, byPage);
  }

  // Prune any closed pages that belonged to this profile.
  for (const [cachedPage, entry] of byPage.entries()) {
    if (
      cachedPage !== page &&
      typeof cachedPage.isClosed === "function" &&
      cachedPage.isClosed()
    ) {
      byPage.delete(cachedPage);
      await entry.session?.detach?.().catch(() => {});
    }
  }

  const existing = byPage.get(page);
  if (existing) return existing;

  const rawSession = await page.context().newCDPSession(page);
  const entry = {
    page,
    session: guardStealthCdpSession(rawSession),
    pointer: false,
    pendingInit: null,
  };
  byPage.set(page, entry);

  if (typeof page.once === "function") {
    page.once("close", () => {
      if (byPage.get(page) === entry) {
        byPage.delete(page);
        if (byPage.size === 0 && motionMap.get(profileId) === byPage) {
          motionMap.delete(profileId);
        }
        entry.session?.detach?.().catch(() => {});
      }
    });
  }

  return entry;
}

/**
 * Initialize the resting cursor off-target once per page session,
 * serialized against concurrent calls.
 */
export async function ensurePointerForEntry(entry, page, target) {
  if (entry.pointer) return;
  if (entry.pendingInit) {
    await entry.pendingInit;
    return;
  }
  entry.pendingInit = (async () => {
    const { vw, vh } = await getViewportSize(entry.session, page);
    const origin = pickOffTarget(target, vw, vh);
    await entry.session.send("Motion.createPointer", origin);
    entry.pointer = true;
  })();
  try {
    await entry.pendingInit;
  } finally {
    entry.pendingInit = null;
  }
}

/**
 * Invalidate and detach a single page's Motion session (e.g. on browser_close_tab).
 */
export async function invalidateMotionPage(motionMap, profileId, page) {
  const byPage = motionMap.get(profileId);
  if (!byPage) return;
  if (byPage instanceof Map) {
    const entry = byPage.get(page);
    if (!entry) return;
    byPage.delete(page);
    if (byPage.size === 0) motionMap.delete(profileId);
    await entry.session?.detach?.().catch(() => {});
    return;
  }
  if (byPage.page === page) {
    motionMap.delete(profileId);
    await byPage.session?.detach?.().catch(() => {});
  }
}

/**
 * Release the pointer for a profile's active page (or all pages if page omitted).
 */
export async function releaseMotionPointer(motionMap, profileId, page) {
  const byPage = motionMap.get(profileId);
  if (!byPage) return;
  const entries =
    byPage instanceof Map
      ? page
        ? byPage.has(page)
          ? [byPage.get(page)]
          : []
        : Array.from(byPage.values())
      : [byPage];
  for (const entry of entries) {
    if (entry?.pointer) {
      await entry.session.send("Motion.destroyPointer").catch(() => {});
      entry.pointer = false;
    }
  }
}
