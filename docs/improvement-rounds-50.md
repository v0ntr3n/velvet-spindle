# Tracked Improvement Rounds & Milestones (Rounds 1–50)

Branch: `fix/zero-antibot-leaks`

## Major Milestones

| Milestone | Scope | Status |
|---|---|---|
| **Milestone A (Phase 0)** | Initial baseline & remediation setup | **PASS** |
| **Milestone B (Control Bakeoff)** | Browser/control architecture bakeoff | **PASS** |
| **Milestone C (Tier 1 `os_input/`)** | OS-level input layer | **PASS** |
| **Milestone D (Tier 2 `sync_bus.rs` v2 + `docs/control-bus-v2.md`)** | Control bus v2 implementation & protocol documentation | **PASS** |
| **Milestone E1 (Rounds 1–10)** | Rust core runtime, runner, CDP, API, storage, WASM, & process reliability | **PASS** |
| **Milestone E2 (Rounds 11–20)** | Fingerprint engine, launch args, antibot parity, proxy TLS, & runtime staging (`validate-fingerprints --strict-corpus`: 220/220 PASS, `antibot-parity-check --strict`: `REPO_FIXABLE=0`, `runtime::`: 68 passed) | **PASS** |
| **Milestone E3 (Rounds 21–30)** | Node, Python, & Rust SDKs (StealthCdp, Motion, cross-SDK parity, READMEs) | **PASS** |
| **Milestone E4 (Rounds 31–40)** | MCP, OpenAPI, Team crates & Team Server, Doors/Sync, & Docs | **PASS** |
| **Milestone E5 (Rounds 41–50)** | Frontend, UI-kit, Scripts, E2E, Docs, & Final Gate | **PASS** |

---

## Rounds 1–10 (Milestone E1)

1. **R1 (`src-tauri/src/lib.rs`)**: Persistent `#[cfg(test)]` Tokio runtime for `crate::bus()` (`40 passed`).
2. **R2 (`src-tauri/src/reset.rs`)**: Windows component check in `t7_is_another_disk` (`22 passed`).
3. **R3 (`src-tauri/src/space/client.rs`, `updates/tests.rs`)**: CRLF/inline-test stripping & `check_timeout` restoration (`33 passed`).
4. **R4 (`src-tauri/src/runner.rs`)**: Exponential backoff `300->500->750->1000ms` for `"waitFor"` (`40 passed`).
5. **R5 (`src-tauri/src/sync_bus.rs`)**: Bounded 512-item per-member outbound queue + slow-consumer drop (`6 passed`).
6. **R6 (`src-tauri/src/cdp.rs`, `runner.rs`)**: Pre-DOM selector guard, `EventWait` `Lagged` recovery, `Target.targetCrashed` reset (`55 passed`).
7. **R7 (`src-tauri/src/api.rs`)**: `ApiJson`/`OptionalApiJson` + `parse_start_req` deterministic `400` JSON errors (`26 passed`, `doors` `5 passed`).
8. **R8 (`src-tauri/src/requests.rs`, `db.rs`)**: LRU-64 `SessionStore` cap + `clear_sessions()`; SQLite `busy_timeout = 5000` (`requests` `2 passed`, `db` `4 passed`).
9. **R9 (`src-tauri/src/wasm.rs`, `schedule/tests.rs`)**: `BlockSpec` bounds, `OutOfFuel` diagnostics, DST/leap tests (`wasm` `9 passed`, `schedule` `20 passed`).
10. **R10 (`src-tauri/src/process.rs`, `scripts/check-i18n.mjs`)**: Poison-resilient `Tracker` locks + skip `*.test.ts(x)` in `check-i18n.mjs` (full `src-tauri --lib`: `746 passed; 0 failed`).

## Rounds 11–20 (Milestone E2 — Fingerprint Engine, Launch, Parity, TLS & Runtime)

