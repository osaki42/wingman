use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/observer.m");
    println!("cargo:rerun-if-changed=src/live.inc");
    println!("cargo:rerun-if-changed=src/ws.m");
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "macos" {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        _ => panic!("unsupported Mac architecture"),
    };
    for name in ["observer", "ws"] {
        assert!(Command::new("xcrun")
            .args(["clang", "-arch", arch, "-fobjc-arc", "-fblocks", "-c", &format!("src/{name}.m"), "-o"])
            .arg(out.join(format!("{name}.o"))).status().unwrap().success());
    }
    assert!(Command::new("xcrun").args(["ar", "rcs"])
        .arg(out.join("libwingobserve.a")).arg(out.join("observer.o")).arg(out.join("ws.o")).status().unwrap().success());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=wingobserve");
    println!("cargo:rustc-link-lib=framework=ScreenCaptureKit");
    println!("cargo:rustc-link-lib=framework=CoreMedia");
    println!("cargo:rustc-link-lib=framework=CoreImage");
    println!("cargo:rustc-link-lib=framework=ApplicationServices");
}
