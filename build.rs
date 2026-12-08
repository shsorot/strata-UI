#[path = "src/icon_art.rs"]
mod icon_art;

fn main() {
    println!("cargo:rerun-if-changed=src/icon_art.rs");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = out_dir.join("strata-ui.ico");
    let rc_path = out_dir.join("strata-ui.rc");
    let res_path = out_dir.join("strata-ui.res");

    let ico_bytes = icon_art::encode_ico(&[16, 24, 32, 48, 64, 128, 256]);
    std::fs::write(&ico_path, ico_bytes).expect("write strata-ui.ico");
    std::fs::write(&rc_path, "1 ICON \"strata-ui.ico\"\r\n").expect("write strata-ui.rc");

    if let Some(rc_exe) = find_rc_exe() {
        let status = std::process::Command::new(&rc_exe)
            .current_dir(&out_dir)
            .args(["/nologo", "/fo"])
            .arg(&res_path)
            .arg(&rc_path)
            .status();
        if matches!(status, Ok(s) if s.success()) && res_path.exists() {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
            return;
        }
    }
    println!("cargo:warning=Windows rc.exe not found; exe icon resource skipped (runtime window icon still active).");
}

fn find_rc_exe() -> Option<std::path::PathBuf> {
    if std::process::Command::new("rc.exe")
        .arg("/?")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
    {
        return Some(std::path::PathBuf::from("rc.exe"));
    }

    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };

    let kits_bin = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<std::path::PathBuf> = std::fs::read_dir(kits_bin)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join(arch).join("rc.exe").exists())
        .collect();
    versions.sort();
    versions.pop().map(|v| v.join(arch).join("rc.exe"))
}
