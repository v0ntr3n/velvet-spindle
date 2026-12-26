// HTTP client helper for the ShardX launcher API with AbortController timeouts
// and clean handling of network and non-JSON errors.

export const DEFAULT_API_TIMEOUT_MS = 30_000;
export const START_API_TIMEOUT_MS = 45_000;

export function resolveApiTimeoutMs(env = process.env) {
  const raw = env?.SHARDX_API_TIMEOUT_MS;
  if (raw === undefined || raw === "") return DEFAULT_API_TIMEOUT_MS;
  const n = Number(raw);
  return Number.isFinite(n) && n > 0 ? Math.floor(n) : DEFAULT_API_TIMEOUT_MS;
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
    const snippet =
      typeof data === "string" ? data.replace(/\s+/g, " ").trim().slice(0, 200) : "";
    const msg =
      data && typeof data === "object" && data.error
        ? data.error
        : snippet
          ? `HTTP ${res.status}: ${snippet}`
          : `HTTP ${res.status}`;
    throw new Error(`${method} ${path} → ${msg}`);
  }

  const ct = String(res.headers?.get?.("content-type") || "");
  if (!jsonOk && /application\/json/i.test(ct)) {
    throw new Error(`${method} ${path} → invalid JSON response (HTTP ${res.status})`);
  }

  return data;
}
