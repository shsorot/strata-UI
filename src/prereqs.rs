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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HardwarePlatform {
    #[default]
    Cpu,
    Nvidia,
    Amd,
    Intel,
    AppleMetal,
}

impl HardwarePlatform {
    pub fn label(&self) -> &'static str {
        match self {
            HardwarePlatform::Cpu => "CPU Only",
            HardwarePlatform::Nvidia => "NVIDIA (CUDA)",
            HardwarePlatform::Amd => "AMD (ROCm / HIP)",
            HardwarePlatform::Intel => "Intel (oneAPI / SYCL)",
            HardwarePlatform::AppleMetal => "Apple Silicon (Metal)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlatformOverride {
    #[default]
    Auto,
    Nvidia,
    Amd,
    Intel,
    Cpu,
    AppleMetal,
}

impl PlatformOverride {
    pub fn label(&self) -> &'static str {
        match self {
            PlatformOverride::Auto => "Auto (Detected)",
            PlatformOverride::Nvidia => "NVIDIA (CUDA)",
            PlatformOverride::Amd => "AMD (ROCm / HIP)",
            PlatformOverride::Intel => "Intel (oneAPI / SYCL)",
            PlatformOverride::Cpu => "CPU Only",
            PlatformOverride::AppleMetal => "Apple Silicon (Metal)",
        }
    }

