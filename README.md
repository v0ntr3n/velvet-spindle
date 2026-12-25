# velvet-spindle

Maintained fork of [ProxyShard/ShardBrowser](https://github.com/ProxyShard/ShardBrowser) (MIT License) with cross-SDK anti-bot fingerprint parity fixes and unsigned Linux CI builds.

## Upstream Attribution

All core architecture, launcher UI, Tauri backend, and SDKs originate from **[ProxyShard/ShardBrowser](https://github.com/ProxyShard/ShardBrowser)**, licensed under the [MIT License](LICENSE) (`Copyright (c) 2026 ShardBrowser`).

## Custom Changes in This Fork

- **PR #1 — Host DPR sync, profile-OS taskbar inset, and Linux WebGPU flag parity**
  - Stopped passing `--disable-features=WebGPU` for desktop Linux profiles in `src-tauri`, matching the Node, Python, and Rust SDKs (`claims_linux_desktop` helper).
  - Added host display scale synchronization (`sync_dpr_to_real_display` / `hostScreenScale` / `host_screen_scale`) across the launcher and Node/Python/Rust SDKs for non-`profile` screen strategies (`use_host` and `cap_to_host`).
  - Preserved the profile OS taskbar inset (defaulting to `40px` for Windows profiles) in `use_host` instead of reading the host OS inset.
- **PR #2 — Unsigned Linux build CI (`.github/workflows/build-linux.yml`)**
  - Builds the unsigned Linux Tauri launcher (`.deb` + standalone binary) and Node SDK on `ubuntu-24.04`.
  - Runs Node and Rust SDK test suites.
  - Uploads the `velvet-spindle-linux-x64` workflow artifact and publishes the rolling prerelease `ci-linux-latest` (no signing secrets required).
- **Fork Updater Configuration**
  - Re-pointed `plugins.updater.endpoints` in `src-tauri/tauri.conf.json` from upstream `ProxyShard/ShardBrowser` to `v0ntr3n/velvet-spindle`.
  - Note: CI Linux builds in this fork are **unsigned** and do not publish a signed `latest.json` updater manifest.

## License

Licensed under the [MIT License](LICENSE).
