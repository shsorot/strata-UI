use crate::process::{cuda_runtime_lib_dirs, detect_cuda13_root, BuildTarget};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub const OFFICIAL_STRATA_REPO: &str = "https://github.com/Niko1221/Strata.git";

fn default_repo() -> String {
    OFFICIAL_STRATA_REPO.to_string()
}
fn default_branch() -> String {
    "main".to_string()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiPrefs {
    pub strata_root: String,
    pub models_dir: String,
    pub selected_profile: String,
    pub server_url: String,
    #[serde(default = "default_true")]
    pub dark_mode: bool,
    pub open_visible_console: bool,
    #[serde(default = "default_true")]
    pub stop_on_exit: bool,
    pub hf_token: String,
    #[serde(default = "default_repo")]
    pub git_repo_url: String,
    #[serde(default = "default_branch")]
    pub git_branch: String,
    #[serde(default)]
    pub build_target: BuildTarget,
}

impl Default for UiPrefs {
    fn default() -> Self {
        let root = detect_default_strata_root();
        let models_dir = detect_default_models_dir(&root);
        let first_prof = list_profiles(&root)
            .first()
            .map(|p| p.filename.clone())
            .unwrap_or_default();
        Self {
            strata_root: root.display().to_string(),
            models_dir: models_dir.display().to_string(),
            selected_profile: first_prof,
            server_url: "http://127.0.0.1:8081".to_string(),
            dark_mode: true,
            open_visible_console: false,
            stop_on_exit: true,
            hf_token: String::new(),
            git_repo_url: default_repo(),
            git_branch: default_branch(),
            build_target: BuildTarget::default(),
        }
    }
}

pub fn detect_default_strata_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1) {
            if ancestor.join("terminal").join("serve").join("server.py").exists()
                || ancestor.join("START-HERE.bat").exists()
            {
                return ancestor.to_path_buf();
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("terminal").join("serve").join("server.py").exists()
            || cwd.join("START-HERE.bat").exists()
        {
            return cwd;
        }
        return cwd;
    }
    PathBuf::from(".")
}

pub fn detect_default_models_dir(root: &Path) -> PathBuf {
    if let Some(parent) = root.parent() {
        let sibling = parent.join("Strata-data").join("models");
        if sibling.exists() {
            return sibling;
        }
    }
    root.join("models")
}

fn legacy_portable_prefs_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("strata-ui-prefs.json")))
}

/// User-local machine settings path:
/// - Windows: `%LOCALAPPDATA%\Strata-UI\strata-ui-prefs.json`
/// - macOS:   `~/Library/Application Support/Strata-UI/strata-ui-prefs.json`
/// - Linux:   `$XDG_CONFIG_HOME/strata-ui/strata-ui-prefs.json` or `~/.config/strata-ui/strata-ui-prefs.json`
pub fn prefs_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            if !local.trim().is_empty() {
                return PathBuf::from(local).join("Strata-UI").join("strata-ui-prefs.json");
            }
        }
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.trim().is_empty() {
                return PathBuf::from(appdata).join("Strata-UI").join("strata-ui-prefs.json");
            }
        }
        if let Ok(home) = std::env::var("USERPROFILE") {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join("AppData")
                    .join("Local")
                    .join("Strata-UI")
                    .join("strata-ui-prefs.json");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("Strata-UI")
                    .join("strata-ui-prefs.json");
            }
        }
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("strata-ui").join("strata-ui-prefs.json");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join(".config")
                    .join("strata-ui")
                    .join("strata-ui-prefs.json");
            }
        }
    }
    legacy_portable_prefs_path().unwrap_or_else(|| PathBuf::from("strata-ui-prefs.json"))
}

