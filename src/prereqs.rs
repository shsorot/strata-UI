#![allow(dead_code)]
use crate::process::{detect_cuda13_root, detect_ninja, detect_vcvars64};
use chrono::Local;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Windows,
    MacOs,
    Linux,
}

impl HostOs {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            HostOs::Windows
        } else if cfg!(target_os = "macos") {
            HostOs::MacOs
        } else {
            HostOs::Linux
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            HostOs::Windows => "Windows",
            HostOs::MacOs => "macOS",
            HostOs::Linux => "Linux",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgManager {
    Winget,
    Brew,
    Apt,
    Dnf,
    Pacman,
    Zypper,
    None,
}

impl PkgManager {
    pub fn label(&self) -> &'static str {
        match self {
            PkgManager::Winget => "winget",
            PkgManager::Brew => "Homebrew (brew)",
            PkgManager::Apt => "apt",
            PkgManager::Dnf => "dnf",
            PkgManager::Pacman => "pacman",
            PkgManager::Zypper => "zypper",
            PkgManager::None => "none detected",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrereqCategory {
    SourceBuild,
    Runtime,
    ModelConversion,
}

impl PrereqCategory {
    pub fn title(&self) -> &'static str {
        match self {
            PrereqCategory::SourceBuild => "SOURCE BUILDING (C++20 / CUDA / METAL)",
            PrereqCategory::Runtime => "RUNTIME & PYTHON ENVIRONMENT",
            PrereqCategory::ModelConversion => "MODEL CONVERSION & QUANTIZATION (TF / PYTORCH / SAFETENSORS <-> GGUF)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrereqId {
    Git,
    CppToolchain,
    CMake,
    Ninja,
    GpuSdk,
    Python,
    StrataVenvRuntime,
    GgufPyTorchStack,
    TensorFlowBridge,
    UvTool,
}

#[derive(Debug, Clone)]
pub struct InstallPlan {
    pub display_cmd: String,
    pub program: String,
    pub args: Vec<String>,
    /// True for system package managers (winget / brew / sudo apt) that benefit from a visible console.
    pub prefers_console: bool,
}

#[derive(Debug, Clone)]
pub struct PrereqItem {
    pub id: PrereqId,
    pub name: String,
    pub category: PrereqCategory,
    pub purpose: String,
    pub required: bool,
    pub installed: bool,
    pub detail: String,
    pub install_plan: Option<InstallPlan>,
}

#[derive(Debug, Clone, Default)]
pub struct PrereqReport {
    pub scanned: bool,
    pub os_label: String,
    pub pkg_manager_label: String,
    pub pkg_manager_version: Option<String>,
    pub pkg_manager_available: bool,
    pub items: Vec<PrereqItem>,
}

impl PrereqReport {
    pub fn missing_required(&self) -> Vec<&PrereqItem> {
        self.items
            .iter()
            .filter(|i| i.required && !i.installed)
            .collect()
    }

    pub fn missing_conversion(&self) -> Vec<&PrereqItem> {
        self.items
            .iter()
            .filter(|i| i.category == PrereqCategory::ModelConversion && !i.installed)
            .collect()
    }

    pub fn total_missing(&self) -> usize {
        self.items.iter().filter(|i| !i.installed).count()
    }
}

pub struct PrereqManager {
    pub scanning: Arc<AtomicBool>,
    pub installing: Arc<AtomicBool>,
    pub report: Arc<Mutex<PrereqReport>>,
    pub install_status: Arc<Mutex<String>>,
    pub install_logs: Arc<Mutex<VecDeque<String>>>,
}

impl Default for PrereqManager {
    fn default() -> Self {
        Self {
            scanning: Arc::new(AtomicBool::new(false)),
            installing: Arc::new(AtomicBool::new(false)),
            report: Arc::new(Mutex::new(PrereqReport::default())),
            install_status: Arc::new(Mutex::new("Idle".into())),
            install_logs: Arc::new(Mutex::new(VecDeque::with_capacity(600))),
        }
    }
}

impl PrereqManager {
    /// Non-blocking startup / on-demand prerequisite scan.
    pub fn scan_async(&self, root: PathBuf) {
        if self.scanning.swap(true, Ordering::SeqCst) {
            return;
        }
        let scanning = self.scanning.clone();
        let report_arc = self.report.clone();
        thread::spawn(move || {
            let rep = scan_prerequisites(&root);
            *report_arc.lock().unwrap() = rep;
            scanning.store(false, Ordering::SeqCst);
        });
    }

    /// Runs a single prerequisite's install plan (in a visible console or streamed to install_logs) and rescans on exit.
    pub fn install_item(&self, root: PathBuf, item: PrereqItem, use_visible_console: bool) {
        let Some(plan) = item.install_plan.clone() else {
            return;
        };
        self.install_plans(root, vec![(item.name, plan)], use_visible_console);
    }

    /// Installs a batch of missing prerequisites sequentially and rescans when finished.
    pub fn install_plans(
        &self,
        root: PathBuf,
        tasks: Vec<(String, InstallPlan)>,
        use_visible_console: bool,
    ) {
        if tasks.is_empty() || self.installing.swap(true, Ordering::SeqCst) {
            return;
        }
        let installing = self.installing.clone();
        let logs = self.install_logs.clone();
        let status = self.install_status.clone();
        let report_arc = self.report.clone();

        thread::spawn(move || {
            let mut failures = Vec::new();
            for (name, plan) in tasks {
                let ts = Local::now().format("%H:%M:%S");
                *status.lock().unwrap() = format!("Installing {name}...");
                push_log(&logs, format!("[{ts}] === Installing {name} ==="));
                push_log(&logs, format!("[{ts}] > {}", plan.display_cmd));

                let res = if use_visible_console {
                    run_plan_visible_console(&root, &plan)
                } else {
                    run_plan_streamed(&root, &plan, &logs)
                };

                let ts2 = Local::now().format("%H:%M:%S");
                match res {
                    Ok(0) => push_log(&logs, format!("[{ts2}] === {name}: installed OK ===")),
                    Ok(c) => {
                        push_log(&logs, format!("[{ts2}] ERROR: {name} exited with code {c}"));
                        failures.push(format!("{name} (exit {c})"));
                    }
                    Err(e) => {
                        push_log(&logs, format!("[{ts2}] ERROR: {name}: {e}"));
                        failures.push(format!("{name}: {e}"));
                    }
                }
            }

            *status.lock().unwrap() = "Rescanning prerequisites...".into();
            let rep = scan_prerequisites(&root);
            *report_arc.lock().unwrap() = rep;

            *status.lock().unwrap() = if failures.is_empty() {
                "Install finished (rescanned)".into()
            } else {
                format!("Finished with errors: {}", failures.join("; "))
            };
            installing.store(false, Ordering::SeqCst);
        });
    }
}

fn push_log(buf: &Arc<Mutex<VecDeque<String>>>, line: String) {
    let mut g = buf.lock().unwrap();
    if g.len() >= 600 {
        g.pop_front();
    }
    g.push_back(line);
}

fn run_plan_visible_console(cwd: &Path, plan: &InstallPlan) -> Result<i32, String> {
    #[cfg(windows)]
    {
        // Write a tiny batch wrapper so the visible console shows the exact command and pauses briefly on failure.
        let bat_path = std::env::temp_dir().join(format!(
            "strata-ui-prereq-{}-{}.bat",
            std::process::id(),
            Local::now().timestamp_millis()
        ));
        let script = format!(
            "@echo off\r\n\
             title Strata-UI Prerequisite Installer\r\n\
             echo === Running: {} ===\r\n\
             {}\r\n\
             set EC=%ERRORLEVEL%\r\n\
             if not \"%EC%\"==\"0\" (\r\n\
               echo.\r\n\
               echo Installer exited with code %EC%. Press any key to close...\r\n\
               pause >nul\r\n\
             )\r\n\
             exit /b %EC%\r\n",
            plan.display_cmd.replace('%', "%%"),
            plan.display_cmd,
        );
        std::fs::write(&bat_path, script.as_bytes()).map_err(|e| e.to_string())?;
        let mut cmd = Command::new("cmd");
        cmd.current_dir(cwd)
            .args(["/D", "/C", "call"])
            .arg(&bat_path)
            .creation_flags(CREATE_NEW_CONSOLE);
        let st = cmd.status().map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&bat_path);
        Ok(st.code().unwrap_or(-1))
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(&plan.program);
        cmd.current_dir(cwd).args(&plan.args);
        let st = cmd.status().map_err(|e| e.to_string())?;
        Ok(st.code().unwrap_or(-1))
    }
}

fn run_plan_streamed(
    cwd: &Path,
    plan: &InstallPlan,
    logs: &Arc<Mutex<VecDeque<String>>>,
) -> Result<i32, String> {
    let mut cmd = Command::new(&plan.program);
    cmd.current_dir(cwd)
        .args(&plan.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let logs_out = logs.clone();
    let h_out = child.stdout.take().map(|out| {
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let ts = Local::now().format("%H:%M:%S");
                push_log(&logs_out, format!("[{ts}] {line}"));
            }
        })
    });
    let logs_err = logs.clone();
    let h_err = child.stderr.take().map(|err| {
        thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let ts = Local::now().format("%H:%M:%S");
                push_log(&logs_err, format!("[{ts}] {line}"));
            }
        })
    });
    let st = child.wait().map_err(|e| e.to_string())?;
    if let Some(h) = h_out {
        let _ = h.join();
    }
    if let Some(h) = h_err {
        let _ = h.join();
    }
    Ok(st.code().unwrap_or(-1))
}

