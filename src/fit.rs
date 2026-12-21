#![allow(dead_code)]
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const WORK_KV_GIB: f64 = 1.8;
const VRAM_DRIVER_RESERVE_GIB: f64 = 0.8;
const DISCRETE_OS_RAM_RESERVE_GIB: f64 = 6.0;
const UNIFIED_OS_RAM_RESERVE_GIB: f64 = 8.0;

#[derive(Debug, Clone, Default)]
pub struct SystemMemoryProfile {
    pub detected: bool,
    pub ram_gib: f64,
    pub vram_gib: f64,
    pub gpu_name: String,
    /// True on Apple Silicon, AMD/Intel iGPUs (shared system RAM), or CPU-only hosts.
    pub unified: bool,
}

impl SystemMemoryProfile {
    pub fn usable_vram_gib(&self) -> f64 {
        if self.unified {
            0.0
        } else {
            (self.vram_gib - VRAM_DRIVER_RESERVE_GIB).max(0.0)
        }
    }

    pub fn usable_ram_gib(&self) -> f64 {
        let reserve = if self.unified {
            UNIFIED_OS_RAM_RESERVE_GIB
        } else {
            DISCRETE_OS_RAM_RESERVE_GIB
        };
        (self.ram_gib - reserve).max(0.0)
    }

    /// Total usable memory pool for Strata's hybrid VRAM + RAM execution (or unified RAM pool for iGPU).
    pub fn usable_total_gib(&self) -> f64 {
        if self.unified {
            self.usable_ram_gib()
        } else {
            self.usable_vram_gib() + self.usable_ram_gib()
        }
    }