pub fn load_prefs() -> UiPrefs {
    let primary = prefs_path();
    if let Some(p) = fs::read_to_string(&primary)
        .ok()
        .and_then(|s| serde_json::from_str::<UiPrefs>(&s).ok())
    {
        return p;
    }
    // One-time seamless migration if a legacy portable strata-ui-prefs.json sits beside the exe
    if let Some(legacy) = legacy_portable_prefs_path() {
        if legacy != primary {
            if let Some(p) = fs::read_to_string(&legacy)
                .ok()
                .and_then(|s| serde_json::from_str::<UiPrefs>(&s).ok())
            {
                save_prefs(&p);
                return p;
            }
        }
    }
    UiPrefs::default()
}

pub fn save_prefs(prefs: &UiPrefs) {
    let path = prefs_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string_pretty(prefs) {
        let _ = fs::write(&path, s);
    }
}

#[derive(Debug, Clone)]
pub struct ProfileEntry {
    pub filename: String,
    pub path: PathBuf,
    pub model_name: String,
    pub port: u16,
}

pub fn list_profiles(root: &Path) -> Vec<ProfileEntry> {
    let dir = root.join("terminal");
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("strata-")
                && name.ends_with(".json")
                && !name.ends_with(".shared-settings.json")
            {
                let p = e.path();
                let (model_name, port) = fs::read_to_string(&p)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .map(|v| {
                        let m = v
                            .get("model_name")
                            .and_then(|x| x.as_str())
                            .unwrap_or(&name)
                            .to_string();
                        let pt = v.get("port").and_then(|x| x.as_u64()).unwrap_or(8081) as u16;
                        (m, pt)
                    })
                    .unwrap_or_else(|| (name.clone(), 8081));
                out.push(ProfileEntry {
                    filename: name,
                    path: p,
                    model_name,
                    port,
                });
            }
        }
    }
    out.sort_by(|a, b| a.filename.cmp(&b.filename));
    out
}

/// Visual structured view of a Strata profile JSON for quick tuning without hand-editing args arrays.
#[derive(Debug, Clone)]
pub struct ProfileFlags {
    pub exe: String,
    pub arch: String,
    pub lib_dirs: Vec<String>,
    pub model_name: String,
    pub port: u16,
    pub parallel: u64,
    pub max_ctx: u64,
    pub kv: String,
    pub chunk: u64,
    pub effort: String,
    pub thinking: String,
    pub qwen4_mtp_mode: String,
    pub pdl_enabled: bool,
    pub vision_device: String,
    pub vision_reserve_mib: u64,
    pub model_path: String,
    pub ple_gguf_path: String,
    pub mtp_path: String,
    pub vision_path: String,
    pub tokenizer_path: String,
    pub cvec_path: String,
    pub cvec_scale: f32,
    pub cvec_use_layer_range: bool,
    pub cvec_layer_start: u32,
    pub cvec_layer_end: u32,
    pub cvec_mode: String,
    pub cvec_dir: String,
}

impl Default for ProfileFlags {
    fn default() -> Self {
        Self {
            exe: "component:strata-q4-lite/strata-q4-lite".into(),
            arch: "qwen4exp_q4_lite".into(),
            lib_dirs: Vec::new(),
            model_name: String::new(),
            port: 8081,
            parallel: 2,
            max_ctx: 262_144,
            kv: "int8".into(),
            chunk: 1024,
            effort: "high".into(),
            thinking: "on".into(),
            qwen4_mtp_mode: "auto".into(),
            pdl_enabled: true,
            vision_device: "auto".into(),
            vision_reserve_mib: 0,
            model_path: String::new(),
            ple_gguf_path: String::new(),
            mtp_path: String::new(),
            vision_path: String::new(),
            tokenizer_path: String::new(),
            cvec_path: String::new(),
            cvec_scale: 1.0,
            cvec_use_layer_range: false,
            cvec_layer_start: 1,
            cvec_layer_end: 40,
            cvec_mode: "add".into(),
            cvec_dir: "per-layer".into(),
        }
    }
}

impl ProfileFlags {
    pub fn uses_component_exe(&self) -> bool {
        self.exe.trim().starts_with("component:")
    }

