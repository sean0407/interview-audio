//! Another project can use the crate as it is: tests/consumer is one.

use std::path::Path;
use std::process::Command;

#[test]
fn another_project_builds_with_it_and_runs_a_session() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let project = here.join("tests/consumer");
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("consumer");
    // The same versions as here, which are on this computer already.
    std::fs::copy(here.join("Cargo.lock"), project.join("Cargo.lock")).unwrap();
    let o = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--manifest-path"])
        .arg(project.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .env_remove("CARGO_BUILD_TARGET")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let built = target.join("debug");
    let o = Command::new(built.join(format!("consumer{}", std::env::consts::EXE_SUFFIX))).output().unwrap();
    let said = String::from_utf8_lossy(&o.stdout).replace('\r', "");
    assert!(o.status.success(), "{}{said}{}", o.status, String::from_utf8_lossy(&o.stderr));
    let mut lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.pop(), Some("stopped"));
    lines.sort();
    assert_eq!(lines, ["Mine: I write software", "Theirs: tell me about yourself"]);
    // The app has to put the recognition's program into its bundle: the build
    // leaves it beside the app's own.
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        let helper = built.join("interview-transcriber");
        let mode = std::fs::metadata(&helper).unwrap_or_else(|e| panic!("{}: {e}", helper.display())).permissions().mode();
        assert!(mode & 0o111 != 0, "not a program: {mode:o}");
    }
}
