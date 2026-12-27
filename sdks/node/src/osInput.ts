// HTTP client for the ShardBrowser Launcher Zero-CDP Control Plane:
//   GET  /profiles/:id/control
//   POST /profiles/:id/input/{move,click,drag,type,key,scroll}
//   POST /profiles/:id/bus/rpc
//
// Zero extra dependencies — uses Node 18+ built-in `fetch` + `AbortController`.

export type ControlMode = "auto" | "os_input" | "motion_cdp";
export type OsInputButton = "left" | "middle" | "right";

export const DEFAULT_LAUNCHER_API_URL = "http://127.0.0.1:40325";
export const DEFAULT_OS_INPUT_TIMEOUT_MS = 30_000;
export const DEFAULT_BUS_RPC_TIMEOUT_MS = 10_000;
export const MAX_BUS_RPC_TIMEOUT_MS = 60_000;

export interface OsInputClientOptions {
  /** Base URL of the ShardBrowser Launcher local API (default `http://127.0.0.1:40325`). */
  baseUrl?: string;
  /** Bearer token from Settings → API & MCP. */
  token?: string;
  /** Default HTTP request timeout in milliseconds (default `30000`). */
  timeoutMs?: number;
  /** Optional custom fetch implementation (useful for tests). */
  fetchImpl?: typeof globalThis.fetch;
}

export interface ProfileControlStatus {
  profile_id: string;
  running: boolean;
  pid: number | null;
  cdp_enabled: boolean;
  cdp_ws_url: string | null;
  bus_connected: boolean;
  bus_rpc_v2: boolean;
  os_input_available: boolean;
  os_input_backend: string;
  recommended_mode: ControlMode | string;
}

export interface OsMoveOptions {
  targetWidth?: number;
  viewportOffsetX?: number;
  viewportOffsetY?: number;
  dpr?: number;
}

export interface OsClickOptions extends OsMoveOptions {
  button?: OsInputButton;
  clickCount?: number;
}

export interface OsDragOptions {
  button?: OsInputButton;
  viewportOffsetX?: number;
  viewportOffsetY?: number;
  dpr?: number;
}

export interface OsKeyOptions {
  modifiers?: string[];
}

export interface OsScrollOptions {
  viewportOffsetX?: number;
  viewportOffsetY?: number;
  dpr?: number;
}

export interface BusRpcCallOptions {
  tabId?: string;
  timeoutMs?: number;
}

export class OsInputError extends Error {
  readonly status?: number;
  readonly code?: string;
  readonly body?: unknown;

  constructor(
    message: string,
    opts: { status?: number; code?: string; body?: unknown } = {},
  ) {
    super(message);
    this.name = "OsInputError";
    this.status = opts.status;
    this.code = opts.code;
    this.body = opts.body;
  }
}

function encodeProfileId(profileId: string): string {
  if (typeof profileId !== "string" || !profileId.trim()) {
    throw new TypeError("profileId must be a non-empty string");
  }
  return encodeURIComponent(profileId);
}

function assertFinite(value: number, name: string): void {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    throw new RangeError(`${name} must be a finite number`);
  }
}

function addOptionalFinite(target: Record<string, unknown>, key: string, value: number | undefined): void {
  if (value !== undefined) {
    assertFinite(value, key);
    target[key] = value;
  }
}

function extractErrorDetails(data: unknown, status: number): { message: string; code?: string } {
  if (data && typeof data === "object" && !Array.isArray(data)) {
    const rec = data as Record<string, unknown>;
    const topCode =
      typeof rec["code"] === "string" && rec["code"].trim() ? rec["code"] : undefined;
    const err = rec["error"];
    if (typeof err === "string" && err.trim()) {
      return topCode ? { message: err, code: topCode } : { message: err };
    }
    if (err && typeof err === "object" && !Array.isArray(err)) {
      const eo = err as Record<string, unknown>;
      const code = eo["code"] !== undefined && eo["code"] !== null ? String(eo["code"]) : undefined;
      const msg = typeof eo["message"] === "string" && eo["message"].trim() ? eo["message"] : undefined;
      if (code && msg) return { message: `${code}: ${msg}`, code };
      if (msg) return { message: msg, code };
      if (code) return { message: code, code };
    }
  }
  if (typeof data === "string") {
    const snippet = data.replace(/\s+/g, " ").trim().slice(0, 200);
    if (snippet) return { message: `HTTP ${status}: ${snippet}` };
  }
  return { message: `HTTP ${status}` };
}

export class OsInputClient {
  readonly baseUrl: string;
  private readonly token: string;
  private readonly timeoutMs: number;
  private readonly fetchImpl: typeof globalThis.fetch;

