# Strata-UI

Ultra-lightweight native Rust desktop companion for [Niko1221/Strata](https://github.com/Niko1221/Strata) (`eframe` / `egui`, single standalone executable, zero Electron/WebView overhead).

## Features
- **Authentic Strata Aesthetic (Dark & Light):** Left-rail sidebar architecture using Strata's official emerald-mint (`#34D399` / `#10B981`) design tokens, 3-bar geological brand mark, and 1-click Dark/Light theme toggle.
- **Layered Stratigraphy Visualizations:** Live Decode & Prefill sparklines, GPU/RAM telemetry, and horizontal **Strata Expert Heat Bands** reading Strata's `/api/expert-heat` profile ranks.
- **Live VRAM Reserve / Lending (`/v1/vram`):** Lend VRAM back to games or creative tools without unloading Strata and reclaim it in 1 click.
- **Built-in Native Streaming Chat + Quick Prompt Smoke Test:** Full multi-turn SSE streaming chat page inside `Strata-UI` (collapsible thinking block, system prompt, temperature/max tokens, copy/clear, zero WebView2 VRAM overhead), plus a 1-click **Open Strata Web Chat** link and a live `tok/s` smoke test inside Monitor.
- **Strict Process & Port Isolation (Default Port `8081`):** Runs on port `8081` by default (keeping port `8080` clear for Basalt), verifies `"service": "strata"` before displaying telemetry or issuing control calls, and only monitors/terminates verified Strata processes.
- **Explicit Lifecycle + Auto-Attach to Existing/Orphaned Instances:** Launch any `strata-*.json` profile in integrated logs or a visible console window (zero hidden watchdogs), auto-attach to running or orphaned `strata*.exe` instances on startup, and kill stray processes cleanly.
- **Visual Profile & Flag Editor:** Tune `--max-ctx`, `--kv`, `--chunk`, `parallel`, `effort`, `thinking`, `MTP`, `STRATA_Q4_D_PDL`, vision reserve, and all bundle paths visually (or edit raw JSON) + timestamped Backup & Restore snapshots.
- **Smart Multi-File HF Bundle Downloader:** Browse Hugging Face `.strata` / `.gguf` repos with automatic role classification (`MAIN`, `PLE`, `MTP`, `VISION`), resumable SHA-256 verified batch downloads, and 1-click profile generation.
- **Official or Fork Git + Source Builder:** Pick any existing Strata folder, clone official or fork repos/branches, run `START-HERE.bat --update`, or compile `engine/` from source with CUDA 13 + VS 2022 + Ninja.

## Download (Windows x64)
Download `strata-ui-v1.0.0-windows-x64.zip` (or standalone `strata-ui.exe`) from [GitHub Releases](https://github.com/shsorot/strata-UI/releases).

> **Platform roadmap:** Windows x64 is supported in `v1.0.0`. Windows ARM64 and Linux builds are planned for upcoming releases.

## Build from Source (Windows x64)
```powershell
cargo build --release
.\target\release\strata-ui.exe
```
