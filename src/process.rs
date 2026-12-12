use chrono::Local;
use std::collections::{HashMap, VecDeque};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BuildTarget {
    #[default]
    Q4Lite,
    MainStrata,
    Both,
}

impl BuildTarget {
    pub fn label(&self) -> &'static str {
        match self {
            BuildTarget::Q4Lite => "strata-q4-lite (.strata Qwen4)",
            BuildTarget::MainStrata => "strata (GGUF / Flash-Next)",
            BuildTarget::Both => "Both (strata-q4-lite + strata)",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GitInfo {
    pub is_repo: bool,
    pub remote_url: String,
    pub branch: String,
    pub commit: String,
    pub subject: String,
    pub behind: Option<usize>,
    pub has_engine_cmake: bool,
    pub has_q4lite_cmake: bool,
    pub cuda13_path: Option<String>,
    pub vs2022_vcvars: Option<String>,
    pub ninja_path: Option<String>,
    pub cuda_archs: Vec<u32>,
    pub built_q4lite_exe: Option<String>,
    pub built_strata_exe: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ExternalStrataInfo {
    pub pid: u32,
    pub name: String,
    pub mem_kib: u64,
    pub is_port_listener: bool,
    pub is_managed: bool,
    pub is_attached_tree: bool,
}

impl ExternalStrataInfo {
    pub fn is_orphan(&self) -> bool {
        !self.is_managed && !self.is_attached_tree
    }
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
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let br = BufReader::new(reader);
        for line in br.lines().map_while(Result::ok) {
            let ts = Local::now().format("%H:%M:%S");
            push_log(&buf, format!("[{ts}]{prefix} {line}"), cap);
        }
    })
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

#[cfg(windows)]
#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[cfg(windows)]
#[repr(C)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[cfg(windows)]
extern "system" {
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
    fn Process32FirstW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> isize;
    fn CloseHandle(h_object: isize) -> i32;
    fn K32GetProcessMemoryInfo(h_process: isize, ppsmem_counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
}

#[cfg(windows)]
fn process_mem_kib(pid: u32) -> u64 {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h == 0 {
            return 0;
        }
        let mut pmc: ProcessMemoryCounters = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        let ok = K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb);
        CloseHandle(h);
        if ok != 0 {
            (pmc.working_set_size / 1024) as u64
        } else {
            0
        }
    }
}

/// Instant (<0.5ms) native Windows process snapshot: returns `(pid -> parent_pid, all_entries)`.
pub fn snapshot_os_processes() -> (HashMap<u32, u32>, Vec<(u32, u32, String)>) {
    let mut parents = HashMap::new();
    let mut entries = Vec::new();
    #[cfg(windows)]
    {
        const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
        const INVALID_HANDLE_VALUE: isize = -1;
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE || snap == 0 {
                return (parents, entries);
            }
            let mut pe: ProcessEntry32W = std::mem::zeroed();
            pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            if Process32FirstW(snap, &mut pe) != 0 {
                loop {
                    let end = pe.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(pe.sz_exe_file.len());
                    let name = String::from_utf16_lossy(&pe.sz_exe_file[..end]);
                    parents.insert(pe.th32_process_id, pe.th32_parent_process_id);
                    entries.push((pe.th32_process_id, pe.th32_parent_process_id, name));
                    if Process32NextW(snap, &mut pe) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
    }
    (parents, entries)
}

pub fn is_descendant_of(pid: u32, root_pid: u32, parents: &HashMap<u32, u32>) -> bool {
    if root_pid == 0 || pid == 0 {
        return false;
    }
    let mut cur = pid;
    for _ in 0..16 {
        if cur == root_pid {
            return true;
        }
        match parents.get(&cur) {
            Some(&pp) if pp != 0 && pp != cur => cur = pp,
            _ => break,
        }
    }
    false
}

/// Discovers any running `strata*.exe` engine processes on Windows via native Toolhelp32 snapshot.
pub fn list_strata_os_processes() -> Vec<(u32, String, u64)> {
    let (_parents, entries) = snapshot_os_processes();
    let my_pid = std::process::id();
    let mut res = Vec::new();
    for (pid, _ppid, img) in entries {
        let lower = img.to_ascii_lowercase();
        if lower.starts_with("strata") && !lower.contains("strata-ui") && pid != my_pid {
            #[cfg(windows)]
            let mem_kib = process_mem_kib(pid);
            #[cfg(not(windows))]
            let mem_kib = 0;
            res.push((pid, img, mem_kib));
        }
    }
    res
}

impl ProcessManager {
    /// Background scanner that detects running/orphaned Strata instances and auto-attaches on launch.
    /// Uses Windows process-tree ancestry so child engines (`strata-q4-lite.exe` spawned by `server.py`)
    /// are recognized as part of the managed/attached tree and NEVER flagged or killed as orphans.
    /// `service_verified` MUST be true (`"service": "strata"`) before a port listener is ever tracked.
    pub fn spawn_instance_scanner(&self, port_shared: Arc<Mutex<u16>>, service_verified: Arc<AtomicBool>) {
        let managed_pid = self.managed_pid.clone();
        let attached_pid = self.attached_pid.clone();
        let detected = self.detected_instances.clone();
        let logs = self.local_logs.clone();

        thread::spawn(move || {
            let mut announced_attach: u32 = 0;
            loop {
                let port = *port_shared.lock().unwrap();
                let is_verified_strata = service_verified.load(Ordering::SeqCst);
                let port_pid = if is_verified_strata {
                    find_pid_on_port(port)
                } else {
                    None
                };
                let cur_managed = managed_pid.load(Ordering::SeqCst);
                let (parents, all_procs) = snapshot_os_processes();
                let my_pid = std::process::id();

                let mut instances: Vec<ExternalStrataInfo> = Vec::new();
                for (pid, _ppid, img) in &all_procs {
                    let lower = img.to_ascii_lowercase();
                    if lower.starts_with("strata") && !lower.contains("strata-ui") && *pid != my_pid {
                        #[cfg(windows)]
                        let mem_kib = process_mem_kib(*pid);
                        #[cfg(not(windows))]
                        let mem_kib = 0;
                        instances.push(ExternalStrataInfo {
                            pid: *pid,
                            name: img.clone(),
                            mem_kib,
                            is_port_listener: port_pid == Some(*pid),
                            is_managed: is_descendant_of(*pid, cur_managed, &parents),
                            is_attached_tree: false,
                        });
                    }
                }

                // Include our managed python server.py root if alive
                if cur_managed != 0 && parents.contains_key(&cur_managed) && !instances.iter().any(|i| i.pid == cur_managed) {
                    #[cfg(windows)]
                    let mem_kib = process_mem_kib(cur_managed);
                    #[cfg(not(windows))]
                    let mem_kib = 0;
                    instances.push(ExternalStrataInfo {
                        pid: cur_managed,
                        name: format!("strata server.py (:{port})"),
                        mem_kib,
                        is_port_listener: port_pid == Some(cur_managed),
                        is_managed: true,
                        is_attached_tree: false,
                    });
                }

                // Include externally-started verified Strata server.py listener
                if let Some(pp) = port_pid {
                    if !instances.iter().any(|i| i.pid == pp) {
                        #[cfg(windows)]
                        let mem_kib = process_mem_kib(pp);
                        #[cfg(not(windows))]
                        let mem_kib = 0;
                        instances.push(ExternalStrataInfo {
                            pid: pp,
                            name: format!("strata server.py (:{port})"),
                            mem_kib,
                            is_port_listener: true,
                            is_managed: is_descendant_of(pp, cur_managed, &parents),
                            is_attached_tree: false,
                        });
                    }
                }

                if cur_managed == 0 {
                    let prev = attached_pid.load(Ordering::SeqCst);
                    let still_alive = prev != 0 && instances.iter().any(|i| i.pid == prev);
                    let active_attach = if still_alive {
                        prev
                    } else {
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
                        candidate
                    };

                    // Walk up to the top-most Strata-related ancestor of `active_attach` so its entire tree is grouped
                    let mut attach_root = active_attach;
                    while let Some(&pp) = parents.get(&attach_root) {
                        if pp != 0 && pp != attach_root && instances.iter().any(|i| i.pid == pp) {
                            attach_root = pp;
                        } else {
                            break;
                        }
                    }
                    if attach_root != 0 {
                        for inst in &mut instances {
                            if is_descendant_of(inst.pid, attach_root, &parents) {
                                inst.is_attached_tree = true;
                            }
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
        let pids: Vec<u32> = self
            .detected_instances
            .lock()
            .unwrap()
            .iter()
            .filter(|i| i.is_orphan())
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
        if do_fetch && self.build_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let info_arc = self.git_info.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        let running = self.build_running.clone();
        let pid_arc = self.build_pid.clone();
        thread::spawn(move || {
            if do_fetch {
                *status.lock().unwrap() = "Fetching origin...".into();
                let ts = Local::now().format("%H:%M:%S");
                push_log(&logs, format!("[{ts}] === git fetch origin ==="), 1500);
                let _ = spawn_and_stream(
                    &root,
                    "git",
                    &["-c", "http.sslBackend=openssl", "fetch", "origin"],
                    &pid_arc,
                    &logs,
                );
                pid_arc.store(0, Ordering::SeqCst);
            }
            let gi = collect_git_info(&root);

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
                running.store(false, Ordering::SeqCst);
            }
            *info_arc.lock().unwrap() = gi;
        });
    }

    pub fn set_remote_url(&self, root: PathBuf, new_url: String) {
        if self.build_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.build_running.clone();
        let pid_arc = self.build_pid.clone();
        let info_arc = self.git_info.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        thread::spawn(move || {
            let trimmed = new_url.trim().to_string();
            if trimmed.is_empty() {
                running.store(false, Ordering::SeqCst);
                return;
            }
            *status.lock().unwrap() = "Updating git origin...".into();
            let ts = Local::now().format("%H:%M:%S");
            let ok = run_cmd_capture(&root, "git", &["remote", "set-url", "origin", &trimmed]).is_some()
                || run_cmd_capture(&root, "git", &["remote", "add", "origin", &trimmed]).is_some();
            if ok {
                let _ = run_cmd_capture(&root, "git", &["config", "http.sslBackend", "openssl"]);
                push_log(&logs, format!("[{ts}] === Switched origin -> {trimmed}; fetching... ==="), 1500);
                let _ = spawn_and_stream(
                    &root,
                    "git",
                    &["-c", "http.sslBackend=openssl", "fetch", "origin"],
                    &pid_arc,
                    &logs,
                );
                let mut gi = info_arc.lock().unwrap().clone();
                gi.remote_url = trimmed;
                if let Some(cnt) = run_cmd_capture(&root, "git", &["rev-list", "--count", "HEAD..@{u}"]) {
                    gi.behind = cnt.trim().parse::<usize>().ok();
                }
                *info_arc.lock().unwrap() = gi;
                *status.lock().unwrap() = "Origin updated".into();
            } else {
                *status.lock().unwrap() = "Failed to switch origin".into();
            }
            pid_arc.store(0, Ordering::SeqCst);
            running.store(false, Ordering::SeqCst);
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
            let res = spawn_and_stream(&root, "cmd", &["/D", "/C", "call", "START-HERE.bat", "--update"], &pid_arc, &logs);
            *status.lock().unwrap() = match res {
                Ok(0) => "Strata update complete".into(),
                Ok(c) => format!("Strata update exited {c}"),
                Err(e) => format!("Updater error: {e}"),
            };
            pid_arc.store(0, Ordering::SeqCst);
            running.store(false, Ordering::SeqCst);
        });
    }

    /// Builds Strata's C++/CUDA engine(s) from source under `<root>/engine`.
    pub fn build_engine_from_source(&self, root: PathBuf, target: BuildTarget, do_pull: bool) {
        if self.build_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.build_running.clone();
        let pid_arc = self.build_pid.clone();
        let logs = self.build_logs.clone();
        let status = self.build_status.clone();
        let info_arc = self.git_info.clone();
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
            let engine_cmake = engine_dir.join("CMakeLists.txt");
            if !engine_cmake.exists() {
                push_log(&logs, format!("ERROR: {}\\CMakeLists.txt not found.", engine_dir.display()), 1500);
                *status.lock().unwrap() = "engine/CMakeLists.txt not found".into();
                running.store(false, Ordering::SeqCst);
                return;
            }
            let q4lite_src = engine_dir.join("src").join("q4lite");
            if matches!(target, BuildTarget::Q4Lite | BuildTarget::Both) && !q4lite_src.join("CMakeLists.txt").exists() {
                push_log(&logs, format!("ERROR: {}\\CMakeLists.txt not found.", q4lite_src.display()), 1500);
                *status.lock().unwrap() = "engine/src/q4lite/CMakeLists.txt not found".into();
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
            let ninja_exe = detect_ninja();
            let ninja_dir = ninja_exe.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
            let cmake_dir = ninja_dir
                .as_ref()
                .and_then(|nd| nd.parent())
                .map(|p| p.join("CMake").join("bin"))
                .filter(|p| p.join("cmake.exe").exists());

            let mut extra_paths: Vec<String> = Vec::new();
            if let Some(cd) = &cmake_dir {
                extra_paths.push(cd.display().to_string());
            }
            if let Some(nd) = &ninja_dir {
                extra_paths.push(nd.display().to_string());
            }
            for lib_dir in cuda_runtime_lib_dirs(&cuda13) {
                extra_paths.push(lib_dir);
            }

            let archs = detect_cuda_archs();
            let archs_str = archs.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(";");
            let jobs = recommended_build_jobs();
            let cuda_posix = to_cmake_path(&cuda13);
            let nvcc_posix = format!("{cuda_posix}/bin/nvcc.exe");
            let engine_posix = to_cmake_path(&engine_dir);
            let ninja_def = ninja_exe
                .as_ref()
                .map(|n| format!(" -DCMAKE_MAKE_PROGRAM=\"{}\"", to_cmake_path(n)))
                .unwrap_or_default();

            let build_q4 = matches!(target, BuildTarget::Q4Lite | BuildTarget::Both);
            let build_main = matches!(target, BuildTarget::MainStrata | BuildTarget::Both);

            if build_q4 {
                clean_stale_cmake_cache(&engine_dir.join("build-q4lite"), false, &logs);
            }
            if build_main {
                clean_stale_cmake_cache(&engine_dir.join("build"), true, &logs);
            }

            *status.lock().unwrap() = format!("Building {} (sm_{}, -j {jobs})...", target.label(), archs_str);
            push_log(
                &logs,
                format!(
                    "=== Building {} | CUDA {} | GPU sm_{} | Jobs {jobs} ===",
                    target.label(),
                    cuda13.display(),
                    archs_str
                ),
                1500,
            );

            let mut script = format!(
                "@echo off\r\n\
                 setlocal\r\n\
                 call \"{}\" >nul\r\n\
                 if errorlevel 1 exit /b 1\r\n\
                 set \"PATH={};%PATH%\"\r\n\
                 set \"CUDA_PATH={}\"\r\n",
                vcvars.display(),
                extra_paths.join(";"),
                cuda13.display(),
            );

            if build_q4 {
                let q4_src_posix = format!("{engine_posix}/src/q4lite");
                let q4_bld_posix = format!("{engine_posix}/build-q4lite");
                let q4_exe_win = engine_dir.join("build-q4lite").join("strata-q4-lite.exe");
                script.push_str(&format!(
                    "echo === [strata-q4-lite] Configuring CMake (CUDA archs: {archs_str}) ===\r\n\
                     cmake -G Ninja -S \"{q4_src_posix}\" -B \"{q4_bld_posix}\" -DCMAKE_BUILD_TYPE=Release \
                     -DQ4LITE_CUDA_ARCH=\"{archs_str}\" -DQ4LITE_VENDORED_ZSTD=ON -DQ4LITE_BW_Q4=ON \
                     -DCUDAToolkit_ROOT=\"{cuda_posix}\" -DCMAKE_CUDA_COMPILER=\"{nvcc_posix}\"{ninja_def}\r\n\
                     if errorlevel 1 exit /b 1\r\n\
                     echo === [strata-q4-lite] Compiling strata-q4-lite.exe (-j {jobs}) ===\r\n\
                     cmake --build \"{q4_bld_posix}\" --target strata-q4-lite -j {jobs}\r\n\
                     if errorlevel 1 (\r\n\
                       echo === [strata-q4-lite] Retrying interrupted CUDA compile once ===\r\n\
                       cmake --build \"{q4_bld_posix}\" --target strata-q4-lite -j {jobs}\r\n\
                       if errorlevel 1 exit /b 1\r\n\
                     )\r\n\
                     \"{}\" --version\r\n\
                     if errorlevel 1 exit /b 1\r\n",
                    q4_exe_win.display(),
                ));
            }

            if build_main {
                let main_bld_posix = format!("{engine_posix}/build");
                let main_exe_win = engine_dir.join("build").join("strata.exe");
                script.push_str(&format!(
                    "echo === [strata] Configuring CMake (CUDA archs: {archs_str}) ===\r\n\
                     cmake -G Ninja -S \"{engine_posix}\" -B \"{main_bld_posix}\" -DCMAKE_BUILD_TYPE=Release \
                     -DGGML_CCACHE=OFF -DSTRATA_ENABLE_CUDA=ON -DSTRATA_BUILD_TESTS=OFF \
                     -DSTRATA_Q6K_EXPERTS=ON -DSTRATA_NATIVE_EXPERTS=ON \
                     -DCMAKE_CUDA_ARCHITECTURES=\"{archs_str}\" \
                     -DCUDAToolkit_ROOT=\"{cuda_posix}\" -DCMAKE_CUDA_COMPILER=\"{nvcc_posix}\"{ninja_def}\r\n\
                     if errorlevel 1 exit /b 1\r\n\
                     echo === [strata] Compiling strata.exe (-j {jobs}) ===\r\n\
                     cmake --build \"{main_bld_posix}\" --target strata -j {jobs}\r\n\
                     if errorlevel 1 (\r\n\
                       echo === [strata] Retrying interrupted CUDA compile once ===\r\n\
                       cmake --build \"{main_bld_posix}\" --target strata -j {jobs}\r\n\
                       if errorlevel 1 exit /b 1\r\n\
                     )\r\n\
                     \"{}\" --version\r\n\
                     if errorlevel 1 exit /b 1\r\n",
                    main_exe_win.display(),
                ));
            }

            script.push_str("exit /b 0\r\n");

            let bat_path = std::env::temp_dir().join(format!("strata-ui-build-{}.bat", std::process::id()));
            if let Err(e) = std::fs::write(&bat_path, script.as_bytes()) {
                push_log(&logs, format!("ERROR: Failed to write temp build script: {e}"), 1500);
                *status.lock().unwrap() = format!("Temp script error: {e}");
                pid_arc.store(0, Ordering::SeqCst);
                running.store(false, Ordering::SeqCst);
                return;
            }
            let bat_str = bat_path.to_string_lossy().to_string();
            let res = spawn_and_stream(&engine_dir, "cmd", &["/D", "/C", "call", &bat_str], &pid_arc, &logs);
            let _ = std::fs::remove_file(&bat_path);

            let ver = extract_project_version(&engine_cmake);
            *status.lock().unwrap() = match res {
                Ok(0) => {
                    if build_q4 {
                        write_local_build_stamp(&engine_dir.join("build-q4lite"), &ver, &archs, &cuda13);
                    }
                    if build_main {
                        write_local_build_stamp(&engine_dir.join("build"), &ver, &archs, &cuda13);
                    }
                    push_log(&logs, format!("=== {} build succeeded! ===", target.label()), 1500);
                    "Build succeeded".into()
                }
                Ok(c) => {
                    surface_failure_summary(&logs);
                    format!("Build failed (exit {c})")
                }
                Err(e) => {
                    surface_failure_summary(&logs);
                    format!("Build error: {e}")
                }
            };
            *info_arc.lock().unwrap() = collect_git_info(&root);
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
    let out_handle = child.stdout.take().map(|out| pipe_reader(out, logs.clone(), "", 1500));
    let err_handle = child.stderr.take().map(|err| pipe_reader(err, logs.clone(), "", 1500));
    let st = child.wait().map_err(|e| e.to_string())?;
    if let Some(h) = out_handle {
        let _ = h.join();
    }
    if let Some(h) = err_handle {
        let _ = h.join();
    }
    Ok(st.code().unwrap_or(-1))
}

pub fn to_cmake_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// Returns CUDA runtime library directories (`bin\x64` on CUDA 13 Windows + `bin`) needed by dynamically linked local builds.
pub fn cuda_runtime_lib_dirs(cuda_root: &Path) -> Vec<String> {
    let mut dirs = Vec::new();
    let bin_x64 = cuda_root.join("bin").join("x64");
    if bin_x64.is_dir() {
        dirs.push(bin_x64.display().to_string());
    }
    let bin = cuda_root.join("bin");
    if bin.is_dir() {
        dirs.push(bin.display().to_string());
    }
    dirs
}

pub fn parse_compute_caps(output: &str) -> Vec<u32> {
    let mut archs: Vec<u32> = output
        .lines()
        .filter_map(|line| {
            let trimmed = line.split(',').next()?.trim();
            let val: f64 = trimmed.parse().ok()?;
            let sm = (val * 10.0).round() as u32;
            (sm >= 75).then_some(sm)
        })
        .collect();
    archs.sort_unstable();
    archs.dedup();
    archs
}

pub fn detect_cuda_archs() -> Vec<u32> {
    if let Some(out) = run_cmd_capture(Path::new("."), "nvidia-smi", &["--query-gpu=compute_cap", "--format=csv,noheader"]) {
        let parsed = parse_compute_caps(&out);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    vec![86, 89, 120]
}

pub fn should_reset_cmake_cache(cache_txt: &str, require_cuda_enabled: bool) -> bool {
    if require_cuda_enabled
        && (cache_txt.contains("STRATA_ENABLE_CUDA:BOOL=OFF") || cache_txt.contains("STRATA_BUILD_TESTS:BOOL=ON"))
    {
        return true;
    }
    for line in cache_txt.lines() {
        if (line.starts_with("CUDAToolkit_ROOT:") || line.starts_with("CMAKE_CUDA_COMPILER:")) && line.contains('\\') {
            return true;
        }
    }
    false
}

fn clean_stale_cmake_cache(build_dir: &Path, require_cuda_enabled: bool, logs: &Arc<Mutex<VecDeque<String>>>) {
    let cache_path = build_dir.join("CMakeCache.txt");
    if let Ok(txt) = std::fs::read_to_string(&cache_path) {
        if should_reset_cmake_cache(&txt, require_cuda_enabled) {
            push_log(
                logs,
                format!("Resetting stale CMake cache in {} for clean CUDA configure...", build_dir.display()),
                1500,
            );
            let _ = std::fs::remove_file(&cache_path);
            let _ = std::fs::remove_dir_all(build_dir.join("CMakeFiles"));
        }
    }
}

fn recommended_build_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(2, 8))
        .unwrap_or(6)
}

fn extract_project_version(engine_cmake: &Path) -> String {
    if let Ok(txt) = std::fs::read_to_string(engine_cmake) {
        for line in txt.lines() {
            if let Some(idx) = line.find("project(strata VERSION ") {
                let rest = &line[idx + "project(strata VERSION ".len()..];
                let ver: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
                if !ver.is_empty() {
                    return ver;
                }
            }
        }
    }
    "0.1.78".to_string()
}

fn write_local_build_stamp(build_dir: &Path, version: &str, archs: &[u32], cuda_root: &Path) {
    let cuda_ver = cuda_root
        .file_name()
        .map(|s| s.to_string_lossy().trim_start_matches('v').to_string())
        .unwrap_or_else(|| "13".to_string());
    let stamp = serde_json::json!({
        "source": "local",
        "backend": "cuda",
        "version": version,
        "archs": archs,
        "cuda": cuda_ver,
        "cuda_dirs": cuda_runtime_lib_dirs(cuda_root),
    });
    if let Ok(pretty) = serde_json::to_string_pretty(&stamp) {
        let _ = std::fs::write(build_dir.join("BUILD.json"), pretty + "\n");
    }
}

fn surface_failure_summary(logs: &Arc<Mutex<VecDeque<String>>>) {
    let matched: Vec<String> = {
        let g = logs.lock().unwrap();
        g.iter()
            .filter(|l| {
                l.contains("FAILED:")
                    || l.contains("error C")
                    || l.contains("fatal error")
                    || l.contains("nvcc fatal")
                    || l.contains("CMake Error")
                    || l.contains("LNK11")
                    || l.contains("LNK20")
            })
            .take(12)
            .cloned()
            .collect()
    };
    if !matched.is_empty() {
        push_log(logs, "=== Root compiler / CMake error summary ===".into(), 1500);
        for m in matched {
            push_log(logs, format!("ERROR: {m}"), 1500);
        }
    }
}

fn collect_git_info(root: &Path) -> GitInfo {
    let mut gi = GitInfo::default();
    gi.is_repo = root.join(".git").exists();
    gi.has_engine_cmake = root.join("engine").join("CMakeLists.txt").exists();
    gi.has_q4lite_cmake = root.join("engine").join("src").join("q4lite").join("CMakeLists.txt").exists();
    if gi.is_repo {
        gi.remote_url = run_cmd_capture(root, "git", &["remote", "get-url", "origin"])
            .unwrap_or_default()
            .trim()
            .to_string();
        gi.branch = run_cmd_capture(root, "git", &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_string();
        gi.commit = run_cmd_capture(root, "git", &["rev-parse", "--short", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_string();
        gi.subject = run_cmd_capture(root, "git", &["log", "-1", "--pretty=%s"])
            .unwrap_or_default()
            .trim()
            .to_string();
        if let Some(cnt) = run_cmd_capture(root, "git", &["rev-list", "--count", "HEAD..@{u}"]) {
            gi.behind = cnt.trim().parse::<usize>().ok();
        }
    }
    gi.cuda13_path = detect_cuda13_root().map(|p| p.display().to_string());
    gi.vs2022_vcvars = detect_vcvars64().map(|p| p.display().to_string());
    gi.ninja_path = detect_ninja().map(|p| p.display().to_string());
    gi.cuda_archs = detect_cuda_archs();

    let q4_exe = root.join("engine").join("build-q4lite").join("strata-q4-lite.exe");
    if q4_exe.is_file() {
        gi.built_q4lite_exe = Some(q4_exe.display().to_string());
    }
    let main_exe = root.join("engine").join("build").join("strata.exe");
    if main_exe.is_file() {
        gi.built_strata_exe = Some(main_exe.display().to_string());
    }
    gi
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_tree_descendant_prevents_false_orphans() {
        // server.py (1000) -> strata-q4-lite.exe (2000); stray orphan strata-q4-lite.exe (9999)
        let mut parents = HashMap::new();
        parents.insert(1000, 500);
        parents.insert(2000, 1000);
        parents.insert(9999, 123);

        assert!(is_descendant_of(1000, 1000, &parents));
        assert!(is_descendant_of(2000, 1000, &parents));
        assert!(!is_descendant_of(9999, 1000, &parents));
        assert!(!is_descendant_of(2000, 0, &parents));
    }

    #[test]
    fn cmake_cache_and_compute_cap_helpers() {
        assert_eq!(parse_compute_caps("12.0\n8.6\n12.0\n6.1\n"), vec![86, 120]);
        assert!(should_reset_cmake_cache("STRATA_ENABLE_CUDA:BOOL=OFF\n", true));
        assert!(should_reset_cmake_cache("STRATA_ENABLE_CUDA:BOOL=ON\nSTRATA_BUILD_TESTS:BOOL=ON\n", true));
        assert!(should_reset_cmake_cache(
            "STRATA_ENABLE_CUDA:BOOL=ON\nSTRATA_BUILD_TESTS:BOOL=OFF\nCUDAToolkit_ROOT:PATH=C:\\Program Files\\CUDA\n",
            true
        ));
        assert!(!should_reset_cmake_cache(
            "STRATA_ENABLE_CUDA:BOOL=ON\nSTRATA_BUILD_TESTS:BOOL=OFF\nCUDAToolkit_ROOT:PATH=C:/Program Files/CUDA\n",
            true
        ));
        assert_eq!(to_cmake_path(Path::new(r"C:\Strata\engine")), "C:/Strata/engine");
    }
}