    pub fn summary_label(&self) -> String {
        if !self.detected {
            return "Detecting system RAM & VRAM...".into();
        }
        if self.unified {
            if self.gpu_name.is_empty() {
                format!("CPU / Shared RAM · {:.1} GiB RAM", self.ram_gib)
            } else {
                format!("{} (Unified/iGPU) · {:.1} GiB RAM", self.gpu_name, self.ram_gib)
            }
        } else if !self.gpu_name.is_empty() {
            format!(
                "{} · {:.1} GiB VRAM + {:.1} GiB RAM",
                self.gpu_name, self.vram_gib, self.ram_gib
            )
        } else {
            format!("{:.1} GiB VRAM + {:.1} GiB RAM", self.vram_gib, self.ram_gib)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitTier {
    FitsVram,
    HybridRam,
    Tight,
    TooLarge,
    Unknown,
}

impl FitTier {
    pub fn short_label(&self) -> &'static str {
        match self {
            FitTier::FitsVram => "FITS VRAM",
            FitTier::HybridRam => "HYBRID",
            FitTier::Tight => "TIGHT",
            FitTier::TooLarge => "TOO LARGE",
            FitTier::Unknown => "?",
        }
    }

    pub fn can_fit(&self) -> bool {
        matches!(self, FitTier::FitsVram | FitTier::HybridRam | FitTier::Tight)
    }
}

#[derive(Debug, Clone)]
pub struct FitAssessment {
    pub tier: FitTier,
    pub est_total_gib: Option<f64>,
    pub reason: String,
    pub source: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadmeMemoryHint {
    pub min_vram_gib: Option<f64>,
    pub min_ram_gib: Option<f64>,
}

impl ReadmeMemoryHint {
    pub fn summary(&self) -> Option<String> {
        match (self.min_vram_gib, self.min_ram_gib) {
            (Some(v), Some(r)) => Some(format!("Card req: ~{v:.0} GiB VRAM / {r:.0} GiB RAM")),
            (Some(v), None) => Some(format!("Card req: ~{v:.0} GiB VRAM")),
            (None, Some(r)) => Some(format!("Card req: ~{r:.0} GiB RAM")),
            (None, None) => None,
        }
    }
}

// ================================================================================================
// Hardware RAM + VRAM detection (Windows / macOS / Linux)
// ================================================================================================

#[cfg(windows)]
#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[cfg(windows)]
extern "system" {
    fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
}

fn detect_total_ram_gib() -> f64 {
    #[cfg(windows)]
    {
        unsafe {
            let mut st: MemoryStatusEx = std::mem::zeroed();
            st.dw_length = std::mem::size_of::<MemoryStatusEx>() as u32;
            if GlobalMemoryStatusEx(&mut st) != 0 && st.ull_total_phys > 0 {
                return st.ull_total_phys as f64 / GIB;
            }
        }
        0.0
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(out) = run_capture("sysctl", &["-n", "hw.memsize"]) {
            if let Ok(bytes) = out.trim().parse::<u64>() {
                return bytes as f64 / GIB;
            }
        }
        0.0
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Ok(txt) = std::fs::read_to_string("/proc/meminfo") {
            for line in txt.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    if let Some(kib_str) = rest.split_whitespace().next() {
                        if let Ok(kib) = kib_str.parse::<u64>() {
                            return (kib as f64) / (1024.0 * 1024.0);
                        }
                    }
                }
            }
        }
        0.0
    }
}

fn run_capture(program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

fn is_integrated_gpu_name(name: &str) -> bool {
    let lo = name.to_ascii_lowercase();
    lo.contains("uhd graphics")
        || lo.contains("iris")
        || lo.contains("hd graphics")
        || lo.contains("radeon(tm) graphics")
        || lo.contains("780m")
        || lo.contains("760m")
        || lo.contains("890m")
        || lo.contains("880m")
        || lo.contains("8060s")
        || lo.contains("8050s")
        || lo.contains("vega 8")
        || lo.contains("vega 7")
        || lo.contains("apple")
}

pub fn detect_system_memory() -> SystemMemoryProfile {
    let ram_gib = detect_total_ram_gib();

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return SystemMemoryProfile {
            detected: true,
            ram_gib,
            vram_gib: ram_gib,
            gpu_name: "Apple Silicon".into(),
            unified: true,
        };
    }

    // 1. NVIDIA via nvidia-smi (exact MiB, supports multi-GPU summation)
    if let Some(out) = run_capture(
        "nvidia-smi",
        &["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"],
    ) {
        let mut total_mib = 0.0f64;
        let mut names = Vec::new();
        for line in out.lines() {
            let mut parts = line.split(',');
            let name = parts.next().unwrap_or("").trim();
            let mib_s = parts.next().unwrap_or("").trim();
            if let Ok(mib) = mib_s.parse::<f64>() {
                if mib > 0.0 {
                    total_mib += mib;
                    if !name.is_empty() {
                        names.push(name.to_string());
                    }
                }
            }
        }
        if total_mib > 0.0 {
            let gpu_name = if names.len() > 1 {
                format!("{}x {}", names.len(), names[0])
            } else {
                names.into_iter().next().unwrap_or_else(|| "NVIDIA GPU".into())
            };
            return SystemMemoryProfile {
                detected: true,
                ram_gib,
                vram_gib: total_mib / 1024.0,
                gpu_name,
                unified: false,
            };
        }
    }

    // 2. Windows fallback via Win32_VideoController (AMD / Intel / iGPU)
    #[cfg(windows)]
    {
        if let Some(out) = run_capture(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_VideoController | ForEach-Object { \"$($_.Name)|$($_.AdapterRAM)\" }",
            ],
        ) {
            let mut best_name = String::new();
            let mut best_vram_gib = 0.0f64;
            let mut best_unified = true;
            for line in out.lines() {
                let Some((name, ram_s)) = line.split_once('|') else {
                    continue;
                };
                let name = name.trim();
                let lo = name.to_ascii_lowercase();
                if name.is_empty()
                    || lo.contains("microsoft basic")
                    || lo.contains("parsec")
                    || lo.contains("vmware")
                    || lo.contains("virtualbox")
                    || lo.contains("citrix")
                {
                    continue;
                }
                let adapter_gib = ram_s.trim().parse::<u64>().unwrap_or(0) as f64 / GIB;
                let igpu = is_integrated_gpu_name(name) || adapter_gib < 1.5;
                if best_name.is_empty() || (!igpu && (best_unified || adapter_gib > best_vram_gib)) {
                    best_name = name.to_string();
                    best_vram_gib = if igpu { 0.0 } else { adapter_gib };
                    best_unified = igpu;
                }
            }
            if !best_name.is_empty() {
                return SystemMemoryProfile {
                    detected: true,
                    ram_gib,
                    vram_gib: best_vram_gib,
                    gpu_name: best_name,
                    unified: best_unified,
                };
            }
        }
    }

    // 3. Linux AMD/Intel DRM sysfs fallback
    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
            let mut best_vram = 0.0f64;
            for e in entries.flatten() {
                let p = e.path().join("device").join("mem_info_vram_total");
                if let Ok(s) = std::fs::read_to_string(p) {
                    if let Ok(bytes) = s.trim().parse::<u64>() {
                        let gib = bytes as f64 / GIB;
                        if gib > best_vram {
                            best_vram = gib;
                        }
                    }
                }
            }
            if best_vram >= 2.0 {
                return SystemMemoryProfile {
                    detected: true,
                    ram_gib,
                    vram_gib: best_vram,
                    gpu_name: "Discrete GPU".into(),
                    unified: false,
                };
            }
        }
    }

    SystemMemoryProfile {
        detected: true,
        ram_gib,
        vram_gib: 0.0,
        gpu_name: String::new(),
        unified: true,
    }
}

