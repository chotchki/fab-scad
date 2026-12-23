//! `fab render --engine scad-rs` prints the evaluation console to stderr.
//!
//! A statement-position `assert` reports `ERROR:` and halts, and the geometry built before it still
//! exports (L.5.8, the OpenSCAD binary does the same and exits 0). The command used to drop the
//! console, so that run exited 0 with a short part and nothing on either stream.

use std::path::Path;
use std::process::{Command, Output};

fn render(dir: &Path, source: &str) -> Output {
    let scad = dir.join("m.scad");
    std::fs::write(&scad, source).expect("write the model");
    Command::new(env!("CARGO_BIN_EXE_fab"))
        .args(["render", "--engine", "scad-rs"])
        .arg(&scad)
        .arg("--out")
        .arg(dir.join("m.stl"))
        .current_dir(dir)
        .output()
        .expect("run fab")
}

#[test]
fn a_module_level_assert_is_reported_on_a_run_that_still_exports() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = render(
        dir.path(),
        "echo(\"before\");\ncube(2);\nmodule m() { assert(false, \"boom\"); cube(50); }\nm();\ncube(60);\n",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "exit {:?}\n{stderr}", out.status);
    // Only the cube ahead of the assert survives: 2³, neither the 50 inside `m` nor the 60 after it.
    assert!(stdout.contains("vol 8.000"), "{stdout}");
    assert!(stderr.contains("ECHO: \"before\""), "{stderr}");
    assert!(stderr.contains("ERROR: assertion failed: boom"), "{stderr}");
}

#[test]
fn a_failed_run_prints_what_it_echoed_before_the_fault() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = render(
        dir.path(),
        // Both are ASSIGNMENTS, which run ahead of any statement: an `echo("before");` statement
        // would sit behind the fault here and never print, in the OpenSCAD binary too.
        "a = echo(\"before\") 1;\nx = assert(false, \"boom\");\ncube(2);\n",
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a top-level fault must fail the command\n{stderr}"
    );
    assert!(stderr.contains("ECHO: \"before\""), "{stderr}");
    assert!(stderr.contains("assertion failed: boom"), "{stderr}");
    assert!(!dir.path().join("m.stl").exists(), "nothing exports");
}
