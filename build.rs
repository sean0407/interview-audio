//! On macOS: compiles the program for Apple's speech recognition, which only has
//! a Swift interface. From OpenIV (MIT OR Apache-2.0).
//! On Windows with the feature `local`: checks the library that is linked.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() && std::env::var_os("CARGO_FEATURE_LOCAL").is_some() {
        if let Err(e) = library::check() {
            println!("cargo:error=the feature `local`: {e}. How to build with it is in bench/windows/README.md");
            std::process::exit(1);
        }
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mac/transcriber.swift");
    println!("cargo:rerun-if-changed={}", source.display());
    let arch = if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") { "x86_64" } else { "arm64" };
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("interview-transcriber");
    // With a model that is stuck, for a test.
    let testing: &[&str] = if std::env::var("PROFILE").as_deref() == Ok("debug") { &["-D", "TESTING"] } else { &[] };
    let ok = Command::new("xcrun")
        .arg("swiftc")
        .args(testing)
        .args(["-O", "-parse-as-library", "-target", &format!("{arch}-apple-macosx26.0"), "-o"])
        .arg(&out)
        .arg(&source)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let sdk = Command::new("xcrun").args(["--sdk", "macosx", "--show-sdk-version"]).output().ok().filter(|o| o.status.success());
        let sdk = sdk.map_or("none was found".into(), |o| format!("this is {}", String::from_utf8_lossy(&o.stdout).trim()));
        println!("cargo:error=src/mac/transcriber.swift needs the macOS 26 SDK or later to compile ({sdk}). It comes with Xcode 26 or its Command Line Tools: `xcode-select --install`, then `xcode-select -p` tells which are used.");
        std::process::exit(1);
    }
    println!("cargo:rustc-env=INTERVIEW_TRANSCRIBER={}", out.display());
    // Beside the app's own program, where it is looked for first. OUT_DIR is
    // somewhere in target/PROFILE/build.
    let build = out.ancestors().find(|p| p.file_name().is_some_and(|n| n == "build")).expect("a build folder");
    let beside = build.with_file_name("interview-transcriber");
    // Not over one that runs: macOS would end it.
    let new = beside.with_extension("new");
    std::fs::copy(&out, &new).and_then(|_| std::fs::rename(&new, &beside)).expect("copy the transcriber");
}

#[cfg(not(all(windows, feature = "local")))]
mod library {
    pub fn check() -> Result<(), String> {
        Err("it can only be built on Windows".into())
    }
}

/// sherpa-onnx-sys, which is built before this, links whatever it finds and
/// fetches what it doesn't, without a look at it. So its result is checked here,
/// file by file: a build with anything else ends.
#[cfg(all(windows, feature = "local"))]
mod library {
    use std::path::{Path, PathBuf};

    use sha2::{Digest, Sha256};

    const NAME: &str = "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-lib";
    const ARCHIVE: &str = "895a0160132486804490370626028fc97eac9c2fa3fcf6284b838ebbe4d15050";
    const FILES: [(&str, &str); 7] = [
        ("onnxruntime.dll", "7f66f939a881baf4f46a2216496798edf4a1429878b646d12674aa62f27d8a25"),
        ("onnxruntime.lib", "b9fc3cd678257d88a111b0773ede4bfceaf0fe95daab4379f2b2b37348a68781"),
        ("onnxruntime_providers_shared.dll", "551d0e1fe4c227d8542314ba718d52f4379e0c7bfe729a37c59833a884e27b4d"),
        ("sherpa-onnx-c-api.dll", "31e8f5556639c8688dee865499f7684f40751bf4b7ffbc506bfdd5d1181991e4"),
        ("sherpa-onnx-c-api.lib", "083bfed40e39b9ba9809c74a0d37101af0727875135624e3af8495a39e333cba"),
        ("sherpa-onnx-cxx-api.dll", "2d5fe0c4ce08d9ef5d605580fa59d0a0bc0cb1b504ab1b65d50b2ab3efe98cee"),
        ("sherpa-onnx-cxx-api.lib", "d825e3b737d0a81a63495c6373d998268c3a3af5d7b0fc5abeb97add789ab6f9"),
    ];

    pub fn check() -> Result<(), String> {
        println!("cargo:rerun-if-env-changed=SHERPA_ONNX_LIB_DIR");
        println!("cargo:rerun-if-env-changed=SHERPA_ONNX_ARCHIVE_DIR");
        println!("cargo:rerun-if-env-changed=CARGO_TARGET_DIR");
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("x86_64") {
            return Err("there is a library for x64 only".into());
        }
        if std::env::var_os("SHERPA_ONNX_LIB_DIR").is_some() {
            return Err("SHERPA_ONNX_LIB_DIR is set, and what is there is not checked: use SHERPA_ONNX_ARCHIVE_DIR".into());
        }
        let from = std::env::var_os("SHERPA_ONNX_ARCHIVE_DIR").ok_or(format!("SHERPA_ONNX_ARCHIVE_DIR must name the folder with {NAME}.tar.bz2"))?;
        same(&Path::new(&from).join(format!("{NAME}.tar.bz2")), ARCHIVE)?;
        // Where sherpa-onnx-sys unpacks it, or finds it from an earlier build.
        let out = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("no OUT_DIR")?);
        let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).or_else(|| Some(above(&out, "target")?.into())).ok_or("this build's target folder isn't called `target`: set CARGO_TARGET_DIR")?;
        let unpacked = target.join("sherpa-onnx-prebuilt").join(NAME).join("lib");
        println!("cargo:rerun-if-changed={}", unpacked.display());
        FILES.iter().try_for_each(|(name, sha256)| same(&unpacked.join(name), sha256))?;
        for f in std::fs::read_dir(&unpacked).map_err(|e| format!("{}: {e}", unpacked.display()))?.flatten() {
            let name = f.file_name().to_string_lossy().to_lowercase();
            if (name.ends_with(".dll") || name.ends_with(".lib")) && FILES.iter().all(|k| k.0 != name) {
                return Err(format!("{} doesn't belong there", f.path().display()));
            }
        }
        // The copies beside the programs, which an app takes along.
        let build = above(&out, "build").ok_or("no build folder")?;
        let beside = build.parent().ok_or("no folder of the profile")?;
        for (name, sha256) in FILES.iter().filter(|f| f.0.ends_with(".dll")) {
            for copy in [beside.join(name), beside.join("examples").join(name)] {
                if copy.exists() {
                    same(&copy, sha256)?;
                }
            }
        }
        Ok(())
    }

    fn above<'a>(path: &'a Path, name: &str) -> Option<&'a Path> {
        path.ancestors().find(|p| p.file_name().is_some_and(|n| n == name))
    }

    fn same(path: &Path, sha256: &str) -> Result<(), String> {
        println!("cargo:rerun-if-changed={}", path.display());
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let own: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if own == sha256 { Ok(()) } else { Err(format!("{} is not the one of sherpa-onnx's release: its SHA-256 is {own}", path.display())) }
    }
}