    pub fn resolve(&self, detected: HardwarePlatform) -> HardwarePlatform {
        match self {
            PlatformOverride::Auto => detected,
            PlatformOverride::Nvidia => HardwarePlatform::Nvidia,
            PlatformOverride::Amd => HardwarePlatform::Amd,
            PlatformOverride::Intel => HardwarePlatform::Intel,
            PlatformOverride::Cpu => HardwarePlatform::Cpu,
            PlatformOverride::AppleMetal => HardwarePlatform::AppleMetal,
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
            PrereqCategory::SourceBuild => "SOURCE BUILDING (PLATFORM-MATCHED COMPILER & GPU SDK)",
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
    pub detected_platform: HardwarePlatform,
    pub active_platform: HardwarePlatform,
    pub detected_gpus: Vec<String>,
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
    pub fn scan_async(&self, root: PathBuf, platform_override: PlatformOverride) {
        if self.scanning.swap(true, Ordering::SeqCst) {
            return;
        }
        let scanning = self.scanning.clone();
        let report_arc = self.report.clone();
        thread::spawn(move || {
            let rep = scan_prerequisites_for(&root, platform_override);
            *report_arc.lock().unwrap() = rep;
            scanning.store(false, Ordering::SeqCst);
        });
    }

    /// Runs a single prerequisite's install plan (in a visible console or streamed to install_logs) and rescans on exit.
    pub fn install_item(
        &self,
        root: PathBuf,
        item: PrereqItem,
        use_visible_console: bool,
        platform_override: PlatformOverride,
    ) {
        let Some(plan) = item.install_plan.clone() else {
            return;
        };
        self.install_plans(root, vec![(item.name, plan)], use_visible_console, platform_override);
    }

    /// Installs a batch of missing prerequisites sequentially and rescans when finished.
    pub fn install_plans(
        &self,
        root: PathBuf,
        tasks: Vec<(String, InstallPlan)>,
        use_visible_console: bool,
        platform_override: PlatformOverride,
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
            let rep = scan_prerequisites_for(&root, platform_override);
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

/// Returns the platform-matched native package manager install plan for a prerequisite.
///
/// Crucially:
/// - Never installs CUDA on AMD, Intel, Apple Silicon, or CPU-only machines.
/// - On Windows CPU / AMD / Intel hosts, avoids Visual Studio entirely and installs lightweight
///   LLVM-MinGW (`MartinStorsjo.LLVM-MinGW.UCRT`, ~150 MB) or Intel oneAPI (`Intel.OneAPI.Toolkit`).
/// - On Windows NVIDIA hosts, where `nvcc.exe` strictly requires Microsoft `cl.exe`, installs only
///   the minimal headless CLI MSVC compiler + Windows SDK components (`--nocache`, no VS IDE / bloat).
pub fn system_install_plan(
    id: PrereqId,
    os: HostOs,
    pm: PkgManager,
    platform: HardwarePlatform,
) -> Option<InstallPlan> {
    match (id, os, pm, platform) {
        // Git
        (PrereqId::Git, HostOs::Windows, PkgManager::Winget, _) => Some(winget_plan("Git.Git", None)),
        (PrereqId::Git, HostOs::MacOs, PkgManager::Brew, _) => Some(brew_plan("git")),
        (PrereqId::Git, HostOs::Linux, pm, _) => linux_pkg_plan(pm, &["git"]),

        // C++20 Compiler Toolchain — lightweight alternatives to full Visual Studio on Windows
        (PrereqId::CppToolchain, HostOs::Windows, PkgManager::Winget, HardwarePlatform::Cpu)
        | (PrereqId::CppToolchain, HostOs::Windows, PkgManager::Winget, HardwarePlatform::Amd)
        | (PrereqId::CppToolchain, HostOs::Windows, PkgManager::Winget, HardwarePlatform::Intel) => {
            Some(winget_plan("MartinStorsjo.LLVM-MinGW.UCRT", None))
        }
        (PrereqId::CppToolchain, HostOs::Windows, PkgManager::Winget, HardwarePlatform::Nvidia) => {
            // Minimal headless CLI compiler + Windows SDK only (~1.5 GB vs ~8-10 GB full VS Workload.VCTools)
            Some(winget_plan(
                "Microsoft.VisualStudio.2022.BuildTools",
                Some("--quiet --wait --norestart --nocache --add Microsoft.VisualStudio.Component.VC.Tools.x86.x64 --add Microsoft.VisualStudio.Component.Windows11SDK.22621"),
            ))
        }
        (PrereqId::CppToolchain, HostOs::MacOs, _, _) => Some(InstallPlan {
            display_cmd: "xcode-select --install".into(),
            program: "xcode-select".into(),
            args: vec!["--install".into()],
            prefers_console: true,
        }),
        (PrereqId::CppToolchain, HostOs::Linux, PkgManager::Apt, _) => linux_pkg_plan(PkgManager::Apt, &["build-essential"]),
        (PrereqId::CppToolchain, HostOs::Linux, PkgManager::Dnf, _) => linux_pkg_plan(PkgManager::Dnf, &["gcc-c++", "make"]),
        (PrereqId::CppToolchain, HostOs::Linux, PkgManager::Pacman, _) => linux_pkg_plan(PkgManager::Pacman, &["base-devel"]),
        (PrereqId::CppToolchain, HostOs::Linux, PkgManager::Zypper, _) => linux_pkg_plan(PkgManager::Zypper, &["gcc-c++", "make"]),

        // CMake
        (PrereqId::CMake, HostOs::Windows, PkgManager::Winget, _) => Some(winget_plan("Kitware.CMake", None)),
        (PrereqId::CMake, HostOs::MacOs, PkgManager::Brew, _) => Some(brew_plan("cmake")),
        (PrereqId::CMake, HostOs::Linux, pm, _) => linux_pkg_plan(pm, &["cmake"]),

        // Ninja
        (PrereqId::Ninja, HostOs::Windows, PkgManager::Winget, _) => Some(winget_plan("Ninja-build.Ninja", None)),
        (PrereqId::Ninja, HostOs::MacOs, PkgManager::Brew, _) => Some(brew_plan("ninja")),
        (PrereqId::Ninja, HostOs::Linux, PkgManager::Apt, _) => linux_pkg_plan(PkgManager::Apt, &["ninja-build"]),
        (PrereqId::Ninja, HostOs::Linux, PkgManager::Dnf, _) => linux_pkg_plan(PkgManager::Dnf, &["ninja-build"]),
        (PrereqId::Ninja, HostOs::Linux, PkgManager::Pacman, _) => linux_pkg_plan(PkgManager::Pacman, &["ninja"]),
        (PrereqId::Ninja, HostOs::Linux, PkgManager::Zypper, _) => linux_pkg_plan(PkgManager::Zypper, &["ninja"]),

        // GPU Compute SDK — strictly matched to detected hardware platform
        (PrereqId::GpuSdk, HostOs::Windows, PkgManager::Winget, HardwarePlatform::Nvidia) => {
            Some(winget_plan("Nvidia.CUDA", None))
        }
        (PrereqId::GpuSdk, HostOs::Linux, PkgManager::Apt, HardwarePlatform::Nvidia) => {
            linux_pkg_plan(PkgManager::Apt, &["nvidia-cuda-toolkit"])
        }
        (PrereqId::GpuSdk, HostOs::Linux, PkgManager::Pacman, HardwarePlatform::Nvidia) => {
            linux_pkg_plan(PkgManager::Pacman, &["cuda"])
        }
        (PrereqId::GpuSdk, HostOs::Windows, PkgManager::Winget, HardwarePlatform::Intel) => {
            Some(winget_plan("Intel.OneAPI.Toolkit", None))
        }
        (PrereqId::GpuSdk, HostOs::Linux, PkgManager::Apt, HardwarePlatform::Intel) => {
            linux_pkg_plan(PkgManager::Apt, &["intel-opencl-icd", "libze1", "libze-intel-gpu1", "docker.io"])
        }
        (PrereqId::GpuSdk, HostOs::Linux, PkgManager::Apt, HardwarePlatform::Amd) => {
            linux_pkg_plan(PkgManager::Apt, &["rocm-hip-sdk"])
        }
        (PrereqId::GpuSdk, HostOs::Linux, PkgManager::Dnf, HardwarePlatform::Amd) => {
            linux_pkg_plan(PkgManager::Dnf, &["rocm-hip-devel"])
        }
        (PrereqId::GpuSdk, HostOs::Linux, PkgManager::Pacman, HardwarePlatform::Amd) => {
            linux_pkg_plan(PkgManager::Pacman, &["rocm-hip-sdk"])
        }
        (PrereqId::GpuSdk, HostOs::MacOs, _, HardwarePlatform::AppleMetal) => Some(InstallPlan {
            display_cmd: "xcode-select --install".into(),
            program: "xcode-select".into(),
            args: vec!["--install".into()],
            prefers_console: true,
        }),
        // CPU-only (and Windows AMD, where prebuilt Strata engines bundle amdhip64_7.dll and no winget HIP SDK exists):
        // intentionally returns None so CUDA is never offered!
        (PrereqId::GpuSdk, _, _, _) => None,

        // Python 3.12
        (PrereqId::Python, HostOs::Windows, PkgManager::Winget, _) => Some(winget_plan("Python.Python.3.12", None)),
        (PrereqId::Python, HostOs::MacOs, PkgManager::Brew, _) => Some(brew_plan("python@3.12")),
        (PrereqId::Python, HostOs::Linux, PkgManager::Apt, _) => {
            linux_pkg_plan(PkgManager::Apt, &["python3", "python3-venv", "python3-pip"])
        }
        (PrereqId::Python, HostOs::Linux, PkgManager::Dnf, _) => linux_pkg_plan(PkgManager::Dnf, &["python3", "python3-pip"]),
        (PrereqId::Python, HostOs::Linux, PkgManager::Pacman, _) => linux_pkg_plan(PkgManager::Pacman, &["python", "python-pip"]),
        (PrereqId::Python, HostOs::Linux, PkgManager::Zypper, _) => linux_pkg_plan(PkgManager::Zypper, &["python312", "python312-pip"]),

        // uv (optional fast Python package installer)
        (PrereqId::UvTool, HostOs::Windows, PkgManager::Winget, _) => Some(winget_plan("astral-sh.uv", None)),
        (PrereqId::UvTool, HostOs::MacOs, PkgManager::Brew, _) => Some(brew_plan("uv")),
        (PrereqId::UvTool, HostOs::Linux, PkgManager::Pacman, _) => linux_pkg_plan(PkgManager::Pacman, &["uv"]),
        (PrereqId::UvTool, HostOs::Linux, PkgManager::Brew, _) => Some(brew_plan("uv")),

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

/// Classifies `"PNPDeviceID|AdapterName"` lines into the primary compute platform
/// with discrete GPU preference (`NVIDIA > discrete AMD > discrete Intel Arc > iGPU > CPU`).
pub fn classify_gpu_adapters(lines: &[&str]) -> (HardwarePlatform, Vec<String>) {
    let mut gpus = Vec::new();
    let mut best_rank: u8 = 0;
    let mut best_platform = HardwarePlatform::Cpu;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (pnp, name) = match trimmed.split_once('|') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => ("", trimmed),
        };
        let pnp_up = pnp.to_ascii_uppercase();
        let name_lo = name.to_ascii_lowercase();

        // Skip virtual / remote display adapters
        if name_lo.is_empty()
            || name_lo.contains("microsoft basic")
            || name_lo.contains("microsoft remote")
            || name_lo.contains("hyper-v")
            || name_lo.contains("parsec")
            || name_lo.contains("citrix")
            || name_lo.contains("vmware")
            || name_lo.contains("virtualbox")
            || name_lo.contains("luminoncore")
        {
            continue;
        }

        let is_nvidia = pnp_up.contains("VEN_10DE")
            || pnp_up == "0X10DE"
            || name_lo.contains("nvidia")
            || name_lo.contains("geforce")
            || name_lo.contains("rtx ")
            || name_lo.contains("quadro")
            || name_lo.contains("tesla");
        let is_amd = pnp_up.contains("VEN_1002")
            || pnp_up == "0X1002"
            || name_lo.contains("radeon")
            || name_lo.contains("amd ")
            || name_lo.contains("instinct");
        let is_intel = pnp_up.contains("VEN_8086")
            || pnp_up == "0X8086"
            || name_lo.contains("intel");

        if is_nvidia || is_amd || is_intel {
            if !name.is_empty() && !gpus.iter().any(|g: &String| g == name) {
                gpus.push(name.to_string());
            }
        }

        let (plat, rank) = if is_nvidia {
            (HardwarePlatform::Nvidia, 5)
        } else if is_amd {
            let discrete = name_lo.contains("rx ")
                || name_lo.contains("pro ")
                || name_lo.contains("instinct")
                || name_lo.contains("8060s")
                || name_lo.contains("radeon vii");
            (HardwarePlatform::Amd, if discrete { 4 } else { 2 })
        } else if is_intel {
            let discrete = name_lo.contains("arc");
            (HardwarePlatform::Intel, if discrete { 3 } else { 1 })
        } else {
            continue;
        };

        if rank > best_rank {
            best_rank = rank;
            best_platform = plat;
        }
    }

    (best_platform, gpus)
}

pub fn detect_hardware_platform(os: HostOs) -> (HardwarePlatform, Vec<String>) {
    if os == HostOs::MacOs && cfg!(target_arch = "aarch64") {
        return (
            HardwarePlatform::AppleMetal,
            vec!["Apple Silicon (Metal)".into()],
        );
    }

    #[cfg(windows)]
    {
        if let Some(out) = run_capture(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_VideoController | ForEach-Object { \"$($_.PNPDeviceID)|$($_.Name)\" }",
            ],
        ) {
            let lines: Vec<&str> = out.lines().collect();
            let (plat, gpus) = classify_gpu_adapters(&lines);
            if plat != HardwarePlatform::Cpu || !gpus.is_empty() {
                return (plat, gpus);
            }
        }
        if let Some(nv) = run_capture("nvidia-smi", &["--query-gpu=name", "--format=csv,noheader"]) {
            let gpus: Vec<String> = nv
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            if !gpus.is_empty() {
                return (HardwarePlatform::Nvidia, gpus);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(nv) = run_capture("nvidia-smi", &["--query-gpu=name", "--format=csv,noheader"]) {
            let gpus: Vec<String> = nv
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            if !gpus.is_empty() {
                return (HardwarePlatform::Nvidia, gpus);
            }
        }
        if let Ok(entries) = std::fs::read_dir("/sys/bus/pci/devices") {
            let mut pci_lines = Vec::new();
            for e in entries.flatten() {
                let p = e.path();
                let class = std::fs::read_to_string(p.join("class")).unwrap_or_default();
                if !class.trim().starts_with("0x03") {
                    continue;
                }
                let vendor = std::fs::read_to_string(p.join("vendor")).unwrap_or_default();
                let v = vendor.trim().to_string();
                let label = match v.to_ascii_lowercase().as_str() {
                    "0x10de" => "NVIDIA GPU",
                    "0x1002" => "AMD Radeon GPU",
                    "0x8086" => "Intel GPU",
                    _ => "",
                };
                if !label.is_empty() {
                    pci_lines.push(format!("{v}|{label}"));
                }
            }
            let refs: Vec<&str> = pci_lines.iter().map(|s| s.as_str()).collect();
            let (plat, gpus) = classify_gpu_adapters(&refs);
            if plat != HardwarePlatform::Cpu {
                return (plat, gpus);
            }
        }
    }

    (HardwarePlatform::Cpu, Vec::new())
}

fn detect_lightweight_cpp_windows() -> Option<String> {
    if let Some(out) = run_capture("clang++", &["--version"]) {
        return Some(format!("{} (LLVM/Clang)", first_line(&out)));
    }
    if let Some(out) = run_capture("g++", &["--version"]) {
        return Some(format!("{} (MinGW/GCC)", first_line(&out)));
    }
    if let Some(vc) = detect_vcvars64() {
        return Some(format!("MSVC CLI ({})", vc.display()));
    }
    None
}

fn detect_hip_sdk() -> Option<String> {
    if let Some(out) = run_capture("hipcc", &["--version"]) {
        return Some(first_line(&out));
    }
    if let Ok(hp) = std::env::var("HIP_PATH") {
        let p = PathBuf::from(hp.trim());
        if p.join("bin").join("hipcc.exe").is_file() || p.join("bin").join("hipcc").is_file() {
            return Some(p.display().to_string());
        }
    }
    #[cfg(windows)]
    {
        let base = Path::new(r"C:\Program Files\AMD\ROCm");
        if let Ok(entries) = std::fs::read_dir(base) {
            for e in entries.flatten() {
                if e.path().join("bin").join("hipcc.exe").is_file() {
                    return Some(e.path().display().to_string());
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        if Path::new("/opt/rocm/bin/hipcc").is_file() {
            return Some("/opt/rocm".into());
        }
    }
    None
}

fn detect_intel_oneapi() -> Option<String> {
    for bin in ["icpx", "icx"] {
        if let Some(out) = run_capture(bin, &["--version"]) {
            return Some(first_line(&out));
        }
    }
    if let Ok(root) = std::env::var("ONEAPI_ROOT") {
        let p = PathBuf::from(root.trim());
        if p.is_dir() {
            return Some(p.display().to_string());
        }
    }
    #[cfg(windows)]
    {
        let p = Path::new(r"C:\Program Files (x86)\Intel\oneAPI");
        if p.is_dir() {
            return Some(p.display().to_string());
        }
    }
    #[cfg(not(windows))]
    {
        if Path::new("/opt/intel/oneapi").is_dir() {
            return Some("/opt/intel/oneapi".into());
        }
    }
    None
}

pub fn scan_prerequisites(root: &Path) -> PrereqReport {
    scan_prerequisites_for(root, PlatformOverride::Auto)
}

pub fn scan_prerequisites_for(root: &Path, platform_override: PlatformOverride) -> PrereqReport {
    let os = HostOs::current();
    let (pm, pm_ver) = detect_pkg_manager(os);
    let (detected_platform, detected_gpus) = detect_hardware_platform(os);
    let active_platform = platform_override.resolve(detected_platform);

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
        install_plan: system_install_plan(PrereqId::Git, os, pm, active_platform),
    });

    // 2. C++20 Toolchain (platform-matched; uses lightweight LLVM-MinGW instead of Visual Studio on CPU/AMD/Intel)
    let (cpp_name, cpp_purpose, cpp_ok, cpp_detail) = match (os, active_platform) {
        (HostOs::Windows, HardwarePlatform::Nvidia) => {
            let vc = detect_vcvars64();
            (
                "MSVC CLI C++ Compiler (nvcc host, no VS IDE)".to_string(),
                "Required by NVIDIA nvcc.exe on Windows (installs minimal CLI cl.exe + SDK only, ~1.5 GB)".to_string(),
                vc.is_some(),
                vc.map(|p| p.display().to_string()).unwrap_or_else(|| {
                    "cl.exe / vcvars64.bat not found (minimal CLI Build Tools required for CUDA nvcc)".into()
                }),
            )
        }
        (HostOs::Windows, HardwarePlatform::Intel) => {
            let found = detect_intel_oneapi()
                .map(|s| format!("Intel oneAPI ({s})"))
                .or_else(detect_lightweight_cpp_windows);
            (
                "Lightweight C++20 Compiler (LLVM-MinGW / icx)".to_string(),
                "Compile C++20 host code without Visual Studio IDE (~150 MB LLVM-MinGW or oneAPI icx)".to_string(),
                found.is_some(),
                found.unwrap_or_else(|| "No clang++/g++/icx found (winget installs lightweight LLVM-MinGW)".into()),
            )
        }
        (HostOs::Windows, _) => {
            let found = detect_lightweight_cpp_windows();
            (
                "Lightweight C++20 Compiler (LLVM-MinGW / Clang)".to_string(),
                "Compile Strata CPU / AMD C++20 code without Visual Studio (~150 MB via winget)".to_string(),
                found.is_some(),
                found.unwrap_or_else(|| "No clang++/g++/cl.exe found (winget installs lightweight LLVM-MinGW)".into()),
            )
        }
        (HostOs::MacOs, _) => {
            let xc = run_capture("xcode-select", &["-p"]);
            (
                "Xcode Command Line Tools".to_string(),
                "Compile Strata C++20 & Metal host code".to_string(),
                xc.is_some(),
                xc.unwrap_or_else(|| "Run xcode-select --install".into()),
            )
        }
        (HostOs::Linux, _) => {
            let gxx = run_capture("g++", &["--version"]).or_else(|| run_capture("clang++", &["--version"]));
            (
                "C++20 Compiler (g++ / clang++)".to_string(),
                "Compile Strata C++20 host code".to_string(),
                gxx.is_some(),
                gxx.map(|s| first_line(&s)).unwrap_or_else(|| "g++/clang++ not found".into()),
            )
        }
    };
    items.push(PrereqItem {
        id: PrereqId::CppToolchain,
        name: cpp_name,
        category: PrereqCategory::SourceBuild,
        purpose: cpp_purpose,
        required: true,
        installed: cpp_ok,
        detail: cpp_detail,
        install_plan: system_install_plan(PrereqId::CppToolchain, os, pm, active_platform),
    });

    // 3. CMake
    let cmake_ver = detect_cmake_version();
    items.push(PrereqItem {
        id: PrereqId::CMake,
        name: "CMake (>= 3.24)".into(),
        category: PrereqCategory::SourceBuild,
        purpose: "Configure Strata engine builds".into(),
        required: true,
        installed: cmake_ver.is_some(),
        detail: cmake_ver.unwrap_or_else(|| "cmake not found".into()),
        install_plan: system_install_plan(PrereqId::CMake, os, pm, active_platform),
    });

    // 4. Ninja
    let ninja_ver = detect_ninja_version();
    items.push(PrereqItem {
        id: PrereqId::Ninja,
        name: "Ninja".into(),
        category: PrereqCategory::SourceBuild,
        purpose: "Fast parallel C++/GPU build generator".into(),
        required: true,
        installed: ninja_ver.is_some(),
        detail: ninja_ver.unwrap_or_else(|| "ninja not found".into()),
        install_plan: system_install_plan(PrereqId::Ninja, os, pm, active_platform),
    });

    // 5. GPU Compute SDK — omitted completely on CPU-only hosts; strictly matched to GPU vendor otherwise
    match active_platform {
        HardwarePlatform::Nvidia => {
            let (ok, detail) = if os == HostOs::Windows {
                let cuda = detect_cuda13_root();
                (
                    cuda.is_some(),
                    cuda.map(|p| p.display().to_string())
                        .unwrap_or_else(|| "CUDA v13.x nvcc.exe not found".into()),
                )
            } else {
                let nv = run_capture("nvcc", &["--version"]);
                (
                    nv.is_some(),
                    nv.map(|s| first_line(&s)).unwrap_or_else(|| "nvcc not found on PATH".into()),
                )
            };
            items.push(PrereqItem {
                id: PrereqId::GpuSdk,
                name: if os == HostOs::Windows {
                    "NVIDIA CUDA 13.x Toolkit (nvcc)".into()
                } else {
                    "NVIDIA CUDA Toolkit (nvcc)".into()
                },
                category: PrereqCategory::SourceBuild,
                purpose: "Compile CUDA kernels for your NVIDIA GPU".into(),
                required: true,
                installed: ok,
                detail,
                install_plan: system_install_plan(PrereqId::GpuSdk, os, pm, active_platform),
            });
        }
        HardwarePlatform::Amd => {
            let hip = detect_hip_sdk();
            items.push(PrereqItem {
                id: PrereqId::GpuSdk,
                name: "AMD ROCm / HIP SDK (hipcc)".into(),
                category: PrereqCategory::SourceBuild,
                purpose: if os == HostOs::Windows {
                    "Optional: only for local HIP source compiles (prebuilt AMD Strata engines bundle amdhip64_7.dll)".into()
                } else {
                    "Compile HIP kernels for AMD Radeon (or let ./setup.sh --backend hip use TheRock .venv wheels)".into()
                },
                required: false,
                installed: hip.is_some(),
                detail: hip.unwrap_or_else(|| {
                    if os == HostOs::Windows {
                        "Not installed (prebuilt AMD engine works with AMD Adrenalin driver alone; no CUDA needed)".into()
                    } else {
                        "hipcc not found (install ROCm 7 or run ./setup.sh --backend hip for TheRock wheels)".into()
                    }
                }),
                install_plan: system_install_plan(PrereqId::GpuSdk, os, pm, active_platform),
            });
        }
        HardwarePlatform::Intel => {
            let oneapi = detect_intel_oneapi();
            items.push(PrereqItem {
                id: PrereqId::GpuSdk,
                name: "Intel oneAPI DPC++ / SYCL Toolkit (icx)".into(),
                category: PrereqCategory::SourceBuild,
                purpose: "Compile SYCL kernels for Intel Arc GPUs (no CUDA or Visual Studio IDE needed)".into(),
                required: true,
                installed: oneapi.is_some(),
                detail: oneapi.unwrap_or_else(|| "Intel oneAPI (icx/icpx) not found".into()),
                install_plan: system_install_plan(PrereqId::GpuSdk, os, pm, active_platform),
            });
        }
        HardwarePlatform::AppleMetal => {
            let xc = run_capture("xcrun", &["--find", "metal"]);
            items.push(PrereqItem {
                id: PrereqId::GpuSdk,
                name: "Apple Metal SDK".into(),
                category: PrereqCategory::SourceBuild,
                purpose: "Compile Metal shaders for Apple Silicon".into(),
                required: true,
                installed: xc.is_some(),
                detail: xc.unwrap_or_else(|| "Metal compiler not found (install Xcode CLI tools)".into()),
                install_plan: system_install_plan(PrereqId::GpuSdk, os, pm, active_platform),
            });
        }
        HardwarePlatform::Cpu => {
            // No GPU SDK required or offered on CPU-only platforms.
        }
    }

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
        install_plan: system_install_plan(PrereqId::Python, os, pm, active_platform),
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
        install_plan: system_install_plan(PrereqId::UvTool, os, pm, active_platform),
    });

    PrereqReport {
        scanned: true,
        os_label: os.label().to_string(),
        detected_platform,
        active_platform,
        detected_gpus,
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
    fn classifies_gpu_vendors_with_discrete_priority() {
        // NVIDIA RTX beats integrated Intel
        let (p, g) = classify_gpu_adapters(&[
            "PCI\\VEN_8086&DEV_A780|Intel(R) UHD Graphics 770",
            "PCI\\VEN_10DE&DEV_2D04|NVIDIA GeForce RTX 5060 Ti",
        ]);
        assert_eq!(p, HardwarePlatform::Nvidia);
        assert_eq!(g.len(), 2);

        // AMD Radeon RX beats integrated Intel
        let (p, _) = classify_gpu_adapters(&[
            "PCI\\VEN_8086&DEV_4680|Intel(R) UHD Graphics",
            "PCI\\VEN_1002&DEV_7550|AMD Radeon RX 9070 XT",
        ]);
        assert_eq!(p, HardwarePlatform::Amd);

        // Intel Arc beats integrated AMD Radeon
        let (p, _) = classify_gpu_adapters(&[
            "PCI\\VEN_1002&DEV_164E|AMD Radeon(TM) Graphics",
            "PCI\\VEN_8086&DEV_E20B|Intel(R) Arc(TM) B580 Graphics",
        ]);
        assert_eq!(p, HardwarePlatform::Intel);

        // Virtual / basic display adapters resolve to CPU-only
        let (p, g) = classify_gpu_adapters(&[
            "ROOT\\BASICDISPLAY\\0000|Microsoft Basic Display Adapter",
            "ROOT\\DISPLAY\\0001|Parsec Virtual Display Adapter",
        ]);
        assert_eq!(p, HardwarePlatform::Cpu);
        assert!(g.is_empty());
    }

    #[test]
    fn cross_platform_install_plans_match_hardware_and_avoid_visual_studio_bloat() {
        // Windows CPU-only -> lightweight LLVM-MinGW (no Visual Studio, no CUDA)
        let win_cpu_cpp = system_install_plan(
            PrereqId::CppToolchain,
            HostOs::Windows,
            PkgManager::Winget,
            HardwarePlatform::Cpu,
        )
        .unwrap();
        assert!(win_cpu_cpp.display_cmd.contains("MartinStorsjo.LLVM-MinGW.UCRT"));
        assert!(!win_cpu_cpp.display_cmd.contains("VisualStudio"));
        assert!(system_install_plan(
            PrereqId::GpuSdk,
            HostOs::Windows,
            PkgManager::Winget,
            HardwarePlatform::Cpu,
        )
        .is_none());

        // Windows AMD -> lightweight LLVM-MinGW, NEVER CUDA
        let win_amd_cpp = system_install_plan(
            PrereqId::CppToolchain,
            HostOs::Windows,
            PkgManager::Winget,
            HardwarePlatform::Amd,
        )
        .unwrap();
        assert!(win_amd_cpp.display_cmd.contains("MartinStorsjo.LLVM-MinGW.UCRT"));
        assert!(system_install_plan(
            PrereqId::GpuSdk,
            HostOs::Windows,
            PkgManager::Winget,
            HardwarePlatform::Amd,
        )
        .is_none());

        // Windows Intel -> Intel.OneAPI.Toolkit + lightweight LLVM-MinGW, NEVER CUDA
        let win_intel_gpu = system_install_plan(
            PrereqId::GpuSdk,
            HostOs::Windows,
            PkgManager::Winget,
            HardwarePlatform::Intel,
        )
        .unwrap();
        assert!(win_intel_gpu.display_cmd.contains("Intel.OneAPI.Toolkit"));
        assert!(!win_intel_gpu.display_cmd.contains("Nvidia.CUDA"));

        // Windows NVIDIA -> minimal headless CLI MSVC components (no Workload.VCTools bloat) + Nvidia.CUDA
        let win_nv_cpp = system_install_plan(
            PrereqId::CppToolchain,
            HostOs::Windows,
            PkgManager::Winget,
            HardwarePlatform::Nvidia,
        )
        .unwrap();
        assert!(win_nv_cpp.display_cmd.contains("VC.Tools.x86.x64"));
        assert!(!win_nv_cpp.display_cmd.contains("Workload.VCTools"));
        let win_cuda = system_install_plan(
            PrereqId::GpuSdk,
            HostOs::Windows,
            PkgManager::Winget,
            HardwarePlatform::Nvidia,
        )
        .unwrap();
        assert!(win_cuda.display_cmd.contains("Nvidia.CUDA"));

        // macOS -> Homebrew (brew) & xcode-select
        let mac_cmake = system_install_plan(
            PrereqId::CMake,
            HostOs::MacOs,
            PkgManager::Brew,
            HardwarePlatform::AppleMetal,
        )
        .unwrap();
        assert_eq!(mac_cmake.display_cmd, "brew install cmake");

        let mac_py = system_install_plan(
            PrereqId::Python,
            HostOs::MacOs,
            PkgManager::Brew,
            HardwarePlatform::AppleMetal,
        )
        .unwrap();
        assert_eq!(mac_py.display_cmd, "brew install python@3.12");

        // Linux AMD -> rocm-hip-sdk (never nvidia-cuda-toolkit)
        let apt_amd = system_install_plan(
            PrereqId::GpuSdk,
            HostOs::Linux,
            PkgManager::Apt,
            HardwarePlatform::Amd,
        )
        .unwrap();
        assert_eq!(apt_amd.display_cmd, "sudo apt-get install -y rocm-hip-sdk");

        let pac_ninja = system_install_plan(
            PrereqId::Ninja,
            HostOs::Linux,
            PkgManager::Pacman,
            HardwarePlatform::Nvidia,
        )
        .unwrap();
        assert_eq!(pac_ninja.display_cmd, "sudo pacman -S --noconfirm --needed ninja");

        let zyp_py = system_install_plan(
            PrereqId::Python,
            HostOs::Linux,
            PkgManager::Zypper,
            HardwarePlatform::Cpu,
        )
        .unwrap();
        assert_eq!(zyp_py.display_cmd, "sudo zypper install -y python312 python312-pip");
    }
}
