#![allow(dead_code)]
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize)]
pub struct HfRepoSummary {
    pub id: String,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub likes: u64,
    #[serde(default, rename = "lastModified")]
    pub last_modified: String,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    if lower.contains("ple-") || lower.contains("ple_") || lower.contains("ngram") {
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

pub struct HfManager {
    pub searching: Arc<AtomicBool>,
    pub repos: Arc<Mutex<Vec<HfRepoSummary>>>,
    pub search_error: Arc<Mutex<Option<String>>>,

    pub inspecting: Arc<AtomicBool>,
    pub selected_repo: Arc<Mutex<Option<String>>>,
    pub repo_files: Arc<Mutex<Vec<HfStrataFile>>>,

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
            selected_repo: Arc::new(Mutex::new(None)),
            repo_files: Arc::new(Mutex::new(Vec::new())),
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

    pub fn inspect_repo(&self, repo_id: String) {
        self.inspecting.store(true, Ordering::SeqCst);
        *self.selected_repo.lock().unwrap() = Some(repo_id.clone());
        let inspecting = self.inspecting.clone();
        let files_arc = self.repo_files.clone();
        let err_arc = self.search_error.clone();

        thread::spawn(move || {
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(25))
                .user_agent(concat!("Strata-UI/", env!("CARGO_PKG_VERSION")))
                .build();

            let url = format!("https://huggingface.co/api/models/{repo_id}?blobs=true");
            let res = client
                .map_err(|e| e.to_string())
                .and_then(|c| c.get(&url).send().map_err(|e| e.to_string()))
                .and_then(|r| {
                    if r.status().is_success() {
                        r.json::<HfRepoDetailRaw>().map_err(|e| e.to_string())
                    } else {
                        Err(format!("Repo inspect HTTP {}", r.status()))
                    }
                });

            match res {
                Ok(detail) => {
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
                                if !picked_main && (f.filename.to_ascii_lowercase().contains("compact") || f.size_bytes < 16_000_000_000) {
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
                    *files_arc.lock().unwrap() = files;
                }
                Err(e) => {
                    *err_arc.lock().unwrap() = Some(e);
                    files_arc.lock().unwrap().clear();
                }
            }
            inspecting.store(false, Ordering::SeqCst);
        });
    }

    pub fn start_bundle_download(
        &self,
        files: Vec<HfStrataFile>,
        dest_dir: PathBuf,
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

        thread::spawn(move || {
            let mut completed = Vec::new();
            let mut err_out = None;
            for (idx, file) in files.iter().enumerate() {
                {
                    let mut st = dl_arc.lock().unwrap();
                    st.current_idx = idx + 1;
                    st.current_file = file.filename.clone();
                    st.downloaded_bytes = 0;
                    st.total_bytes = file.size_bytes;
                    st.phase = format!("File {}/{}: Connecting...", idx + 1, files.len());
                }
                match download_one(file, &dest_dir, hf_token.as_deref(), &dl_arc, &cancel) {
                    Ok(p) => completed.push((file.role, p)),
                    Err(e) => {
                        err_out = Some(e);
                        break;
                    }
                }
            }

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
