#![allow(dead_code)]
use crate::api::LiveModelInfo;
use crate::config_mgr::{list_profiles, parse_profile_flags};
use crate::jsonc::{parse_jsonc, remove_nested_object_entry, upsert_nested_object_entry};
use crate::unsloth;
use crate::vscode_ext;
use chrono::Local;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const STRATA_PLACEHOLDER_KEY: &str = "strata-local";

#[derive(Debug, Clone, Default)]
pub struct StrataModelInfo {
    pub id: String,
    pub display_name: String,
    pub profile_filename: String,
    pub port: u16,
    pub max_ctx: u64,
    pub max_output: u64,
    pub kv: String,
    pub effort: String,
    pub thinking: bool,
    pub vision: bool,
    pub mtp: bool,
    pub family: String,
    pub uses_local_build: bool,
    pub exe: String,
    pub is_active_profile: bool,
    pub is_live_loaded: bool,
}

impl StrataModelInfo {
    pub fn ctx_label(&self) -> String {
        if self.max_ctx >= 1_048_576 {
            format!("{}M ctx", self.max_ctx / 1_048_576)
        } else {
            format!("{}K ctx", (self.max_ctx / 1024).max(1))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditorId {
    VsCode,
    VsCodium,
    UnslothStudio,
    Zed,
    OpenCode,
    Hermes,
    Continue,
    ClaudeCode,
    Codex,
    Cline,
    Pi,
    OpenClaw,
}

impl EditorId {
    pub const ALL: &'static [EditorId] = &[
        EditorId::VsCode,
        EditorId::VsCodium,
        EditorId::UnslothStudio,
        EditorId::Zed,
        EditorId::OpenCode,
        EditorId::Hermes,
        EditorId::Continue,
        EditorId::ClaudeCode,
        EditorId::Codex,
        EditorId::Cline,
        EditorId::Pi,
        EditorId::OpenClaw,
    ];

    pub fn title(&self) -> &'static str {
        match self {
            EditorId::VsCode => "VS Code (Copilot Chat + settings.json)",
            EditorId::VsCodium => "VSCodium (Open VSX Chat)",
            EditorId::UnslothStudio => "Unsloth Studio / Desktop",
            EditorId::Zed => "Zed",
            EditorId::OpenCode => "OpenCode (Desktop & CLI)",
            EditorId::Hermes => "Hermes Agent",
            EditorId::Continue => "Continue.dev",
            EditorId::ClaudeCode => "Claude Code (Isolated Profile)",
            EditorId::Codex => "Codex CLI",
            EditorId::Cline => "Cline / Roo Code",
            EditorId::Pi => "pi (pi.dev)",
            EditorId::OpenClaw => "OpenClaw",
        }
    }

    pub fn isolation_note(&self) -> &'static str {
        match self {
            EditorId::VsCode => "Installs local.strata-copilot-provider + edits only strata-copilot.serverUrl & strata/* customOAIModels",
            EditorId::VsCodium => "Sets opencode.path (if OpenCode Chat is installed) & syncs only Strata's block in OpenCode / Continue",
            EditorId::UnslothStudio => "Registers only 'Strata (Local)' (llama_cpp) in studio.db with WAL-safe SQLite backup (keeps Basalt, cloud APIs & training runs untouched)",
            EditorId::Zed => "Only edits language_models.openai_compatible[\"strata-local\"]",
            EditorId::OpenCode => "Only edits providers.strata (keeps comments, Basalt, cloud APIs & default model untouched)",
            EditorId::Hermes => "Only edits providers.strata YAML block (keeps comments, Basalt & default model untouched)",
            EditorId::Continue => "Only edits \"Strata: ...\" entries in models[]",
            EditorId::ClaudeCode => "Writes dedicated ~/.claude/strata-settings.json (never touches ~/.claude/settings.json)",
            EditorId::Codex => "Only edits [model_providers.strata] TOML block (never touches default model/provider)",
            EditorId::Cline => "Writes dedicated ~/.cline/strata-provider.json",
            EditorId::Pi => "Only edits providers.strata in ~/.pi/agent/models.json",
            EditorId::OpenClaw => "Only edits models.providers.strata in ~/.openclaw/openclaw.json",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectedEditor {
    pub id: EditorId,
    pub installed: bool,
    pub detection_reason: String,
    pub config_path: PathBuf,
    pub configured: bool,
    pub configured_url: Option<String>,
    pub configured_models: Vec<String>,
    pub vscode_ext_installed: bool,
    /// Active local web UI URL when detected (e.g. running Unsloth Studio server).
    pub web_url: Option<String>,
    /// Optional non-fatal detection warning (e.g. studio.db read issue or missing opencode.path).
    pub warning: Option<String>,
    /// VSCodium CLI path and detected Open VSX chat extensions.
    pub codium_cli: Option<PathBuf>,
    pub codium_has_opencode: bool,
    pub codium_has_continue: bool,
    /// Runnable shell command for editors that select Strata per invocation (gets a `Copy Cmd` button).
    pub launch_cmd: Option<String>,
    /// Human-readable setup note (e.g. "Reload VS Code window"); displayed as info without a `Copy Cmd` button.
    pub setup_note: Option<String>,
}

impl DetectedEditor {
    pub fn is_in_sync(&self, expected_models: &[StrataModelInfo], server_url: &str) -> bool {
        if !self.configured {
            return false;
        }
        if self.id == EditorId::VsCode && !self.vscode_ext_installed {
            return false;
        }
        if self.id == EditorId::VsCodium && ((!self.codium_has_opencode && !self.codium_has_continue) || self.warning.is_some()) {
            return false;
        }
        let expected_root = normalize_server_root(server_url);
        let expected_v1 = format!("{expected_root}/v1");
        if let Some(u) = &self.configured_url {
            if self.id == EditorId::ClaudeCode {
                if !unsloth::urls_match(Some(u), &expected_root) {
                    return false;
                }
            } else if self.id == EditorId::VsCode {
                if !unsloth::urls_match(Some(u), &expected_root) && !unsloth::urls_match(Some(u), &expected_v1) {
                    return false;
                }
            } else if !unsloth::urls_match(Some(u), &expected_v1) {
                return false;
            }
        }
        if expected_models.is_empty() {
            return true;
        }
        if self.id == EditorId::Codex {
            return true;
        }
        if self.id == EditorId::ClaudeCode {
            let first = expected_models
                .iter()
                .find(|m| m.is_active_profile)
                .or_else(|| expected_models.first());
            return first
                .map(|m| self.configured_models.iter().any(|cm| cm == &m.id))
                .unwrap_or(true);
        }
        let cur: HashSet<&str> = self.configured_models.iter().map(|s| s.as_str()).collect();
        expected_models.iter().all(|m| cur.contains(m.id.as_str()))
    }
}

pub fn normalize_server_root(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.to_ascii_lowercase().ends_with("/v1") {
        trimmed[..trimmed.len() - 3].trim_end_matches('/').to_string()
    } else if trimmed.is_empty() {
        "http://127.0.0.1:8081".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn openai_base_url(server_url: &str) -> String {
    format!("{}/v1", normalize_server_root(server_url))
}

fn infer_family(model_id: &str) -> String {
    let lower = model_id.to_ascii_lowercase();
    if lower.starts_with("qwen4") {
        "qwen4".into()
    } else if lower.starts_with("qwen3.8") || lower.contains("flash-next") {
        "qwen3.8".into()
    } else if lower.starts_with("qwen3.6") || lower.starts_with("ornith") {
        "qwen3.6".into()
    } else if lower.starts_with("hy4") {
        "hy4".into()
    } else if lower.starts_with("inkling") {
        "inkling".into()
    } else if lower.starts_with("ling") {
        "ling32".into()
    } else {
        "strata".into()
    }
}

fn prettify_model_display(model_id: &str, shape_title: Option<&str>) -> String {
    let base = model_id
        .split('-')
        .map(|tok| match tok.to_ascii_lowercase().as_str() {
            "qwen4" => "Qwen4".to_string(),
            "35b" => "35B".to_string(),
            "a3b" => "A3B".to_string(),
            "hy4" => "Hy4".to_string(),
            "mtp" => "MTP".to_string(),
            "nvfp4" => "NVFP4".to_string(),
            "iq3_s" => "IQ3_S".to_string(),
            "iq3_xxs" => "IQ3_XXS".to_string(),
            "iq2_xs" => "IQ2_XS".to_string(),
            "q2_0" => "Q2_0".to_string(),
            other => {
                let mut ch = other.chars();
                match ch.next() {
                    Some(c) => format!("{}{}", c.to_ascii_uppercase(), ch.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let base = base.replace("35B A3B", "35B-A3B");
    if !base.trim().is_empty() {
        return base;
    }
    shape_title.unwrap_or(model_id).to_string()
}

/// Reads all configured models from `<strata_root>/terminal/strata-*.json` (disk I/O; cache and call on refresh/save).
pub fn collect_profile_models(root: &Path, selected_profile: &str) -> Vec<StrataModelInfo> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();

    for entry in list_profiles(root) {
        let Ok(raw) = fs::read_to_string(&entry.path) else {
            continue;
        };
        let Ok(flags) = parse_profile_flags(&raw) else {
            continue;
        };
        let raw_val = serde_json::from_str::<Value>(&raw).ok();
        let shape_title = raw_val
            .as_ref()
            .and_then(|v| v.get("shape_title"))
            .and_then(|s| s.as_str());

        let id = if flags.model_name.trim().is_empty() {
            entry
                .filename
                .trim_start_matches("strata-")
                .trim_end_matches(".json")
                .to_string()
        } else {
            flags.model_name.trim().to_string()
        };

        let max_ctx = flags.max_ctx.max(8192);
        let max_output = (max_ctx / 8).clamp(4096, 32_768);
        let vision = !flags.vision_path.trim().is_empty();
        let mtp = !flags.mtp_path.trim().is_empty() && !flags.qwen4_mtp_mode.eq_ignore_ascii_case("off");
        let thinking = !flags.thinking.eq_ignore_ascii_case("off");
        let uses_local_build = !flags.uses_component_exe();

        seen_ids.insert(id.to_ascii_lowercase());
        out.push(StrataModelInfo {
            display_name: prettify_model_display(&id, shape_title),
            family: infer_family(&id),
            id,
            profile_filename: entry.filename.clone(),
            port: flags.port,
            max_ctx,
            max_output,
            kv: flags.kv,
            effort: flags.effort,
            thinking,
            vision,
            mtp,
            uses_local_build,
            exe: flags.exe,
            is_active_profile: entry.filename == selected_profile,
            is_live_loaded: false,
        });
    }

    out.sort_by(|a, b| {
        b.is_active_profile
            .cmp(&a.is_active_profile)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// Pure in-memory overlay of live `/v1/models` and loaded status onto cached profile models (zero disk I/O per frame).
pub fn merge_live_models(
    profile_models: &[StrataModelInfo],
    selected_profile: &str,
    live_models: &[LiveModelInfo],
    loaded_model: Option<&str>,
) -> Vec<StrataModelInfo> {
    let mut out: Vec<StrataModelInfo> = profile_models
        .iter()
        .cloned()
        .map(|mut m| {
            m.is_active_profile = m.profile_filename == selected_profile;
            m.is_live_loaded = loaded_model
                .map(|lm| lm.eq_ignore_ascii_case(&m.id))
                .unwrap_or(false)
                || live_models
                    .iter()
                    .any(|lm| lm.id.eq_ignore_ascii_case(&m.id) && lm.loaded);
            m
        })
        .collect();

    let mut seen_ids: HashSet<String> = out.iter().map(|m| m.id.to_ascii_lowercase()).collect();

    for lm in live_models {
        if lm.id.trim().is_empty() || seen_ids.contains(&lm.id.to_ascii_lowercase()) {
            continue;
        }
        let max_ctx = lm.max_ctx.unwrap_or(262_144).max(8192);
        let max_output = lm.max_output.unwrap_or((max_ctx / 8).clamp(4096, 32_768));
        seen_ids.insert(lm.id.to_ascii_lowercase());
        out.push(StrataModelInfo {
            display_name: prettify_model_display(&lm.id, None),
            family: infer_family(&lm.id),
            id: lm.id.clone(),
            profile_filename: "(live server)".into(),
            port: 8081,
            max_ctx,
            max_output,
            kv: "-".into(),
            effort: "high".into(),
            thinking: true,
            vision: lm.vision,
            mtp: false,
            uses_local_build: false,
            exe: String::new(),
            is_active_profile: false,
            is_live_loaded: lm.loaded,
        });
    }

    out.sort_by(|a, b| {
        b.is_active_profile
            .cmp(&a.is_active_profile)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// Convenience one-shot helper combining disk profile scan + live overlay.
pub fn collect_strata_models(
    root: &Path,
    selected_profile: &str,
    live_models: &[LiveModelInfo],
    loaded_model: Option<&str>,
) -> Vec<StrataModelInfo> {
    let base = collect_profile_models(root, selected_profile);
    merge_live_models(&base, selected_profile, live_models, loaded_model)
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var(var).ok().filter(|s| !s.trim().is_empty()).map(PathBuf::from)
}

fn home_dir() -> PathBuf {
    env_path("USERPROFILE")
        .or_else(|| env_path("HOME"))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn appdata_dir() -> PathBuf {
    env_path("APPDATA").unwrap_or_else(|| home_dir().join("AppData").join("Roaming"))
}

fn localappdata_dir() -> PathBuf {
    env_path("LOCALAPPDATA").unwrap_or_else(|| home_dir().join("AppData").join("Local"))
}

fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn has_extension_in_dir(ext_dir: &Path, prefixes: &[&str]) -> bool {
    let Ok(entries) = fs::read_dir(ext_dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        prefixes
            .iter()
            .any(|p| name.starts_with(&p.to_ascii_lowercase()) || name.contains(&p.to_ascii_lowercase()))
    })
}

fn has_vscode_extension_prefix(prefix: &str) -> bool {
    let Some(ext_dir) = vscode_ext::vscode_extensions_dir() else {
        return false;
    };
    has_extension_in_dir(&ext_dir, &[prefix])
}

fn find_opencode_cli() -> Option<PathBuf> {
    let desktop_cli = localappdata_dir()
        .join("Programs")
        .join("ai.opencode.desktop")
        .join("resources")
        .join("opencode-cli.exe");
    if desktop_cli.is_file() {
        return Some(desktop_cli);
    }
    find_on_path(&["opencode.exe", "opencode.cmd", "opencode"])
}

fn find_codium_cli() -> Option<PathBuf> {
    if let Some(p) = find_on_path(&["codium.cmd", "codium.exe", "codium"]) {
        return Some(p);
    }
    let candidates = [
        localappdata_dir().join("Programs").join("VSCodium").join("bin").join("codium.cmd"),
        PathBuf::from(r"C:\Program Files\VSCodium\bin\codium.cmd"),
        localappdata_dir().join("Programs").join("VSCodium").join("VSCodium.exe"),
        PathBuf::from(r"C:\Program Files\VSCodium\VSCodium.exe"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

pub fn editor_config_path(id: EditorId) -> PathBuf {
    match id {
        EditorId::VsCode => appdata_dir().join("Code").join("User").join("settings.json"),
        EditorId::VsCodium => {
            if cfg!(windows) {
                appdata_dir().join("VSCodium").join("User").join("settings.json")
            } else if cfg!(target_os = "macos") {
                home_dir()
                    .join("Library")
                    .join("Application Support")
                    .join("VSCodium")
                    .join("User")
                    .join("settings.json")
            } else {
                home_dir()
                    .join(".config")
                    .join("VSCodium")
                    .join("User")
                    .join("settings.json")
            }
        }
        EditorId::UnslothStudio => unsloth::resolve_unsloth_studio_root(&home_dir()).join("studio.db"),
        EditorId::Zed => appdata_dir().join("Zed").join("settings.json"),
        EditorId::OpenCode => {
            let dir = home_dir().join(".config").join("opencode");
            let jsonc = dir.join("opencode.jsonc");
            if jsonc.is_file() {
                jsonc
            } else {
                dir.join("opencode.json")
            }
        }
        EditorId::Hermes => {
            let local = localappdata_dir().join("hermes").join("config.yaml");
            if local.is_file() || local.parent().map(|p| p.is_dir()).unwrap_or(false) {
                local
            } else {
                home_dir().join(".hermes").join("config.yaml")
            }
        }
        EditorId::Continue => home_dir().join(".continue").join("config.json"),
        EditorId::ClaudeCode => home_dir().join(".claude").join("strata-settings.json"),
        EditorId::Codex => home_dir().join(".codex").join("config.toml"),
        EditorId::Cline => home_dir().join(".cline").join("strata-provider.json"),
        EditorId::Pi => home_dir().join(".pi").join("agent").join("models.json"),
        EditorId::OpenClaw => home_dir().join(".openclaw").join("openclaw.json"),
    }
}

pub fn detect_all_editors(active_model_id: &str, server_url: &str) -> Vec<DetectedEditor> {
    EditorId::ALL
        .iter()
        .map(|&id| detect_editor(id, active_model_id, server_url))
        .collect()
}

pub fn detect_editor(id: EditorId, active_model_id: &str, server_url: &str) -> DetectedEditor {
    let config_path = editor_config_path(id);
    let expected_v1 = openai_base_url(server_url);
    let mut installed = false;
    let mut reason = String::new();
    let mut configured = false;
    let mut configured_url = None;
    let mut configured_models = Vec::new();
    let mut vscode_ext_installed = false;
    let mut web_url = None;
    let mut warning = None;
    let mut codium_cli = None;
    let mut codium_has_opencode = false;
    let mut codium_has_continue = false;
    let mut launch_cmd = None;
    let mut setup_note = None;

    match id {
        EditorId::VsCode => {
            let exe_candidates = [
                PathBuf::from(r"C:\Program Files\Microsoft VS Code\Code.exe"),
                localappdata_dir().join("Programs").join("Microsoft VS Code").join("Code.exe"),
            ];
            if let Some(p) = exe_candidates.into_iter().find(|p| p.is_file()) {
                installed = true;
                reason = format!("Found {}", p.display());
            } else if let Some(cmd) = find_on_path(&["code.cmd", "code.exe", "code"]) {
                installed = true;
                reason = format!("Found on PATH ({})", cmd.display());
            } else if config_path.is_file() {
                installed = true;
                reason = "Found VS Code User settings.json".into();
            }

            vscode_ext_installed = vscode_ext::is_extension_installed();
            let mut model_set: Vec<String> = vscode_ext::installed_catalog_models();

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    if let Some(u) = v.get("strata-copilot.serverUrl").and_then(|s| s.as_str()) {
                        configured_url = Some(u.to_string());
                    }
                    if let Some(oai) = v.get("github.copilot.chat.customOAIModels").and_then(|o| o.as_object()) {
                        for (k, entry) in oai {
                            if let Some(mid) = k.strip_prefix("strata/") {
                                if !model_set.iter().any(|x| x == mid) {
                                    model_set.push(mid.to_string());
                                }
                                if configured_url.is_none() {
                                    if let Some(u) = entry.get("url").and_then(|s| s.as_str()) {
                                        configured_url = Some(
                                            u.trim_end_matches("/chat/completions").to_string(),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            configured = vscode_ext_installed || !model_set.is_empty();
            configured_models = model_set;
            setup_note = Some("Reload VS Code window (Ctrl+Shift+P -> Developer: Reload Window) to see Strata in Copilot Chat".into());
        }
        EditorId::VsCodium => {
            let ext_root = home_dir().join(".vscode-oss").join("extensions");
            codium_cli = find_codium_cli();
            codium_has_opencode = has_extension_in_dir(
                &ext_root,
                &["opencode-chat", "sst-dev.opencode", "kwickramasekara.opencode-chat"],
            );
            codium_has_continue = has_extension_in_dir(&ext_root, &["continue.continue"]);
            let user_dir_exists = config_path.parent().map(|p| p.is_dir()).unwrap_or(false);

            installed = config_path.is_file()
                || codium_cli.is_some()
                || user_dir_exists
                || codium_has_opencode
                || codium_has_continue;

            let mut parts = Vec::new();
            if codium_cli.is_some() {
                parts.push("codium CLI");
            }
            if config_path.is_file() {
                parts.push("settings.json");
            }
            if codium_has_opencode {
                parts.push("OpenCode Chat ext");
            }
            if codium_has_continue {
                parts.push("Continue ext");
            }
            reason = if parts.is_empty() {
                "Found VSCodium profile".into()
            } else {
                parts.join(" + ")
            };

            let mut opencode_path_ok = find_on_path(&["opencode.exe", "opencode.cmd", "opencode"]).is_some();
            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    if let Some(p) = v.get("opencode.path").and_then(|s| s.as_str()) {
                        if Path::new(p.trim()).is_file() {
                            opencode_path_ok = true;
                        }
                    }
                }
            }

            if codium_has_opencode {
                let oc_ed = detect_editor(EditorId::OpenCode, active_model_id, server_url);
                if oc_ed.configured {
                    configured = true;
                    configured_url = oc_ed.configured_url;
                    configured_models = oc_ed.configured_models;
                }
                if !opencode_path_ok {
                    warning = Some(if find_opencode_cli().is_some() {
                        "OpenCode Chat ext is installed, but opencode.path is unset in VSCodium settings.json — click Configure Strata to set it automatically.".into()
                    } else {
                        "OpenCode Chat ext is installed, but no opencode CLI executable was found. Install OpenCode or install Continue below.".into()
                    });
                }
            }
            if codium_has_continue {
                let cont_ed = detect_editor(EditorId::Continue, active_model_id, server_url);
                if cont_ed.configured {
                    configured = true;
                    if configured_url.is_none() {
                        configured_url = cont_ed.configured_url;
                    }
                    if configured_models.is_empty() {
                        configured_models = cont_ed.configured_models;
                    }
                }
            }

            setup_note = Some(if codium_has_opencode && codium_has_continue {
                "Syncs Strata in both OpenCode Chat (opencode.path + opencode.jsonc) and Continue (~/.continue/config.json).".into()
            } else if codium_has_opencode {
                "Uses OpenCode Chat sidebar: ensures opencode.path in VSCodium settings.json and syncs providers.strata.".into()
            } else if codium_has_continue {
                "Uses Continue sidebar: syncs Strata models into ~/.continue/config.json.".into()
            } else {
                "VSCodium has no built-in Chat UI. Click 'Install Continue' or 'Install OpenCode Chat' from Open VSX.".into()
            });
        }
        EditorId::UnslothStudio => {
            let home = home_dir();
            let local = localappdata_dir();
            let roaming = appdata_dir();
            let studio_root = unsloth::resolve_unsloth_studio_root(&home);
            let db_exists = config_path.is_file();

            let desktop_candidates: Vec<PathBuf> = if cfg!(windows) {
                vec![
                    local.join("Unsloth Studio (Desktop)").join("unsloth-studio.exe"),
                    local.join("Programs").join("Unsloth Studio (Desktop)").join("unsloth-studio.exe"),
                    local.join("Programs").join("Unsloth").join("unsloth-studio.exe"),
                ]
            } else if cfg!(target_os = "macos") {
                vec![PathBuf::from("/Applications/Unsloth.app/Contents/MacOS/Unsloth")]
            } else {
                vec![
                    home.join(".local").join("bin").join("unsloth-studio"),
                    PathBuf::from("/usr/bin/unsloth-studio"),
                ]
            };
            let desktop_exe = desktop_candidates.into_iter().find(|p| p.is_file());
            let venv_cli = if cfg!(windows) {
                studio_root.join("unsloth_studio").join("Scripts").join("unsloth.exe")
            } else {
                studio_root.join("unsloth_studio").join("bin").join("unsloth")
            };
            let cli_found = desktop_exe.is_some()
                || venv_cli.is_file()
                || find_on_path(&["unsloth-studio.exe", "unsloth.exe", "unsloth"]).is_some();

            let shell_dir_exists = if cfg!(windows) {
                local.join("ai.unsloth.studio").is_dir() || roaming.join("ai.unsloth.studio").is_dir()
            } else if cfg!(target_os = "macos") {
                home.join("Library")
                    .join("Application Support")
                    .join("ai.unsloth.studio")
                    .is_dir()
            } else {
                home.join(".config").join("ai.unsloth.studio").is_dir()
                    || home.join(".local").join("share").join("ai.unsloth.studio").is_dir()
            };

            web_url = unsloth::detect_running_unsloth_url(&studio_root);
            installed = db_exists
                || cli_found
                || shell_dir_exists
                || studio_root.join(".unsloth-studio-owned").is_file();

            let mut parts = Vec::new();
            if desktop_exe.is_some() || shell_dir_exists {
                parts.push("Desktop app");
            } else if cli_found {
                parts.push("CLI");
            }
            if db_exists {
                parts.push("studio.db");
            }
            if web_url.is_some() {
                parts.push("Running");
            }

            if db_exists {
                match unsloth::inspect_unsloth_db(&config_path, &expected_v1) {
                    Ok(Some(info)) => {
                        configured = info.is_enabled;
                        configured_url = Some(info.base_url);
                        configured_models = info.models;
                        parts.push(match info.provider_type.as_str() {
                            "llama_cpp" => "type:llama_cpp",
                            "custom" => "type:custom",
                            "vllm" => "type:vllm",
                            _ => "provider configured",
                        });
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warning = Some(e);
                    }
                }
            }
            reason = if parts.is_empty() {
                "Found Unsloth Studio".into()
            } else {
                parts.join(" + ")
            };
            setup_note = Some(
                "Reload Unsloth Desktop (Ctrl+R) and click the Cloud ('Connected models') icon in the model picker to use Strata models."
                    .into(),
            );
        }
        EditorId::Zed => {
            let zed_exe = localappdata_dir().join("Programs").join("Zed").join("Zed.exe");
            if zed_exe.is_file() {
                installed = true;
                reason = format!("Found {}", zed_exe.display());
            } else if let Some(cmd) = find_on_path(&["zed.exe", "zed.cmd", "zed"]) {
                installed = true;
                reason = format!("Found on PATH ({})", cmd.display());
            } else if config_path.is_file() {
                installed = true;
                reason = "Found Zed settings.json".into();
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    if let Some(st) = v
                        .get("language_models")
                        .and_then(|l| l.get("openai_compatible"))
                        .and_then(|o| o.get("strata-local"))
                    {
                        configured = true;
                        configured_url = st.get("api_url").and_then(|s| s.as_str()).map(String::from);
                        if let Some(arr) = st.get("available_models").and_then(|a| a.as_array()) {
                            configured_models = arr
                                .iter()
                                .filter_map(|m| m.get("name").and_then(|s| s.as_str()).map(String::from))
                                .collect();
                        }
                    }
                }
            }
        }
        EditorId::OpenCode => {
            let desktop_cli = localappdata_dir()
                .join("Programs")
                .join("ai.opencode.desktop")
                .join("resources")
                .join("opencode-cli.exe");
            if desktop_cli.is_file() {
                installed = true;
                reason = "Found OpenCode Desktop".into();
            } else if let Some(cmd) = find_on_path(&["opencode.exe", "opencode.cmd", "opencode"]) {
                installed = true;
                reason = format!("Found on PATH ({})", cmd.display());
            } else if config_path.is_file() {
                installed = true;
                reason = format!("Found {}", config_path.file_name().unwrap_or_default().to_string_lossy());
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    if let Some(st) = v
                        .get("providers")
                        .or_else(|| v.get("provider"))
                        .and_then(|p| p.get("strata"))
                    {
                        configured = true;
                        configured_url = st
                            .get("settings")
                            .and_then(|s| s.get("baseURL"))
                            .and_then(|s| s.as_str())
                            .map(String::from);
                        if let Some(mobj) = st.get("models").and_then(|m| m.as_object()) {
                            configured_models = mobj.keys().cloned().collect();
                            configured_models.sort();
                        }
                    }
                }
            }
        }
        EditorId::Hermes => {
            let exe = localappdata_dir().join("hermes").join("bin").join("hermes.exe");
            if exe.is_file() {
                installed = true;
                reason = format!("Found {}", exe.display());
            } else if let Some(cmd) = find_on_path(&["hermes.exe", "hermes.cmd", "hermes"]) {
                installed = true;
                reason = format!("Found on PATH ({})", cmd.display());
            } else if config_path.is_file() {
                installed = true;
                reason = "Found Hermes config.yaml".into();
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Some((url, models)) = inspect_hermes_strata_block(&raw) {
                    configured = true;
                    configured_url = url;
                    configured_models = models;
                }
            }
            let sample_model = if active_model_id.is_empty() { "qwen4-35b-a3b-compact" } else { active_model_id };
            launch_cmd = Some(format!("hermes chat --provider strata --model {sample_model}"));
        }
        EditorId::Continue => {
            if config_path.is_file() {
                installed = true;
                reason = "Found ~/.continue/config.json".into();
            } else if has_vscode_extension_prefix("continue.continue") {
                installed = true;
                reason = "Found Continue VS Code extension".into();
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    if let Some(arr) = v.get("models").and_then(|m| m.as_array()) {
                        for m in arr {
                            if is_continue_strata_entry(m) {
                                configured = true;
                                if configured_url.is_none() {
                                    configured_url = m.get("apiBase").and_then(|s| s.as_str()).map(String::from);
                                }
                                if let Some(mid) = m.get("model").and_then(|s| s.as_str()) {
                                    configured_models.push(mid.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        EditorId::ClaudeCode => {
            if let Some(cmd) = find_on_path(&["claude.exe", "claude.cmd", "claude"]) {
                installed = true;
                reason = format!("Found on PATH ({})", cmd.display());
            } else if home_dir().join(".claude").is_dir() {
                installed = true;
                reason = "Found ~/.claude directory".into();
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    configured = true;
                    configured_url = v
                        .get("env")
                        .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
                        .and_then(|s| s.as_str())
                        .map(String::from);
                    if let Some(m) = v
                        .get("env")
                        .and_then(|e| e.get("ANTHROPIC_MODEL"))
                        .and_then(|s| s.as_str())
                    {
                        configured_models.push(m.to_string());
                    }
                    if let Some(arr) = v.get("strata_models").and_then(|a| a.as_array()) {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                if !configured_models.iter().any(|x| x == s) {
                                    configured_models.push(s.to_string());
                                }
                            }
                        }
                    }
                }
            }
            launch_cmd = Some(format!("claude --settings \"{}\"", config_path.display()));
        }
        EditorId::Codex => {
            if let Some(cmd) = find_on_path(&["codex.exe", "codex.cmd", "codex"]) {
                installed = true;
                reason = format!("Found on PATH ({})", cmd.display());
            } else if config_path.is_file() || home_dir().join(".codex").is_dir() {
                installed = true;
                reason = "Found ~/.codex".into();
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Some(url) = inspect_codex_strata_block(&raw) {
                    configured = true;
                    configured_url = url;
                }
            }
            let sample_model = if active_model_id.is_empty() { "qwen4-35b-a3b-compact" } else { active_model_id };
            launch_cmd = Some(format!("set STRATA_API_KEY=strata-local && codex -c model_provider=strata -m {sample_model}"));
        }
        EditorId::Cline => {
            if has_vscode_extension_prefix("saoudrizwan.claude-dev") {
                installed = true;
                reason = "Found Cline VS Code extension".into();
            } else if has_vscode_extension_prefix("rooveterinaryinc.roo-cline") {
                installed = true;
                reason = "Found Roo Code VS Code extension".into();
            } else if config_path.is_file() || home_dir().join(".cline").is_dir() {
                installed = true;
                reason = "Found ~/.cline".into();
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    configured = true;
                    configured_url = v.get("openAiBaseUrl").and_then(|s| s.as_str()).map(String::from);
                    if let Some(arr) = v.get("availableModels").and_then(|a| a.as_array()) {
                        configured_models = arr
                            .iter()
                            .filter_map(|m| m.get("id").and_then(|s| s.as_str()).map(String::from))
                            .collect();
                    } else if let Some(id_s) = v.get("openAiModelId").and_then(|s| s.as_str()) {
                        configured_models.push(id_s.to_string());
                    }
                }
            }
        }
        EditorId::Pi => {
            if let Some(cmd) = find_on_path(&["pi.exe", "pi.cmd", "pi"]) {
                installed = true;
                reason = format!("Found on PATH ({})", cmd.display());
            } else if home_dir().join(".pi").is_dir() {
                installed = true;
                reason = "Found ~/.pi".into();
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    if let Some(st) = v.get("providers").and_then(|p| p.get("strata")) {
                        configured = true;
                        configured_url = st.get("baseUrl").and_then(|s| s.as_str()).map(String::from);
                        if let Some(arr) = st.get("models").and_then(|a| a.as_array()) {
                            configured_models = arr
                                .iter()
                                .filter_map(|m| m.get("id").and_then(|s| s.as_str()).map(String::from))
                                .collect();
                        }
                    }
                }
            }
        }
        EditorId::OpenClaw => {
            if let Some(cmd) = find_on_path(&["openclaw.exe", "openclaw.cmd", "openclaw"]) {
                installed = true;
                reason = format!("Found on PATH ({})", cmd.display());
            } else if home_dir().join(".openclaw").is_dir() {
                installed = true;
                reason = "Found ~/.openclaw".into();
            }

            if let Ok(raw) = fs::read_to_string(&config_path) {
                if let Ok(v) = parse_jsonc(&raw) {
                    if let Some(st) = v
                        .get("models")
                        .and_then(|m| m.get("providers"))
                        .and_then(|p| p.get("strata"))
                    {
                        configured = true;
                        configured_url = st.get("baseUrl").and_then(|s| s.as_str()).map(String::from);
                        if let Some(arr) = st.get("models").and_then(|a| a.as_array()) {
                            configured_models = arr
                                .iter()
                                .filter_map(|m| m.get("id").and_then(|s| s.as_str()).map(String::from))
                                .collect();
                        }
                    }
                }
            }
        }
    }

    DetectedEditor {
        id,
        installed,
        detection_reason: if installed { reason } else { "Not detected on this PC".into() },
        config_path,
        configured,
        configured_url,
        configured_models,
        vscode_ext_installed,
        web_url,
        warning,
        codium_cli,
        codium_has_opencode,
        codium_has_continue,
        launch_cmd,
        setup_note,
    }
}

// ================================================================================================
// Payload builders (strictly scoped to Strata's own provider block)
// ================================================================================================

fn build_zed_strata_provider(models: &[StrataModelInfo], server_url: &str) -> Value {
    let api_url = openai_base_url(server_url);
    let avail: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "name": m.id,
                "display_name": format!("Strata: {} ({})", m.display_name, m.ctx_label()),
                "max_tokens": m.max_ctx,
                "max_output_tokens": m.max_output,
                "reasoning_effort": if m.effort.is_empty() { "high" } else { m.effort.as_str() },
                "capabilities": {
                    "tools": true,
                    "images": m.vision,
                    "parallel_tool_calls": true,
                    "prompt_cache_key": false,
                    "chat_completions": true,
                    "interleaved_reasoning": m.thinking,
                    "max_tokens_parameter": true
                }
            })
        })
        .collect();
    json!({
        "api_url": api_url,
        "available_models": avail
    })
}

fn build_opencode_strata_provider(models: &[StrataModelInfo], server_url: &str) -> Value {
    let base_url = openai_base_url(server_url);
    let mut models_map = Map::new();
    for m in models {
        let mut tags = Vec::new();
        if m.mtp {
            tags.push("MTP");
        }
        if m.vision {
            tags.push("Vision");
        }
        let suffix = if tags.is_empty() {
            m.ctx_label()
        } else {
            format!("{} · {}", m.ctx_label(), tags.join("+"))
        };
        let input_mods = if m.vision {
            json!(["text", "image"])
        } else {
            json!(["text"])
        };
        models_map.insert(
            m.id.clone(),
            json!({
                "modelID": m.id,
                "name": format!("{} ({suffix})", m.display_name),
                "family": m.family,
                "capabilities": {
                    "tools": true,
                    "input": input_mods,
                    "output": ["text"],
                    "reasoning": {
                        "supported": m.thinking,
                        "effort": ["low", "high", "xhigh"]
                    }
                },
                "compatibility": {
                    "reasoningField": "reasoning_content"
                },
                "limit": {
                    "context": m.max_ctx,
                    "input": m.max_ctx.saturating_sub(m.max_output).max(1024),
                    "output": m.max_output
                },
                "cost": {
                    "input": 0,
                    "output": 0
                }
            }),
        );
    }

    json!({
        "name": "Strata (Local)",
        "package": "@opencode/ai/providers/openai-compatible",
        "settings": {
            "baseURL": base_url,
            "apiKey": STRATA_PLACEHOLDER_KEY,
            "headerTimeout": 600000,
            "chunkTimeout": false
        },
        "models": Value::Object(models_map)
    })
}

fn build_vscode_custom_oai_entry(m: &StrataModelInfo, server_url: &str) -> Value {
    let chat_url = format!("{}/chat/completions", openai_base_url(server_url));
    let max_in = m.max_ctx.saturating_sub(m.max_output).max(1024);
    json!({
        "name": format!("Strata: {} ({})", m.display_name, m.ctx_label()),
        "url": chat_url,
        "toolCalling": true,
        "vision": m.vision,
        "thinking": m.thinking,
        "maxInputTokens": max_in,
        "maxOutputTokens": m.max_output,
        "requiresAPIKey": false
    })
}

fn build_continue_strata_entries(models: &[StrataModelInfo], server_url: &str) -> Vec<Value> {
    let api_base = openai_base_url(server_url);
    models
        .iter()
        .map(|m| {
            json!({
                "title": format!("Strata: {} ({})", m.display_name, m.ctx_label()),
                "provider": "openai",
                "model": m.id,
                "apiBase": api_base,
                "apiKey": STRATA_PLACEHOLDER_KEY,
                "contextLength": m.max_ctx,
                "completionOptions": {
                    "maxTokens": m.max_output
                }
            })
        })
        .collect()
}

fn is_continue_strata_entry(v: &Value) -> bool {
    let title_is_strata = v
        .get("title")
        .and_then(|s| s.as_str())
        .map(|s| s.starts_with("Strata:"))
        .unwrap_or(false);
    let key_is_strata = v
        .get("apiKey")
        .and_then(|s| s.as_str())
        .map(|s| s == STRATA_PLACEHOLDER_KEY)
        .unwrap_or(false);
    title_is_strata || key_is_strata
}

fn build_claude_strata_settings(models: &[StrataModelInfo], server_url: &str) -> Value {
    let root = normalize_server_root(server_url);
    let primary = models
        .iter()
        .find(|m| m.is_active_profile)
        .or_else(|| models.first());
    let model_id = primary.map(|m| m.id.as_str()).unwrap_or("strata");
    let ctx = primary.map(|m| m.max_ctx).unwrap_or(262_144);
    let out_cap = primary.map(|m| m.max_output).unwrap_or(32_768);
    let model_ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();

    json!({
        "env": {
            "ANTHROPIC_BASE_URL": root,
            "ANTHROPIC_AUTH_TOKEN": STRATA_PLACEHOLDER_KEY,
            "ANTHROPIC_MODEL": model_id,
            "ANTHROPIC_SMALL_FAST_MODEL": model_id,
            "ANTHROPIC_DEFAULT_SONNET_MODEL": model_id,
            "ANTHROPIC_DEFAULT_OPUS_MODEL": model_id,
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": model_id,
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "DISABLE_AUTOUPDATER": "1",
            "DISABLE_TELEMETRY": "1",
            "CLAUDE_CODE_MAX_CONTEXT_TOKENS": ctx.to_string(),
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS": out_cap.to_string()
        },
        "strata_models": model_ids
    })
}

fn build_cline_strata_file(models: &[StrataModelInfo], server_url: &str) -> Value {
    let base = openai_base_url(server_url);
    let primary = models
        .iter()
        .find(|m| m.is_active_profile)
        .or_else(|| models.first());
    let model_id = primary.map(|m| m.id.as_str()).unwrap_or("strata");
    let ctx = primary.map(|m| m.max_ctx).unwrap_or(262_144);
    let out_cap = primary.map(|m| m.max_output).unwrap_or(32_768);
    let vision = primary.map(|m| m.vision).unwrap_or(true);

    let avail: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "displayName": format!("Strata: {} ({})", m.display_name, m.ctx_label()),
                "contextWindow": m.max_ctx,
                "maxTokens": m.max_output,
                "supportsImages": m.vision,
                "supportsPromptCache": true,
                "inputPrice": 0,
                "outputPrice": 0
            })
        })
        .collect();

    json!({
        "apiProvider": "openai",
        "openAiBaseUrl": base,
        "openAiApiKey": STRATA_PLACEHOLDER_KEY,
        "openAiModelId": model_id,
        "openAiModelInfo": {
            "maxTokens": out_cap,
            "contextWindow": ctx,
            "supportsImages": vision,
            "supportsPromptCache": true,
            "inputPrice": 0,
            "outputPrice": 0
        },
        "availableModels": avail
    })
}

fn build_pi_strata_provider(models: &[StrataModelInfo], server_url: &str) -> Value {
    let base = openai_base_url(server_url);
    let list: Vec<Value> = models
        .iter()
        .map(|m| {
            let input_mods = if m.vision { json!(["text", "image"]) } else { json!(["text"]) };
            json!({
                "id": m.id,
                "name": format!("{} (Strata, local)", m.display_name),
                "reasoning": m.thinking,
                "input": input_mods,
                "contextWindow": m.max_ctx,
                "maxTokens": m.max_output,
                "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }
            })
        })
        .collect();
    json!({
        "baseUrl": base,
        "api": "openai-completions",
        "apiKey": STRATA_PLACEHOLDER_KEY,
        "compat": {
            "supportsDeveloperRole": false,
            "supportsReasoningEffort": false
        },
        "models": list
    })
}

fn build_openclaw_strata_provider(models: &[StrataModelInfo], server_url: &str) -> Value {
    let base = openai_base_url(server_url);
    let list: Vec<Value> = models
        .iter()
        .map(|m| {
            let input_mods = if m.vision { json!(["text", "image"]) } else { json!(["text"]) };
            json!({
                "id": m.id,
                "name": format!("{} (Strata)", m.display_name),
                "contextWindow": m.max_ctx,
                "contextTokens": (m.max_ctx * 23192) / 32768,
                "maxTokens": m.max_output,
                "reasoning": m.thinking,
                "input": input_mods,
                "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }
            })
        })
        .collect();
    json!({
        "baseUrl": base,
        "apiKey": STRATA_PLACEHOLDER_KEY,
        "api": "openai-completions",
        "models": list
    })
}

// ================================================================================================
// Hermes YAML & Codex TOML surgical block helpers (strictly isolated to Strata's own block)
// ================================================================================================

fn build_hermes_strata_yaml_lines(models: &[StrataModelInfo], server_url: &str) -> Vec<String> {
    let base = openai_base_url(server_url);
    let max_ctx = models.iter().map(|m| m.max_ctx).max().unwrap_or(262_144);
    let mut lines = vec![
        "  strata:".to_string(),
        format!("    base_url: \"{base}\""),
        format!("    api_key: \"{STRATA_PLACEHOLDER_KEY}\""),
        format!("    context_length: {max_ctx}"),
        "    models:".to_string(),
    ];
    for m in models {
        lines.push(format!("      - {}", m.id));
    }
    lines
}

fn find_hermes_providers_bounds(lines: &[String]) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| l.trim_end() == "providers:")?;
    let mut end = lines.len();
    for (idx, line) in lines.iter().enumerate().skip(start + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.chars().take_while(|c| *c == ' ').count();
        if indent == 0 {
            end = idx;
            break;
        }
    }
    Some((start, end))
}

fn find_hermes_strata_subblock(lines: &[String], prov_start: usize, prov_end: usize) -> Option<(usize, usize)> {
    let mut sub_start = None;
    for idx in (prov_start + 1)..prov_end {
        if lines[idx].trim_end() == "  strata:" {
            sub_start = Some(idx);
            break;
        }
    }
    let s = sub_start?;
    let mut sub_end = s + 1;
    for idx in (s + 1)..prov_end {
        let trimmed = lines[idx].trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = lines[idx].chars().take_while(|c| *c == ' ').count();
        if trimmed.starts_with('#') && indent <= 2 {
            break;
        }
        if indent <= 2 {
            break;
        }
        sub_end = idx + 1;
    }
    Some((s, sub_end))
}

pub fn inspect_hermes_strata_block(raw: &str) -> Option<(Option<String>, Vec<String>)> {
    let lines: Vec<String> = raw.lines().map(|l| l.trim_end_matches('\r').to_string()).collect();
    let (ps, pe) = find_hermes_providers_bounds(&lines)?;
    let (ss, se) = find_hermes_strata_subblock(&lines, ps, pe)?;
    let mut url = None;
    let mut models = Vec::new();
    let mut in_models = false;
    for line in &lines[ss + 1..se] {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("base_url:") {
            url = Some(rest.trim().trim_matches('"').trim_matches('\'').to_string());
            in_models = false;
        } else if trimmed == "models:" {
            in_models = true;
        } else if in_models && trimmed.starts_with("- ") {
            models.push(trimmed[2..].trim().trim_matches('"').trim_matches('\'').to_string());
        } else if !trimmed.starts_with('-') {
            in_models = false;
        }
    }
    Some((url, models))
}

pub fn upsert_hermes_strata_yaml(raw: &str, models: &[StrataModelInfo], server_url: &str) -> String {
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let block = build_hermes_strata_yaml_lines(models, server_url);

    if raw.trim().is_empty() {
        let mut out = vec!["providers:".to_string()];
        out.extend(block);
        return out.join(nl) + nl;
    }

    let mut lines: Vec<String> = raw.lines().map(|l| l.trim_end_matches('\r').to_string()).collect();
    if let Some((ps, pe)) = find_hermes_providers_bounds(&lines) {
        if let Some((ss, se)) = find_hermes_strata_subblock(&lines, ps, pe) {
            lines.splice(ss..se, block);
        } else {
            // Insert right after the last non-blank, non-comment content line inside `providers:`.
            let mut insert_at = ps + 1;
            for idx in (ps + 1)..pe {
                let t = lines[idx].trim();
                if !t.is_empty() && !t.starts_with('#') {
                    insert_at = idx + 1;
                }
            }
            let mut to_insert = Vec::with_capacity(block.len() + 1);
            if insert_at > ps + 1 {
                to_insert.push(String::new());
            }
            to_insert.extend(block);
            lines.splice(insert_at..insert_at, to_insert);
        }
    } else {
        if !lines.last().map(|l| l.trim().is_empty()).unwrap_or(true) {
            lines.push(String::new());
        }
        lines.push("providers:".to_string());
        lines.extend(block);
    }

    lines.join(nl) + nl
}

pub fn remove_hermes_strata_yaml(raw: &str) -> Option<String> {
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = raw.lines().map(|l| l.trim_end_matches('\r').to_string()).collect();
    let (ps, pe) = find_hermes_providers_bounds(&lines)?;
    let (ss, se) = find_hermes_strata_subblock(&lines, ps, pe)?;
    let del_start = if ss > ps + 1 && lines[ss - 1].trim().is_empty() {
        ss - 1
    } else {
        ss
    };
    lines.drain(del_start..se);
    Some(lines.join(nl) + nl)
}

fn build_codex_strata_toml_block(server_url: &str) -> String {
    let base = openai_base_url(server_url);
    format!(
        "[model_providers.strata]\n\
         name = \"Strata (local)\"\n\
         base_url = \"{base}\"\n\
         wire_api = \"responses\"\n\
         env_key = \"STRATA_API_KEY\"\n\
         stream_idle_timeout_ms = 600000\n\
         \n\
         [model_providers.strata.capabilities]\n\
         remote_compaction = \"unsupported\""
    )
}

fn is_codex_strata_header(trimmed: &str) -> bool {
    trimmed == "[model_providers.strata]" || trimmed.starts_with("[model_providers.strata.")
}

pub fn inspect_codex_strata_block(raw: &str) -> Option<Option<String>> {
    let mut in_strata = false;
    let mut found = false;
    let mut url = None;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            in_strata = is_codex_strata_header(t);
            if in_strata {
                found = true;
            }
            continue;
        }
        if in_strata {
            if let Some(rest) = t.strip_prefix("base_url") {
                if let Some(eq) = rest.trim_start().strip_prefix('=') {
                    url = Some(eq.trim().trim_matches('"').trim_matches('\'').to_string());
                }
            }
        }
    }
    found.then_some(url)
}

pub fn remove_codex_strata_toml(raw: &str) -> Option<String> {
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut kept = Vec::new();
    let mut skipping = false;
    let mut removed_any = false;
    for line in raw.lines() {
        let l = line.trim_end_matches('\r');
        let t = l.trim();
        if t.starts_with('[') && t.ends_with(']') {
            if is_codex_strata_header(t) {
                skipping = true;
                removed_any = true;
                while kept.last().map(|x: &String| x.trim().is_empty()).unwrap_or(false) {
                    kept.pop();
                }
                continue;
            } else {
                if skipping && !kept.is_empty() {
                    kept.push(String::new());
                }
                skipping = false;
            }
        }
        if !skipping {
            kept.push(l.to_string());
        }
    }
    if !removed_any {
        return None;
    }
    while kept.last().map(|x| x.trim().is_empty()).unwrap_or(false) {
        kept.pop();
    }
    if kept.is_empty() {
        Some(String::new())
    } else {
        Some(kept.join(nl) + nl)
    }
}

pub fn upsert_codex_strata_toml(raw: &str, server_url: &str) -> String {
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let cleaned = remove_codex_strata_toml(raw).unwrap_or_else(|| raw.to_string());
    let block = build_codex_strata_toml_block(server_url).replace('\n', nl);
    let trimmed = cleaned.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        format!("{block}{nl}")
    } else {
        format!("{trimmed}{nl}{nl}{block}{nl}")
    }
}

// ================================================================================================
// Safe file write with timestamped backup + per-editor Configure / Remove / Preview
// ================================================================================================

fn write_with_backup(path: &Path, new_content: &str) -> Result<bool, String> {
    if let Ok(existing) = fs::read_to_string(path) {
        if existing == new_content {
            return Ok(false);
        }
        let ts = Local::now().format("%Y%m%d-%H%M%S");
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let bak = path.with_file_name(format!("{name}.strata-bak-{ts}"));
        let _ = fs::copy(path, bak);
    } else if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    fs::write(path, new_content).map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
    Ok(true)
}

pub fn configure_editor(
    id: EditorId,
    models: &[StrataModelInfo],
    server_url: &str,
    strata_root: Option<&Path>,
) -> Result<String, String> {
    if models.is_empty() {
        return Err("Select at least one Strata model to sync.".into());
    }
    let path = editor_config_path(id);
    configure_editor_at(id, &path, models, server_url, true, strata_root)
}

pub fn configure_editor_at(
    id: EditorId,
    path: &Path,
    models: &[StrataModelInfo],
    server_url: &str,
    touch_vscode_ext: bool,
    strata_root: Option<&Path>,
) -> Result<String, String> {
    let root_url = normalize_server_root(server_url);
    match id {
        EditorId::VsCode => {
            if touch_vscode_ext {
                vscode_ext::install_or_update_extension(models, &root_url)?;
            }
            let raw = fs::read_to_string(path).unwrap_or_else(|_| "{\n}\n".into());
            // 1) Set strata-copilot.serverUrl
            let mut updated = upsert_nested_object_entry(
                &raw,
                &[],
                "strata-copilot.serverUrl",
                &Value::String(root_url.clone()),
            )?;
            // 2) Clean stale strata/* keys from github.copilot.chat.customOAIModels while keeping all non-strata/* entries untouched
            let wanted_keys: HashSet<String> = models.iter().map(|m| format!("strata/{}", m.id)).collect();
            if let Ok(parsed) = parse_jsonc(&updated) {
                if let Some(oai) = parsed
                    .get("github.copilot.chat.customOAIModels")
                    .and_then(|o| o.as_object())
                {
                    let stale: Vec<String> = oai
                        .keys()
                        .filter(|k| k.starts_with("strata/") && !wanted_keys.contains(*k))
                        .cloned()
                        .collect();
                    for sk in stale {
                        if let Some(next) = remove_nested_object_entry(
                            &updated,
                            &["github.copilot.chat.customOAIModels"],
                            &sk,
                        )? {
                            updated = next;
                        }
                    }
                }
            }
            for m in models {
                let k = format!("strata/{}", m.id);
                let entry = build_vscode_custom_oai_entry(m, &root_url);
                updated = upsert_nested_object_entry(
                    &updated,
                    &["github.copilot.chat.customOAIModels"],
                    &k,
                    &entry,
                )?;
            }
            let _ = write_with_backup(path, &updated)?;
            Ok(format!(
                "Configured VS Code (local.strata-copilot-provider + settings.json) with {} model(s). Reload VS Code window.",
                models.len()
            ))
        }
        EditorId::VsCodium => {
            let ext_root = home_dir().join(".vscode-oss").join("extensions");
            let has_oc = has_extension_in_dir(
                &ext_root,
                &["opencode-chat", "sst-dev.opencode", "kwickramasekara.opencode-chat"],
            );
            let has_cont = has_extension_in_dir(&ext_root, &["continue.continue"]);
            let mut steps = Vec::new();

            if has_oc {
                if let Some(cli) = find_opencode_cli() {
                    let raw = fs::read_to_string(path).unwrap_or_else(|_| "{\n}\n".into());
                    let updated = upsert_nested_object_entry(
                        &raw,
                        &[],
                        "opencode.path",
                        &Value::String(cli.display().to_string()),
                    )?;
                    let _ = write_with_backup(path, &updated)?;
                    steps.push("opencode.path set".to_string());
                    let oc_path = editor_config_path(EditorId::OpenCode);
                    let _ = configure_editor_at(EditorId::OpenCode, &oc_path, models, &root_url, false, strata_root)?;
                    steps.push(format!("OpenCode synced ({} model(s))", models.len()));
                    let _ = reload_opencode_cli(&cli);
                } else {
                    let oc_path = editor_config_path(EditorId::OpenCode);
                    let _ = configure_editor_at(EditorId::OpenCode, &oc_path, models, &root_url, false, strata_root)?;
                    steps.push(format!("OpenCode synced ({} model(s))", models.len()));
                }
            }

            if has_cont {
                let cont_path = editor_config_path(EditorId::Continue);
                let _ = configure_editor_at(EditorId::Continue, &cont_path, models, &root_url, false, strata_root)?;
                steps.push(format!("Continue synced ({} model(s))", models.len()));
            }

            if steps.is_empty() {
                let cont_path = editor_config_path(EditorId::Continue);
                let _ = configure_editor_at(EditorId::Continue, &cont_path, models, &root_url, false, strata_root)?;
                return Ok(format!(
                    "Pre-synced Continue config with {} Strata model(s). Click 'Install Continue' or 'Install OpenCode Chat' to add a Chat sidebar to VSCodium.",
                    models.len()
                ));
            }
            Ok(format!("Configured VSCodium: {}.", steps.join(" + ")))
        }
        EditorId::UnslothStudio => {
            unsloth::upsert_unsloth_strata_provider(strata_root, path, models, &root_url)
        }
        EditorId::Zed => {
            let raw = fs::read_to_string(path).unwrap_or_else(|_| "{\n}\n".into());
            let val = build_zed_strata_provider(models, &root_url);
            let updated = upsert_nested_object_entry(
                &raw,
                &["language_models", "openai_compatible"],
                "strata-local",
                &val,
            )?;
            let changed = write_with_backup(path, &updated)?;
            Ok(if changed {
                format!("Synced Zed strata-local with {} model(s).", models.len())
            } else {
                "Zed strata-local is already up to date.".into()
            })
        }
        EditorId::OpenCode => {
            let raw = fs::read_to_string(path).unwrap_or_else(|_| "{\n}\n".into());
            let val = build_opencode_strata_provider(models, &root_url);
            let updated = upsert_nested_object_entry(&raw, &["providers"], "strata", &val)?;
            let changed = write_with_backup(path, &updated)?;
            Ok(if changed {
                format!("Synced OpenCode providers.strata with {} model(s).", models.len())
            } else {
                "OpenCode providers.strata is already up to date.".into()
            })
        }
        EditorId::Hermes => {
            let raw = fs::read_to_string(path).unwrap_or_default();
            let updated = upsert_hermes_strata_yaml(&raw, models, &root_url);
            let changed = write_with_backup(path, &updated)?;
            Ok(if changed {
                format!("Synced Hermes providers.strata with {} model(s).", models.len())
            } else {
                "Hermes providers.strata is already up to date.".into()
            })
        }
        EditorId::Continue => {
            let raw = fs::read_to_string(path).unwrap_or_else(|_| "{\n  \"models\": []\n}\n".into());
            let parsed = parse_jsonc(&raw)?;
            let mut list: Vec<Value> = parsed
                .get("models")
                .and_then(|m| m.as_array())
                .cloned()
                .unwrap_or_default();
            list.retain(|item| !is_continue_strata_entry(item));
            list.extend(build_continue_strata_entries(models, &root_url));
            let updated = upsert_nested_object_entry(&raw, &[], "models", &Value::Array(list))?;
            let changed = write_with_backup(path, &updated)?;
            Ok(if changed {
                format!("Synced Continue.dev with {} Strata model(s).", models.len())
            } else {
                "Continue.dev is already up to date.".into()
            })
        }
        EditorId::ClaudeCode => {
            let val = build_claude_strata_settings(models, &root_url);
            let pretty = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())? + "\n";
            let changed = write_with_backup(path, &pretty)?;
            Ok(if changed {
                format!("Wrote isolated Claude Code profile {} (kept ~/.claude/settings.json untouched).", path.display())
            } else {
                "Claude Code strata-settings.json is already up to date.".into()
            })
        }
        EditorId::Codex => {
            let raw = fs::read_to_string(path).unwrap_or_default();
            let updated = upsert_codex_strata_toml(&raw, &root_url);
            let changed = write_with_backup(path, &updated)?;
            Ok(if changed {
                "Synced Codex [model_providers.strata] block.".into()
            } else {
                "Codex [model_providers.strata] is already up to date.".into()
            })
        }
        EditorId::Cline => {
            let val = build_cline_strata_file(models, &root_url);
            let pretty = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())? + "\n";
            let changed = write_with_backup(path, &pretty)?;
            Ok(if changed {
                format!("Wrote Cline Strata provider file with {} model(s).", models.len())
            } else {
                "Cline strata-provider.json is already up to date.".into()
            })
        }
        EditorId::Pi => {
            let raw = fs::read_to_string(path).unwrap_or_else(|_| "{\n}\n".into());
            let val = build_pi_strata_provider(models, &root_url);
            let updated = upsert_nested_object_entry(&raw, &["providers"], "strata", &val)?;
            let changed = write_with_backup(path, &updated)?;
            Ok(if changed {
                format!("Synced pi providers.strata with {} model(s).", models.len())
            } else {
                "pi providers.strata is already up to date.".into()
            })
        }
        EditorId::OpenClaw => {
            let raw = fs::read_to_string(path).unwrap_or_else(|_| "{\n}\n".into());
            let val = build_openclaw_strata_provider(models, &root_url);
            let updated = upsert_nested_object_entry(&raw, &["models", "providers"], "strata", &val)?;
            let changed = write_with_backup(path, &updated)?;
            Ok(if changed {
                format!("Synced OpenClaw models.providers.strata with {} model(s).", models.len())
            } else {
                "OpenClaw models.providers.strata is already up to date.".into()
            })
        }
    }
}

pub fn remove_editor_strata(
    id: EditorId,
    server_url: &str,
    strata_root: Option<&Path>,
) -> Result<String, String> {
    let path = editor_config_path(id);
    remove_editor_strata_at(id, &path, true, server_url, strata_root)
}

pub fn remove_editor_strata_at(
    id: EditorId,
    path: &Path,
    touch_vscode_ext: bool,
    server_url: &str,
    strata_root: Option<&Path>,
) -> Result<String, String> {
    match id {
        EditorId::VsCode => {
            let ext_removed = if touch_vscode_ext {
                vscode_ext::remove_extension()?
            } else {
                false
            };
            let mut settings_removed = false;
            if let Ok(raw) = fs::read_to_string(path) {
                let mut cur = raw.clone();
                if let Some(next) = remove_nested_object_entry(&cur, &[], "strata-copilot.serverUrl")? {
                    cur = next;
                    settings_removed = true;
                }
                if let Ok(parsed) = parse_jsonc(&cur) {
                    if let Some(oai) = parsed
                        .get("github.copilot.chat.customOAIModels")
                        .and_then(|o| o.as_object())
                    {
                        let strata_keys: Vec<String> = oai
                            .keys()
                            .filter(|k| k.starts_with("strata/"))
                            .cloned()
                            .collect();
                        for k in strata_keys {
                            if let Some(next) = remove_nested_object_entry(
                                &cur,
                                &["github.copilot.chat.customOAIModels"],
                                &k,
                            )? {
                                cur = next;
                                settings_removed = true;
                            }
                        }
                    }
                }
                if settings_removed {
                    let _ = write_with_backup(path, &cur)?;
                }
            }
            if ext_removed || settings_removed {
                Ok("Removed Strata extension and strata/* settings from VS Code.".into())
            } else {
                Ok("No Strata entries found in VS Code.".into())
            }
        }
        EditorId::VsCodium => {
            // Preserve shared opencode.path in VSCodium settings.json; remove only Strata's provider blocks.
            let mut parts = Vec::new();
            let oc_path = editor_config_path(EditorId::OpenCode);
            if oc_path.is_file() {
                let msg = remove_editor_strata_at(EditorId::OpenCode, &oc_path, false, server_url, strata_root)?;
                if msg.starts_with("Removed") {
                    parts.push(msg);
                }
            }
            let cont_path = editor_config_path(EditorId::Continue);
            if cont_path.is_file() {
                let msg = remove_editor_strata_at(EditorId::Continue, &cont_path, false, server_url, strata_root)?;
                if msg.starts_with("Removed") {
                    parts.push(msg);
                }
            }
            if parts.is_empty() {
                Ok("No Strata entries found in VSCodium chat extensions.".into())
            } else {
                Ok(parts.join(" "))
            }
        }
        EditorId::UnslothStudio => {
            unsloth::remove_unsloth_strata_provider(strata_root, path, server_url)
        }
        EditorId::Zed => {
            let Ok(raw) = fs::read_to_string(path) else {
                return Ok("Zed settings.json not found.".into());
            };
            if let Some(updated) = remove_nested_object_entry(
                &raw,
                &["language_models", "openai_compatible"],
                "strata-local",
            )? {
                let _ = write_with_backup(path, &updated)?;
                Ok("Removed strata-local from Zed settings.json.".into())
            } else {
                Ok("No strata-local entry found in Zed.".into())
            }
        }
        EditorId::OpenCode => {
            let Ok(raw) = fs::read_to_string(path) else {
                return Ok("OpenCode config not found.".into());
            };
            if let Some(updated) = remove_nested_object_entry(&raw, &["providers"], "strata")? {
                let _ = write_with_backup(path, &updated)?;
                Ok("Removed providers.strata from OpenCode config.".into())
            } else {
                Ok("No providers.strata entry found in OpenCode.".into())
            }
        }
        EditorId::Hermes => {
            let Ok(raw) = fs::read_to_string(path) else {
                return Ok("Hermes config.yaml not found.".into());
            };
            if let Some(updated) = remove_hermes_strata_yaml(&raw) {
                let _ = write_with_backup(path, &updated)?;
                Ok("Removed providers.strata from Hermes config.yaml.".into())
            } else {
                Ok("No providers.strata block found in Hermes.".into())
            }
        }
        EditorId::Continue => {
            let Ok(raw) = fs::read_to_string(path) else {
                return Ok("Continue config.json not found.".into());
            };
            let parsed = parse_jsonc(&raw)?;
            let mut list: Vec<Value> = parsed
                .get("models")
                .and_then(|m| m.as_array())
                .cloned()
                .unwrap_or_default();
            let before = list.len();
            list.retain(|item| !is_continue_strata_entry(item));
            if list.len() == before {
                return Ok("No Strata models found in Continue.dev.".into());
            }
            let removed_n = before - list.len();
            let updated = upsert_nested_object_entry(&raw, &[], "models", &Value::Array(list))?;
            let _ = write_with_backup(path, &updated)?;
            Ok(format!("Removed {removed_n} Strata model(s) from Continue.dev."))
        }
        EditorId::ClaudeCode | EditorId::Cline => {
            if path.is_file() {
                fs::remove_file(path).map_err(|e| format!("Cannot remove {}: {e}", path.display()))?;
                Ok(format!("Removed {}", path.file_name().unwrap_or_default().to_string_lossy()))
            } else {
                Ok("No dedicated Strata config file found.".into())
            }
        }
        EditorId::Codex => {
            let Ok(raw) = fs::read_to_string(path) else {
                return Ok("Codex config.toml not found.".into());
            };
            if let Some(updated) = remove_codex_strata_toml(&raw) {
                let _ = write_with_backup(path, &updated)?;
                Ok("Removed [model_providers.strata] from Codex config.toml.".into())
            } else {
                Ok("No [model_providers.strata] block found in Codex.".into())
            }
        }
        EditorId::Pi => {
            let Ok(raw) = fs::read_to_string(path) else {
                return Ok("pi models.json not found.".into());
            };
            if let Some(updated) = remove_nested_object_entry(&raw, &["providers"], "strata")? {
                let _ = write_with_backup(path, &updated)?;
                Ok("Removed providers.strata from pi models.json.".into())
            } else {
                Ok("No providers.strata entry found in pi.".into())
            }
        }
        EditorId::OpenClaw => {
            let Ok(raw) = fs::read_to_string(path) else {
                return Ok("OpenClaw config not found.".into());
            };
            if let Some(updated) = remove_nested_object_entry(&raw, &["models", "providers"], "strata")? {
                let _ = write_with_backup(path, &updated)?;
                Ok("Removed models.providers.strata from OpenClaw.".into())
            } else {
                Ok("No models.providers.strata entry found in OpenClaw.".into())
            }
        }
    }
}

/// Renders the exact Strata-only snippet that will be inserted/updated for this editor.
pub fn preview_editor_snippet(id: EditorId, models: &[StrataModelInfo], server_url: &str) -> String {
    let root = normalize_server_root(server_url);
    match id {
        EditorId::VsCode => {
            let mut custom = Map::new();
            for m in models {
                custom.insert(format!("strata/{}", m.id), build_vscode_custom_oai_entry(m, &root));
            }
            let obj = json!({
                "strata-copilot.serverUrl": root,
                "github.copilot.chat.customOAIModels": Value::Object(custom)
            });
            format!(
                "// + Installs extension ~/.vscode/extensions/{}\n{}",
                vscode_ext::EXT_FOLDER,
                serde_json::to_string_pretty(&obj).unwrap_or_default()
            )
        }
        EditorId::VsCodium => {
            let cli_hint = find_opencode_cli()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<opencode-cli>".into());
            format!(
                "// VSCodium settings.json (if OpenCode Chat ext is installed):\n{}\n\n// + Syncs providers.strata (OpenCode) and/or Strata entries (Continue)",
                serde_json::to_string_pretty(&json!({ "opencode.path": cli_hint })).unwrap_or_default()
            )
        }
        EditorId::UnslothStudio => unsloth::preview_unsloth_row(models, &root),
        EditorId::Zed => serde_json::to_string_pretty(&json!({
            "language_models": {
                "openai_compatible": {
                    "strata-local": build_zed_strata_provider(models, &root)
                }
            }
        }))
        .unwrap_or_default(),
        EditorId::OpenCode => serde_json::to_string_pretty(&json!({
            "providers": {
                "strata": build_opencode_strata_provider(models, &root)
            }
        }))
        .unwrap_or_default(),
        EditorId::Hermes => format!(
            "providers:\n{}",
            build_hermes_strata_yaml_lines(models, &root).join("\n")
        ),
        EditorId::Continue => {
            serde_json::to_string_pretty(&Value::Array(build_continue_strata_entries(models, &root)))
                .unwrap_or_default()
        }
        EditorId::ClaudeCode => {
            serde_json::to_string_pretty(&build_claude_strata_settings(models, &root))
                .unwrap_or_default()
        }
        EditorId::Codex => build_codex_strata_toml_block(&root),
        EditorId::Cline => {
            serde_json::to_string_pretty(&build_cline_strata_file(models, &root)).unwrap_or_default()
        }
        EditorId::Pi => serde_json::to_string_pretty(&json!({
            "providers": {
                "strata": build_pi_strata_provider(models, &root)
            }
        }))
        .unwrap_or_default(),
        EditorId::OpenClaw => serde_json::to_string_pretty(&json!({
            "models": {
                "providers": {
                    "strata": build_openclaw_strata_provider(models, &root)
                }
            }
        }))
        .unwrap_or_default(),
    }
}

fn reload_opencode_cli(cli: &Path) -> Result<(), String> {
    let mut cmd = Command::new(cli);
    cmd.arg("reload");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn install_codium_extension(cli: &Path, extension_id: &str) -> Result<String, String> {
    #[cfg(windows)]
    let mut cmd = if cli
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
        .unwrap_or(false)
    {
        let mut c = Command::new("cmd");
        c.raw_arg(format!(
            "/C \"\"{}\" --install-extension \"{}\"",
            cli.display(),
            extension_id
        ));
        c
    } else {
        let mut c = Command::new(cli);
        c.args(["--install-extension", extension_id]);
        c
    };

    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new(cli);
        c.args(["--install-extension", extension_id]);
        c
    };

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd
        .output()
        .map_err(|e| format!("Failed invoking VSCodium CLI: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(format!(
            "Installed {extension_id} in VSCodium ({}).",
            stdout.lines().last().unwrap_or("OK")
        ))
    } else {
        Err(format!(
            "Extension install failed: {}",
            if stderr.is_empty() { stdout } else { stderr }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn sample_models() -> Vec<StrataModelInfo> {
        vec![
            StrataModelInfo {
                id: "qwen4-35b-a3b-compact-uncensored".into(),
                display_name: "Qwen4 35B-A3B Compact Uncensored".into(),
                profile_filename: "strata-qwen4-35b-a3b-compact-uncensored.json".into(),
                port: 8081,
                max_ctx: 262_144,
                max_output: 32_768,
                kv: "int8".into(),
                effort: "high".into(),
                thinking: true,
                vision: true,
                mtp: true,
                family: "qwen4".into(),
                is_active_profile: true,
                ..Default::default()
            },
            StrataModelInfo {
                id: "qwen4-35b-a3b-compact".into(),
                display_name: "Qwen4 35B-A3B Compact".into(),
                profile_filename: "strata-qwen4-35b-a3b-compact.json".into(),
                port: 8081,
                max_ctx: 262_144,
                max_output: 32_768,
                kv: "int8".into(),
                effort: "high".into(),
                thinking: true,
                vision: true,
                mtp: true,
                family: "qwen4".into(),
                ..Default::default()
            },
        ]
    }

    fn temp_file(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("strata_ui_ed_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn hermes_yaml_isolation_preserves_basalt_and_comments() {
        let initial = "\
# Top comment
model:
  default: \"Qwen4-35B-A3B-Heretic\"
  provider: \"basalt\"

providers:
  basalt:
    base_url: \"http://127.0.0.1:8080/v1\"
    api_key: \"basalt-local\"
    models:
      - Qwen4-35B-A3B-Heretic

  # Keep this trailing provider comment
other_section:
  enabled: true
";
        let models = sample_models();
        let added = upsert_hermes_strata_yaml(initial, &models, "http://127.0.0.1:8081");
        assert!(added.contains("provider: \"basalt\""));
        assert!(added.contains("  basalt:"));
        assert!(added.contains("# Keep this trailing provider comment"));
        assert!(added.contains("other_section:"));
        let (url, found_models) = inspect_hermes_strata_block(&added).expect("strata block present");
        assert_eq!(url.as_deref(), Some("http://127.0.0.1:8081/v1"));
        assert_eq!(found_models, vec!["qwen4-35b-a3b-compact-uncensored", "qwen4-35b-a3b-compact"]);

        // Update port without duplicating block
        let updated = upsert_hermes_strata_yaml(&added, &models[..1], "http://127.0.0.1:8090");
        assert_eq!(updated.matches("  strata:").count(), 1);
        let (url2, found2) = inspect_hermes_strata_block(&updated).unwrap();
        assert_eq!(url2.as_deref(), Some("http://127.0.0.1:8090/v1"));
        assert_eq!(found2, vec!["qwen4-35b-a3b-compact-uncensored"]);

        // Remove cleanly
        let removed = remove_hermes_strata_yaml(&updated).expect("removed");
        assert!(inspect_hermes_strata_block(&removed).is_none());
        assert!(removed.contains("  basalt:"));
        assert!(removed.contains("# Keep this trailing provider comment"));
        assert!(removed.contains("other_section:"));
    }

    #[test]
    fn codex_toml_isolation_preserves_other_providers() {
        let initial = "\
model = \"gpt-5\"
model_provider = \"openai\"

[model_providers.gemini]
base_url = \"https://generativelanguage.googleapis.com\"
";
        let updated = upsert_codex_strata_toml(initial, "http://127.0.0.1:8081");
        assert!(updated.contains("model_provider = \"openai\""));
        assert!(updated.contains("[model_providers.gemini]"));
        assert_eq!(
            inspect_codex_strata_block(&updated),
            Some(Some("http://127.0.0.1:8081/v1".into()))
        );
        let removed = remove_codex_strata_toml(&updated).unwrap();
        assert!(inspect_codex_strata_block(&removed).is_none());
        assert!(removed.contains("[model_providers.gemini]"));
    }

    #[test]
    fn vscode_settings_isolation_preserves_other_oai_models_and_comments() {
        let p = temp_file("settings.json");
        let initial = r#"{
  // User comment
  "github.copilot.chat.customOAIModels": {
    "gemini/gemini-2.5-pro": {
      "name": "Gemini",
      "url": "https://example.com"
    }
  }
}
"#;
        fs::write(&p, initial).unwrap();
        let models = sample_models();
        configure_editor_at(EditorId::VsCode, &p, &models, "http://127.0.0.1:8081", false, None).unwrap();
        let after = fs::read_to_string(&p).unwrap();
        assert!(after.contains("// User comment"));
        let v = parse_jsonc(&after).unwrap();
        assert_eq!(v["strata-copilot.serverUrl"], "http://127.0.0.1:8081");
        assert!(v["github.copilot.chat.customOAIModels"]["gemini/gemini-2.5-pro"].is_object());
        assert!(v["github.copilot.chat.customOAIModels"]["strata/qwen4-35b-a3b-compact-uncensored"].is_object());
        assert!(v["github.copilot.chat.customOAIModels"]["strata/qwen4-35b-a3b-compact"].is_object());

        remove_editor_strata_at(EditorId::VsCode, &p, false, "http://127.0.0.1:8081", None).unwrap();
        let after_rm = fs::read_to_string(&p).unwrap();
        assert!(after_rm.contains("// User comment"));
        let v2 = parse_jsonc(&after_rm).unwrap();
        assert!(v2.get("strata-copilot.serverUrl").is_none());
        assert!(v2["github.copilot.chat.customOAIModels"].get("strata/qwen4-35b-a3b-compact").is_none());
        assert!(v2["github.copilot.chat.customOAIModels"]["gemini/gemini-2.5-pro"].is_object());

        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn zed_opencode_continue_isolation_preserves_basalt_and_other_providers() {
        let models = sample_models();

        // Zed
        let zed_p = temp_file("zed-settings.json");
        fs::write(
            &zed_p,
            r#"{
  /* keep zed comment */
  "language_models": {
    "llama.cpp": { "api_url": "http://127.0.0.1:8080" }
  },
  "agent": { "default_model": { "provider": "llama.cpp", "model": "Qwen4-35B-A3B-Heretic" } }
}
"#,
        )
        .unwrap();
        configure_editor_at(EditorId::Zed, &zed_p, &models, "http://127.0.0.1:8081", false, None).unwrap();
        let zed_after = fs::read_to_string(&zed_p).unwrap();
        assert!(zed_after.contains("/* keep zed comment */"));
        let zv = parse_jsonc(&zed_after).unwrap();
        assert_eq!(zv["language_models"]["llama.cpp"]["api_url"], "http://127.0.0.1:8080");
        assert_eq!(zv["agent"]["default_model"]["provider"], "llama.cpp");
        assert_eq!(
            zv["language_models"]["openai_compatible"]["strata-local"]["available_models"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        remove_editor_strata_at(EditorId::Zed, &zed_p, false, "http://127.0.0.1:8081", None).unwrap();
        let zv2 = parse_jsonc(&fs::read_to_string(&zed_p).unwrap()).unwrap();
        assert!(zv2["language_models"]["openai_compatible"].get("strata-local").is_none());
        assert_eq!(zv2["language_models"]["llama.cpp"]["api_url"], "http://127.0.0.1:8080");
        let _ = fs::remove_dir_all(zed_p.parent().unwrap());

        // OpenCode
        let oc_p = temp_file("opencode.jsonc");
        fs::write(
            &oc_p,
            r#"{
  // keep opencode comment
  "model": "basalt/Qwen4-35B-A3B-Heretic",
  "providers": {
    "basalt": { "settings": { "baseURL": "http://127.0.0.1:8080/v1" } }
  }
}
"#,
        )
        .unwrap();
        configure_editor_at(EditorId::OpenCode, &oc_p, &models, "http://127.0.0.1:8081", false, None).unwrap();
        let oc_after = fs::read_to_string(&oc_p).unwrap();
        assert!(oc_after.contains("// keep opencode comment"));
        let ov = parse_jsonc(&oc_after).unwrap();
        assert_eq!(ov["model"], "basalt/Qwen4-35B-A3B-Heretic");
        assert_eq!(ov["providers"]["basalt"]["settings"]["baseURL"], "http://127.0.0.1:8080/v1");
        assert_eq!(ov["providers"]["strata"]["models"].as_object().unwrap().len(), 2);
        let _ = fs::remove_dir_all(oc_p.parent().unwrap());

        // Continue
        let cont_p = temp_file("continue-config.json");
        fs::write(
            &cont_p,
            r#"{
  "models": [
    { "title": "Claude Sonnet", "provider": "anthropic", "model": "claude-sonnet" }
  ]
}
"#,
        )
        .unwrap();
        configure_editor_at(EditorId::Continue, &cont_p, &models, "http://127.0.0.1:8081", false, None).unwrap();
        let cv = parse_jsonc(&fs::read_to_string(&cont_p).unwrap()).unwrap();
        assert_eq!(cv["models"].as_array().unwrap().len(), 3);
        assert_eq!(cv["models"][0]["title"], "Claude Sonnet");
        remove_editor_strata_at(EditorId::Continue, &cont_p, false, "http://127.0.0.1:8081", None).unwrap();
        let cv2 = parse_jsonc(&fs::read_to_string(&cont_p).unwrap()).unwrap();
        assert_eq!(cv2["models"].as_array().unwrap().len(), 1);
        assert_eq!(cv2["models"][0]["title"], "Claude Sonnet");
        let _ = fs::remove_dir_all(cont_p.parent().unwrap());
    }
}
