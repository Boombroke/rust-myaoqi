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
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    // Deeply nested AVM2 calls have large unoptimized Rust frames. Reserve
    // virtual stack space for the winit thread without committing it upfront.
    if env::var("PROFILE").as_deref() == Ok("debug") {
        match target_env.as_str() {
            "gnu" => println!("cargo:rustc-link-arg-bins=-Wl,--stack,33554432"),
            "msvc" => println!("cargo:rustc-link-arg-bins=/STACK:33554432"),
            _ => {}
        }
    }

    // Prefer windres next to CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER / workspace winlibs, then PATH.
    let windres = find_tool(&manifest_dir, "windres.exe", "windres");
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
            // Suppress MinGW/WinLibs GCC's auto-linked `default-manifest.o` (which otherwise
            // collides with our custom RT_MANIFEST and triggers `.rsrc merge failure`) by
            // placing an empty `default-manifest.o` in OUT_DIR and prepending `-B<OUT_DIR>`.
            if target_env == "gnu" {
                let empty_c = out_dir.join("aoqi_empty_manifest.c");
                let shadow_obj = out_dir.join("default-manifest.o");
                let _ = std::fs::write(&empty_c, "/* shadow winlibs default-manifest.o */\n");
                let gcc = find_tool(&manifest_dir, "gcc.exe", "gcc");
                if let Ok(gs) = Command::new(&gcc)
                    .args([
                        "-c",
                        empty_c.to_str().unwrap(),
                        "-o",
                        shadow_obj.to_str().unwrap(),
                    ])
                    .status()
                {
                    if gs.success() {
                        println!("cargo:rustc-link-arg-bins=-B{}", out_dir.display());
                    }
                }
            }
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

fn find_tool(manifest_dir: &PathBuf, win_exe: &str, fallback: &str) -> PathBuf {
    if let Ok(linker) = env::var("CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER") {
        let p = PathBuf::from(linker);
        if let Some(dir) = p.parent() {
            let cand = dir.join(win_exe);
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
            .join(win_exe);
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from(fallback)
}
