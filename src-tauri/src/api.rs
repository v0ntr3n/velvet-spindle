// Local automation HTTP API (axum) for ShardBrowser Launcher.
// 127.0.0.1:<api_port>; every endpoint except /health requires Bearer JWT (HS256).

use std::sync::{OnceLock, RwLock};

use axum::{
    extract::{Path, Query, Request},
    http::{
        header::{AUTHORIZATION, HOST, ORIGIN},
        HeaderMap, HeaderName, HeaderValue, StatusCode,
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::space::{self, CmdError, Door, Ticket};

// ---- HS256 secret (process-global so live rotation invalidates old tokens) ----

fn secret_cell() -> &'static RwLock<String> {
    static SECRET: OnceLock<RwLock<String>> = OnceLock::new();
    SECRET.get_or_init(|| RwLock::new(String::new()))
}

/// Install/replace the signing secret.
pub fn set_secret(s: &str) {
    if let Ok(mut g) = secret_cell().write() {
        *g = s.to_string();
    }
}

fn read_secret() -> String {
    secret_cell().read().map(|g| g.clone()).unwrap_or_default()
}

// ---- JWT ----

#[derive(serde::Serialize, serde::Deserialize)]
struct Claims {
    sub: String,
    iat: u64,
    exp: u64,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn mint(secret: &str, ttl_secs: u64) -> Result<String, String> {
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
    let now = unix_now();
    let claims = Claims {
        sub: "shardx-api".into(),
        iat: now,
        exp: now.saturating_add(ttl_secs),
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|e| e.to_string())
}

fn verify(secret: &str, token: &str) -> bool {
    use jsonwebtoken::{decode, Algorithm, DecodingKey, Validation};
    decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::new(Algorithm::HS256),
    )
    .is_ok()
}

/// 10-year token shown in Settings UI.
pub fn long_lived_token(secret: &str) -> Result<String, String> {
    mint(secret, 60 * 60 * 24 * 365 * 10)
}

// ---- error type ----

#[derive(Debug)]
struct ApiError(StatusCode, Value);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

fn err(code: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(code, json!({ "error": msg.into() }))
}

/// A door's refusal: invisible 404, refused 403 with what it needs, a
/// conflict 409, the team server unreachable 503.
fn refusal(c: &CmdError) -> ApiError {
    let mut body = json!({ "error": c.to_string(), "code": c.code() });
    match c {
        CmdError::Forbidden(n) => {
            body["need"] = json!(n.right);
            body["on"] = json!(n.on);
        }
        CmdError::Stale { now: Some(n), .. } => body["current_revision"] = json!(n),
        CmdError::Leased(device) => body["device_name"] = json!(device),
        _ => {}
    }
    ApiError(StatusCode::from_u16(c.status()).unwrap_or(StatusCode::BAD_GATEWAY), body)
}

/// The refusal inside an error, or `fallback` with its words.
fn fail<E: Into<anyhow::Error>>(fallback: StatusCode) -> impl Fn(E) -> ApiError {
    move |e| {
        let e = e.into();
        match space::error::find(&e) {
            Some(c) => refusal(c),
            None => err(fallback, e.to_string()),
        }
    }
}

/// The same, with every cause in the words.
fn fail_all<E: Into<anyhow::Error>>(fallback: StatusCode) -> impl Fn(E) -> ApiError {
    move |e| {
        let e = e.into();
        match space::error::find(&e) {
            Some(c) => refusal(c),
            None => err(fallback, format!("{e:#}")),
        }
    }
}

/// JSON body extractor that always returns deterministic `400` JSON errors on
/// empty, malformed, type-mismatched, or oversized payloads instead of Axum's
/// plain-text `400`/`415`/`422`/`413` rejections.
struct ApiJson<T>(T);

#[axum::async_trait]
impl<S, T> axum::extract::FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = axum::body::Bytes::from_request(req, state)
            .await
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid request body: {e}")))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Err(err(StatusCode::BAD_REQUEST, "request body must not be empty"));
        }
        serde_json::from_slice(&bytes)
            .map(ApiJson)
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON body: {e}")))
    }
}

/// Optional JSON body extractor: empty/whitespace payloads yield `T::default()`,
/// while malformed, type-mismatched, or oversized payloads fail with `400` JSON.
struct OptionalApiJson<T>(T);

#[axum::async_trait]
impl<S, T> axum::extract::FromRequest<S> for OptionalApiJson<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned + Default,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = axum::body::Bytes::from_request(req, state)
            .await
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid request body: {e}")))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(OptionalApiJson(T::default()));
        }
        let val: Value = serde_json::from_slice(&bytes)
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON body: {e}")))?;
        if !val.is_object() {
            return Err(err(StatusCode::BAD_REQUEST, "request body must be a JSON object"));
        }
        serde_json::from_value(val)
            .map(OptionalApiJson)
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON body: {e}")))
    }
}

// ---- the space a request is about ----

/// Sent back on every answer: the space's edition the answer is about. A caller
/// that sends it on a write gets 409 space_changed once the launcher has moved on.
const EPOCH_HEADER: &str = "x-space-epoch";

/// Every request gets the ticket of the space in use as it came in; a write
/// goes to that space or nowhere.
async fn in_space(mut req: Request, next: Next) -> Response {
    let asked = match req.headers().get(EPOCH_HEADER) {
        None => None,
        Some(v) => match v.to_str().ok().and_then(|s| s.trim().parse::<u64>().ok()) {
            Some(n) => Some(n),
            None => return err(StatusCode::BAD_REQUEST, "X-Space-Epoch is a number").into_response(),
        },
    };
    let t = match space::ticket(asked) {
        Ok(t) => t,
        Err(e) => return refusal(&e).into_response(),
    };
    let epoch = t.epoch();
    req.extensions_mut().insert(t);
    let mut res = next.run(req).await;
    res.headers_mut().insert(EPOCH_HEADER, HeaderValue::from(epoch));
    res
}

type ApiResult = Result<Json<Value>, ApiError>;

// ---- auth middleware ----

fn has_valid_bearer(headers: &HeaderMap) -> bool {
    let secret = read_secret();
    if secret.is_empty() {
        return false;
    }
    headers
        .get(AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| {
            h.strip_prefix("Bearer ")
                .or_else(|| h.strip_prefix("bearer "))
        })
        .map(|t| verify(&secret, t.trim()))
        .unwrap_or(false)
}

async fn auth(req: Request, next: Next) -> Result<Response, StatusCode> {
    if has_valid_bearer(req.headers()) {
        Ok(next.run(req).await)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

// ---- loopback boundary middleware ----

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// Accept only `127.0.0.1`, `localhost` (ASCII case-insensitive), or `[::1]`,
/// optionally followed by `:port` (`1..=65535`, no leading zero/sign, matching
/// `expected_port` when `expected_port > 0`).
fn is_valid_loopback_host(host: &str, expected_port: u16) -> bool {
    let raw = host.trim();
    if raw.is_empty() {
        return false;
    }
    let port_str = if raw.starts_with('[') {
        if raw == "[::1]" {
            None
        } else if let Some(p) = raw.strip_prefix("[::1]:") {
            Some(p)
        } else {
            return false;
        }
    } else {
        let (name, port) = match raw.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (raw, None),
        };
        if name != "127.0.0.1" && !name.eq_ignore_ascii_case("localhost") {
            return false;
        }
        port
    };
    if let Some(p) = port_str {
        if p.is_empty() || p.starts_with('0') || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(port) = p.parse::<u16>() else {
            return false;
        };
        if port == 0 || (expected_port > 0 && port != expected_port) {
            return false;
        }
    }
    true
}

/// Accept only an exact `http://` loopback origin (`127.0.0.1`, `localhost`,
/// or `[::1]`) matching `expected_port` when `expected_port > 0`, with no
/// path, query, fragment, userinfo, or non-canonical host form.
fn is_allowed_origin(origin: &str, expected_port: u16) -> bool {
    let raw = origin.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("null") {
        return false;
    }
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "http" || parsed.port() == Some(0) {
        return false;
    }
    if !raw.eq_ignore_ascii_case(&parsed.origin().ascii_serialization()) {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host != "127.0.0.1" && host != "localhost" && host != "[::1]" {
        return false;
    }
    if expected_port > 0 && parsed.port_or_known_default() != Some(expected_port) {
        return false;
    }
    true
}

fn is_allowed_fetch_site(value: &str) -> bool {
    let raw = value.trim();
    raw.eq_ignore_ascii_case("same-origin") || raw.eq_ignore_ascii_case("none")
}

/// Evaluates the local loopback security boundary before routing or lock
/// checks: validates `Host` (blocks DNS rebinding), rejects cross-origin
/// `Origin` and `Sec-Fetch-Site` browser probes, and never emits CORS/PNA
/// headers. Returns `Some(403 Response)` when rejected, `None` when allowed.
fn guard_boundary(headers: &HeaderMap, expected_port: u16) -> Option<Response> {
    let mut hosts = headers.get_all(HOST).iter();
    let host_ok = match (hosts.next(), hosts.next()) {
        (Some(h), None) => h
            .to_str()
            .ok()
            .is_some_and(|s| is_valid_loopback_host(s, expected_port)),
        _ => false,
    };
    if !host_ok {
        return Some(err(StatusCode::FORBIDDEN, "forbidden host").into_response());
    }

    let mut origins = headers.get_all(ORIGIN).iter();
    let origin_ok = match (origins.next(), origins.next()) {
        (None, _) => true,
        (Some(o), None) => o
            .to_str()
            .ok()
            .is_some_and(|s| is_allowed_origin(s, expected_port)),
        (Some(_), Some(_)) => false,
    };
    if !origin_ok {
        return Some(err(StatusCode::FORBIDDEN, "forbidden origin").into_response());
    }

    let mut fetch_sites = headers.get_all(&SEC_FETCH_SITE).iter();
    let fetch_site_ok = match (fetch_sites.next(), fetch_sites.next()) {
        (None, _) => true,
        (Some(v), None) => v.to_str().ok().is_some_and(is_allowed_fetch_site),
        (Some(_), Some(_)) => false,
    };
    if !fetch_site_ok {
        return Some(err(StatusCode::FORBIDDEN, "forbidden origin").into_response());
    }

    None
}

/// Outer tower service wrapping `Router` so `guard_boundary` runs strictly
/// before Axum's path/method routing and `unless_locked` middleware. Mounting
/// outside `Router` ensures cross-origin `OPTIONS` probes cannot reach
/// `MethodRouter` and receive an `Allow` header, and bad requests cannot probe
/// `404` routes or the `503` data-lock state.
#[derive(Clone)]
struct BoundaryService {
    inner: Router,
    expected_port: u16,
}

impl tower_service::Service<Request> for BoundaryService {
    type Response = Response;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Response, std::convert::Infallible>> + Send>,
    >;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        <Router as tower_service::Service<Request>>::poll_ready(&mut self.inner, cx)
    }

    fn call(&mut self, req: Request) -> Self::Future {
        if let Some(rejection) = guard_boundary(req.headers(), self.expected_port) {
            return Box::pin(std::future::ready(Ok(rejection)));
        }
        Box::pin(<Router as tower_service::Service<Request>>::call(
            &mut self.inner,
            req,
        ))
    }
}

// ---- handlers ----

async fn health(headers: HeaderMap) -> Json<Value> {
    if has_valid_bearer(&headers) {
        Json(json!({
            "ok": true,
            "name": "shardx-launcher",
            "version": env!("CARGO_PKG_VERSION"),
        }))
    } else {
        Json(json!({ "ok": true }))
    }
}

async fn list_profiles() -> ApiResult {
    crate::space::ready().await;
    let metas = crate::space::profile::list_all().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    let running = crate::process::Tracker::shared().running();
    let by_id: std::collections::HashMap<String, crate::process::RunningProfile> =
        running.into_iter().map(|r| (r.profile_id.clone(), r)).collect();
    // Tag ids, as `GET /tags` names them.
    let tagged = space::tags::list().map(|s| s.by_profile).unwrap_or_default();
    let out: Vec<Value> = metas
        .into_iter()
        .map(|m| {
            let r = by_id.get(&m.id);
            json!({
                "id": m.id,
                "name": m.name,
                "notes": m.notes,
                "proxy_id": m.proxy_id,
                "last_launched_at": m.last_launched_at,
                "created_at": m.created_at,
                "pinned": m.pinned,
                "folder": m.folder,
                "color": m.color,
                "extensions": m.extensions,
                "protected": m.protected,
                "tags": tagged.get(&m.id).cloned().unwrap_or_default(),
                "running": r.is_some(),
                "pid": r.map(|x| x.pid),
                "cdp": r.and_then(|x| x.cdp.clone()),
            })
        })
        .collect();
    Ok(Json(json!(out)))
}

async fn get_profile(Path(id): Path<String>) -> ApiResult {
    crate::space::ready().await;
    let stored = crate::space::profile::fetch(&id).await.map_err(fail(StatusCode::NOT_FOUND))?;
    let mut val = serde_json::to_value(stored)
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("tags".into(), json!(profile_tags(&id)));
    }
    if let Some(cdp) = crate::process::Tracker::shared().cdp(&id) {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("running".into(), json!(true));
            obj.insert("cdp".into(), serde_json::to_value(cdp).unwrap_or(Value::Null));
        }
    }
    Ok(Json(val))
}

// ---- get-new-fingerprint ----

#[derive(Deserialize, Default)]
struct NewFingerprintQuery {
    /// Pass through the host GPU natively: strip `webgl`/`webgpu` and record `_meta.real_gpu = true`.
    #[serde(default)]
    real_gpu: Option<bool>,
}

/// Extract the safe, non-sensitive `_meta` fields from a fingerprint JSON map
/// (`gpu_preset_id`, `screen_custom`, `android_media`, `real_gpu`,
/// `media_devices_custom`) so API calls preserve template provenance and
/// GPU/display/media preferences without accepting internal fields (`id`,
/// `rev`, `lock`, `temporary`, etc.).
fn safe_meta_fields(cfg: &serde_json::Map<String, Value>) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    let Some(meta) = cfg.get("_meta").and_then(Value::as_object) else {
        return out;
    };
    if let Some(id) = meta
        .get("gpu_preset_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert("gpu_preset_id".into(), json!(id));
    }
    for flag in ["screen_custom", "android_media", "real_gpu", "media_devices_custom"] {
        if meta.get(flag).and_then(Value::as_bool) == Some(true) {
            out.insert(flag.into(), json!(true));
        }
    }
    out
}

/// Restore missing `webgl` / `webgpu` blocks when transitioning `real_gpu` off
/// (`true -> false`), pulling from `gpu_preset_id`'s library template first and
/// falling back to a host-compatible template for the profile's OS if absent.
fn restore_gpu_blocks(
    cfg: &mut serde_json::Map<String, Value>,
    gpu_preset_id: &mut Option<String>,
) {
    let from_preset = gpu_preset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|id| crate::runtime::retired_successor(id).unwrap_or(id))
        .and_then(|id| crate::fingerprints::get(id).ok().flatten());

    let (entry, used_fallback) = match from_preset {
        Some(e) => (e, false),
        None => {
            let Ok(all) = crate::fingerprints::list_all() else {
                return;
            };
            if all.is_empty() {
                return;
            }
            let target_os = if space::profile::claims_mobile(cfg) {
                Some("Android".to_string())
            } else {
                cfg.get("navigator")
                    .and_then(|n| n.get("platform"))
                    .and_then(Value::as_str)
                    .map(space::templates::os_of)
                    .filter(|s| !s.is_empty())
            };
            let host_os = crate::host_platform();
            let host_caps = crate::gpu_caps::cached_host_caps();
            if host_caps.is_none() {
                crate::gpu_caps::spawn_background_probe();
            }
            let pool = filter_fingerprint_candidates(
                &all,
                target_os.as_deref(),
                &host_os,
                host_caps.as_ref(),
            );
            let idx = (uuid::Uuid::new_v4().as_bytes()[0] as usize) % pool.len();
            (pool[idx].clone(), true)
        }
    };

    let mut restored = false;
    if !cfg.contains_key("webgl") {
        if let Some(webgl) = entry.payload.get("webgl") {
            cfg.insert("webgl".into(), webgl.clone());
            restored = true;
        }
    }
    if !cfg.contains_key("webgpu") {
        if let Some(webgpu) = entry.payload.get("webgpu") {
            cfg.insert("webgpu".into(), webgpu.clone());
            restored = true;
        }
    }
    if restored {
        crate::platform_version::drop_windows11_webgpu_features(cfg);
        if used_fallback {
            *gpu_preset_id = Some(entry.id);
        }
    }
}

/// Apply canonical real-GPU passthrough to a fingerprint config map: strips
/// spoofed `webgl`/`webgpu` blocks so the browser answers with the host GPU
/// natively, and records `_meta.real_gpu = true` (matching `form.ts` and
/// `space::local::templates::apply` so `launch.rs` keeps WebGPU enabled).
fn apply_real_gpu(cfg: &mut serde_json::Map<String, Value>) {
    cfg.remove("webgl");
    cfg.remove("webgpu");
    let meta = cfg
        .entry("_meta")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("real_gpu".into(), json!(true));
    } else {
        *meta = json!({ "real_gpu": true });
    }
}

/// Uniquified fingerprint without persisting; create-profile stores verbatim.
async fn new_fingerprint(Query(q): Query<NewFingerprintQuery>) -> ApiResult {
    new_fingerprint_impl(None, q.real_gpu).await
}

async fn new_fingerprint_for(
    Path(platform): Path<String>,
    Query(q): Query<NewFingerprintQuery>,
) -> ApiResult {
    new_fingerprint_impl(Some(platform), q.real_gpu).await
}

async fn new_fingerprint_impl(platform: Option<String>, real_gpu: Option<bool>) -> ApiResult {
    let fid = random_fingerprint_for(platform.as_deref())?;
    let mut cfg = crate::build_fingerprint_config(crate::main_window().as_ref(), &fid)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let safe = safe_meta_fields(&cfg);
    cfg.remove("_meta");
    if !safe.is_empty() {
        cfg.insert("_meta".into(), Value::Object(safe));
    }
    if real_gpu == Some(true) {
        apply_real_gpu(&mut cfg);
    }
    Ok(Json(json!({ "fingerprint": cfg })))
}

// ---- create-profile ----

#[derive(Deserialize)]
struct CreateReq {
    name: Option<String>,
    notes: Option<String>,
    proxy_id: Option<String>,
    /// Proxy string: added to store + full-tested, bound by id.
    proxy: Option<String>,
    folder: Option<String>,
    /// Icon and omnibox-pill accent, `#rrggbb`. Omitted = derived from the name.
    color: Option<String>,
    /// Extension-library ids to load at launch (`GET /extensions`).
    extensions: Option<Vec<String>>,
    /// Claimed display refresh rate in Hz (24-480). Absent = the engine's 60.
    refresh_rate: Option<i64>,
    /// Use this computer's real GPU instead of the fingerprint's `webgl`/`webgpu` blocks.
    #[serde(default)]
    real_gpu: Option<bool>,
    fingerprint: Value,
}

/// Persist verbatim (enrich=false); proxy_id binds, proxy string upserts+tests.
async fn persist_created(door: Door, t: &Ticket, folder_override: Option<String>, body: CreateReq) -> ApiResult {
    let mut cfg = body
        .fingerprint
        .as_object()
        .cloned()
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "`fingerprint` must be an object"))?;
    let mut safe = safe_meta_fields(&cfg);
    let fp_real_gpu = safe.remove("real_gpu").and_then(|v| v.as_bool()) == Some(true);
    let use_real_gpu = body.real_gpu.unwrap_or(fp_real_gpu);
    cfg.remove("_meta");
    if let Some(n) = body.name.as_ref() {
        cfg.insert("name".into(), json!(n));
    }
    if let Some(n) = body.notes.as_ref() {
        cfg.insert("notes".into(), json!(n));
    }

    let folder = folder_override.or(body.folder).unwrap_or_default();
    // The profile's own door first: a refused one stores no proxy either.
    let made = space::profile::Made {
        proxy_id: body.proxy_id.as_deref(),
        inline_proxy: body.proxy.is_some(),
        extensions: body.extensions.as_ref().is_some_and(|e| !e.is_empty()),
    };
    space::profile::check_create(door, t, &folder, &made).map_err(fail(StatusCode::FORBIDDEN))?;
    let mut meta = json!({ "id": "", "folder": folder });
    if let Some(obj) = meta.as_object_mut() {
        for (k, v) in safe {
            obj.insert(k, v);
        }
    }
    if let Some(c) = body.color.as_ref().filter(|c| !c.is_empty()) {
        meta["color"] = json!(c);
    }
    if let Some(ids) = body.extensions.as_ref() {
        validate_extension_ids(ids)?;
        meta["extensions"] = json!(ids);
    }
    let mut inline_proxy = false;
    if let Some(pid) = body.proxy_id.as_ref() {
        meta["proxy_id"] = json!(pid);
    } else if let Some(pstr) = body.proxy.as_ref() {
        let entry = crate::space::proxy::parse_single(pstr)
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("unparseable proxy: {pstr}")))?;
        let stored = crate::space::proxy::upsert_dedup(Door("proxy_save"), t, entry)
            .await
            .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
        // Best-effort full test (UDP + geo); launch re-probes UDP live anyway.
        let _ = crate::space::proxy::full_test(&stored).await;
        meta["proxy_id"] = json!(stored.id);
        inline_proxy = true;
        crate::notify_store_changed("proxies");
    }
    crate::ensure_default_noise(&mut cfg);
    if let Some(hz) = body.refresh_rate {
        apply_refresh_rate(&mut cfg, hz).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    }
    if use_real_gpu {
        meta["real_gpu"] = json!(true);
        cfg.remove("webgl");
        cfg.remove("webgpu");
    } else if fp_real_gpu && (!cfg.contains_key("webgl") || !cfg.contains_key("webgpu")) {
        let mut preset_id = meta
            .get("gpu_preset_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        restore_gpu_blocks(&mut cfg, &mut preset_id);
        if let Some(id) = preset_id {
            meta["gpu_preset_id"] = json!(id);
        }
    }
    cfg.insert("_meta".into(), meta);

    let stored: space::profile::StoredProfile =
        serde_json::from_value(Value::Object(cfg)).map_err(fail(StatusCode::BAD_REQUEST))?;
    let opts = space::profile::SaveOpts { inline_proxy, ..Default::default() };
    let pm = space::profile::save(door, t, stored, opts).await.map_err(fail(StatusCode::BAD_REQUEST))?;
    crate::notify_store_changed("profiles");
    Ok(Json(serde_json::to_value(pm).unwrap_or(Value::Null)))
}

async fn create_profile(Extension(t): Extension<Ticket>, ApiJson(body): ApiJson<CreateReq>) -> ApiResult {
    persist_created(Door("POST /profiles"), &t, None, body).await
}

async fn create_profile_in_folder(
    Extension(t): Extension<Ticket>,
    Path(folder): Path<String>,
    ApiJson(body): ApiJson<CreateReq>,
) -> ApiResult {
    persist_created(Door("POST /folders/:folder/profiles"), &t, Some(folder), body).await
}

// ---- temporary profiles ----

#[derive(Deserialize)]
struct TempReq {
    fingerprint_id: Option<String>,
    platform: Option<String>,
    /// Inline proxy (not stored).
    proxy: Option<String>,
    name: Option<String>,
    folder: Option<String>,
    /// Per vector: `{"canvas": true}` or a full block. Omitted vectors stay off.
    noise: Option<Value>,
    /// Claimed display refresh rate in Hz (24-480). Absent = the engine's 60.
    refresh_rate: Option<i64>,
    /// Use this computer's real GPU instead of the fingerprint's `webgl`/`webgpu` blocks.
    #[serde(default)]
    real_gpu: Option<bool>,
}

/// Temporary profile (hidden, auto-deleted on close); pair with /start.
async fn create_temporary(Extension(t): Extension<Ticket>, ApiJson(body): ApiJson<TempReq>) -> ApiResult {
    // Kept on this machine and started at once: not a team's yet.
    if t.team().is_some() {
        return Err(refusal(&CmdError::NotOffered(space::TEAM_NOT_YET)));
    }
    let fid = match body.fingerprint_id {
        Some(f) => f,
        None => random_fingerprint_for(body.platform.as_deref())?,
    };
    let mut cfg = crate::build_fingerprint_config(crate::main_window().as_ref(), &fid)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let mut safe = safe_meta_fields(&cfg);
    safe.remove("real_gpu");
    cfg.remove("_meta");
    if let Some(n) = body.name.as_ref() {
        cfg.insert("name".into(), json!(n));
    }
    crate::ensure_default_noise(&mut cfg);
    if let Some(n) = body.noise.as_ref() {
        apply_noise_overrides(&mut cfg, n)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    }
    if let Some(hz) = body.refresh_rate {
        apply_refresh_rate(&mut cfg, hz).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    }
    let mut meta = json!({ "id": "", "folder": body.folder.unwrap_or_default(), "temporary": true });
    if let Some(obj) = meta.as_object_mut() {
        for (k, v) in safe {
            obj.insert(k, v);
        }
    }
    if body.real_gpu == Some(true) {
        meta["real_gpu"] = json!(true);
        cfg.remove("webgl");
        cfg.remove("webgpu");
    }
    if let Some(pstr) = body.proxy.as_ref() {
        let entry = crate::space::proxy::parse_single(pstr)
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("unparseable proxy: {pstr}")))?;
        meta["inline_proxy"] = serde_json::to_value(entry).unwrap_or(Value::Null);
    }
    cfg.insert("_meta".into(), meta);

    t.still().map_err(|e| refusal(&e))?;
    let pm = crate::save_profile_here(crate::main_window().as_ref(), Value::Object(cfg), false)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "id": pm.id,
        "name": pm.name,
        "fingerprint_id": fid,
        "temporary": true,
        "proxy_inline": body.proxy.is_some(),
    })))
}

