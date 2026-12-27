// NDJSON-over-TCP Control Bus v2 protocol client matching `docs/control-bus-v2.md`.
//
// Features:
//   • Loopback TCP (`127.0.0.1:<port>`) with `TCP_NODELAY` enabled immediately
//   • Control Bus v2 `Hello` handshake (`protocol_version: 2`, `capabilities: ["rpc-v2"]`)
//   • Concurrent correlated RPCs (`{ id, tab_id?, method, params }` ↔ `{ id, ok, result?, error? }`)
//     supporting out-of-order responses, string or integer `id`, optional `"v": 2`,
//     and string or numeric `error.code`
//   • Per-RPC timeout cleanup (no leaked pending entries) and immediate EOF / disconnect drain
//   • Zero external dependencies (Node built-in `node:net` only)

import { connect, type Socket } from "node:net";

export const BUS_PROTOCOL_VERSION = 2;
export const BUS_CAPABILITY_RPC_V2 = "rpc-v2";
const DEFAULT_BUS_TIMEOUT_MS = 10_000;
const MAX_LINE_BYTES = 16 * 1024 * 1024;

export interface BusWindowBox {
  w: number;
  h: number;
  max_w: number;
  max_h: number;
  fixed: boolean;
}

export interface BusHello {
  hello: string;
  token?: string;
  profile?: string;
  win?: BusWindowBox;
  quit?: boolean;
  protocol_version?: number | null;
  capabilities?: string[];
}

export interface BusClientOptions {
  /** Loopback host (default `"127.0.0.1"`). */
  host?: string;
  /** Control Bus TCP port (`1..65535`). */
  port: number;
  /** Per-session bus authentication token. */
  token?: string;
  /** Sync group name sent in `Hello.hello` (default `"default"`). */
  group?: string;
  /** Profile identifier sent in `Hello.profile` (default `""`). */
  profile?: string;
  /** Optional window box sent in `Hello.win`. */
  win?: Partial<BusWindowBox>;
  /** Whether this peer advertises `{"quit":true}` support (default `true`). */
  quit?: boolean;
  /** Protocol version advertised in `Hello` (default `2`). */
  protocolVersion?: number;
  /** Capability tokens advertised in `Hello` (default `["rpc-v2"]`). */
  capabilities?: string[];
  /** Default connect & RPC timeout in milliseconds (default `10000`). */
  timeoutMs?: number;
  /** Send the v2 `Hello` handshake immediately after connect (default `true`). */
  sendHello?: boolean;
}

export interface BusRpcOptions {
  tabId?: string;
  timeoutMs?: number;
}

export class BusRpcError extends Error {
  readonly code: string;
  readonly rpcId?: string;

  constructor(code: string, message: string, rpcId?: string) {
    super(message ? `${code}: ${message}` : code);
    this.name = "BusRpcError";
    this.code = code;
    this.rpcId = rpcId;
  }
}

/** Normalize a JSON RPC correlation ID (non-empty string or safe integer) to its canonical string key. */
export function normalizeRpcId(id: unknown): string | null {
  if (typeof id === "string") {
    return id.length > 0 ? id : null;
  }
  if (typeof id === "number" && Number.isInteger(id) && Number.isSafeInteger(id)) {
    return String(id);
  }
  return null;
}

/** Whether a parsed JSON object is a Control Bus v2 RPC frame (must never fan out as a v1 action). */
export function isV2RpcPacket(obj: unknown): boolean {
  if (!obj || typeof obj !== "object" || Array.isArray(obj)) return false;
  const m = obj as Record<string, unknown>;
  if (m["v"] === 2) return true;
  return (
    "id" in m &&
    ("method" in m || "ok" in m || "result" in m || "error" in m)
  );
}

/** Whether a parsed JSON object is a legacy v1 mirrored action (`"t"` present and not a v2 RPC packet). */
export function isBusActionPacket(obj: unknown): boolean {
  if (!obj || typeof obj !== "object" || Array.isArray(obj)) return false;
  if (isV2RpcPacket(obj)) return false;
  return "t" in (obj as Record<string, unknown>);
}