    pub fn is_q4lite_strata(&self) -> bool {
        let m = self.model_path.to_ascii_lowercase();
        let e = self.exe.to_ascii_lowercase();
        if m.ends_with(".strata") {
            return true;
        }
        if m.ends_with(".gguf") {
            return false;
        }
        self.arch == "qwen4exp_q4_lite" || e.contains("strata-q4-lite")
    }

    pub fn expected_local_exe(&self, root: &Path) -> PathBuf {
        if self.is_q4lite_strata() {
            root.join("engine").join("build-q4lite").join("strata-q4-lite.exe")
        } else {
            root.join("engine").join("build").join("strata.exe")
        }
    }

    pub fn default_component_exe(&self) -> &'static str {
        if self.is_q4lite_strata() {
            "component:strata-q4-lite/strata-q4-lite"
        } else if self.arch == "qwen4exp_q4_lite" {
            "component:strata-q4-lite"
        } else {
            "component:strata-engine"
        }
    }

    pub fn set_engine_source(&mut self, root: &Path, use_local: bool) {
        if use_local {
            self.exe = self.expected_local_exe(root).display().to_string();
            self.lib_dirs = detect_cuda13_root()
                .map(|c| cuda_runtime_lib_dirs(&c))
                .unwrap_or_default();
        } else {
            self.exe = self.default_component_exe().to_string();
            self.lib_dirs.clear();
        }
    }
}

fn get_arg<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].as_str())
}

fn get_arg2<'a>(args: &'a [String], flag: &str) -> Option<(&'a str, &'a str)> {
    args.windows(3).find(|w| w[0] == flag).map(|w| (w[1].as_str(), w[2].as_str()))
}

fn set_or_remove_arg(args: &mut Vec<String>, flag: &str, value: Option<String>) {
    if let Some(pos) = args.iter().position(|a| a == flag) {
        if let Some(v) = value {
            if pos + 1 < args.len() {
                args[pos + 1] = v;
            } else {
                args.push(v);
            }
        } else {
            args.remove(pos);
            if pos < args.len() && !args[pos].starts_with("--") {
                args.remove(pos);
            }
        }
    } else if let Some(v) = value {
        args.push(flag.to_string());
        args.push(v);
    }
}

fn set_or_remove_arg2(args: &mut Vec<String>, flag: &str, values: Option<(String, String)>) {
    if let Some(pos) = args.iter().position(|a| a == flag) {
        args.remove(pos);
        for _ in 0..2 {
            if pos < args.len() && !args[pos].starts_with("--") {
                args.remove(pos);
            }
        }
    }
    if let Some((a, b)) = values {
        args.push(flag.to_string());
        args.push(a);
        args.push(b);
    }
}

fn format_cvec_scale(scale: f32) -> String {
    let s = format!("{scale:.3}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".into()
    } else {
        trimmed.into()
    }
}