/// Write `screen.refresh_rate` into a config. Its own field rather than part of
/// `fingerprint` because it is the one piece of the screen block an operator
/// sets on its own: a page reads it by timing frames, not by asking.
fn apply_refresh_rate(cfg: &mut serde_json::Map<String, Value>, hz: i64) -> Result<(), String> {
    if !(24..=480).contains(&hz) {
        return Err(format!("refresh_rate must be between 24 and 480, got {hz}"));
    }
    let screen = cfg
        .entry("screen")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    match screen.as_object_mut() {
        Some(o) => {
            o.insert("refresh_rate".into(), json!(hz));
            Ok(())
        }
        None => Err("`screen` is not an object".into()),
    }
}

/// Merge a caller's noise request into the config's block. Merged, not
/// replaced: `{"webgl": true}` must not zero its intensity.
fn apply_noise_overrides(
    cfg: &mut serde_json::Map<String, Value>,
    req: &Value,
) -> Result<(), String> {
    const VECTORS: &[&str] = &["canvas", "webgl", "audio", "client_rects", "sensors", "fonts"];
    let req = req.as_object().ok_or("`noise` must be an object")?;
    let noise = cfg
        .get_mut("noise")
        .and_then(|n| n.as_object_mut())
        .ok_or("profile has no noise block")?;

    for (key, val) in req {
        let key = key.as_str();
        if !VECTORS.contains(&key) {
            return Err(format!("unknown noise vector `{key}`"));
        }
        let slot = noise
            .entry(key.to_string())
            .or_insert_with(|| json!({ "enabled": false, "seed": 0 }));
        let Some(slot) = slot.as_object_mut() else { continue };
        match val {
            Value::Bool(on) => {
                slot.insert("enabled".into(), json!(on));
                // The defaults the UI writes for the two vectors that carry a
                // strength; turning one on with a zero strength is a no-op.
                if *on && key == "webgl" && slot.get("intensity").and_then(|v| v.as_f64()) == Some(0.0) {
                    slot.insert("intensity".into(), json!(0.0005));
                }
                if *on && key == "client_rects" && slot.get("max_offset").and_then(|v| v.as_f64()) == Some(0.0) {
                    slot.insert("max_offset".into(), json!(1));
                }
            }
            Value::Object(fields) => {
                for (k, v) in fields {
                    slot.insert(k.clone(), v.clone());
                }
            }
            _ => return Err(format!("`noise.{key}` must be a bool or an object")),
        }
    }
    Ok(())
}

/// Into the trash, like the UI's delete: this machine's, or the team's on its
/// server. Temporary profiles are torn down by the Tracker and never reach it.
async fn delete_profile(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    space::profile::remove(Door("DELETE /profiles/:id"), &t, &id)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("profiles");
    Ok(Json(json!({ "deleted": true, "id": id, "trashed": true })))
}

#[derive(Deserialize)]
struct EditReq {
    name: Option<String>,
    notes: Option<String>,
    /// "" unfiles.
    folder: Option<String>,
    /// "" unbinds.
    proxy_id: Option<String>,
    /// Proxy string: stored + tested, then bound.
    proxy: Option<String>,
    /// `#rrggbb`; "" goes back to the name-derived colour.
    color: Option<String>,
    /// Replaces the whole list; `[]` loads none.
    extensions: Option<Vec<String>>,
    /// The profile's tags, exactly: ids or names from `GET /tags`; `[]` clears.
    tags: Option<Vec<String>>,
    /// Claimed display refresh rate in Hz (24-480); applied after `fingerprint`.
    refresh_rate: Option<i64>,
    /// Use this computer's real GPU instead of the fingerprint's `webgl`/`webgpu` blocks.
    #[serde(default)]
    real_gpu: Option<bool>,
    /// Replace stored fingerprint verbatim.
    fingerprint: Option<Value>,
    /// A protected profile's password: anything but its name and colour needs it (#127).
    #[serde(default)]
    password: Option<String>,
    /// The `_meta.rev` read: refused as stale (409) once the profile moved past it.
    rev: Option<u64>,
}

/// Reject unknown ids rather than writing a profile that launches without them.
fn validate_extension_ids(ids: &[String]) -> Result<(), ApiError> {
    let known: std::collections::HashSet<String> = crate::space::extensions::list()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?
        .into_iter()
        .map(|e| e.id)
        .collect();
    let missing: Vec<&str> = ids
        .iter()
        .filter(|id| !known.contains(*id))
        .map(|s| s.as_str())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(err(
            StatusCode::BAD_REQUEST,
            format!("no such extension: {}", missing.join(", ")),
        ))
    }
}

/// Edit profile; only provided fields change. Returns the updated profile.
async fn edit_profile(Extension(t): Extension<Ticket>, Path(id): Path<String>, ApiJson(body): ApiJson<EditReq>) -> ApiResult {
    let door = Door("PATCH /profiles/:id");
    let mut stored = match body.password.as_deref() {
        // Edited whole and sealed again: the file's readable part has nothing to edit.
        Some(pw) if space::profile::is_protected(&id) => {
            space::profile::unlock(&id, pw).map_err(fail_locked(StatusCode::INTERNAL_SERVER_ERROR))?
        }
        _ => space::profile::fetch_for_edit(&t, &id).await.map_err(fail(StatusCode::NOT_FOUND))?,
    };
    let mut inline_proxy = false;
    let was_real_gpu = stored.meta.real_gpu;
    let has_fingerprint_override = body.fingerprint.is_some();

    let mut fp_real_gpu = None;
    if let Some(fp) = body.fingerprint {
        let mut cfg = fp
            .as_object()
            .cloned()
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, "`fingerprint` must be an object"))?;
        if let Some(meta) = cfg.get("_meta").and_then(Value::as_object) {
            if let Some(gid) = meta
                .get("gpu_preset_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                stored.meta.gpu_preset_id = Some(gid.to_string());
            }
            if let Some(sc) = meta.get("screen_custom").and_then(Value::as_bool) {
                stored.meta.screen_custom = sc;
            }
            if let Some(am) = meta.get("android_media").and_then(Value::as_bool) {
                stored.meta.android_media = am;
            }
            if let Some(mdc) = meta.get("media_devices_custom").and_then(Value::as_bool) {
                stored.meta.media_devices_custom = mdc;
            }
            if let Some(rg) = meta.get("real_gpu").and_then(Value::as_bool) {
                fp_real_gpu = Some(rg);
            }
        }
        cfg.remove("_meta");
        crate::icu_locale_follows_language(&stored.config, &mut cfg);
        stored.config = cfg;
    }
    if let Some(n) = body.name.as_ref() {
        stored.config.insert("name".into(), json!(n));
    }
    if let Some(n) = body.notes.as_ref() {
        stored.config.insert("notes".into(), json!(n));
    }
    if let Some(pid) = body.proxy_id.as_ref() {
        stored.meta.proxy_id = if pid.is_empty() { None } else { Some(pid.clone()) };
        stored.meta.inline_proxy = None;
    } else if let Some(pstr) = body.proxy.as_ref() {
        let entry = crate::space::proxy::parse_single(pstr)
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("unparseable proxy: {pstr}")))?;
        // The profile's own door first: a refused edit stores no proxy either.
        space::profile::check_edit(door, &t, &id, true).map_err(fail(StatusCode::FORBIDDEN))?;
        // The profile's current proxy is passed in, so a line that differs
        // from it only by its password updates that entry rather than
        // leaving a dead one behind on every session change.
        let s = crate::space::proxy::upsert_for_binding(Door("proxy_save"), &t, entry, stored.meta.proxy_id.as_deref())
            .await
            .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
        let _ = crate::space::proxy::full_test(&s).await;
        stored.meta.proxy_id = Some(s.id);
        stored.meta.inline_proxy = None;
        inline_proxy = true;
        crate::notify_store_changed("proxies");
    }
    if let Some(c) = body.color.as_ref() {
        // "" is how a caller asks for the derived colour back.
        stored.meta.color = (!c.is_empty()).then(|| c.clone());
    }
    if let Some(ids) = body.extensions.as_ref() {
        validate_extension_ids(ids)?;
        stored.meta.extensions = ids.clone();
    }
    if let Some(hz) = body.refresh_rate {
        apply_refresh_rate(&mut stored.config, hz)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    }
    if let Some(real_gpu) = body.real_gpu.or(fp_real_gpu) {
        stored.meta.real_gpu = real_gpu;
        if real_gpu {
            stored.config.remove("webgl");
            stored.config.remove("webgpu");
        } else if (was_real_gpu || fp_real_gpu == Some(true) || !stored.config.contains_key("webgl"))
            && (!stored.config.contains_key("webgl")
                || (!stored.config.contains_key("webgpu") && !has_fingerprint_override))
        {
            restore_gpu_blocks(&mut stored.config, &mut stored.meta.gpu_preset_id);
        }
    }
    // Checked before anything is saved: an unknown tag changes nothing.
    let tags = match body.tags.as_deref() {
        Some(wanted) => Some(resolve_tags(wanted)?),
        None => None,
    };

    // Without a rev, the one just read: a change made in between is not undone.
    let opts = space::profile::SaveOpts {
        sent_rev: Some(body.rev.unwrap_or(stored.meta.rev)),
        move_to: body.folder.clone(),
        inline_proxy,
        password: body.password.clone(),
    };
    space::profile::save(door, &t, stored, opts).await.map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    if let Some(ids) = tags {
        assign_tags(&t, &id, ids).await?;
    }

    let updated = space::profile::load_raw(&id).map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("profiles");
    let mut val = serde_json::to_value(updated).unwrap_or(Value::Null);
    if let Some(obj) = val.as_object_mut() {
        obj.insert("tags".into(), json!(profile_tags(&id)));
    }
    Ok(Json(val))
}

#[derive(Deserialize)]
struct RenameFolderReq {
    name: String,
}

async fn rename_folder_ep(
    Extension(t): Extension<Ticket>,
    Path(folder): Path<String>,
    ApiJson(body): ApiJson<RenameFolderReq>,
) -> ApiResult {
    let n = space::profile::rename_folder(Door("PATCH /folders/:folder"), &t, &folder, &body.name)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("profiles");
    Ok(Json(json!({ "renamed_to": body.name, "profiles": n })))
}

#[derive(Deserialize)]
struct DeleteFolderQuery {
    /// true → delete profiles; false (default) → unfile.
    #[serde(default)]
    delete_profiles: bool,
}

async fn delete_folder_ep(
    Extension(t): Extension<Ticket>,
    Path(folder): Path<String>,
    Query(q): Query<DeleteFolderQuery>,
) -> ApiResult {
    let n = space::profile::delete_folder(Door("DELETE /folders/:folder"), &t, &folder, q.delete_profiles)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("profiles");
    Ok(Json(json!({
        "deleted_folder": folder,
        "delete_profiles": q.delete_profiles,
        "profiles": n,
    })))
}

/// A protected profile asked for without its password, or with a wrong one, is a 401; the rest as `fail`.
fn fail_locked(fallback: StatusCode) -> impl Fn(anyhow::Error) -> ApiError {
    move |e| {
        let m = e.to_string();
        if m == space::profile::PASSWORD_REQUIRED || m == "wrong password" {
            return err(StatusCode::UNAUTHORIZED, m);
        }
        fail(fallback)(e)
    }
}

const MAX_START_BODY_BYTES: usize = 64 * 1024;
const MAX_START_PASSWORD_BYTES: usize = 4096;

#[derive(Deserialize, Default)]
struct StartReq {
    /// `true`, `false` or `"light"` (one process; a page crash closes the browser).
    #[serde(default)]
    headless: Value,
    /// A window without the engine's idle extras; absent follows the setting.
    #[serde(default)]
    lean: Option<bool>,
    /// A protected profile's password (#127).
    #[serde(default)]
    password: Option<String>,
    /// Whether to launch with CDP flags (`--remote-debugging-port=0`,
    /// `--remote-allow-origins=*`, `--shardx-automation`). Defaults to `true`
    /// for backward compatibility; pass `false` for a clean non-CDP launch (#7).
    #[serde(default)]
    cdp: Option<bool>,
    /// When `true`, forces `enable_cdp = false` while keeping the Control Bus active.
    #[serde(default)]
    zero_cdp: Option<bool>,
    /// Optional control transport mode (`"auto" | "os_input" | "motion_cdp"`).
    #[serde(default)]
    control_mode: Option<String>,
}

/// `headless` as sent: absent/null/false, true, or "light".
fn look_of(body: &StartReq) -> Result<crate::launch::Look, String> {
    let (headless, light) = match &body.headless {
        Value::Null | Value::Bool(false) => (false, false),
        Value::Bool(true) => (true, false),
        Value::String(m) if m == "light" => (true, true),
        other => return Err(format!("headless must be true, false or \"light\", not {other}")),
    };
    Ok(crate::launch::Look { headless, light, lean: body.lean })
}

fn parse_start_control_mode(raw: Option<&str>) -> Result<Option<crate::os_input::ControlMode>, ApiError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    s.parse::<crate::os_input::ControlMode>()
        .map(Some)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid control_mode: {e}")))
}

fn resolve_start_options(
    body: &StartReq,
    settings_default: Option<crate::os_input::ControlMode>,
) -> Result<(bool, crate::os_input::ControlMode), ApiError> {
    let parsed_mode = parse_start_control_mode(body.control_mode.as_deref())?;
    let enable_cdp = if body.zero_cdp == Some(true) {
        false
    } else {
        body.cdp.unwrap_or(true)
    };
    let control_mode = match parsed_mode {
        Some(m) => m,
        None if !enable_cdp => crate::os_input::ControlMode::OsInput,
        None => settings_default.unwrap_or(crate::os_input::ControlMode::MotionCdp),
    };
    Ok((enable_cdp, control_mode))
}

fn parse_start_req(raw: &[u8]) -> Result<StartReq, ApiError> {
    if raw.len() > MAX_START_BODY_BYTES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("start request body exceeds {MAX_START_BODY_BYTES} bytes"),
        ));
    }
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok(StartReq::default());
    }
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid start request body: {e}")))?;
    if !val.is_object() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "start request body must be a JSON object",
        ));
    }
    let req: StartReq = serde_json::from_value(val)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid start request body: {e}")))?;
    look_of(&req).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    parse_start_control_mode(req.control_mode.as_deref())?;
    if req
        .password
        .as_ref()
        .is_some_and(|p| p.len() > MAX_START_PASSWORD_BYTES)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("password exceeds {MAX_START_PASSWORD_BYTES} bytes"),
        ));
    }
    Ok(req)
}

fn start_response(
    id: &str,
    look: crate::launch::Look,
    outcome: crate::launch::LaunchOutcome,
    zero_cdp: bool,
    control_mode: crate::os_input::ControlMode,
) -> Value {
    let headless = if look.light { json!("light") } else { json!(look.headless) };
    json!({
        "profile_id": id,
        "pid": outcome.pid,
        "headless": headless,
        "cdp": outcome.cdp,
        "cdp_error": outcome.cdp_error,
        "zero_cdp": zero_cdp,
        "control_mode": control_mode,
    })
}

/// Launch a profile; body `{ "headless": true | "light", "lean": true, "password": "…", "cdp": true | false, "zero_cdp": true | false, "control_mode": "auto" | "os_input" | "motion_cdp" }`, all optional.
async fn start_profile(
    Path(id): Path<String>,
    raw: Result<axum::body::Bytes, axum::extract::rejection::BytesRejection>,
) -> ApiResult {
    if id.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "profile id must not be empty"));
    }
    let raw = raw.map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid request body: {e}")))?;
    let body = parse_start_req(&raw)?;
    let look = look_of(&body).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let settings_default = if body.control_mode.is_none()
        && body.zero_cdp != Some(true)
        && body.cdp.unwrap_or(true)
    {
        crate::settings::load()
            .ok()
            .and_then(|s| s.parsed_default_control_mode())
    } else {
        None
    };
    let (enable_cdp, control_mode) = resolve_start_options(&body, settings_default)?;
    let b = crate::bus()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let outcome = crate::launch::launch_profile_unlocked(
        &id,
        enable_cdp,
        look,
        b.port,
        &b.token,
        body.password.as_deref(),
        crate::launch::ProxyTls::Unattended,
    )
    .await
    .map_err(fail_locked(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::record_profile_launch_meta(&id, look.headless, !enable_cdp, control_mode);
    Ok(Json(start_response(&id, look, outcome, !enable_cdp, control_mode)))
}

async fn stop_profile(Path(id): Path<String>) -> ApiResult {
    // The space in use, or a browser this launcher left open in another (#178).
    if !space::profile::in_active_space(&id) && !crate::process::Tracker::shared().is_running(&id) {
        return Err(refusal(&CmdError::Missing(format!("no profile {id} here"))));
    }
    let stopped = crate::process::Tracker::shared()
        .kill(&id)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    if stopped {
        crate::clear_profile_launch_meta(&id);
    }
    Ok(Json(json!({ "profile_id": id, "stopped": stopped })))
}

// ---- Zero-CDP Control Plane, Native OS Input & Control Bus v2 RPC ----

const MAX_INPUT_TEXT_BYTES: usize = 64 * 1024;
const MAX_KEY_MODIFIERS: usize = 8;

fn err_coded(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    ApiError(status, json!({ "error": msg.into(), "code": code }))
}

fn rpc_err(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    ApiError(
        status,
        json!({
            "ok": false,
            "error": {
                "code": code,
                "message": msg.into(),
            }
        }),
    )
}

fn validate_profile_id(id: &str) -> Result<&str, ApiError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "profile id must not be empty"));
    }
    Ok(trimmed)
}

fn validate_finite(name: &str, val: f64) -> Result<f64, ApiError> {
    if !val.is_finite() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("`{name}` must be a finite number"),
        ));
    }
    Ok(val)
}

fn validate_finite_opt(name: &str, val: Option<f64>) -> Result<Option<f64>, ApiError> {
    match val {
        Some(v) => validate_finite(name, v).map(Some),
        None => Ok(None),
    }
}

fn validate_positive_opt(name: &str, val: Option<f64>) -> Result<Option<f64>, ApiError> {
    match val {
        Some(v) if !v.is_finite() || v <= 0.0 => Err(err(
            StatusCode::BAD_REQUEST,
            format!("`{name}` must be a finite positive number"),
        )),
        other => Ok(other),
    }
}

fn parse_mouse_button(
    raw: Option<&str>,
) -> Result<(crate::os_input::MouseButton, &'static str), ApiError> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("left") => Ok((crate::os_input::MouseButton::Left, "left")),
        Some("right") => Ok((crate::os_input::MouseButton::Right, "right")),
        Some("middle") => Ok((crate::os_input::MouseButton::Middle, "middle")),
        Some(other) => Err(err(
            StatusCode::BAD_REQUEST,
            format!("invalid button \"{other}\" (expected left, right, or middle)"),
        )),
    }
}

fn resolve_os_input_pid(id: &str, os_available: bool) -> Result<u32, ApiError> {
    let id = validate_profile_id(id)?;
    if !os_available {
        return Err(err_coded(
            StatusCode::NOT_IMPLEMENTED,
            "OS_INPUT_UNSUPPORTED",
            format!(
                "native os_input is not supported on backend '{}'",
                crate::os_input::backend_name()
            ),
        ));
    }
    space::control_pass(id).map_err(|e| refusal(&e))?;
    if let Some(running) = space::running()
        .into_iter()
        .find(|r| r.profile_id == id)
    {
        if running.pid == 0 {
            return Err(err_coded(
                StatusCode::CONFLICT,
                "PROFILE_NO_PID",
                format!("profile '{id}' has no valid browser PID for os_input"),
            ));
        }
        return Ok(running.pid);
    }
    if space::profile::in_active_space(id) {
        return Err(err_coded(
            StatusCode::CONFLICT,
            "PROFILE_NOT_RUNNING",
            format!("profile '{id}' is not running"),
        ));
    }
    Err(refusal(&CmdError::Missing(format!("no profile {id} here"))))
}

async fn build_window_target(
    id: &str,
    pid: u32,
    viewport_offset_x: Option<f64>,
    viewport_offset_y: Option<f64>,
    dpr: Option<f64>,
) -> crate::os_input::WindowTarget {
    let profile_dpr = dpr
        .or_else(|| {
            space::profile::load_raw(id)
                .ok()
                .and_then(|st| {
                    st.config
                        .get("screen")
                        .and_then(|s| s.get("device_pixel_ratio"))
                        .and_then(|v| v.as_f64())
                })
                .filter(|&v| v.is_finite() && v > 0.0)
        })
        .unwrap_or(1.0);

    if let (Some(ox), Some(oy)) = (viewport_offset_x, viewport_offset_y) {
        return crate::os_input::WindowTarget::new(pid, ox, oy, profile_dpr);
    }

    // Best-effort live viewport geometry over Control Bus v2 when offsets are omitted.
    let mut bus_dims: Option<(f64, f64, f64)> = None;
    if let Some(bus) = crate::bus_now().filter(|b| b.supports_rpc(id)) {
        if let Ok(metrics) = bus
            .rpc(
                id,
                None,
                "page.metrics",
                json!({}),
                std::time::Duration::from_millis(500),
            )
            .await
        {
            let w = metrics.get("inner_w").and_then(Value::as_f64).unwrap_or(0.0);
            let h = metrics.get("inner_h").and_then(Value::as_f64).unwrap_or(0.0);
            let m_dpr = metrics
                .get("dpr")
                .and_then(Value::as_f64)
                .filter(|&v| v.is_finite() && v > 0.0)
                .unwrap_or(profile_dpr);
            if w > 0.0 && h > 0.0 {
                bus_dims = Some((w, h, m_dpr));
            }
        }
    }

    #[cfg(windows)]
    if let (Some((css_w, css_h, m_dpr)), Ok((client_w, client_h))) =
        (bus_dims, crate::os_input::win32::client_rect_size(pid))
    {
        if client_w > 0 && client_h > 0 {
            let eff_dpr = dpr.unwrap_or_else(|| {
                let derived = (client_w as f64) / css_w;
                if derived.is_finite() && derived > 0.0 {
                    derived
                } else {
                    m_dpr
                }
            });
            let ox = viewport_offset_x
                .unwrap_or_else(|| (((client_w as f64) - css_w * eff_dpr) / 2.0).max(0.0));
            let oy = viewport_offset_y
                .unwrap_or_else(|| ((client_h as f64) - css_h * eff_dpr).max(0.0));
            return crate::os_input::WindowTarget::new(pid, ox, oy, eff_dpr);
        }
    }

    let eff_dpr = dpr.or_else(|| bus_dims.map(|(_, _, d)| d)).unwrap_or(profile_dpr);
    let ox = viewport_offset_x.unwrap_or(0.0);
    let oy = viewport_offset_y.unwrap_or(87.0 * eff_dpr);
    crate::os_input::WindowTarget::new(pid, ox, oy, eff_dpr)
}

fn map_os_input_error(e: anyhow::Error) -> ApiError {
    let msg = e.to_string();
    if msg.contains("no visible") || msg.contains("window") {
        err_coded(StatusCode::CONFLICT, "OS_INPUT_WINDOW_UNAVAILABLE", msg)
    } else {
        err_coded(StatusCode::INTERNAL_SERVER_ERROR, "OS_INPUT_FAILED", msg)
    }
}

async fn get_profile_control(Path(id): Path<String>) -> ApiResult {
    let id = validate_profile_id(&id)?;
    let running = space::running_everywhere();
    let known = space::profile::in_active_space(id)
        || running.iter().any(|r| r.profile_id == id && !r.elsewhere)
        || (space::may_control(id) && crate::bus_now().is_some_and(|b| b.is_connected(id)));
    if !known {
        return Err(refusal(&CmdError::Missing(format!("no profile {id} here"))));
    }
    let caps = crate::control_capabilities_for(id, &running);
    Ok(Json(serde_json::to_value(caps).unwrap_or(Value::Null)))
}

#[derive(Deserialize)]
struct InputMoveReq {
    x: f64,
    y: f64,
    #[serde(default)]
    target_width: Option<f64>,
    #[serde(default)]
    viewport_offset_x: Option<f64>,
    #[serde(default)]
    viewport_offset_y: Option<f64>,
    #[serde(default)]
    dpr: Option<f64>,
}

