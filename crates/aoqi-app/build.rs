use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=aoqi.rc");
    println!("cargo:rerun-if-changed=aoqi.manifest");
    println!("cargo:rerun-if-changed=assets/aoqi_pura.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = manifest_dir.join("aoqi.rc");
    let res_obj = out_dir.join("aoqi_res.o");

    // Prefer windres next to CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER / workspace winlibs, then PATH.
    let windres = find_windres(&manifest_dir);
    let status = Command::new(&windres)
        .current_dir(&manifest_dir)
        .args([
            "-I",
            manifest_dir.to_str().unwrap_or("."),
            "-i",
            rc_path.to_str().unwrap(),
            "-O",
            "coff",
            "-o",
            res_obj.to_str().unwrap(),
        ])
        .status();

    match status {
        Ok(s) if s.success() => {
            // Link Win32 icon, Win11 manifest, and VERSIONINFO directly into all binaries in aoqi-app.
            println!("cargo:rustc-link-arg-bins={}", res_obj.display());
        }
        Ok(s) => {
            panic!("windres ({}) exited with status {s}", windres.display());
        }
        Err(err) => {
            println!(
                "cargo:warning=windres ({}) unavailable ({err}); skipping embedded Win32 icon/manifest resource",
                windres.display()
            );
        }
    }
}

fn find_windres(manifest_dir: &PathBuf) -> PathBuf {
    if let Ok(linker) = env::var("CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER") {
        let p = PathBuf::from(linker);
        if let Some(dir) = p.parent() {
            let cand = dir.join("windres.exe");
            if cand.is_file() {
                return cand;
            }
        }
    }
    if let Some(ws_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        let cand = ws_root
            .join("tools")
            .join("winlibs")
            .join("mingw64")
            .join("bin")
            .join("windres.exe");
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from("windres")
}
