// What the machine's GPU can actually do, and which library fingerprints it
// can wear without contradicting itself.
//
// Why this exists
// ---------------
// The core replaces the WebGL extension list with the profile's — that is the
// point of the profile. What it cannot do is make an extension WORK. So a
// profile listing WEBGL_compressed_texture_astc on a machine whose driver has
// no ASTC produces a page that reads:
//
//     gl.getSupportedExtensions()          -> [... "WEBGL_compressed_texture_astc" ...]
//     gl.getExtension("WEBGL_compressed_texture_astc")  -> null
//
// The list says yes and the object says no. That is not a weak spoof, it is a
// self-contradiction, and it costs a detector two calls with no permission, no
// timing and no baseline. Anti-fraud vendors check exactly this pair because
// it is the cheapest way to catch a rewritten list.
//
// Hence: find out what the host really supports, once, and keep profiles that
// need more than that away from the user — silently when a profile is picked
// for them, loudly when they pick one themselves.
//
// How the answer is obtained
// --------------------------
// From the core itself, over DevTools, on a throwaway user data dir. Not from
// this launcher's own webview: on macOS that is WebKit and on Linux WebKitGTK,
// and their extension names and coverage differ from ANGLE's. The only
// authoritative answer is the engine that will actually run the profile.
//
// The result is cached against the engine version, because a Chromium bump can
// change ANGLE and with it the list.
//
// One probe at a time, under one deadline; a failed one is not repeated in the
// same run, and nothing in the UI waits on it for more than a second.

use crate::{runtime, store};
use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

/// Start, port and answer together; past it the engine is killed. Nothing
/// waits on it, so a cold start on a slow disk still fits.
const PROBE_DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HostGlCaps {
    /// UNMASKED_RENDERER_WEBGL of the host, for display in the warning.
    pub renderer: String,
    pub vendor: String,
    pub webgl1: Vec<String>,
    pub webgl2: Vec<String>,
    /// GPUAdapter.features of the host. `None` means NEVER PROBED — a cache
    /// written before this field existed — and must not be read as "this
    /// machine supports nothing": that turned every profile that names a
    /// feature into a red incompatibility notice at once. `Some([])` is a
    /// machine that was asked and has no adapter, which is a real answer.
    #[serde(default)]
    pub webgpu: Option<Vec<String>>,
    /// `GPUAdapter.info.vendor` of the host (e.g. `"amd"`, `"nvidia"`, `"intel"`, `"apple"`).
    #[serde(default)]
    pub webgpu_vendor: Option<String>,
    /// `GPUAdapter.info.architecture` of the host (e.g. `"gcn-5"`, `"pascal"`, `"metal-3"`).
    #[serde(default)]
    pub webgpu_architecture: Option<String>,
    /// `GPUAdapter.info.subgroupMinSize` of the host adapter.
    #[serde(default)]
    pub webgpu_subgroup_min_size: Option<u32>,
    /// `GPUAdapter.info.subgroupMaxSize` of the host adapter.
    #[serde(default)]
    pub webgpu_subgroup_max_size: Option<u32>,
    /// Observed hardware `@builtin(subgroup_size)` from a WGSL compute shader
    /// when the host adapter exposes `"subgroups"` (e.g. 32 on NVIDIA vs 64 on AMD GCN).
    #[serde(default)]
    pub webgpu_compute_subgroup_size: Option<u32>,
    /// Engine build the probe ran against; a mismatch re-probes.
    pub engine_version: String,
}

/// What a fingerprint would ask of this machine that the machine cannot give.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Compat {
    /// False on any hard self-contradiction: missing WebGL/WebGPU capabilities,
    /// a software host claiming hardware, or a WebGPU `subgroup_mismatch`.
    /// `vendor_mismatch` is surfaced separately as an advisory/ranking signal so
    /// cross-vendor templates that still match wave size remain usable as a
    /// fallback while host-aware selection strictly prefers same-vendor first.
    pub compatible: bool,
    /// Extensions the profile declares for WebGL1 that the host lacks.
    pub missing_webgl1: Vec<String>,
    pub missing_webgl2: Vec<String>,
    /// WebGPU features the profile claims that the host adapter lacks. The
    /// engine narrows the reported set to what is really there, so the profile
    /// runs — it just reports a shorter list than the device it names would.
    #[serde(default)]
    pub missing_webgpu: Vec<String>,
    /// True when this computer renders WebGL in software (SwiftShader, llvmpipe, …)
    /// while the profile claims a hardware GPU — shader-math probes catch the
    /// mismatch even when every declared extension is supported.
    #[serde(default)]
    pub software_host: bool,
    /// True when the host's observed WebGPU compute `@builtin(subgroup_size)`
    /// (or exact `subgroupMinSize == subgroupMaxSize` fallback) falls outside the
    /// template's `webgpu.subgroupMinSize..=subgroupMaxSize` range — e.g. claiming
    /// NVIDIA Wave32 (`32..=32`) on an AMD Wave64 (`64`) host. Marks `compatible = false`.
    #[serde(default)]
    pub subgroup_mismatch: bool,
    /// Advisory flag: true when the host has a non-empty, non-software
    /// `webgpu_vendor` (e.g. `amd`, `nvidia`, `intel`, `apple`) and the template's
    /// `webgpu.vendor` or WebGL vendor disagrees with it. Does not set
    /// `compatible = false` on its own, but host-aware template selection prefers
    /// `!vendor_mismatch` (Tier 1) before falling back to cross-vendor templates.
    #[serde(default)]
    pub vendor_mismatch: bool,
    /// True when the template is compatible with no subgroup mismatch AND either
    /// matches the host's non-empty `webgpu_architecture` (ASCII case-insensitive)
    /// or claims a fixed subgroup size matching the host's observed/fixed subgroup
    /// size (`tpl_min == tpl_max == host_sg`). Host-aware template selection
    /// prefers Tier 0 (`arch_exact`) before wider same-vendor range matches.
    #[serde(default)]
    pub arch_exact: bool,
    /// The profile's own GPU string, so the UI can say "this is a Mali profile
    /// on an Apple GPU" without a second lookup.
    pub profile_renderer: String,
}

fn cache_path() -> Result<std::path::PathBuf> {
    Ok(store::settings_path()?
        .parent()
        .ok_or_else(|| anyhow!("no config dir"))?
        .join("host-gl-caps.json"))
}

/// The cache file. Format 3 prevented caching a failed adapter request as
/// "no WebGPU" (#174); format 4 adds WebGPU adapter info and observed compute
/// `@builtin(subgroup_size)` (#5); older records are asked again.
#[derive(Serialize, Deserialize)]
struct Disk {
    #[serde(default)]
    format: u32,
    /// runtime::engine_build() of the engine that answered.
    #[serde(default)]
    engine_build: String,
    #[serde(flatten)]
    caps: HostGlCaps,
}

const DISK_FORMAT: u32 = 4;

/// Whether an answer is kept for later runs. A machine without WebGPU is an
/// answer; no WebGL, an unasked WebGPU, a poisoned Metal empty-adapter record,
/// or another engine build is not.
fn worth_keeping(caps: &HostGlCaps, engine: &str) -> bool {
    let has_gl = caps.webgl1.iter().any(|s| !s.trim().is_empty());
    let poisoned_metal =
        caps.renderer.contains("Metal Renderer") && caps.webgpu.as_ref().is_some_and(Vec::is_empty);
    has_gl && caps.webgpu.is_some() && !poisoned_metal && caps.engine_version == engine
}

fn read_disk(text: &str, engine: &str, build: &str) -> Option<HostGlCaps> {
    let disk: Disk = serde_json::from_str(text).ok()?;
    (disk.format == DISK_FORMAT && disk.engine_build == build && worth_keeping(&disk.caps, engine))
        .then_some(disk.caps)
}

/// Fast cache reader for non-blocking API callers: prefers an exact match for
/// the installed engine version/build, and otherwise accepts any valid
/// current-format cache record so API requests stay instant before a re-probe.
fn read_disk_cached(text: &str, engine: &str, build: &str) -> Option<HostGlCaps> {
    if let Some(exact) = read_disk(text, engine, build) {
        return Some(exact);
    }
    let disk: Disk = serde_json::from_str(text).ok()?;
    let has_gl = disk.caps.webgl1.iter().any(|s| !s.trim().is_empty());
    let poisoned_metal = disk.caps.renderer.contains("Metal Renderer")
        && disk.caps.webgpu.as_ref().is_some_and(Vec::is_empty);
    (disk.format == DISK_FORMAT && has_gl && disk.caps.webgpu.is_some() && !poisoned_metal)
        .then_some(disk.caps)
}

/// Remove a corrupt or obsolete (`format < DISK_FORMAT`) cache file so future
/// calls do not repeatedly parse garbage; preserves newer-format caches.
fn prune_corrupt_cache_file(path: &Path, text: &str) {
    let should_remove = match serde_json::from_str::<Disk>(text) {
        Ok(d) => d.format < DISK_FORMAT,
        Err(_) => true,
    };
    if should_remove {
        let _ = std::fs::remove_file(path);
    }
}

fn read_cache_file(path: &Path, engine: &str, build: &str, allow_stale_build: bool) -> Option<HostGlCaps> {
    let text = std::fs::read_to_string(path).ok()?;
    let hit = if allow_stale_build {
        read_disk_cached(&text, engine, build)
    } else {
        read_disk(&text, engine, build)
    };
    if hit.is_none() {
        prune_corrupt_cache_file(path, &text);
    }
    hit
}

fn write_disk_cache(path: &Path, disk: &Disk) -> Result<()> {
    let text = serde_json::to_string_pretty(disk)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    std::fs::write(&tmp, text)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn cached_for(engine: &str, build: &str) -> Option<HostGlCaps> {
    let path = cache_path().ok()?;
    read_cache_file(&path, engine, build, false)
}

/// Read the cached `HostGlCaps` without launching the engine or waiting on a
/// live probe. Checks the in-process memo first, then `host-gl-caps.json`.
pub fn cached_host_caps() -> Option<HostGlCaps> {
    #[cfg(test)]
    if !store::test_config_set() {
        return None;
    }
    let engine = runtime::engine_version().unwrap_or_default();
    let build = runtime::engine_build().unwrap_or_default();
    let key = format!("{engine}+{build}");
    if let Ok(memo) = flight().0.try_lock() {
        if memo.engine == key {
            if let Some(Ok(caps)) = &memo.answer {
                return Some(caps.clone());
            }
        }
    }
    let path = cache_path().ok()?;
    read_cache_file(&path, &engine, &build, true)
}

/// The JS the probe runs. Kept here rather than in a file so there is nothing
/// to ship and nothing to get out of step with the struct above.
const PROBE_JS: &str = r#"(async () => {
  const c1 = document.createElement('canvas').getContext('webgl');
  const c2 = document.createElement('canvas').getContext('webgl2');
  const name = (g) => {
    if (!g) return '';
    const d = g.getExtension('WEBGL_debug_renderer_info');
    return d ? String(g.getParameter(d.UNMASKED_RENDERER_WEBGL)) : '';
  };
  const vend = (g) => {
    if (!g) return '';
    const d = g.getExtension('WEBGL_debug_renderer_info');
    return d ? String(g.getParameter(d.UNMASKED_VENDOR_WEBGL)) : '';
  };
  // No API or no adapter is an empty list, a real answer; a throw, a hang or a
  // page off a secure context (no navigator.gpu on any machine) is null: not asked.
  let webgpu = isSecureContext ? [] : null;
  let webgpu_vendor = null;
  let webgpu_architecture = null;
  let webgpu_subgroup_min_size = null;
  let webgpu_subgroup_max_size = null;
  let webgpu_compute_subgroup_size = null;
  let adapter = null;
  try {
    // A GPU channel that failed or restarted also gives no adapter: ask again.
    for (let i = 0; navigator.gpu && webgpu && i < 3; i++) {
      if (i) await new Promise((r) => setTimeout(r, 1000));
      const late = new Promise((_, no) => setTimeout(() => no(new Error('late')), 5000));
      const a = await Promise.race([navigator.gpu.requestAdapter(), late]);
      if (a) { adapter = a; webgpu = [...a.features].sort(); break; }
    }
  } catch (e) { webgpu = null; adapter = null; }
  if (adapter) {
    try {
      const info = adapter.info || null;
      if (info) {
        if (typeof info.vendor === 'string' && info.vendor) webgpu_vendor = info.vendor;
        if (typeof info.architecture === 'string' && info.architecture) webgpu_architecture = info.architecture;
        if (typeof info.subgroupMinSize === 'number' && info.subgroupMinSize > 0) webgpu_subgroup_min_size = info.subgroupMinSize;
        if (typeof info.subgroupMaxSize === 'number' && info.subgroupMaxSize > 0) webgpu_subgroup_max_size = info.subgroupMaxSize;
      }
    } catch (_) {}
    if (adapter.features && adapter.features.has('subgroups')) {
      let dev = null;
      let timer = null;
      try {
        const deadline = new Promise((_, no) => {
          timer = setTimeout(() => no(new Error('subgroup-timeout')), 3000);
        });
        const run = (async () => {
          dev = await adapter.requestDevice({ requiredFeatures: ['subgroups'] });
          const code = 'enable subgroups; @group(0) @binding(0) var<storage, read_write> o: array<atomic<u32>, 1>; @compute @workgroup_size(64) fn main(@builtin(subgroup_size) s: u32) { atomicOr(&o[0], s); }';
          const mod = dev.createShaderModule({ code });
          const pipe = dev.createComputePipeline({
            layout: 'auto',
            compute: { module: mod, entryPoint: 'main' },
          });
          const out = dev.createBuffer({ size: 4, usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC });
          const read = dev.createBuffer({ size: 4, usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ });
          const bg = dev.createBindGroup({
            layout: pipe.getBindGroupLayout(0),
            entries: [{ binding: 0, resource: { buffer: out } }],
          });
          const enc = dev.createCommandEncoder();
          const pass = enc.beginComputePass();
          pass.setPipeline(pipe);
          pass.setBindGroup(0, bg);
          pass.dispatchWorkgroups(1);
          pass.end();
          enc.copyBufferToBuffer(out, 0, read, 0, 4);
          dev.queue.submit([enc.finish()]);
          await read.mapAsync(GPUMapMode.READ);
          const v = new Uint32Array(read.getMappedRange())[0];
          read.unmap();
          out.destroy();
          read.destroy();
          return v > 0 ? v : null;
        })();
        run.catch(() => {});
        webgpu_compute_subgroup_size = await Promise.race([run, deadline]);
      } catch (_) {
        webgpu_compute_subgroup_size = null;
      } finally {
        if (timer !== null) clearTimeout(timer);
        try { if (dev) dev.destroy(); } catch (_) {}
      }
    }
  }
  return JSON.stringify({
    renderer: name(c2) || name(c1),
    vendor: vend(c2) || vend(c1),
    webgl1: c1 ? c1.getSupportedExtensions() : [],
    webgl2: c2 ? c2.getSupportedExtensions() : [],
    webgpu,
    webgpu_vendor,
    webgpu_architecture,
    webgpu_subgroup_min_size,
    webgpu_subgroup_max_size,
    webgpu_compute_subgroup_size,
  });
})()"#;