// ================================================================================================
// Exact & Heuristic Model Fit Evaluators
// ================================================================================================

/// Evaluates how well a Strata bundle (GPU-eligible weights + host-RAM PLE bytes) fits on `mem`.
pub fn assess_bundle_fit(
    gpu_bytes: u64,
    host_ram_bytes: u64,
    mem: &SystemMemoryProfile,
) -> FitAssessment {
    let total_bytes = gpu_bytes.saturating_add(host_ram_bytes);
    if !mem.detected || total_bytes == 0 {
        return FitAssessment {
            tier: FitTier::Unknown,
            est_total_gib: None,
            reason: "Waiting for hardware memory detection or file sizes.".into(),
            source: "unknown",
        };
    }

    let gpu_gib = gpu_bytes as f64 / GIB;
    let host_gib = host_ram_bytes as f64 / GIB;
    let total_gib = total_bytes as f64 / GIB;
    let needed_total = total_gib + WORK_KV_GIB;
    let usable_vram = mem.usable_vram_gib();
    let usable_ram = mem.usable_ram_gib();
    let usable_total = mem.usable_total_gib();

    if mem.unified {
        let tier = if needed_total <= usable_ram * 0.85 {
            FitTier::FitsVram
        } else if needed_total <= usable_ram {
            FitTier::HybridRam
        } else if needed_total <= usable_ram * 1.12 {
            FitTier::Tight
        } else {
            FitTier::TooLarge
        };
        return FitAssessment {
            tier,
            est_total_gib: Some(total_gib),
            reason: format!(
                "Needs ~{needed_total:.1} GiB ({total_gib:.1} GiB weights + {WORK_KV_GIB:.1} GiB KV/work) vs ~{usable_ram:.1} GiB usable unified/iGPU RAM"
            ),
            source: "exact LFS sizes",
        };
    }

    // Discrete GPU: check full VRAM residence first (when no large host-only PLE pushes us to RAM)
    let gpu_needed = gpu_gib + WORK_KV_GIB;
    if gpu_needed <= usable_vram && host_gib <= usable_ram {
        let (tier, mode_desc) = if host_gib < 0.25 {
            (
                FitTier::FitsVram,
                format!(
                    "Full GPU resident: ~{gpu_needed:.1} GiB fits in ~{usable_vram:.1} GiB usable VRAM"
                ),
            )
        } else {
            (
                FitTier::FitsVram,
                format!(
                    "GPU weights (~{gpu_needed:.1} GiB) fit in ~{usable_vram:.1} GiB VRAM + PLE ({host_gib:.1} GiB) in ~{usable_ram:.1} GiB RAM"
                ),
            )
        };
        return FitAssessment {
            tier,
            est_total_gib: Some(total_gib),
            reason: mode_desc,
            source: "exact LFS sizes",
        };
    }

    // Hybrid VRAM + RAM streaming (Strata's signature feature for MoE experts)
    if needed_total <= usable_total * 0.90 {
        return FitAssessment {
            tier: FitTier::HybridRam,
            est_total_gib: Some(total_gib),
            reason: format!(
                "Hybrid VRAM+RAM: ~{needed_total:.1} GiB fits in ~{usable_total:.1} GiB usable ({usable_vram:.1} VRAM + {usable_ram:.1} RAM)"
            ),
            source: "exact LFS sizes",
        };
    }
    if needed_total <= usable_total * 1.08 {
        return FitAssessment {
            tier: FitTier::Tight,
            est_total_gib: Some(total_gib),
            reason: format!(
                "Tight fit: ~{needed_total:.1} GiB vs ~{usable_total:.1} GiB usable VRAM+RAM (close other apps or use smaller context/quant)"
            ),
            source: "exact LFS sizes",
        };
    }

    FitAssessment {
        tier: FitTier::TooLarge,
        est_total_gib: Some(total_gib),
        reason: format!(
            "Exceeds memory: needs ~{needed_total:.1} GiB vs ~{usable_total:.1} GiB usable VRAM+RAM ({:.1} VRAM + {:.1} RAM)",
            mem.vram_gib, mem.ram_gib
        ),
        source: "exact LFS sizes",
    }
}

