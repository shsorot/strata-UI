#![allow(dead_code)]
use crate::config_mgr::prefs_path;
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

pub fn hf_repo_url(repo_id: &str) -> String {
    format!(
        "https://huggingface.co/{}",
        repo_id.trim().trim_start_matches('/')
    )
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HfSafetensorsInfo {
    #[serde(default)]
    pub total: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HfRepoSummary {
    pub id: String,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub likes: u64,
    #[serde(default, rename = "lastModified")]
    pub last_modified: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub safetensors: Option<HfSafetensorsInfo>,
}

#[derive(Debug, Clone, Deserialize)]
struct HfLfsInfo {
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct HfSiblingRaw {
    rfilename: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    lfs: Option<HfLfsInfo>,
}

#[derive(Debug, Clone, Deserialize)]
struct HfRepoDetailRaw {
    id: String,
    #[serde(default)]
    siblings: Vec<HfSiblingRaw>,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    likes: u64,
    #[serde(default, rename = "lastModified")]
    last_modified: String,
    #[serde(default)]
    gated: Option<Value>,
    #[serde(default, rename = "cardData")]
    card_data: Option<Value>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct HfRepoCardMeta {
    pub license: Option<String>,
    pub base_model: Option<String>,
    pub quantized_by: Option<String>,
    pub gated: bool,
    pub last_modified: Option<String>,
    pub downloads: u64,
    pub likes: u64,
    pub tags: Vec<String>,
    pub readme_filename: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct HfModelCard {
    pub repo_id: String,
    pub meta: HfRepoCardMeta,
    pub readme_markdown: Option<String>,
    pub readme_error: Option<String>,
    pub readme_loading: bool,
}

fn value_first_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Array(arr) => arr.iter().find_map(value_first_string),
        _ => None,
    }
}

fn extract_card_meta(detail: &HfRepoDetailRaw) -> HfRepoCardMeta {
    let card = detail.card_data.as_ref().and_then(|v| v.as_object());
    let license = card
        .and_then(|c| c.get("license"))
        .and_then(value_first_string);
    let base_model = card
        .and_then(|c| c.get("base_model"))
        .and_then(value_first_string);
    let quantized_by = card
        .and_then(|c| c.get("quantized_by"))
        .and_then(value_first_string);
    let gated = match detail.gated.as_ref() {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            let low = s.trim().to_ascii_lowercase();
            !low.is_empty() && low != "false" && low != "none"
        }
        _ => false,
    };
    let last_modified = {
        let t = detail.last_modified.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.split('T').next().unwrap_or(t).to_string())
        }
    };
    let readme_filename = detail
        .siblings
        .iter()
        .find(|s| s.rfilename.eq_ignore_ascii_case("README.md"))
        .map(|s| s.rfilename.clone());

    HfRepoCardMeta {
        license,
        base_model,
        quantized_by,
        gated,
        last_modified,
        downloads: detail.downloads,
        likes: detail.likes,
        tags: detail.tags.clone(),
        readme_filename,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleRole {
    Main,
    Ple,
    Mtp,
    Vision,
}

impl BundleRole {
    pub fn label(&self) -> &'static str {
        match self {
            BundleRole::Main => "MAIN",
            BundleRole::Ple => "PLE",
            BundleRole::Mtp => "MTP",
            BundleRole::Vision => "VISION",
        }
    }
}

pub fn classify_strata_file(filename: &str) -> BundleRole {
    let lower = filename.to_ascii_lowercase();
    if lower.contains("ple-")
        || lower.contains("ple_")
        || lower.contains("-ple.")
        || lower.contains("_ple.")
        || lower.contains("ngram")
    {
        BundleRole::Ple
    } else if lower.contains("mtp") || lower.contains("draft") {
        BundleRole::Mtp
    } else if lower.contains("vision") || lower.contains("mmproj") {
        BundleRole::Vision
    } else {
        BundleRole::Main
    }
}

#[derive(Debug, Clone)]
pub struct HfStrataFile {
    pub repo_id: String,
    pub filename: String,
    pub size_bytes: u64,
    pub sha256: Option<String>,
    pub role: BundleRole,
    pub selected: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BatchDownloadState {
    pub active: bool,
    pub current_idx: usize,
    pub total_files: usize,
    pub current_file: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub speed_mib_s: f64,
    pub phase: String,
    pub completed_files: Vec<(BundleRole, PathBuf)>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackedStatus {
    InProgress,
    Incomplete,
    Complete,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackedDownload {
    pub repo_id: String,
    pub filename: String,
    pub dest_dir: PathBuf,
    pub role: BundleRole,
    pub expected_bytes: u64,
    #[serde(default)]
    pub downloaded_bytes: u64,
    #[serde(default)]
    pub sha256: Option<String>,
    pub status: TrackedStatus,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub updated_at: String,
}

impl TrackedDownload {
    pub fn leaf_name(&self) -> String {
        Path::new(&self.filename)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| self.filename.clone())
    }

    pub fn final_path(&self) -> PathBuf {
        self.dest_dir.join(self.leaf_name())
    }

    pub fn part_path(&self) -> PathBuf {
        self.dest_dir.join(format!("{}.part", self.leaf_name()))
    }

    pub fn progress_frac(&self) -> Option<f32> {
        if self.expected_bytes > 0 {
            Some((self.downloaded_bytes as f64 / self.expected_bytes as f64).clamp(0.0, 1.0) as f32)
        } else {
            None
        }
    }

    pub fn can_resume(&self) -> bool {
        !self.repo_id.trim().is_empty() && !self.filename.trim().is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDiskStatus {
    NotDownloaded,
    Incomplete { downloaded: u64, expected: u64 },
    Complete { bytes: u64 },
}

pub fn file_disk_status(dest_dir: &Path, filename: &str, expected_bytes: u64) -> FileDiskStatus {
    let leaf = Path::new(filename)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| filename.to_string());
    let part_path = dest_dir.join(format!("{leaf}.part"));
    if let Ok(meta) = fs::metadata(&part_path) {
        return FileDiskStatus::Incomplete {
            downloaded: meta.len(),
            expected: expected_bytes,
        };
    }
    let final_path = dest_dir.join(&leaf);
    if let Ok(meta) = fs::metadata(&final_path) {
        let len = meta.len();
        if expected_bytes > 0 && len < expected_bytes {
            return FileDiskStatus::Incomplete {
                downloaded: len,
                expected: expected_bytes,
            };
        }
        return FileDiskStatus::Complete { bytes: len };
    }
    FileDiskStatus::NotDownloaded
}

/// Persistent download tracker stored beside `strata-ui-prefs.json` in user-local app data.
pub fn download_tracker_path() -> PathBuf {
    prefs_path().with_file_name("hf-downloads.json")
}

fn load_tracked_from(tracker_path: &Path) -> Vec<TrackedDownload> {
    fs::read_to_string(tracker_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<TrackedDownload>>(&s).ok())
        .unwrap_or_default()
}

fn save_tracked_to(tracker_path: &Path, entries: &[TrackedDownload]) {
    if let Some(parent) = tracker_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(pretty) = serde_json::to_string_pretty(entries) {
        let _ = fs::write(tracker_path, pretty + "\n");
    }
}

fn upsert_tracked_entry(tracker_path: &Path, entry: TrackedDownload) {
    let mut list = load_tracked_from(tracker_path);
    let leaf = entry.leaf_name();
    if let Some(existing) = list
        .iter_mut()
        .find(|e| e.dest_dir == entry.dest_dir && e.leaf_name().eq_ignore_ascii_case(&leaf))
    {
        *existing = entry;
    } else {
        list.push(entry);
    }
    save_tracked_to(tracker_path, &list);
}

/// Reconciles persisted download records against actual files on disk AND discovers any
/// untracked `*.part` files inside `models_dir` (and its immediate subdirectories).
/// Guarantees incomplete downloads survive app restarts / crashes and show up immediately on launch.
pub fn reconcile_downloads_with_path(tracker_path: &Path, models_dir: &Path) -> Vec<TrackedDownload> {
    let mut list = load_tracked_from(tracker_path);
    let mut changed = false;

    let mut reconciled = Vec::with_capacity(list.len());
    for mut item in list.drain(..) {
        let disk = file_disk_status(&item.dest_dir, &item.filename, item.expected_bytes);
        match disk {
            FileDiskStatus::Complete { bytes } => {
                if item.status != TrackedStatus::Complete || item.downloaded_bytes != bytes {
                    item.status = TrackedStatus::Complete;
                    item.downloaded_bytes = bytes;
                    item.last_error = None;
                    changed = true;
                }
                reconciled.push(item);
            }
            FileDiskStatus::Incomplete { downloaded, .. } => {
                if item.status != TrackedStatus::Incomplete || item.downloaded_bytes != downloaded {
                    item.status = TrackedStatus::Incomplete;
                    item.downloaded_bytes = downloaded;
                    changed = true;
                }
                reconciled.push(item);
            }
            FileDiskStatus::NotDownloaded => {
                if item.status == TrackedStatus::InProgress {
                    item.status = TrackedStatus::Incomplete;
                    item.downloaded_bytes = 0;
                    if item.last_error.is_none() {
                        item.last_error = Some("Interrupted before completion".into());
                    }
                    changed = true;
                    reconciled.push(item);
                } else {
                    // File was deleted externally from disk — prune stale tracker record
                    changed = true;
                }
            }
        }
    }

    // Scan models_dir (root + depth 1 subfolders) for any untracked *.part files left on disk
    let mut scan_dirs = Vec::new();
    if models_dir.is_dir() {
        scan_dirs.push(models_dir.to_path_buf());
        if let Ok(entries) = fs::read_dir(models_dir) {
            for e in entries.flatten() {
                if e.path().is_dir() {
                    scan_dirs.push(e.path());
                }
            }
        }
    }

    for dir in scan_dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let Some(base) = name.strip_suffix(".part") else {
                continue;
            };
            if !(base.ends_with(".strata") || base.ends_with(".gguf")) {
                continue;
            }
            let already = reconciled
                .iter()
                .any(|t| t.dest_dir == dir && t.leaf_name().eq_ignore_ascii_case(base));
            if !already {
                let bytes = e.metadata().map(|m| m.len()).unwrap_or(0);
                reconciled.push(TrackedDownload {
                    repo_id: String::new(),
                    filename: base.to_string(),
                    dest_dir: dir.clone(),
                    role: classify_strata_file(base),
                    expected_bytes: 0,
                    downloaded_bytes: bytes,
                    sha256: None,
                    status: TrackedStatus::Incomplete,
                    last_error: Some("Partial .part file detected on disk".into()),
                    updated_at: Local::now().to_rfc3339(),
                });
                changed = true;
            }
        }
    }

    reconciled.sort_by(|a, b| {
        let rank = |s: TrackedStatus| match s {
            TrackedStatus::InProgress => 0,
            TrackedStatus::Incomplete => 1,
            TrackedStatus::Failed => 2,
            TrackedStatus::Complete => 3,
        };
        rank(a.status)
            .cmp(&rank(b.status))
            .then_with(|| a.repo_id.cmp(&b.repo_id))
            .then_with(|| a.filename.cmp(&b.filename))
    });

    if changed {
        save_tracked_to(tracker_path, &reconciled);
    }
    reconciled
}

pub fn reconcile_downloads(models_dir: &Path) -> Vec<TrackedDownload> {
    reconcile_downloads_with_path(&download_tracker_path(), models_dir)
}

pub struct HfManager {
    pub searching: Arc<AtomicBool>,
    pub repos: Arc<Mutex<Vec<HfRepoSummary>>>,
    pub search_error: Arc<Mutex<Option<String>>>,

    pub inspecting: Arc<AtomicBool>,
    pub inspect_seq: Arc<AtomicU64>,
    pub selected_repo: Arc<Mutex<Option<String>>>,
    pub repo_files: Arc<Mutex<Vec<HfStrataFile>>>,
    pub repo_card: Arc<Mutex<Option<HfModelCard>>>,
    pub repo_cache: Arc<Mutex<HashMap<String, (Vec<HfStrataFile>, HfModelCard)>>>,

    pub tracked: Arc<Mutex<Vec<TrackedDownload>>>,
    pub download: Arc<Mutex<BatchDownloadState>>,
    pub cancel_download: Arc<AtomicBool>,
}

impl Default for HfManager {
    fn default() -> Self {
        Self {
            searching: Arc::new(AtomicBool::new(false)),
            repos: Arc::new(Mutex::new(Vec::new())),
            search_error: Arc::new(Mutex::new(None)),
            inspecting: Arc::new(AtomicBool::new(false)),
            inspect_seq: Arc::new(AtomicU64::new(0)),
            selected_repo: Arc::new(Mutex::new(None)),
            repo_files: Arc::new(Mutex::new(Vec::new())),
            repo_card: Arc::new(Mutex::new(None)),
            repo_cache: Arc::new(Mutex::new(HashMap::new())),
            tracked: Arc::new(Mutex::new(Vec::new())),
            download: Arc::new(Mutex::new(BatchDownloadState::default())),
            cancel_download: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl HfManager {
    pub fn search(&self, query: String, sort: &str) {
        if self.searching.swap(true, Ordering::SeqCst) {
            return;
        }
        let searching = self.searching.clone();
        let repos_arc = self.repos.clone();
        let err_arc = self.search_error.clone();
        let sort_s = sort.to_string();

        thread::spawn(move || {
            *err_arc.lock().unwrap() = None;
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(25))
                .user_agent(concat!("Strata-UI/", env!("CARGO_PKG_VERSION")))
                .build();

            let q = if query.trim().is_empty() {
                "Strata".to_string()
            } else {
                query.trim().to_string()
            };

            let res = client
                .map_err(|e| e.to_string())
                .and_then(|c| {
                    c.get("https://huggingface.co/api/models")
                        .query(&[
                            ("search", q.as_str()),
                            ("sort", sort_s.as_str()),
                            ("direction", "-1"),
                            ("limit", "40"),
                            ("expand[]", "downloads"),
                            ("expand[]", "likes"),
                            ("expand[]", "lastModified"),
                            ("expand[]", "tags"),
                            ("expand[]", "safetensors"),
                        ])
                        .send()
                        .map_err(|e| e.to_string())
                })
                .and_then(|r| {
                    if r.status().is_success() {
                        r.json::<Vec<HfRepoSummary>>().map_err(|e| e.to_string())
                    } else {
                        Err(format!("Hugging Face HTTP {}", r.status()))
                    }
                });

            match res {
                Ok(list) => *repos_arc.lock().unwrap() = list,
                Err(e) => *err_arc.lock().unwrap() = Some(e),
            }
            searching.store(false, Ordering::SeqCst);
        });
    }

    pub fn inspect_repo(&self, repo_id: String, hf_token: Option<String>) {
        let seq = self.inspect_seq.fetch_add(1, Ordering::SeqCst) + 1;
        *self.selected_repo.lock().unwrap() = Some(repo_id.clone());

        if let Some((cached_files, cached_card)) = self.repo_cache.lock().unwrap().get(&repo_id).cloned() {
            *self.repo_files.lock().unwrap() = cached_files;
            *self.repo_card.lock().unwrap() = Some(cached_card);
            self.inspecting.store(false, Ordering::SeqCst);
            return;
        }

        self.inspecting.store(true, Ordering::SeqCst);
        *self.repo_card.lock().unwrap() = Some(HfModelCard {
            repo_id: repo_id.clone(),
            readme_loading: true,
            ..Default::default()
        });

        let inspecting = self.inspecting.clone();
        let inspect_seq = self.inspect_seq.clone();
        let files_arc = self.repo_files.clone();
        let card_arc = self.repo_card.clone();
        let cache_arc = self.repo_cache.clone();
        let err_arc = self.search_error.clone();

        thread::spawn(move || {
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(25))
                .user_agent(concat!("Strata-UI/", env!("CARGO_PKG_VERSION")))
                .build();

            let url = format!("https://huggingface.co/api/models/{repo_id}?blobs=true");
            let token_trimmed = hf_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);

            let res = client.as_ref().map_err(|e| e.to_string()).and_then(|c| {
                let mut req = c.get(&url);
                if let Some(ref tok) = token_trimmed {
                    req = req.header("Authorization", format!("Bearer {tok}"));
                }
                req.send().map_err(|e| e.to_string()).and_then(|r| {
                    if r.status().is_success() {
                        r.json::<HfRepoDetailRaw>().map_err(|e| e.to_string())
                    } else {
                        Err(format!("Repo inspect HTTP {}", r.status()))
                    }
                })
            });

            match res {
                Ok(detail) => {
                    let meta = extract_card_meta(&detail);
                    let readme_file = meta.readme_filename.clone();
                    let mut files: Vec<HfStrataFile> = detail
                        .siblings
                        .into_iter()
                        .filter(|s| s.rfilename.ends_with(".strata") || s.rfilename.ends_with(".gguf"))
                        .map(|s| {
                            let sz = s.lfs.as_ref().map(|l| l.size).or(s.size).unwrap_or(0);
                            let sha = s.lfs.and_then(|l| if l.sha256.is_empty() { None } else { Some(l.sha256) });
                            let role = classify_strata_file(&s.rfilename);
                            HfStrataFile {
                                repo_id: detail.id.clone(),
                                filename: s.rfilename,
                                size_bytes: sz,
                                sha256: sha,
                                role,
                                selected: false,
                            }
                        })
                        .collect();
                    files.sort_by(|a, b| a.filename.cmp(&b.filename));
                    // Auto-select companions (PLE, MTP, Vision) + first Compact/Main pack for 1-click bundle UX
                    let mut picked_main = false;
                    for f in &mut files {
                        match f.role {
                            BundleRole::Ple | BundleRole::Mtp | BundleRole::Vision => f.selected = true,
                            BundleRole::Main => {
                                if !picked_main
                                    && (f.filename.to_ascii_lowercase().contains("compact")
                                        || f.size_bytes < 16_000_000_000)
                                {
                                    f.selected = true;
                                    picked_main = true;
                                }
                            }
                        }
                    }
                    if !picked_main {
                        if let Some(first_main) = files.iter_mut().find(|f| f.role == BundleRole::Main) {
                            first_main.selected = true;
                        }
                    }

                    let mut card = HfModelCard {
                        repo_id: repo_id.clone(),
                        meta,
                        readme_markdown: None,
                        readme_error: None,
                        readme_loading: readme_file.is_some(),
                    };

                    if inspect_seq.load(Ordering::SeqCst) == seq {
                        *err_arc.lock().unwrap() = None;
                        *files_arc.lock().unwrap() = files.clone();
                        *card_arc.lock().unwrap() = Some(card.clone());
                        inspecting.store(false, Ordering::SeqCst);
                    }

                    // Fetch README.md in the same background worker without blocking bundle file inspection
                    if let Some(fname) = readme_file {
                        let readme_url = format!("https://huggingface.co/{repo_id}/raw/main/{fname}");
                        let readme_res = client.as_ref().map_err(|e| e.to_string()).and_then(|c| {
                            let mut req = c.get(&readme_url);
                            if let Some(ref tok) = token_trimmed {
                                req = req.header("Authorization", format!("Bearer {tok}"));
                            }
                            req.send().map_err(|e| e.to_string()).and_then(|r| {
                                if r.status().is_success() {
                                    const MAX_README_BYTES: u64 = 512 * 1024;
                                    let mut buf = Vec::new();
                                    r.take(MAX_README_BYTES)
                                        .read_to_end(&mut buf)
                                        .map_err(|e| e.to_string())?;
                                    Ok(String::from_utf8_lossy(&buf).into_owned())
                                } else {
                                    Err(format!("Model card HTTP {}", r.status()))
                                }
                            })
                        });
                        card.readme_loading = false;
                        match readme_res {
                            Ok(txt) => card.readme_markdown = Some(txt),
                            Err(e) => card.readme_error = Some(e),
                        }
                    }

                    cache_arc
                        .lock()
                        .unwrap()
                        .insert(repo_id.clone(), (files, card.clone()));
                    if inspect_seq.load(Ordering::SeqCst) == seq {
                        *card_arc.lock().unwrap() = Some(card);
                    }
                }
                Err(e) => {
                    if inspect_seq.load(Ordering::SeqCst) == seq {
                        *err_arc.lock().unwrap() = Some(e.clone());
                        files_arc.lock().unwrap().clear();
                        *card_arc.lock().unwrap() = Some(HfModelCard {
                            repo_id: repo_id.clone(),
                            readme_error: Some(e),
                            readme_loading: false,
                            ..Default::default()
                        });
                        inspecting.store(false, Ordering::SeqCst);
                    }
                }
            }
        });
    }

    pub fn refresh_tracked(&self, models_dir: &Path) {
        let list = reconcile_downloads(models_dir);
        *self.tracked.lock().unwrap() = list;
    }

    pub fn incomplete_count(&self) -> usize {
        self.tracked
            .lock()
            .unwrap()
            .iter()
            .filter(|t| matches!(t.status, TrackedStatus::Incomplete | TrackedStatus::Failed))
            .count()
    }

    pub fn resume_tracked_download(
        &self,
        item: &TrackedDownload,
        models_dir: PathBuf,
        hf_token: Option<String>,
    ) {
        if !item.can_resume() {
            return;
        }
        let file = HfStrataFile {
            repo_id: item.repo_id.clone(),
            filename: item.filename.clone(),
            size_bytes: item.expected_bytes,
            sha256: item.sha256.clone(),
            role: item.role,
            selected: true,
        };
        self.start_bundle_download(vec![file], item.dest_dir.clone(), models_dir, hf_token);
    }

    pub fn discard_tracked_download(&self, item: &TrackedDownload, models_dir: &Path) {
        let part = item.part_path();
        if part.is_file() {
            let _ = fs::remove_file(&part);
        }
        let tracker_path = download_tracker_path();
        let mut list = load_tracked_from(&tracker_path);
        let leaf = item.leaf_name();
        list.retain(|e| !(e.dest_dir == item.dest_dir && e.leaf_name().eq_ignore_ascii_case(&leaf)));
        save_tracked_to(&tracker_path, &list);
        self.refresh_tracked(models_dir);
    }

    pub fn start_bundle_download(
        &self,
        files: Vec<HfStrataFile>,
        dest_dir: PathBuf,
        models_dir: PathBuf,
        hf_token: Option<String>,
    ) {
        if files.is_empty() {
            return;
        }
        {
            if self.download.lock().unwrap().active {
                return;
            }
        }
        self.cancel_download.store(false, Ordering::SeqCst);
        let dl_arc = self.download.clone();
        let cancel = self.cancel_download.clone();
        let tracked_arc = self.tracked.clone();

        {
            let mut st = dl_arc.lock().unwrap();
            *st = BatchDownloadState {
                active: true,
                current_idx: 0,
                total_files: files.len(),
                current_file: files[0].filename.clone(),
                downloaded_bytes: 0,
                total_bytes: files[0].size_bytes,
                speed_mib_s: 0.0,
                phase: "Starting bundle...".into(),
                completed_files: Vec::new(),
                error: None,
            };
        }

        let tracker_path = download_tracker_path();
        thread::spawn(move || {
            let mut completed = Vec::new();
            let mut err_out = None;
            for (idx, file) in files.iter().enumerate() {
                // Record InProgress before starting so even an abrupt kill leaves a tracked entry
                let initial_bytes = match file_disk_status(&dest_dir, &file.filename, file.size_bytes) {
                    FileDiskStatus::Incomplete { downloaded, .. } => downloaded,
                    FileDiskStatus::Complete { bytes } => bytes,
                    FileDiskStatus::NotDownloaded => 0,
                };
                upsert_tracked_entry(
                    &tracker_path,
                    TrackedDownload {
                        repo_id: file.repo_id.clone(),
                        filename: file.filename.clone(),
                        dest_dir: dest_dir.clone(),
                        role: file.role,
                        expected_bytes: file.size_bytes,
                        downloaded_bytes: initial_bytes,
                        sha256: file.sha256.clone(),
                        status: TrackedStatus::InProgress,
                        last_error: None,
                        updated_at: Local::now().to_rfc3339(),
                    },
                );
                {
                    let mut st = dl_arc.lock().unwrap();
                    st.current_idx = idx + 1;
                    st.current_file = file.filename.clone();
                    st.downloaded_bytes = initial_bytes;
                    st.total_bytes = file.size_bytes;
                    st.phase = format!("File {}/{}: Connecting...", idx + 1, files.len());
                }
                match download_one(file, &dest_dir, hf_token.as_deref(), &dl_arc, &cancel) {
                    Ok(p) => {
                        let final_bytes = fs::metadata(&p).map(|m| m.len()).unwrap_or(file.size_bytes);
                        upsert_tracked_entry(
                            &tracker_path,
                            TrackedDownload {
                                repo_id: file.repo_id.clone(),
                                filename: file.filename.clone(),
                                dest_dir: dest_dir.clone(),
                                role: file.role,
                                expected_bytes: file.size_bytes.max(final_bytes),
                                downloaded_bytes: final_bytes,
                                sha256: file.sha256.clone(),
                                status: TrackedStatus::Complete,
                                last_error: None,
                                updated_at: Local::now().to_rfc3339(),
                            },
                        );
                        completed.push((file.role, p));
                    }
                    Err(e) => {
                        let cur_bytes = match file_disk_status(&dest_dir, &file.filename, file.size_bytes) {
                            FileDiskStatus::Incomplete { downloaded, .. } => downloaded,
                            _ => 0,
                        };
                        upsert_tracked_entry(
                            &tracker_path,
                            TrackedDownload {
                                repo_id: file.repo_id.clone(),
                                filename: file.filename.clone(),
                                dest_dir: dest_dir.clone(),
                                role: file.role,
                                expected_bytes: file.size_bytes,
                                downloaded_bytes: cur_bytes,
                                sha256: file.sha256.clone(),
                                status: TrackedStatus::Incomplete,
                                last_error: Some(e.clone()),
                                updated_at: Local::now().to_rfc3339(),
                            },
                        );
                        err_out = Some(e);
                        break;
                    }
                }
            }

            let updated_tracked = reconcile_downloads_with_path(&tracker_path, &models_dir);
            *tracked_arc.lock().unwrap() = updated_tracked;

            let mut st = dl_arc.lock().unwrap();
            st.active = false;
            st.completed_files = completed;
            if let Some(e) = err_out {
                st.phase = "Stopped".into();
                st.error = Some(e);
            } else {
                st.phase = format!("Bundle complete ({} file(s) verified)", st.completed_files.len());
            }
        });
    }

    pub fn cancel_active_download(&self) {
        self.cancel_download.store(true, Ordering::SeqCst);
    }
}

fn download_one(
    file: &HfStrataFile,
    dest_dir: &Path,
    hf_token: Option<&str>,
    dl_arc: &Arc<Mutex<BatchDownloadState>>,
    cancel: &Arc<AtomicBool>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dest_dir).map_err(|e| format!("Cannot create folder: {e}"))?;
    let leaf = Path::new(&file.filename)
        .file_name()
        .ok_or_else(|| "Invalid filename".to_string())?;
    let final_path = dest_dir.join(leaf);
    if final_path.exists() {
        let cur_len = final_path.metadata().map(|m| m.len()).unwrap_or(0);
        if file.size_bytes > 0 && cur_len == file.size_bytes {
            return Ok(final_path);
        }
    }

    let part_path = dest_dir.join(format!("{}.part", leaf.to_string_lossy()));
    let existing_len = part_path.metadata().map(|m| m.len()).unwrap_or(0);
    let url = format!("https://huggingface.co/{}/resolve/main/{}", file.repo_id, file.filename);

    let client = reqwest::blocking::Client::builder()
        .timeout(None)
        .connect_timeout(Duration::from_secs(30))
        .user_agent(concat!("Strata-UI/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;

    let mut req = client.get(&url);
    if let Some(tok) = hf_token {
        if !tok.trim().is_empty() {
            req = req.header("Authorization", format!("Bearer {}", tok.trim()));
        }
    }
    if existing_len > 0 {
        req = req.header("Range", format!("bytes={existing_len}-"));
    }

    let mut resp = req.send().map_err(|e| format!("Download failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("Hugging Face HTTP {status} for {}", file.filename));
    }

    let resumed = status == reqwest::StatusCode::PARTIAL_CONTENT && existing_len > 0;
    let total = if resumed {
        existing_len + resp.content_length().unwrap_or(0)
    } else {
        resp.content_length().unwrap_or(file.size_bytes)
    };

    let mut out = if resumed {
        OpenOptions::new().append(true).open(&part_path).map_err(|e| e.to_string())?
    } else {
        File::create(&part_path).map_err(|e| e.to_string())?
    };

    let mut downloaded = if resumed { existing_len } else { 0 };
    {
        let mut st = dl_arc.lock().unwrap();
        st.total_bytes = total.max(file.size_bytes);
        st.downloaded_bytes = downloaded;
        st.phase = if resumed { "Resuming...".into() } else { "Downloading...".into() };
    }

    let mut buf = vec![0u8; 1024 * 1024];
    let mut last_tick = Instant::now();
    let mut bytes_tick: u64 = 0;

    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("Cancelled by user (partial file kept for resume).".into());
        }
        let n = resp.read(&mut buf).map_err(|e| format!("Read error: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| format!("Write error: {e}"))?;
        downloaded += n as u64;
        bytes_tick += n as u64;

        let dt = last_tick.elapsed();
        if dt >= Duration::from_millis(350) {
            let speed = (bytes_tick as f64 / (1024.0 * 1024.0)) / dt.as_secs_f64();
            let mut st = dl_arc.lock().unwrap();
            st.downloaded_bytes = downloaded;
            st.speed_mib_s = speed;
            last_tick = Instant::now();
            bytes_tick = 0;
        }
    }
    out.flush().map_err(|e| e.to_string())?;
    drop(out);

    if let Some(expected) = &file.sha256 {
        {
            let mut st = dl_arc.lock().unwrap();
            st.downloaded_bytes = downloaded;
            st.speed_mib_s = 0.0;
            st.phase = "Verifying SHA-256...".into();
        }
        let mut hasher = Sha256::new();
        let mut f = File::open(&part_path).map_err(|e| e.to_string())?;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err("Cancelled during SHA-256 check.".into());
            }
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let got = format!("{:x}", hasher.finalize());
        if !got.eq_ignore_ascii_case(expected) {
            return Err(format!("SHA-256 mismatch for {}: expected {expected}, got {got}", file.filename));
        }
    }

    if final_path.exists() {
        fs::remove_file(&final_path).map_err(|e| e.to_string())?;
    }
    fs::rename(&part_path, &final_path).map_err(|e| e.to_string())?;
    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_card_meta_with_array_base_model_and_string_gated() {
        let payload = r#"{
            "id": "strata-engine/Qwen4-35B-A3B-Strata",
            "downloads": 1234,
            "likes": 56,
            "lastModified": "2026-12-13T10:20:30.000Z",
            "gated": "auto",
            "tags": ["strata", "moe"],
            "cardData": {
                "license": "apache-2.0",
                "base_model": ["Qwen/Qwen4-35B-A3B", "other/model"],
                "quantized_by": "strata-engine"
            },
            "siblings": [
                { "rfilename": "readme.md" },
                { "rfilename": "Qwen4-35B-A3B-Compact.strata" }
            ]
        }"#;
        let detail: HfRepoDetailRaw = serde_json::from_str(payload).expect("parse HF detail");
        let meta = extract_card_meta(&detail);
        assert_eq!(meta.license.as_deref(), Some("apache-2.0"));
        assert_eq!(meta.base_model.as_deref(), Some("Qwen/Qwen4-35B-A3B"));
        assert_eq!(meta.quantized_by.as_deref(), Some("strata-engine"));
        assert!(meta.gated);
        assert_eq!(meta.last_modified.as_deref(), Some("2026-12-13"));
        assert_eq!(meta.readme_filename.as_deref(), Some("readme.md"));
        assert_eq!(
            hf_repo_url("strata-engine/Qwen4-35B-A3B-Strata"),
            "https://huggingface.co/strata-engine/Qwen4-35B-A3B-Strata"
        );
    }

    #[test]
    fn download_tracker_detects_incomplete_part_truncated_and_promotes_complete() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let tmp = std::env::temp_dir().join(format!("strata_hf_tracker_{nanos}"));
        let models_dir = tmp.join("models");
        let sub_dir = models_dir.join("qwen4-strata");
        fs::create_dir_all(&sub_dir).unwrap();
        let tracker_path = tmp.join("hf-downloads.json");

        // 1. Tracked file interrupted mid-download (.part exists on disk)
        fs::write(sub_dir.join("Model-Compact.strata.part"), vec![0u8; 4096]).unwrap();
        upsert_tracked_entry(
            &tracker_path,
            TrackedDownload {
                repo_id: "strata-engine/Qwen4-35B-A3B-Strata".into(),
                filename: "Model-Compact.strata".into(),
                dest_dir: sub_dir.clone(),
                role: BundleRole::Main,
                expected_bytes: 16_384,
                downloaded_bytes: 0,
                sha256: None,
                status: TrackedStatus::InProgress,
                last_error: None,
                updated_at: "2026-12-21T00:00:00Z".into(),
            },
        );

        // 2. Untracked orphan .part file discovered purely from models_dir scan on next launch
        fs::write(sub_dir.join("Orphan-PLE.gguf.part"), vec![1u8; 1024]).unwrap();

        // 3. Truncated final file (size < expected_bytes) detected as Incomplete
        fs::write(sub_dir.join("Truncated.strata"), vec![2u8; 512]).unwrap();
        upsert_tracked_entry(
            &tracker_path,
            TrackedDownload {
                repo_id: "org/truncated".into(),
                filename: "Truncated.strata".into(),
                dest_dir: sub_dir.clone(),
                role: BundleRole::Main,
                expected_bytes: 2048,
                downloaded_bytes: 2048,
                sha256: None,
                status: TrackedStatus::Complete,
                last_error: None,
                updated_at: "2026-12-21T00:00:00Z".into(),
            },
        );

        let rec = reconcile_downloads_with_path(&tracker_path, &models_dir);
        assert_eq!(rec.len(), 3);
        let compact = rec.iter().find(|r| r.filename == "Model-Compact.strata").unwrap();
        assert_eq!(compact.status, TrackedStatus::Incomplete);
        assert_eq!(compact.downloaded_bytes, 4096);
        assert!((compact.progress_frac().unwrap() - 0.25).abs() < 0.01);

        let orphan = rec.iter().find(|r| r.filename == "Orphan-PLE.gguf").unwrap();
        assert_eq!(orphan.status, TrackedStatus::Incomplete);
        assert_eq!(orphan.role, BundleRole::Ple);
        assert_eq!(orphan.downloaded_bytes, 1024);

        let trunc = rec.iter().find(|r| r.filename == "Truncated.strata").unwrap();
        assert_eq!(trunc.status, TrackedStatus::Incomplete);
        assert_eq!(trunc.downloaded_bytes, 512);

        // 4. Complete the file on disk -> next reconcile promotes to Complete
        fs::remove_file(sub_dir.join("Model-Compact.strata.part")).unwrap();
        fs::write(sub_dir.join("Model-Compact.strata"), vec![0u8; 16_384]).unwrap();
        let rec2 = reconcile_downloads_with_path(&tracker_path, &models_dir);
        let compact2 = rec2.iter().find(|r| r.filename == "Model-Compact.strata").unwrap();
        assert_eq!(compact2.status, TrackedStatus::Complete);
        assert_eq!(compact2.downloaded_bytes, 16_384);

        let _ = fs::remove_dir_all(&tmp);
    }
}