/// The page's DevTools socket, once the engine has opened its port.
async fn page_socket(http: &reqwest::Client, port: u16) -> Option<String> {
    let url = format!("http://127.0.0.1:{port}/json/list");
    let list: Value = http.get(url).send().await.ok()?.json().await.ok()?;
    let page = list.as_array()?.iter().find(|t| t["type"] == "page")?;
    page["webSocketDebuggerUrl"].as_str().map(str::to_string)
}

/// Runs PROBE_JS in the engine on `port`. Unbounded on its own: the caller's
/// deadline covers the port, the socket and the answer together.
async fn evaluate_in_core(port: u16) -> Result<String> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()?;
    // Poll rather than sleep a fixed amount: a fast machine is not a wait.
    let ws_url = loop {
        if let Some(u) = page_socket(&http, port).await {
            break u;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };

    let (mut socket, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .context("connect to the core's debugging port")?;
    let msg = json!({
        "id": 1,
        "method": "Runtime.evaluate",
        "params": {
            "expression": PROBE_JS,
            "returnByValue": true,
            // The probe is async now: WebGPU only answers through a promise.
            "awaitPromise": true,
        },
    });
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(msg.to_string()))
        .await?;
    // A closed socket ends the wait; the old loop spun on it until its deadline.
    while let Some(msg) = socket.next().await {
        let tokio_tungstenite::tungstenite::Message::Text(text) = msg? else {
            continue;
        };
        let v: Value = serde_json::from_str(&text)?;
        if v["id"] == 1 {
            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                return Err(anyhow!("probe CDP error: {err}"));
            }
            if let Some(exc) = v["result"].get("exceptionDetails").filter(|e| !e.is_null()) {
                let text = exc["text"].as_str().unwrap_or("exception");
                return Err(anyhow!("probe JS exception: {text}"));
            }
            return v["result"]["result"]["value"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| anyhow!("probe returned no value"));
        }
    }
    Err(anyhow!("the engine closed the debugging connection"))
}

/// This run's answer, for the engine build it was asked of.
#[derive(Default)]
struct Memo {
    engine: String,
    answer: Option<Result<HostGlCaps, String>>,
    /// True once `ask()` actually ran in this process for `engine`, so a driver
    /// that writes zero shader cache files does not cause repeated probes.
    probed: bool,
}

/// One probe at a time: the lock is held through it.
#[derive(Default)]
struct Flight(tokio::sync::Mutex<Memo>);

impl Flight {
    #[cfg(test)]
    async fn answer<A, Fut>(
        &self,
        force: bool,
        engine: &str,
        disk: impl FnOnce() -> Option<HostGlCaps>,
        ask: A,
    ) -> Result<HostGlCaps>
    where
        A: FnOnce() -> Fut,
        Fut: Future<Output = Result<HostGlCaps>>,
    {
        self.answer_with_cache(force, engine, disk, || true, ask).await
    }

    async fn answer_with_cache<A, Fut>(
        &self,
        force: bool,
        engine: &str,
        disk: impl FnOnce() -> Option<HostGlCaps>,
        cache_ready: impl FnOnce() -> bool,
        ask: A,
    ) -> Result<HostGlCaps>
    where
        A: FnOnce() -> Fut,
        Fut: Future<Output = Result<HostGlCaps>>,
    {
        // A second caller waits here and reads the first one's answer.
        let mut memo = self.0.lock().await;
        let ours = memo.engine == engine;
        let shader_ok = cache_ready();
        if !force && ours {
            match &memo.answer {
                Some(Ok(caps)) if shader_ok || memo.probed => return Ok(caps.clone()),
                // Cached from disk earlier in this run, but shader cache is
                // missing/empty: run the engine once to harvest shader caches.
                Some(Ok(_)) => {}
                Some(Err(why)) => {
                    if shader_ok {
                        if let Some(hit) = disk() {
                            *memo = Memo {
                                engine: engine.to_string(),
                                answer: Some(Ok(hit.clone())),
                                probed: false,
                            };
                            return Ok(hit);
                        }
                    }
                    return Err(anyhow!("the GPU check failed earlier in this run: {why}"));
                }
                None => {}
            }
        }
        let mut fallback_hit: Option<HostGlCaps> = None;
        if !force {
            if let Some(hit) = disk() {
                if shader_ok {
                    *memo = Memo {
                        engine: engine.to_string(),
                        answer: Some(Ok(hit.clone())),
                        probed: false,
                    };
                    return Ok(hit);
                }
                fallback_hit = Some(hit);
            }
        }
        let got = ask().await;
        let had_good = ours && matches!(memo.answer, Some(Ok(_)));
        match got {
            Ok(caps) => {
                *memo = Memo {
                    engine: engine.to_string(),
                    answer: Some(Ok(caps.clone())),
                    probed: true,
                };
                Ok(caps)
            }
            // A failed re-check keeps the good answer it was meant to refresh.
            Err(e) if had_good => {
                memo.probed = true;
                if !force {
                    if let Some(Ok(caps)) = &memo.answer {
                        return Ok(caps.clone());
                    }
                }
                Err(e)
            }
            Err(e) => {
                if let Some(hit) = fallback_hit {
                    *memo = Memo {
                        engine: engine.to_string(),
                        answer: Some(Ok(hit.clone())),
                        probed: true,
                    };
                    return Ok(hit);
                }
                *memo = Memo {
                    engine: engine.to_string(),
                    answer: Some(Err(format!("{e:#}"))),
                    probed: true,
                };
                Err(e)
            }
        }
    }
}

fn flight() -> &'static Flight {
    static F: OnceLock<Flight> = OnceLock::new();
    F.get_or_init(Flight::default)
}

/// Ask the engine what this machine supports. Cached; a failure is remembered
/// for the run (an Err at once, so the UI stops waiting); `force` re-asks.
/// Re-probes once when `host-gl-caps.json` matches the installed engine build
/// but `gpu-shader-cache/` is missing, empty, or stale.
pub async fn probe(force: bool) -> Result<HostGlCaps> {
    let engine = runtime::engine_version().unwrap_or_default();
    let build = runtime::engine_build().unwrap_or_default();
    let Some(binary) = runtime::binary_path().ok().filter(|b| b.exists()) else {
        // Not remembered: the engine may finish installing later in this run.
        return cached_for(&engine, &build)
            .filter(|_| !force)
            .ok_or_else(|| anyhow!("engine is not installed yet"));
    };
    // None starts while an install replaces the engine (not remembered either);
    // an install waits for one under way, held through the answer.
    let Some(_engine_use) = runtime::engine_use() else {
        return cached_for(&engine, &build).filter(|_| !force).ok_or_else(|| anyhow!("{}", runtime::UPDATING));
    };
    let key = format!("{engine}+{build}");
    flight()
        .answer_with_cache(
            force,
            &key,
            || cached_for(&engine, &build),
            || shader_cache_ready(&engine, &build),
            || ask_engine(&binary, &engine, &build),
        )
        .await
}

/// Spawn a non-blocking background `probe(false)` if the engine binary exists
/// and no background probe is already running (nor already settled for this
/// engine build with a ready shader cache). Safe to call from sync or async code.
pub fn spawn_background_probe() -> bool {
    if !runtime::binary_path().is_ok_and(|p| p.exists()) {
        return false;
    }
    let engine = runtime::engine_version().unwrap_or_default();
    let build = runtime::engine_build().unwrap_or_default();
    let key = format!("{engine}+{build}");
    if let Ok(memo) = flight().0.try_lock() {
        if memo.engine == key && memo.answer.is_some() {
            let needs_reharvest = matches!(memo.answer, Some(Ok(_)))
                && !memo.probed
                && !shader_cache_ready(&engine, &build);
            if !needs_reharvest {
                return false;
            }
        }
    }
    static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
    if IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return false;
    }
    let fut = async {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _clear = Clear;
        if let Err(e) = probe(false).await {
            eprintln!("[gpu_caps] background probe skipped: {e}");
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        tauri::async_runtime::spawn(fut);
    }
    true
}

/// Clean Chromium/Dawn GPU shader cache directories relative to a profile
/// user-data dir. Contains only compiled shader/pipeline blobs (zero cookies,
/// history, local storage, or session state).
pub const SHADER_CACHE_SUBDIRS: &[&str] = &[
    "GPUPersistentCache",
    "Default/DawnWebGPUCache",
    "Default/DawnGraphiteCache",
    "Default/GPUCache",
];

pub const SHADER_CACHE_META_FILE: &str = "meta.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShaderCacheMeta {
    pub engine_version: String,
    pub engine_build: String,
}

/// Join a slash-separated relative cache path onto `base` using native separators.
pub fn join_rel(base: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(base.to_path_buf(), |p, seg| p.join(seg))
}

/// True when `cache_dir` already holds a harvested shader cache matching
/// `(engine_version, engine_build)` with at least one non-empty cache subdir.
pub fn shader_cache_ready_in(
    cache_dir: &Path,
    engine_version: &str,
    engine_build: &str,
) -> bool {
    let Ok(text) = std::fs::read_to_string(cache_dir.join(SHADER_CACHE_META_FILE)) else {
        return false;
    };
    let Ok(meta) = serde_json::from_str::<ShaderCacheMeta>(&text) else {
        return false;
    };
    if meta.engine_version != engine_version || meta.engine_build != engine_build {
        return false;
    }
    SHADER_CACHE_SUBDIRS
        .iter()
        .any(|rel| dir_has_files(&join_rel(cache_dir, rel)))
}

fn shader_cache_ready(engine_version: &str, engine_build: &str) -> bool {
    #[cfg(test)]
    if !store::test_config_set() {
        return true;
    }
    store::gpu_shader_cache_dir()
        .map(|dir| shader_cache_ready_in(&dir, engine_version, engine_build))
        .unwrap_or(false)
}