pub fn assess_file_fit(file_bytes: u64, is_host_ple: bool, mem: &SystemMemoryProfile) -> FitAssessment {
    if is_host_ple {
        assess_bundle_fit(0, file_bytes, mem)
    } else {
        assess_bundle_fit(file_bytes, 0, mem)
    }
}

/// Extracts optional VRAM / RAM requirement hints from a Hugging Face README.md model card.
pub fn extract_readme_memory_hints(readme: &str) -> Option<ReadmeMemoryHint> {
    let mut min_vram: Option<f64> = None;
    let mut min_ram: Option<f64> = None;

    for line in readme.lines().take(350) {
        let lo = line.to_ascii_lowercase();
        if !(lo.contains("gib") || lo.contains("gb")) {
            continue;
        }
        // Inspect Markdown table cells individually so file-size columns (e.g. `11.49 GB`)
        // aren't misattributed to a neighboring `12 GiB graphics card` or `64 GiB RAM` cell.
        for segment in lo.split('|') {
            if !(segment.contains("gib") || segment.contains("gb")) {
                continue;
            }
            let nums = extract_gb_numbers(segment);
            if nums.is_empty() {
                continue;
            }
            let mentions_vram =
                segment.contains("vram") || segment.contains("graphics card") || segment.contains("gpu");
            let without_vram = segment.replace("vram", "");
            let mentions_ram = without_vram.contains("ram") || without_vram.contains("unified");
            for n in nums {
                if !(4.0..=512.0).contains(&n) {
                    continue;
                }
                if mentions_vram && !mentions_ram {
                    min_vram = Some(min_vram.map(|m| m.min(n)).unwrap_or(n));
                } else if mentions_ram && !mentions_vram {
                    min_ram = Some(min_ram.map(|m| m.min(n)).unwrap_or(n));
                }
            }
        }
    }

    if min_vram.is_some() || min_ram.is_some() {
        Some(ReadmeMemoryHint {
            min_vram_gib: min_vram,
            min_ram_gib: min_ram,
        })
    } else {
        None
    }
}

fn extract_gb_numbers(lower_line: &str) -> Vec<f64> {
    let tokens: Vec<&str> = lower_line
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = Vec::new();
    for w in tokens.windows(2) {
        if w[1] == "gb" || w[1] == "gib" {
            if let Ok(v) = w[0].parse::<f64>() {
                out.push(v);
            }
        }
    }
    for tok in &tokens {
        if let Some(num) = tok.strip_suffix("gib").or_else(|| tok.strip_suffix("gb")) {
            if let Ok(v) = num.parse::<f64>() {
                out.push(v);
            }
        }
    }
    out
}