// ================================================================================================
// Cross-platform Package Manager Plan Builder (Windows winget, macOS brew, Linux apt/dnf/pacman/zypper)
// ================================================================================================

fn winget_plan(pkg_id: &str, override_args: Option<&str>) -> InstallPlan {
    let mut args = vec![
        "install".into(),
        "-e".into(),
        "--id".into(),
        pkg_id.into(),
        "--source".into(),
        "winget".into(),
        "--accept-package-agreements".into(),
        "--accept-source-agreements".into(),
    ];
    let mut display = format!(
        "winget install -e --id {pkg_id} --source winget --accept-package-agreements --accept-source-agreements"
    );
    if let Some(ov) = override_args {
        args.push("--override".into());
        args.push(ov.into());
        display.push_str(&format!(" --override \"{ov}\""));
    }
    InstallPlan {
        display_cmd: display,
        program: "winget".into(),
        args,
        prefers_console: true,
    }
}

fn brew_plan(formula: &str) -> InstallPlan {
    InstallPlan {
        display_cmd: format!("brew install {formula}"),
        program: "brew".into(),
        args: vec!["install".into(), formula.into()],
        prefers_console: true,
    }
}

fn linux_pkg_plan(pm: PkgManager, pkgs: &[&str]) -> Option<InstallPlan> {
    let (program, mut args, prefix) = match pm {
        PkgManager::Apt => ("sudo", vec!["apt-get", "install", "-y"], "sudo apt-get install -y"),
        PkgManager::Dnf => ("sudo", vec!["dnf", "install", "-y"], "sudo dnf install -y"),
        PkgManager::Pacman => ("sudo", vec!["pacman", "-S", "--noconfirm", "--needed"], "sudo pacman -S --noconfirm --needed"),
        PkgManager::Zypper => ("sudo", vec!["zypper", "install", "-y"], "sudo zypper install -y"),
        _ => return None,
    };
    args.extend(pkgs.iter().copied());
    Some(InstallPlan {
        display_cmd: format!("{prefix} {}", pkgs.join(" ")),
        program: program.into(),
        args: args.into_iter().map(String::from).collect(),
        prefers_console: true,
    })
}