async fn input_move(Path(id): Path<String>, ApiJson(body): ApiJson<InputMoveReq>) -> ApiResult {
    use crate::os_input::InputDriver as _;
    let id = validate_profile_id(&id)?;
    let x = validate_finite("x", body.x)?;
    let y = validate_finite("y", body.y)?;
    let target_width = validate_positive_opt("target_width", body.target_width)?;
    let ox = validate_finite_opt("viewport_offset_x", body.viewport_offset_x)?;
    let oy = validate_finite_opt("viewport_offset_y", body.viewport_offset_y)?;
    let dpr = validate_positive_opt("dpr", body.dpr)?;

    space::control_pass(id).map_err(|e| refusal(&e))?;
    let pid = resolve_os_input_pid(id, crate::os_input::is_available())?;
    let target = build_window_target(id, pid, ox, oy, dpr).await;
    let driver = crate::os_input::OsInputDriver::new();
    driver
        .move_to(target, x, y, target_width)
        .await
        .map_err(map_os_input_error)?;
    Ok(Json(json!({
        "ok": true,
        "profile_id": id,
        "action": "move",
        "x": x,
        "y": y,
        "backend": crate::os_input::backend_name(),
    })))
}

#[derive(Deserialize)]
struct InputClickReq {
    x: f64,
    y: f64,
    #[serde(default)]
    button: Option<String>,
    #[serde(default)]
    click_count: Option<u32>,
    #[serde(default)]
    target_width: Option<f64>,
    #[serde(default)]
    viewport_offset_x: Option<f64>,
    #[serde(default)]
    viewport_offset_y: Option<f64>,
    #[serde(default)]
    dpr: Option<f64>,
}

async fn input_click(Path(id): Path<String>, ApiJson(body): ApiJson<InputClickReq>) -> ApiResult {
    use crate::os_input::InputDriver as _;
    let id = validate_profile_id(&id)?;
    let x = validate_finite("x", body.x)?;
    let y = validate_finite("y", body.y)?;
    let (button, button_name) = parse_mouse_button(body.button.as_deref())?;
    let click_count = body.click_count.unwrap_or(1);
    if !(1..=3).contains(&click_count) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "click_count must be between 1 and 3",
        ));
    }
    let target_width = validate_positive_opt("target_width", body.target_width)?;
    let ox = validate_finite_opt("viewport_offset_x", body.viewport_offset_x)?;
    let oy = validate_finite_opt("viewport_offset_y", body.viewport_offset_y)?;
    let dpr = validate_positive_opt("dpr", body.dpr)?;

    space::control_pass(id).map_err(|e| refusal(&e))?;
    let pid = resolve_os_input_pid(id, crate::os_input::is_available())?;
    let target = build_window_target(id, pid, ox, oy, dpr).await;
    let driver = crate::os_input::OsInputDriver::new();
    driver
        .click(target, x, y, button, click_count, target_width)
        .await
        .map_err(map_os_input_error)?;
    Ok(Json(json!({
        "ok": true,
        "profile_id": id,
        "action": "click",
        "x": x,
        "y": y,
        "button": button_name,
        "click_count": click_count,
        "backend": crate::os_input::backend_name(),
    })))
}

#[derive(Deserialize)]
struct InputDragReq {
    from_x: f64,
    from_y: f64,
    to_x: f64,
    to_y: f64,
    #[serde(default)]
    button: Option<String>,
    #[serde(default)]
    viewport_offset_x: Option<f64>,
    #[serde(default)]
    viewport_offset_y: Option<f64>,
    #[serde(default)]
    dpr: Option<f64>,
}

async fn input_drag(Path(id): Path<String>, ApiJson(body): ApiJson<InputDragReq>) -> ApiResult {
    use crate::os_input::InputDriver as _;
    let id = validate_profile_id(&id)?;
    let from_x = validate_finite("from_x", body.from_x)?;
    let from_y = validate_finite("from_y", body.from_y)?;
    let to_x = validate_finite("to_x", body.to_x)?;
    let to_y = validate_finite("to_y", body.to_y)?;
    let (button, button_name) = parse_mouse_button(body.button.as_deref())?;
    let ox = validate_finite_opt("viewport_offset_x", body.viewport_offset_x)?;
    let oy = validate_finite_opt("viewport_offset_y", body.viewport_offset_y)?;
    let dpr = validate_positive_opt("dpr", body.dpr)?;

    space::control_pass(id).map_err(|e| refusal(&e))?;
    let pid = resolve_os_input_pid(id, crate::os_input::is_available())?;
    let target = build_window_target(id, pid, ox, oy, dpr).await;
    let driver = crate::os_input::OsInputDriver::new();
    driver
        .drag_to(target, from_x, from_y, to_x, to_y, button)
        .await
        .map_err(map_os_input_error)?;
    Ok(Json(json!({
        "ok": true,
        "profile_id": id,
        "action": "drag",
        "from_x": from_x,
        "from_y": from_y,
        "to_x": to_x,
        "to_y": to_y,
        "button": button_name,
        "backend": crate::os_input::backend_name(),
    })))
}

#[derive(Deserialize)]
struct InputTypeReq {
    text: String,
}

async fn input_type(Path(id): Path<String>, ApiJson(body): ApiJson<InputTypeReq>) -> ApiResult {
    use crate::os_input::InputDriver as _;
    let id = validate_profile_id(&id)?;
    if body.text.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "`text` must not be empty"));
    }
    if body.text.len() > MAX_INPUT_TEXT_BYTES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("`text` exceeds {MAX_INPUT_TEXT_BYTES} bytes"),
        ));
    }

    space::control_pass(id).map_err(|e| refusal(&e))?;
    let pid = resolve_os_input_pid(id, crate::os_input::is_available())?;
    let target = crate::os_input::WindowTarget::new(pid, 0.0, 0.0, 1.0);
    let driver = crate::os_input::OsInputDriver::new();
    driver
        .type_text(target, &body.text)
        .await
        .map_err(map_os_input_error)?;
    Ok(Json(json!({
        "ok": true,
        "profile_id": id,
        "action": "type",
        "length": body.text.chars().count(),
        "backend": crate::os_input::backend_name(),
    })))
}

#[derive(Deserialize)]
struct InputKeyReq {
    key: String,
    #[serde(default)]
    modifiers: Vec<String>,
}

async fn input_key(Path(id): Path<String>, ApiJson(body): ApiJson<InputKeyReq>) -> ApiResult {
    use crate::os_input::InputDriver as _;
    let id = validate_profile_id(&id)?;
    let key = body.key.trim();
    if key.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "`key` must not be empty"));
    }
    if body.modifiers.len() > MAX_KEY_MODIFIERS {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_KEY_MODIFIERS} modifiers are allowed"),
        ));
    }
    let mut modifiers = Vec::with_capacity(body.modifiers.len());
    for m in &body.modifiers {
        let trimmed = m.trim();
        if trimmed.is_empty() {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "`modifiers` entries must not be empty",
            ));
        }
        modifiers.push(trimmed.to_string());
    }

    space::control_pass(id).map_err(|e| refusal(&e))?;
    let pid = resolve_os_input_pid(id, crate::os_input::is_available())?;
    let target = crate::os_input::WindowTarget::new(pid, 0.0, 0.0, 1.0);
    let driver = crate::os_input::OsInputDriver::new();
    driver
        .press_key_chord(target, key, &modifiers)
        .await
        .map_err(map_os_input_error)?;
    Ok(Json(json!({
        "ok": true,
        "profile_id": id,
        "action": "key",
        "key": key,
        "modifiers": modifiers,
        "backend": crate::os_input::backend_name(),
    })))
}

#[derive(Deserialize)]
struct InputScrollReq {
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    #[serde(default)]
    viewport_offset_x: Option<f64>,
    #[serde(default)]
    viewport_offset_y: Option<f64>,
    #[serde(default)]
    dpr: Option<f64>,
}

async fn input_scroll(Path(id): Path<String>, ApiJson(body): ApiJson<InputScrollReq>) -> ApiResult {
    use crate::os_input::InputDriver as _;
    let id = validate_profile_id(&id)?;
    let x = validate_finite("x", body.x)?;
    let y = validate_finite("y", body.y)?;
    let dx = validate_finite("dx", body.dx)?;
    let dy = validate_finite("dy", body.dy)?;
    let ox = validate_finite_opt("viewport_offset_x", body.viewport_offset_x)?;
    let oy = validate_finite_opt("viewport_offset_y", body.viewport_offset_y)?;
    let dpr = validate_positive_opt("dpr", body.dpr)?;

    space::control_pass(id).map_err(|e| refusal(&e))?;
    let pid = resolve_os_input_pid(id, crate::os_input::is_available())?;
    let target = build_window_target(id, pid, ox, oy, dpr).await;
    let driver = crate::os_input::OsInputDriver::new();
    driver
        .wheel(target, x, y, dx, dy)
        .await
        .map_err(map_os_input_error)?;
    Ok(Json(json!({
        "ok": true,
        "profile_id": id,
        "action": "scroll",
        "x": x,
        "y": y,
        "dx": dx,
        "dy": dy,
        "backend": crate::os_input::backend_name(),
    })))
}

#[derive(Deserialize)]
struct BusRpcReq {
    method: String,
    #[serde(default)]
    params: Option<Value>,
    #[serde(default)]
    tab_id: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

async fn bus_rpc(Path(id): Path<String>, ApiJson(body): ApiJson<BusRpcReq>) -> ApiResult {
    let id = validate_profile_id(&id)?;
    let method = body.method.trim();
    if method.is_empty() {
        return Err(rpc_err(
            StatusCode::BAD_REQUEST,
            "INVALID_PARAMS",
            "`method` must not be empty",
        ));
    }
    space::control_pass(id).map_err(|e| refusal(&e))?;
    let timeout_ms = crate::clamp_bus_rpc_timeout_ms(body.timeout_ms);
    let bus = crate::bus_now().ok_or_else(|| {
        rpc_err(
            StatusCode::CONFLICT,
            "BUS_RPC_UNSUPPORTED",
            format!("control bus is not running or profile '{id}' is disconnected"),
        )
    })?;
    if !bus.supports_rpc(id) {
        return Err(rpc_err(
            StatusCode::CONFLICT,
            "BUS_RPC_UNSUPPORTED",
            format!("profile '{id}' is disconnected or does not support Control Bus v2 RPC"),
        ));
    }
    let tab_id = body
        .tab_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let params = body.params.unwrap_or_else(|| json!({}));

    match bus
        .rpc(
            id,
            tab_id,
            method,
            params,
            std::time::Duration::from_millis(timeout_ms),
        )
        .await
    {
        Ok(result) => Ok(Json(json!({ "ok": true, "result": result }))),
        Err(e) => {
            use crate::sync_bus::BusRpcError;
            match e.downcast_ref::<BusRpcError>() {
                Some(BusRpcError::Unsupported { .. }) => Err(rpc_err(
                    StatusCode::CONFLICT,
                    "BUS_RPC_UNSUPPORTED",
                    e.to_string(),
                )),
                Some(BusRpcError::Timeout { .. }) => Err(rpc_err(
                    StatusCode::GATEWAY_TIMEOUT,
                    "TIMEOUT",
                    e.to_string(),
                )),
                Some(BusRpcError::Remote { code, message, .. }) => Err(rpc_err(
                    StatusCode::BAD_GATEWAY,
                    code,
                    message.clone(),
                )),
                Some(BusRpcError::Disconnected { .. }) => Err(rpc_err(
                    StatusCode::BAD_GATEWAY,
                    "DISCONNECTED",
                    e.to_string(),
                )),
                Some(BusRpcError::QueueFull { .. }) => Err(rpc_err(
                    StatusCode::BAD_GATEWAY,
                    "OUTBOUND_QUEUE_FULL",
                    e.to_string(),
                )),
                None => Err(rpc_err(StatusCode::BAD_GATEWAY, "RPC_ERROR", e.to_string())),
            }
        }
    }
}

async fn export_cookies(Path(id): Path<String>) -> ApiResult {
    let cookies = crate::space::cookies::export_profile(&id)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(json!({ "cookies": cookies })))
}

#[derive(Deserialize)]
struct ImportCookiesReq {
    cookies: Vec<crate::space::cookies::Cookie>,
}

async fn import_cookies(Path(id): Path<String>, ApiJson(body): ApiJson<ImportCookiesReq>) -> ApiResult {
    // Running browser would clobber imports on exit.
    if crate::is_profile_running(&id) {
        return Err(err(
            StatusCode::CONFLICT,
            "stop the profile before importing cookies",
        ));
    }
    let n = crate::space::cookies::import_profile(&id, body.cookies)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(json!({ "imported": n })))
}

/// The running profiles of the space in use, then those left open in another (`elsewhere`).
async fn list_running() -> Json<Value> {
    Json(json!(space::running_everywhere()))
}

async fn list_fingerprints() -> ApiResult {
    let all = crate::fingerprints::list_all()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    let out: Vec<Value> = all
        .into_iter()
        .map(|e| {
            json!({
                "id": e.id,
                "label": e.label,
                "platform": e.platform,
                "chrome": e.chrome,
                "gpu": e.gpu,
                "builtin": e.builtin,
            })
        })
        .collect();
    Ok(Json(json!(out)))
}

#[derive(Deserialize)]
struct AddProxyReq {
    /// "scheme://user:pass@host:port" or "host:port:user:pass"; wins over fields.
    proxy: Option<String>,
    /// socks5 | http | https (default socks5).
    kind: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
    name: Option<String>,
    country: Option<String>,
    notes: Option<String>,
    /// #162: the provider's change-IP link; kept on this computer, never returned.
    change_ip_url: Option<String>,
}

/// Add proxy (an identical one already stored is reused); returns summary.
async fn add_proxy(Extension(t): Extension<Ticket>, ApiJson(body): ApiJson<AddProxyReq>) -> ApiResult {
    let mut entry = if let Some(s) = body.proxy.as_ref() {
        crate::space::proxy::parse_single(s)
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("unparseable proxy: {s}")))?
    } else {
        let host = body
            .host
            .clone()
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, "`proxy` string or host+port required"))?;
        let port = body
            .port
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, "`port` required"))?;
        let kind = match body.kind.as_deref() {
            Some("http") => crate::space::proxy::ProxyKind::Http,
            Some("https") => crate::space::proxy::ProxyKind::Https,
            _ => crate::space::proxy::ProxyKind::Socks5,
        };
        crate::space::proxy::ProxyEntry {
            id: String::new(),
            name: String::new(),
            kind,
            host,
            port,
            username: body.username.clone().unwrap_or_default(),
            password: body.password.clone().unwrap_or_default(),
            country: String::new(),
            notes: String::new(),
        }
    };
    // metadata overrides (applied to parsed entries too).
    if let Some(n) = body.name.filter(|s| !s.is_empty()) {
        entry.name = n;
    }
    if let Some(c) = body.country {
        entry.country = c;
    }
    if let Some(nt) = body.notes {
        entry.notes = nt;
    }
    if let Some(url) = body.change_ip_url.as_deref().filter(|u| !u.trim().is_empty()) {
        let ok = url::Url::parse(url.trim()).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
        if !ok {
            return Err(err(StatusCode::BAD_REQUEST, "`change_ip_url` must be an http(s) link"));
        }
    }
    let stored = crate::space::proxy::upsert_dedup(Door("POST /proxies"), &t, entry)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    if let Some(url) = body.change_ip_url.as_deref().filter(|u| !u.trim().is_empty()) {
        crate::space::proxy::rotation_set(&stored.id, Some(url)).map_err(fail(StatusCode::BAD_REQUEST))?;
    }
    crate::notify_store_changed("proxies");
    Ok(Json(json!({
        "id": stored.id,
        "name": stored.name,
        "kind": stored.kind,
        "host": stored.host,
        "port": stored.port,
        "country": stored.country,
    })))
}

async fn delete_proxy(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    space::proxy::delete(Door("DELETE /proxies/:id"), &t, &id)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("proxies");
    Ok(Json(json!({ "deleted": true, "id": id })))
}

/// #162: opens the proxy's change-IP link and reports the new exit.
async fn change_proxy_ip(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    let out = space::proxy::change_ip(Door("POST /proxies/:id/change-ip"), &t, &id)
        .await
        .map_err(fail(StatusCode::BAD_GATEWAY))?;
    crate::notify_store_changed("proxies");
    Ok(Json(json!({
        "id": id,
        "changed": out.changed,
        "before": out.before,
        "ip": out.after.as_ref().map(|g| g.ip.clone()),
        "country": out.after.as_ref().map(|g| g.country_code.clone()),
    })))
}

async fn list_proxies() -> ApiResult {
    crate::space::ready().await;
    let list = crate::space::proxy::list().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    // Credentials never exposed over API.
    let out: Vec<Value> = list
        .into_iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "kind": p.kind,
                "host": p.host,
                "port": p.port,
                "country": p.country,
            })
        })
        .collect();
    Ok(Json(json!(out)))
}

// ---- extensions ----

fn extension_json(e: &crate::space::extensions::ExtensionEntry, with_icon: bool) -> Value {
    json!({
        "id": e.id,
        "name": e.name,
        "version": e.version,
        "description": e.description,
        "size_bytes": e.size_bytes,
        "added_at": e.added_at,
        // Data URLs run to hundreds of kilobytes each; a listing of thirty
        // extensions is not the place for them.
        "icon": with_icon.then(|| e.icon.clone()),
    })
}

async fn list_extensions() -> ApiResult {
    crate::space::ready().await;
    let list = crate::space::extensions::list()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    let out: Vec<Value> = list.iter().map(|e| extension_json(e, false)).collect();
    Ok(Json(json!(out)))
}

#[derive(Deserialize)]
struct AddExtensionReq {
    /// Web Store page, a bare extension id, or a direct .crx / .zip link.
    url: Option<String>,
    /// Local .crx / .zip file, or an unpacked folder, on this machine.
    path: Option<String>,
}

/// Add to the library. The response carries the icon, since the caller has
/// just asked for exactly this one.
async fn add_extension(Extension(t): Extension<Ticket>, ApiJson(body): ApiJson<AddExtensionReq>) -> ApiResult {
    let entry = match (body.url.as_deref(), body.path.as_deref()) {
        (Some(u), _) if !u.is_empty() => crate::space::extensions::import_url(Door("POST /extensions"), &t, u)
            .await
            .map_err(fail_all(StatusCode::BAD_REQUEST))?,
        (_, Some(p)) if !p.is_empty() => crate::space::extensions::import(Door("POST /extensions"), &t, std::path::Path::new(p))
            .await
            .map_err(fail_all(StatusCode::BAD_REQUEST))?,
        _ => return Err(err(StatusCode::BAD_REQUEST, "`url` or `path` required")),
    };
    crate::notify_store_changed("extensions");
    Ok(Json(extension_json(&entry, true)))
}

async fn delete_extension(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    crate::space::extensions::delete(Door("DELETE /extensions/:id"), &t, &id)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("extensions");
    Ok(Json(json!({ "deleted": true, "id": id })))
}

// ---- extension updates (#150) ----
// The window's own updater: the same checks, the same approvals, one at a time.

/// Both fields optional, and so is the body itself.
#[derive(Deserialize, Default)]
struct ExtUpdateReq {
    /// One library id from `GET /extensions`; absent means the whole library.
    id: Option<String>,
    /// Lets in what the staged version asked about (`result: "confirm"`); one id only.
    #[serde(default)]
    confirmed: bool,
}

#[derive(Deserialize)]
struct ExtUpdateQuery {
    id: Option<String>,
}

/// This machine's library only: a team's extensions are not updated yet.
fn ext_updates_here(t: &Ticket) -> Result<(), ApiError> {
    match t.team() {
        Some(_) => Err(refusal(&CmdError::NotOffered(space::extensions::TEAM_UPDATES_NOT_YET))),
        None => Ok(()),
    }
}

/// Every library entry's update record, or the one `id` names.
fn ext_update_states(id: Option<&str>) -> Result<Vec<space::extensions::ExtensionUpdate>, ApiError> {
    let all = space::extensions::updates(crate::ext_updates::engine())
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    let Some(id) = id else { return Ok(all) };
    let one: Vec<_> = all.into_iter().filter(|u| u.id == id).collect();
    if one.is_empty() {
        return Err(err(StatusCode::NOT_FOUND, format!("no extension {id} in the library")));
    }
    Ok(one)
}

fn ext_updates_json(items: &[space::extensions::ExtensionUpdate]) -> Value {
    json!({ "checked_at": space::extensions::updates_checked_at(), "items": items })
}

async fn list_extension_updates(Extension(t): Extension<Ticket>, Query(q): Query<ExtUpdateQuery>) -> ApiResult {
    ext_updates_here(&t)?;
    space::ready().await;
    Ok(Json(ext_updates_json(&ext_update_states(q.id.as_deref())?)))
}

/// Asks the Web Store now. One request covers every linked extension, so `id`
/// only narrows the answer; a check already under way is waited for.
async fn check_extension_updates(Extension(t): Extension<Ticket>, OptionalApiJson(req): OptionalApiJson<ExtUpdateReq>) -> ApiResult {
    ext_updates_here(&t)?;
    space::ready().await;
    ext_update_states(req.id.as_deref())?;
    crate::ext_updates::check_now(&t).await.map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
    crate::notify_store_changed("extension-updates");
    Ok(Json(ext_updates_json(&ext_update_states(req.id.as_deref())?)))
}

/// What Update all puts in without asking anyone: a newer version, no Web Store flag.
fn ext_update_eligible(u: &space::extensions::ExtensionUpdate) -> bool {
    let state = serde_json::to_value(u.state).unwrap_or_default();
    (state == "available" || state == "ready") && u.flags.is_empty()
}

/// Updates one at a time, as the window does. With `id`, that one, whatever its
/// state (the updater refuses what it must). Without, every eligible one and
/// never `confirmed`; the rest are listed as not eligible, with their state.
async fn apply_extension_updates(Extension(t): Extension<Ticket>, OptionalApiJson(req): OptionalApiJson<ExtUpdateReq>) -> ApiResult {
    ext_updates_here(&t)?;
    space::ready().await;
    if req.confirmed && req.id.is_none() {
        return Err(err(StatusCode::BAD_REQUEST, "`confirmed` needs an `id`: updating them all never lets in new permissions"));
    }
    let engine = crate::ext_updates::engine();
    let mut results = Vec::new();
    let mut applied = 0;
    for u in ext_update_states(req.id.as_deref())? {
        if req.id.is_none() && !ext_update_eligible(&u) {
            results.push(json!({ "id": u.id, "result": "not_eligible", "state": u.state, "flags": u.flags }));
            continue;
        }
        let done = space::extensions::update(Door("POST /extensions/updates/apply"), &t, &u.id, req.confirmed, engine.clone()).await;
        let mut out = match done {
            Ok(d) => serde_json::to_value(&d).unwrap_or_else(|e| json!({ "result": "failed", "error": e.to_string() })),
            Err(e) => json!({ "result": "failed", "error": format!("{e:#}") }),
        };
        applied += usize::from(out["result"] == "applied");
        out["id"] = json!(u.id);
        results.push(out);
    }
    if applied > 0 {
        crate::notify_store_changed("extensions");
    }
    crate::notify_store_changed("extension-updates");
    let items = ext_update_states(req.id.as_deref()).unwrap_or_default();
    Ok(Json(json!({ "applied": applied, "results": results, "items": items })))
}

// ---- bookmarks ----

async fn list_bookmarks() -> ApiResult {
    crate::space::ready().await;
    let list = crate::space::bookmarks::list()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(serde_json::to_value(list).unwrap_or(Value::Null)))
}

#[derive(Deserialize)]
struct BookmarkReq {
    /// Present = update that bookmark; absent = a new one.
    id: Option<String>,
    url: String,
    /// Blank uses the address itself.
    title: Option<String>,
    /// Launcher folder; "" (or absent) means every profile.
    folder: Option<String>,
    /// Chrome's root: "bookmark_bar" (or absent on a new one), "other" or "synced".
    root: Option<String>,
    /// Bookmark folders inside that root, outermost first. Absent, an updated one keeps its place.
    path: Option<Vec<String>>,
}

/// Upsert. Profiles pick the change up on their next launch, not immediately —
/// the bookmarks file is written just before the browser reads it.
async fn save_bookmark(Extension(t): Extension<Ticket>, ApiJson(body): ApiJson<BookmarkReq>) -> ApiResult {
    let id = body.id.unwrap_or_default();
    let was = if id.is_empty() || (body.root.is_some() && body.path.is_some()) {
        None
    } else {
        crate::space::bookmarks::list().ok().and_then(|l| l.into_iter().find(|b| b.id == id))
    };
    let mark = crate::space::bookmarks::Bookmark {
        title: body.title.unwrap_or_default(),
        url: body.url,
        folder: body.folder.unwrap_or_default(),
        root: body.root.or_else(|| was.as_ref().map(|b| b.root.clone())).unwrap_or_default(),
        path: body.path.or_else(|| was.map(|b| b.path)).unwrap_or_default(),
        id,
    };
    let saved = crate::space::bookmarks::save(Door("POST /bookmarks"), &t, mark)
        .await
        .map_err(fail(StatusCode::BAD_REQUEST))?;
    crate::notify_store_changed("bookmarks");
    Ok(Json(serde_json::to_value(saved).unwrap_or(Value::Null)))
}