/// Parses parameter count in billions from a repo ID (e.g., `Qwen4-35B-A3B-Strata` -> `35.0`,
/// `NemoChonk-Nano-95B-A7B` -> `95.0`). Skips active-param tokens like `A3B` / `A7B`.
pub fn parse_params_billions_from_name(repo_id: &str) -> Option<f64> {
    let lower = repo_id.to_ascii_lowercase();
    let mut best: Option<f64> = None;
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '.') {
        if tok.starts_with('a') && tok.ends_with('b') {
            continue; // skip MoE active params like a3b, a7b
        }
        if let Some(num_s) = tok.strip_suffix('b') {
            if let Ok(val) = num_s.parse::<f64>() {
                if (0.5..=2000.0).contains(&val) {
                    best = Some(best.map(|b| b.max(val)).unwrap_or(val));
                }
            }
        }
    }
    best
}

fn estimate_bytes_per_param(repo_id: &str, tags: &[String]) -> f64 {
    let mut combined = repo_id.to_ascii_lowercase();
    for t in tags {
        combined.push(' ');
        combined.push_str(&t.to_ascii_lowercase());
    }
    if combined.contains("iq1") {
        0.24
    } else if combined.contains("q2") || combined.contains("iq2") {
        0.34
    } else if combined.contains("iq3") || combined.contains("q3") || combined.contains("compact") {
        0.44
    } else if combined.contains("q4")
        || combined.contains("iq4")
        || combined.contains("nvfp4")
        || combined.contains("fp4")
        || combined.contains("strata")
        || combined.contains("gguf")
    {
        0.56
    } else if combined.contains("q5") {
        0.68
    } else if combined.contains("q6") {
        0.82
    } else if combined.contains("q8") || combined.contains("fp8") {
        1.05
    } else {
        // Default quantized / mixed local assumption if tagged quantized, else FP16
        if combined.contains("quant") {
            0.56
        } else {
            2.0
        }
    }
}

