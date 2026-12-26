# ShardX Fingerprint Template Library

This directory holds the curated, anti-bot-verified fingerprint templates shipped in `ShardX-Fingerprints.zip` for ShardX engine **`159.0.8154.58`** (desktop Windows/macOS report `159.0.8154.59`; Linux and Android report `159.0.8154.58`, matching [`runtime.json`](../runtime.json)).

Each `<id>.json` file is a standalone `--fingerprint-profile` configuration consumed directly by ShardX `chrome.dll` (`profile_loader.cc`), seeded into the launcher and SDK fingerprint libraries, and validated in CI before release archives are built.

---

## Schema Overview (`chrome.dll` `profile_loader.cc`)

### Required Top-Level Blocks

| Key | Purpose |
|---|---|
| `name` | Template ID; **must** match the filename stem (`win-rtx3060.json` → `"win-rtx3060"`). |
| `timezone` | Concrete IANA timezone (e.g. `"America/New_York"`, `"Europe/Berlin"`). Never `"auto"` or `"Etc/Unknown"`. |
| `icu_locale` | Concrete BCP-47 locale matching `navigator.language` (e.g. `"en-US"`). |
| `navigator` | `platform`, `platform_value`, `platform_version`, `user_agent`, `vendor`, `language`, `languages`, `accept_language`, `hardware_concurrency`, `device_memory`, `max_touch_points`. |
| `client_hints` | `brand`, `brand_version`, `brand_full_version`, `chrome_build`, `chrome_patch`, `platform_version`, `architecture`, `bitness`, `mobile`, `grease_brand`, `grease_version`, `grease_full_version` (plus `model` on Android). |
| `screen` | `width`, `height`, `avail_width`, `avail_height`, `avail_left`, `avail_top`, `color_depth`, `pixel_depth`, `device_pixel_ratio`, `color_gamut` (plus optional `dynamic_range_high`, `refresh_rate`). |
| `window` | `outer_width`, `outer_height`, `inner_width`, `inner_height`. |
| `webgl` | `vendor`, `renderer`, `vendor_masked`, `renderer_masked`, `max_texture_size`, `max_vertex_attribs`, `extensions`, `extensions_v2`, `parameters`. |
| `webgpu` | Required on **Windows**, **macOS**, and **Android**; intentionally omitted on **Linux** (matches real desktop Linux Chrome where `requestAdapter()` returns `null`). Contains `vendor`, `architecture`, `features`, exact 31 standard `limits`, and optional positive power-of-2 `subgroupMinSize` / `subgroupMaxSize`. |
| `audio` | `sample_rate` (`44100` or `48000` Hz, diversified across desktop corpus) and `channel_count`. |
| `connection` | Network Information API (`effective_type` / `type`, `downlink_mbps`, `rtt_msec`, optional `downlink_max_mbps`). |
| `storage_estimate` | `quota_gb` (positive number; Chromium 159 caps reported quota at `10 GiB + usage`). |
| `webauthn` | `{ "uvpa": boolean }` (`false` on desktop Linux). |
| `memory` | `{ "heap_size_limit": number }`. |
| `battery` | Either `{ "laptop": true }` (laptops) or `{ "charging", "level", "charging_time", "discharging_time", "laptop": false }`. |
| `media_devices` | `audio_input_count`, `audio_output_count`, `video_input_count`. |
| `speech` | `{ "voices": [{ "name", "lang", "local_service", "is_default" }, ...] }` — required and non-empty on **all 4 OSes**. |
| `noise` | Deterministic per-surface noise flags (`canvas`, `webgl`, `audio`, `client_rects`, `sensors`, `fonts`). |
| `tls` | BoringSSL `cipher_suites`, `signature_algorithms`, `shuffle_extensions`. |

Optional valid template blocks parsed by `chrome.dll`: `notes`, `fonts`, `fonts_local`, `motion` (Android), `geolocation`, `chrome_validation`, `network`, `ui_language`, `allow_policy_extensions`, `disabled_spoofing`.

### Forbidden / Parser-Ignored Keys