pub fn system_install_plan(id: PrereqId, os: HostOs, pm: PkgManager) -> Option<InstallPlan> {
    match (id, os, pm) {
        // Git
        (PrereqId::Git, HostOs::Windows, PkgManager::Winget) => Some(winget_plan("Git.Git", None)),
        (PrereqId::Git, HostOs::MacOs, PkgManager::Brew) => Some(brew_plan("git")),
        (PrereqId::Git, HostOs::Linux, pm) => linux_pkg_plan(pm, &["git"]),

        // C++20 Compiler Toolchain
        (PrereqId::CppToolchain, HostOs::Windows, PkgManager::Winget) => Some(winget_plan(
            "Microsoft.VisualStudio.2022.BuildTools",
            Some("--passive --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"),
        )),
        (PrereqId::CppToolchain, HostOs::MacOs, _) => Some(InstallPlan {
            display_cmd: "xcode-select --install".into(),
            program: "xcode-select".into(),
            args: vec!["--install".into()],
            prefers_console: true,
        }),
        (PrereqId::CppToolchain, HostOs::Linux, PkgManager::Apt) => linux_pkg_plan(PkgManager::Apt, &["build-essential"]),
        (PrereqId::CppToolchain, HostOs::Linux, PkgManager::Dnf) => linux_pkg_plan(PkgManager::Dnf, &["gcc-c++", "make"]),
        (PrereqId::CppToolchain, HostOs::Linux, PkgManager::Pacman) => linux_pkg_plan(PkgManager::Pacman, &["base-devel"]),
        (PrereqId::CppToolchain, HostOs::Linux, PkgManager::Zypper) => linux_pkg_plan(PkgManager::Zypper, &["gcc-c++", "make"]),

        // CMake
        (PrereqId::CMake, HostOs::Windows, PkgManager::Winget) => Some(winget_plan("Kitware.CMake", None)),
        (PrereqId::CMake, HostOs::MacOs, PkgManager::Brew) => Some(brew_plan("cmake")),
        (PrereqId::CMake, HostOs::Linux, pm) => linux_pkg_plan(pm, &["cmake"]),

        // Ninja
        (PrereqId::Ninja, HostOs::Windows, PkgManager::Winget) => Some(winget_plan("Ninja-build.Ninja", None)),
        (PrereqId::Ninja, HostOs::MacOs, PkgManager::Brew) => Some(brew_plan("ninja")),
        (PrereqId::Ninja, HostOs::Linux, PkgManager::Apt) => linux_pkg_plan(PkgManager::Apt, &["ninja-build"]),
        (PrereqId::Ninja, HostOs::Linux, PkgManager::Dnf) => linux_pkg_plan(PkgManager::Dnf, &["ninja-build"]),
        (PrereqId::Ninja, HostOs::Linux, PkgManager::Pacman) => linux_pkg_plan(PkgManager::Pacman, &["ninja"]),
        (PrereqId::Ninja, HostOs::Linux, PkgManager::Zypper) => linux_pkg_plan(PkgManager::Zypper, &["ninja"]),

        // GPU Compute SDK (CUDA on Windows/Linux, Metal via Xcode CLI on macOS)
        (PrereqId::GpuSdk, HostOs::Windows, PkgManager::Winget) => Some(winget_plan("Nvidia.CUDA", None)),
        (PrereqId::GpuSdk, HostOs::MacOs, _) => Some(InstallPlan {
            display_cmd: "xcode-select --install".into(),
            program: "xcode-select".into(),
            args: vec!["--install".into()],
            prefers_console: true,
        }),
        (PrereqId::GpuSdk, HostOs::Linux, PkgManager::Apt) => linux_pkg_plan(PkgManager::Apt, &["nvidia-cuda-toolkit"]),
        (PrereqId::GpuSdk, HostOs::Linux, PkgManager::Pacman) => linux_pkg_plan(PkgManager::Pacman, &["cuda"]),

        // Python 3.12
        (PrereqId::Python, HostOs::Windows, PkgManager::Winget) => Some(winget_plan("Python.Python.3.12", None)),
        (PrereqId::Python, HostOs::MacOs, PkgManager::Brew) => Some(brew_plan("python@3.12")),
        (PrereqId::Python, HostOs::Linux, PkgManager::Apt) => {
            linux_pkg_plan(PkgManager::Apt, &["python3", "python3-venv", "python3-pip"])
        }
        (PrereqId::Python, HostOs::Linux, PkgManager::Dnf) => linux_pkg_plan(PkgManager::Dnf, &["python3", "python3-pip"]),
        (PrereqId::Python, HostOs::Linux, PkgManager::Pacman) => linux_pkg_plan(PkgManager::Pacman, &["python", "python-pip"]),
        (PrereqId::Python, HostOs::Linux, PkgManager::Zypper) => linux_pkg_plan(PkgManager::Zypper, &["python312", "python312-pip"]),

        // uv (optional fast Python package installer)
        (PrereqId::UvTool, HostOs::Windows, PkgManager::Winget) => Some(winget_plan("astral-sh.uv", None)),
        (PrereqId::UvTool, HostOs::MacOs, PkgManager::Brew) => Some(brew_plan("uv")),
        (PrereqId::UvTool, HostOs::Linux, PkgManager::Pacman) => linux_pkg_plan(PkgManager::Pacman, &["uv"]),
        (PrereqId::UvTool, HostOs::Linux, PkgManager::Brew) => Some(brew_plan("uv")),

        _ => None,
    }
}