/// Fast catalog-level fit estimate shown in the HF `REPOSITORIES` list before a repo is inspected.
/// Once a repo is inspected, exact LFS file sizes take over automatically.
pub fn estimate_repo_fit_heuristic(
    repo_id: &str,
    tags: &[String],
    safetensors_params: Option<u64>,
    mem: &SystemMemoryProfile,
) -> FitAssessment {
    if !mem.detected {
        return FitAssessment {
            tier: FitTier::Unknown,
            est_total_gib: None,
            reason: "Detecting system memory...".into(),
            source: "unknown",
        };
    }

    let lo = repo_id.to_ascii_lowercase();

    // Known Strata flagship packs whose names don't include a `NNB` parameter count
    if lo.contains("hy4-flash") {
        let mut a = assess_bundle_fit(8 * (1 << 30), 52 * (1 << 30), mem);
        a.source = "Strata pack estimate";
        a.reason = format!("Hy4-Flash SQ-64 baseline (~60 GiB total): {}", a.reason);
        return a;
    }
    if lo.contains("inkling-2-mini") {
        let mut a = assess_bundle_fit(11 * (1 << 30), 0, mem);
        a.source = "Strata pack estimate";
        a.reason = format!("Inkling 2 Mini SQ-10 baseline (~11 GiB): {}", a.reason);
        return a;
    }
    if lo.contains("qwen3.8-flash-next") || lo.contains("flash-next") {
        let mut a = assess_bundle_fit(12 * (1 << 30), 34 * (1 << 30), mem);
        a.source = "Strata pack estimate";
        a.reason = format!("Qwen3.8-Flash-Next Q2_0/IQ3 baseline (~46 GiB hybrid): {}", a.reason);
        return a;
    }

    let params_b = safetensors_params
        .filter(|&p| p >= 500_000_000)
        .map(|p| p as f64 / 1e9)
        .or_else(|| parse_params_billions_from_name(repo_id));

    let Some(b) = params_b else {
        return FitAssessment {
            tier: FitTier::Unknown,
            est_total_gib: None,
            reason: "Click repository to inspect exact file sizes and model card.".into(),
            source: "unknown",
        };
    };

    let bpp = estimate_bytes_per_param(repo_id, tags);
    let est_bytes = (b * 1e9 * bpp) as u64;
    let mut a = assess_bundle_fit(est_bytes, 0, mem);
    a.source = "param estimate";
    a.reason = format!("Est. ~{b:.0}B @ ~{bpp:.2} B/param: {}", a.reason);
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rtx_5060ti_64g() -> SystemMemoryProfile {
        SystemMemoryProfile {
            detected: true,
            ram_gib: 64.0,
            vram_gib: 16.0,
            gpu_name: "NVIDIA GeForce RTX 5060 Ti".into(),
            unified: false,
        }
    }

    fn igpu_32g() -> SystemMemoryProfile {
        SystemMemoryProfile {
            detected: true,
            ram_gib: 32.0,
            vram_gib: 0.0,
            gpu_name: "AMD Radeon 780M".into(),
            unified: true,
        }
    }

    fn small_8g_vram_16g_ram() -> SystemMemoryProfile {
        SystemMemoryProfile {
            detected: true,
            ram_gib: 16.0,
            vram_gib: 8.0,
            gpu_name: "RTX 4060".into(),
            unified: false,
        }
    }

    #[test]
    fn discrete_gpu_classifies_vram_hybrid_and_too_large() {
        let mem = rtx_5060ti_64g();
        // Compact 11.49 GB (.strata) + 11.5 GB PLE -> GPU weights fit in 16 GiB VRAM + PLE in 64 GiB RAM
        let compact = assess_bundle_fit(11_489_329_152, 11_520_226_288, &mem);
        assert_eq!(compact.tier, FitTier::FitsVram);

        // Balanced 22.64 GB + 21.76 GB PLE -> spills to Hybrid VRAM+RAM (44 GB < 73 GiB usable)
        let balanced = assess_bundle_fit(22_636_199_936, 21_760_423_792, &mem);
        assert_eq!(balanced.tier, FitTier::HybridRam);

        // Huge 110 GiB model -> TooLarge for 16+64 GiB
        let huge = assess_bundle_fit(110 * (1u64 << 30), 0, &mem);
        assert_eq!(huge.tier, FitTier::TooLarge);
    }

    #[test]
    fn unified_igpu_uses_ram_pool() {
        let mem = igpu_32g();
        let small = assess_bundle_fit(12 * (1u64 << 30), 0, &mem);
        assert_eq!(small.tier, FitTier::FitsVram);

        let large = assess_bundle_fit(40 * (1u64 << 30), 0, &mem);
        assert_eq!(large.tier, FitTier::TooLarge);
    }

    #[test]
    fn extracts_readme_hints_and_parses_param_counts() {
        let md = "| Compact | 11.49 GB | 12 GiB graphics card |\n| SQ-64 | 64 GiB RAM | 8 GiB VRAM |";
        let hint = extract_readme_memory_hints(md).expect("parsed hint");
        assert_eq!(hint.min_vram_gib, Some(8.0));
        assert_eq!(hint.min_ram_gib, Some(64.0));

        assert_eq!(
            parse_params_billions_from_name("strata-engine/Qwen4-35B-A3B-Strata"),
            Some(35.0)
        );
        assert_eq!(
            parse_params_billions_from_name("strata-engine/NemoChonk-Nano-95B-A7B-Preview-Strata"),
            Some(95.0)
        );

        let small_pc = small_8g_vram_16g_ram();
        let fit_95b = estimate_repo_fit_heuristic(
            "strata-engine/NemoChonk-Nano-95B-A7B-Preview-Strata",
            &["strata".into()],
            None,
            &small_pc,
        );
        assert_eq!(fit_95b.tier, FitTier::TooLarge);
    }

    #[test]
    fn live_host_memory_detection_reports_nonzero_ram() {
        let mem = detect_system_memory();
        assert!(mem.detected);
        assert!(mem.ram_gib > 1.0, "expected >1 GiB RAM, got {}", mem.ram_gib);
        println!("Live detected memory: {}", mem.summary_label());
    }
}