async fn delete_bookmark(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    crate::space::bookmarks::delete(Door("DELETE /bookmarks/:id"), &t, &id)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("bookmarks");
    Ok(Json(json!({ "deleted": true, "id": id })))
}

// ---- tags ----

/// The palette a tag's color is one of (src/shared/constants/labelColors.ts).
const TAG_COLORS: [&str; 8] = ["blue", "violet", "magenta", "red", "orange", "yellow", "green", "sky"];

/// A profile's tag ids.
fn profile_tags(id: &str) -> Vec<String> {
    space::tags::list().ok().and_then(|s| s.by_profile.get(id).cloned()).unwrap_or_default()
}

/// Tag ids for what a caller named: each entry a tag's id or its name (case
/// aside), each once. An unknown one is refused, as an unknown extension is.
fn resolve_tags(wanted: &[String]) -> Result<Vec<String>, ApiError> {
    let state = space::tags::list().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    let mut ids: Vec<String> = Vec::new();
    let mut missing = Vec::new();
    for w in wanted.iter().map(|w| w.trim()) {
        let hit = state.tags.iter().find(|t| t.id == w)
            .or_else(|| state.tags.iter().find(|t| t.name.to_lowercase() == w.to_lowercase()));
        match hit {
            Some(t) if !ids.contains(&t.id) => ids.push(t.id.clone()),
            Some(_) => {}
            None => missing.push(w.to_string()),
        }
    }
    if missing.is_empty() {
        Ok(ids)
    } else {
        Err(err(StatusCode::BAD_REQUEST, format!("no such tag: {} (POST /tags makes one)", missing.join(", "))))
    }
}

/// Gives the profile exactly these tag ids, with the tag-assign door (Edit on the profile).
async fn assign_tags(t: &Ticket, id: &str, ids: Vec<String>) -> Result<(), ApiError> {
    let by_profile = std::collections::BTreeMap::from([(id.to_string(), ids)]);
    space::tags::assign(Door("PUT /profiles/:id/tags"), t, by_profile)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("tags");
    Ok(())
}

/// The tags in their order, and `by_profile`: tag ids by profile id.
async fn list_tags() -> ApiResult {
    space::ready().await;
    let state = space::tags::list().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(serde_json::to_value(state).unwrap_or(Value::Null)))
}

#[derive(Deserialize)]
struct TagReq {
    /// Present = rename or recolor that tag; absent = a new one.
    id: Option<String>,
    name: String,
    /// One of `TAG_COLORS`. Absent, a new tag takes the next one and an existing one keeps its own.
    color: Option<String>,
}

/// Adds a tag or changes one. Two tags cannot share a name (case aside): 400.
async fn save_tag_ep(Extension(t): Extension<Ticket>, ApiJson(body): ApiJson<TagReq>) -> ApiResult {
    space::ready().await;
    let state = space::tags::list().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    let id = body.id.unwrap_or_default();
    let was = match id.as_str() {
        "" => None,
        id => Some(
            state.tags.iter().find(|x| x.id == id).cloned()
                .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("no such tag: {id}")))?,
        ),
    };
    let color = match body.color {
        Some(c) => {
            let c = c.trim().to_lowercase();
            if !TAG_COLORS.contains(&c.as_str()) {
                return Err(err(StatusCode::BAD_REQUEST, format!("`color` is one of: {}", TAG_COLORS.join(", "))));
            }
            c
        }
        None => was.map(|w| w.color).unwrap_or_else(|| TAG_COLORS[state.tags.len() % TAG_COLORS.len()].to_string()),
    };
    let tag = space::tags::Tag { id, name: body.name, color };
    let saved = space::tags::save(Door("POST /tags"), &t, tag, None)
        .await
        .map_err(fail(StatusCode::BAD_REQUEST))?;
    crate::notify_store_changed("tags");
    Ok(Json(serde_json::to_value(saved).unwrap_or(Value::Null)))
}

/// Deletes the tag; the profiles that carried it stay, without it.
async fn delete_tag_ep(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    space::ready().await;
    let known = space::tags::list().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    if !known.tags.iter().any(|x| x.id == id) {
        return Err(err(StatusCode::NOT_FOUND, format!("no such tag: {id}")));
    }
    space::tags::delete(Door("DELETE /tags/:id"), &t, &id)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("tags");
    Ok(Json(json!({ "deleted": true, "id": id })))
}

#[derive(Deserialize)]
struct ProfileTagsReq {
    /// The profile's tags, exactly: ids or names from `GET /tags`; `[]` clears.
    tags: Vec<String>,
}

/// Gives one profile exactly these tags.
async fn set_profile_tags(Extension(t): Extension<Ticket>, Path(id): Path<String>, ApiJson(body): ApiJson<ProfileTagsReq>) -> ApiResult {
    space::ready().await;
    let exists = space::profile::list_all()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?
        .iter()
        .any(|m| m.id == id);
    if !exists {
        return Err(err(StatusCode::NOT_FOUND, format!("no such profile: {id}")));
    }
    let ids = resolve_tags(&body.tags)?;
    assign_tags(&t, &id, ids).await?;
    Ok(Json(json!({ "id": id, "tags": profile_tags(&id) })))
}

// ---- profile templates (#145) ----

async fn list_templates() -> ApiResult {
    crate::space::ready().await;
    let list = space::templates::list().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(serde_json::to_value(list).unwrap_or(Value::Null)))
}

#[derive(Deserialize)]
struct TemplateReq {
    /// Present = change that template; absent = a new one.
    id: Option<String>,
    name: String,
    /// The profile whose settings, folder, tags and fingerprint source it takes.
    profile_id: Option<String>,
    /// Over the profile's, when both are given.
    settings: Option<serde_json::Map<String, Value>>,
    source: Option<space::templates::Source>,
    folder: Option<String>,
    tags: Option<Vec<String>>,
    /// Absent keeps it as it is (no for a new one).
    is_default: Option<bool>,
}

/// Upsert. A template keeps a profile's settings and where its fingerprint came
/// from, never the fingerprint, name, notes or cookies.
async fn save_template(Extension(t): Extension<Ticket>, ApiJson(body): ApiJson<TemplateReq>) -> ApiResult {
    crate::space::ready().await;
    let id = body.id.unwrap_or_default();
    let mut tpl = match id.as_str() {
        "" => space::templates::ProfileTemplate::default(),
        id => space::templates::get(id).map_err(fail(StatusCode::NOT_FOUND))?,
    };
    if let Some(pid) = body.profile_id.as_deref() {
        let stored = space::profile::fetch(pid).await.map_err(fail(StatusCode::NOT_FOUND))?;
        if stored.meta.lock.is_some() {
            return Err(err(StatusCode::CONFLICT, space::profile::NOT_FOR_PROTECTED));
        }
        let folder = stored.meta.folder.clone();
        let config = match serde_json::to_value(&stored) {
            Ok(Value::Object(m)) => m,
            _ => return Err(err(StatusCode::INTERNAL_SERVER_ERROR, "the profile is not readable")),
        };
        tpl.settings = space::templates::settings_of(&config);
        tpl.source = space::templates::source_of(&config);
        tpl.folder = folder;
        tpl.tags = space::tags::list().map(|s| s.by_profile.get(pid).cloned().unwrap_or_default()).unwrap_or_default();
    }
    tpl.id = id;
    tpl.name = body.name;
    if let Some(d) = body.is_default {
        tpl.is_default = d;
    }
    if let Some(s) = body.settings {
        tpl.settings = s;
    }
    if let Some(s) = body.source {
        tpl.source = s;
    }
    if let Some(f) = body.folder {
        tpl.folder = f;
    }
    if let Some(tags) = body.tags {
        tpl.tags = tags;
    }
    let saved = space::templates::save(Door("POST /templates"), &t, tpl).await.map_err(fail(StatusCode::BAD_REQUEST))?;
    crate::notify_store_changed("templates");
    Ok(Json(serde_json::to_value(saved).unwrap_or(Value::Null)))
}

async fn delete_template(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    space::templates::delete(Door("DELETE /templates/:id"), &t, &id).await.map_err(fail(StatusCode::NOT_FOUND))?;
    crate::notify_store_changed("templates");
    Ok(Json(json!({ "deleted": true, "id": id })))
}

#[derive(Deserialize, Default)]
struct FromTemplateReq {
    /// Absent: the template's name and the lowest number free.
    name: Option<String>,
    notes: Option<String>,
    /// Absent: the template's folder.
    folder: Option<String>,
}

/// The lowest "`base` N" no profile of the space is called yet.
fn numbered(base: &str) -> String {
    let taken: std::collections::HashSet<String> =
        space::profile::list_all().map(|l| l.into_iter().map(|p| p.name).collect()).unwrap_or_default();
    (1..).map(|n| format!("{base} {n}")).find(|n| !taken.contains(n)).unwrap_or_else(|| base.to_string())
}

/// A new profile from a template, with a fingerprint of its own drawn from the
/// template's source. A proxy, extension or tag this space no longer has is left out.
async fn create_from_template(
    Extension(t): Extension<Ticket>,
    Path(id): Path<String>,
    OptionalApiJson(body): OptionalApiJson<FromTemplateReq>,
) -> ApiResult {
    crate::space::ready().await;
    let door = Door("POST /templates/:id/profiles");
    let tpl = space::templates::get(&id).map_err(fail(StatusCode::NOT_FOUND))?;
    let (mut cfg, fid) =
        crate::profile_from_template(crate::main_window().as_ref(), &tpl).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let name = body.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| numbered(&tpl.name));
    cfg.insert("name".into(), json!(name));
    cfg.insert("notes".into(), json!(body.notes.unwrap_or_default()));
    let folder = body.folder.unwrap_or_else(|| tpl.folder.clone());
    let proxies: Vec<String> = space::proxy::list().map(|l| l.into_iter().map(|p| p.id).collect()).unwrap_or_default();
    let extensions: Vec<String> = space::extensions::list().map(|l| l.into_iter().map(|e| e.id).collect()).unwrap_or_default();
    let meta = cfg.entry("_meta").or_insert_with(|| json!({})).as_object_mut().ok_or_else(|| err(StatusCode::INTERNAL_SERVER_ERROR, "no _meta"))?;
    meta.insert("folder".into(), json!(folder));
    if meta.get("proxy_id").and_then(Value::as_str).is_some_and(|p| !proxies.iter().any(|x| x == p)) {
        meta.insert("proxy_id".into(), Value::Null);
    }
    if let Some(Value::Array(ids)) = meta.get_mut("extensions") {
        ids.retain(|e| e.as_str().is_some_and(|e| extensions.iter().any(|x| x == e)));
    }
    let stored: space::profile::StoredProfile =
        serde_json::from_value(Value::Object(cfg)).map_err(fail(StatusCode::BAD_REQUEST))?;
    let made = space::profile::Made {
        proxy_id: stored.meta.proxy_id.as_deref(),
        inline_proxy: false,
        extensions: !stored.meta.extensions.is_empty(),
    };
    space::profile::check_create(door, &t, &folder, &made).map_err(fail(StatusCode::FORBIDDEN))?;
    let pm = space::profile::save(door, &t, stored, Default::default()).await.map_err(fail(StatusCode::BAD_REQUEST))?;
    let known: Vec<String> = space::tags::list().map(|s| s.tags.into_iter().map(|x| x.id).collect()).unwrap_or_default();
    let tags: Vec<String> = tpl.tags.iter().filter(|x| known.contains(x)).cloned().collect();
    if !tags.is_empty() {
        let by_profile = std::collections::BTreeMap::from([(pm.id.clone(), tags)]);
        if let Err(e) = space::tags::assign(Door("tag_assign"), &t, by_profile).await {
            eprintln!("[api] profile {} made from template {id} without its tags: {e:#}", pm.id);
        }
        crate::notify_store_changed("tags");
    }
    crate::notify_store_changed("profiles");
    let mut out = serde_json::to_value(&pm).unwrap_or(Value::Null);
    if let Some(o) = out.as_object_mut() {
        o.insert("fingerprint_id".into(), json!(fid));
        o.insert("template_id".into(), json!(tpl.id));
    }
    Ok(Json(out))
}

// ---- trash ----

async fn list_trash() -> ApiResult {
    let list = crate::space::trash::list()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(serde_json::to_value(list).unwrap_or(Value::Null)))
}

/// Puts the profile back under its own id, so anything that referenced it
/// still points at it.
async fn restore_trash(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    let meta = crate::space::trash::restore(&t, &id)
        .map_err(fail(StatusCode::NOT_FOUND))?;
    crate::notify_store_changed("profiles");
    Ok(Json(serde_json::to_value(meta).unwrap_or(Value::Null)))
}

/// Deletes the archive for good. There is nothing after this.
async fn purge_trash(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    crate::space::trash::purge(&t, &id)
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("trash");
    Ok(Json(json!({ "purged": true, "id": id })))
}

async fn list_folders() -> ApiResult {
    crate::space::ready().await;
    let metas = crate::space::profile::list_all().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    let mut set = std::collections::BTreeSet::new();
    for m in metas {
        if !m.folder.is_empty() {
            set.insert(m.folder);
        }
    }
    Ok(Json(json!(set.into_iter().collect::<Vec<_>>())))
}

/// Normalize platform string to library tag vocabulary.
fn normalize_platform(p: &str) -> String {
    let os = space::templates::os_of(p);
    if !os.is_empty() {
        return os;
    }
    match p.trim().to_lowercase().as_str() {
        "phone" | "mobile" => "Android".into(),
        other => other.to_string(),
    }
}

/// Select the highest-priority non-empty compatibility tier from evaluated
/// library entries:
/// - Tier 0: `compatible && !subgroup_mismatch && !vendor_mismatch && arch_exact`
/// - Tier 1: `compatible && !subgroup_mismatch && !vendor_mismatch`
/// - Tier 2: `compatible && !subgroup_mismatch`
/// - Tier 3: `compatible`
/// - Tier 4: all candidates (never empty when `items` is non-empty)
pub(crate) fn select_compat_tier<'a, T>(items: &'a [(T, crate::gpu_caps::Compat)]) -> Vec<&'a T> {
    let t0: Vec<&T> = items
        .iter()
        .filter(|(_, c)| c.compatible && !c.subgroup_mismatch && !c.vendor_mismatch && c.arch_exact)
        .map(|(e, _)| e)
        .collect();
    if !t0.is_empty() {
        return t0;
    }
    let t1: Vec<&T> = items
        .iter()
        .filter(|(_, c)| c.compatible && !c.subgroup_mismatch && !c.vendor_mismatch)
        .map(|(e, _)| e)
        .collect();
    if !t1.is_empty() {
        return t1;
    }
    let t2: Vec<&T> = items
        .iter()
        .filter(|(_, c)| c.compatible && !c.subgroup_mismatch)
        .map(|(e, _)| e)
        .collect();
    if !t2.is_empty() {
        return t2;
    }
    let t3: Vec<&T> = items
        .iter()
        .filter(|(_, c)| c.compatible)
        .map(|(e, _)| e)
        .collect();
    if !t3.is_empty() {
        return t3;
    }
    items.iter().map(|(e, _)| e).collect()
}

/// Filter library templates for `platform` (defaulting to `host_os`), preferring
/// host-GPU-compatible templates via `select_compat_tier` whenever cached
/// `HostGlCaps` are available AND the target platform matches `host_os`.
pub(crate) fn filter_fingerprint_candidates<'a>(
    all: &'a [crate::fingerprints::LibraryEntry],
    platform: Option<&str>,
    host_os: &str,
    host_caps: Option<&crate::gpu_caps::HostGlCaps>,
) -> Vec<&'a crate::fingerprints::LibraryEntry> {
    let want = platform
        .map(normalize_platform)
        .unwrap_or_else(|| normalize_platform(host_os));
    let matching: Vec<&crate::fingerprints::LibraryEntry> = all
        .iter()
        .filter(|e| normalize_platform(&e.platform).eq_ignore_ascii_case(&want))
        .collect();
    let pool: Vec<&crate::fingerprints::LibraryEntry> = if matching.is_empty() {
        all.iter().collect()
    } else {
        matching
    };
    let Some(caps) = host_caps.filter(|_| want.eq_ignore_ascii_case(&normalize_platform(host_os))) else {
        return pool;
    };
    let evaluated: Vec<(&crate::fingerprints::LibraryEntry, crate::gpu_caps::Compat)> = pool
        .into_iter()
        .map(|e| (e, crate::gpu_caps::compat(&e.payload, caps)))
        .collect();
    select_compat_tier(&evaluated).into_iter().copied().collect()
}

/// Random fingerprint id for platform (host OS when None); prefers host-GPU-compatible
/// templates when cached caps exist for the host OS, and triggers a non-blocking
/// background probe when cached caps are not populated yet.
fn random_fingerprint_for(platform: Option<&str>) -> Result<String, ApiError> {
    let all = crate::fingerprints::list_all()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    if all.is_empty() {
        return Err(err(StatusCode::NOT_FOUND, "fingerprint library is empty"));
    }
    let host_os = crate::host_platform();
    let host_caps = crate::gpu_caps::cached_host_caps();
    if host_caps.is_none() {
        crate::gpu_caps::spawn_background_probe();
    }
    let pool = filter_fingerprint_candidates(&all, platform, &host_os, host_caps.as_ref());
    let idx = (uuid::Uuid::new_v4().as_bytes()[0] as usize) % pool.len();
    Ok(pool[idx].id.clone())
}

// ---- automation ----
//
// Storage answers in every build; running only where the `automation` feature
// is compiled in.

async fn list_projects() -> ApiResult {
    crate::space::ready().await;
    let list = crate::space::automation::list()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(serde_json::to_value(list).unwrap_or(Value::Null)))
}

#[derive(Deserialize, Default)]
struct CreateProjectReq {
    #[serde(default)]
    name: String,
}

async fn create_project(Extension(t): Extension<Ticket>, OptionalApiJson(body): OptionalApiJson<CreateProjectReq>) -> ApiResult {
    let name = body.name;
    let project = crate::space::automation::create(Door("POST /automation/projects"), &t, &name)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("automation");
    Ok(Json(serde_json::to_value(project).unwrap_or(Value::Null)))
}

fn find_project(id: &str) -> Result<crate::space::automation::Project, ApiError> {
    crate::space::automation::list()
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| refusal(&CmdError::Missing("no such project".into())))
}

async fn get_project(Path(id): Path<String>) -> ApiResult {
    crate::space::ready().await;
    Ok(Json(serde_json::to_value(find_project(&id)?).unwrap_or(Value::Null)))
}

/// Whole-project replace. The id in the path wins over the body's, and an
/// unknown id is a 404 rather than a silent create.
async fn save_project(Extension(t): Extension<Ticket>, Path(id): Path<String>, ApiJson(mut body): ApiJson<Value>) -> ApiResult {
    find_project(&id)?;
    if let Some(obj) = body.as_object_mut() {
        obj.insert("id".into(), Value::String(id.clone()));
    }
    let project: crate::space::automation::Project = serde_json::from_value(body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("that is not a project: {e}")))?;
    if let Some(s) = &project.schedule {
        crate::schedule::check(s).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    let saved = crate::space::automation::save(Door("PUT /automation/projects/:id"), &t, project)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("automation");
    Ok(Json(serde_json::to_value(saved).unwrap_or(Value::Null)))
}

/// Sets or clears (null) one project's schedule; the rest of the project is left alone.
async fn set_schedule(Extension(t): Extension<Ticket>, Path(id): Path<String>, ApiJson(body): ApiJson<Value>) -> ApiResult {
    let mut project = find_project(&id)?;
    let schedule: Option<crate::space::automation::Schedule> = serde_json::from_value(body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("that is not a schedule: {e}")))?;
    if let Some(s) = &schedule {
        crate::schedule::check(s).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    project.schedule = schedule;
    let saved = crate::space::automation::save(Door("PUT /automation/projects/:id/schedule"), &t, project)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("automation");
    Ok(Json(serde_json::to_value(saved).unwrap_or(Value::Null)))
}

/// Each scheduled project: where it fires, its next run and how the last scheduled one went.
async fn list_schedules() -> ApiResult {
    crate::space::ready().await;
    let projects = crate::space::automation::list().map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    let lasts = crate::schedule::last_runs();
    let views = crate::schedule::views(&projects, &crate::team::device_id(), &lasts, chrono::Utc::now(), &chrono::Local);
    Ok(Json(serde_json::to_value(views).unwrap_or(Value::Null)))
}

async fn delete_project(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    find_project(&id)?;
    crate::space::automation::delete(Door("DELETE /automation/projects/:id"), &t, &id)
        .await
        .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
    crate::notify_store_changed("automation");
    Ok(Json(json!({ "deleted": true, "id": id })))
}

async fn duplicate_project(Extension(t): Extension<Ticket>, Path(id): Path<String>) -> ApiResult {
    find_project(&id)?;
    let copy = crate::space::automation::duplicate(Door("POST /automation/projects/:id/duplicate"), &t, &id)
        .await
        .map_err(fail(StatusCode::NOT_FOUND))?;
    crate::notify_store_changed("automation");
    Ok(Json(serde_json::to_value(copy).unwrap_or(Value::Null)))
}

/// Export strips every parameter marked secret, so a bundle carries no passwords.
async fn export_project(Path(id): Path<String>) -> ApiResult {
    let bundle = crate::space::automation::export(&id)
        .map_err(fail(StatusCode::NOT_FOUND))?;
    Ok(Json(serde_json::to_value(bundle).unwrap_or(Value::Null)))
}

async fn import_project(Extension(t): Extension<Ticket>, ApiJson(body): ApiJson<Value>) -> ApiResult {
    let bundle: crate::space::automation::Bundle = serde_json::from_value(body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("that is not a project bundle: {e}")))?;
    let project = crate::space::automation::import(Door("POST /automation/import"), &t, bundle)
        .await
        .map_err(fail(StatusCode::BAD_REQUEST))?;
    crate::notify_store_changed("automation");
    Ok(Json(serde_json::to_value(project).unwrap_or(Value::Null)))
}

/// Answers as soon as the run is under way; progress comes from `/status`.
async fn run_project(Path(id): Path<String>) -> ApiResult {
    #[cfg(feature = "automation")]
    {
        find_project(&id)?;
        crate::runner::start(&id)
            .await
            .map_err(fail(StatusCode::BAD_REQUEST))?;
        return Ok(Json(json!({ "project_id": id, "running": true })));
    }
    #[cfg(not(feature = "automation"))]
    {
        let _ = id;
        Err(err(StatusCode::NOT_IMPLEMENTED, "automation is not compiled into this build"))
    }
}

/// Asks the run to stop. The browsers it started close on their own once the
/// step they are in finishes, so a run does not vanish the instant this answers.
async fn stop_project(Path(id): Path<String>) -> ApiResult {
    #[cfg(feature = "automation")]
    {
        crate::runner::stop(&id);
        return Ok(Json(json!({ "project_id": id, "stopping": true })));
    }
    #[cfg(not(feature = "automation"))]
    {
        let _ = id;
        Err(err(StatusCode::NOT_IMPLEMENTED, "automation is not compiled into this build"))
    }
}

/// The run's state, or null when the project is not running and has not run
/// since the launcher started.
async fn project_status(Path(id): Path<String>) -> ApiResult {
    #[cfg(feature = "automation")]
    {
        return Ok(Json(
            serde_json::to_value(crate::runner::status(&id)).unwrap_or(Value::Null),
        ));
    }
    #[cfg(not(feature = "automation"))]
    {
        let _ = id;
        Err(err(StatusCode::NOT_IMPLEMENTED, "automation is not compiled into this build"))
    }
}

/// Every run going right now — what the fleet window shows.
async fn list_runs() -> ApiResult {
    #[cfg(feature = "automation")]
    {
        return Ok(Json(serde_json::to_value(crate::runner::all()).unwrap_or(Value::Null)));
    }
    #[cfg(not(feature = "automation"))]
    Err(err(StatusCode::NOT_IMPLEMENTED, "automation is not compiled into this build"))
}

async fn list_modules() -> ApiResult {
    #[cfg(feature = "automation")]
    {
        let list = crate::wasm::list()
            .map_err(fail(StatusCode::INTERNAL_SERVER_ERROR))?;
        return Ok(Json(serde_json::to_value(list).unwrap_or(Value::Null)));
    }
    #[cfg(not(feature = "automation"))]
    Err(err(StatusCode::NOT_IMPLEMENTED, "automation is not compiled into this build"))
}

#[derive(Deserialize)]
struct InstallModuleReq {
    path: String,
}

/// `path` is a .wasm file on this machine; the API is local and a module is
/// native code the operator built themselves.
async fn install_module(ApiJson(body): ApiJson<InstallModuleReq>) -> ApiResult {
    #[cfg(feature = "automation")]
    {
        if body.path.trim().is_empty() {
            return Err(err(StatusCode::BAD_REQUEST, "`path` required"));
        }
        let info = crate::wasm::install(body.path.trim())
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
        return Ok(Json(serde_json::to_value(info).unwrap_or(Value::Null)));
    }
    #[cfg(not(feature = "automation"))]
    {
        let _ = body.path;
        Err(err(StatusCode::NOT_IMPLEMENTED, "automation is not compiled into this build"))
    }
}