fn pip_install_plan(venv_py: &Path, args_tail: &[String]) -> InstallPlan {
    let py_str = venv_py.display().to_string();
    let mut args = vec!["-m".into(), "pip".into(), "install".into()];
    args.extend(args_tail.iter().cloned());
    let quoted_tail: Vec<String> = args_tail
        .iter()
        .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
        .collect();
    InstallPlan {
        display_cmd: format!("\"{py_str}\" -m pip install {}", quoted_tail.join(" ")),
        program: py_str,
        args,
        prefers_console: false,
    }
}

// ================================================================================================
// Live Host Probing
// ================================================================================================

fn run_capture(program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
        let e = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !e.is_empty() {
            return Some(e);
        }
        Some(String::new())
    } else {
        None
    }
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").trim().to_string()
}

pub fn detect_pkg_manager(os: HostOs) -> (PkgManager, Option<String>) {
    match os {
        HostOs::Windows => {
            if let Some(v) = run_capture("winget", &["--version"]) {
                (PkgManager::Winget, Some(first_line(&v)))
            } else {
                (PkgManager::None, None)
            }
        }
        HostOs::MacOs => {
            if let Some(v) = run_capture("brew", &["--version"]) {
                (PkgManager::Brew, Some(first_line(&v)))
            } else {
                (PkgManager::None, None)
            }
        }
        HostOs::Linux => {
            for (pm, bin, arg) in [
                (PkgManager::Apt, "apt-get", "--version"),
                (PkgManager::Dnf, "dnf", "--version"),
                (PkgManager::Pacman, "pacman", "--version"),
                (PkgManager::Zypper, "zypper", "--version"),
                (PkgManager::Brew, "brew", "--version"),
            ] {
                if let Some(v) = run_capture(bin, &[arg]) {
                    return (pm, Some(first_line(&v)));
                }
            }
            (PkgManager::None, None)
        }
    }
}