- **No `_meta`, `proxy`, or `storage`**: Launcher/profile-runtime envelopes and credentials never belong in shared templates.
- **No `connection.save_data`**: Ignored by `chrome.dll`.
- **No string `"Infinity"` in `battery.{charging,discharging}_time`**: `chrome.dll` uses `FindDouble`, which rejects strings; use `null` or a finite non-negative number of seconds.
- **No unparsed or `null` WebGPU limits**: Only the 31 standard limits parsed by `profile_loader.cc` are allowed. The 6 ignored keys (`maxImmediateSize`, `maxInterStageShaderComponents`, `maxStorageBuffersInVertexStage`, `maxStorageTexturesInVertexStage`, `maxStorageBuffersInFragmentStage`, `maxStorageTexturesInFragmentStage`) must be omitted.
- **No retired template IDs** (e.g. `linux-unknown-amdcedardr`).

---

## Anti-Bot Invariants Enforced by `validate-fingerprints.mjs`

### 1. UA ↔ Client Hints ↔ Platform ↔ Version Parity

| Platform | Prefix | `platform_value` | Full Chrome Version | `chrome_patch` | `platform_version` |
|---|---|---|---|---|---|
| Windows | `win-` | `Win32` | `159.0.8154.59` | `59` | `10.0.0`, `15.0.0`, or `19.0.0` |
| macOS | `mac-` | `MacIntel` | `159.0.8154.59` | `59` | 3-part `major.minor.patch` (`major >= 12`; `Apple M4 >= 15`; `Apple M5 >= 26`) |
| Linux | `linux-` | `Linux x86_64` / `Linux aarch64` | `159.0.8154.58` | `58` | `""` or valid 3-part kernel (`4.x`–`7.x`) |
| Android | `android-` | `Linux armv81` / `Linux armv8l` | `159.0.8154.58` | `58` | `10.0.0`..=`17.0.0` (`<major>.0.0`) |

- All 4 OSes require `navigator.vendor === "Google Inc."`, `Chrome/159.0.0.0` in `user_agent`, `brand === "Google Chrome"`, `brand_version === "159"`, `chrome_build === 8154`, and M159 GREASE (`Not/A)Brand`, `8`, `8.0.0.0`).
- `navigator.platform_version` and `client_hints.platform_version` must match identically.
- Desktop templates must set `client_hints.mobile: false` without a `Mobile` UA token. Android phones (`min(width, height) < 600`) must set `mobile: true` with `Mobile Safari/` in UA; Android tablets/foldables (`>= 600`) match real Chrome tablet behavior (`mobile: false` without `Mobile` in UA).

### 2. WebGL ↔ WebGPU Hardware Integrity

- **Zero `0/0` subgroups**: ShardX `chrome.dll` writes `subgroupMinSize`/`subgroupMaxSize` verbatim whenever `>= 0`. Both values must **never** be `0`. If `"subgroups"` (or `"subgroup-size-control"`) is in `webgpu.features`, both must be positive powers of 2 `>= 4` with `min <= max`. Old GPUs without subgroups (e.g. Intel Gen7/Gen8) must omit `"subgroups"` and omit both size fields.
- **Architecture wave-size parity**:
  - AMD RDNA (`rdna-1`..`rdna-4`): `32..64`
  - AMD GCN (`gcn-1`..`gcn-5`): `64..64`
  - NVIDIA: `32..32`
  - Apple Metal: `32..32`
- **Windows 10 feature gate**: Templates with `platform_version === "10.0.0"` must **not** advertise Windows 11 D3D12 features (`subgroup-size-control`, `texture-compression-unaligned`, `atomic-vec2u-min-max`).
- **Android Qualcomm Adreno**: Must **not** advertise desktop WebGPU `texture-compression-bc*` or desktop WebGL `WEBGL_compressed_texture_s3tc*`, `EXT_texture_compression_bptc`, `EXT_texture_compression_rgtc` (keep authentic mobile ASTC/ETC2/ETC1).
- **Vendor agreement**: `webgpu.vendor` must agree with `webgl.vendor` / `webgl.renderer`.

### 3. Screen & Window Geometry

