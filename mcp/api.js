// HTTP client helper for the ShardX launcher API with AbortController timeouts,
// clean handling of network and non-JSON errors, and Zero-CDP / OS-Input / Bus v2 helpers.

import { CONTROL_MODES } from "./security.js";

export { CONTROL_MODES };

export const DEFAULT_API_TIMEOUT_MS = 30_000;
export const START_API_TIMEOUT_MS = 45_000;
export const DEFAULT_BUS_RPC_TIMEOUT_MS = 10_000;
export const MAX_BUS_RPC_TIMEOUT_MS = 60_000;

export function resolveApiTimeoutMs(env = process.env) {
  const raw = env?.SHARDX_API_TIMEOUT_MS;
  if (raw === undefined || raw === "") return DEFAULT_API_TIMEOUT_MS;
  const n = Number(raw);
  return Number.isFinite(n) && n > 0 ? Math.floor(n) : DEFAULT_API_TIMEOUT_MS;
}

function formatApiErrorPayload(data, status) {
  if (data && typeof data === "object" && data.error !== undefined && data.error !== null) {
    if (typeof data.error === "string" && data.error.trim()) {
      return data.error;
    }
    if (typeof data.error === "object") {
      const code = data.error.code !== undefined && data.error.code !== null ? String(data.error.code) : "";
      const message = typeof data.error.message === "string" ? data.error.message : "";
      if (code && message) return `${code}: ${message}`;
      if (message) return message;
      if (code) return code;
      try {
        return JSON.stringify(data.error);
      } catch {
        return `HTTP ${status}`;
      }
    }
    return String(data.error);
  }
  const snippet =
    typeof data === "string" ? data.replace(/\s+/g, " ").trim().slice(0, 200) : "";
  return snippet ? `HTTP ${status}: ${snippet}` : `HTTP ${status}`;
}

export async function apiRequest(
  baseUrl,
  path,
  {
    method = "GET",
    body,
    token = "",
    timeoutMs = DEFAULT_API_TIMEOUT_MS,
    fetchImpl = globalThis.fetch,
  } = {},
) {
  const url = baseUrl.replace(/\/+$/, "") + path;
  const effectiveTimeout =
    Number.isFinite(timeoutMs) && timeoutMs > 0 ? timeoutMs : DEFAULT_API_TIMEOUT_MS;
  const controller = new AbortController();
  const timer = setTimeout(() => {
    controller.abort(new Error(`request timed out after ${effectiveTimeout}ms`));
  }, effectiveTimeout);

  let res;
  let text = "";
  try {
    res = await fetchImpl(url, {
      method,
      signal: controller.signal,
      headers: {
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
        ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
      },
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    text = await res.text();
  } catch (err) {
    if (controller.signal.aborted || err?.name === "AbortError") {
      throw new Error(`${method} ${path} → request timed out after ${effectiveTimeout}ms`);
    }
    const detail = err?.cause?.code || err?.cause?.message || err?.message || String(err);
    throw new Error(`${method} ${path} → network error: ${detail}`);
  } finally {
    clearTimeout(timer);
  }

  let data = null;
  let jsonOk = true;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      jsonOk = false;
      data = text;
    }
  }

  if (!res.ok) {
    const msg = formatApiErrorPayload(data, res.status);
    throw new Error(`${method} ${path} → ${msg}`);
  }

  const ct = String(res.headers?.get?.("content-type") || "");
  if (!jsonOk && /application\/json/i.test(ct)) {
    throw new Error(`${method} ${path} → invalid JSON response (HTTP ${res.status})`);
  }

  return data;
}

function encodeProfileId(profileId) {
  if (typeof profileId !== "string" || !profileId.trim()) {
    throw new Error("profile_id must be a non-empty string");
  }
  return encodeURIComponent(profileId);
}

function compactBody(obj) {
  const out = {};
  for (const [k, v] of Object.entries(obj)) {
    if (v !== undefined) out[k] = v;
  }
  return out;
}

function assertFiniteNumber(value, name) {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    throw new Error(`${name} must be a finite number`);
  }
}