fn venv_python_path(root: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        root.join("terminal").join(".venv").join("Scripts").join("python.exe")
    }
    #[cfg(not(windows))]
    {
        root.join("terminal").join(".venv").join("bin").join("python")
    }
}

fn detect_cmake_version() -> Option<String> {
    if let Some(out) = run_capture("cmake", &["--version"]) {
        return Some(first_line(&out));
    }
    #[cfg(windows)]
    {
        if let Some(ninja) = detect_ninja() {
            if let Some(cm) = ninja
                .parent()
                .and_then(|p| p.parent())
                .map(|p| p.join("CMake").join("bin").join("cmake.exe"))
                .filter(|p| p.is_file())
            {
                if let Some(out) = run_capture(&cm.to_string_lossy(), &["--version"]) {
                    return Some(format!("{} (VS 2022)", first_line(&out)));
                }
                return Some(format!("VS 2022 ({})", cm.display()));
            }
        }
    }
    None
}

fn detect_ninja_version() -> Option<String> {
    if let Some(out) = run_capture("ninja", &["--version"]) {
        return Some(format!("ninja {}", first_line(&out)));
    }
    #[cfg(windows)]
    {
        if let Some(ninja) = detect_ninja() {
            if let Some(out) = run_capture(&ninja.to_string_lossy(), &["--version"]) {
                return Some(format!("ninja {} (VS 2022)", first_line(&out)));
            }
            return Some(format!("VS 2022 ({})", ninja.display()));
        }
    }
    None
}

fn probe_python_modules(py: &Path, modules: &[&str]) -> HashMap<String, bool> {
    let mut map = HashMap::new();
    if !py.is_file() {
        return map;
    }
    let list_py = modules
        .iter()
        .map(|m| format!("'{m}'"))
        .collect::<Vec<_>>()
        .join(",");
    let code = format!(
        "import importlib.util as u\nfor m in [{list_py}]: print(m, 1 if u.find_spec(m) else 0)"
    );
    if let Some(out) = run_capture(&py.to_string_lossy(), &["-c", &code]) {
        for line in out.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(name), Some(flag)) = (parts.next(), parts.next()) {
                map.insert(name.to_string(), flag == "1");
            }
        }
    }
    map
}