async fn remove_module(Path(id): Path<String>) -> ApiResult {
    #[cfg(feature = "automation")]
    {
        crate::wasm::remove(&id)
            .map_err(fail(StatusCode::NOT_FOUND))?;
        return Ok(Json(json!({ "deleted": true, "id": id })));
    }
    #[cfg(not(feature = "automation"))]
    {
        let _ = id;
        Err(err(StatusCode::NOT_IMPLEMENTED, "automation is not compiled into this build"))
    }
}

// ---- server ----

pub async fn serve(secret: String, port: u16) {
    use axum::ServiceExt as _;

    set_secret(&secret);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => {
            let bound_addr = listener.local_addr().unwrap_or(addr);
            let app = router_for_port(bound_addr.port());
            eprintln!("[launcher] automation API listening on http://{bound_addr}");
            if let Err(e) = axum::serve(listener, app.into_make_service()).await {
                eprintln!("[launcher] API server error: {e}");
            }
        }
        Err(e) => eprintln!("[launcher] API bind {addr} failed: {e}"),
    }
}

/// Every route, assembled. Split out so a test can build it: axum only catches
/// two routes on one path at construction, and that is a panic at startup.
#[cfg(test)]
fn router() -> BoundaryService {
    router_for_port(0)
}

fn router_for_port(expected_port: u16) -> BoundaryService {
    let protected = Router::new()
        .route("/profiles", get(list_profiles).post(create_profile))
        .route("/profiles/temporary", post(create_temporary))
        .route("/profiles/:id", get(get_profile).patch(edit_profile).delete(delete_profile))
        .route("/profiles/:id/start", post(start_profile))
        .route("/profiles/:id/stop", post(stop_profile))
        .route("/profiles/:id/control", get(get_profile_control))
        .route("/profiles/:id/input/move", post(input_move))
        .route("/profiles/:id/input/click", post(input_click))
        .route("/profiles/:id/input/drag", post(input_drag))
        .route("/profiles/:id/input/type", post(input_type))
        .route("/profiles/:id/input/key", post(input_key))
        .route("/profiles/:id/input/scroll", post(input_scroll))
        .route("/profiles/:id/bus/rpc", post(bus_rpc))
        .route("/profiles/:id/cookies", get(export_cookies).post(import_cookies))
        .route("/folders", get(list_folders))
        .route("/folders/:folder", patch(rename_folder_ep).delete(delete_folder_ep))
        .route("/folders/:folder/profiles", post(create_profile_in_folder))
        .route("/fingerprint/new", get(new_fingerprint))
        .route("/fingerprint/new/:platform", get(new_fingerprint_for))
        .route("/fingerprints", get(list_fingerprints))
        .route("/running", get(list_running))
        .route("/proxies", get(list_proxies).post(add_proxy))
        .route("/proxies/:id", delete(delete_proxy))
        .route("/proxies/:id/change-ip", post(change_proxy_ip))
        .route("/extensions", get(list_extensions).post(add_extension))
        .route("/extensions/:id", delete(delete_extension))
        .route("/extensions/updates", get(list_extension_updates))
        .route("/extensions/updates/check", post(check_extension_updates))
        .route("/extensions/updates/apply", post(apply_extension_updates))
        .route("/bookmarks", get(list_bookmarks).post(save_bookmark))
        .route("/bookmarks/:id", delete(delete_bookmark))
        .route("/tags", get(list_tags).post(save_tag_ep))
        .route("/tags/:id", delete(delete_tag_ep))
        .route("/profiles/:id/tags", put(set_profile_tags))
        .route("/templates", get(list_templates).post(save_template))
        .route("/templates/:id", delete(delete_template))
        .route("/templates/:id/profiles", post(create_from_template))
        .route("/trash", get(list_trash))
        .route("/trash/:id", delete(purge_trash))
        .route("/trash/:id/restore", post(restore_trash))
        .route("/automation/projects", get(list_projects).post(create_project))
        .route(
            "/automation/projects/:id",
            get(get_project).put(save_project).delete(delete_project),
        )
        .route("/automation/projects/:id/duplicate", post(duplicate_project))
        .route("/automation/projects/:id/schedule", put(set_schedule))
        .route("/automation/projects/:id/export", get(export_project))
        .route("/automation/projects/:id/run", post(run_project))
        .route("/automation/projects/:id/stop", post(stop_project))
        .route("/automation/projects/:id/status", get(project_status))
        .route("/automation/import", post(import_project))
        .route("/automation/runs", get(list_runs))
        .route("/automation/schedules", get(list_schedules))
        .route("/automation/modules", get(list_modules).post(install_module))
        .route("/automation/modules/:id", delete(remove_module))
        .route_layer(middleware::from_fn(in_space))
        .route_layer(middleware::from_fn(auth));

    let inner = Router::new()
        .route("/health", get(health))
        .merge(protected)
        .layer(middleware::from_fn(unless_locked));
    BoundaryService { inner, expected_port }
}

