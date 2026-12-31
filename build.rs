//! Compiles `android/BebirdWifiHelper.java` into a tiny DEX file in `$OUT_DIR` when building
//! for Android so `src/android.rs` can load it via `InMemoryDexClassLoader`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.svg");
    println!("cargo:rerun-if-changed=android/res/mipmap-xxxhdpi/ic_launcher.png");
    println!("cargo:rerun-if-changed=android/BebirdWifiHelper.java");
    println!("cargo:rerun-if-env-changed=ANDROID_HOME");
    println!("cargo:rerun-if-env-changed=ANDROID_SDK_ROOT");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR set"));
    prepare_app_icon(&out_dir);

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }

    let sdk = find_android_sdk()
        .expect("ANDROID_HOME or ANDROID_SDK_ROOT with platforms/ and build-tools/");
    let android_jar = find_android_jar(&sdk).expect("android.jar inside $ANDROID_HOME/platforms/");
    let d8_bin = find_d8(&sdk).expect("d8 tool inside $ANDROID_HOME/build-tools/");

    let classes_dir = out_dir.join("java_classes");
    let dex_dir = out_dir.join("dex_out");
    let _ = fs::remove_dir_all(&classes_dir);
    let _ = fs::remove_dir_all(&dex_dir);
    fs::create_dir_all(&classes_dir).expect("create java_classes dir");
    fs::create_dir_all(&dex_dir).expect("create dex_out dir");

    let status = Command::new("javac")
        .args([
            "-source",
            "8",
            "-target",
            "8",
            "-classpath",
            android_jar.to_str().expect("utf8 android.jar"),
            "-d",
            classes_dir.to_str().expect("utf8 classes_dir"),
            "android/BebirdWifiHelper.java",
        ])
        .status()
        .expect("failed to invoke javac");
    assert!(
        status.success(),
        "javac failed compiling BebirdWifiHelper.java"
    );

    let mut class_files = Vec::new();
    collect_class_files(&classes_dir, &mut class_files);
    assert!(!class_files.is_empty(), "javac produced no .class files");

    let mut d8_cmd = Command::new(&d8_bin);
    d8_cmd
        .arg("--min-api")
        .arg("29")
        .arg("--lib")
        .arg(&android_jar)
        .arg("--output")
        .arg(&dex_dir);
    for cf in &class_files {
        d8_cmd.arg(cf);
    }
    let d8_status = d8_cmd.status().expect("failed to invoke d8");
    assert!(
        d8_status.success(),
        "d8 failed converting BebirdWifiHelper to DEX"
    );

    let built_dex = dex_dir.join("classes.dex");
    let final_dex = out_dir.join("bebird_wifi_helper.dex");
    fs::copy(&built_dex, &final_dex).expect("copy classes.dex to bebird_wifi_helper.dex");
}

/// Rasterizes `assets/icon.svg` into `$OUT_DIR/app_icon.png` via `rsvg-convert` when available,
/// falling back to the pre-rendered `android/res/mipmap-xxxhdpi/ic_launcher.png`.
fn prepare_app_icon(out_dir: &Path) {
    let dest = out_dir.join("app_icon.png");
    let rendered = Command::new("rsvg-convert")
        .args(["-w", "256", "-h", "256", "assets/icon.svg", "-o"])
        .arg(&dest)
        .status()
        .is_ok_and(|s| s.success());
    if !rendered {
        fs::copy("android/res/mipmap-xxxhdpi/ic_launcher.png", &dest)
            .expect("copy fallback app icon PNG");
    }
}

fn find_android_sdk() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(p) = env::var("ANDROID_HOME") {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(p) = env::var("ANDROID_SDK_ROOT") {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(home) = env::var("HOME") {
        candidates.push(PathBuf::from(&home).join(".android/sdk"));
        candidates.push(PathBuf::from(&home).join("Android/Sdk"));
    }
    candidates
        .into_iter()
        .find(|p| p.join("platforms").is_dir() && p.join("build-tools").is_dir())
}

fn find_android_jar(sdk: &Path) -> Option<PathBuf> {
    let mut entries: Vec<_> = fs::read_dir(sdk.join("platforms"))
        .ok()?
        .flatten()
        .map(|e| e.path().join("android.jar"))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    entries.pop()
}

fn find_d8(sdk: &Path) -> Option<PathBuf> {
    let mut entries: Vec<_> = fs::read_dir(sdk.join("build-tools"))
        .ok()?
        .flatten()
        .map(|e| e.path().join("d8"))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    entries.pop()
}

fn collect_class_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_class_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("class") {
                out.push(path);
            }
        }
    }
}