pub fn parse_profile_flags(raw: &str) -> Result<ProfileFlags, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("Invalid profile JSON: {e}"))?;
    let args: Vec<String> = v
        .get("args")
        .and_then(|a| a.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();

    let mut f = ProfileFlags::default();
    f.exe = v
        .get("exe")
        .and_then(|x| x.as_str())
        .unwrap_or("component:strata-q4-lite/strata-q4-lite")
        .to_string();
    f.arch = v.get("arch").and_then(|x| x.as_str()).unwrap_or("").to_string();
    f.lib_dirs = v
        .get("lib_dirs")
        .and_then(|a| a.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    f.model_name = v.get("model_name").and_then(|x| x.as_str()).unwrap_or("").to_string();
    f.port = v.get("port").and_then(|x| x.as_u64()).unwrap_or(8081) as u16;
    f.parallel = v.get("parallel").and_then(|x| x.as_u64()).unwrap_or(1);
    f.effort = v.get("effort").and_then(|x| x.as_str()).unwrap_or("high").to_string();
    f.thinking = v.get("thinking").and_then(|x| x.as_str()).unwrap_or("on").to_string();
    f.qwen4_mtp_mode = v.get("qwen4_mtp_mode").and_then(|x| x.as_str()).unwrap_or("auto").to_string();
    f.mtp_path = v.get("qwen4_mtp").and_then(|x| x.as_str()).unwrap_or("").to_string();
    f.tokenizer_path = v.get("tokenizer").and_then(|x| x.as_str()).unwrap_or("").to_string();
    f.pdl_enabled = v
        .get("env")
        .and_then(|e| e.get("STRATA_Q4_D_PDL"))
        .and_then(|x| x.as_str())
        .map(|s| s == "1")
        .unwrap_or(false);

    f.model_path = get_arg(&args, "--model").unwrap_or("").to_string();
    f.ple_gguf_path = get_arg(&args, "--ple-gguf").unwrap_or("").to_string();
    f.max_ctx = get_arg(&args, "--max-ctx").and_then(|s| s.parse().ok()).unwrap_or(262_144);
    f.kv = get_arg(&args, "--kv").unwrap_or("int8").to_string();
    f.chunk = get_arg(&args, "--chunk").and_then(|s| s.parse().ok()).unwrap_or(1024);
    f.vision_path = get_arg(&args, "--vision").unwrap_or("").to_string();
    f.vision_device = get_arg(&args, "--vision-device").unwrap_or("auto").to_string();
    f.vision_reserve_mib = get_arg(&args, "--vision-reserve-mib").and_then(|s| s.parse().ok()).unwrap_or(0);

    if let Some(scaled) = get_arg(&args, "--control-vector-scaled") {
        if scaled.contains(',') {
            f.cvec_path = scaled.to_string();
            f.cvec_scale = 1.0;
        } else if let Some(colon) = scaled.rfind(':') {
            if let Ok(sc) = scaled[colon + 1..].parse::<f32>() {
                f.cvec_path = scaled[..colon].to_string();
                f.cvec_scale = sc;
            } else {
                f.cvec_path = scaled.to_string();
                f.cvec_scale = 1.0;
            }
        } else {
            f.cvec_path = scaled.to_string();
            f.cvec_scale = 1.0;
        }
    } else if let Some(cv) = get_arg(&args, "--control-vector") {
        f.cvec_path = cv.to_string();
        f.cvec_scale = 1.0;
    }
    if let Some((a, b)) = get_arg2(&args, "--control-vector-layer-range") {
        if let (Ok(la), Ok(lb)) = (a.parse::<u32>(), b.parse::<u32>()) {
            f.cvec_use_layer_range = true;
            f.cvec_layer_start = la;
            f.cvec_layer_end = lb;
        }
    }
    f.cvec_mode = get_arg(&args, "--cvec-mode").unwrap_or("add").to_string();
    f.cvec_dir = get_arg(&args, "--cvec-dir").unwrap_or("per-layer").to_string();
    Ok(f)
}

pub fn apply_profile_flags(raw: &str, f: &ProfileFlags) -> Result<String, String> {
    let mut v: Value = serde_json::from_str(raw).map_err(|e| format!("Invalid profile JSON: {e}"))?;
    let obj = v.as_object_mut().ok_or_else(|| "Profile root must be a JSON object".to_string())?;

    let mut args: Vec<String> = obj
        .get("args")
        .and_then(|a| a.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();

    if !f.model_path.trim().is_empty() {
        set_or_remove_arg(&mut args, "--model", Some(f.model_path.trim().to_string()));
    }
    set_or_remove_arg(
        &mut args,
        "--ple-gguf",
        if f.ple_gguf_path.trim().is_empty() { None } else { Some(f.ple_gguf_path.trim().to_string()) },
    );
    set_or_remove_arg(&mut args, "--max-ctx", Some(f.max_ctx.to_string()));
    set_or_remove_arg(&mut args, "--kv", Some(f.kv.clone()));
    set_or_remove_arg(&mut args, "--chunk", Some(f.chunk.to_string()));

    if !f.vision_path.trim().is_empty() {
        set_or_remove_arg(&mut args, "--vision", Some(f.vision_path.trim().to_string()));
        set_or_remove_arg(&mut args, "--vision-device", Some(f.vision_device.clone()));
        set_or_remove_arg(&mut args, "--vision-reserve-mib", Some(f.vision_reserve_mib.to_string()));
    } else {
        set_or_remove_arg(&mut args, "--vision", None);
    }

    let cvec_trim = f.cvec_path.trim();
    if !cvec_trim.is_empty() {
        if cvec_trim.contains(',') {
            set_or_remove_arg(&mut args, "--control-vector", None);
            set_or_remove_arg(&mut args, "--control-vector-scaled", Some(cvec_trim.to_string()));
        } else if (f.cvec_scale - 1.0).abs() > 1e-4 {
            let scaled = format!("{cvec_trim}:{}", format_cvec_scale(f.cvec_scale));
            set_or_remove_arg(&mut args, "--control-vector", None);
            set_or_remove_arg(&mut args, "--control-vector-scaled", Some(scaled));
        } else {
            set_or_remove_arg(&mut args, "--control-vector-scaled", None);
            set_or_remove_arg(&mut args, "--control-vector", Some(cvec_trim.to_string()));
        }
        if f.cvec_use_layer_range {
            set_or_remove_arg2(
                &mut args,
                "--control-vector-layer-range",
                Some((f.cvec_layer_start.to_string(), f.cvec_layer_end.to_string())),
            );
        } else {
            set_or_remove_arg2(&mut args, "--control-vector-layer-range", None);
        }
        let mode = f.cvec_mode.trim();
        set_or_remove_arg(
            &mut args,
            "--cvec-mode",
            if mode.is_empty() || mode == "add" { None } else { Some(mode.to_string()) },
        );
        let dir = f.cvec_dir.trim();
        set_or_remove_arg(
            &mut args,
            "--cvec-dir",
            if dir.is_empty() || dir == "per-layer" { None } else { Some(dir.to_string()) },
        );
    } else {
        set_or_remove_arg(&mut args, "--control-vector", None);
        set_or_remove_arg(&mut args, "--control-vector-scaled", None);
        set_or_remove_arg2(&mut args, "--control-vector-layer-range", None);
        set_or_remove_arg(&mut args, "--cvec-mode", None);
        set_or_remove_arg(&mut args, "--cvec-dir", None);
    }

    let args_val = Value::Array(args.iter().cloned().map(Value::String).collect());
    if !f.exe.trim().is_empty() {
        obj.insert("exe".into(), json!(f.exe.trim()));
    }
    obj.insert(
        "lib_dirs".into(),
        Value::Array(f.lib_dirs.iter().cloned().map(Value::String).collect()),
    );
    obj.insert("args".into(), args_val.clone());
    obj.insert("args_written".into(), args_val);
    obj.insert("model_name".into(), json!(f.model_name.trim()));
    obj.insert("port".into(), json!(f.port));
    obj.insert("parallel".into(), json!(f.parallel));
    obj.insert("effort".into(), json!(f.effort));
    obj.insert("thinking".into(), json!(f.thinking));
    obj.insert("qwen4_mtp_mode".into(), json!(f.qwen4_mtp_mode));
    if !f.mtp_path.trim().is_empty() {
        obj.insert("qwen4_mtp".into(), json!(f.mtp_path.trim()));
    }
    if !f.tokenizer_path.trim().is_empty() {
        obj.insert("tokenizer".into(), json!(f.tokenizer_path.trim()));
    }

    let env_entry = obj.entry("env").or_insert_with(|| Value::Object(Map::new()));
    if let Some(env_map) = env_entry.as_object_mut() {
        if f.pdl_enabled {
            env_map.insert("STRATA_Q4_D_PDL".into(), json!("1"));
        } else {
            env_map.remove("STRATA_Q4_D_PDL");
        }
    }

    serde_json::to_string_pretty(&v)
        .map(|s| s + "\n")
        .map_err(|e| e.to_string())
}

/// Generates a new Strata profile JSON from a downloaded multi-file bundle (`.strata`/`.gguf` + optional PLE/MTP/Vision).
pub fn create_profile_from_bundle(
    root: &Path,
    profile_slug: &str,
    main_model: &Path,
    ple_gguf: Option<&Path>,
    mtp_strata: Option<&Path>,
    vision_strata: Option<&Path>,
    port: u16,
) -> Result<PathBuf, String> {
    let safe_slug: String = profile_slug
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let slug = if safe_slug.is_empty() { "custom-model".to_string() } else { safe_slug };

    let terminal_dir = root.join("terminal");
    fs::create_dir_all(&terminal_dir).map_err(|e| e.to_string())?;
    let dest = terminal_dir.join(format!("strata-{slug}.json"));

    // Reuse an existing tokenizer folder from Strata-data if present
    let tokenizer = find_existing_tokenizer(root)
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    let mut args = vec![
        "--model".to_string(),
        main_model.display().to_string(),
    ];
    if let Some(ple) = ple_gguf {
        args.push("--ple-gguf".into());
        args.push(ple.display().to_string());
    }
    args.extend([
        "--max-ctx".into(),
        "262144".into(),
        "--kv".into(),
        "int8".into(),
        "--chunk".into(),
        "1024".into(),
    ]);
    if let Some(vis) = vision_strata {
        args.extend([
            "--vision".into(),
            vis.display().to_string(),
            "--vision-device".into(),
            "auto".into(),
            "--vision-reserve-mib".into(),
            "0".into(),
        ]);
    }

    let mut obj = Map::new();
    obj.insert("exe".into(), json!("component:strata-q4-lite/strata-q4-lite"));
    obj.insert("args".into(), json!(args));
    obj.insert("args_written".into(), json!(args));
    obj.insert("cwd".into(), json!(terminal_dir.display().to_string()));
    if !tokenizer.is_empty() {
        obj.insert("tokenizer".into(), json!(tokenizer));
    }
    obj.insert("model_name".into(), json!(slug));
    obj.insert("arch".into(), json!("qwen4exp_q4_lite"));
    obj.insert("log".into(), json!(terminal_dir.join(format!("strata-{slug}.log")).display().to_string()));
    obj.insert("lib_dirs".into(), json!([]));
    obj.insert("port".into(), json!(port));
    obj.insert("parallel".into(), json!(2));
    obj.insert("drafting".into(), json!("off"));
    obj.insert("effort".into(), json!("high"));
    obj.insert("thinking".into(), json!("on"));
    obj.insert("ui_thinking_written".into(), json!("on"));
    if let Some(mtp) = mtp_strata {
        obj.insert("qwen4_mtp".into(), json!(mtp.display().to_string()));
        obj.insert("qwen4_mtp_mode".into(), json!("auto"));
    }
    obj.insert("env".into(), json!({ "STRATA_Q4_D_PDL": "1" }));
    obj.insert("gpu".into(), json!(0));
    obj.insert("gpus_asked".into(), json!(true));
    obj.insert("state_epoch".into(), json!(1));

    let pretty = serde_json::to_string_pretty(&Value::Object(obj)).map_err(|e| e.to_string())? + "\n";
    fs::write(&dest, pretty).map_err(|e| format!("Cannot write {}: {e}", dest.display()))?;
    Ok(dest)
}

fn find_existing_tokenizer(root: &Path) -> Option<PathBuf> {
    let packs_dir = root.parent()?.join("Strata-data").join("packs");
    let entries = fs::read_dir(packs_dir).ok()?;
    for e in entries.flatten() {
        let tok = e.path().join("tokenizer");
        if tok.exists() {
            return Some(tok);
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct BackupEntry {
    pub name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
}

pub fn list_backups(root: &Path) -> Vec<BackupEntry> {
    let dir = root.join("backups");
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                out.push(BackupEntry {
                    name: e.file_name().to_string_lossy().to_string(),
                    size_bytes: e.metadata().map(|m| m.len()).unwrap_or(0),
                    path: p,
                });
            }
        }
    }
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

fn build_profile_backup_json(root: &Path, label: &str) -> Result<String, String> {
    let profiles = list_profiles(root);
    let mut prof_map = Map::new();
    for p in profiles {
        if let Ok(txt) = fs::read_to_string(&p.path) {
            prof_map.insert(p.filename, Value::String(txt));
        }
    }

    let mut bundle = Map::new();
    bundle.insert("backup_format".into(), json!("strata-ui-bundle-v1"));
    bundle.insert("created_at".into(), json!(Local::now().to_rfc3339()));
    bundle.insert("label".into(), json!(label.trim()));
    bundle.insert("profiles".into(), Value::Object(prof_map));

    serde_json::to_string_pretty(&Value::Object(bundle))
        .map(|s| s + "\n")
        .map_err(|e| e.to_string())
}

pub fn create_backup(root: &Path, label: &str) -> Result<PathBuf, String> {
    let dir = root.join("backups");
    fs::create_dir_all(&dir).map_err(|e| format!("Cannot create backups dir: {e}"))?;

    let slug: String = label
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let ts = Local::now().format("%Y%m%d-%H%M%S");
    let fname = if slug.is_empty() {
        format!("strata-backup-{ts}.json")
    } else {
        format!("strata-backup-{ts}-{slug}.json")
    };
    let dest = dir.join(fname);
    let pretty = build_profile_backup_json(root, label)?;
    fs::write(&dest, pretty).map_err(|e| e.to_string())?;
    Ok(dest)
}

pub fn export_backup_to(root: &Path, dest: &Path, label: &str) -> Result<(), String> {
    let pretty = build_profile_backup_json(root, label)?;
    fs::write(dest, pretty).map_err(|e| format!("Cannot write {}: {e}", dest.display()))
}

pub fn restore_backup(root: &Path, backup_path: &Path) -> Result<String, String> {
    let txt = fs::read_to_string(backup_path).map_err(|e| format!("Read backup failed: {e}"))?;
    let val: Value = serde_json::from_str(&txt).map_err(|e| format!("Invalid backup JSON: {e}"))?;
    let _ = create_backup(root, "pre-restore");

    let terminal_dir = root.join("terminal");
    fs::create_dir_all(&terminal_dir).map_err(|e| e.to_string())?;

    if val.get("backup_format").and_then(|x| x.as_str()) == Some("strata-ui-bundle-v1") {
        let mut count = 0usize;
        if let Some(profs) = val.get("profiles").and_then(|x| x.as_object()) {
            for (name, content) in profs {
                if let Some(s) = content.as_str() {
                    if fs::write(terminal_dir.join(name), s).is_ok() {
                        count += 1;
                    }
                }
            }
        }
        Ok(format!("Restored {count} Strata profile(s)."))
    } else if val.get("args").is_some() && val.get("model_name").is_some() {
        // Single raw Strata profile JSON file
        let model_name = val.get("model_name").and_then(|x| x.as_str()).unwrap_or("imported");
        let dest = terminal_dir.join(format!("strata-{model_name}.json"));
        let pretty = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())? + "\n";
        fs::write(&dest, pretty).map_err(|e| e.to_string())?;
        Ok(format!("Imported profile {}", dest.file_name().unwrap_or_default().to_string_lossy()))
    } else {
        Err("File is neither a strata-ui-bundle-v1 backup nor a valid Strata profile JSON.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("strata_ui_test_{tag}_{nanos}"));
        fs::create_dir_all(dir.join("terminal")).unwrap();
        dir
    }

    #[test]
    fn profile_flags_and_backup_roundtrip() {
        let root = temp_root("flags");
        let models = root.join("models");
        let p = create_profile_from_bundle(
            &root,
            "qwen4-compact",
            &models.join("main.strata"),
            Some(&models.join("ple.gguf")),
            Some(&models.join("mtp.strata")),
            Some(&models.join("vision.strata")),
            8081,
        )
        .expect("create bundle profile");
        let raw = fs::read_to_string(&p).unwrap();
        let mut flags = parse_profile_flags(&raw).expect("parse flags");
        assert_eq!(flags.max_ctx, 262_144);
        assert!(flags.pdl_enabled);

        flags.max_ctx = 131_072;
        flags.parallel = 4;
        flags.chunk = 512;
        let updated = apply_profile_flags(&raw, &flags).expect("apply flags");
        let reparsed = parse_profile_flags(&updated).expect("reparse");
        assert_eq!(reparsed.max_ctx, 131_072);
        assert_eq!(reparsed.parallel, 4);
        assert_eq!(reparsed.chunk, 512);

        let bak = create_backup(&root, "tuned").expect("backup");
        fs::write(&p, updated).unwrap();
        restore_backup(&root, &bak).expect("restore");
        let after = parse_profile_flags(&fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(after.max_ctx, 262_144);
        assert!(after.uses_component_exe());
        assert!(after.is_q4lite_strata());

        let mut local_flags = after.clone();
        local_flags.set_engine_source(&root, true);
        assert!(!local_flags.uses_component_exe());
        assert!(local_flags.exe.ends_with("strata-q4-lite.exe"));
        let local_json = apply_profile_flags(&fs::read_to_string(&p).unwrap(), &local_flags).unwrap();
        let reparsed_local = parse_profile_flags(&local_json).unwrap();
        assert_eq!(reparsed_local.exe, local_flags.exe);

        local_flags.set_engine_source(&root, false);
        assert_eq!(local_flags.exe, "component:strata-q4-lite/strata-q4-lite");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn control_vector_flags_roundtrip_and_clear() {
        let base = r#"{
            "exe": "C:\\Strata\\engine\\build\\strata.exe",
            "model_name": "flash-next",
            "port": 8081,
            "args": ["--model", "C:\\Models\\flash.gguf", "--max-ctx", "131072", "--kv", "int8", "--chunk", "1024"],
            "args_written": []
        }"#;
        let mut f = parse_profile_flags(base).unwrap();
        assert!(!f.is_q4lite_strata());
        assert!(f.cvec_path.is_empty());

        f.cvec_path = r"C:\Vectors\style.gguf".into();
        f.cvec_scale = 0.75;
        f.cvec_use_layer_range = true;
        f.cvec_layer_start = 8;
        f.cvec_layer_end = 36;
        f.cvec_mode = "project".into();
        f.cvec_dir = "single:14".into();

        let saved = apply_profile_flags(base, &f).unwrap();
        assert!(saved.contains("--control-vector-scaled"));
        assert!(saved.contains("style.gguf:0.75"));
        assert!(saved.contains("--control-vector-layer-range"));
        assert!(saved.contains("--cvec-mode"));
        assert!(saved.contains("--cvec-dir"));

        let parsed = parse_profile_flags(&saved).unwrap();
        assert_eq!(parsed.cvec_path, r"C:\Vectors\style.gguf");
        assert!((parsed.cvec_scale - 0.75).abs() < 1e-4);
        assert!(parsed.cvec_use_layer_range);
        assert_eq!(parsed.cvec_layer_start, 8);
        assert_eq!(parsed.cvec_layer_end, 36);
        assert_eq!(parsed.cvec_mode, "project");
        assert_eq!(parsed.cvec_dir, "single:14");

        // Clearing path removes all 5 control vector flags cleanly
        let mut cleared = parsed;
        cleared.cvec_path.clear();
        let clean = apply_profile_flags(&saved, &cleared).unwrap();
        assert!(!clean.contains("--control-vector"));
        assert!(!clean.contains("--cvec-mode"));
        assert!(!clean.contains("--cvec-dir"));
    }

    #[test]
    fn prefs_path_uses_user_local_app_data() {
        let p = prefs_path();
        assert_eq!(p.file_name().and_then(|s| s.to_str()), Some("strata-ui-prefs.json"));
        let parent_name = p
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        assert!(parent_name.eq_ignore_ascii_case("strata-ui"));
    }
}