11. **R11 (`src-tauri/src/launch.rs`)**: Trimmed `"profile"` / `"auto"`, cleaned desktop non-array `speech`, defaulted Android empty-speech seed, always normalized `is_default` & canonical remote order (`51 passed`).
12. **R12 (`src-tauri/src/platform_version.rs`)**: Trimmed versions, ASCII-digit checks, `match_indices("Apple M")` + `unmasked_renderer` fallback, `client_hints.platform` fallback (`15 passed`).
13. **R13 (`src-tauri/src/fingerprints.rs`)**: `retired_successor` fallback in `get()`, tightened `safe_id`, object check before `ensure_unique_id`, `_meta` preservation (`9 passed`).
14. **R14 (`src-tauri/src/gpu_caps.rs`)**: Atomic disk cache writes, corrupt cache pruning, Metal empty-`webgpu` guard, CDP error surfacing (`27 passed`).
15. **R15 (`src-tauri/src/chrome_languages.rs`)**: Strip `.codeset`/`@modifier` in `parts()` + legacy alias tests (`6 passed`).
16. **R16 (`scripts/fingerprint-schema.mjs`, `scripts/validate-fingerprints.test.mjs`)**: Added `speech-local-first-required` & `speech-remote-order-invalid`, synthetic legacy corpus tests, remediated-host skip (`19 pass`).
17. **R17 (`fingerprints/`, `scripts/build-fingerprints.mjs`)**: Atomic temp+rename ZIP writes, `.isFile()` filter, deterministic SHA-256 ZIP verified + `validate-fingerprints --strict-corpus` `220/220 PASS`.
18. **R18 (`scripts/antibot-parity-check.mjs`)**: Added `mediaDevices.getUserMedia`, `speechSynthesis.default_invariant`, `local_first`, `index0_lang` checks (`REPO_FIXABLE=0`).
19. **R19 (`src-tauri/src/space/local/proxy_tls.rs`)**: `--no-default-features` `swap_url` cfg, atomic PID-scoped `raise_sticky`, concurrent/expired/IP-SAN tests (`12 passed`).
20. **R20 (`src-tauri/src/runtime/`)**: Atomic `.download.json`/`staged.json` writes, `.swap.tmp` sweep, partial `seed_fingerprints_from_dir` rollback & `StagingCleanup` guard (`68 passed`).

## Rounds 21–30 (Milestone E3 — Node, Python & Rust SDKs)

21. **R21 (`sdks/node/src/stealthCdp.ts`)**: `closed` guard + `Page.*`-only `waitForLoad` (`7 passed`).
22. **R22 (`sdks/python/shardx/stealth_cdp.py`)**: `closed` guard, `BaseException` handshake cleanup, `Sec-WebSocket-Accept` check, `wait_for_load` (`10 passed`).
23. **R23 (`sdks/rust/src/control.rs`)**: `AtomicBool` `closed` guard + `WaitUntil` / `wait_for_load` (`172 passed`, `--no-default-features` clean).
24. **R24 (`sdks/{node,python,rust}`)**: Cross-SDK parity tests for `_meta.media_devices_custom`, `ui_language`, `speech.voices`, `iw-IL` (`22/22`, `22/22`, `21/21` pass).
25. **R25 (`sdks/python/shardx/{__init__.py,browser.py}`)**: Contextual `patchright`-free `ImportError`, `Popen` error context, early-exit poll check, safe `BrowserSession._end()` (`13 passed`).
26. **R26 (`sdks/node/src/motion.ts`)**: `pointerPos`, `withPointerLock`, `ensurePointer`, reset on `destroyPointer` (`8 passed`).
27. **R27 (`sdks/python/shardx/motion.py`)**: `pointer_pos`, lazy `asyncio.Lock`, `ensure_pointer` for sync & async sessions (`12 passed`).
28. **R28 (`sdks/rust/src/motion.rs`)**: `pointer_pos`, `ensure_pointer`, and live mock RFC 6455 WS test via `Motion::from_cdp` (`3 passed`).
29. **R29 (`sdks/{node,python,rust}`)**: Fixed `hasWebGPU`/`has_webgpu` array `limits` bug + combined 7-flag launch args parity tests (`15/15`, `15/15`, `14/14` pass).
30. **R30 (`sdks/{node,python,rust}/README.md`)**: Documented `StealthCdp`, `Motion.fromCdp`/`from_cdp`, `ensurePointer`, `busPort`/`bus_port`; full suites pass (Node 168/168, Python 209/209, Rust 175/175).