export function buildStartProfileBody({
  headless,
  lean,
  cdp,
  zero_cdp,
  control_mode,
  password,
} = {}) {
  if (control_mode !== undefined && !CONTROL_MODES.includes(control_mode)) {
    throw new Error(`invalid control_mode "${control_mode}" (expected one of: ${CONTROL_MODES.join(", ")})`);
  }
  const body = {
    headless: headless === "light" ? "light" : !!headless,
  };
  if (lean !== undefined) body.lean = lean;
  if (cdp !== undefined) body.cdp = cdp;
  if (zero_cdp !== undefined) body.zero_cdp = zero_cdp;
  if (control_mode !== undefined) body.control_mode = control_mode;
  if (password !== undefined) body.password = password;
  return body;
}

export function recordProfileControlState(controlState, profileId, reqOpts = {}, response = null) {
  const zeroCdp =
    reqOpts.zero_cdp === true ||
    response?.zero_cdp === true ||
    reqOpts.cdp === false;
  const controlMode =
    reqOpts.control_mode ??
    (typeof response?.control_mode === "string" ? response.control_mode : "auto");
  const entry = { zeroCdp, controlMode };
  if (controlState) {
    controlState.set(profileId, entry);
  }
  return entry;
}

export function shouldUseOsInputForProfile(controlState, profileId) {
  const entry = controlState?.get(profileId);
  if (!entry) return false;
  return entry.zeroCdp === true || entry.controlMode === "os_input";
}

export async function startProfileViaApi(
  callApi,
  controlState,
  { id, headless, lean, cdp, zero_cdp, control_mode, password },
  { timeoutMs = START_API_TIMEOUT_MS } = {},
) {
  const enc = encodeProfileId(id);
  const body = buildStartProfileBody({ headless, lean, cdp, zero_cdp, control_mode, password });
  const result = await callApi(`/profiles/${enc}/start`, {
    method: "POST",
    timeoutMs,
    body,
  });
  recordProfileControlState(controlState, id, { cdp, zero_cdp, control_mode }, result);
  return result;
}

export async function getProfileControlStatus(callApi, profileId, controlState) {
  const enc = encodeProfileId(profileId);
  const status = await callApi(`/profiles/${enc}/control`);
  if (controlState && status && typeof status === "object") {
    if (status.running === false) {
      controlState.delete(profileId);
    } else if (status.running === true && status.cdp_enabled === false && !controlState.has(profileId)) {
      controlState.set(profileId, {
        zeroCdp: true,
        controlMode: status.recommended_mode === "os_input" ? "os_input" : "auto",
      });
    }
  }
  return status;
}

export async function osInputMove(
  callApi,
  profileId,
  { x, y, target_width, viewport_offset_x, viewport_offset_y, dpr },
) {
  const enc = encodeProfileId(profileId);
  assertFiniteNumber(x, "x");
  assertFiniteNumber(y, "y");
  const body = compactBody({
    x,
    y,
    target_width,
    viewport_offset_x,
    viewport_offset_y,
    dpr,
  });
  return callApi(`/profiles/${enc}/input/move`, { method: "POST", body });
}

export async function osInputClick(
  callApi,
  profileId,
  { x, y, button, click_count, target_width, viewport_offset_x, viewport_offset_y, dpr },
) {
  const enc = encodeProfileId(profileId);
  assertFiniteNumber(x, "x");
  assertFiniteNumber(y, "y");
  const body = compactBody({
    x,
    y,
    button,
    click_count,
    target_width,
    viewport_offset_x,
    viewport_offset_y,
    dpr,
  });
  return callApi(`/profiles/${enc}/input/click`, { method: "POST", body });
}

export async function osInputDrag(
  callApi,
  profileId,
  { from_x, from_y, to_x, to_y, button, viewport_offset_x, viewport_offset_y, dpr },
) {
  const enc = encodeProfileId(profileId);
  assertFiniteNumber(from_x, "from_x");
  assertFiniteNumber(from_y, "from_y");
  assertFiniteNumber(to_x, "to_x");
  assertFiniteNumber(to_y, "to_y");
  const body = compactBody({
    from_x,
    from_y,
    to_x,
    to_y,
    button,
    viewport_offset_x,
    viewport_offset_y,
    dpr,
  });
  return callApi(`/profiles/${enc}/input/drag`, { method: "POST", body });
}

export async function osInputType(callApi, profileId, { text }) {
  const enc = encodeProfileId(profileId);
  if (typeof text !== "string" || text.length === 0) {
    throw new Error("text must be a non-empty string");
  }
  return callApi(`/profiles/${enc}/input/type`, { method: "POST", body: { text } });
}

