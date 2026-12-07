use chrono::Local;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};
use std::thread;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

#[derive(Debug, Clone, Default)]
pub struct GitInfo {
    pub is_repo: bool,
    pub remote_url: String,
    pub branch: String,
    pub commit: String,
    pub subject: String,
    pub behind: Option<usize>,
    pub has_engine_cmake: bool,
    pub cuda13_path: Option<String>,
    pub vs2022_vcvars: Option<String>,
    pub ninja_path: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ExternalStrataInfo {
    pub pid: u32,
    pub name: String,
    pub mem_kib: u64,
    pub is_port_listener: bool,
    pub is_managed: bool,
}

pub struct ProcessManager {
    pub managed_pid: Arc<AtomicU32>,
    pub managed_running: Arc<AtomicBool>,
    pub attached_pid: Arc<AtomicU32>,
    pub detected_instances: Arc<Mutex<Vec<ExternalStrataInfo>>>,
    pub local_logs: Arc<Mutex<VecDeque<String>>>,

    pub build_running: Arc<AtomicBool>,
    pub build_pid: Arc<AtomicU32>,
    pub build_logs: Arc<Mutex<VecDeque<String>>>,
    pub build_status: Arc<Mutex<String>>,

    pub git_info: Arc<Mutex<GitInfo>>,
}

impl Default for ProcessManager {
    fn default() -> Self {
        Self {
            managed_pid: Arc::new(AtomicU32::new(0)),
            managed_running: Arc::new(AtomicBool::new(false)),
            attached_pid: Arc::new(AtomicU32::new(0)),
            detected_instances: Arc::new(Mutex::new(Vec::new())),
            local_logs: Arc::new(Mutex::new(VecDeque::with_capacity(1000))),
            build_running: Arc::new(AtomicBool::new(false)),
            build_pid: Arc::new(AtomicU32::new(0)),
            build_logs: Arc::new(Mutex::new(VecDeque::with_capacity(1500))),
            build_status: Arc::new(Mutex::new("Idle".to_string())),
            git_info: Arc::new(Mutex::new(GitInfo::default())),
        }
    }
}

fn push_log(buf: &Arc<Mutex<VecDeque<String>>>, line: String, cap: usize) {
    let mut g = buf.lock().unwrap();
    if g.len() >= cap {
        g.pop_front();
    }
    g.push_back(line);
}

fn pipe_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    buf: Arc<Mutex<VecDeque<String>>>,
    prefix: &'static str,
    cap: usize,
) {
    thread::spawn(move || {
        let br = BufReader::new(reader);
        for line in br.lines().map_while(Result::ok) {
            let ts = Local::now().format("%H:%M:%S");
            push_log(&buf, format!("[{ts}]{prefix} {line}"), cap);
        }
    });
}

fn kill_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"]);
        cmd.creation_flags(CREATE_NO_WINDOW);
        let _ = cmd.status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
    }
}

pub fn find_pid_on_port(port: u16) -> Option<u32> {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("netstat");
        cmd.args(["-ano", "-p", "TCP"]);
        cmd.creation_flags(CREATE_NO_WINDOW);
        let out = cmd.output().ok()?;
        let txt = String::from_utf8_lossy(&out.stdout);
        let needle = format!(":{port}");
        for line in txt.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 5 && parts[3].eq_ignore_ascii_case("LISTENING") && parts[1].ends_with(&needle) {
                if let Ok(pid) = parts[4].parse::<u32>() {
                    if pid > 0 {
                        return Some(pid);
                    }
                }
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = port;
        None
    }
}