/** Capability negotiation rule from `docs/control-bus-v2.md` §3. */
export function helloSupportsRpc(hello: Partial<BusHello> | null | undefined): boolean {
  if (!hello) return false;
  if (typeof hello.protocol_version === "number" && hello.protocol_version >= 2) {
    return true;
  }
  return Array.isArray(hello.capabilities) && hello.capabilities.includes(BUS_CAPABILITY_RPC_V2);
}

interface PendingRpc {
  resolve: (value: unknown) => void;
  reject: (err: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

export class BusClient {
  private readonly socket: Socket;
  private readonly defaultTimeoutMs: number;
  private readonly pending = new Map<string, PendingRpc>();
  private readBuf: Buffer = Buffer.alloc(0);
  private nextRpcId = 0;
  private _closed = false;
  private _peerHello: BusHello | null = null;

  private constructor(socket: Socket, defaultTimeoutMs: number) {
    this.socket = socket;
    this.defaultTimeoutMs = defaultTimeoutMs;
    this.socket.setNoDelay(true);

    this.socket.on("data", (chunk: Buffer) => {
      this.onData(chunk);
    });
    this.socket.on("end", () => {
      this.handleDisconnect("control bus socket reached EOF");
    });
    this.socket.on("close", () => {
      this.handleDisconnect("control bus socket closed");
    });
    this.socket.on("error", (err: Error) => {
      this.handleDisconnect(`control bus socket error: ${err.message}`);
    });
  }

  /**
   * Connect to a Control Bus v2 TCP endpoint, enable `TCP_NODELAY`, and
   * transmit the NDJSON `Hello` greeting (unless `sendHello: false`).
   */
  static async connect(opts: BusClientOptions): Promise<BusClient> {
    if (!Number.isInteger(opts.port) || opts.port < 1 || opts.port > 65535) {
      throw new RangeError(`port must be an integer 1..65535, got ${opts.port}`);
    }
    const host = opts.host ?? "127.0.0.1";
    const timeoutMs =
      typeof opts.timeoutMs === "number" && Number.isFinite(opts.timeoutMs) && opts.timeoutMs > 0
        ? Math.floor(opts.timeoutMs)
        : DEFAULT_BUS_TIMEOUT_MS;

    const socket = await new Promise<Socket>((resolve, reject) => {
      const sock = connect({ host, port: opts.port });
      let settled = false;
      const done = (fn: () => void) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        sock.removeListener("connect", onConnect);
        sock.removeListener("error", onError);
        fn();
      };
      const onConnect = () => done(() => resolve(sock));
      const onError = (err: Error) =>
        done(() => {
          sock.destroy();
          reject(new BusRpcError("DISCONNECTED", `connect ${host}:${opts.port} failed: ${err.message}`));
        });
      const timer = setTimeout(() => {
        done(() => {
          sock.destroy();
          reject(new BusRpcError("TIMEOUT", `connect ${host}:${opts.port} timed out after ${timeoutMs}ms`));
        });
      }, timeoutMs);
      sock.once("connect", onConnect);
      sock.once("error", onError);
    });

    const client = new BusClient(socket, timeoutMs);
    if (opts.sendHello !== false) {
      const win: BusWindowBox = {
        w: opts.win?.w ?? 0,
        h: opts.win?.h ?? 0,
        max_w: opts.win?.max_w ?? 0,
        max_h: opts.win?.max_h ?? 0,
        fixed: opts.win?.fixed ?? false,
      };
      const hello: BusHello = {
        hello: opts.group ?? "default",
        token: opts.token ?? "",
        profile: opts.profile ?? "",
        win,
        quit: opts.quit ?? true,
        protocol_version: opts.protocolVersion ?? BUS_PROTOCOL_VERSION,
        capabilities: opts.capabilities ?? [BUS_CAPABILITY_RPC_V2],
      };
      await client.writeLine(hello);
    }
    return client;
  }

  /** Whether the underlying TCP connection has closed. */
  get closed(): boolean {
    return this._closed;
  }

  /** Number of currently in-flight correlated RPC requests. */
  get pendingCount(): number {
    return this.pending.size;
  }

  /** Peer `Hello` greeting if one was received on this socket. */
  get peerHello(): BusHello | null {
    return this._peerHello;
  }

  /** Send a raw NDJSON object line on the bus socket. */
  sendLine(payload: Record<string, unknown>): Promise<void> {
    return this.writeLine(payload);
  }

  /**
   * Issue a correlated Control Bus v2 RPC call and resolve with `result`.
   * Multiple concurrent calls may be in-flight simultaneously and resolve out of order.
   */
  rpc<T = unknown>(
    method: string,
    params: Record<string, unknown> = {},
    opts: BusRpcOptions = {},
  ): Promise<T> {
    if (typeof method !== "string" || !method.trim()) {
      return Promise.reject(new BusRpcError("INVALID_PARAMS", "method must be a non-empty string"));
    }
    if (this._closed || this.socket.destroyed) {
      this._closed = true;
      return Promise.reject(new BusRpcError("DISCONNECTED", "control bus client is closed"));
    }

    const timeoutMs =
      typeof opts.timeoutMs === "number" && Number.isFinite(opts.timeoutMs) && opts.timeoutMs > 0
        ? Math.floor(opts.timeoutMs)
        : this.defaultTimeoutMs;
    const id = String(++this.nextRpcId);
    const frame: Record<string, unknown> = {
      id,
      method: method.trim(),
      params: params ?? {},
    };
    if (opts.tabId !== undefined && opts.tabId !== "") {
      frame["tab_id"] = opts.tabId;
    }

    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.pending.delete(id)) {
          reject(new BusRpcError("TIMEOUT", `bus rpc '${method}' timed out after ${timeoutMs}ms`, id));
        }
      }, timeoutMs);
      this.pending.set(id, {
        resolve: resolve as (v: unknown) => void,
        reject,
        timer,
      });

      this.writeLine(frame).catch((err: unknown) => {
        const entry = this.pending.get(id);
        if (entry) {
          this.pending.delete(id);
          clearTimeout(entry.timer);
          entry.reject(
            err instanceof BusRpcError
              ? err
              : new BusRpcError("DISCONNECTED", err instanceof Error ? err.message : String(err), id),
          );
        }
      });
    });
  }

  /** Convenience helper for `nav.goto`. */
  navGoto(
    url: string,
    opts: BusRpcOptions & { waitUntil?: "commit" | "domcontentloaded" | "load" } = {},
  ): Promise<Record<string, unknown>> {
    const params: Record<string, unknown> = { url };
    if (opts.waitUntil) params["wait_until"] = opts.waitUntil;
    if (opts.timeoutMs) params["timeout_ms"] = opts.timeoutMs;
    return this.rpc("nav.goto", params, opts);
  }

  /** Convenience helper for `dom.query`. */
  domQuery(
    selector: string,
    opts: BusRpcOptions & { all?: boolean; pierceShadow?: boolean } = {},
  ): Promise<Record<string, unknown>> {
    const params: Record<string, unknown> = { selector };
    if (opts.all !== undefined) params["all"] = opts.all;
    if (opts.pierceShadow !== undefined) params["pierce_shadow"] = opts.pierceShadow;
    return this.rpc("dom.query", params, opts);
  }

  /** Convenience helper for `dom.bounds`. */
  domBounds(selector: string, opts: BusRpcOptions = {}): Promise<Record<string, unknown>> {
    return this.rpc("dom.bounds", { selector }, opts);
  }

  /** Convenience helper for `page.info`. */
  pageInfo(opts: BusRpcOptions = {}): Promise<Record<string, unknown>> {
    return this.rpc("page.info", {}, opts);
  }

  /** Convenience helper for `page.metrics`. */
  pageMetrics(opts: BusRpcOptions = {}): Promise<Record<string, unknown>> {
    return this.rpc("page.metrics", {}, opts);
  }

  /** Convenience helper for `tab.list`. */
  tabList(opts: BusRpcOptions = {}): Promise<Record<string, unknown>> {
    return this.rpc("tab.list", {}, opts);
  }

  /** Close the TCP connection cleanly and fail any remaining pending RPCs with `DISCONNECTED`. */
  async close(): Promise<void> {
    if (this._closed && this.socket.destroyed) return;
    this.handleDisconnect("control bus client closed");
    await new Promise<void>((resolve) => {
      if (this.socket.destroyed) {
        resolve();
        return;
      }
      const finish = () => resolve();
      this.socket.once("close", finish);
      this.socket.end(() => {
        if (!this.socket.destroyed) this.socket.destroy();
      });
    });
  }

  private writeLine(payload: object): Promise<void> {
    if (this._closed || this.socket.destroyed) {
      return Promise.reject(new BusRpcError("DISCONNECTED", "control bus socket is closed"));
    }
    const line = `${JSON.stringify(payload)}\n`;
    return new Promise<void>((resolve, reject) => {
      this.socket.write(line, "utf8", (err) => {
        if (err) {
          reject(new BusRpcError("DISCONNECTED", `write failed: ${err.message}`));
        } else {
          resolve();
        }
      });
    });
  }

  private onData(chunk: Buffer): void {
    this.readBuf = this.readBuf.length === 0 ? chunk : Buffer.concat([this.readBuf, chunk]);
    let nl = this.readBuf.indexOf(0x0a);
    while (nl !== -1) {
      const lineBuf = this.readBuf.subarray(0, nl);
      this.readBuf = this.readBuf.subarray(nl + 1);
      const line = lineBuf.toString("utf8").replace(/\r$/, "").trim();
      if (line.length > 0) {
        this.onLine(line);
      }
      nl = this.readBuf.indexOf(0x0a);
    }
    if (this.readBuf.length > MAX_LINE_BYTES) {
      this.readBuf = Buffer.alloc(0);
      this.socket.destroy(new Error(`NDJSON line exceeded ${MAX_LINE_BYTES} bytes`));
    }
  }

  private onLine(line: string): void {
    let parsed: unknown;
    try {
      parsed = JSON.parse(line);
    } catch {
      return;
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return;
    const m = parsed as Record<string, unknown>;

    if (typeof m["hello"] === "string") {
      this._peerHello = m as unknown as BusHello;
      return;
    }

    // Incoming RPC replies carry `id`, must NOT carry `method`, and include at least one of ok/result/error.
    if ("method" in m) return;
    if (!("ok" in m || "result" in m || "error" in m)) return;
    const id = normalizeRpcId(m["id"]);
    if (!id) return;

    const entry = this.pending.get(id);
    if (!entry) return;
    this.pending.delete(id);
    clearTimeout(entry.timer);

    const rawError = m["error"];
    let parsedErr: BusRpcError | null = null;
    if (rawError !== undefined && rawError !== null) {
      if (typeof rawError === "object" && !Array.isArray(rawError)) {
        const eo = rawError as Record<string, unknown>;
        const rawCode = eo["code"];
        const code =
          typeof rawCode === "string" && rawCode.length > 0
            ? rawCode
            : typeof rawCode === "number"
              ? String(rawCode)
              : "RPC_ERROR";
        const message =
          typeof eo["message"] === "string"
            ? eo["message"]
            : JSON.stringify(rawError);
        parsedErr = new BusRpcError(code, message, id);
      } else {
        parsedErr = new BusRpcError("RPC_ERROR", String(rawError), id);
      }
    }

    const ok = typeof m["ok"] === "boolean" ? m["ok"] : parsedErr === null;
    if (!ok || parsedErr !== null) {
      entry.reject(parsedErr ?? new BusRpcError("RPC_ERROR", "RPC failed", id));
      return;
    }
    entry.resolve("result" in m ? m["result"] : null);
  }

  private handleDisconnect(reason: string): void {
    this._closed = true;
    this.readBuf = Buffer.alloc(0);
    for (const [id, entry] of this.pending) {
      this.pending.delete(id);
      clearTimeout(entry.timer);
      entry.reject(new BusRpcError("DISCONNECTED", reason, id));
    }
  }
}