fn dir_has_files(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        if store::is_os_litter(&entry.file_name()) {
            continue;
        }
        let p = entry.path();
        if p.is_file() {
            return true;
        }
        if p.is_dir() && dir_has_files(&p) {
            return true;
        }
    }
    false
}

fn copy_shader_tree(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        if store::is_os_litter(&entry.file_name()) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_shader_tree(&from, &to)?;
        } else if ty.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Harvest ONLY clean GPU/Dawn shader cache subdirs from a probe scratch dir
/// into `cache_dir`, tagged with `meta.json` (`{ engine_version, engine_build }`).
/// Never copies cookies, history, preferences, or session files. Returns the
/// number of harvested cache subdirs; returns `Ok(0)` without touching an
/// existing cache when no shader cache files are present.
pub fn harvest_shader_cache_into(
    scratch: &Path,
    cache_dir: &Path,
    engine_version: &str,
    engine_build: &str,
) -> Result<usize> {
    let present: Vec<&str> = SHADER_CACHE_SUBDIRS
        .iter()
        .copied()
        .filter(|rel| dir_has_files(&join_rel(scratch, rel)))
        .collect();
    if present.is_empty() {
        return Ok(0);
    }
    let parent = cache_dir
        .parent()
        .ok_or_else(|| anyhow!("shader cache dir has no parent"))?;
    std::fs::create_dir_all(parent)?;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = parent.join(format!(
        ".gpu-shader-cache-incoming-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&staging);
    let result = (|| -> Result<usize> {
        std::fs::create_dir_all(&staging)?;
        let mut copied = 0usize;
        for rel in &present {
            let src = join_rel(scratch, rel);
            let dst = join_rel(&staging, rel);
            if copy_shader_tree(&src, &dst).is_ok() {
                copied += 1;
            }
        }
        if copied == 0 {
            return Ok(0);
        }
        let meta = ShaderCacheMeta {
            engine_version: engine_version.to_string(),
            engine_build: engine_build.to_string(),
        };
        std::fs::write(
            staging.join(SHADER_CACHE_META_FILE),
            serde_json::to_string_pretty(&meta)?,
        )?;
        let _ = std::fs::remove_dir_all(cache_dir);
        std::fs::rename(&staging, cache_dir)?;
        Ok(copied)
    })();
    if result.is_err() || matches!(result, Ok(0)) {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

fn try_harvest_shader_cache(scratch: &Path, engine: &str, build: &str) {
    #[cfg(test)]
    if !store::test_config_set() {
        return;
    }
    if let Ok(cache_dir) = store::gpu_shader_cache_dir() {
        let _ = harvest_shader_cache_into(scratch, &cache_dir, engine, build);
    }
}

async fn ask_engine(binary: &Path, engine: &str, build: &str) -> Result<HostGlCaps> {
    let raw = run_probe_for(binary, PROBE_DEADLINE, engine, build).await?;
    let caps = parse_answer(&raw, engine)?;
    // A cache that cannot be written costs a probe next run, not this answer.
    if let (true, Ok(path)) = (worth_keeping(&caps, engine), cache_path()) {
        let disk = Disk { format: DISK_FORMAT, engine_build: build.to_string(), caps: caps.clone() };
        let _ = write_disk_cache(&path, &disk);
    }
    Ok(caps)
}

/// The probe's JSON as caps. No WebGL at all is a failure, not an answer.
fn parse_answer(raw: &str, engine: &str) -> Result<HostGlCaps> {
    let parsed: Value = serde_json::from_str(raw)?;
    let list = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let opt_str = |key: &str| -> Option<String> {
        parsed[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let opt_u32 = |key: &str| -> Option<u32> {
        parsed[key]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
    };
    let renderer = parsed["renderer"].as_str().unwrap_or_default().to_string();
    // null: the adapter request threw or hung, which says nothing of the machine.
    // Neither does none on a Metal GPU: Chrome's WebGPU runs on every one (#174).
    let webgpu = parsed["webgpu"]
        .is_array()
        .then(|| list(&parsed["webgpu"]))
        .filter(|w| !w.is_empty() || !renderer.contains("Metal Renderer"));
    let (
        webgpu_vendor,
        webgpu_architecture,
        webgpu_subgroup_min_size,
        webgpu_subgroup_max_size,
        webgpu_compute_subgroup_size,
    ) = if webgpu.is_some() {
        let (sg_min, sg_max) = match (opt_u32("webgpu_subgroup_min_size"), opt_u32("webgpu_subgroup_max_size")) {
            (Some(mn), Some(mx)) if mn > mx => (None, None),
            pair => pair,
        };
        (
            opt_str("webgpu_vendor"),
            opt_str("webgpu_architecture"),
            sg_min,
            sg_max,
            opt_u32("webgpu_compute_subgroup_size"),
        )
    } else {
        (None, None, None, None, None)
    };
    let caps = HostGlCaps {
        renderer,
        vendor: parsed["vendor"].as_str().unwrap_or_default().to_string(),
        webgl1: list(&parsed["webgl1"]),
        webgl2: list(&parsed["webgl2"]),
        webgpu,
        webgpu_vendor,
        webgpu_architecture,
        webgpu_subgroup_min_size,
        webgpu_subgroup_max_size,
        webgpu_compute_subgroup_size,
        engine_version: engine.to_string(),
    };
    if caps.webgl1.is_empty() {
        anyhow::bail!("the engine reported no WebGL at all");
    }
    Ok(caps)
}

/// A user data dir no other probe shares: two engines on one dir hand off to
/// each other, and one probe's cleanup pulled the dir from under the other.
fn scratch_dir() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("shardx-glcaps-{}-{n}", std::process::id()))
}

/// One engine start, bounded by `deadline`. Harvests clean GPU/Dawn shader
/// caches before removing the scratch dir so fresh profiles skip cold compilation.
async fn run_probe_for(binary: &Path, deadline: Duration, engine: &str, build: &str) -> Result<String> {
    let scratch = scratch_dir();
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch)?;
    let out = run_engine(binary, &scratch, deadline).await;
    if out.is_ok() {
        try_harvest_shader_cache(&scratch, engine, build);
    }
    remove_scratch(&scratch).await;
    out
}

#[cfg(test)]
async fn run_probe(binary: &Path, deadline: Duration) -> Result<String> {
    let (engine, build) = if store::test_config_set() {
        (
            runtime::engine_version().unwrap_or_default(),
            runtime::engine_build().unwrap_or_default(),
        )
    } else {
        (String::new(), String::new())
    };
    run_probe_for(binary, deadline, &engine, &build).await
}

async fn run_engine(binary: &Path, scratch: &Path, deadline: Duration) -> Result<String> {
    // A free port from the OS rather than a fixed one: the user may well have
    // profiles running, and a collision here would read their browser instead
    // of ours.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        l.local_addr()?.port()
    };

    // A page, not about:blank.  WebGPU is [SecureContext] and about:blank is
    // an opaque origin, so navigator.gpu is simply not there and the probe
    // recorded "this machine has no WebGPU adapter" -- which then stuck in the
    // cache and made every preset show a GPU mismatch.  A file:// URL is
    // potentially trustworthy, so the same probe answers with the real
    // adapter.  WebGL never needed this; it has no secure-context rule.
    let probe_page = scratch.join("probe.html");
    std::fs::write(&probe_page, "<!doctype html><title>gl</title>")?;

    let mut cmd = tokio::process::Command::new(&binary);
    cmd.arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", scratch.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        // Off-screen rather than headless: headless can fall back to a
        // software rasteriser, and a software rasteriser's extension list is
        // not the one the user's profiles will run against.
        .arg("--window-position=-32000,-32000")
        .arg("--window-size=200,200")
        .arg(format!("file://{}", probe_page.display()))
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0); // its own group, so the kill below takes its helpers too
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = cmd.spawn().context("start the engine for a GPU probe")?;
    let pid = child.id();

    let answer = tokio::time::timeout(deadline, async {
        tokio::select! {
            r = evaluate_in_core(port) => r,
            // No display, a crash, a refused sandbox: not worth the deadline.
            st = child.wait() => Err(match st {
                Ok(st) => anyhow!("the engine quit before it answered ({st})"),
                Err(e) => anyhow!("the engine quit before it answered ({e})"),
            }),
        }
    })
    .await
    .unwrap_or_else(|_| Err(anyhow!("the engine did not answer within {deadline:?}")));
    kill_tree(&mut child, pid).await;
    answer
}

/// The engine and its helpers, not just the process we started.
async fn kill_tree(child: &mut tokio::process::Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        // SAFETY: a signal to the group the engine leads (process_group(0)).
        unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
    }
    #[cfg(windows)]
    if let (Some(pid), Some(_)) = (pid, child.id()) {
        // /T walks the tree from the live browser, so before the kill below.
        let _ = tokio::task::spawn_blocking(move || {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .creation_flags(0x0800_0000)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
        })
        .await;
    }
    let _ = child.kill().await;
}

/// Windows keeps the files locked a moment after the processes end.
async fn remove_scratch(dir: &Path) {
    for _ in 0..20 {
        if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Software WebGL/WebGPU rasterizers whose shader-math / timing signatures contradict
/// any hardware GPU claim (`cpu_gmath` -> `SPOOFED`).
pub fn is_software_renderer(renderer: &str) -> bool {
    let r = renderer.to_ascii_lowercase();
    r.contains("swiftshader")
        || r.contains("llvmpipe")
        || r.contains("lavapipe")
        || r.contains("softpipe")
        || r.contains("swrast")
        || r.contains("osmesa")
        || r.contains("software rasterizer")
        || r.contains("apple software renderer")
        || r.contains("microsoft basic render driver")
}

/// Canonical hardware GPU vendor name from either `GPUAdapter.info.vendor`
/// (e.g. `"amd"`, `"nvidia"`, `"intel"`, `"apple"`) or a WebGL vendor/renderer
/// string (e.g. `"Google Inc. (NVIDIA Corporation)"`, `"ANGLE (AMD, ...)"`).
/// Returns `None` for empty strings and software/virtual adapters (SwiftShader,
/// llvmpipe, Microsoft Basic Render Driver, generic `"Google Inc."`).
pub fn canonical_gpu_vendor(raw: &str) -> Option<&'static str> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || is_software_renderer(&s) {
        return None;
    }
    let has_word = |w: &str| {
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == w)
    };
    if has_word("amd")
        || has_word("radeon")
        || has_word("ati")
        || s.contains("advanced micro devices")
    {
        return Some("amd");
    }
    if has_word("nvidia") || has_word("geforce") || has_word("quadro") {
        return Some("nvidia");
    }
    if has_word("intel") {
        return Some("intel");
    }
    if has_word("apple") {
        return Some("apple");
    }
    if has_word("arm") || has_word("mali") {
        return Some("arm");
    }
    if has_word("qualcomm") || has_word("adreno") {
        return Some("qualcomm");
    }
    if has_word("imagination") || has_word("powervr") || has_word("imgtec") {
        return Some("imgtec");
    }
    if has_word("samsung") || has_word("xclipse") {
        return Some("samsung");
    }
    None
}

/// Host's effective hardware WebGPU subgroup size: prefers the actual observed
/// compute `@builtin(subgroup_size)`, falling back to `subgroupMinSize` when
/// the adapter advertises a fixed size (`subgroupMinSize == subgroupMaxSize`).
fn host_subgroup_size(caps: &HostGlCaps) -> Option<u32> {
    caps.webgpu_compute_subgroup_size
        .filter(|&s| s > 0)
        .or_else(|| match (caps.webgpu_subgroup_min_size, caps.webgpu_subgroup_max_size) {
            (Some(mn), Some(mx)) if mn > 0 && mn == mx => Some(mn),
            _ => None,
        })
}