/// Discovers any running `strata*.exe` engine processes on Windows via `tasklist /FO CSV /NH`.
pub fn list_strata_os_processes() -> Vec<(u32, String, u64)> {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("tasklist");
        cmd.args(["/FO", "CSV", "/NH"]);
        cmd.creation_flags(CREATE_NO_WINDOW);
        let Ok(out) = cmd.output() else {
            return Vec::new();
        };
        let txt = String::from_utf8_lossy(&out.stdout);
        let my_pid = std::process::id();
        let mut res = Vec::new();
        for line in txt.lines() {
            let trimmed = line.trim();
            if !trimmed.starts_with('"') {
                continue;
            }
            let fields: Vec<&str> = trimmed.trim_matches('"').split("\",\"").collect();
            if fields.len() >= 5 {
                let img = fields[0];
                let lower = img.to_ascii_lowercase();
                if lower.starts_with("strata") && !lower.contains("strata-ui") {
                    if let Ok(pid) = fields[1].trim().parse::<u32>() {
                        if pid != my_pid {
                            let mem_digits: String = fields[4].chars().filter(|c| c.is_ascii_digit()).collect();
                            let mem_kib = mem_digits.parse::<u64>().unwrap_or(0);
                            res.push((pid, img.to_string(), mem_kib));
                        }
                    }
                }
            }
        }
        res
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

impl ProcessManager {
    /// Background scanner that detects running/orphaned Strata instances and auto-attaches on launch.
    pub fn spawn_instance_scanner(&self, port_shared: Arc<Mutex<u16>>) {
        let managed_pid = self.managed_pid.clone();
        let attached_pid = self.attached_pid.clone();
        let detected = self.detected_instances.clone();
        let logs = self.local_logs.clone();

        thread::spawn(move || {
            let mut announced_attach: u32 = 0;
            loop {
                let port = *port_shared.lock().unwrap();
                let port_pid = find_pid_on_port(port);
                let cur_managed = managed_pid.load(Ordering::SeqCst);
                let raw = list_strata_os_processes();

                let mut instances: Vec<ExternalStrataInfo> = raw
                    .into_iter()
                    .map(|(pid, name, mem_kib)| ExternalStrataInfo {
                        pid,
                        name,
                        mem_kib,
                        is_port_listener: port_pid == Some(pid),
                        is_managed: cur_managed != 0 && pid == cur_managed,
                    })
                    .collect();

                if let Some(pp) = port_pid {
                    if !instances.iter().any(|i| i.pid == pp) {
                        if !instances.is_empty() || cur_managed == pp {
                            instances.push(ExternalStrataInfo {
                                pid: pp,
                                name: format!("server.py (:{port})"),
                                mem_kib: 0,
                                is_port_listener: true,
                                is_managed: cur_managed != 0 && pp == cur_managed,
                            });
                        }
                    }
                }

                if cur_managed == 0 {
                    let prev = attached_pid.load(Ordering::SeqCst);
                    let still_alive = prev != 0 && instances.iter().any(|i| i.pid == prev);
                    if !still_alive {
                        let candidate = instances
                            .iter()
                            .find(|i| i.is_port_listener)
                            .or_else(|| instances.iter().max_by_key(|i| i.mem_kib))
                            .map(|i| i.pid)
                            .unwrap_or(0);
                        attached_pid.store(candidate, Ordering::SeqCst);
                        if candidate != 0 && candidate != announced_attach {
                            announced_attach = candidate;
                            let ts = Local::now().format("%H:%M:%S");
                            push_log(
                                &logs,
                                format!("[{ts}] Auto-attached to existing Strata instance (PID {candidate})."),
                                1000,
                            );
                        } else if candidate == 0 {
                            announced_attach = 0;
                        }
                    }
                } else {
                    attached_pid.store(0, Ordering::SeqCst);
                    announced_attach = 0;
                }

                *detected.lock().unwrap() = instances;
                thread::sleep(std::time::Duration::from_secs(2));
            }
        });
    }

    pub fn attach_to_pid(&self, pid: u32) {
        self.attached_pid.store(pid, Ordering::SeqCst);
        let ts = Local::now().format("%H:%M:%S");
        push_log(&self.local_logs, format!("[{ts}] Attached to Strata process (PID {pid})."), 1000);
    }

    pub fn kill_specific_pid(&self, pid: u32) {
        let ts = Local::now().format("%H:%M:%S");
        push_log(&self.local_logs, format!("[{ts}] Terminating Strata process tree (PID {pid})..."), 1000);
        kill_tree(pid);
        if self.managed_pid.load(Ordering::SeqCst) == pid {
            self.managed_pid.store(0, Ordering::SeqCst);
            self.managed_running.store(false, Ordering::SeqCst);
        }
        if self.attached_pid.load(Ordering::SeqCst) == pid {
            self.attached_pid.store(0, Ordering::SeqCst);
        }
    }

    pub fn kill_all_orphans(&self) {
        let cur_managed = self.managed_pid.load(Ordering::SeqCst);
        let pids: Vec<u32> = self
            .detected_instances
            .lock()
            .unwrap()
            .iter()
            .filter(|i| !i.is_managed && i.pid != cur_managed)
            .map(|i| i.pid)
            .collect();
        let ts = Local::now().format("%H:%M:%S");
        if pids.is_empty() {
            push_log(&self.local_logs, format!("[{ts}] No orphaned Strata processes found."), 1000);
            return;
        }
        push_log(&self.local_logs, format!("[{ts}] Cleaning up {} orphaned Strata process(es): {:?}", pids.len(), pids), 1000);
        for pid in pids {
            kill_tree(pid);
        }
        self.attached_pid.store(0, Ordering::SeqCst);
    }

    pub fn start_strata(
        &self,
        root: &Path,
        profile_path: &Path,
        port: u16,
        open_visible_console: bool,
    ) -> Result<(), String> {
        if self.managed_running.load(Ordering::SeqCst) {
            return Err("Strata is already running (managed by this UI).".into());
        }
        let terminal_dir = root.join("terminal");
        let py = terminal_dir.join(".venv").join("Scripts").join("python.exe");
        let server_py = terminal_dir.join("serve").join("server.py");
        if !py.exists() {
            return Err(format!("Strata Python venv not found at {}", py.display()));
        }
        if !server_py.exists() {
            return Err(format!("Strata server.py not found at {}", server_py.display()));
        }
        if !profile_path.exists() {
            return Err(format!("Profile JSON not found at {}", profile_path.display()));
        }

        let mut cmd = Command::new(&py);
        cmd.current_dir(&terminal_dir)
            .arg(&server_py)
            .args(["--engine", "strata", "--config"])
            .arg(profile_path)
            .args(["--port", &port.to_string()]);

        let ts = Local::now().format("%H:%M:%S");
        push_log(
            &self.local_logs,
            format!(
                "[{ts}] Starting Strata ({}) -> {} on port {port}",
                if open_visible_console { "visible console" } else { "integrated logs" },
                profile_path.file_name().unwrap_or_default().to_string_lossy()
            ),
            1000,
        );

        let mut child: Child = if open_visible_console {
            #[cfg(windows)]
            {
                cmd.creation_flags(CREATE_NEW_CONSOLE);
            }
            cmd.spawn().map_err(|e| format!("Failed to start Strata: {e}"))?
        } else {
            #[cfg(windows)]
            {
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut c = cmd.spawn().map_err(|e| format!("Failed to start Strata: {e}"))?;
            if let Some(out) = c.stdout.take() {
                pipe_reader(out, self.local_logs.clone(), "", 1000);
            }
            if let Some(err) = c.stderr.take() {
                pipe_reader(err, self.local_logs.clone(), " [err]", 1000);
            }
            c
        };

        let pid = child.id();
        self.managed_pid.store(pid, Ordering::SeqCst);
        self.managed_running.store(true, Ordering::SeqCst);

        let managed_pid = self.managed_pid.clone();
        let managed_running = self.managed_running.clone();
        let logs = self.local_logs.clone();
        thread::spawn(move || {
            let st = child.wait();
            let ts = Local::now().format("%H:%M:%S");
            match st {
                Ok(s) => push_log(&logs, format!("[{ts}] Strata exited (code: {:?})", s.code()), 1000),
                Err(e) => push_log(&logs, format!("[{ts}] Strata wait error: {e}"), 1000),
            }
            managed_pid.store(0, Ordering::SeqCst);
            managed_running.store(false, Ordering::SeqCst);
        });

        Ok(())
    }

    pub fn stop_strata(&self, _port: u16) {
        let pid = self.managed_pid.swap(0, Ordering::SeqCst);
        let ts = Local::now().format("%H:%M:%S");
        if pid != 0 {
            push_log(&self.local_logs, format!("[{ts}] Stopping Strata process tree (PID {pid})..."), 1000);
            kill_tree(pid);
            self.managed_running.store(false, Ordering::SeqCst);
            for (spid, name, _) in list_strata_os_processes() {
                push_log(&self.local_logs, format!("[{ts}] Cleaning up {name} (PID {spid})..."), 1000);
                kill_tree(spid);
            }
            return;
        }

        // Strict process isolation: NEVER blindly kill an arbitrary listener on a shared port (e.g. Basalt).
        // Only terminate verified attached Strata trees or strata*.exe OS processes.
        let attached = self.attached_pid.swap(0, Ordering::SeqCst);
        let mut killed = false;
        if attached != 0 {
            push_log(&self.local_logs, format!("[{ts}] Stopping attached Strata tree (PID {attached})..."), 1000);
            kill_tree(attached);
            killed = true;
        }
        for (spid, name, _) in list_strata_os_processes() {
            if spid != attached {
                push_log(&self.local_logs, format!("[{ts}] Terminating orphaned {name} (PID {spid})..."), 1000);
                kill_tree(spid);
                killed = true;
            }
        }
        if !killed {
            push_log(&self.local_logs, format!("[{ts}] No running Strata process found (non-Strata servers left untouched)."), 1000);
        }
    }

    pub fn refresh_git_and_toolchain(&self, root: PathBuf, do_fetch: bool) {
        let info_arc = self.git_info.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        thread::spawn(move || {
            if do_fetch {
                *status.lock().unwrap() = "Fetching origin...".into();
                let _ = run_cmd_capture(&root, "git", &["-c", "http.sslBackend=openssl", "fetch", "origin"]);
            }
            let mut gi = GitInfo::default();
            gi.is_repo = root.join(".git").exists();
            gi.has_engine_cmake = root.join("engine").join("CMakeLists.txt").exists();
            if gi.is_repo {
                gi.remote_url = run_cmd_capture(&root, "git", &["remote", "get-url", "origin"])
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                gi.branch = run_cmd_capture(&root, "git", &["rev-parse", "--abbrev-ref", "HEAD"])
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                gi.commit = run_cmd_capture(&root, "git", &["rev-parse", "--short", "HEAD"])
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                gi.subject = run_cmd_capture(&root, "git", &["log", "-1", "--pretty=%s"])
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if let Some(cnt) = run_cmd_capture(&root, "git", &["rev-list", "--count", "HEAD..@{u}"]) {
                    gi.behind = cnt.trim().parse::<usize>().ok();
                }
            }
            gi.cuda13_path = detect_cuda13_root().map(|p| p.display().to_string());
            gi.vs2022_vcvars = detect_vcvars64().map(|p| p.display().to_string());
            gi.ninja_path = detect_ninja().map(|p| p.display().to_string());

            if do_fetch {
                let ts = Local::now().format("%H:%M:%S");
                push_log(
                    &logs,
                    format!(
                        "[{ts}] Git fetch: {} @ {} (behind: {})",
                        gi.branch,
                        gi.commit,
                        gi.behind.map(|n| n.to_string()).unwrap_or_else(|| "?".into())
                    ),
                    1500,
                );
                *status.lock().unwrap() = "Ready".into();
            }
            *info_arc.lock().unwrap() = gi;
        });
    }

    pub fn set_remote_url(&self, root: PathBuf, new_url: String) {
        let info_arc = self.git_info.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        thread::spawn(move || {
            let trimmed = new_url.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            let ts = Local::now().format("%H:%M:%S");
            let ok = run_cmd_capture(&root, "git", &["remote", "set-url", "origin", &trimmed]).is_some()
                || run_cmd_capture(&root, "git", &["remote", "add", "origin", &trimmed]).is_some();
            if ok {
                let _ = run_cmd_capture(&root, "git", &["config", "http.sslBackend", "openssl"]);
                let _ = run_cmd_capture(&root, "git", &["-c", "http.sslBackend=openssl", "fetch", "origin"]);
                push_log(&logs, format!("[{ts}] Switched origin -> {trimmed}"), 1500);
                let mut gi = info_arc.lock().unwrap().clone();
                gi.remote_url = trimmed;
                *info_arc.lock().unwrap() = gi;
                *status.lock().unwrap() = "Origin updated".into();
            } else {
                *status.lock().unwrap() = "Failed to switch origin".into();
            }
        });
    }

    pub fn clone_only(&self, root: PathBuf, repo_url: String, branch: String) {
        if self.build_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.build_running.clone();
        let pid_arc = self.build_pid.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        let info_arc = self.git_info.clone();
        thread::spawn(move || {
            let url = repo_url.trim().to_string();
            let br = branch.trim().to_string();
            let ts = Local::now().format("%H:%M:%S");
            if root.join(".git").exists() {
                push_log(&logs, format!("[{ts}] {} is already a git repo.", root.display()), 1500);
                *status.lock().unwrap() = "Already a git repo".into();
                running.store(false, Ordering::SeqCst);
                return;
            }
            *status.lock().unwrap() = format!("Cloning {url}...");
            push_log(&logs, format!("[{ts}] === git clone {url} -> {} ===", root.display()), 1500);
            let parent = root.parent().unwrap_or_else(|| Path::new("."));
            let _ = std::fs::create_dir_all(parent);
            let root_s = root.to_string_lossy().to_string();
            let mut args: Vec<&str> = vec!["-c", "http.sslBackend=openssl", "clone"];
            if !br.is_empty() {
                args.push("--branch");
                args.push(&br);
            }
            args.push(&url);
            args.push(&root_s);

            match spawn_and_stream(parent, "git", &args, &pid_arc, &logs) {
                Ok(0) => {
                    let _ = run_cmd_capture(&root, "git", &["config", "http.sslBackend", "openssl"]);
                    push_log(&logs, format!("[{ts}] === Clone succeeded ==="), 1500);
                    *status.lock().unwrap() = "Clone complete".into();
                    let mut gi = info_arc.lock().unwrap().clone();
                    gi.is_repo = true;
                    gi.remote_url = url;
                    gi.has_engine_cmake = root.join("engine").join("CMakeLists.txt").exists();
                    *info_arc.lock().unwrap() = gi;
                }
                Ok(c) => *status.lock().unwrap() = format!("Clone failed (exit {c})"),
                Err(e) => *status.lock().unwrap() = format!("Clone error: {e}"),
            }
            pid_arc.store(0, Ordering::SeqCst);
            running.store(false, Ordering::SeqCst);
        });
    }

    pub fn git_pull(&self, root: PathBuf) {
        if self.build_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.build_running.clone();
        let pid_arc = self.build_pid.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        thread::spawn(move || {
            let ts = Local::now().format("%H:%M:%S");
            *status.lock().unwrap() = "Running git pull...".into();
            push_log(&logs, format!("[{ts}] === git pull --ff-only ==="), 1500);
            let res = spawn_and_stream(&root, "git", &["-c", "http.sslBackend=openssl", "pull", "--ff-only"], &pid_arc, &logs);
            *status.lock().unwrap() = match res {
                Ok(0) => "Git pull succeeded".into(),
                Ok(c) => format!("Git pull exited {c}"),
                Err(e) => format!("Git pull failed: {e}"),
            };
            pid_arc.store(0, Ordering::SeqCst);
            running.store(false, Ordering::SeqCst);
        });
    }

    /// Runs Strata's built-in `START-HERE.bat --update` (pulls repo + updates prebuilt engine components).
    pub fn run_strata_updater(&self, root: PathBuf) {
        if self.build_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.build_running.clone();
        let pid_arc = self.build_pid.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        thread::spawn(move || {
            let ts = Local::now().format("%H:%M:%S");
            *status.lock().unwrap() = "Running Strata updater...".into();
            push_log(&logs, format!("[{ts}] === START-HERE.bat --update ==="), 1500);
            let res = spawn_and_stream(&root, "cmd", &["/C", "START-HERE.bat --update"], &pid_arc, &logs);
            *status.lock().unwrap() = match res {
                Ok(0) => "Strata update complete".into(),
                Ok(c) => format!("Strata update exited {c}"),
                Err(e) => format!("Updater error: {e}"),
            };
            pid_arc.store(0, Ordering::SeqCst);
            running.store(false, Ordering::SeqCst);
        });
    }

    /// Builds Strata's C++/CUDA engine from source under `<root>/engine`.
    pub fn build_engine_from_source(&self, root: PathBuf, do_pull: bool) {
        if self.build_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.build_running.clone();
        let pid_arc = self.build_pid.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        thread::spawn(move || {
            let ts = Local::now().format("%H:%M:%S");
            if do_pull && root.join(".git").exists() {
                *status.lock().unwrap() = "Pulling latest source...".into();
                push_log(&logs, format!("[{ts}] === git pull --ff-only ==="), 1500);
                if !matches!(
                    spawn_and_stream(&root, "git", &["-c", "http.sslBackend=openssl", "pull", "--ff-only"], &pid_arc, &logs),
                    Ok(0)
                ) {
                    *status.lock().unwrap() = "git pull failed".into();
                    pid_arc.store(0, Ordering::SeqCst);
                    running.store(false, Ordering::SeqCst);
                    return;
                }
            }

            let engine_dir = root.join("engine");
            if !engine_dir.join("CMakeLists.txt").exists() {
                push_log(&logs, format!("ERROR: {}\\CMakeLists.txt not found.", engine_dir.display()), 1500);
                *status.lock().unwrap() = "engine/CMakeLists.txt not found".into();
                running.store(false, Ordering::SeqCst);
                return;
            }
            let Some(cuda13) = detect_cuda13_root() else {
                push_log(&logs, "ERROR: CUDA 13.x nvcc.exe not found under C:\\Program Files\\NVIDIA GPU Computing Toolkit\\CUDA\\v13.*".into(), 1500);
                *status.lock().unwrap() = "Missing CUDA 13.x nvcc.exe".into();
                running.store(false, Ordering::SeqCst);
                return;
            };
            let Some(vcvars) = detect_vcvars64() else {
                push_log(&logs, "ERROR: Visual Studio 2022 vcvars64.bat not found.".into(), 1500);
                *status.lock().unwrap() = "Missing VS 2022 Build Tools".into();
                running.store(false, Ordering::SeqCst);
                return;
            };
            let ninja_dir = detect_ninja().and_then(|p| p.parent().map(|d| d.to_path_buf()));
            let path_prepend = match ninja_dir {
                Some(nd) => format!("set \"PATH={};{}\\bin;%PATH%\"", nd.display(), cuda13.display()),
                None => format!("set \"PATH={}\\bin;%PATH%\"", cuda13.display()),
            };

            *status.lock().unwrap() = "Building Strata engine from source...".into();
            push_log(&logs, format!("=== Building {} with CUDA {} ===", engine_dir.display(), cuda13.display()), 1500);
            let cmd_line = format!(
                "call \"{}\" >nul && {} && set \"CUDA_PATH={}\" && cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release -DCUDAToolkit_ROOT=\"{}\" -DCMAKE_CUDA_COMPILER=\"{}\\bin\\nvcc.exe\" && cmake --build build",
                vcvars.display(),
                path_prepend,
                cuda13.display(),
                cuda13.display(),
                cuda13.display()
            );
            let res = spawn_and_stream(&engine_dir, "cmd", &["/C", &cmd_line], &pid_arc, &logs);
            *status.lock().unwrap() = match res {
                Ok(0) => {
                    push_log(&logs, "=== Strata engine build succeeded! ===".into(), 1500);
                    "Build succeeded".into()
                }
                Ok(c) => format!("Build failed (exit {c})"),
                Err(e) => format!("Build error: {e}"),
            };
            pid_arc.store(0, Ordering::SeqCst);
            running.store(false, Ordering::SeqCst);
        });
    }

    pub fn cancel_build(&self) {
        let pid = self.build_pid.swap(0, Ordering::SeqCst);
        if pid != 0 {
            kill_tree(pid);
            push_log(&self.build_logs, "=== Cancelled by user ===".into(), 1500);
            *self.build_status.lock().unwrap() = "Cancelled".into();
            self.build_running.store(false, Ordering::SeqCst);
        }
    }
}

fn run_cmd_capture(cwd: &Path, program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd).args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        None
    }
}

