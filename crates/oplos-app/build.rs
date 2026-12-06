use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    slint_build::compile("ui/main.slint").expect("gagal kompilasi Slint UI");

    let ico = Path::new("../../assets/oplos.ico");
    println!("cargo:rerun-if-changed=../../assets/oplos.ico");
    if ico.exists() {
        if let Some(rc_exe) = find_rc_exe() {
            let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
            let rc_file = out_dir.join("oplos.rc");
            let res_file = out_dir.join("oplos.res");
            let ico_abs = fs::canonicalize(ico).unwrap_or_else(|_| ico.to_path_buf());
            let ico_str = ico_abs.to_string_lossy().replace('\\', "/");
            let _ = fs::write(&rc_file, format!("1 ICON \"{ico_str}\"\n"));
            if let Ok(status) = Command::new(rc_exe)
                .args(["/fo", &res_file.to_string_lossy(), &rc_file.to_string_lossy()])
                .status()
            {
                if status.success() && res_file.exists() {
                    println!("cargo:rustc-link-arg={}", res_file.display());
                }
            }
        }
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if !kits.exists() {
        return None;
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(kits)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    dirs.sort();
    dirs.pop()
}