- `avail_width <= width`, `avail_height <= height`, `avail_left + avail_width <= width`, `avail_top + avail_height <= height`.
- **OS chrome insets**:
  - Windows 10 (`10.0.0`): taskbar `height - avail_height >= 40` px.
  - Windows 11 (`15.0.0` / `19.0.0`): taskbar `height - avail_height >= 48` px.
  - macOS: menu bar `avail_top >= 24` px **and** nonzero Dock inset (`avail_top + avail_height < height`).
  - Linux: desktop panel/taskbar `height - avail_height >= 24` px.
  - Android: browser chrome inset `screen.height - window.inner_height` within `56..=200` px.
- **Window bounds**: `outer_width <= avail_width`, `outer_height <= avail_height`, `inner_width <= outer_width`, `inner_height < outer_height`.
- **Clean DPR**: `device_pixel_ratio` in `(0, 8]` with at most 4 decimal places (rejects float32 precision leaks such as `2.549999952316284`).

### 4. Locale, Speech, Input, WebAuthn & Corpus Diversity

- `navigator.language`, `icu_locale`, `navigator.languages[0]`, and the first tag of `navigator.accept_language` must all be concrete BCP-47 tags and mutually consistent.
- `speech.voices` must be non-empty on all 4 OSes (preventing Android's fallback to the engine's alphabetical `as_IN` voice table). Because ShardX `chrome.dll` ignores JSON `is_default` and sets `default = (index == 0)`, **`speech.voices[0]` must be the sole `is_default: true` entry and its primary language must match `navigator.language`**. Additionally, whenever `speech.voices[0].local_service === true` and `speech.voices` also contains `local_service: false` cloud voices, the **first `local_service: false` voice** must match the profile's language (exact BCP-47 if present in the remote pool, else same primary language, else `en-US` fallback) with `is_default: false`, preventing cross-host OS runs from defaulting to `Google Deutsch [de-DE]`.
- **Touch input**: macOS always has `max_touch_points: 0`; non-laptop Windows/Linux desktops (`battery.laptop !== true`) must have `max_touch_points: 0`; Android must have `max_touch_points >= 1`.
- **WebAuthn**: Linux desktop templates must have `webauthn.uvpa: false`.
- **Corpus checks**: Across a desktop corpus (`>= 10` desktop templates), 100% identical `audio.sample_rate` or 100% upstream `Europe/Warsaw|pl-PL` boilerplate fails validation; 100% identical non-Warsaw locale/timezone emits a warning (or error under `--strict-corpus`).

---

## Validate & Build Workflow

### Validate Templates

```bash
# Human-readable validation report (exits non-zero on any error)
node scripts/validate-fingerprints.mjs

# Validate a custom directory and emit structured JSON
node scripts/validate-fingerprints.mjs --dir fingerprints --json

# Treat homogeneous non-Warsaw locale/timezone warnings as errors
node scripts/validate-fingerprints.mjs --strict-corpus
```

### Build Deterministic `ShardX-Fingerprints.zip`

```bash
# Validates all templates first, then writes a deterministic ZIP archive
node scripts/build-fingerprints.mjs --dir fingerprints --out ShardX-Fingerprints.zip

# Machine-readable JSON output (SHA-256, MD5, template counts, byte sizes)
node scripts/build-fingerprints.mjs --dir fingerprints --out dist/ShardX-Fingerprints.zip --json
```

The builder uses a pure-Node deterministic ZIP writer (zero external binaries):

- **Archive layout**: `shardx-fingerprints/` followed by lexicographically sorted `shardx-fingerprints/<id>.json` entries using forward slashes (`/`). Non-JSON files (including this `README.md`) are excluded.
- **Cross-platform reproducibility**: Fixed DOS epoch (`1980-01-01 00:00:00`), UTF-8 filename flag, deterministic DEFLATE level 9, and CRLF→LF normalization so Windows, macOS, and Linux produce byte-for-byte identical archives and SHA-256 digests.
- **Fail-closed**: If validation reports any error, the builder exits `1` and does not write an archive.

### Run the Validator & Builder Test Suite

```bash
node --test scripts/validate-fingerprints.test.mjs
```