fn spawn_and_stream(
    cwd: &Path,
    program: &str,
    args: &[&str],
    pid_arc: &Arc<AtomicU32>,
    logs: &Arc<Mutex<VecDeque<String>>>,
) -> Result<i32, String> {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    pid_arc.store(child.id(), Ordering::SeqCst);
    if let Some(out) = child.stdout.take() {
        pipe_reader(out, logs.clone(), "", 1500);
    }
    if let Some(err) = child.stderr.take() {
        pipe_reader(err, logs.clone(), "", 1500);
    }
    let st = child.wait().map_err(|e| e.to_string())?;
    Ok(st.code().unwrap_or(-1))
}

pub fn detect_cuda13_root() -> Option<PathBuf> {
    let base = Path::new(r"C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA");
    let entries = std::fs::read_dir(base).ok()?;
    let mut best: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("v13.") {
            let p = entry.path();
            if p.join("bin").join("nvcc.exe").exists() {
                if best.as_ref().map(|b| p > *b).unwrap_or(true) {
                    best = Some(p);
                }
            }
        }
    }
    best
}

pub fn detect_vcvars64() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat",
        r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat",
        r"C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat",
        r"C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat",
    ];
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}

pub fn detect_ninja() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja\ninja.exe",
        r"C:\Program Files\Microsoft Visual Studio\2022\Community\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja\ninja.exe",
        r"C:\Program Files\Microsoft Visual Studio\2022\Professional\Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja\ninja.exe",
    ];
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}
