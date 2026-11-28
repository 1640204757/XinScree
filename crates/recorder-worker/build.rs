use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn copy_runtime_dlls(bin_dir: &Path, dest_dir: &Path) {
    if !bin_dir.is_dir() {
        return;
    }
    let _ = fs::create_dir_all(dest_dir);
    let Ok(entries) = fs::read_dir(bin_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dll = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("dll"))
            .unwrap_or(false);
        if is_dll {
            if let Some(name) = path.file_name() {
                let target = dest_dir.join(name);
                let should_copy = match (fs::metadata(&path), fs::metadata(&target)) {
                    (Ok(src_m), Ok(dst_m)) => src_m.len() != dst_m.len(),
                    (Ok(_), Err(_)) => true,
                    _ => false,
                };
                if should_copy {
                    let _ = fs::copy(&path, &target);
                }
            }
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root");
    let ffmpeg_root = env::var_os("XINSCREEN_FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("vendor").join("ffmpeg-lgpl"));

    let include_dir = ffmpeg_root.join("include");
    let lib_dir = ffmpeg_root.join("lib");
    let bin_dir = ffmpeg_root.join("bin");

    println!("cargo:rerun-if-changed=csrc/mux_bridge.c");
    println!("cargo:rerun-if-env-changed=XINSCREEN_FFMPEG_DIR");

    if !include_dir.join("libavformat").join("avformat.h").is_file() {
        panic!(
            "FFmpeg LGPL headers not found at {}. Run .\\scripts\\fetch-ffmpeg-lgpl.ps1 first.",
            ffmpeg_root.display()
        );
    }

    cc::Build::new()
        .file("csrc/mux_bridge.c")
        .include(&include_dir)
        .warnings(true)
        .compile("xinscreen_mux_bridge");

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=dylib=avformat");
    println!("cargo:rustc-link-lib=dylib=avcodec");
    println!("cargo:rustc-link-lib=dylib=avutil");

    // Copy FFmpeg shared DLLs to target/<profile> and target/<profile>/deps for `cargo run`/`cargo test`.
    if let Ok(out_dir) = env::var("OUT_DIR") {
        let out_path = PathBuf::from(out_dir);
        if let Some(profile_dir) = out_path.ancestors().nth(3) {
            copy_runtime_dlls(&bin_dir, profile_dir);
            copy_runtime_dlls(&bin_dir, &profile_dir.join("deps"));
        }
    }
}