fn detect_system_python() -> Option<String> {
    #[cfg(windows)]
    {
        if let Some(v) = run_capture("py", &["-3", "--version"]) {
            return Some(first_line(&v));
        }
        if let Some(v) = run_capture("python", &["--version"]) {
            if v.starts_with("Python 3.") {
                return Some(first_line(&v));
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        run_capture("python3", &["--version"]).map(|v| first_line(&v))
    }
}

pub fn scan_prerequisites(root: &Path) -> PrereqReport {
    let os = HostOs::current();
    let (pm, pm_ver) = detect_pkg_manager(os);

    let mut items = Vec::new();

    // 1. Git
    let git_ver = run_capture("git", &["--version"]).map(|s| first_line(&s));
    items.push(PrereqItem {
        id: PrereqId::Git,
        name: "Git".into(),
        category: PrereqCategory::SourceBuild,
        purpose: "Clone/update Niko1221/Strata and forks".into(),
        required: true,
        installed: git_ver.is_some(),
        detail: git_ver.unwrap_or_else(|| "git not found on PATH".into()),
        install_plan: system_install_plan(PrereqId::Git, os, pm),
    });

    // 2. C++20 Toolchain
    let (cpp_name, cpp_ok, cpp_detail) = match os {
        HostOs::Windows => {
            let vc = detect_vcvars64();
            (
                "VS 2022 C++ Build Tools".to_string(),
                vc.is_some(),
                vc.map(|p| p.display().to_string())
                    .unwrap_or_else(|| "vcvars64.bat not found (Desktop development with C++ required)".into()),
            )
        }
        HostOs::MacOs => {
            let xc = run_capture("xcode-select", &["-p"]);
            (
                "Xcode Command Line Tools".to_string(),
                xc.is_some(),
                xc.unwrap_or_else(|| "Run xcode-select --install".into()),
            )
        }
        HostOs::Linux => {
            let gxx = run_capture("g++", &["--version"]).or_else(|| run_capture("clang++", &["--version"]));
            (
                "C++20 Compiler (g++ / clang++)".to_string(),
                gxx.is_some(),
                gxx.map(|s| first_line(&s)).unwrap_or_else(|| "g++/clang++ not found".into()),
            )
        }
    };
    items.push(PrereqItem {
        id: PrereqId::CppToolchain,
        name: cpp_name,
        category: PrereqCategory::SourceBuild,
        purpose: "Compile Strata C++20 host code".into(),
        required: true,
        installed: cpp_ok,
        detail: cpp_detail,
        install_plan: system_install_plan(PrereqId::CppToolchain, os, pm),
    });

    // 3. CMake
    let cmake_ver = detect_cmake_version();
    items.push(PrereqItem {
        id: PrereqId::CMake,
        name: "CMake (>= 3.24)".into(),
        category: PrereqCategory::SourceBuild,
        purpose: "Configure Strata engine & strata-q4-lite builds".into(),
        required: true,
        installed: cmake_ver.is_some(),
        detail: cmake_ver.unwrap_or_else(|| "cmake not found".into()),
        install_plan: system_install_plan(PrereqId::CMake, os, pm),
    });

    // 4. Ninja
    let ninja_ver = detect_ninja_version();
    items.push(PrereqItem {
        id: PrereqId::Ninja,
        name: "Ninja".into(),
        category: PrereqCategory::SourceBuild,
        purpose: "Fast parallel C++/CUDA build generator".into(),
        required: true,
        installed: ninja_ver.is_some(),
        detail: ninja_ver.unwrap_or_else(|| "ninja not found".into()),
        install_plan: system_install_plan(PrereqId::Ninja, os, pm),
    });

    // 5. GPU Compute SDK
    let (gpu_name, gpu_ok, gpu_detail) = match os {
        HostOs::Windows => {
            let cuda = detect_cuda13_root();
            (
                "NVIDIA CUDA 13.x Toolkit (nvcc)".to_string(),
                cuda.is_some(),
                cuda.map(|p| p.display().to_string())
                    .unwrap_or_else(|| "CUDA v13.x nvcc.exe not found".into()),
            )
        }
        HostOs::MacOs => {
            let xc = run_capture("xcrun", &["--find", "metal"]);
            (
                "Apple Metal SDK".to_string(),
                xc.is_some(),
                xc.unwrap_or_else(|| "Metal compiler not found (install Xcode CLI tools)".into()),
            )
        }
        HostOs::Linux => {
            let nv = run_capture("nvcc", &["--version"]).or_else(|| run_capture("hipcc", &["--version"]));
            (
                "GPU Compute SDK (CUDA / ROCm)".to_string(),
                nv.is_some(),
                nv.map(|s| first_line(&s)).unwrap_or_else(|| "nvcc / hipcc not found on PATH".into()),
            )
        }
    };
    items.push(PrereqItem {
        id: PrereqId::GpuSdk,
        name: gpu_name,
        category: PrereqCategory::SourceBuild,
        purpose: "Compile GPU inference kernels for your card".into(),
        required: true,
        installed: gpu_ok,
        detail: gpu_detail,
        install_plan: system_install_plan(PrereqId::GpuSdk, os, pm),
    });

    // 6. Python 3.10+
    let venv_py = venv_python_path(root);
    let venv_py_ver = if venv_py.is_file() {
        run_capture(&venv_py.to_string_lossy(), &["--version"]).map(|s| format!("{} (.venv)", first_line(&s)))
    } else {
        None
    };
    let sys_py_ver = detect_system_python();
    let py_ok = venv_py_ver.is_some() || sys_py_ver.is_some();
    items.push(PrereqItem {
        id: PrereqId::Python,
        name: "Python (3.10+)".into(),
        category: PrereqCategory::Runtime,
        purpose: "Runs Strata server.py, setup.py, and model converters".into(),
        required: true,
        installed: py_ok,
        detail: venv_py_ver
            .or(sys_py_ver)
            .unwrap_or_else(|| "Python 3.10+ not found".into()),
        install_plan: system_install_plan(PrereqId::Python, os, pm),
    });

    // Probe all Python modules inside Strata's .venv in ONE fast subprocess call
    let mods = probe_python_modules(
        &venv_py,
        &[
            "numpy",
            "zstandard",
            "jinja2",
            "PIL",
            "psutil",
            "torch",
            "safetensors",
            "transformers",
            "gguf",
            "sentencepiece",
            "protobuf",
            "huggingface_hub",
            "tensorflow",
        ],
    );

    // 7. Strata .venv Base Runtime
    let rt_needed = ["numpy", "zstandard", "jinja2", "PIL", "psutil"];
    let rt_missing: Vec<&str> = rt_needed
        .iter()
        .copied()
        .filter(|m| !mods.get(*m).copied().unwrap_or(false))
        .collect();
    let rt_ok = venv_py.is_file() && rt_missing.is_empty();
    let req_txt = root.join("terminal").join("requirements.txt");
    let rt_plan = if venv_py.is_file() && req_txt.is_file() {
        Some(pip_install_plan(&venv_py, &["-r".into(), req_txt.display().to_string()]))
    } else if venv_py.is_file() {
        Some(pip_install_plan(
            &venv_py,
            &["numpy".into(), "zstandard".into(), "jinja2".into(), "pillow".into(), "psutil".into()],
        ))
    } else {
        None
    };
    items.push(PrereqItem {
        id: PrereqId::StrataVenvRuntime,
        name: "Strata .venv Runtime Packages".into(),
        category: PrereqCategory::Runtime,
        purpose: "Serve models & read .strata zstd manifests (numpy, zstandard, pillow)".into(),
        required: true,
        installed: rt_ok,
        detail: if !venv_py.is_file() {
            format!("Missing {} (run START-HERE.bat once)", venv_py.display())
        } else if rt_missing.is_empty() {
            "numpy, zstandard, jinja2, pillow, psutil installed in .venv".into()
        } else {
            format!("Missing in .venv: {}", rt_missing.join(", "))
        },
        install_plan: rt_plan,
    });

    // 8. PyTorch / Safetensors / GGUF / Quantization Conversion Stack
    let conv_needed = ["torch", "safetensors", "transformers", "gguf", "sentencepiece", "protobuf", "huggingface_hub"];
    let conv_missing: Vec<&str> = conv_needed
        .iter()
        .copied()
        .filter(|m| !mods.get(*m).copied().unwrap_or(false))
        .collect();
    let conv_ok = venv_py.is_file() && conv_missing.is_empty();
    let nvfp4_req = root.join("terminal").join("requirements-nvfp4-local.txt");
    let conv_plan = if venv_py.is_file() {
        let mut args_tail = Vec::new();
        if nvfp4_req.is_file() {
            args_tail.push("-r".into());
            args_tail.push(nvfp4_req.display().to_string());
        } else {
            args_tail.extend(["torch".into(), "safetensors".into(), "transformers".into()]);
        }
        args_tail.extend([
            "gguf".into(),
            "sentencepiece".into(),
            "protobuf".into(),
            "huggingface_hub".into(),
        ]);
        Some(pip_install_plan(&venv_py, &args_tail))
    } else {
        None
    };
    items.push(PrereqItem {
        id: PrereqId::GgufPyTorchStack,
        name: "GGUF / Safetensors / PyTorch Converter Stack".into(),
        category: PrereqCategory::ModelConversion,
        purpose: "Convert & quantize Hugging Face / PyTorch / NVFP4 / .strata <-> GGUF".into(),
        required: false,
        installed: conv_ok,
        detail: if !venv_py.is_file() {
            "Create Strata .venv first".into()
        } else if conv_missing.is_empty() {
            "torch, safetensors, transformers, gguf, sentencepiece, protobuf, huggingface_hub ready".into()
        } else {
            format!("Missing in .venv: {}", conv_missing.join(", "))
        },
        install_plan: conv_plan,
    });

    // 9. TensorFlow <-> GGUF Conversion Bridge
    let tf_ok = venv_py.is_file() && mods.get("tensorflow").copied().unwrap_or(false);
    let tf_plan = if venv_py.is_file() {
        Some(pip_install_plan(&venv_py, &["tensorflow".into(), "gguf".into(), "safetensors".into()]))
    } else {
        None
    };
    items.push(PrereqItem {
        id: PrereqId::TensorFlowBridge,
        name: "TensorFlow <-> GGUF Bridge (tensorflow)".into(),
        category: PrereqCategory::ModelConversion,
        purpose: "Import/export TensorFlow SavedModel / Keras weights to/from GGUF & Safetensors".into(),
        required: false,
        installed: tf_ok,
        detail: if tf_ok {
            "tensorflow installed in Strata .venv".into()
        } else {
            "Optional: not installed in Strata .venv".into()
        },
        install_plan: tf_plan,
    });

    // 10. uv (optional fast package installer)
    let uv_ver = run_capture("uv", &["--version"]).map(|s| first_line(&s));
    items.push(PrereqItem {
        id: PrereqId::UvTool,
        name: "uv (Fast Python Installer)".into(),
        category: PrereqCategory::ModelConversion,
        purpose: "Optional: speeds up Python venv & quantization package installs".into(),
        required: false,
        installed: uv_ver.is_some(),
        detail: uv_ver.unwrap_or_else(|| "Optional: uv not found on PATH".into()),
        install_plan: system_install_plan(PrereqId::UvTool, os, pm),
    });

    PrereqReport {
        scanned: true,
        os_label: os.label().to_string(),
        pkg_manager_label: pm.label().to_string(),
        pkg_manager_version: pm_ver,
        pkg_manager_available: pm != PkgManager::None,
        items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_platform_install_plans_match_native_package_managers() {
        // Windows -> winget
        let win_cmake = system_install_plan(PrereqId::CMake, HostOs::Windows, PkgManager::Winget).unwrap();
        assert_eq!(win_cmake.program, "winget");
        assert!(win_cmake.display_cmd.contains("Kitware.CMake"));

        let win_vs = system_install_plan(PrereqId::CppToolchain, HostOs::Windows, PkgManager::Winget).unwrap();
        assert!(win_vs.display_cmd.contains("Microsoft.VisualStudio.2022.BuildTools"));
        assert!(win_vs.display_cmd.contains("Microsoft.VisualStudio.Workload.VCTools"));

        let win_cuda = system_install_plan(PrereqId::GpuSdk, HostOs::Windows, PkgManager::Winget).unwrap();
        assert!(win_cuda.display_cmd.contains("Nvidia.CUDA"));

        // macOS -> Homebrew (brew) & xcode-select
        let mac_cmake = system_install_plan(PrereqId::CMake, HostOs::MacOs, PkgManager::Brew).unwrap();
        assert_eq!(mac_cmake.display_cmd, "brew install cmake");

        let mac_py = system_install_plan(PrereqId::Python, HostOs::MacOs, PkgManager::Brew).unwrap();
        assert_eq!(mac_py.display_cmd, "brew install python@3.12");

        let mac_cpp = system_install_plan(PrereqId::CppToolchain, HostOs::MacOs, PkgManager::Brew).unwrap();
        assert_eq!(mac_cpp.display_cmd, "xcode-select --install");

        // Linux -> apt / dnf / pacman / zypper
        let apt_ninja = system_install_plan(PrereqId::Ninja, HostOs::Linux, PkgManager::Apt).unwrap();
        assert_eq!(apt_ninja.display_cmd, "sudo apt-get install -y ninja-build");

        let dnf_cpp = system_install_plan(PrereqId::CppToolchain, HostOs::Linux, PkgManager::Dnf).unwrap();
        assert_eq!(dnf_cpp.display_cmd, "sudo dnf install -y gcc-c++ make");

        let pac_ninja = system_install_plan(PrereqId::Ninja, HostOs::Linux, PkgManager::Pacman).unwrap();
        assert_eq!(pac_ninja.display_cmd, "sudo pacman -S --noconfirm --needed ninja");

        let zyp_py = system_install_plan(PrereqId::Python, HostOs::Linux, PkgManager::Zypper).unwrap();
        assert_eq!(zyp_py.display_cmd, "sudo zypper install -y python312 python312-pip");
    }
}
