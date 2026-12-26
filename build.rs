use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/render.m");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("PaperShiftRender");
    let status = Command::new("xcrun")
        .args([
            "clang",
            "-fobjc-arc",
            "-Os",
            "-Wall",
            "-Werror",
            "-framework",
            "AppKit",
            "-framework",
            "PDFKit",
            "-framework",
            "WebKit",
            "src/render.m",
            "-o",
        ])
        .arg(&output)
        .status()
        .expect("Install the Xcode command line tools");
    assert!(status.success(), "macOS renderer compilation failed");
}