/// While the data is being moved or reset (the lock in migrate.rs), every
/// route answers 503: nothing starts, and nothing is written into folders on
/// their way out.
async fn unless_locked(req: Request, next: Next) -> Response {
    if crate::migrate::in_progress() {
        return err(StatusCode::SERVICE_UNAVAILABLE, crate::launch::LOCKED).into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    /// Two routes on one path panic when the router is built, so building it
    /// is the whole test.
    #[test]
    fn router_builds() {
        let _ = router();
    }

    #[tokio::test]
    async fn automation_needs_a_token() {
        let _serial = crate::migrate::serial();
        for (method, path) in [
            ("GET", "/automation/projects"),
            ("GET", "/automation/runs"),
            ("POST", "/automation/projects/x/run"),
            ("GET", "/automation/modules"),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(path)
                .header(HOST, "127.0.0.1")
                .body(Body::empty())
                .unwrap();
            let res = router().oneshot(req).await.unwrap();
            assert_eq!(
                res.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {path} answered without a token"
            );
        }
    }

    /// `/health` is the one route that stays open, for probing before a token.
    #[tokio::test]
    async fn health_stays_open() {
        let _serial = crate::migrate::serial();
        let req = Request::builder()
            .uri("/health")
            .header(HOST, "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        let res = router().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    /// I4: every route, open or not, answers 503 while the lock is held.
    #[tokio::test]
    async fn every_route_waits_while_the_data_lock_is_held() {
        let _serial = crate::migrate::serial();
        assert!(crate::migrate::hold());
        let mut answers = Vec::new();
        for (method, path) in [("GET", "/health"), ("GET", "/profiles"), ("POST", "/profiles/x/start")] {
            let req = Request::builder()
                .method(method)
                .uri(path)
                .header(HOST, "127.0.0.1")
                .body(Body::empty())
                .unwrap();
            answers.push(router().oneshot(req).await.unwrap().status());
        }
        crate::migrate::release();
        assert!(answers.iter().all(|s| *s == StatusCode::SERVICE_UNAVAILABLE), "{answers:?}");
    }

    /// One request with the API's token; the answer and the edition it is about.
    async fn authed(method: &str, path: &str, body: Option<Value>) -> (StatusCode, Option<String>, Value) {
        set_secret("api-personal-test");
        let token = mint("api-personal-test", 600).unwrap();
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "127.0.0.1")
            .header(AUTHORIZATION, format!("Bearer {token}"));
        let req = match body {
            Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let res = router().oneshot(req).await.unwrap();
        let status = res.status();
        let epoch = res.headers().get(EPOCH_HEADER).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, epoch, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// #150: the updater over HTTP answers for the library and keeps its rules.
    #[tokio::test]
    async fn extension_updates_answer_for_the_library_and_keep_their_rules() {
        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-ext-updates").with_config();
        let (status, _, got) = authed("GET", "/extensions/updates", None).await;
        assert_eq!(status, StatusCode::OK, "{got}");
        assert_eq!(got["items"], json!([]));
        assert!(got["checked_at"].is_u64(), "{got}");

        let (status, _, got) = authed("POST", "/extensions/updates/apply", None).await;
        assert_eq!((status, got["applied"].as_u64(), got["results"].clone()), (StatusCode::OK, Some(0), json!([])));

        let (status, _, got) = authed("POST", "/extensions/updates/apply", Some(json!({ "confirmed": true }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "bulk never confirms: {got}");
        for (method, path, body) in [
            ("GET", "/extensions/updates?id=nope", None),
            ("POST", "/extensions/updates/check", Some(json!({ "id": "nope" }))),
            ("POST", "/extensions/updates/apply", Some(json!({ "id": "nope" }))),
        ] {
            let (status, _, got) = authed(method, path, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {got}");
        }
        let (status, _, _) = authed("POST", "/extensions/updates/check", Some(json!("not an object"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn the_personal_space_writes_as_before_and_says_its_edition() {
        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-personal").with_config();
        let (status, epoch, made) = authed("POST", "/profiles", Some(json!({ "name": "A", "fingerprint": {} }))).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        assert_eq!(epoch, Some(crate::team::space_epoch().to_string()));
        let id = made["id"].as_str().unwrap().to_string();
        let path = format!("/profiles/{id}");
        let (_, _, got) = authed("GET", &path, None).await;
        let rev = got["_meta"]["rev"].as_u64().unwrap();

        let (status, _, got) = authed("PATCH", &path, Some(json!({ "name": "B", "rev": rev, "folder": "F" }))).await;
        assert_eq!((status, got["name"].as_str(), got["_meta"]["folder"].as_str()), (StatusCode::OK, Some("B"), Some("F")));
        let (status, _, got) = authed("PATCH", &path, Some(json!({ "name": "C", "rev": rev }))).await;
        assert_eq!((status, got["code"].as_str()), (StatusCode::CONFLICT, Some("stale")), "{got}");

        let (status, _, got) = authed("POST", "/proxies", Some(json!({ "proxy": "203.0.113.8:1080" }))).await;
        assert_eq!(status, StatusCode::OK, "{got}");
        let proxy = format!("/proxies/{}", got["id"].as_str().unwrap());
        assert_eq!(authed("DELETE", &proxy, None).await.0, StatusCode::OK);
        assert_eq!(authed("DELETE", &proxy, None).await.0, StatusCode::NOT_FOUND);

        let (status, _, got) = authed("DELETE", &path, None).await;
        assert_eq!((status, got["trashed"].as_bool()), (StatusCode::OK, Some(true)), "{got}");
        let (status, _, got) = authed("GET", &path, None).await;
        assert_eq!((status, got["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")));
        let (_, _, trash) = authed("GET", "/trash", None).await;
        assert_eq!(trash.as_array().map(Vec::len), Some(1), "{trash}");
        // A write sent under another edition is refused before it reads anything.
        let req = Request::builder()
            .method("POST")
            .uri("/profiles")
            .header(HOST, "127.0.0.1")
            .header(AUTHORIZATION, format!("Bearer {}", mint("api-personal-test", 600).unwrap()))
            .header(EPOCH_HEADER, (crate::team::space_epoch() + 1).to_string())
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "D", "fingerprint": {} }).to_string()))
            .unwrap();
        assert_eq!(router().oneshot(req).await.unwrap().status(), StatusCode::CONFLICT);
        let (_, _, all) = authed("GET", "/profiles", None).await;
        assert_eq!(all, json!([]));
    }

    /// Tags over the API: made, put on a profile by id or by name, read back in
    /// every answer that lists the profile, taken off, and deleted from under it.
    #[tokio::test]
    async fn tags_are_made_given_read_back_and_taken_off() {
        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-tags").with_config();
        let (status, _, made) = authed("POST", "/profiles", Some(json!({ "name": "A", "fingerprint": {} }))).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        let id = made["id"].as_str().unwrap().to_string();

        let (status, _, web) = authed("POST", "/tags", Some(json!({ "name": "web" }))).await;
        assert_eq!((status, web["color"].as_str()), (StatusCode::OK, Some("blue")), "{web}");
        let web_id = web["id"].as_str().unwrap().to_string();
        let (status, _, vip) = authed("POST", "/tags", Some(json!({ "name": "VIP", "color": "Red" }))).await;
        assert_eq!((status, vip["color"].as_str()), (StatusCode::OK, Some("red")), "{vip}");
        let vip_id = vip["id"].as_str().unwrap().to_string();
        // One name, one tag (case aside); a color outside the palette; a tag that is not there.
        assert_eq!(authed("POST", "/tags", Some(json!({ "name": "WEB" }))).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(authed("POST", "/tags", Some(json!({ "name": "x", "color": "#ff0000" }))).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(authed("POST", "/tags", Some(json!({ "id": "t-nope", "name": "x" }))).await.0, StatusCode::NOT_FOUND);
        // A rename keeps the color it had.
        let (_, _, renamed) = authed("POST", "/tags", Some(json!({ "id": web_id, "name": "shop" }))).await;
        assert_eq!((renamed["name"].as_str(), renamed["color"].as_str()), (Some("shop"), Some("blue")), "{renamed}");

        // By id and by name; an unknown one changes nothing.
        let tags = format!("/profiles/{id}/tags");
        let (status, _, got) = authed("PUT", &tags, Some(json!({ "tags": [web_id, "vip", "vip"] }))).await;
        assert_eq!((status, got["tags"].clone()), (StatusCode::OK, json!([web_id, vip_id])), "{got}");
        let (status, _, got) = authed("PUT", &tags, Some(json!({ "tags": ["nope"] }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{got}");
        assert_eq!(authed("PUT", "/profiles/p-nope/tags", Some(json!({ "tags": [] }))).await.0, StatusCode::NOT_FOUND);
        let path = format!("/profiles/{id}");
        assert_eq!(authed("GET", &path, None).await.2["tags"], json!([web_id, vip_id]));
        assert_eq!(authed("GET", "/profiles", None).await.2[0]["tags"], json!([web_id, vip_id]));
        let (_, _, all) = authed("GET", "/tags", None).await;
        assert_eq!(all["by_profile"][id.as_str()], json!([web_id, vip_id]), "{all}");

        // PATCH takes them too, and an unknown one stops the whole edit.
        let (status, _, got) = authed("PATCH", &path, Some(json!({ "name": "B", "tags": ["nope"] }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{got}");
        assert_eq!(authed("GET", &path, None).await.2["name"], json!("A"));
        let (status, _, got) = authed("PATCH", &path, Some(json!({ "tags": ["shop"] }))).await;
        assert_eq!((status, got["tags"].clone()), (StatusCode::OK, json!([web_id])), "{got}");

        // Deleting a tag takes it off; `[]` clears the rest.
        assert_eq!(authed("DELETE", &format!("/tags/{web_id}"), None).await.0, StatusCode::OK);
        assert_eq!(authed("DELETE", &format!("/tags/{web_id}"), None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(authed("GET", &path, None).await.2["tags"], json!([]));
        authed("PUT", &tags, Some(json!({ "tags": ["vip"] }))).await;
        let (_, _, got) = authed("PUT", &tags, Some(json!({ "tags": [] }))).await;
        assert_eq!(got["tags"], json!([]), "{got}");
    }

    /// #145: a template keeps a profile's settings, never its fingerprint; each
    /// profile made from it draws one of its own.
    #[tokio::test]
    async fn a_template_makes_profiles_with_its_settings_and_a_fingerprint_each() {
        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-templates").with_config();
        let lib = json!({
            "id": "win-a", "label": "Win A", "platform": "Windows", "chrome": "157", "gpu": "A", "tag_color": "",
            "payload": { "navigator": { "platform": "Win32", "user_agent": "Mozilla/5.0 (Windows NT 10.0)" }, "screen": { "width": 1920, "height": 1080 } },
        });
        std::fs::write(crate::store::fingerprints_dir().unwrap().join("win-a.json"), lib.to_string()).unwrap();
        let fp = json!({
            "webrtc": "tcp_only", "navigator": { "platform": "Win32", "hardware_concurrency": 12 },
            "noise": { "canvas": { "enabled": true, "seed": 77 } }, "webgl": { "renderer": "Own GPU" },
        });
        let (status, _, src) = authed("POST", "/profiles", Some(json!({ "name": "Src", "notes": "secret", "folder": "Ads", "fingerprint": fp }))).await;
        assert_eq!(status, StatusCode::OK, "{src}");

        let (status, _, tpl) = authed("POST", "/templates", Some(json!({ "name": "Ads base", "profile_id": src["id"], "is_default": true }))).await;
        assert_eq!(status, StatusCode::OK, "{tpl}");
        assert_eq!((tpl["folder"].as_str(), tpl["is_default"].as_bool()), (Some("Ads"), Some(true)));
        assert_eq!(tpl["source"], json!({ "library": null, "os": "Windows" }));
        assert_eq!(tpl["settings"]["webrtc"], "tcp_only");
        assert_eq!(tpl["settings"]["noise"]["canvas"], json!({ "enabled": true, "seed": 0 }));
        for gone in ["name", "notes", "webgl"] {
            assert!(tpl["settings"].get(gone).is_none(), "{gone} kept: {tpl}");
        }
        let (status, _, taken) = authed("POST", "/templates", Some(json!({ "name": "ADS base" }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{taken}");

        let path = format!("/templates/{}/profiles", tpl["id"].as_str().unwrap());
        let (status, _, one) = authed("POST", &path, None).await;
        assert_eq!(status, StatusCode::OK, "{one}");
        let (_, _, two) = authed("POST", &path, Some(json!({ "name": "Mine", "folder": "" }))).await;
        assert_eq!((one["name"].as_str(), one["folder"].as_str(), one["fingerprint_id"].as_str()), (Some("Ads base 1"), Some("Ads"), Some("win-a")));
        assert_eq!((two["name"].as_str(), two["folder"].as_str()), (Some("Mine"), Some("")));
        let read = |id: &Value| format!("/profiles/{}", id.as_str().unwrap());
        let (_, _, a) = authed("GET", &read(&one["id"]), None).await;
        let (_, _, b) = authed("GET", &read(&two["id"]), None).await;
        assert_eq!((a["webrtc"].as_str(), a["notes"].as_str()), (Some("tcp_only"), Some("")));
        assert!(a.get("webgl").is_none(), "the source profile's own GPU stays its own");
        assert_eq!(a["_meta"]["gpu_preset_id"], "win-a");
        let seed = |p: &Value| p["noise"]["canvas"]["seed"].as_u64().unwrap();
        assert!(a["noise"]["canvas"]["enabled"].as_bool().unwrap());
        assert!(seed(&a) != 0 && seed(&a) != 77 && seed(&a) != seed(&b), "{} {}", seed(&a), seed(&b));

        let tpl_path = format!("/templates/{}", tpl["id"].as_str().unwrap());
        assert_eq!(authed("DELETE", &tpl_path, None).await.0, StatusCode::OK);
        assert_eq!(authed("DELETE", &tpl_path, None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(authed("POST", &path, None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(authed("GET", "/templates", None).await.2, json!([]));
    }

    /// The local API in a team's space, against a real team server in-process.
    mod in_a_team {
        use super::*;
        use crate::space::client::{Method, TeamClient};
        use crate::space::{Door, Ticket};
        use crate::team::{self, Space};
        use base64::Engine as _;
        use shardbrowser_team_server::{Action, Grant, Scope, TestServer};

        fn allow(scope: Scope, action: Action) -> Grant {
            Grant { scope, action, allow: true }
        }

        fn folder(name: &str) -> Scope {
            Scope::Folder { name: name.into() }
        }

        fn b64(v: Value) -> String {
            base64::engine::general_purpose::STANDARD.encode(v.to_string())
        }

        /// A team server, its admin, and a member joined from here and in its space.
        struct Team {
            // Stopped before its data goes with the root.
            srv: TestServer,
            _root: crate::store::TestRoot,
            team_id: String,
            member_id: String,
            token: String,
            // Switching waits on launches and data moves, which other tests make.
            _serial: std::sync::MutexGuard<'static, ()>,
        }

        impl Team {
            async fn new(grants: &[Grant]) -> Team {
                let serial = crate::migrate::serial();
                let root = crate::store::test_root("api-team").with_config();
                let srv = TestServer::start(root.path.join("server")).await.unwrap();
                let member = srv.add_member("Vera", grants).unwrap();
                set_secret("api-team-test");
                let token = mint("api-team-test", 600).unwrap();
                Team {
                    team_id: srv.server.team_id().to_string(),
                    member_id: member.id.clone(),
                    token,
                    srv,
                    _root: root,
                    _serial: serial,
                }
                .joined(&member.token)
                .await
            }

            /// The same, joined with the admin's token: every right, and the folders.
            async fn as_admin() -> Team {
                let serial = crate::migrate::serial();
                let root = crate::store::test_root("api-team-admin").with_config();
                let srv = TestServer::start(root.path.join("server")).await.unwrap();
                set_secret("api-team-test");
                let token = mint("api-team-test", 600).unwrap();
                let admin = srv.admin_token.clone();
                Team { team_id: srv.server.team_id().to_string(), member_id: String::new(), token, srv, _root: root, _serial: serial }
                    .joined(&admin)
                    .await
            }

            async fn joined(self, member_token: &str) -> Team {
                team::join(&self.srv.url, member_token).await.unwrap();
                self
            }

            /// Into the team, its lists read afresh.
            async fn enter(&self) {
                crate::space::cache::keep_only(None);
                crate::space::switch(Space::Team { team_id: self.team_id.clone() }).await.unwrap();
            }

            fn admin(&self) -> TeamClient {
                TeamClient::new(&self.srv.url, &self.srv.admin_token, "admin-device").unwrap()
            }

            async fn admin_call(&self, method: Method, path: &str, body: Option<Value>) -> Value {
                let (_, bytes) = self.admin().call(method, path, body.as_ref()).await.unwrap();
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            }

            async fn folder(&self, name: &str) {
                self.admin_call(Method::POST, "/admin/folders", Some(json!({ "name": name }))).await;
            }

            async fn profile(&self, id: &str, folder: &str, name: &str, settings: Value) {
                let body = json!({
                    "name": name, "folder": folder, "data": b64(settings),
                    "card": { "notes": "notes-secret-9", "tags": ["tag-secret-2"] },
                });
                self.admin_call(Method::PUT, &format!("/profiles/{id}"), Some(body)).await;
            }

            /// The profile as the admin reads it.
            async fn on_server(&self, id: &str) -> Value {
                self.admin_call(Method::GET, &format!("/profiles/{id}"), None).await
            }

            async fn set_grants(&self, grants: &[Grant]) {
                let path = format!("/admin/members/{}/grants", self.member_id);
                self.admin_call(Method::PUT, &path, Some(json!({ "grants": grants }))).await;
                // As the live channel would: the new permission, taken now.
                let issued = TeamClient::for_team(&self.team_id).unwrap().permission().await.unwrap();
                crate::space::perm::accept(&self.team_id, &issued.permission).unwrap();
            }

            /// Everything the team holds, as its admin sees it.
            async fn everything(&self) -> Value {
                let mut all = json!({
                    "profiles": self.admin_call(Method::GET, "/profiles", None).await,
                    "proxies": self.admin_call(Method::GET, "/proxies", None).await,
                    "folders": self.admin_call(Method::GET, "/folders", None).await,
                    "trash": self.admin_call(Method::GET, "/trash", None).await,
                });
                for kind in ["bookmark", "extension", "automation", "tag"] {
                    all[kind] = self.admin_call(Method::GET, &format!("/items/{kind}"), None).await;
                }
                all
            }

            async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
                let (status, _, body) = self.call_with(method, path, body, None).await;
                (status, body)
            }

            /// One request through the whole router; `epoch` is sent as X-Space-Epoch.
            async fn call_with(
                &self,
                method: &str,
                path: &str,
                body: Option<Value>,
                epoch: Option<u64>,
            ) -> (StatusCode, Option<u64>, Value) {
                let mut req = Request::builder()
                    .method(method)
                    .uri(path)
                    .header(HOST, "127.0.0.1")
                    .header(AUTHORIZATION, format!("Bearer {}", self.token));
                if let Some(e) = epoch {
                    req = req.header(EPOCH_HEADER, e.to_string());
                }
                let req = match body {
                    Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
                    None => req.body(Body::empty()),
                }
                .unwrap();
                let res = router().oneshot(req).await.unwrap();
                let status = res.status();
                let epoch = res.headers().get(EPOCH_HEADER).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
                let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
                let body = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
                (status, epoch, body)
            }
        }

        /// A profile of this machine's own, from the personal space.
        fn mine(id: &str) -> std::path::PathBuf {
            let path = crate::store::profiles_dir().unwrap().join(format!("{id}.json"));
            std::fs::write(&path, json!({ "_meta": { "id": id }, "name": "Mine" }).to_string()).unwrap();
            path
        }

        /// An id for each kind of thing a route names, and a body a caller would send.
        fn request_for(door: &str) -> (String, String, Option<Value>) {
            let (method, path) = door.split_once(' ').unwrap();
            let id = if path.starts_with("/proxies") {
                "team-x-1"
            } else if path.starts_with("/extensions") {
                "team-e-1"
            } else if path.starts_with("/bookmarks") {
                "team-b-1"
            } else if path.starts_with("/automation/projects") {
                "team-a-1"
            } else if path.starts_with("/automation/modules") {
                "m-1"
            } else {
                "team-p-1"
            };
            let uri = path.replace(":id", id).replace(":folder", "Folder-secret-31").replace(":platform", "windows");
            let body = match door {
                "POST /profiles" | "POST /folders/:folder/profiles" => Some(json!({ "name": "x", "fingerprint": {} })),
                "POST /profiles/temporary" | "POST /profiles/:id/start" | "POST /automation/import" => Some(json!({})),
                "PATCH /profiles/:id" => Some(json!({ "name": "y" })),
                "POST /profiles/:id/cookies" => Some(json!({ "cookies": [] })),
                "POST /profiles/:id/input/move" => Some(json!({ "x": 10.0, "y": 10.0 })),
                "POST /profiles/:id/input/click" => Some(json!({ "x": 10.0, "y": 10.0 })),
                "POST /profiles/:id/input/drag" => Some(json!({ "from_x": 1.0, "from_y": 2.0, "to_x": 3.0, "to_y": 4.0 })),
                "POST /profiles/:id/input/type" => Some(json!({ "text": "x" })),
                "POST /profiles/:id/input/key" => Some(json!({ "key": "Enter" })),
                "POST /profiles/:id/input/scroll" => Some(json!({ "x": 1.0, "y": 2.0, "dx": 0.0, "dy": 120.0 })),
                "POST /profiles/:id/bus/rpc" => Some(json!({ "method": "page.info" })),
                "PATCH /folders/:folder" => Some(json!({ "name": "Renamed" })),
                "POST /proxies" => Some(json!({ "proxy": "203.0.113.9:1080" })),
                "POST /extensions" => Some(json!({ "path": "/nonexistent/ext.zip" })),
                "POST /bookmarks" => Some(json!({ "url": "https://x.example" })),
                "POST /automation/projects" | "PUT /automation/projects/:id" => Some(json!({ "name": "p" })),
                "POST /automation/modules" => Some(json!({ "path": "/nonexistent/m.wasm" })),
                _ => None,
            };
            (method.to_string(), uri, body)
        }

        #[tokio::test]
        async fn a_member_with_no_grants_gets_nothing() {
            let t = Team::new(&[]).await;
            t.folder("Folder-secret-31").await;
            let settings = json!({ "navigator": { "user_agent": "UA-secret-55" } });
            t.profile("team-p-1", "Folder-secret-31", "name-secret-7", settings).await;
            let proxy = json!({ "name": "proxy-secret-4", "kind": "socks5", "data": b64(json!({ "host": "203.0.113.77", "port": 1080 })) });
            t.admin_call(Method::PUT, "/proxies/team-x-1", Some(proxy)).await;
            for (kind, id, name, data) in [
                ("bookmark", "team-b-1", "mark", json!({ "url": "https://mark-secret-6.example" })),
                ("extension", "team-e-1", "ext-secret-8", json!({ "version": "1" })),
                ("automation", "team-a-1", "project-secret-3", json!({})),
                ("tag", "team-t-1", "tag-name-secret-1", json!({ "color": "red" })),
            ] {
                let body = json!({ "name": name, "data": b64(data) });
                t.admin_call(Method::PUT, &format!("/items/{kind}/{id}"), Some(body)).await;
            }
            let own = mine("mine-1");
            t.enter().await;
            let before = t.everything().await;
            let secrets = [
                "Folder-secret-31", "name-secret-7", "UA-secret-55", "notes-secret-9", "tag-secret-2",
                "proxy-secret-4", "203.0.113.77", "mark-secret-6", "ext-secret-8", "project-secret-3",
                "tag-name-secret-1", "Mine",
            ];

            let doors = crate::space::doors::routes(include_str!("api.rs"));
            assert!(doors.len() > 40, "{doors:?}");
            for door in &doors {
                let (method, uri, body) = request_for(door);
                let (status, got) = t.call(&method, &uri, body).await;
                let text = got.to_string();
                eprintln!("{door}: {status} {text}");
                assert_ne!(status, StatusCode::UNAUTHORIZED, "{door}");
                for s in secrets {
                    assert!(!text.contains(s), "{door} told {s}: {status} {text}");
                }
                if crate::space::doors::is_open(door) {
                    continue;
                }
                // A list answers `[]`; the tag state answers as its two halves, both empty.
                let halves_empty = got.as_object().is_some_and(|o| {
                    !o.is_empty()
                        && o.values().all(|v| v.as_array().is_some_and(Vec::is_empty) || v.as_object().is_some_and(|m| m.is_empty()))
                });
                let empty = got == json!([]) || got.is_null() || halves_empty;
                assert!(!status.is_success() || empty, "{door} answered {status}: {text}");
                assert!(!status.is_server_error() || status == StatusCode::NOT_IMPLEMENTED, "{door}: {status} {text}");
            }

            // What is there is invisible; what would be made is refused, with what it needs.
            let (status, got) = t.call("GET", "/profiles/team-p-1", None).await;
            assert_eq!((status, got["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")));
            let (status, got) = t.call("DELETE", "/proxies/team-x-1", None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{got}");
            let (status, got) = t.call("POST", "/profiles", Some(json!({ "name": "x", "fingerprint": {} }))).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!((got["code"].as_str(), got["need"].as_str(), got["on"].as_str()), (Some("forbidden"), Some("create"), Some("folder")));
            let (status, got) = t.call("POST", "/proxies", Some(json!({ "proxy": "203.0.113.9:1080" }))).await;
            assert_eq!((status, got["need"].as_str(), got["on"].as_str()), (StatusCode::FORBIDDEN, Some("create"), Some("team")));
            let (status, got) = t.call("PATCH", "/folders/Folder-secret-31", Some(json!({ "name": "R" }))).await;
            assert_eq!((status, got["need"].as_str()), (StatusCode::FORBIDDEN, Some("admin")));
            // The personal space's own profile is another space's: not there either.
            let (status, _) = t.call("GET", "/profiles/mine-1", None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            let (status, _) = t.call("DELETE", "/profiles/mine-1", None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert!(own.is_file());

            assert_eq!(t.everything().await, before, "a refused write reached the team");
            drop(t.srv);
        }

        #[tokio::test]
        async fn a_write_from_an_old_revision_is_stale_and_one_under_a_lease_is_leased() {
            let t = Team::new(&[allow(folder("Ads"), Action::See), allow(folder("Ads"), Action::Edit)]).await;
            t.folder("Ads").await;
            t.profile("p-1", "Ads", "First", json!({ "navigator": { "user_agent": "UA" } })).await;
            t.enter().await;
            let (status, got) = t.call("GET", "/profiles/p-1", None).await;
            assert_eq!(status, StatusCode::OK, "{got}");
            let read_at = got["_meta"]["rev"].as_u64().unwrap();

            // Saved by someone else meanwhile.
            t.profile("p-1", "Ads", "Theirs", json!({ "navigator": { "user_agent": "UA" } })).await;
            let (status, got) = t.call("PATCH", "/profiles/p-1", Some(json!({ "name": "Mine", "rev": read_at }))).await;
            assert_eq!(status, StatusCode::CONFLICT, "{got}");
            assert_eq!(got["code"], "stale");
            assert_eq!(got["current_revision"].as_u64(), Some(read_at + 1));
            assert_eq!(t.on_server("p-1").await["name"], "Theirs");

            // The editor's save reads as its conflict.
            let tk = Ticket::now();
            let mut old = crate::space::profile::fetch_for_edit(&tk, "p-1").await.unwrap();
            old.config.insert("name".into(), json!("From the editor"));
            let opts = crate::space::profile::SaveOpts { sent_rev: Some(read_at), ..Default::default() };
            let e = crate::space::profile::save(Door("profile_save"), &tk, old, opts).await.unwrap_err();
            assert!(e.to_string().contains("changed after you opened it"), "{e}");

            // From what is there now, it goes through.
            let (status, got) = t.call("PATCH", "/profiles/p-1", Some(json!({ "name": "Mine" }))).await;
            assert_eq!(status, StatusCode::OK, "{got}");
            assert_eq!(t.on_server("p-1").await["name"], "Mine");
            let listed = crate::space::profile::list_all().unwrap();
            assert_eq!(listed[0].name, "Mine", "held here at once");

            // Open on another device: refused, with where.
            t.admin().call(Method::POST, "/profiles/p-1/lease", None).await.unwrap();
            let (status, got) = t.call("PATCH", "/profiles/p-1", Some(json!({ "name": "Again" }))).await;
            assert_eq!((status, got["code"].as_str()), (StatusCode::CONFLICT, Some("leased")), "{got}");
            assert_eq!(got["device_name"].as_str(), Some(team::device_name().as_str()));
            assert_eq!(t.on_server("p-1").await["name"], "Mine");
            drop(t.srv);
        }

        #[tokio::test]
        async fn moving_a_profile_needs_create_where_it_lands() {
            let ads = [allow(folder("Ads"), Action::See), allow(folder("Ads"), Action::Edit)];
            let t = Team::new(&[ads[0].clone(), ads[1].clone(), allow(folder("Shops"), Action::See)]).await;
            for f in ["Ads", "Shops"] {
                t.folder(f).await;
            }
            t.profile("p-1", "Ads", "First", json!({})).await;
            t.enter().await;

            let (status, got) = t.call("PATCH", "/profiles/p-1", Some(json!({ "folder": "Shops" }))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{got}");
            assert_eq!((got["code"].as_str(), got["need"].as_str(), got["on"].as_str()), (Some("forbidden"), Some("create"), Some("folder")));
            let moved = crate::space::profile::set_folder(Door("profile_set_folder"), &Ticket::now(), "p-1", "Shops").await;
            let refused = crate::space::error::find(moved.as_ref().unwrap_err()).cloned();
            assert!(matches!(refused, Some(CmdError::Forbidden(n)) if n.right == "create"), "{moved:?}");
            let there = t.on_server("p-1").await;
            assert_eq!((there["folder"].as_str(), there["revision"].as_u64()), (Some("Ads"), Some(1)));

            // Create there, but more rights than here: the server refuses the move.
            let mut wider = ads.to_vec();
            wider.extend([Action::See, Action::Create, Action::Delete].map(|a| allow(folder("Shops"), a)));
            t.set_grants(&wider).await;
            let (status, got) = t.call("PATCH", "/profiles/p-1", Some(json!({ "folder": "Shops" }))).await;
            assert_eq!((status, got["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{got}");
            assert_eq!(t.on_server("p-1").await["folder"], "Ads");

            // Create there and the same rights: it moves.
            let mut same = ads.to_vec();
            same.extend([Action::See, Action::Edit, Action::Create].map(|a| allow(folder("Shops"), a)));
            t.set_grants(&same).await;
            let (status, got) = t.call("PATCH", "/profiles/p-1", Some(json!({ "folder": "Shops" }))).await;
            assert_eq!(status, StatusCode::OK, "{got}");
            assert_eq!(t.on_server("p-1").await["folder"], "Shops");
            drop(t.srv);
        }

        #[tokio::test]
        async fn a_member_with_the_rights_writes_each_kind_of_change_to_the_team() {
            let all = [Action::See, Action::Start, Action::Edit, Action::Create, Action::Delete];
            let t = Team::new(&all.map(|a| allow(Scope::Team, a))).await;
            t.folder("Ads").await;
            t.enter().await;
            let tk = Ticket::now();

            // A proxy, then a profile bound to it.
            let entry = crate::space::proxy::parse_single("203.0.113.5:1080:user:pass").unwrap();
            let x = crate::space::proxy::upsert(Door("proxy_save"), &tk, entry).await.unwrap();
            let theirs = t.admin_call(Method::GET, &format!("/proxies/{}", x.id), None).await;
            assert_eq!(theirs["name"], "203.0.113.5:1080");
            assert_eq!(crate::space::proxy::get(&x.id).unwrap().unwrap().password, "pass");
            let body = json!({ "name": "Shop", "folder": "Ads", "proxy_id": x.id, "notes": "n1", "fingerprint": { "noise": { "canvas": { "seed": 0 } } } });
            let (status, made) = t.call("POST", "/profiles", Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{made}");
            let id = made["id"].as_str().unwrap().to_string();
            let there = t.on_server(&id).await;
            assert_eq!((there["folder"].as_str(), there["card"]["proxy_id"].as_str()), (Some("Ads"), Some(x.id.as_str())));
            assert_eq!(there["card"]["notes"], "n1");
            let settings: Value = serde_json::from_slice(
                &base64::engine::general_purpose::STANDARD.decode(there["data"].as_str().unwrap()).unwrap(),
            )
            .unwrap();
            assert_ne!(settings["noise"]["canvas"]["seed"], 0, "seeded by its id");
            assert!(settings["_meta"].get("pinned").is_none_or(|p| p == false));

            // Unbound, tagged, moved out of its folder: each from the revision there.
            crate::space::profile::bind_proxy(Door("profile_bind_proxy"), &tk, &id, None).await.unwrap();
            let tags = [(id.clone(), vec!["vip".to_string()])].into_iter().collect();
            crate::space::tags::assign(Door("tag_assign"), &tk, tags).await.unwrap();
            crate::space::profile::set_folder(Door("profile_set_folder"), &tk, &id, "").await.unwrap();
            let there = t.on_server(&id).await;
            assert_eq!(there["card"]["proxy_id"], Value::Null);
            assert_eq!(there["card"]["tags"], json!(["vip"]));
            assert_eq!((there["folder"].as_str(), there["revision"].as_u64()), (Some(""), Some(4)));

            // A copy beside it, then the original to the team's trash.
            let copy = crate::space::profile::clone_profile(Door("profile_clone"), &tk, &id).await.unwrap();
            assert_eq!(t.on_server(&copy.id).await["name"], "Shop (copy)");
            let (status, got) = t.call("DELETE", &format!("/profiles/{id}"), None).await;
            assert_eq!(status, StatusCode::OK, "{got}");
            crate::space::proxy::delete(Door("proxy_delete"), &tk, &x.id).await.unwrap();
            let trash = t.admin_call(Method::GET, "/trash", None).await;
            let trashed: Vec<&str> = trash.as_array().unwrap().iter().filter_map(|r| r["id"].as_str()).collect();
            assert!(trashed.contains(&id.as_str()) && trashed.contains(&x.id.as_str()), "{trash}");
            let listed: Vec<String> = crate::space::profile::list_all().unwrap().into_iter().map(|m| m.id).collect();
            assert_eq!(listed, std::slice::from_ref(&copy.id));

            // Not an admin: the folders are not this member's to change.
            let renamed = crate::space::profile::rename_folder(Door("folder_rename"), &tk, "Ads", "Shops").await;
            assert!(crate::space::error::find(&renamed.unwrap_err()).is_some_and(|c| c.code() == "forbidden"));
            drop(t.srv);
        }

        #[tokio::test]
        async fn the_admin_renames_and_deletes_a_team_folder_its_profiles_along() {
            let t = Team::as_admin().await;
            t.folder("Ads").await;
            for id in ["p-1", "p-2"] {
                t.profile(id, "Ads", id, json!({})).await;
            }
            t.enter().await;
            let (status, got) = t.call("PATCH", "/folders/Ads", Some(json!({ "name": "Shops" }))).await;
            assert_eq!((status, got["profiles"].as_u64()), (StatusCode::OK, Some(2)), "{got}");
            assert_eq!(t.on_server("p-1").await["folder"], "Shops");

            let (status, got) = t.call("DELETE", "/folders/Shops?delete_profiles=true", None).await;
            assert_eq!((status, got["profiles"].as_u64()), (StatusCode::OK, Some(2)), "{got}");
            let trash = t.admin_call(Method::GET, "/trash", None).await;
            assert_eq!(trash.as_array().unwrap().len(), 2, "{trash}");
            assert!(crate::space::profile::list_all().unwrap().is_empty());

            // An empty folder goes at once; the admin keeps and colours one.
            let tk = Ticket::now();
            crate::space::folders::add(Door("folder_add"), &tk, "Empty").await.unwrap();
            let look = crate::space::folders::FolderMeta { color: Some("red".into()), icon: "cart".into() };
            crate::space::folders::set_meta(Door("folder_meta_set"), &tk, "Empty", look).await.unwrap();
            let folders = t.admin_call(Method::GET, "/folders", None).await;
            assert!(folders.as_array().unwrap().iter().any(|f| f["name"] == "Empty" && f["color"] == "red"), "{folders}");
            let (status, got) = t.call("DELETE", "/folders/Empty", None).await;
            assert_eq!(status, StatusCode::OK, "{got}");
            let folders = t.admin_call(Method::GET, "/folders", None).await;
            assert!(!folders.as_array().unwrap().iter().any(|f| f["name"] == "Empty"), "{folders}");
            drop(t.srv);
        }

        #[tokio::test]
        async fn a_save_racing_a_space_switch_is_refused_as_space_changed() {
            let t = Team::new(&[allow(folder("Ads"), Action::See), allow(folder("Ads"), Action::Edit)]).await;
            t.folder("Ads").await;
            t.profile("p-1", "Ads", "First", json!({})).await;
            t.enter().await;

            // The save reaches its last look; the launcher moves to the personal space then.
            let tk = Ticket::now();
            let mut stored = crate::space::profile::fetch_for_edit(&tk, "p-1").await.unwrap();
            stored.config.insert("name".into(), json!("Late"));
            crate::space::hold::arm();
            let save = tokio::spawn(async move {
                crate::space::profile::save(Door("profile_save"), &tk, stored, Default::default()).await
            });
            crate::space::hold::wait_reached().await;
            crate::space::switch(Space::Personal).await.unwrap();
            crate::space::hold::release();
            let e = save.await.unwrap().unwrap_err();
            assert_eq!(crate::space::error::find(&e), Some(&CmdError::SpaceChanged), "{e}");
            assert_eq!(t.on_server("p-1").await["revision"], 1);
            assert!(crate::space::profile::list_all().unwrap().is_empty(), "nothing landed here either");
            assert!(crate::space::window_ticket(None).is_ok(), "personal takes the window's writes as they come");

            // A write the interface asked before a switch is refused at its door.
            let asked_at = crate::team::space_epoch();
            t.enter().await;
            assert_eq!(crate::space::ticket(Some(asked_at)), Err(CmdError::SpaceChanged));
            // In a team the window has to name its edition, or nothing is written.
            assert_eq!(crate::space::window_ticket(None).unwrap_err().code(), "space_unknown");
            assert!(crate::space::window_ticket(Some(crate::team::space_epoch())).is_ok());

            // The API: a write sent with the edition it read under.
            let (status, read_at, _) = t.call_with("GET", "/profiles", None, None).await;
            assert_eq!(status, StatusCode::OK);
            crate::space::switch(Space::Personal).await.unwrap();
            t.enter().await;
            let late = Some(json!({ "name": "Late" }));
            let (status, _, got) = t.call_with("PATCH", "/profiles/p-1", late.clone(), read_at).await;
            assert_eq!((status, got["code"].as_str()), (StatusCode::CONFLICT, Some("space_changed")), "{got}");
            assert_eq!(t.on_server("p-1").await["revision"], 1);
            let now = Some(crate::team::space_epoch());
            let (status, _, got) = t.call_with("PATCH", "/profiles/p-1", late, now).await;
            assert_eq!(status, StatusCode::OK, "{got}");
            assert_eq!(t.on_server("p-1").await["name"], "Late");
            drop(t.srv);
        }

        /// The window's profile delete names its space like every other write.
        #[tokio::test]
        async fn a_profile_delete_from_the_window_without_its_epoch_writes_nothing() {
            let t = Team::new(&[allow(folder("Ads"), Action::See), allow(folder("Ads"), Action::Delete)]).await;
            t.folder("Ads").await;
            t.profile("p-1", "Ads", "First", json!({})).await;
            t.enter().await;
            let listed = |all: Value| all.as_array().unwrap().iter().any(|p| p["id"] == "p-1");

            assert_eq!(crate::profile_delete("p-1".into(), None).await, Err(crate::space::NO_EPOCH.to_string()));
            let stale = Some(crate::team::space_epoch() - 1);
            let refused = crate::profile_delete("p-1".into(), stale).await;
            assert_eq!(refused, Err(crate::space::error::SPACE_CHANGED.to_string()));
            assert!(listed(t.admin_call(Method::GET, "/profiles", None).await), "nothing was deleted");

            crate::profile_delete("p-1".into(), Some(crate::team::space_epoch())).await.unwrap();
            assert!(!listed(t.admin_call(Method::GET, "/profiles", None).await));
            drop(t.srv);
        }

        /// Zero-CDP control plane (`GET /control`, `POST /bus/rpc`, `POST /input/*`,
        /// and Tauri `bus_rpc_call`/`get_control_capabilities`) enforces Team `Cookies`
        /// RBAC and never exposes hidden or `Cookies`-denied profiles.
        #[tokio::test]
        async fn zero_cdp_control_plane_enforces_team_cookies_rbac_and_isolation() {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

            let start_only = [allow(folder("Ads"), Action::See), allow(folder("Ads"), Action::Start)];
            let t = Team::new(&start_only).await;
            t.folder("Ads").await;
            t.folder("Secret").await;
            let pid = format!("team-zcdp-{}", uuid::Uuid::new_v4().simple());
            let hidden_pid = format!("team-hidden-{}", uuid::Uuid::new_v4().simple());
            t.profile(&pid, "Ads", "VisibleZeroCdp", json!({})).await;
            t.profile(&hidden_pid, "Secret", "HiddenZeroCdp", json!({})).await;
            t.enter().await;

            // Connect both profiles to Control Bus v2 (Zero-CDP: no CDP socket attached).
            let bus = crate::bus().await.unwrap();
            let s_vis = tokio::net::TcpStream::connect(("127.0.0.1", bus.port)).await.unwrap();
            let (r_vis, mut w_vis) = s_vis.into_split();
            let mut r_vis = BufReader::new(r_vis);
            let hello_vis = json!({
                "hello": "default",
                "token": bus.token,
                "profile": pid,
                "protocol_version": 2,
                "capabilities": ["rpc-v2"],
            });
            w_vis.write_all(format!("{hello_vis}\n").as_bytes()).await.unwrap();

            let s_hid = tokio::net::TcpStream::connect(("127.0.0.1", bus.port)).await.unwrap();
            let (_r_hid, mut w_hid) = s_hid.into_split();
            let hello_hid = json!({
                "hello": "default",
                "token": bus.token,
                "profile": hidden_pid,
                "protocol_version": 2,
                "capabilities": ["rpc-v2"],
            });
            w_hid.write_all(format!("{hello_hid}\n").as_bytes()).await.unwrap();

            for _ in 0..50 {
                if bus.supports_rpc(&pid) && bus.supports_rpc(&hidden_pid) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(bus.supports_rpc(&pid));
            assert!(bus.supports_rpc(&hidden_pid));

            // 1. Hidden profile (no `See`) is invisible (404) even when connected to Bus v2.
            let (st, _) = t.call("GET", &format!("/profiles/{hidden_pid}/control"), None).await;
            assert_eq!(st, StatusCode::NOT_FOUND);
            let (st, _) = t
                .call("POST", &format!("/profiles/{hidden_pid}/bus/rpc"), Some(json!({ "method": "page.info" })))
                .await;
            assert_eq!(st, StatusCode::NOT_FOUND);
            let (st, _) = t
                .call("POST", &format!("/profiles/{hidden_pid}/input/move"), Some(json!({ "x": 10.0, "y": 20.0 })))
                .await;
            assert_eq!(st, StatusCode::NOT_FOUND);

            // 2. Start-only member (no `Cookies`): Bus v2 RPC and all 6 OS input routes return 403 Forbidden.
            let (st, got) = t
                .call("POST", &format!("/profiles/{pid}/bus/rpc"), Some(json!({ "method": "page.cookies" })))
                .await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{got}");
            assert_eq!((got["code"].as_str(), got["need"].as_str(), got["on"].as_str()), (Some("forbidden"), Some("cookies"), Some("profile")));

            for (action, payload) in [
                ("move", json!({ "x": 10.0, "y": 20.0 })),
                ("click", json!({ "x": 10.0, "y": 20.0 })),
                ("drag", json!({ "from_x": 1.0, "from_y": 2.0, "to_x": 3.0, "to_y": 4.0 })),
                ("type", json!({ "text": "secret" })),
                ("key", json!({ "key": "Enter" })),
                ("scroll", json!({ "x": 10.0, "y": 20.0, "dx": 0.0, "dy": 120.0 })),
            ] {
                let (st, got) = t.call("POST", &format!("/profiles/{pid}/input/{action}"), Some(payload)).await;
                assert_eq!(st, StatusCode::FORBIDDEN, "action={action} got={got}");
                assert_eq!((got["code"].as_str(), got["need"].as_str()), (Some("forbidden"), Some("cookies")));
            }

            let ipc_err = crate::bus_rpc_call(pid.clone(), "page.cookies".into(), None, None, Some(2000))
                .await
                .unwrap_err();
            assert!(ipc_err.to_ascii_lowercase().contains("cookie"), "expected cookies refusal, got: {ipc_err}");

            // GET /control and Tauri get_control_capabilities suppress bus/cdp/os_input recommendation without Cookies.
            let (st, ctrl) = t.call("GET", &format!("/profiles/{pid}/control"), None).await;
            assert_eq!(st, StatusCode::OK, "{ctrl}");
            assert_eq!(ctrl["bus_connected"], json!(false));
            assert_eq!(ctrl["bus_rpc_v2"], json!(false));
            assert_eq!(ctrl["cdp_enabled"], json!(false));
            assert_eq!(ctrl["cdp_ws_url"], json!(null));
            assert_eq!(ctrl["recommended_mode"], json!("motion_cdp"));

            let ipc_caps = crate::get_control_capabilities(pid.clone()).unwrap();
            assert!(!ipc_caps.bus_connected);
            assert!(!ipc_caps.bus_rpc_v2);
            assert!(!ipc_caps.cdp_enabled);
            assert_eq!(ipc_caps.recommended_mode, "motion_cdp");

            // 3. Grant `Cookies`: Zero-CDP Bus v2 RPC and capabilities succeed without CDP!
            t.set_grants(&[
                allow(folder("Ads"), Action::See),
                allow(folder("Ads"), Action::Start),
                allow(folder("Ads"), Action::Cookies),
            ])
            .await;

            let (st, ctrl_ok) = t.call("GET", &format!("/profiles/{pid}/control"), None).await;
            assert_eq!(st, StatusCode::OK, "{ctrl_ok}");
            assert_eq!(ctrl_ok["bus_connected"], json!(true));
            assert_eq!(ctrl_ok["bus_rpc_v2"], json!(true));
            assert_eq!(ctrl_ok["cdp_enabled"], json!(false));

            // Live loopback Bus v2 RPC over HTTP succeeds in Zero-CDP mode.
            let rpc_uri = format!("/profiles/{pid}/bus/rpc");
            let rpc_fut = t.call("POST", &rpc_uri, Some(json!({ "method": "page.info", "timeout_ms": 5000 })));
            let responder = async {
                let mut line = String::new();
                r_vis.read_line(&mut line).await.unwrap();
                let wire: Value = serde_json::from_str(line.trim()).unwrap();
                let reply = json!({ "id": wire["id"], "ok": true, "result": { "url": "https://example.test/" } });
                w_vis.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            };
            let ((st, rpc_ok), ()) = tokio::join!(rpc_fut, responder);
            assert_eq!(st, StatusCode::OK, "{rpc_ok}");
            assert_eq!(rpc_ok["ok"], json!(true));
            assert_eq!(rpc_ok["result"]["url"], json!("https://example.test/"));

            // Live loopback Bus v2 RPC via Tauri command also succeeds.
            let ipc_fut = crate::bus_rpc_call(pid.clone(), "page.info".into(), None, None, Some(5000));
            let responder2 = async {
                let mut line = String::new();
                r_vis.read_line(&mut line).await.unwrap();
                let wire: Value = serde_json::from_str(line.trim()).unwrap();
                let reply = json!({ "id": wire["id"], "ok": true, "result": { "title": "OK" } });
                w_vis.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            };
            let (ipc_res, ()) = tokio::join!(ipc_fut, responder2);
            assert_eq!(ipc_res.unwrap()["title"], json!("OK"));

            // Input route passes RBAC (reaches 409 PROFILE_NOT_RUNNING or 501, not 403).
            let (st, got) = t
                .call("POST", &format!("/profiles/{pid}/input/move"), Some(json!({ "x": 10.0, "y": 20.0 })))
                .await;
            let expected = if crate::os_input::is_available() {
                StatusCode::CONFLICT
            } else {
                StatusCode::NOT_IMPLEMENTED
            };
            assert_eq!(st, expected, "{got}");

            drop(w_vis);
            drop(w_hid);
            drop(r_vis);
            drop(t.srv);
        }
    }

    #[test]
    fn select_compat_tier_walks_all_five_tiers() {
        let mk = |compatible, subgroup_mismatch, vendor_mismatch, arch_exact| crate::gpu_caps::Compat {
            compatible,
            subgroup_mismatch,
            vendor_mismatch,
            arch_exact,
            ..Default::default()
        };
        let all = vec![
            ("t0-a", mk(true, false, false, true)),
            ("t0-b", mk(true, false, false, true)),
            ("t1-a", mk(true, false, false, false)),
            ("t1-b", mk(true, false, false, false)),
            ("t2", mk(true, false, true, true)),
            ("t3", mk(true, true, true, false)),
            ("t4", mk(false, true, true, false)),
        ];
        assert_eq!(select_compat_tier(&all), vec![&"t0-a", &"t0-b"]);
        assert_eq!(select_compat_tier(&all[2..]), vec![&"t1-a", &"t1-b"]);
        assert_eq!(select_compat_tier(&all[4..]), vec![&"t2"]);
        assert_eq!(select_compat_tier(&all[5..]), vec![&"t3"]);
        assert_eq!(select_compat_tier(&all[6..]), vec![&"t4"]);
    }

    #[test]
    fn filter_fingerprint_candidates_prefers_host_gpu_on_host_os_and_skips_cross_os() {
        let entry = |id: &str, platform: &str, payload: Value| crate::fingerprints::LibraryEntry {
            id: id.into(),
            label: id.into(),
            platform: platform.into(),
            chrome: "159".into(),
            gpu: String::new(),
            tag_color: String::new(),
            builtin: true,
            payload,
        };
        let amd_gcn = entry(
            "win-amd-gcn5",
            "Windows",
            json!({
                "webgl": { "vendor": "Google Inc. (AMD)", "renderer": "ANGLE (AMD, Radeon 0x1638)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
                "webgpu": { "vendor": "amd", "architecture": "gcn-5", "features": ["subgroups"], "subgroupMinSize": 64, "subgroupMaxSize": 64 }
            }),
        );
        let amd_rdna = entry(
            "win-amd-rdna3",
            "Windows",
            json!({
                "webgl": { "vendor": "Google Inc. (AMD)", "renderer": "ANGLE (AMD, Radeon 840M)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
                "webgpu": { "vendor": "amd", "architecture": "rdna-3", "features": ["subgroups"], "subgroupMinSize": 32, "subgroupMaxSize": 64 }
            }),
        );
        let nv_quadro = entry(
            "win-quadro-p4000",
            "Windows",
            json!({
                "webgl": { "vendor": "Google Inc. (NVIDIA)", "renderer": "ANGLE (NVIDIA, Quadro P4000)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
                "webgpu": { "vendor": "nvidia", "architecture": "pascal", "features": ["subgroups"], "subgroupMinSize": 32, "subgroupMaxSize": 32 }
            }),
        );
        let mac_m3 = entry(
            "mac-m3",
            "macOS",
            json!({
                "webgl": { "vendor": "Google Inc. (Apple)", "renderer": "ANGLE (Apple, M3)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
                "webgpu": { "vendor": "apple", "architecture": "metal-3", "features": ["subgroups"], "subgroupMinSize": 32, "subgroupMaxSize": 32 }
            }),
        );
        let android_arm = entry(
            "android-mali",
            "Android",
            json!({
                "webgl": { "vendor": "Google Inc. (ARM)", "renderer": "ANGLE (ARM, Mali-G78)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
                "webgpu": { "vendor": "arm", "architecture": "valhall", "features": ["subgroups"], "subgroupMinSize": 16, "subgroupMaxSize": 16 }
            }),
        );
        let all = vec![amd_gcn.clone(), amd_rdna.clone(), nv_quadro.clone(), mac_m3, android_arm];

        let amd_host = crate::gpu_caps::HostGlCaps {
            renderer: "ANGLE (AMD, Radeon 0x1638)".into(),
            vendor: "Google Inc. (AMD)".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec!["subgroups".into()]),
            webgpu_vendor: Some("amd".into()),
            webgpu_architecture: Some("gcn-5".into()),
            webgpu_subgroup_min_size: Some(64),
            webgpu_subgroup_max_size: Some(64),
            webgpu_compute_subgroup_size: Some(64),
            engine_version: "159".into(),
        };

        // Host OS (Windows) on AMD GCN-5 64..64 -> Tier 0 prefers exact gcn-5 64..64 over rdna-3 32..64.
        fn ids<'a>(v: Vec<&'a crate::fingerprints::LibraryEntry>) -> Vec<&'a str> {
            v.into_iter().map(|e| e.id.as_str()).collect()
        }
        assert_eq!(
            ids(filter_fingerprint_candidates(&all, Some("windows"), "Windows", Some(&amd_host))),
            vec!["win-amd-gcn5"]
        );
        assert_eq!(
            ids(filter_fingerprint_candidates(&all, None, "Windows", Some(&amd_host))),
            vec!["win-amd-gcn5"]
        );
        // Without a Tier 0 arch_exact match, Tier 1 falls back to same-vendor covering range (rdna-3), excluding NVIDIA.
        let without_exact = vec![amd_rdna.clone(), nv_quadro.clone()];
        assert_eq!(
            ids(filter_fingerprint_candidates(&without_exact, Some("windows"), "Windows", Some(&amd_host))),
            vec!["win-amd-rdna3"]
        );

        // NVIDIA Wave32 host with only AMD templates -> Tier 2 picks RDNA (32..=64) over GCN-5 (64..=64).
        let nv_host = crate::gpu_caps::HostGlCaps {
            renderer: "ANGLE (NVIDIA, GTX 1650)".into(),
            vendor: "Google Inc. (NVIDIA)".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec!["subgroups".into()]),
            webgpu_vendor: Some("nvidia".into()),
            webgpu_subgroup_min_size: Some(32),
            webgpu_subgroup_max_size: Some(32),
            webgpu_compute_subgroup_size: Some(32),
            engine_version: "159".into(),
            ..Default::default()
        };
        let only_amd = vec![amd_gcn, amd_rdna];
        assert_eq!(
            ids(filter_fingerprint_candidates(&only_amd, Some("windows"), "Windows", Some(&nv_host))),
            vec!["win-amd-rdna3"]
        );

        // Cross-OS request (macOS or Android on a Windows host) ignores Windows host caps.
        assert_eq!(
            ids(filter_fingerprint_candidates(&all, Some("macos"), "Windows", Some(&amd_host))),
            vec!["mac-m3"]
        );
        assert_eq!(
            ids(filter_fingerprint_candidates(&all, Some("android"), "Windows", Some(&amd_host))),
            vec!["android-mali"]
        );

        // No cached host caps -> returns all Windows templates (Tier 4).
        assert_eq!(
            ids(filter_fingerprint_candidates(&all, Some("windows"), "Windows", None)),
            vec!["win-amd-gcn5", "win-amd-rdna3", "win-quadro-p4000"]
        );
    }

    #[tokio::test]
    async fn real_gpu_across_fingerprint_profile_temporary_and_edit_endpoints() {
        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-real-gpu").with_config();
        let lib = json!({
            "id": "win-test-gpu",
            "label": "Win Test GPU",
            "platform": "Windows",
            "chrome": "159",
            "gpu": "Test GPU",
            "tag_color": "",
            "payload": {
                "navigator": { "platform": "Win32", "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
                "screen": { "width": 1920, "height": 1080 },
                "webgl": { "vendor": "Google Inc. (AMD)", "renderer": "ANGLE (AMD, Radeon 0x1638)" },
                "webgpu": { "vendor": "amd", "architecture": "gcn-5", "subgroupMinSize": 64, "subgroupMaxSize": 64, "features": ["subgroups"] }
            }
        });
        std::fs::write(
            crate::store::fingerprints_dir().unwrap().join("win-test-gpu.json"),
            lib.to_string(),
        )
        .unwrap();

        // 1. GET /fingerprint/new/windows (default & real_gpu=false) keeps webgl/webgpu and preserves safe _meta.gpu_preset_id.
        let (status, _, normal) = authed("GET", "/fingerprint/new/windows", None).await;
        assert_eq!(status, StatusCode::OK, "{normal}");
        assert!(normal["fingerprint"].get("webgl").is_some(), "{normal}");
        assert!(normal["fingerprint"].get("webgpu").is_some(), "{normal}");
        assert_eq!(normal["fingerprint"]["_meta"], json!({ "gpu_preset_id": "win-test-gpu" }), "{normal}");

        let (status, _, false_q) = authed("GET", "/fingerprint/new/windows?real_gpu=false", None).await;
        assert_eq!(status, StatusCode::OK, "{false_q}");
        assert!(false_q["fingerprint"].get("webgl").is_some(), "{false_q}");
        assert_eq!(false_q["fingerprint"]["_meta"], json!({ "gpu_preset_id": "win-test-gpu" }), "{false_q}");

        // 2. GET /fingerprint/new/windows?real_gpu=true & /fingerprint/new?real_gpu=true strip webgl/webgpu and set _meta.real_gpu = true + keep gpu_preset_id.
        for path in ["/fingerprint/new/windows?real_gpu=true", "/fingerprint/new?real_gpu=true"] {
            let (status, _, got) = authed("GET", path, None).await;
            assert_eq!(status, StatusCode::OK, "{path}: {got}");
            assert!(got["fingerprint"].get("webgl").is_none(), "{path}: webgl must be stripped");
            assert!(got["fingerprint"].get("webgpu").is_none(), "{path}: webgpu must be stripped");
            assert_eq!(got["fingerprint"]["_meta"]["real_gpu"], json!(true), "{path}: {got}");
            assert_eq!(got["fingerprint"]["_meta"]["gpu_preset_id"], json!("win-test-gpu"), "{path}: {got}");
        }

        // 3. POST /profiles with real_gpu: true strips webgl/webgpu and persists _meta.real_gpu = true + safe _meta fields.
        let mut custom_fp = normal["fingerprint"].clone();
        custom_fp["_meta"] = json!({
            "gpu_preset_id": "win-test-gpu",
            "screen_custom": true,
            "android_media": true,
            "id": "smuggled-id",
            "temporary": true,
        });
        let (status, _, made) = authed(
            "POST",
            "/profiles",
            Some(json!({ "name": "DirectRealGpu", "real_gpu": true, "fingerprint": custom_fp })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{made}");
        let id1 = made["id"].as_str().unwrap();
        assert_ne!(id1, "smuggled-id");
        let (_, _, stored1) = authed("GET", &format!("/profiles/{id1}"), None).await;
        assert_eq!(stored1["_meta"]["real_gpu"], json!(true), "{stored1}");
        assert_eq!(stored1["_meta"]["gpu_preset_id"], json!("win-test-gpu"), "{stored1}");
        assert_eq!(stored1["_meta"]["screen_custom"], json!(true), "{stored1}");
        assert_eq!(stored1["_meta"]["android_media"], json!(true), "{stored1}");
        assert!(stored1["_meta"].get("temporary").is_none(), "{stored1}");
        assert!(stored1.get("webgl").is_none(), "{stored1}");
        assert!(stored1.get("webgpu").is_none(), "{stored1}");

        // 4. POST /profiles inherits _meta.real_gpu + gpu_preset_id from GET /fingerprint/new?real_gpu=true.
        let (_, _, rg_fp) = authed("GET", "/fingerprint/new/windows?real_gpu=true", None).await;
        let (status, _, made2) = authed(
            "POST",
            "/profiles",
            Some(json!({ "name": "InheritedRealGpu", "fingerprint": rg_fp["fingerprint"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{made2}");
        let id2 = made2["id"].as_str().unwrap();
        let (_, _, stored2) = authed("GET", &format!("/profiles/{id2}"), None).await;
        assert_eq!(stored2["_meta"]["real_gpu"], json!(true), "{stored2}");
        assert_eq!(stored2["_meta"]["gpu_preset_id"], json!("win-test-gpu"), "{stored2}");
        assert!(stored2.get("webgl").is_none(), "{stored2}");

        // Explicit real_gpu: false overrides fingerprint._meta.real_gpu: true AND restores webgl/webgpu.
        let (status, _, made3) = authed(
            "POST",
            "/profiles",
            Some(json!({ "name": "OverrideFalse", "real_gpu": false, "fingerprint": rg_fp["fingerprint"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{made3}");
        let id3 = made3["id"].as_str().unwrap();
        let (_, _, stored3) = authed("GET", &format!("/profiles/{id3}"), None).await;
        assert!(stored3["_meta"].get("real_gpu").is_none(), "{stored3}");
        assert_eq!(stored3["_meta"]["gpu_preset_id"], json!("win-test-gpu"), "{stored3}");
        assert_eq!(stored3["webgl"]["renderer"], json!("ANGLE (AMD, Radeon 0x1638)"), "{stored3}");
        assert_eq!(stored3["webgpu"]["architecture"], json!("gcn-5"), "{stored3}");

        // 5. POST /profiles/temporary preserves gpu_preset_id alongside real_gpu.
        let (status, _, temp_rg) = authed(
            "POST",
            "/profiles/temporary",
            Some(json!({ "platform": "windows", "real_gpu": true, "name": "TempRealGpu" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{temp_rg}");
        let temp_rg_id = temp_rg["id"].as_str().unwrap();
        let temp_rg_stored = space::profile::load_raw(temp_rg_id).unwrap();
        assert!(temp_rg_stored.meta.real_gpu);
        assert_eq!(temp_rg_stored.meta.gpu_preset_id.as_deref(), Some("win-test-gpu"));
        assert!(temp_rg_stored.config.get("webgl").is_none());
        assert!(temp_rg_stored.config.get("webgpu").is_none());

        let (status, _, temp_norm) = authed(
            "POST",
            "/profiles/temporary",
            Some(json!({ "platform": "windows", "name": "TempNormal" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{temp_norm}");
        let temp_norm_stored = space::profile::load_raw(temp_norm["id"].as_str().unwrap()).unwrap();
        assert!(!temp_norm_stored.meta.real_gpu);
        assert_eq!(temp_norm_stored.meta.gpu_preset_id.as_deref(), Some("win-test-gpu"));
        assert!(temp_norm_stored.config.get("webgl").is_some());
        assert!(temp_norm_stored.config.get("webgpu").is_some());

        // 6. PATCH /profiles/:id with real_gpu: true -> false restores webgl/webgpu from gpu_preset_id.
        let (status, _, made_edit) = authed(
            "POST",
            "/profiles",
            Some(json!({ "name": "WillEdit", "fingerprint": normal["fingerprint"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{made_edit}");
        let edit_id = made_edit["id"].as_str().unwrap();
        let (status, _, edited) = authed(
            "PATCH",
            &format!("/profiles/{edit_id}"),
            Some(json!({ "real_gpu": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{edited}");
        assert_eq!(edited["_meta"]["real_gpu"], json!(true), "{edited}");
        assert_eq!(edited["_meta"]["gpu_preset_id"], json!("win-test-gpu"), "{edited}");
        assert!(edited.get("webgl").is_none(), "{edited}");
        assert!(edited.get("webgpu").is_none(), "{edited}");

        let (status, _, restored) = authed(
            "PATCH",
            &format!("/profiles/{edit_id}"),
            Some(json!({ "real_gpu": false })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{restored}");
        assert!(restored["_meta"].get("real_gpu").is_none(), "{restored}");
        assert_eq!(restored["_meta"]["gpu_preset_id"], json!("win-test-gpu"), "{restored}");
        assert_eq!(restored["webgl"]["renderer"], json!("ANGLE (AMD, Radeon 0x1638)"), "{restored}");
        assert_eq!(restored["webgpu"]["architecture"], json!("gcn-5"), "{restored}");

        // 7. PATCH real_gpu: true -> false when gpu_preset_id is absent falls back to a compatible template
        //    and preserves safe _meta fields on fingerprint patches.
        let (status, _, no_preset) = authed(
            "POST",
            "/profiles",
            Some(json!({
                "name": "NoPresetRealGpu",
                "real_gpu": true,
                "fingerprint": {
                    "navigator": { "platform": "Win32", "platform_version": "10.0.0" },
                    "client_hints": { "platform_version": "10.0.0" }
                }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{no_preset}");
        let np_id = no_preset["id"].as_str().unwrap();
        let (status, _, np_restored) = authed(
            "PATCH",
            &format!("/profiles/{np_id}"),
            Some(json!({ "real_gpu": false })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{np_restored}");
        assert!(np_restored["_meta"].get("real_gpu").is_none(), "{np_restored}");
        assert_eq!(np_restored["_meta"]["gpu_preset_id"], json!("win-test-gpu"), "{np_restored}");
        assert_eq!(np_restored["webgl"]["renderer"], json!("ANGLE (AMD, Radeon 0x1638)"), "{np_restored}");
        assert_eq!(np_restored["webgpu"]["architecture"], json!("gcn-5"), "{np_restored}");

        // PATCH with a fingerprint carrying safe _meta fields updates those fields cleanly.
        let (status, _, patched_meta) = authed(
            "PATCH",
            &format!("/profiles/{np_id}"),
            Some(json!({
                "fingerprint": {
                    "_meta": { "gpu_preset_id": "win-test-gpu", "screen_custom": true, "android_media": true },
                    "navigator": { "platform": "Win32", "language": "en-US" },
                    "webgl": { "renderer": "ANGLE (AMD, Radeon 0x1638)" }
                }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{patched_meta}");
        assert_eq!(patched_meta["_meta"]["gpu_preset_id"], json!("win-test-gpu"), "{patched_meta}");
        assert_eq!(patched_meta["_meta"]["screen_custom"], json!(true), "{patched_meta}");
        assert_eq!(patched_meta["_meta"]["android_media"], json!(true), "{patched_meta}");
    }

    #[test]
    fn start_req_cdp_default_and_non_cdp_response() {
        let default_req: StartReq = serde_json::from_str("{}").unwrap();
        assert_eq!(default_req.cdp, None);
        assert_eq!(default_req.zero_cdp, None);
        assert_eq!(default_req.control_mode, None);
        let (enable_cdp, mode) = resolve_start_options(&default_req, None).unwrap();
        assert!(enable_cdp, "cdp defaults to true for backward compatibility");
        assert_eq!(mode, crate::os_input::ControlMode::MotionCdp);

        let no_cdp: StartReq = serde_json::from_str(r#"{"cdp":false}"#).unwrap();
        let (enable_cdp, mode) = resolve_start_options(&no_cdp, None).unwrap();
        assert!(!enable_cdp);
        assert_eq!(mode, crate::os_input::ControlMode::OsInput);

        // zero_cdp: true forces enable_cdp = false even if cdp is true or omitted.
        let zero_cdp: StartReq =
            serde_json::from_str(r#"{"zero_cdp":true,"cdp":true,"control_mode":"auto"}"#).unwrap();
        let (enable_cdp, mode) = resolve_start_options(&zero_cdp, None).unwrap();
        assert!(!enable_cdp);
        assert_eq!(mode, crate::os_input::ControlMode::Auto);

        let with_cdp: StartReq = serde_json::from_str(r#"{"cdp":true,"headless":"light"}"#).unwrap();
        assert_eq!(with_cdp.cdp, Some(true));
        let look = look_of(&with_cdp).unwrap();
        assert!(look.headless && look.light);

        let clean_resp = start_response(
            "p-clean",
            crate::launch::Look { headless: false, light: false, lean: None },
            crate::launch::LaunchOutcome { pid: 4242, cdp: None, cdp_error: None },
            true,
            crate::os_input::ControlMode::OsInput,
        );
        assert_eq!(
            clean_resp,
            json!({
                "profile_id": "p-clean",
                "pid": 4242,
                "headless": false,
                "cdp": null,
                "cdp_error": null,
                "zero_cdp": true,
                "control_mode": "os_input",
            })
        );
    }

    async fn read_json(res: Response) -> (StatusCode, HeaderMap, String, Value) {
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, text, val)
    }

    #[tokio::test]
    async fn boundary_rejects_dns_rebinding_and_invalid_hosts() {
        let _serial = crate::migrate::serial();
        set_secret("api-boundary-test");
        let token = mint("api-boundary-test", 600).unwrap();

        let bad_hosts = [
            "anti.bot:40325",
            "127.0.0.1.evil.com:40325",
            "localhost.evil.com:40325",
            "0.0.0.0:40325",
            "127.0.0.1:9999",
            "127.0.0.1:040325",
            "127.0.0.1:+40325",
            "127.0.0.1:0",
            "127.0.0.1:",
            "[::1]:9999",
            "127.1:40325",
            "",
        ];
        for host in bad_hosts {
            for (path, with_auth) in [("/health", false), ("/profiles", true)] {
                let mut builder = Request::builder().uri(path).header(HOST, host);
                if with_auth {
                    builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
                }
                let req = builder.body(Body::empty()).unwrap();
                let (status, headers, _, body) =
                    read_json(router_for_port(40325).oneshot(req).await.unwrap()).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "host={host:?} path={path}");
                assert_eq!(body, json!({ "error": "forbidden host" }), "host={host:?}");
                assert!(headers.get("access-control-allow-origin").is_none());
                assert!(headers.get("access-control-allow-private-network").is_none());
            }
        }

        // Missing Host header -> 403 forbidden host (even with valid Bearer).
        let missing = Request::builder()
            .uri("/profiles")
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let (status, _, _, body) =
            read_json(router_for_port(40325).oneshot(missing).await.unwrap()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({ "error": "forbidden host" }));

        // Duplicate Host headers -> 403 forbidden host.
        let dup = Request::builder()
            .uri("/health")
            .header(HOST, "127.0.0.1:40325")
            .header(HOST, "localhost:40325")
            .body(Body::empty())
            .unwrap();
        let (status, _, _, body) =
            read_json(router_for_port(40325).oneshot(dup).await.unwrap()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({ "error": "forbidden host" }));

        // Boundary runs outside unless_locked: bad Host gets 403, not 503 lock-state oracle.
        assert!(crate::migrate::hold());
        let while_locked = Request::builder()
            .uri("/health")
            .header(HOST, "anti.bot:40325")
            .body(Body::empty())
            .unwrap();
        let (status, _, _, body) =
            read_json(router_for_port(40325).oneshot(while_locked).await.unwrap()).await;
        crate::migrate::release();
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({ "error": "forbidden host" }));
    }

    #[tokio::test]
    async fn boundary_accepts_valid_loopback_hosts() {
        let _serial = crate::migrate::serial();
        for host in [
            "127.0.0.1:40325",
            "localhost:40325",
            "LOCALHOST:40325",
            "[::1]:40325",
            "127.0.0.1",
            "localhost",
            "[::1]",
        ] {
            let req = Request::builder()
                .uri("/health")
                .header(HOST, host)
                .body(Body::empty())
                .unwrap();
            let (status, _, _, body) =
                read_json(router_for_port(40325).oneshot(req).await.unwrap()).await;
            assert_eq!(status, StatusCode::OK, "valid host rejected: {host}");
            assert_eq!(body, json!({ "ok": true }));
        }
    }

    #[tokio::test]
    async fn boundary_rejects_cross_origin_and_emits_no_cors_or_allow_headers() {
        let _serial = crate::migrate::serial();
        let bad_origins = [
            "https://anti.bot",
            "http://anti.bot",
            "null",
            "NULL",
            "",
            "http://localhost:3000",
            "http://127.0.0.1:1420",
            "http://tauri.localhost",
            "https://tauri.localhost",
            "tauri://localhost",
            "https://127.0.0.1:40325",
            "http://127.0.0.1:40325/path",
            "http://127.0.0.1:40325/",
            "http://127.0.0.1:40325?a=1",
            "http://user:pass@127.0.0.1:40325",
            "http://127.1:40325",
            "http://127.0.0.1",
        ];
        for origin in bad_origins {
            for (method, path) in [
                ("GET", "/health"),
                ("GET", "/fingerprints"),
                ("OPTIONS", "/fingerprints"),
                ("GET", "/"),
            ] {
                let req = Request::builder()
                    .method(method)
                    .uri(path)
                    .header(HOST, "127.0.0.1:40325")
                    .header(ORIGIN, origin)
                    .body(Body::empty())
                    .unwrap();
                let (status, headers, _, body) =
                    read_json(router_for_port(40325).oneshot(req).await.unwrap()).await;
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "{method} {path} origin={origin:?}"
                );
                assert_eq!(body, json!({ "error": "forbidden origin" }));
                assert!(headers.get("access-control-allow-origin").is_none());
                assert!(headers.get("access-control-allow-private-network").is_none());
                assert!(headers.get("allow").is_none());
            }
        }

        // Duplicate Origin headers -> 403 forbidden origin.
        let dup = Request::builder()
            .uri("/health")
            .header(HOST, "127.0.0.1:40325")
            .header(ORIGIN, "http://127.0.0.1:40325")
            .header(ORIGIN, "http://localhost:40325")
            .body(Body::empty())
            .unwrap();
        let (status, _, _, body) =
            read_json(router_for_port(40325).oneshot(dup).await.unwrap()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({ "error": "forbidden origin" }));

        // Valid loopback origins (and absent Origin) pass with no CORS/PNA headers.
        for origin in [
            None,
            Some("http://127.0.0.1:40325"),
            Some("http://localhost:40325"),
            Some("http://LOCALHOST:40325"),
            Some("http://[::1]:40325"),
        ] {
            let mut builder = Request::builder()
                .uri("/health")
                .header(HOST, "127.0.0.1:40325");
            if let Some(o) = origin {
                builder = builder.header(ORIGIN, o);
            }
            let (status, headers, _, body) = read_json(
                router_for_port(40325)
                    .oneshot(builder.body(Body::empty()).unwrap())
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "valid origin rejected: {origin:?}");
            assert_eq!(body, json!({ "ok": true }));
            assert!(headers.get("access-control-allow-origin").is_none());
            assert!(headers.get("access-control-allow-private-network").is_none());
        }
    }

    #[tokio::test]
    async fn boundary_enforces_sec_fetch_site() {
        let _serial = crate::migrate::serial();
        for site in ["cross-site", "CROSS-SITE", "same-site", "Same-Site", "", "unknown"] {
            let req = Request::builder()
                .uri("/health")
                .header(HOST, "127.0.0.1:40325")
                .header(&SEC_FETCH_SITE, site)
                .body(Body::empty())
                .unwrap();
            let (status, headers, _, body) =
                read_json(router_for_port(40325).oneshot(req).await.unwrap()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "sec-fetch-site={site:?}");
            assert_eq!(body, json!({ "error": "forbidden origin" }));
            assert!(headers.get("access-control-allow-origin").is_none());
        }

        // Duplicate Sec-Fetch-Site headers -> 403.
        let dup = Request::builder()
            .uri("/health")
            .header(HOST, "127.0.0.1:40325")
            .header(&SEC_FETCH_SITE, "same-origin")
            .header(&SEC_FETCH_SITE, "none")
            .body(Body::empty())
            .unwrap();
        let (status, _, _, body) =
            read_json(router_for_port(40325).oneshot(dup).await.unwrap()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({ "error": "forbidden origin" }));

        for site in [None, Some("same-origin"), Some("SAME-ORIGIN"), Some("none"), Some("None")] {
            let mut builder = Request::builder()
                .uri("/health")
                .header(HOST, "127.0.0.1:40325");
            if let Some(s) = site {
                builder = builder.header(&SEC_FETCH_SITE, s);
            }
            let (status, _, _, body) = read_json(
                router_for_port(40325)
                    .oneshot(builder.body(Body::empty()).unwrap())
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "allowed sec-fetch-site={site:?}");
            assert_eq!(body, json!({ "ok": true }));
        }
    }

    #[tokio::test]
    async fn health_hides_identity_unauthenticated_and_shows_when_authed() {
        let _serial = crate::migrate::serial();
        set_secret("api-health-test");
        let token = mint("api-health-test", 600).unwrap();

        // Unauthenticated -> exact {"ok":true}, no branding or version leaked.
        let req = Request::builder()
            .uri("/health")
            .header(HOST, "127.0.0.1:40325")
            .body(Body::empty())
            .unwrap();
        let (status, _, raw, body) =
            read_json(router_for_port(40325).oneshot(req).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "ok": true }));
        assert!(!raw.contains("name"), "unauthed /health leaked name: {raw}");
        assert!(!raw.contains("version"), "unauthed /health leaked version: {raw}");
        assert!(!raw.contains("shardx-launcher"), "unauthed /health leaked product name: {raw}");

        // Invalid Bearer -> still 200 {"ok":true} so MCP can distinguish down vs bad token.
        let bad_auth = Request::builder()
            .uri("/health")
            .header(HOST, "127.0.0.1:40325")
            .header(AUTHORIZATION, "Bearer invalid-token")
            .body(Body::empty())
            .unwrap();
        let (status, _, raw, body) =
            read_json(router_for_port(40325).oneshot(bad_auth).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "ok": true }));
        assert!(!raw.contains("shardx-launcher"));

        // Valid Bearer -> includes name and version.
        let authed_req = Request::builder()
            .uri("/health")
            .header(HOST, "127.0.0.1:40325")
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let (status, _, _, body) =
            read_json(router_for_port(40325).oneshot(authed_req).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({
                "ok": true,
                "name": "shardx-launcher",
                "version": env!("CARGO_PKG_VERSION"),
            })
        );
    }

    #[tokio::test]
    async fn media_devices_custom_preserved_across_create_folder_and_patch() {
        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-media-devices-custom").with_config();

        // Direct safe_meta_fields check: keeps media_devices_custom: true and drops unsafe/false fields.
        let sample = json!({
            "_meta": {
                "gpu_preset_id": "win-a",
                "media_devices_custom": true,
                "id": "smuggled",
                "temporary": true
            }
        });
        let extracted = safe_meta_fields(sample.as_object().unwrap());
        assert_eq!(
            Value::Object(extracted),
            json!({ "gpu_preset_id": "win-a", "media_devices_custom": true })
        );
        let sample_false = json!({ "_meta": { "media_devices_custom": false } });
        assert!(safe_meta_fields(sample_false.as_object().unwrap()).is_empty());

        // POST /profiles preserves _meta.media_devices_custom = true.
        let fp_custom = json!({
            "_meta": { "media_devices_custom": true, "id": "ignored" },
            "navigator": { "platform": "Win32" },
            "media_devices": { "audio_inputs": 2, "audio_outputs": 1, "video_inputs": 1 }
        });
        let (status, _, created) = authed(
            "POST",
            "/profiles",
            Some(json!({ "name": "CustomMedia", "fingerprint": fp_custom })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let id1 = created["id"].as_str().unwrap();
        let (_, _, stored1) = authed("GET", &format!("/profiles/{id1}"), None).await;
        assert_eq!(stored1["_meta"]["media_devices_custom"], json!(true), "{stored1}");

        // POST /folders/:folder/profiles preserves _meta.media_devices_custom = true.
        let (status, _, created_folder) = authed(
            "POST",
            "/folders/Media/profiles",
            Some(json!({ "name": "FolderMedia", "fingerprint": fp_custom })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created_folder}");
        let id2 = created_folder["id"].as_str().unwrap();
        let (_, _, stored2) = authed("GET", &format!("/profiles/{id2}"), None).await;
        assert_eq!(stored2["_meta"]["folder"], json!("Media"), "{stored2}");
        assert_eq!(stored2["_meta"]["media_devices_custom"], json!(true), "{stored2}");

        // PATCH /profiles/:id toggles media_devices_custom false -> true -> false.
        let (status, _, plain) = authed(
            "POST",
            "/profiles",
            Some(json!({ "name": "PlainMedia", "fingerprint": { "navigator": { "platform": "Win32" } } })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{plain}");
        let id3 = plain["id"].as_str().unwrap();
        let (_, _, before) = authed("GET", &format!("/profiles/{id3}"), None).await;
        assert!(before["_meta"].get("media_devices_custom").is_none(), "{before}");

        let (status, _, patched_on) = authed(
            "PATCH",
            &format!("/profiles/{id3}"),
            Some(json!({
                "fingerprint": {
                    "_meta": { "media_devices_custom": true },
                    "navigator": { "platform": "Win32" },
                    "media_devices": { "audio_inputs": 3, "audio_outputs": 2, "video_inputs": 1 }
                }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{patched_on}");
        assert_eq!(patched_on["_meta"]["media_devices_custom"], json!(true), "{patched_on}");

        let (status, _, patched_off) = authed(
            "PATCH",
            &format!("/profiles/{id3}"),
            Some(json!({
                "fingerprint": {
                    "_meta": { "media_devices_custom": false },
                    "navigator": { "platform": "Win32" }
                }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{patched_off}");
        assert!(patched_off["_meta"].get("media_devices_custom").is_none(), "{patched_off}");
    }

    #[tokio::test]
    async fn start_req_and_api_json_validation_return_deterministic_400_json() {
        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-validation").with_config();
        set_secret("api-validation-test");
        let token = mint("api-validation-test", 600).unwrap();

        let post = |path: &str, raw_body: String| {
            let req = Request::builder()
                .method("POST")
                .uri(path)
                .header(HOST, "127.0.0.1:40325")
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(raw_body))
                .unwrap();
            async move { read_json(router_for_port(40325).oneshot(req).await.unwrap()).await }
        };

        // Invalid StartReq payloads (types, malformed JSON, non-object, oversized body, oversized password).
        let oversized_body = format!(r#"{{"password":"{}"}}"#, "x".repeat(MAX_START_BODY_BYTES + 32));
        let oversized_pw = format!(r#"{{"password":"{}"}}"#, "p".repeat(MAX_START_PASSWORD_BYTES + 16));
        for bad in [
            r#"{"lean":"yes"}"#.to_string(),
            r#"{"cdp":"true"}"#.to_string(),
            r#"{"zero_cdp":"yes"}"#.to_string(),
            r#"{"control_mode":"bogus_mode"}"#.to_string(),
            r#"{"control_mode":42}"#.to_string(),
            r#"{"headless":123}"#.to_string(),
            r#"{"headless":"bogus"}"#.to_string(),
            r#"{"password":42}"#.to_string(),
            "{bad".to_string(),
            "[]".to_string(),
            oversized_body,
            oversized_pw,
        ] {
            let (status, _, text, val) = post("/profiles/p1/start", bad.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "payload={bad} body={text}");
            assert!(
                val.get("error").and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
                "expected JSON error for payload={bad}, got {text}"
            );
        }

        // Empty and invalid payloads on required-JSON endpoints return 400 JSON.
        for bad in ["".to_string(), "   ".to_string(), "{bad".to_string(), r#"{"name":123}"#.to_string()] {
            let (status, _, text, val) = post("/profiles", bad.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "payload={bad} body={text}");
            assert!(
                val.get("error").and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
                "expected JSON error for /profiles payload={bad}, got {text}"
            );
        }

        // Optional-body endpoints reject invalid JSON/types with 400 JSON instead of swallowing them.
        for (path, bad) in [
            ("/templates/t1/profiles", "{bad"),
            ("/automation/projects", r#"{"name":123}"#),
        ] {
            let (status, _, text, val) = post(path, bad.to_string()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "path={path} body={text}");
            assert!(
                val.get("error").and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
                "expected JSON error for {path}, got {text}"
            );
        }
    }

    #[tokio::test]
    async fn control_input_and_bus_rpc_require_auth_and_loopback_boundary() {
        let _serial = crate::migrate::serial();
        set_secret("api-ctrl-guard-test");
        let token = mint("api-ctrl-guard-test", 600).unwrap();

        let endpoints = [
            ("GET", "/profiles/p1/control"),
            ("POST", "/profiles/p1/input/move"),
            ("POST", "/profiles/p1/input/click"),
            ("POST", "/profiles/p1/input/drag"),
            ("POST", "/profiles/p1/input/type"),
            ("POST", "/profiles/p1/input/key"),
            ("POST", "/profiles/p1/input/scroll"),
            ("POST", "/profiles/p1/bus/rpc"),
        ];
        for (method, path) in endpoints {
            // Missing bearer -> 401.
            let req = Request::builder()
                .method(method)
                .uri(path)
                .header(HOST, "127.0.0.1:40325")
                .body(Body::empty())
                .unwrap();
            let res = router_for_port(40325).oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{method} {path}");

            // Cross-origin probe -> 403 even with valid bearer.
            let req = Request::builder()
                .method(method)
                .uri(path)
                .header(HOST, "127.0.0.1:40325")
                .header(ORIGIN, "https://evil.example")
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap();
            let res = router_for_port(40325).oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method} {path}");
        }
    }

    #[tokio::test]
    async fn control_endpoint_and_bus_rpc_live_roundtrip_and_errors() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-control-bus").with_config();

        // Unknown profile -> 404.
        let (status, _, _) = authed("GET", "/profiles/no-such-profile/control", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Start shared control bus and connect v1 + v2 mock members.
        let bus = crate::bus().await.unwrap();
        let p_v1 = format!("api-v1-{}", uuid::Uuid::new_v4().simple());
        let p_v2 = format!("api-v2-{}", uuid::Uuid::new_v4().simple());

        let stream_v1 = tokio::net::TcpStream::connect(("127.0.0.1", bus.port))
            .await
            .unwrap();
        let (_r1, mut w1) = stream_v1.into_split();
        let hello_v1 = json!({
            "hello": "default",
            "token": bus.token,
            "profile": p_v1,
        });
        w1.write_all(format!("{hello_v1}\n").as_bytes())
            .await
            .unwrap();

        let stream_v2 = tokio::net::TcpStream::connect(("127.0.0.1", bus.port))
            .await
            .unwrap();
        let (r2, mut w2) = stream_v2.into_split();
        let mut r2 = BufReader::new(r2);
        let hello_v2 = json!({
            "hello": "default",
            "token": bus.token,
            "profile": p_v2,
            "protocol_version": 2,
            "capabilities": ["rpc-v2"],
        });
        w2.write_all(format!("{hello_v2}\n").as_bytes())
            .await
            .unwrap();

        for _ in 0..50 {
            if bus.is_connected(&p_v1) && bus.supports_rpc(&p_v2) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(bus.is_connected(&p_v1));
        assert!(bus.supports_rpc(&p_v2));

        // GET /profiles/:id/control reflects v1 vs v2 bus capabilities.
        let (status, _, ctrl_v1) = authed("GET", &format!("/profiles/{p_v1}/control"), None).await;
        assert_eq!(status, StatusCode::OK, "{ctrl_v1}");
        assert_eq!(ctrl_v1["profile_id"], json!(p_v1));
        assert_eq!(ctrl_v1["running"], json!(false));
        assert_eq!(ctrl_v1["cdp_enabled"], json!(false));
        assert_eq!(ctrl_v1["bus_connected"], json!(true));
        assert_eq!(ctrl_v1["bus_rpc_v2"], json!(false));
        assert_eq!(ctrl_v1["os_input_backend"], json!(crate::os_input::backend_name()));
        assert_eq!(ctrl_v1["os_input_available"], json!(crate::os_input::is_available()));
        assert_eq!(ctrl_v1["recommended_mode"], json!("motion_cdp"));

        let (status, _, ctrl_v2) = authed("GET", &format!("/profiles/{p_v2}/control"), None).await;
        assert_eq!(status, StatusCode::OK, "{ctrl_v2}");
        assert_eq!(ctrl_v2["bus_connected"], json!(true));
        assert_eq!(ctrl_v2["bus_rpc_v2"], json!(true));

        // POST /profiles/:id/bus/rpc validation -> 400 on empty method.
        let (status, _, bad_method) = authed(
            "POST",
            &format!("/profiles/{p_v2}/bus/rpc"),
            Some(json!({ "method": "   " })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_method}");
        assert_eq!(bad_method["ok"], json!(false));
        assert_eq!(bad_method["error"]["code"], json!("INVALID_PARAMS"));

        // POST /profiles/:id/bus/rpc on v1 or disconnected -> 409 BUS_RPC_UNSUPPORTED.
        for target in [&p_v1, &"disconnected-profile".to_string()] {
            let (status, _, resp) = authed(
                "POST",
                &format!("/profiles/{target}/bus/rpc"),
                Some(json!({ "method": "page.info" })),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{resp}");
            assert_eq!(resp["ok"], json!(false));
            assert_eq!(resp["error"]["code"], json!("BUS_RPC_UNSUPPORTED"));
        }

        // POST /profiles/:id/bus/rpc -> 200 OK with live loopback reply.
        let rpc_path = format!("/profiles/{p_v2}/bus/rpc");
        let path_ok = rpc_path.clone();
        let req_task = tokio::spawn(async move {
            authed(
                "POST",
                &path_ok,
                Some(json!({
                    "method": "dom.rect",
                    "tab_id": "tab-9",
                    "params": { "selector": "#login" },
                    "timeout_ms": 5000
                })),
            )
            .await
        });
        let mut line = String::new();
        r2.read_line(&mut line).await.unwrap();
        let wire: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(wire["method"], "dom.rect");
        assert_eq!(wire["tab_id"], "tab-9");
        assert_eq!(wire["params"]["selector"], "#login");
        let reply = json!({
            "id": wire["id"],
            "ok": true,
            "result": { "x": 12.0, "y": 34.0, "width": 56.0, "height": 20.0 }
        });
        w2.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        let (status, _, ok_resp) = req_task.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{ok_resp}");
        assert_eq!(ok_resp["ok"], json!(true));
        assert_eq!(ok_resp["result"]["x"], json!(12.0));

        // POST /profiles/:id/bus/rpc -> 502 on remote RPC error.
        let path_err = rpc_path.clone();
        let err_task = tokio::spawn(async move {
            authed(
                "POST",
                &path_err,
                Some(json!({ "method": "dom.rect", "params": { "selector": "#missing" } })),
            )
            .await
        });
        line.clear();
        r2.read_line(&mut line).await.unwrap();
        let wire_err: Value = serde_json::from_str(line.trim()).unwrap();
        let err_reply = json!({
            "id": wire_err["id"],
            "ok": false,
            "error": { "code": "NOT_FOUND", "message": "selector not matched" }
        });
        w2.write_all(format!("{err_reply}\n").as_bytes())
            .await
            .unwrap();
        let (status, _, err_resp) = err_task.await.unwrap();
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{err_resp}");
        assert_eq!(err_resp["ok"], json!(false));
        assert_eq!(err_resp["error"]["code"], json!("NOT_FOUND"));
        assert_eq!(err_resp["error"]["message"], json!("selector not matched"));

        // POST /profiles/:id/bus/rpc -> 504 on timeout.
        let (status, _, timeout_resp) = authed(
            "POST",
            &rpc_path,
            Some(json!({ "method": "page.info", "timeout_ms": 40 })),
        )
        .await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{timeout_resp}");
        assert_eq!(timeout_resp["ok"], json!(false));
        assert_eq!(timeout_resp["error"]["code"], json!("TIMEOUT"));

        drop(w1);
        drop(w2);
        drop(r2);
    }

    #[tokio::test]
    async fn input_endpoints_validate_inputs_and_return_deterministic_status_codes() {
        let _serial = crate::migrate::serial();
        let _root = crate::store::test_root("api-input-validation").with_config();

        // Create a stopped profile in active space so we can test 409 vs 404.
        let (status, _, created) = authed(
            "POST",
            "/profiles",
            Some(json!({
                "name": "input-test-profile",
                "fingerprint": { "navigator": { "platform": "Win32" } }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let pid = created["id"].as_str().unwrap().to_string();

        // 400 Bad Request on invalid payloads across all 6 input routes.
        let invalid_cases = [
            ("/profiles/p1/input/move", json!({ "x": 10.0, "y": 20.0, "dpr": 0.0 })),
            ("/profiles/p1/input/move", json!({ "x": 10.0, "y": 20.0, "target_width": -5.0 })),
            ("/profiles/p1/input/click", json!({ "x": 10.0, "y": 20.0, "button": "side" })),
            ("/profiles/p1/input/click", json!({ "x": 10.0, "y": 20.0, "click_count": 0 })),
            ("/profiles/p1/input/click", json!({ "x": 10.0, "y": 20.0, "click_count": 4 })),
            ("/profiles/p1/input/drag", json!({ "from_x": 1.0, "from_y": 2.0, "to_x": 3.0, "to_y": 4.0, "button": "bogus" })),
            ("/profiles/p1/input/type", json!({ "text": "" })),
            ("/profiles/p1/input/key", json!({ "key": "   " })),
            ("/profiles/p1/input/key", json!({ "key": "a", "modifiers": ["Control", ""] })),
            ("/profiles/p1/input/scroll", json!({ "x": 1.0, "y": 2.0, "dx": 0.0, "dy": 120.0, "dpr": -1.0 })),
        ];
        for (path, payload) in invalid_cases {
            let (status, _, body) = authed("POST", path, Some(payload)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "path={path} body={body}");
            assert!(
                body.get("error").and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
                "path={path} body={body}"
            );
        }

        // Valid payloads on unknown profile -> 404 (on supported OS) or 501 (on unsupported OS).
        let expected_unknown = if crate::os_input::is_available() {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::NOT_IMPLEMENTED
        };
        let valid_payloads = [
            ("move", json!({ "x": 100.0, "y": 150.0 })),
            ("click", json!({ "x": 100.0, "y": 150.0, "button": "left", "click_count": 1 })),
            ("drag", json!({ "from_x": 10.0, "from_y": 20.0, "to_x": 90.0, "to_y": 120.0 })),
            ("type", json!({ "text": "hello" })),
            ("key", json!({ "key": "Enter", "modifiers": ["Control"] })),
            ("scroll", json!({ "x": 100.0, "y": 150.0, "dx": 0.0, "dy": 240.0 })),
        ];
        for (action, payload) in &valid_payloads {
            let (status, _, body) = authed(
                "POST",
                &format!("/profiles/does-not-exist/input/{action}"),
                Some(payload.clone()),
            )
            .await;
            assert_eq!(status, expected_unknown, "action={action} body={body}");
        }

        // Valid payloads on existing stopped profile -> 409 PROFILE_NOT_RUNNING (on supported OS).
        if crate::os_input::is_available() {
            for (action, payload) in &valid_payloads {
                let (status, _, body) = authed(
                    "POST",
                    &format!("/profiles/{pid}/input/{action}"),
                    Some(payload.clone()),
                )
                .await;
                assert_eq!(status, StatusCode::CONFLICT, "action={action} body={body}");
                assert_eq!(body["code"], json!("PROFILE_NOT_RUNNING"), "body={body}");
            }
        }

        // Unsupported OS check always returns deterministic 501 JSON.
        let unsupported = resolve_os_input_pid(&pid, false).unwrap_err();
        assert_eq!(unsupported.0, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(unsupported.1["code"], json!("OS_INPUT_UNSUPPORTED"));
    }
}
