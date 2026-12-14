use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=resources/rust_helper.rc");
    println!("cargo:rerun-if-changed=resources/app.ico");

    if env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let manifest_path = manifest_dir
        .join("app.manifest")
        .canonicalize()
        .expect("app.manifest must exist");

    // Strip Windows UNC prefix \\?\ if present so link.exe /MANIFESTINPUT parses cleanly.
    let manifest_str = manifest_path.to_string_lossy();
    let clean_manifest = manifest_str.strip_prefix(r"\\?\").unwrap_or(&manifest_str);

    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{clean_manifest}");

    if let Some(rc_exe) = find_rc_exe() {
        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
        let res_path = out_dir.join("rust_helper.res");
        let rc_path = manifest_dir.join("resources").join("rust_helper.rc");

        let status = Command::new(&rc_exe)
            .arg("/nologo")
            .arg("/fo")
            .arg(&res_path)
            .arg(&rc_path)
            .status()
            .expect("failed to execute rc.exe");

        assert!(status.success(), "rc.exe failed to compile rust_helper.rc");
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    } else if env::var("PROFILE").as_deref() == Ok("release") {
        panic!("rc.exe not found; ensure Windows SDK / MSVC dev environment is active");
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let Ok(entries) = std::fs::read_dir(kits_bin) else {
        return None;
    };

    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|d| d.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions.reverse();

    for ver in versions {
        let candidate = ver.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