  constructor(opts: OsInputClientOptions = {}) {
    this.baseUrl = (opts.baseUrl ?? DEFAULT_LAUNCHER_API_URL).replace(/\/+$/, "");
    this.token = opts.token ?? "";
    this.timeoutMs =
      typeof opts.timeoutMs === "number" && Number.isFinite(opts.timeoutMs) && opts.timeoutMs > 0
        ? Math.floor(opts.timeoutMs)
        : DEFAULT_OS_INPUT_TIMEOUT_MS;
    this.fetchImpl = opts.fetchImpl ?? globalThis.fetch;
  }

  /** Query live Zero-CDP / Control Bus v2 / OS-Input capabilities for `profileId`. */
  async controlStatus(profileId: string): Promise<ProfileControlStatus> {
    const enc = encodeProfileId(profileId);
    const data = await this.request("GET", `/profiles/${enc}/control`);
    return data as ProfileControlStatus;
  }

  /** Move the OS cursor along a human trajectory to viewport coordinates `(x, y)`. */
  async move(
    profileId: string,
    x: number,
    y: number,
    opts: OsMoveOptions = {},
  ): Promise<Record<string, unknown>> {
    const enc = encodeProfileId(profileId);
    assertFinite(x, "x");
    assertFinite(y, "y");
    const body: Record<string, unknown> = { x, y };
    addOptionalFinite(body, "target_width", opts.targetWidth);
    addOptionalFinite(body, "viewport_offset_x", opts.viewportOffsetX);
    addOptionalFinite(body, "viewport_offset_y", opts.viewportOffsetY);
    addOptionalFinite(body, "dpr", opts.dpr);
    return (await this.request("POST", `/profiles/${enc}/input/move`, body)) as Record<string, unknown>;
  }

  /** Move and click at viewport coordinates `(x, y)` via native OS input. */
  async click(
    profileId: string,
    x: number,
    y: number,
    opts: OsClickOptions = {},
  ): Promise<Record<string, unknown>> {
    const enc = encodeProfileId(profileId);
    assertFinite(x, "x");
    assertFinite(y, "y");
    const body: Record<string, unknown> = { x, y };
    if (opts.button !== undefined) body["button"] = opts.button;
    if (opts.clickCount !== undefined) {
      if (!Number.isInteger(opts.clickCount) || opts.clickCount < 1 || opts.clickCount > 3) {
        throw new RangeError("clickCount must be an integer 1..3");
      }
      body["click_count"] = opts.clickCount;
    }
    addOptionalFinite(body, "target_width", opts.targetWidth);
    addOptionalFinite(body, "viewport_offset_x", opts.viewportOffsetX);
    addOptionalFinite(body, "viewport_offset_y", opts.viewportOffsetY);
    addOptionalFinite(body, "dpr", opts.dpr);
    return (await this.request("POST", `/profiles/${enc}/input/click`, body)) as Record<string, unknown>;
  }

  /** Press, drag from `(fromX, fromY)` to `(toX, toY)`, and release via native OS input. */
  async drag(
    profileId: string,
    fromX: number,
    fromY: number,
    toX: number,
    toY: number,
    opts: OsDragOptions = {},
  ): Promise<Record<string, unknown>> {
    const enc = encodeProfileId(profileId);
    assertFinite(fromX, "fromX");
    assertFinite(fromY, "fromY");
    assertFinite(toX, "toX");
    assertFinite(toY, "toY");
    const body: Record<string, unknown> = {
      from_x: fromX,
      from_y: fromY,
      to_x: toX,
      to_y: toY,
    };
    if (opts.button !== undefined) body["button"] = opts.button;
    addOptionalFinite(body, "viewport_offset_x", opts.viewportOffsetX);
    addOptionalFinite(body, "viewport_offset_y", opts.viewportOffsetY);
    addOptionalFinite(body, "dpr", opts.dpr);
    return (await this.request("POST", `/profiles/${enc}/input/drag`, body)) as Record<string, unknown>;
  }

  /** Type text into the focused element with human keystroke timing via native OS input. */
  async type(profileId: string, text: string): Promise<Record<string, unknown>> {
    const enc = encodeProfileId(profileId);
    if (typeof text !== "string" || text.length === 0) {
      throw new TypeError("text must be a non-empty string");
    }
    return (await this.request("POST", `/profiles/${enc}/input/type`, { text })) as Record<string, unknown>;
  }

  /** Press a keyboard key (with optional modifier chord) via native OS input. */
  async key(
    profileId: string,
    key: string,
    opts: OsKeyOptions = {},
  ): Promise<Record<string, unknown>> {
    const enc = encodeProfileId(profileId);
    if (typeof key !== "string" || !key.trim()) {
      throw new TypeError("key must be a non-empty string");
    }
    const body: Record<string, unknown> = { key };
    if (opts.modifiers !== undefined) body["modifiers"] = opts.modifiers;
    return (await this.request("POST", `/profiles/${enc}/input/key`, body)) as Record<string, unknown>;
  }