/// Which of a fingerprint's declared extensions this machine cannot back.
///
/// Only the direction that matters is checked. A profile that declares FEWER
/// extensions than the host has is fine — the core hides the rest, and a page
/// asking for a hidden one gets null from both the list and getExtension,
/// which is what a device without it looks like. The reverse is the
/// contradiction.
pub fn compat(payload: &Value, caps: &HostGlCaps) -> Compat {
    let host1: BTreeSet<&str> = caps.webgl1.iter().map(String::as_str).collect();
    let host2: BTreeSet<&str> = caps.webgl2.iter().map(String::as_str).collect();
    let declared = |key: &str| -> Vec<String> {
        payload["webgl"][key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let missing_webgl1: Vec<String> = declared("extensions")
        .into_iter()
        .filter(|e| !host1.contains(e.as_str()))
        .collect();
    let missing_webgl2: Vec<String> = declared("extensions_v2")
        .into_iter()
        .filter(|e| !host2.contains(e.as_str()))
        .collect();
    let profile_renderer = payload["webgl"]["renderer"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload["webgl"]["unmasked_renderer"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
        .to_string();
    // The host's own GPU: the engine narrows the list to what this device has
    // here, which is the device's real answer, not a sign of another one (#174).
    let same_gpu = !profile_renderer.is_empty() && profile_renderer == caps.renderer;
    // An unprobed host answers nothing here: it is not evidence about the
    // machine, and treating it as one flags every profile in the library.
    let missing_webgpu: Vec<String> = match caps.webgpu.as_ref() {
        None => Vec::new(),
        Some(_) if same_gpu => Vec::new(),
        Some(host) => {
            let host_gpu: BTreeSet<&str> = host.iter().map(String::as_str).collect();
            payload["webgpu"]["features"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .filter(|f| !host_gpu.contains(f))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        }
    };
    // A software-rendered host claiming a discrete/integrated hardware GPU is
    // caught by shader-math / timing checks even when extension lists match.
    let host_is_software = is_software_renderer(&caps.renderer)
        || is_software_renderer(&caps.vendor)
        || caps.webgpu_vendor.as_deref().is_some_and(is_software_renderer)
        || caps
            .webgpu_architecture
            .as_deref()
            .is_some_and(|a| is_software_renderer(a) || a.trim().eq_ignore_ascii_case("cpu"));
    let profile_claims_hw_webgpu = payload["webgpu"]["vendor"]
        .as_str()
        .and_then(canonical_gpu_vendor)
        .is_some();
    let profile_claims_hw_webgl =
        !profile_renderer.is_empty() && !is_software_renderer(&profile_renderer);
    let software_host = host_is_software && (profile_claims_hw_webgl || profile_claims_hw_webgpu);
    // WebGPU compute `@builtin(subgroup_size)` runs on the real host silicon;
    // claiming a template whose `subgroupMinSize..=subgroupMaxSize` excludes it
    // (e.g. NVIDIA Wave32 `32..=32` on an AMD GCN Wave64 `64` host) is a hard
    // self-contradiction (#5). Templates with `0/0`, negative, non-power-of-2,
    // `< 4`, or inverted `min > max` bounds also contradict real hardware.
    let min_val = payload["webgpu"].get("subgroupMinSize").filter(|v| !v.is_null());
    let max_val = payload["webgpu"].get("subgroupMaxSize").filter(|v| !v.is_null());
    let raw_min = min_val
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let raw_max = max_val
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let tpl_zero_subgroup = matches!((raw_min, raw_max), (Some(0), _) | (_, Some(0)));
    let valid_sg_size = |n: u32| n >= 4 && n.is_power_of_two();
    let tpl_malformed_subgroup = match (min_val, max_val) {
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => !tpl_zero_subgroup,
        (Some(_), Some(_)) => {
            if tpl_zero_subgroup {
                false
            } else {
                match (raw_min, raw_max) {
                    (Some(mn), Some(mx)) => !valid_sg_size(mn) || !valid_sg_size(mx) || mn > mx,
                    _ => true,
                }
            }
        }
    };
    let tpl_claims_subgroups = payload["webgpu"]["features"]
        .as_array()
        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("subgroups")));
    let host_sg = host_subgroup_size(caps);
    let host_has_positive_subgroup = host_sg.is_some()
        || caps.webgpu_subgroup_min_size.is_some_and(|s| s > 0)
        || caps.webgpu_subgroup_max_size.is_some_and(|s| s > 0);
    let subgroup_mismatch = if tpl_malformed_subgroup {
        true
    } else if tpl_zero_subgroup {
        host_has_positive_subgroup || tpl_claims_subgroups
    } else {
        match (host_sg, raw_min, raw_max) {
            (Some(host_sg), Some(tpl_min), Some(tpl_max)) if tpl_min > 0 && tpl_max >= tpl_min => {
                host_sg < tpl_min || host_sg > tpl_max
            }
            _ => false,
        }
    };
    // Hardware vendor comparison: prefer `webgpu_vendor`, falling back to WebGL
    // vendor/renderer on non-WebGPU hosts (e.g. Linux desktop) so same-vendor
    // templates still rank ahead of cross-vendor fallbacks. Never asserted on a
    // software host.
    let host_vendor = if host_is_software {
        None
    } else {
        caps.webgpu_vendor
            .as_deref()
            .and_then(canonical_gpu_vendor)
            .or_else(|| canonical_gpu_vendor(&caps.vendor))
            .or_else(|| canonical_gpu_vendor(&caps.renderer))
    };
    let template_vendor = payload["webgpu"]["vendor"]
        .as_str()
        .and_then(canonical_gpu_vendor)
        .or_else(|| payload["webgl"]["vendor"].as_str().and_then(canonical_gpu_vendor))
        .or_else(|| {
            payload["webgl"]["unmasked_vendor"]
                .as_str()
                .and_then(canonical_gpu_vendor)
        })
        .or_else(|| canonical_gpu_vendor(&profile_renderer));
    let vendor_mismatch = match (host_vendor, template_vendor) {
        (Some(h), Some(t)) => h != t,
        _ => false,
    };
    let compatible = missing_webgl1.is_empty()
        && missing_webgl2.is_empty()
        && missing_webgpu.is_empty()
        && !software_host
        && !subgroup_mismatch;
    let host_arch = caps
        .webgpu_architecture
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let tpl_arch = payload["webgpu"]["architecture"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let arch_matches = matches!(
        (host_arch, tpl_arch),
        (Some(h), Some(t)) if h.eq_ignore_ascii_case(t)
    );
    let subgroup_exact = matches!(
        (host_sg, raw_min, raw_max),
        (Some(sg), Some(mn), Some(mx)) if mn > 0 && mn == mx && mn == sg
    );
    let arch_exact = compatible && !subgroup_mismatch && (arch_matches || subgroup_exact);
    Compat {
        compatible,
        missing_webgl1,
        missing_webgl2,
        missing_webgpu,
        software_host,
        subgroup_mismatch,
        vendor_mismatch,
        arch_exact,
        profile_renderer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> HostGlCaps {
        HostGlCaps {
            renderer: "Apple M3".into(),
            vendor: "Apple".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec![
                "texture-compression-astc".into(),
                "texture-compression-bc".into(),
                "shader-f16".into(),
            ]),
            engine_version: String::new(),
            ..Default::default()
        }
    }

    /// Only the direction that matters is reported: a profile claiming FEWER
    /// features than the host has is not a problem — the engine narrows to the
    /// profile's list and a page sees a shorter one, which is what the claimed
    /// device would report anyway.
    #[test]
    fn only_features_the_host_lacks_are_reported() {
        let payload = serde_json::json!({
            "webgpu": { "features": ["texture-compression-astc", "shader-f16"] }
        });
        let c = compat(&payload, &caps());
        assert!(c.missing_webgpu.is_empty());
        assert!(c.compatible);
    }

    #[test]
    fn a_feature_this_machine_cannot_back_is_named() {
        let payload = serde_json::json!({
            "webgpu": { "features": ["texture-compression-etc2", "subgroups", "shader-f16"] }
        });
        let c = compat(&payload, &caps());
        assert_eq!(c.missing_webgpu, vec!["texture-compression-etc2", "subgroups"]);
        assert!(!c.compatible, "the profile asks for what the machine has not got");
    }

    /// A profile with no list at all keeps the old behaviour — the host's own
    /// features, and nothing to warn about.
    #[test]
    fn a_profile_that_declares_nothing_warns_about_nothing() {
        let c = compat(&serde_json::json!({ "webgpu": {} }), &caps());
        assert!(c.missing_webgpu.is_empty());
    }

    /// A machine with no WebGPU adapter reports an empty list, which must not
    /// read as "supports nothing" and warn about every feature a profile names.
    #[test]
    fn a_machine_without_webgpu_is_not_a_machine_that_supports_nothing() {
        let mut c = caps();
        c.webgpu = Some(Vec::new());
        let payload = serde_json::json!({ "webgpu": { "features": ["shader-f16"] } });
        let out = compat(&payload, &c);
        // It IS reported — the profile claims something this machine cannot
        // show — but the warning names one feature, not the whole list.
        assert_eq!(out.missing_webgpu, vec!["shader-f16"]);
    }

    /// A cache written before the WebGPU probe existed says nothing about the
    /// machine. Reading that silence as "has no features" turned every profile
    /// in the library red at once, on desktop and mobile alike, the day the
    /// library gained feature lists.
    #[test]
    fn an_unprobed_host_warns_about_nothing() {
        let mut c = caps();
        c.webgpu = None;
        let payload = serde_json::json!({
            "webgpu": { "features": ["shader-f16", "texture-compression-etc2"] }
        });
        let out = compat(&payload, &c);
        assert!(out.missing_webgpu.is_empty());
        assert!(out.compatible);
    }

    /// And such a cache is not used at all: the launcher re-asks rather than
    /// keep answering from a record that predates the question.
    #[test]
    fn an_unprobed_cache_is_not_a_cache_hit() {
        let mut c = caps();
        c.webgpu = None;
        let json = serde_json::to_string(&c).unwrap();
        let back: HostGlCaps = serde_json::from_str(&json).unwrap();
        assert!(back.webgpu.is_none(), "the field must survive the round trip");
    }

    fn on_disk(c: &HostGlCaps, format: u32) -> String {
        serde_json::to_string(&Disk { format, engine_build: String::new(), caps: c.clone() }).unwrap()
    }

    /// WebGL without WebGPU (Linux, old GPUs, VMs) is an answer: kept, not
    /// re-asked on every run.
    #[test]
    fn a_machine_without_webgpu_is_kept() {
        let mut c = caps();
        c.webgpu = Some(Vec::new());
        assert_eq!(read_disk(&on_disk(&c, DISK_FORMAT), "", "").unwrap().webgpu, Some(vec![]));
    }

    #[test]
    fn what_is_not_an_answer_is_not_kept() {
        let mut no_gl = caps();
        no_gl.webgl1.clear();
        assert!(read_disk(&on_disk(&no_gl, DISK_FORMAT), "", "").is_none());
        let mut unasked = caps();
        unasked.webgpu = None;
        assert!(read_disk(&on_disk(&unasked, DISK_FORMAT), "", "").is_none());
        assert!(read_disk(&on_disk(&caps(), DISK_FORMAT), "156.0.1.2", "").is_none(), "another Chromium");
        // A record from before the format: its empty WebGPU may be about:blank's.
        assert!(read_disk(&serde_json::to_string(&caps()).unwrap(), "", "").is_none());
        assert!(read_disk(&on_disk(&caps(), DISK_FORMAT), "", "").is_some());
    }

    #[test]
    fn the_probe_tells_no_webgpu_from_unasked_and_no_webgl_is_a_failure() {
        let gl = r#""renderer":"r","vendor":"v","webgl1":["A"],"webgl2":[]"#;
        let none = parse_answer(&format!("{{{gl},\"webgpu\":[]}}"), "e").unwrap();
        assert_eq!(none.webgpu, Some(vec![]));
        assert!(worth_keeping(&none, "e"));
        let unasked = parse_answer(&format!("{{{gl},\"webgpu\":null}}"), "e").unwrap();
        assert_eq!(unasked.webgpu, None);
        assert!(!worth_keeping(&unasked, "e"));
        assert!(parse_answer(r#"{"webgl1":[],"webgl2":[],"webgpu":[]}"#, "e").is_err());
    }

    // Issue #174: an M3 Max as engine 158 reports it, and the library's templates.
    const M3_MAX: &str = "ANGLE (Apple, ANGLE Metal Renderer: Apple M3 Max, Unspecified Version)";
    const M1: &str = "ANGLE (Apple, ANGLE Metal Renderer: Apple M1, Unspecified Version)";
    const RADEON: &str = "ANGLE (AMD, AMD Radeon(TM) 840M Graphics (0x00001114) Direct3D11 vs_5_0 ps_5_0, D3D11)";
    const MESA: &str = "ANGLE (Intel, Mesa Intel(R) UHD Graphics 620 (KBL GT2), OpenGL 4.6 (Core Profile) Mesa 23.2.1)";
    const M3_MAX_WEBGL1: &[&str] = &[
        "ANGLE_instanced_arrays", "EXT_blend_minmax", "EXT_clip_control", "EXT_color_buffer_half_float",
        "EXT_depth_clamp", "EXT_disjoint_timer_query", "EXT_float_blend", "EXT_frag_depth",
        "EXT_polygon_offset_clamp", "EXT_shader_texture_lod", "EXT_texture_compression_bptc",
        "EXT_texture_compression_rgtc", "EXT_texture_filter_anisotropic", "EXT_texture_mirror_clamp_to_edge",
        "EXT_sRGB", "KHR_parallel_shader_compile", "OES_element_index_uint", "OES_fbo_render_mipmap",
        "OES_standard_derivatives", "OES_texture_float", "OES_texture_float_linear", "OES_texture_half_float",
        "OES_texture_half_float_linear", "OES_vertex_array_object", "WEBGL_blend_func_extended",
        "WEBGL_color_buffer_float", "WEBGL_compressed_texture_astc", "WEBGL_compressed_texture_etc",
        "WEBGL_compressed_texture_etc1", "WEBGL_compressed_texture_pvrtc", "WEBGL_compressed_texture_s3tc",
        "WEBGL_compressed_texture_s3tc_srgb", "WEBGL_debug_renderer_info", "WEBGL_debug_shaders",
        "WEBGL_depth_texture", "WEBGL_draw_buffers", "WEBGL_lose_context", "WEBGL_multi_draw",
        "WEBGL_polygon_mode",
    ];
    const M3_MAX_WEBGL2: &[&str] = &[
        "EXT_clip_control", "EXT_color_buffer_float", "EXT_color_buffer_half_float", "EXT_conservative_depth",
        "EXT_depth_clamp", "EXT_disjoint_timer_query_webgl2", "EXT_float_blend", "EXT_polygon_offset_clamp",
        "EXT_render_snorm", "EXT_texture_compression_bptc", "EXT_texture_compression_rgtc",
        "EXT_texture_filter_anisotropic", "EXT_texture_mirror_clamp_to_edge", "EXT_texture_norm16",
        "KHR_parallel_shader_compile", "NV_shader_noperspective_interpolation", "OES_draw_buffers_indexed",
        "OES_sample_variables", "OES_shader_multisample_interpolation", "OES_texture_float_linear",
        "WEBGL_blend_func_extended", "WEBGL_clip_cull_distance", "WEBGL_compressed_texture_astc",
        "WEBGL_compressed_texture_etc", "WEBGL_compressed_texture_etc1", "WEBGL_compressed_texture_pvrtc",
        "WEBGL_compressed_texture_s3tc", "WEBGL_compressed_texture_s3tc_srgb", "WEBGL_debug_renderer_info",
        "WEBGL_debug_shaders", "WEBGL_lose_context", "WEBGL_multi_draw", "WEBGL_polygon_mode",
        "WEBGL_provoking_vertex", "WEBGL_render_shared_exponent", "WEBGL_shader_pixel_local_storage",
        "WEBGL_stencil_texturing",
    ];
    const M3_MAX_WEBGPU: &[&str] = &[
        "atomic-vec2u-min-max", "bgra8unorm-storage", "clip-distances", "core-features-and-limits",
        "depth-clip-control", "depth32float-stencil8", "dual-source-blending", "float32-blendable",
        "float32-filterable", "indirect-first-instance", "primitive-index", "rg11b10ufloat-renderable",
        "shader-f16", "subgroup-size-control", "subgroups", "texture-component-swizzle",
        "texture-compression-astc", "texture-compression-astc-sliced-3d", "texture-compression-bc",
        "texture-compression-bc-sliced-3d", "texture-compression-etc2", "texture-compression-unaligned",
        "texture-formats-tier1", "texture-formats-tier2", "timestamp-query",
    ];

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn m3_max_host(webgpu: Option<Vec<String>>) -> HostGlCaps {
        HostGlCaps {
            renderer: M3_MAX.into(),
            vendor: "Google Inc. (Apple)".into(),
            webgl1: strings(M3_MAX_WEBGL1),
            webgl2: strings(M3_MAX_WEBGL2),
            webgpu,
            engine_version: "158.0.8127.36".into(),
            ..Default::default()
        }
    }

    fn template(renderer: &str, webgl2: &[&str], features: &[&str]) -> Value {
        json!({
            "webgl": { "renderer": renderer, "extensions": M3_MAX_WEBGL1, "extensions_v2": webgl2 },
            "webgpu": { "vendor": "apple", "architecture": "metal-3", "features": features },
        })
    }

    fn m1_features() -> Vec<&'static str> {
        M3_MAX_WEBGPU.iter().copied().filter(|f| *f != "atomic-vec2u-min-max").collect()
    }

    /// What the probe answered on a healthy M3 Max: every Mac template fits, a
    /// Windows one does not.
    #[test]
    fn issue_174_mac_templates_fit_an_m3_max_and_a_windows_one_does_not() {
        let host = m3_max_host(Some(strings(M3_MAX_WEBGPU)));
        assert!(compat(&template(M3_MAX, M3_MAX_WEBGL2, M3_MAX_WEBGPU), &host).compatible);
        assert!(compat(&template(M1, M3_MAX_WEBGL2, &m1_features()), &host).compatible);
        let radeon = template(RADEON, &["EXT_color_buffer_float", "OVR_multiview2"], &["shader-f16"]);
        let c = compat(&radeon, &host);
        assert!(!c.compatible);
        assert_eq!(c.missing_webgl2, vec!["OVR_multiview2"]);
    }

    /// The reported state: a Metal Mac whose adapter request came back empty was
    /// recorded as "no WebGPU", and every Mac template lacked all its features.
    #[test]
    fn issue_174_no_adapter_on_a_metal_gpu_is_a_failed_request_not_an_answer() {
        let gl = json!({ "renderer": M3_MAX, "vendor": "Google Inc. (Apple)",
            "webgl1": M3_MAX_WEBGL1, "webgl2": M3_MAX_WEBGL2, "webgpu": [] });
        let host = parse_answer(&gl.to_string(), "158.0.8127.36").unwrap();
        assert_eq!(host.webgpu, None);
        assert!(!worth_keeping(&host, "158.0.8127.36"), "a failed request must not be cached");
        assert!(compat(&template(M1, M3_MAX_WEBGL2, &m1_features()), &host).compatible);
        assert!(!compat(&template(RADEON, &["OVR_multiview2"], &[]), &host).compatible);

        // Off the Mac an empty adapter list stays an answer: Linux blocklists WebGPU.
        let linux = json!({ "renderer": MESA, "webgl1": ["ANGLE_instanced_arrays"], "webgl2": [], "webgpu": [] });
        assert_eq!(parse_answer(&linux.to_string(), "e").unwrap().webgpu, Some(vec![]));
    }

    /// A shortfall on the host's own GPU is that GPU's answer here; on another
    /// chip it is still named. A missing WebGL extension stays a contradiction.
    #[test]
    fn issue_174_the_same_gpu_is_judged_by_webgl_alone() {
        let short: Vec<&str> = M3_MAX_WEBGPU.iter().copied().filter(|f| *f != "texture-formats-tier2").collect();
        let host = m3_max_host(Some(strings(&short)));
        assert!(compat(&template(M3_MAX, M3_MAX_WEBGL2, M3_MAX_WEBGPU), &host).compatible);
        assert!(compat(&template(M3_MAX, M3_MAX_WEBGL2, M3_MAX_WEBGPU), &m3_max_host(Some(vec![]))).compatible);
        let m1 = compat(&template(M1, M3_MAX_WEBGL2, &m1_features()), &host);
        assert_eq!(m1.missing_webgpu, vec!["texture-formats-tier2"]);
        assert!(!m1.compatible);
        let mut more = M3_MAX_WEBGL2.to_vec();
        more.push("OVR_multiview2");
        let own = compat(&template(M3_MAX, &more, M3_MAX_WEBGPU), &host);
        assert!(!own.compatible, "a listed extension that does not work is a contradiction on any GPU");
        assert!(own.missing_webgpu.is_empty());
    }

    /// The stuck record is asked again, and so is one from another engine build.
    #[test]
    fn issue_174_an_older_record_or_another_engine_build_is_asked_again() {
        let stuck = m3_max_host(Some(vec![]));
        let old = serde_json::to_string(&Disk { format: 2, engine_build: String::new(), caps: stuck }).unwrap();
        assert!(read_disk(&old, "158.0.8127.36", "").is_none());
        let old3 = serde_json::to_string(&Disk {
            format: 3,
            engine_build: "3".into(),
            caps: m3_max_host(Some(strings(M3_MAX_WEBGPU))),
        })
        .unwrap();
        assert!(read_disk(&old3, "158.0.8127.36", "3").is_none(), "format 3 lacks WebGPU subgroup/vendor info");
        let good = m3_max_host(Some(strings(M3_MAX_WEBGPU)));
        let disk = serde_json::to_string(&Disk { format: DISK_FORMAT, engine_build: "3".into(), caps: good }).unwrap();
        assert!(read_disk(&disk, "158.0.8127.36", "4").is_none(), "a rebuild of the same Chromium");
        assert!(read_disk(&disk, "158.0.8127.36", "3").is_some());
    }

    #[test]
    fn software_rasterizer_host_flags_hardware_gpu_templates() {
        for sw in [
            "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver)",
            "ANGLE (Mesa, llvmpipe (LLVM 17.0.6, 256 bits), OpenGL 4.5)",
            "Google SwiftShader",
            "Software Rasterizer",
            "ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11 vs_5_0 ps_5_0, D3D11)",
        ] {
            assert!(is_software_renderer(sw), "expected software renderer: {sw}");
            let host = HostGlCaps {
                renderer: sw.into(),
                vendor: "Google Inc.".into(),
                webgl1: strings(M3_MAX_WEBGL1),
                webgl2: strings(M3_MAX_WEBGL2),
                webgpu: Some(vec![]),
                webgpu_vendor: Some("google".into()),
                engine_version: "159.0.8154.58".into(),
                ..Default::default()
            };
            let hw_profile = json!({
                "webgl": {
                    "renderer": "ANGLE (NVIDIA Corporation, NVIDIA GeForce RTX 3060/PCIe/SSE2, OpenGL 4.5.0)",
                    "extensions": ["ANGLE_instanced_arrays"],
                    "extensions_v2": ["EXT_float_blend"],
                }
            });
            let c = compat(&hw_profile, &host);
            assert!(!c.compatible, "software host {sw} must flag hardware GPU template");
            assert!(c.software_host);
            assert!(!c.vendor_mismatch, "software host should not assert hardware vendor mismatch");
            assert!(c.missing_webgl1.is_empty() && c.missing_webgl2.is_empty());

            // A profile with no webgl block (real_gpu) or matching software renderer stays compatible.
            assert!(compat(&json!({}), &host).compatible);
            let sw_profile = json!({ "webgl": { "renderer": sw, "extensions": ["ANGLE_instanced_arrays"] } });
            let sw_c = compat(&sw_profile, &host);
            assert!(sw_c.compatible && !sw_c.software_host && !sw_c.vendor_mismatch);
        }
        assert!(!is_software_renderer(M3_MAX));
        assert!(!is_software_renderer(RADEON));
        assert!(!is_software_renderer(MESA));
    }

    #[test]
    fn issue_5_parse_answer_captures_webgpu_adapter_and_compute_subgroup_size() {
        let raw = json!({
            "renderer": "ANGLE (AMD, AMD Radeon(TM) Graphics (0x00001638) Direct3D11 vs_5_0 ps_5_0, D3D11)",
            "vendor": "Google Inc. (AMD)",
            "webgl1": ["EXT_float_blend"],
            "webgl2": ["EXT_float_blend"],
            "webgpu": ["shader-f16", "subgroups"],
            "webgpu_vendor": "amd",
            "webgpu_architecture": "gcn-5",
            "webgpu_subgroup_min_size": 64,
            "webgpu_subgroup_max_size": 64,
            "webgpu_compute_subgroup_size": 64,
        });
        let parsed = parse_answer(&raw.to_string(), "159.0.8154.58").unwrap();
        assert_eq!(parsed.webgpu_vendor.as_deref(), Some("amd"));
        assert_eq!(parsed.webgpu_architecture.as_deref(), Some("gcn-5"));
        assert_eq!(parsed.webgpu_subgroup_min_size, Some(64));
        assert_eq!(parsed.webgpu_subgroup_max_size, Some(64));
        assert_eq!(parsed.webgpu_compute_subgroup_size, Some(64));

        // Zeroes / empty strings are normalized to None, and a failed WebGPU probe clears all adapter fields.
        let zeroed = json!({
            "renderer": "ANGLE (Intel, Intel(R) HD Graphics 4600, D3D11)",
            "vendor": "Google Inc. (Intel)",
            "webgl1": ["EXT_float_blend"],
            "webgl2": [],
            "webgpu": ["shader-f16"],
            "webgpu_vendor": "  ",
            "webgpu_architecture": "",
            "webgpu_subgroup_min_size": 0,
            "webgpu_subgroup_max_size": 0,
            "webgpu_compute_subgroup_size": null,
        });
        let z = parse_answer(&zeroed.to_string(), "159").unwrap();
        assert_eq!(z.webgpu_vendor, None);
        assert_eq!(z.webgpu_architecture, None);
        assert_eq!(z.webgpu_subgroup_min_size, None);
        assert_eq!(z.webgpu_subgroup_max_size, None);
        assert_eq!(z.webgpu_compute_subgroup_size, None);

        let failed_metal = json!({
            "renderer": M3_MAX,
            "vendor": "Google Inc. (Apple)",
            "webgl1": ["EXT_float_blend"],
            "webgl2": [],
            "webgpu": [],
            "webgpu_vendor": "apple",
            "webgpu_compute_subgroup_size": 32,
        });
        let fm = parse_answer(&failed_metal.to_string(), "159").unwrap();
        assert_eq!(fm.webgpu, None);
        assert_eq!(fm.webgpu_vendor, None);
        assert_eq!(fm.webgpu_compute_subgroup_size, None);
    }

    #[test]
    fn issue_5_amd_wave64_host_flags_nvidia_wave32_and_accepts_amd_templates() {
        let amd_host = HostGlCaps {
            renderer: "ANGLE (AMD, AMD Radeon(TM) Graphics (0x00001638) Direct3D11 vs_5_0 ps_5_0, D3D11)".into(),
            vendor: "Google Inc. (AMD)".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec!["shader-f16".into(), "subgroups".into()]),
            webgpu_vendor: Some("amd".into()),
            webgpu_architecture: Some("gcn-5".into()),
            webgpu_subgroup_min_size: Some(64),
            webgpu_subgroup_max_size: Some(64),
            webgpu_compute_subgroup_size: Some(64),
            engine_version: "159.0.8154.58".into(),
        };

        // NVIDIA Quadro P4000 (Wave32) on AMD GCN-5 (Wave64) -> hard subgroup_mismatch + vendor_mismatch -> incompatible.
        let quadro = json!({
            "webgl": {
                "vendor": "Google Inc. (NVIDIA)",
                "renderer": "ANGLE (NVIDIA, NVIDIA Quadro P4000 (0x00001BB1) Direct3D11 vs_5_0 ps_5_0, D3D11)",
                "extensions": ["EXT_float_blend"],
                "extensions_v2": ["EXT_float_blend"],
            },
            "webgpu": {
                "vendor": "nvidia",
                "architecture": "pascal",
                "features": ["shader-f16", "subgroups"],
                "subgroupMinSize": 32,
                "subgroupMaxSize": 32,
            }
        });
        let qc = compat(&quadro, &amd_host);
        assert!(!qc.compatible);
        assert!(qc.subgroup_mismatch);
        assert!(qc.vendor_mismatch);
        assert!(!qc.arch_exact);

        // AMD GCN-5 (64..=64) -> exact match.
        let amd_gcn = json!({
            "webgl": {
                "vendor": "Google Inc. (AMD)",
                "renderer": "ANGLE (AMD, AMD Radeon(TM) Graphics (0x00001638) Direct3D11 vs_5_0 ps_5_0, D3D11)",
                "extensions": ["EXT_float_blend"],
                "extensions_v2": ["EXT_float_blend"],
            },
            "webgpu": {
                "vendor": "amd",
                "architecture": "gcn-5",
                "features": ["shader-f16", "subgroups"],
                "subgroupMinSize": 64,
                "subgroupMaxSize": 64,
            }
        });
        let gc = compat(&amd_gcn, &amd_host);
        assert!(gc.compatible && !gc.subgroup_mismatch && !gc.vendor_mismatch && gc.arch_exact);

        // AMD RDNA-3 (32..=64) covers 64 -> compatible & same vendor, but not arch_exact.
        let amd_rdna = json!({
            "webgl": {
                "vendor": "Google Inc. (AMD)",
                "renderer": RADEON,
                "extensions": ["EXT_float_blend"],
                "extensions_v2": ["EXT_float_blend"],
            },
            "webgpu": {
                "vendor": "amd",
                "architecture": "rdna-3",
                "features": ["shader-f16", "subgroups"],
                "subgroupMinSize": 32,
                "subgroupMaxSize": 64,
            }
        });
        let rc = compat(&amd_rdna, &amd_host);
        assert!(rc.compatible && !rc.subgroup_mismatch && !rc.vendor_mismatch && !rc.arch_exact);

        // Fallback when compute subgroup probe didn't run but adapter min==max==64.
        let mut fallback_host = amd_host.clone();
        fallback_host.webgpu_compute_subgroup_size = None;
        let fc = compat(&quadro, &fallback_host);
        assert!(!fc.compatible && fc.subgroup_mismatch);

        // When compute size is absent and adapter min != max (32..=64), no false subgroup mismatch.
        let mut range_host = amd_host.clone();
        range_host.webgpu_compute_subgroup_size = None;
        range_host.webgpu_subgroup_min_size = Some(32);
        range_host.webgpu_subgroup_max_size = Some(64);
        let rng = compat(&quadro, &range_host);
        assert!(rng.compatible && !rng.subgroup_mismatch && rng.vendor_mismatch);

        // Cross-vendor template whose subgroup range covers host wave size stays compatible
        // with `vendor_mismatch: true` so selector tiers prefer same-vendor first.
        let nvidia_host = HostGlCaps {
            renderer: "ANGLE (NVIDIA, NVIDIA GeForce GTX 1650 Direct3D11 vs_5_0 ps_5_0, D3D11)".into(),
            vendor: "Google Inc. (NVIDIA)".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec!["shader-f16".into(), "subgroups".into()]),
            webgpu_vendor: Some("nvidia".into()),
            webgpu_architecture: Some("turing".into()),
            webgpu_subgroup_min_size: Some(32),
            webgpu_subgroup_max_size: Some(32),
            webgpu_compute_subgroup_size: Some(32),
            engine_version: "159.0.8154.58".into(),
        };
        let cross = compat(&amd_rdna, &nvidia_host);
        assert!(cross.compatible, "32 is inside 32..=64 so no hard subgroup contradiction");
        assert!(!cross.subgroup_mismatch);
        assert!(cross.vendor_mismatch);

        // Templates with 0/0 subgroup bounds (old Intel gen-7/gen-8) contradict any host
        // reporting positive subgroup sizes (or when claiming `"subgroups"` feature), while
        // real_gpu ({}) and null subgroup bounds do not trigger subgroup_mismatch.
        let intel_old = json!({
            "webgl": { "vendor": "Google Inc. (Intel)", "extensions": ["EXT_float_blend"] },
            "webgpu": { "vendor": "intel", "architecture": "gen-7", "subgroupMinSize": 0, "subgroupMaxSize": 0 }
        });
        let ic = compat(&intel_old, &amd_host);
        assert!(!ic.compatible && ic.subgroup_mismatch && ic.vendor_mismatch);

        // `win-hd5300` / `win-hd6000` style: 0/0 bounds WITH `"subgroups"` feature is
        // always a subgroup mismatch, even on a host without measured compute subgroup size.
        let intel_zero_with_feature = json!({
            "webgl": { "vendor": "Google Inc. (Intel)", "extensions": ["EXT_float_blend"] },
            "webgpu": {
                "vendor": "intel",
                "architecture": "gen-8",
                "features": ["subgroups"],
                "subgroupMinSize": 0,
                "subgroupMaxSize": 0
            }
        });
        let no_sg_host = HostGlCaps {
            renderer: "ANGLE (Intel, HD Graphics 4600, D3D11)".into(),
            vendor: "Google Inc. (Intel)".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec!["subgroups".into()]),
            webgpu_vendor: Some("intel".into()),
            engine_version: "159".into(),
            ..Default::default()
        };
        let zf = compat(&intel_zero_with_feature, &no_sg_host);
        assert!(!zf.compatible && zf.subgroup_mismatch);
        // Without `"subgroups"` feature on a host that reports no subgroup size, 0/0 stays compatible.
        let zn = compat(&intel_old, &no_sg_host);
        assert!(zn.compatible && !zn.subgroup_mismatch);

        // Null subgroup bounds (Android) and real_gpu ({}) stay compatible.
        let android_null_sg = json!({
            "webgl": { "vendor": "Google Inc. (ARM)", "extensions": ["EXT_float_blend"] },
            "webgpu": { "vendor": "arm", "architecture": "valhall", "subgroupMinSize": null, "subgroupMaxSize": null }
        });
        let an = compat(&android_null_sg, &amd_host);
        assert!(an.compatible && !an.subgroup_mismatch && an.vendor_mismatch);

        let real_gpu = compat(&json!({}), &amd_host);
        assert!(real_gpu.compatible && !real_gpu.subgroup_mismatch && !real_gpu.vendor_mismatch);

        // Linux template with no webgpu block still resolves vendor from webgl.vendor.
        let linux_nv = json!({
            "webgl": {
                "vendor": "Google Inc. (NVIDIA Corporation)",
                "renderer": "ANGLE (NVIDIA Corporation, NVIDIA GeForce RTX 3060/PCIe/SSE2, OpenGL 4.5.0)",
                "extensions": ["EXT_float_blend"],
            }
        });
        let lc = compat(&linux_nv, &amd_host);
        assert!(lc.compatible && !lc.subgroup_mismatch && lc.vendor_mismatch);
    }

    #[test]
    fn issue_5_canonical_vendor_and_cached_reader_and_serde_defaults() {
        assert_eq!(canonical_gpu_vendor("amd"), Some("amd"));
        assert_eq!(canonical_gpu_vendor("Google Inc. (AMD)"), Some("amd"));
        assert_eq!(canonical_gpu_vendor("ATI Technologies Inc."), Some("amd"));
        assert_eq!(canonical_gpu_vendor("Google Inc. (NVIDIA Corporation)"), Some("nvidia"));
        assert_eq!(canonical_gpu_vendor("NVIDIA"), Some("nvidia"));
        assert_eq!(canonical_gpu_vendor("Google Inc. (Intel)"), Some("intel"));
        assert_eq!(canonical_gpu_vendor("Google Inc. (Apple)"), Some("apple"));
        assert_eq!(canonical_gpu_vendor("Google Inc. (ARM)"), Some("arm"));
        assert_eq!(canonical_gpu_vendor("Google Inc. (Qualcomm)"), Some("qualcomm"));
        assert_eq!(canonical_gpu_vendor("google"), None);
        assert_eq!(canonical_gpu_vendor("Google Inc."), None);
        assert_eq!(canonical_gpu_vendor("mesa"), None);
        assert_eq!(canonical_gpu_vendor("Microsoft Basic Render Driver"), None);
        assert_eq!(canonical_gpu_vendor("Google SwiftShader"), None);
        assert_eq!(canonical_gpu_vendor(""), None);

        // `read_disk_cached` prefers exact engine/build, falls back to any valid format-4 cache,
        // and rejects obsolete format 3 or missing WebGPU answers.
        let mut c = caps();
        c.engine_version = "159.0.8154.58".into();
        c.webgpu_vendor = Some("amd".into());
        c.webgpu_compute_subgroup_size = Some(64);
        let f4 = serde_json::to_string(&Disk { format: DISK_FORMAT, engine_build: "1".into(), caps: c.clone() }).unwrap();
        assert_eq!(read_disk_cached(&f4, "159.0.8154.58", "1").unwrap().webgpu_compute_subgroup_size, Some(64));
        assert_eq!(read_disk_cached(&f4, "159.0.8154.59", "2").unwrap().webgpu_vendor.as_deref(), Some("amd"));
        let f3 = serde_json::to_string(&Disk { format: 3, engine_build: "1".into(), caps: c }).unwrap();
        assert!(read_disk_cached(&f3, "159.0.8154.58", "1").is_none());

        // Legacy JSON missing the new fields deserializes cleanly via #[serde(default)].
        let legacy_caps: HostGlCaps = serde_json::from_str(
            r#"{"renderer":"R","vendor":"V","webgl1":["A"],"webgl2":[],"engine_version":"159"}"#,
        )
        .unwrap();
        assert_eq!(legacy_caps.webgpu_vendor, None);
        assert_eq!(legacy_caps.webgpu_compute_subgroup_size, None);
        let legacy_compat: Compat = serde_json::from_str(
            r#"{"compatible":true,"missing_webgl1":[],"missing_webgl2":[],"profile_renderer":"R"}"#,
        )
        .unwrap();
        assert!(!legacy_compat.subgroup_mismatch);
        assert!(!legacy_compat.vendor_mismatch);
        assert!(!legacy_compat.arch_exact);
    }

    #[test]
    fn arch_exact_matches_architecture_or_fixed_subgroup_only_when_compatible() {
        let amd_host = HostGlCaps {
            renderer: "ANGLE (AMD, AMD Radeon(TM) Graphics (0x00001638) Direct3D11 vs_5_0 ps_5_0, D3D11)".into(),
            vendor: "Google Inc. (AMD)".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec!["shader-f16".into(), "subgroups".into()]),
            webgpu_vendor: Some("amd".into()),
            webgpu_architecture: Some("gcn-5".into()),
            webgpu_subgroup_min_size: Some(64),
            webgpu_subgroup_max_size: Some(64),
            webgpu_compute_subgroup_size: Some(64),
            engine_version: "159.0.8154.58".into(),
        };

        // Case-insensitive architecture match sets arch_exact even when template advertises a range.
        let same_arch_range = json!({
            "webgl": { "vendor": "Google Inc. (AMD)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
            "webgpu": { "vendor": "amd", "architecture": "GCN-5", "features": ["subgroups"], "subgroupMinSize": 32, "subgroupMaxSize": 64 }
        });
        assert!(compat(&same_arch_range, &amd_host).arch_exact);

        // Exact fixed subgroup (64..=64) matching host_sg sets arch_exact even when architecture differs/omitted.
        let fixed_sg_only = json!({
            "webgl": { "vendor": "Google Inc. (AMD)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
            "webgpu": { "vendor": "amd", "architecture": "gcn-4", "features": ["subgroups"], "subgroupMinSize": 64, "subgroupMaxSize": 64 }
        });
        assert!(compat(&fixed_sg_only, &amd_host).arch_exact);

        // Different architecture + range (rdna-3 32..=64) is compatible but NOT arch_exact.
        let rdna_range = json!({
            "webgl": { "vendor": "Google Inc. (AMD)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
            "webgpu": { "vendor": "amd", "architecture": "rdna-3", "features": ["subgroups"], "subgroupMinSize": 32, "subgroupMaxSize": 64 }
        });
        let r = compat(&rdna_range, &amd_host);
        assert!(r.compatible && !r.subgroup_mismatch && !r.vendor_mismatch && !r.arch_exact);

        // Matching architecture with missing WebGPU feature (compatible = false) must NOT be arch_exact.
        let missing_feat = json!({
            "webgl": { "vendor": "Google Inc. (AMD)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
            "webgpu": { "vendor": "amd", "architecture": "gcn-5", "features": ["timestamp-query"], "subgroupMinSize": 64, "subgroupMaxSize": 64 }
        });
        let mf = compat(&missing_feat, &amd_host);
        assert!(!mf.compatible && !mf.arch_exact);

        // Matching architecture with subgroup mismatch must NOT be arch_exact.
        let bad_sg = json!({
            "webgl": { "vendor": "Google Inc. (AMD)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
            "webgpu": { "vendor": "amd", "architecture": "gcn-5", "features": ["subgroups"], "subgroupMinSize": 32, "subgroupMaxSize": 32 }
        });
        let bs = compat(&bad_sg, &amd_host);
        assert!(!bs.compatible && bs.subgroup_mismatch && !bs.arch_exact);

        // Empty/blank architectures on both host and template do not count as a match.
        let mut blank_host = amd_host;
        blank_host.webgpu_architecture = Some("   ".into());
        blank_host.webgpu_compute_subgroup_size = None;
        blank_host.webgpu_subgroup_min_size = Some(32);
        blank_host.webgpu_subgroup_max_size = Some(64);
        let blank_tpl = json!({
            "webgl": { "vendor": "Google Inc. (AMD)", "extensions": ["EXT_float_blend"], "extensions_v2": ["EXT_float_blend"] },
            "webgpu": { "vendor": "amd", "architecture": "", "features": ["subgroups"], "subgroupMinSize": 32, "subgroupMaxSize": 64 }
        });
        assert!(!compat(&blank_tpl, &blank_host).arch_exact);
    }

    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering::SeqCst;

    /// The two commands the UI calls together start one engine, not two.
    #[tokio::test]
    async fn two_callers_share_one_probe() {
        let flight = Flight::default();
        let asked = &AtomicUsize::new(0);
        let ask = move || async move {
            asked.fetch_add(1, SeqCst);
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(caps())
        };
        let (a, b) = tokio::join!(
            flight.answer(false, "156", || None, ask),
            flight.answer(false, "156", || None, ask),
        );
        assert_eq!(asked.load(SeqCst), 1);
        assert_eq!(a.unwrap().renderer, b.unwrap().renderer);
    }

    #[tokio::test]
    async fn a_failed_probe_is_not_repeated_until_a_recheck_or_a_new_engine() {
        let flight = Flight::default();
        let asked = &AtomicUsize::new(0);
        let fail = move || async move {
            asked.fetch_add(1, SeqCst);
            Err::<HostGlCaps, _>(anyhow!("no display"))
        };
        assert!(flight.answer(false, "156", || None, fail).await.is_err());
        let again = flight.answer(false, "156", || None, fail).await.unwrap_err();
        assert!(again.to_string().contains("no display"), "{again}");
        assert_eq!(asked.load(SeqCst), 1, "remembered, not asked again");
        assert!(flight.answer(true, "156", || None, fail).await.is_err());
        assert_eq!(asked.load(SeqCst), 2, "force asks");
        assert!(flight.answer(false, "157", || None, fail).await.is_err());
        assert_eq!(asked.load(SeqCst), 3, "another engine build asks");
    }

    #[tokio::test]
    async fn the_cache_answers_and_a_failed_recheck_keeps_the_good_answer() {
        let flight = Flight::default();
        let asked = &AtomicUsize::new(0);
        let fail = move || async move {
            asked.fetch_add(1, SeqCst);
            Err::<HostGlCaps, _>(anyhow!("wedged"))
        };
        assert!(flight.answer(false, "156", || Some(caps()), fail).await.is_ok());
        assert_eq!(asked.load(SeqCst), 0);
        assert!(flight.answer(true, "156", || None, fail).await.is_err());
        assert!(flight.answer(false, "156", || None, fail).await.is_ok());
        assert_eq!(asked.load(SeqCst), 1);
    }

    #[test]
    fn every_probe_has_its_own_scratch_dir() {
        assert_ne!(scratch_dir(), scratch_dir());
    }

    #[cfg(unix)]
    fn fake_engine(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join("engine.sh");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[cfg(unix)]
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks the pid.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// A wedged engine (no port ever) is killed at the deadline with what it
    /// started, and its scratch dir is gone.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_engine_that_never_answers_is_killed_at_the_deadline() {
        let dir = std::env::temp_dir().join(format!("shardx-glcaps-test-wedged-{}", std::process::id()));
        let (args, pids) = (dir.join("args"), dir.join("pids"));
        let engine = fake_engine(
            &dir,
            &format!(
                "for a in \"$@\"; do echo \"$a\"; done > '{}'\nsleep 600 &\necho $! > '{p}'\necho $$ >> '{p}'\nwait",
                args.display(),
                p = pids.display()
            ),
        );
        let started = std::time::Instant::now();
        let err = run_probe(&engine, Duration::from_millis(1500)).await.unwrap_err();
        assert!(err.to_string().contains("did not answer"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());

        let pids: Vec<i32> = std::fs::read_to_string(&pids)
            .unwrap()
            .lines()
            .map(|l| l.trim().parse().unwrap())
            .collect();
        assert_eq!(pids.len(), 2, "the engine and its helper");
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while pids.iter().any(|&p| alive(p)) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(pids.iter().all(|&p| !alive(p)), "left running: {pids:?}");

        let args = std::fs::read_to_string(&args).unwrap();
        let udd = args.lines().find_map(|l| l.strip_prefix("--user-data-dir=")).unwrap();
        assert!(!Path::new(udd).exists(), "scratch dir left behind: {udd}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No display, a refused sandbox: the engine exits, and the probe says so
    /// at once instead of waiting out the deadline.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_engine_that_quits_is_not_waited_out() {
        let dir = std::env::temp_dir().join(format!("shardx-glcaps-test-quits-{}", std::process::id()));
        let engine = fake_engine(&dir, "exit 3");
        let started = std::time::Instant::now();
        let err = run_probe(&engine, Duration::from_secs(20)).await.unwrap_err();
        assert!(err.to_string().contains("quit before it answered"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The installed engine for real, named outright since tests never resolve the
    /// real runtime: `SHARDX_ENGINE=<binary> cargo test real_engine -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn real_engine_answers() {
        let engine = std::env::var_os("SHARDX_ENGINE").expect("SHARDX_ENGINE=<the engine binary>");
        let started = std::time::Instant::now();
        let raw = run_probe(Path::new(&engine), PROBE_DEADLINE).await.unwrap();
        let caps = parse_answer(&raw, "").unwrap();
        eprintln!(
            "{:?}: {} | webgl1 {} | webgpu {:?}",
            started.elapsed(),
            caps.renderer,
            caps.webgl1.len(),
            caps.webgpu.as_ref().map(Vec::len)
        );
    }

    #[test]
    fn issue_7_shader_cache_harvest_copies_only_clean_subdirs_and_writes_meta() {
        let base = std::env::temp_dir().join(format!(
            "shardx-shader-harvest-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let scratch = base.join("scratch");
        let cache = base.join("gpu-shader-cache");

        // Populate 3 of the 4 allowed shader cache subdirs + sensitive browser state that MUST NOT be harvested.
        for (rel, file, bytes) in [
            ("GPUPersistentCache", "shader.bin", b"gpu-persistent".as_slice()),
            ("Default/DawnWebGPUCache/index-dir", "the-real-index", b"dawn-wgsl".as_slice()),
            ("Default/GPUCache", "data_0", b"gl-cache".as_slice()),
        ] {
            let dir = join_rel(&scratch, rel);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), bytes).unwrap();
        }
        std::fs::write(scratch.join("Local State"), b"secret-local-state").unwrap();
        std::fs::write(scratch.join("probe.html"), b"<!doctype html>").unwrap();
        std::fs::write(scratch.join("Default").join("Cookies"), b"secret-cookies").unwrap();
        std::fs::write(scratch.join("Default").join("History"), b"secret-history").unwrap();
        std::fs::write(scratch.join("Default").join("Preferences"), b"secret-prefs").unwrap();

        let copied = harvest_shader_cache_into(&scratch, &cache, "159.0.8154.58", "build-7").unwrap();
        assert_eq!(copied, 3);
        assert_eq!(
            std::fs::read(join_rel(&cache, "GPUPersistentCache/shader.bin")).unwrap(),
            b"gpu-persistent"
        );
        assert_eq!(
            std::fs::read(join_rel(&cache, "Default/DawnWebGPUCache/index-dir/the-real-index")).unwrap(),
            b"dawn-wgsl"
        );
        assert_eq!(
            std::fs::read(join_rel(&cache, "Default/GPUCache/data_0")).unwrap(),
            b"gl-cache"
        );
        assert!(!join_rel(&cache, "Default/DawnGraphiteCache").exists());
        // Zero cookies, history, preferences, Local State, or probe.html leaked.
        assert!(!cache.join("Local State").exists());
        assert!(!cache.join("probe.html").exists());
        assert!(!join_rel(&cache, "Default/Cookies").exists());
        assert!(!join_rel(&cache, "Default/History").exists());
        assert!(!join_rel(&cache, "Default/Preferences").exists());

        let meta: ShaderCacheMeta =
            serde_json::from_str(&std::fs::read_to_string(cache.join(SHADER_CACHE_META_FILE)).unwrap()).unwrap();
        assert_eq!(
            meta,
            ShaderCacheMeta {
                engine_version: "159.0.8154.58".into(),
                engine_build: "build-7".into(),
            }
        );

        // An empty scratch dir returns Ok(0) and preserves the existing cache intact.
        let empty_scratch = base.join("empty-scratch");
        std::fs::create_dir_all(&empty_scratch).unwrap();
        assert_eq!(
            harvest_shader_cache_into(&empty_scratch, &cache, "159.0.8154.58", "build-8").unwrap(),
            0
        );
        let meta_still: ShaderCacheMeta =
            serde_json::from_str(&std::fs::read_to_string(cache.join(SHADER_CACHE_META_FILE)).unwrap()).unwrap();
        assert_eq!(meta_still.engine_build, "build-7");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn disk_cache_hit_without_shader_cache_reprobes_once_and_preserves_fallback() {
        let flight = Flight::default();
        let asked = &AtomicUsize::new(0);
        let probe_ok = move || async move {
            asked.fetch_add(1, SeqCst);
            Ok(caps())
        };

        // 1. Disk hit + missing shader cache -> probes once to re-harvest.
        assert!(flight
            .answer_with_cache(false, "159+1", || Some(caps()), || false, probe_ok)
            .await
            .is_ok());
        assert_eq!(asked.load(SeqCst), 1);

        // 2. Subsequent call in the same run does NOT loop even if driver wrote zero shader files.
        assert!(flight
            .answer_with_cache(false, "159+1", || Some(caps()), || false, probe_ok)
            .await
            .is_ok());
        assert_eq!(asked.load(SeqCst), 1);

        // 3. Disk hit + ready shader cache -> skips engine entirely.
        let flight2 = Flight::default();
        let asked2 = &AtomicUsize::new(0);
        let probe_fail = move || async move {
            asked2.fetch_add(1, SeqCst);
            Err::<HostGlCaps, _>(anyhow!("boom"))
        };
        assert!(flight2
            .answer_with_cache(false, "159+1", || Some(caps()), || true, probe_fail)
            .await
            .is_ok());
        assert_eq!(asked2.load(SeqCst), 0);

        // 4. Disk hit + missing shader cache + failing re-harvest probe -> falls back to valid disk caps.
        let flight3 = Flight::default();
        let asked3 = &AtomicUsize::new(0);
        let probe_fail3 = move || async move {
            asked3.fetch_add(1, SeqCst);
            Err::<HostGlCaps, _>(anyhow!("re-harvest failed"))
        };
        let got = flight3
            .answer_with_cache(false, "159+1", || Some(caps()), || false, probe_fail3)
            .await
            .unwrap();
        assert_eq!(got.renderer, "Apple M3");
        assert_eq!(asked3.load(SeqCst), 1);
        // Does not loop after the failed re-harvest attempt.
        let got2 = flight3
            .answer_with_cache(false, "159+1", || Some(caps()), || false, probe_fail3)
            .await
            .unwrap();
        assert_eq!(got2.renderer, "Apple M3");
        assert_eq!(asked3.load(SeqCst), 1);
    }

    #[test]
    fn shader_cache_ready_in_validates_meta_and_nonempty_subdirs() {
        let base = std::env::temp_dir().join(format!(
            "shardx-shader-ready-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let cache = base.join("gpu-shader-cache");
        assert!(!shader_cache_ready_in(&cache, "159.0.8154.58", "1"));

        // Meta without any shader cache files is not ready.
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            cache.join(SHADER_CACHE_META_FILE),
            serde_json::to_string(&ShaderCacheMeta {
                engine_version: "159.0.8154.58".into(),
                engine_build: "1".into(),
            })
            .unwrap(),
        )
        .unwrap();
        assert!(!shader_cache_ready_in(&cache, "159.0.8154.58", "1"));

        // Adding a shader file makes it ready for the matching build only.
        let dawn = join_rel(&cache, "Default/DawnWebGPUCache");
        std::fs::create_dir_all(&dawn).unwrap();
        std::fs::write(dawn.join("data_0"), b"compiled").unwrap();
        assert!(shader_cache_ready_in(&cache, "159.0.8154.58", "1"));
        assert!(!shader_cache_ready_in(&cache, "159.0.8154.58", "2"));
        assert!(!shader_cache_ready_in(&cache, "160.0.0.0", "1"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn round14_corrupt_disk_cache_recovery_and_atomic_write() {
        let base = std::env::temp_dir().join(format!(
            "shardx-glcaps-corrupt-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("host-gl-caps.json");

        // 1. Truncated / corrupt JSON is rejected and removed from disk on read.
        std::fs::write(&path, r#"{"format":4,"renderer":"truncated"#).unwrap();
        assert!(read_cache_file(&path, "159", "1", true).is_none());
        assert!(!path.exists(), "corrupt cache file must be pruned");

        // 2. Obsolete format (< DISK_FORMAT) is also pruned on read.
        let mut c = caps();
        c.engine_version = "159".into();
        let old = serde_json::to_string(&Disk { format: 2, engine_build: "1".into(), caps: c.clone() }).unwrap();
        std::fs::write(&path, old).unwrap();
        assert!(read_cache_file(&path, "159", "1", true).is_none());
        assert!(!path.exists(), "obsolete cache file must be pruned");

        // 3. Future format (> DISK_FORMAT) returns None but is NOT deleted.
        let future = serde_json::to_string(&Disk { format: DISK_FORMAT + 1, engine_build: "1".into(), caps: c.clone() }).unwrap();
        std::fs::write(&path, future).unwrap();
        assert!(read_cache_file(&path, "159", "1", true).is_none());
        assert!(path.exists(), "newer-format cache must not be destroyed");

        // 4. Poisoned Metal record with empty `webgpu: []` is rejected even in `read_disk_cached`.
        let mut poisoned = c.clone();
        poisoned.renderer = M3_MAX.into();
        poisoned.webgpu = Some(vec![]);
        assert!(!worth_keeping(&poisoned, "159"));
        let poisoned_json = serde_json::to_string(&Disk { format: DISK_FORMAT, engine_build: "1".into(), caps: poisoned }).unwrap();
        assert!(read_disk(&poisoned_json, "159", "1").is_none());
        assert!(read_disk_cached(&poisoned_json, "159", "1").is_none());

        // 5. Atomic write replaces cache cleanly and leaves no temp files behind.
        let disk = Disk { format: DISK_FORMAT, engine_build: "1".into(), caps: c };
        write_disk_cache(&path, &disk).unwrap();
        assert_eq!(read_cache_file(&path, "159", "1", false).unwrap().renderer, "Apple M3");
        let leftovers: Vec<_> = std::fs::read_dir(&base)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left behind: {leftovers:?}");

        // 6. parse_answer rejects blank-only webgl1 extension lists.
        let blank_gl = r#"{"renderer":"R","vendor":"V","webgl1":["","  "],"webgl2":[],"webgpu":[]}"#;
        assert!(parse_answer(blank_gl, "159").is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn round14_probe_timeout_and_missing_binary_cleanup() {
        // Missing binary fails fast without hanging and leaves no scratch dir behind.
        let missing = std::env::temp_dir().join(format!(
            "shardx-missing-engine-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let err = run_probe(&missing, Duration::from_millis(200)).await.unwrap_err();
        assert!(err.to_string().contains("start the engine for a GPU probe"), "{err:#}");

        // Force probe failure when a valid disk cache exists still returns the error on `force=true`,
        // while subsequent non-forced call recovers from disk fallback.
        let flight = Flight::default();
        let asked = &AtomicUsize::new(0);
        let fail = move || async move {
            asked.fetch_add(1, SeqCst);
            Err::<HostGlCaps, _>(anyhow!("timed out"))
        };
        assert!(flight.answer_with_cache(true, "159+1", || Some(caps()), || true, fail).await.is_err());
        assert_eq!(asked.load(SeqCst), 1);
        let recovered = flight.answer_with_cache(false, "159+1", || Some(caps()), || true, fail).await.unwrap();
        assert_eq!(recovered.renderer, "Apple M3");
        assert_eq!(asked.load(SeqCst), 1);
    }

    #[test]
    fn stealth_audit_software_renderers_unmasked_fallback_malformed_subgroups_and_webgl_vendor() {
        // 1. Additional CPU/software rasterizers (lavapipe, softpipe, swrast, Apple Software Renderer, OSMesa)
        for sw in [
            "ANGLE (Mesa, lavapipe (LLVM 18.1.3, 256 bits), Vulkan 1.3)",
            "ANGLE (Mesa, softpipe, OpenGL 3.3)",
            "Mesa DRI swrast",
            "Apple Software Renderer",
            "Mesa OffScreen (OSMesa)",
        ] {
            assert!(is_software_renderer(sw), "must classify as software: {sw}");
        }

        // 2. Software host catches hardware profile using `webgl.unmasked_renderer` or `webgpu.vendor` alone.
        let sw_host = HostGlCaps {
            renderer: "ANGLE (Mesa, lavapipe, Vulkan 1.3)".into(),
            vendor: "Google Inc. (Mesa)".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec![]),
            webgpu_architecture: Some("cpu".into()),
            engine_version: "159".into(),
            ..Default::default()
        };
        let unmasked_only = json!({
            "webgl": {
                "unmasked_renderer": "ANGLE (NVIDIA, NVIDIA GeForce RTX 4090 Direct3D11, D3D11)",
                "extensions": ["EXT_float_blend"]
            }
        });
        let c1 = compat(&unmasked_only, &sw_host);
        assert!(!c1.compatible && c1.software_host && !c1.vendor_mismatch);
        assert!(c1.profile_renderer.contains("RTX 4090"));

        let webgpu_only_hw = json!({
            "webgpu": { "vendor": "apple", "architecture": "metal-3", "features": [] }
        });
        let c2 = compat(&webgpu_only_hw, &sw_host);
        assert!(!c2.compatible && c2.software_host);
        assert!(compat(&json!({}), &sw_host).compatible, "real_gpu stays compatible");

        // 3. Malformed WebGPU subgroup bounds (inverted, negative, non-pow2, <4, half-present) fail closed.
        let hw_host = caps();
        for bad_wg in [
            json!({ "subgroupMinSize": 64, "subgroupMaxSize": 32 }),
            json!({ "subgroupMinSize": -4, "subgroupMaxSize": 32 }),
            json!({ "subgroupMinSize": 3, "subgroupMaxSize": 3 }),
            json!({ "subgroupMinSize": 48, "subgroupMaxSize": 48 }),
            json!({ "subgroupMinSize": 32 }),
        ] {
            let c = compat(&json!({ "webgpu": bad_wg }), &hw_host);
            assert!(!c.compatible && c.subgroup_mismatch, "must reject {bad_wg}");
        }

        // 4. parse_answer sanitizes inverted host subgroup bounds to None.
        let inv = json!({
            "renderer": "ANGLE (AMD, Radeon)",
            "vendor": "Google Inc. (AMD)",
            "webgl1": ["EXT_float_blend"],
            "webgl2": [],
            "webgpu": ["subgroups"],
            "webgpu_subgroup_min_size": 64,
            "webgpu_subgroup_max_size": 32,
        });
        let parsed = parse_answer(&inv.to_string(), "159").unwrap();
        assert_eq!(parsed.webgpu_subgroup_min_size, None);
        assert_eq!(parsed.webgpu_subgroup_max_size, None);

        // 5. Non-WebGPU Linux host falls back to WebGL vendor/renderer for same-vendor ranking,
        //    and canonical_gpu_vendor recognizes PowerVR/IMGTEC and Samsung Xclipse.
        assert_eq!(canonical_gpu_vendor("Imagination Technologies PowerVR"), Some("imgtec"));
        assert_eq!(canonical_gpu_vendor("Samsung Xclipse 940"), Some("samsung"));
        let linux_amd_host = HostGlCaps {
            renderer: "ANGLE (AMD, AMD Radeon RX 6800 (radeonsi navi21), OpenGL 4.6)".into(),
            vendor: "Google Inc. (AMD)".into(),
            webgl1: vec!["EXT_float_blend".into()],
            webgl2: vec!["EXT_float_blend".into()],
            webgpu: Some(vec![]),
            engine_version: "159".into(),
            ..Default::default()
        };
        let nv_tpl = json!({ "webgl": { "vendor": "Google Inc. (NVIDIA Corporation)", "extensions": ["EXT_float_blend"] } });
        let amd_tpl = json!({ "webgl": { "vendor": "Google Inc. (AMD)", "extensions": ["EXT_float_blend"] } });
        assert!(compat(&nv_tpl, &linux_amd_host).vendor_mismatch);
        assert!(!compat(&amd_tpl, &linux_amd_host).vendor_mismatch);
    }
}
