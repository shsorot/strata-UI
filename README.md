# Strata-UI

Ultra-lightweight native Rust desktop companion for [Niko1221/Strata](https://github.com/Niko1221/Strata) (`eframe` / `egui`, single standalone executable, zero Electron/WebView overhead).

## Features
- **Authentic Strata Aesthetic (Dark & Light):** Resizable 6-tab left-rail sidebar (**Monitor**, **Chat**, **Models & Profiles**, **Editors**, **HF Bundles**, **Build & Settings**) using Strata's official emerald-mint (`#34D399` / `#10B981`) design tokens, 3-bar geological brand mark, and 1-click Dark/Light theme toggle.
- **Monitor & Integrated Server Logs:** Live Decode & Prefill sparklines, GPU/RAM telemetry, session token totals, horizontal **Strata Expert Heat Bands** (`/api/expert-heat`), live VRAM reserve/lending (`/v1/vram`), 1-click `tok/s` smoke benchmark, process/slot/MTP draft tracking, and integrated Server Logs sub-tab.
- **Built-in Native Streaming Chat:** Full multi-turn SSE streaming chat inside `Strata-UI` (collapsible thinking block, system prompt, temperature/max tokens, copy/clear, zero WebView2 VRAM overhead), plus a 1-click **Open Strata Web Chat** link in the sidebar footer.
- **Strict Process & Port Isolation (Default Port `8081`):** Runs on port `8081` by default (keeping port `8080` clear for Basalt), verifies `"service": "strata"` before displaying telemetry or issuing control calls, and only monitors/terminates verified Strata processes via Win32 process-tree ancestry.
- **Unified Models & Profiles Editor:** Cached catalog of all `terminal/strata-*.json` models merged with live `/v1/models`, bidirectional Visual <-> Raw JSON editing for `--max-ctx`, `--kv`, `--chunk`, `parallel`, `effort`, `thinking`, `MTP`, `STRATA_Q4_D_PDL`, vision, collapsible Control Vectors, bundle paths, and 1-click Prebuilt Component vs Local Source Build switching.
- **Editor Integrations (Strict Strata-Only Isolation):** Auto-detects installed editors/AI tools (**VS Code**, **Zed**, **OpenCode**, **Hermes Agent**, **Continue.dev**, **Claude Code**, **Codex CLI**, **Cline / Roo Code**, **pi**, **OpenClaw**). Installs `local.strata-copilot-provider` for VS Code Copilot Chat and surgically syncs ONLY Strata's own `strata` / `strata-local` section (comment-preserving JSONC/YAML/TOML splicing + `.strata-bak-*` backups + 1-click Remove), leaving Basalt, GHCP, Claude, Gemini, OpenRouter, and default models untouched.
- **Smart Multi-File HF Bundle Downloader:** Browse Hugging Face `.strata` / `.gguf` repos with automatic role classification (`MAIN`, `PLE`, `MTP`, `VISION`), resumable SHA-256 verified batch downloads, error reporting, and 1-click profile generation.
- **Build & Settings (with Launch Prerequisite Check):** Automatic launch-time scan of Source Building (`Git`, `VS 2022 C++ Build Tools` / `Xcode CLI` / `g++`, `CMake`, `Ninja`, `CUDA 13.x` / `Metal`), Runtime (`Python`, Strata `.venv`), and Model Conversion & Quantization (`torch`, `safetensors`, `transformers`, `gguf`, `sentencepiece`, `protobuf`, `huggingface_hub`, optional `tensorflow` bridge, `uv`) with 1-click installs via **`winget`** (Windows), **Homebrew (`brew`)** (macOS), native **`apt`/`dnf`/`pacman`/`zypper`** (Linux), and `.venv pip` — plus official/fork Git management, `START-HERE.bat --update`, multi-target CUDA source builder (`strata-q4-lite.exe`, `strata.exe`, or both), centralized preferences, and Strata-profile-only Backup & Restore.

## Settings Storage
Preferences are stored strictly locally in your user profile directory (zero hardcoded paths or bundled state):
- **Windows:** `%LOCALAPPDATA%\Strata-UI\strata-ui-prefs.json`
- **macOS:** `~/Library/Application Support/Strata-UI/strata-ui-prefs.json`
- **Linux:** `~/.config/strata-ui/strata-ui-prefs.json`

## Download (Windows x64)
Download `strata-ui-v1.0.0-windows-x64.zip` (or standalone `strata-ui.exe`) from [GitHub Releases](https://github.com/shsorot/strata-UI/releases).

> **Platform roadmap:** Windows x64 is supported in `v1.0.0`. Windows ARM64 and Linux builds are planned for upcoming releases.

## Build from Source (Windows x64)
```powershell
cargo build --release
.\target\release\strata-ui.exe
```