  /** Scroll the mouse wheel by `(dx, dy)` at viewport coordinates `(x, y)` via native OS input. */
  async scroll(
    profileId: string,
    x: number,
    y: number,
    dx: number,
    dy: number,
    opts: OsScrollOptions = {},
  ): Promise<Record<string, unknown>> {
    const enc = encodeProfileId(profileId);
    assertFinite(x, "x");
    assertFinite(y, "y");
    assertFinite(dx, "dx");
    assertFinite(dy, "dy");
    const body: Record<string, unknown> = { x, y, dx, dy };
    addOptionalFinite(body, "viewport_offset_x", opts.viewportOffsetX);
    addOptionalFinite(body, "viewport_offset_y", opts.viewportOffsetY);
    addOptionalFinite(body, "dpr", opts.dpr);
    return (await this.request("POST", `/profiles/${enc}/input/scroll`, body)) as Record<string, unknown>;
  }

  /** Invoke a Control Bus v2 RPC method via `POST /profiles/:id/bus/rpc` and return `result`. */
  async busRpc<T = unknown>(
    profileId: string,
    method: string,
    params?: Record<string, unknown>,
    opts: BusRpcCallOptions = {},
  ): Promise<T> {
    const enc = encodeProfileId(profileId);
    if (typeof method !== "string" || !method.trim()) {
      throw new TypeError("method must be a non-empty string");
    }
    const body: Record<string, unknown> = { method: method.trim() };
    if (params !== undefined) body["params"] = params;
    if (opts.tabId !== undefined) body["tab_id"] = opts.tabId;
    let clampedRpcTimeout: number | undefined;
    if (opts.timeoutMs !== undefined) {
      if (!Number.isFinite(opts.timeoutMs) || opts.timeoutMs <= 0) {
        throw new RangeError("timeoutMs must be a positive number");
      }
      clampedRpcTimeout = Math.min(Math.floor(opts.timeoutMs), MAX_BUS_RPC_TIMEOUT_MS);
      body["timeout_ms"] = clampedRpcTimeout;
    }
    const httpTimeoutMs = Math.max(
      this.timeoutMs,
      (clampedRpcTimeout ?? DEFAULT_BUS_RPC_TIMEOUT_MS) + 5_000,
    );
    const data = await this.request("POST", `/profiles/${enc}/bus/rpc`, body, httpTimeoutMs);
    if (data && typeof data === "object" && !Array.isArray(data)) {
      const rec = data as Record<string, unknown>;
      if (rec["ok"] === false) {
        const { message, code } = extractErrorDetails(rec, 200);
        throw new OsInputError(`POST /profiles/${enc}/bus/rpc → ${message}`, {
          status: 200,
          code,
          body: rec,
        });
      }
      if ("result" in rec) {
        return rec["result"] as T;
      }
    }
    return data as T;
  }

  private async request(
    method: "GET" | "POST",
    path: string,
    body?: Record<string, unknown>,
    timeoutMs: number = this.timeoutMs,
  ): Promise<unknown> {
    const url = `${this.baseUrl}${path}`;
    const controller = new AbortController();
    const timer = setTimeout(() => {
      controller.abort(new Error(`request timed out after ${timeoutMs}ms`));
    }, timeoutMs);

    const headers: Record<string, string> = { Accept: "application/json" };
    if (this.token) headers["Authorization"] = `Bearer ${this.token}`;
    if (body !== undefined) headers["Content-Type"] = "application/json";

    let res: Response;
    let text = "";
    try {
      res = await this.fetchImpl(url, {
        method,
        signal: controller.signal,
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });
      text = await res.text();
    } catch (err: unknown) {
      if (controller.signal.aborted || (err instanceof Error && err.name === "AbortError")) {
        throw new OsInputError(`${method} ${path} → request timed out after ${timeoutMs}ms`, {
          code: "TIMEOUT",
        });
      }
      const msg = err instanceof Error ? err.message : String(err);
      throw new OsInputError(`${method} ${path} → network error: ${msg}`, {
        code: "NETWORK_ERROR",
      });
    } finally {
      clearTimeout(timer);
    }

    let data: unknown = null;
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
      const { message, code } = extractErrorDetails(data, res.status);
      throw new OsInputError(`${method} ${path} → ${message}`, {
        status: res.status,
        code,
        body: data,
      });
    }

    const ct = String(res.headers.get("content-type") ?? "");
    if (!jsonOk && /application\/json/i.test(ct)) {
      throw new OsInputError(`${method} ${path} → invalid JSON response (HTTP ${res.status})`, {
        status: res.status,
        code: "INVALID_JSON",
        body: text,
      });
    }

    return data;
  }
}