## Rounds 31–40 (Milestone E4 — MCP, OpenAPI, Team Crates & Team Server, Doors/Sync, Docs)

31. **R31 (`mcp/motion.js`, `mcp/index.js`, `mcp/security.js`)**: Per-page `Motion` session & pointer caching across tab switches, clamped off-target `ensurePointerForEntry`, stealth CDP guard (`8 passed`).
32. **R32 (`mcp/api.js`, `mcp/index.js`)**: `AbortController` timeouts (`DEFAULT_API_TIMEOUT_MS=30000`, `START_API_TIMEOUT_MS=45000`) & strict JSON validation (`9 passed`).
33. **R33 (`mcp/security.js`, `mcp/index.test.mjs`)**: IPv6 `[::1]` Host/Origin support, `Content-Length` bounds, malformed JSON `400`, clean `413` flush (`10 passed`).
34. **R34 (`openapi.yaml`)**: Synced all 46 paths / 60 operations / 47 schemas against `src-tauri/src/api.rs` & `profile.rs` (OpenAPI 3.0.3 validated).
35. **R35 (`crates/team-model/src/lib.rs`)**: Specificity-matrix permutation, `Target.folder == None`, and `reads_items` boundary tests (`14 passed`).
36. **R36 (`crates/team-wire/src/lib.rs`)**: Tightened JWT/Vouch base64url bounds and added `/wire` HTTP upgrade head framing & EOF tests (`9 passed`).
37. **R37 (`team-server/src/{auth.rs,api.rs}`)**: Fail-closed empty secret, duplicate `Authorization` & malformed `Content-Length` rejection (`214 passed`).
38. **R38 (`team-server/src/{vault.rs,store.rs}`)**: Atomic `write_private_atomic`, `1+NONCE_LEN+TAG_LEN` check, saturating lease TTL, rollback/GC tests (`216 passed`).
39. **R39 (`src-tauri/src/space/{doors.rs,sync.rs,sync/cycle.rs,sync/tests.rs}`)**: Rollback on `conflict_copy` failure, dirty-sess guard, `held_by` device filter (`29 passed`).
40. **R40 (`docs/automation-module-example/src/lib.rs`, `docs/control-bus-v2.md`)**: Synced module-vars & `--shardx-sync-group` / 512-frame queue docs; all E4 crates & MCP suites verified pass.

## Rounds 41–50 (Milestone E5 — Frontend, UI-kit, Scripts, E2E, Docs & Final Gate)

