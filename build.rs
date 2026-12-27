//! On macOS: compiles the program for Apple's speech recognition, which only has
//! a Swift interface. From OpenIV (MIT OR Apache-2.0).

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mac/transcriber.swift");
    println!("cargo:rerun-if-changed={}", source.display());
    let arch = if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") { "x86_64" } else { "arm64" };
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("interview-transcriber");
    let ok = Command::new("xcrun")
        .args(["swiftc", "-O", "-parse-as-library", "-target", &format!("{arch}-apple-macosx26.0"), "-o"])
        .arg(&out)
        .arg(&source)
        .status()
        .expect("swiftc, from the Xcode Command Line Tools");
    assert!(ok.success(), "src/mac/transcriber.swift doesn't compile");
    println!("cargo:rustc-env=INTERVIEW_TRANSCRIBER={}", out.display());
    // Beside the app's own program, where it is looked for first. OUT_DIR is
    // somewhere in target/PROFILE/build.
    let build = out.ancestors().find(|p| p.file_name().is_some_and(|n| n == "build")).expect("a build folder");
    let beside = build.with_file_name("interview-transcriber");
    // Not over one that runs: macOS would end it.
    let new = beside.with_extension("new");
    std::fs::copy(&out, &new).and_then(|_| std::fs::rename(&new, &beside)).expect("copy the transcriber");
}