export async function osInputKey(callApi, profileId, { key, modifiers }) {
  const enc = encodeProfileId(profileId);
  if (typeof key !== "string" || !key.trim()) {
    throw new Error("key must be a non-empty string");
  }
  const body = compactBody({ key, modifiers });
  return callApi(`/profiles/${enc}/input/key`, { method: "POST", body });
}

export async function osInputScroll(
  callApi,
  profileId,
  { x, y, dx, dy, viewport_offset_x, viewport_offset_y, dpr },
) {
  const enc = encodeProfileId(profileId);
  assertFiniteNumber(x, "x");
  assertFiniteNumber(y, "y");
  assertFiniteNumber(dx, "dx");
  assertFiniteNumber(dy, "dy");
  const body = compactBody({
    x,
    y,
    dx,
    dy,
    viewport_offset_x,
    viewport_offset_y,
    dpr,
  });
  return callApi(`/profiles/${enc}/input/scroll`, { method: "POST", body });
}

export async function callBusRpc(
  callApi,
  profileId,
  { method, params, tab_id, timeout_ms },
) {
  const enc = encodeProfileId(profileId);
  if (typeof method !== "string" || !method.trim()) {
    throw new Error("method must be a non-empty string");
  }
  const clampedTimeout =
    typeof timeout_ms === "number" && Number.isFinite(timeout_ms) && timeout_ms > 0
      ? Math.min(Math.floor(timeout_ms), MAX_BUS_RPC_TIMEOUT_MS)
      : undefined;
  const body = compactBody({
    method: method.trim(),
    params,
    tab_id,
    timeout_ms: clampedTimeout,
  });
  const httpTimeoutMs = (clampedTimeout ?? DEFAULT_BUS_RPC_TIMEOUT_MS) + 5_000;
  return callApi(`/profiles/${enc}/bus/rpc`, {
    method: "POST",
    body,
    timeoutMs: httpTimeoutMs,
  });
}

export async function tryRouteHumanMoveToOsInput(
  callApi,
  controlState,
  { profile_id, selector, x, y, offset_x, offset_y },
) {
  if (!shouldUseOsInputForProfile(controlState, profile_id)) {
    return { routed: false };
  }
  if (!selector && typeof x === "number" && typeof y === "number") {
    const tx = Math.round(x + (typeof offset_x === "number" ? offset_x : 0));
    const ty = Math.round(y + (typeof offset_y === "number" ? offset_y : 0));
    const res = await osInputMove(callApi, profile_id, { x: tx, y: ty });
    return {
      routed: true,
      result: {
        mode: "os_input",
        x: tx,
        y: ty,
        ...(res && typeof res === "object" ? res : {}),
      },
    };
  }
  if (controlState.get(profile_id)?.zeroCdp) {
    throw new Error(
      `profile ${profile_id} is running in zero_cdp mode — pass explicit x and y coordinates to human_move (or resolve element bounds via bus_rpc "dom.bounds")`,
    );
  }
  return { routed: false };
}

export async function tryRouteHumanClickToOsInput(
  callApi,
  controlState,
  { profile_id, selector, x, y, offset_x, offset_y, button, click_count },
) {
  if (!shouldUseOsInputForProfile(controlState, profile_id)) {
    return { routed: false };
  }
  if (!selector && typeof x === "number" && typeof y === "number") {
    const tx = Math.round(x + (typeof offset_x === "number" ? offset_x : 0));
    const ty = Math.round(y + (typeof offset_y === "number" ? offset_y : 0));
    const res = await osInputClick(callApi, profile_id, {
      x: tx,
      y: ty,
      button,
      click_count,
    });
    return {
      routed: true,
      result: {
        mode: "os_input",
        clicked: `${tx},${ty}`,
        x: tx,
        y: ty,
        ...(res && typeof res === "object" ? res : {}),
      },
    };
  }
  if (controlState.get(profile_id)?.zeroCdp) {
    throw new Error(
      `profile ${profile_id} is running in zero_cdp mode — pass explicit x and y coordinates to human_click (or resolve element bounds via bus_rpc "dom.bounds")`,
    );
  }
  return { routed: false };
}

export async function tryRouteHumanTypeToOsInput(
  callApi,
  controlState,
  { profile_id, text },
) {
  if (!shouldUseOsInputForProfile(controlState, profile_id)) {
    return { routed: false };
  }
  const res = await osInputType(callApi, profile_id, { text });
  return {
    routed: true,
    result: {
      mode: "os_input",
      typed: text.length,
      ...(res && typeof res === "object" ? res : {}),
    },
  };
}
