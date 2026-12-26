// Minimal stealth CDP client using Node 22+ built-in global WebSocket (zero
// extra dependencies). Enables ONLY `Page` persistently — never `Runtime.enable`,
// `Network.enable`, `Performance.enable`, `Log.enable`, or
// `Target.setAutoAttach(waitForDebuggerOnStart: true)`.
//
// `DOM.enable` (InspectorDOMAgent) is NEVER held open persistently across idle
// browsing because leaving it active slows DOM mutations 2.5x–5x (flagged by
// anti.bot `st-aut = 90`). Instead, `DOM.*` commands and `withDom(...)` scopes
// enable `DOM` only for the duration of the lookup and immediately call
// `DOM.disable` in `finally`, restoring the ~0.5 ms baseline.

interface WsMessageEvent {
  data: unknown;
}

interface WsLike {
  readonly readyState: number;
  send(data: string): void;
  close(code?: number, reason?: string): void;
  addEventListener(type: "open", listener: () => void): void;
  addEventListener(type: "message", listener: (ev: WsMessageEvent) => void): void;
  addEventListener(type: "error", listener: (ev: unknown) => void): void;
  addEventListener(type: "close", listener: () => void): void;
}

type WsCtor = new (url: string) => WsLike;

interface PendingCall {
  method: string;
  resolve: (value: Record<string, unknown>) => void;
  reject: (err: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

const DEFAULT_TIMEOUT_MS = 30_000;

function globalWebSocketCtor(): WsCtor {
  const ctor = (globalThis as unknown as { WebSocket?: WsCtor }).WebSocket;
  if (typeof ctor !== "function") {
    throw new Error("StealthCdp requires Node.js 22+ built-in WebSocket (globalThis.WebSocket unavailable)");
  }
  return ctor;
}

async function decodeMessageData(data: unknown): Promise<string | null> {
  if (typeof data === "string") return data;
  if (data instanceof ArrayBuffer) return Buffer.from(data).toString("utf8");
  if (ArrayBuffer.isView(data)) {
    return Buffer.from(data.buffer, data.byteOffset, data.byteLength).toString("utf8");
  }
  if (data && typeof data === "object" && "text" in data && typeof (data as { text: unknown }).text === "function") {
    return await (data as { text: () => Promise<string> }).text();
  }
  return null;
}

export class StealthCdp {
  private readonly ws: WsLike;
  private readonly timeoutMs: number;
  private readonly pending = new Map<number, PendingCall>();
  private nextId = 0;
  private _sessionId: string | null = null;
  private _closed = false;
  private domDepth = 0;
  private manualDomEnabled = false;

  private constructor(ws: WsLike, timeoutMs: number) {
    this.ws = ws;
    this.timeoutMs = timeoutMs;
    this.ws.addEventListener("message", (ev) => {
      void this.onMessage(ev.data);
    });
    this.ws.addEventListener("close", () => {
      this.failAll(new Error("CDP socket closed"));
    });
    this.ws.addEventListener("error", () => {
      this.failAll(new Error("CDP socket error"));
    });
  }

  /**
   * Connect to a browser-level (`/devtools/browser/...`) or page-level
   * (`/devtools/page/...`) CDP WebSocket URL and enable only `Page`
   * persistently (`DOM` is enabled strictly on demand and disabled right after).
   */
  static async connect(cdpUrl: string, opts: { timeoutMs?: number } = {}): Promise<StealthCdp> {
    const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    const Ws = globalWebSocketCtor();
    const ws = await new Promise<WsLike>((resolve, reject) => {
      const sock = new Ws(cdpUrl);
      let settled = false;
      const done = (fn: () => void) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        fn();
      };
      const timer = setTimeout(() => {
        done(() => {
          try { sock.close(); } catch { /* ignore */ }
          reject(new Error(`connect stealth CDP ${cdpUrl}: timed out`));
        });
      }, timeoutMs);
      sock.addEventListener("open", () => done(() => resolve(sock)));
      sock.addEventListener("error", () => done(() => reject(new Error(`connect stealth CDP ${cdpUrl}: connection error`))));
      sock.addEventListener("close", () => done(() => reject(new Error(`connect stealth CDP ${cdpUrl}: closed before open`))));
    });

    const client = new StealthCdp(ws, timeoutMs);
    try {
      if (cdpUrl.includes("/devtools/browser/")) {
        const targets = await client.rawSend("Target.getTargets", {}, null, timeoutMs);
        const infos = Array.isArray(targets["targetInfos"]) ? targets["targetInfos"] as Record<string, unknown>[] : [];
        let targetId = infos.find((t) => t["type"] === "page" && typeof t["targetId"] === "string")?.["targetId"] as string | undefined;
        if (!targetId) {
          const created = await client.rawSend("Target.createTarget", { url: "about:blank" }, null, timeoutMs);
          if (typeof created["targetId"] !== "string" || !created["targetId"]) {
            throw new Error("Target.createTarget returned no targetId");
          }
          targetId = created["targetId"];
        }
        const attached = await client.rawSend(
          "Target.attachToTarget",
          { targetId, flatten: true },
          null,
          timeoutMs,
        );
        if (typeof attached["sessionId"] !== "string" || !attached["sessionId"]) {
          throw new Error("Target.attachToTarget returned no sessionId");
        }
        client._sessionId = attached["sessionId"];
      }

      // Enable ONLY Page persistently — never Runtime.enable, Network.enable,
      // or persistent DOM.enable (which adds 2.5x–5x DOM mutation overhead).
      await client.rawSend("Page.enable", {}, client._sessionId, timeoutMs);
      return client;
    } catch (err) {
      try { ws.close(); } catch { /* ignore */ }
      throw err;
    }
  }

  /** The attached flattened target session id, when connected via a browser endpoint. */
  get sessionId(): string | null {
    return this._sessionId;
  }

  /** Navigate the active page to `url` via `Page.navigate`. */
  async navigate(url: string): Promise<Record<string, unknown>> {
    return this.send("Page.navigate", { url });
  }

  /**
   * Run `fn` inside a scoped `DOM.enable` -> `fn` -> `DOM.disable` block so
   * multi-step DOM queries (`DOM.getDocument` -> `DOM.querySelector` ->
   * `DOM.getBoxModel`) share valid `nodeId`s while always disabling `DOM` in
   * `finally` (even if `fn` throws) to avoid InspectorDOMAgent timing leaks.
   */
  async withDom<T>(fn: (cdp: StealthCdp) => Promise<T>): Promise<T> {
    const shouldToggle = this.domDepth === 0 && !this.manualDomEnabled;
    if (shouldToggle) {
      await this.rawSend("DOM.enable", {}, this._sessionId, this.timeoutMs);
    }
    this.domDepth += 1;
    try {
      return await fn(this);
    } finally {
      this.domDepth -= 1;
      if (this.domDepth === 0 && !this.manualDomEnabled) {
        try {
          await this.rawSend("DOM.disable", {}, this._sessionId, this.timeoutMs);
        } catch {
          /* best-effort cleanup: socket may already be closed */
        }
      }
    }
  }

  /**
   * Send an arbitrary CDP command and await its `result` payload.
   * Browser-level `Browser.*` and `Target.*` commands omit `sessionId`;
   * page-level commands (including `Page.*`, `DOM.*`, `Motion.*`) include it.
   *
   * Single `DOM.*` commands outside a `withDom` scope are automatically
   * wrapped in `DOM.enable` -> command -> `DOM.disable` (in `finally`) so
   * `InspectorDOMAgent` is never left active.
   */
  async send(method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    if (method === "DOM.enable") {
      const res = await this.rawSend(method, params, this._sessionId, this.timeoutMs);
      this.manualDomEnabled = true;
      return res;
    }
    if (method === "DOM.disable") {
      this.manualDomEnabled = false;
      return this.rawSend(method, params, this._sessionId, this.timeoutMs);
    }
    if (method.startsWith("DOM.") && this.domDepth === 0 && !this.manualDomEnabled) {
      return this.withDom(() => this.rawSend(method, params, this._sessionId, this.timeoutMs));
    }
    const sid = method.startsWith("Browser.") || method.startsWith("Target.")
      ? null
      : this._sessionId;
    return this.rawSend(method, params, sid, this.timeoutMs);
  }

  /** Request `Browser.close` (best-effort) and close the underlying WebSocket. */
  async close(): Promise<void> {
    if (this._closed) return;
    this._closed = true;
    try {
      await this.rawSend("Browser.close", {}, null, 2000);
    } catch {
      /* browser may close socket immediately on Browser.close */
    }
    this.failAll(new Error("StealthCdp closed"));
    try {
      this.ws.close();
    } catch {
      /* ignore */
    }
  }

  private rawSend(
    method: string,
    params: Record<string, unknown>,
    sessionId: string | null,
    timeoutMs: number,
  ): Promise<Record<string, unknown>> {
    const id = ++this.nextId;
    const payload: Record<string, unknown> = { id, method, params };
    if (sessionId !== null) payload["sessionId"] = sessionId;

    return new Promise<Record<string, unknown>>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP ${method} timed out`));
      }, timeoutMs);
      this.pending.set(id, { method, resolve, reject, timer });
      try {
        this.ws.send(JSON.stringify(payload));
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(err instanceof Error ? err : new Error(String(err)));
      }
    });
  }

  private async onMessage(raw: unknown): Promise<void> {
    const text = await decodeMessageData(raw);
    if (!text) return;
    let msg: Record<string, unknown>;
    try {
      msg = JSON.parse(text) as Record<string, unknown>;
    } catch {
      return;
    }
    const id = msg["id"];
    if (typeof id !== "number") return; // async CDP event — ignore
    const call = this.pending.get(id);
    if (!call) return;
    this.pending.delete(id);
    clearTimeout(call.timer);
    if (msg["error"] !== undefined) {
      call.reject(new Error(`CDP ${call.method} error: ${JSON.stringify(msg["error"])}`));
      return;
    }
    const res = msg["result"];
    call.resolve((res && typeof res === "object" && !Array.isArray(res)) ? (res as Record<string, unknown>) : {});
  }

  private failAll(err: Error): void {
    for (const [id, call] of this.pending) {
      this.pending.delete(id);
      clearTimeout(call.timer);
      call.reject(err);
    }
  }
}