41. **R41 (`tsconfig.json`, `src/entities/profile/`, `src/shared/ui/`, `src/widgets/`)**: Excluded `src/**/*.test.ts` from app `tsconfig.json` (resolving `TS2591`), replaced `.at(-1)` (`TS2550`) with `[arr.length - 1]` in `src/shared/ui/charts.tsx`, `src/widgets/ProxyShard/PsUsage.tsx`, and `src/widgets/ToastHost/ToastHost.tsx`, added strict narrowing/parameter types in `form.test.ts`, `lock.test.ts`, `phone.test.ts`, `automationRefusals.test.ts`, `teamRefusals.test.ts`, and `chromeBookmarks.test.ts`, and audited `src/entities/profile/model/form.ts`, `src/entities/profile/lib/realGpu.ts`, and `src/entities/template/lib/settings.ts` against Rust parity (`npx tsc --noEmit` -> 0 errors).
42. **R42 (`src/entities/automation/`, `src/widgets/BlockCanvas/`, `src/features/automation-blocks/`, `scripts/check-classes.allow.json`)**: Replaced raw radius/font tokens in `BlockPicker.tsx` (`rounded-8` -> `rounded-control`) and `BlockCanvas.tsx` (`rounded-t-10`/`rounded-b-10` -> `rounded-t-tile`/`rounded-b-tile`, `rounded-4` -> `rounded-chip-sm`, `text-[10px]` -> `text-micro`, `rounded-8` -> `rounded-control`), cleared stale entries in `scripts/check-classes.allow.json`, and added `min: 0` bounds on `timeout`/`holdMs` fields in `src/entities/automation/model/palette.ts` (`npm run lint` -> 0 issues).
43. **R43 (`src/shared/api/`, `src/shared/lib/`, `npm run test:unit`)**: Fixed Windows CRLF line-continuation regexes (`/\\\n\s*/g` -> `/\\\r?\n\s*/g`) in `backendWarnings.test.ts` and `teamRefusals.test.ts`, and audited `writeQueue.ts`, `epochWrites.ts`, `backendWarnings.ts`, and `launchArgs.ts` (`npm run test:unit` -> `145 passed, 0 failed`).
44. **R44 (`src/shared/i18n/`)**: Audited `en.json`, `ru.json`, `zh.json`, and `CONTEXT.md` copy-rules compliance (`npm run check:i18n` -> `3676 keys, all called, all translated`; `npm run check:errors` -> pass).
45. **R45 (`ui-kit/`, `scripts/lib/class-rules.mjs`)**: Normalized Windows backslashes in `scripts/lib/class-rules.mjs` (`relative(root, p).replace(/\\/g, "/")`) so `ui-kit/` and `SKIP` exemptions match cross-platform without masking app rules (`check:classes` -> 0 violations; `npm --prefix ui-kit run build:lib && npm run check:kit && npm run check:contrast && npm run check:colors` -> 43 test files / 390 tests passed, 2416 contrast pairs OK, colors OK).
46. **R46 (`src/dev/mock/`, `npm run build`)**: Added missing `host_hardware` and `profile_focus_window` handlers and optional `cdp` payload mapping (`port`, `http_url`, `web_socket_debugger_url`) in `process_list` inside `src/dev/mock/handlers.ts` after auditing all frontend `invoke(...)` routes (`npm run build` -> exit 0).
47. **R47 (`scripts/` — full `npm run check`)**: Verified full `npm run check` suite (`tsc`, `lint`, `check:i18n`, `check:errors`, `check:classes`, `check:kit`, `test:scripts` 105/105, `test:unit` 145/145, `check:contrast` 2416 pairs, `check:colors`, `check:fingerprints` 220/220) passes with exit `0`.
48. **R48 (`e2e/`)**: Fixed 2 app issues and 1 mock gap surfaced by built-mock E2E (`VERDICT_WAIT_MS` `15_000` -> `1_000` in `src/shared/model/gpuCompat.ts`, `shardx\.(?:com|net|example)` in `src/entities/proxyshard/lib/planTier.ts`, and `"space-changed"` emission in `src/dev/mock/teamRights.ts`), plus updated 18 `e2e/*.spec.ts` files for OS-aware `Mod` shortcuts, ShardX copy updates, and startup timing. Targeted/previously-failing specs (`table-columns-model.spec.ts` `13/13` & `motion.spec.ts` `16/16` under `--workers=1` with original thresholds, plus remaining modified specs), `mock-backend.spec.ts` (`5/5`), and `compact`/`forced-colors` (`17/17`, `--grep-invert @visual`) passed cleanly with preview server shutdown verified.
49. **R49 (`docs/improvement-rounds-50.md`)**: Compiled tracked ledger covering Phase 0, Control Bakeoff, Tier 1, Tier 2, and Rounds 1–49 with `npm run check` passing cleanly (`exit 0`).
50. **R50 (Final Verification Gate)**: Gate 1 & Gate 2 **PASS** — `src-tauri` 756 passed / 0 failed + `--no-default-features` PASS, `team-model` 14/14, `team-wire` 9/9, `team-server` 216/216, `sdks/node` 168/168, `sdks/python` `pytest` 196/196 + `unittest` 209/209, `sdks/rust` 175/175 + `--no-default-features` PASS, `mcp` 10/10, `npm run check` PASS, `npm run build` PASS, `validate-fingerprints.mjs --strict-corpus` 220/220 PASS, `antibot-parity-check.mjs --strict` `REPO_FIXABLE=0` PASS, `control-bakeoff.mjs` PASS, Gate 2 Reviewer Shard 1/2 & Challenger PASS.
