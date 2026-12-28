use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let obj_path = out_dir.join("macos_fastfs.o");
    let lib_path = out_dir.join("libmacos_fastfs.a");

    let deploy_target = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "14.0".to_string());
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "aarch64".to_string());

    let mut cmd = Command::new("clang");
    cmd.args([
        "-O3",
        "-Wall",
        "-Wextra",
        &format!("-mmacosx-version-min={}", deploy_target),
    ]);
    // Clang otherwise compiles the C scanner for the build host, even
    // when Cargo was explicitly asked to exercise the other implementation.
    if target_arch == "aarch64" {
        cmd.args(["-arch", "arm64", "-mcpu=apple-m1"]);
    } else if target_arch == "x86_64" {
        cmd.args(["-arch", "x86_64", "-march=x86-64-v3"]);
    }
    let status = cmd
        .args(["-c", "src/macos_fastfs.c", "-o"])
        .arg(&obj_path)
        .status()
        .expect("Failed to invoke clang for macos_fastfs.c");
    assert!(status.success(), "clang failed compiling macos_fastfs.c");

    let ar_status = Command::new("ar")
        .args(["crs"])
        .arg(&lib_path)
        .arg(&obj_path)
        .status()
        .expect("Failed to archive libmacos_fastfs.a");
    assert!(ar_status.success(), "ar failed creating libmacos_fastfs.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=macos_fastfs");
    println!("cargo:rustc-link-lib=framework=IOKit");
    println!("cargo:rustc-link-lib=framework=CoreFoundation");
    println!("cargo:rustc-link-lib=framework=CoreServices");
    println!("cargo:rustc-link-lib=framework=Accelerate");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    println!("cargo:rerun-if-changed=src/macos_fastfs.c");
    println!("cargo:rerun-if-changed=include/byteward_core.h");
    println!("cargo:rerun-if-changed=models/decision_model_v2.json");
}
