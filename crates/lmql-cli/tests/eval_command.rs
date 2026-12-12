//! `lmstore eval`: scorer listing, custom scorers and argument errors.

use std::process::Command;

fn lmstore(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_lmstore"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn lists_builtin_and_custom_scorers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("short.rhai"),
        r#"fn info() { #{ description: "short answers", threshold: 0.5 } }
           fn score(span) { if span.output.len() < 400 { 1.0 } else { 0.0 } }"#,
    )
    .unwrap();
    let scorers = dir.path().to_str().unwrap();
    let (ok, out, err) = lmstore(&["eval", "--list", "--scorers", scorers]);
    assert!(ok, "{err}");
    for name in [
        "length",
        "relevance",
        "safety",
        "coherence",
        "errors",
        "latency",
        "short",
    ] {
        assert!(out.contains(name), "{name} missing from {out}");
    }

    let (ok, out, _) = lmstore(&["eval", "--list", "--no-builtin", "--scorers", scorers]);
    assert!(ok);
    assert!(out.contains("short answers") && !out.contains("relevance"));
}

#[test]
fn reports_bad_arguments() {
    let (ok, _, err) = lmstore(&["eval", "--list", "--only", "nope"]);
    assert!(!ok);
    assert!(err.contains("no scorer named \"nope\""), "{err}");

    let (ok, _, err) = lmstore(&["eval", "--list", "--no-builtin"]);
    assert!(!ok);
    assert!(err.contains("no scorers"), "{err}");

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("broken.rhai"), "fn nothing() {}").unwrap();
    let (ok, _, err) = lmstore(&["eval", "--list", "--scorers", dir.path().to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("score(span)"), "{err}");

    let missing = dir.path().join("no-data");
    let (ok, _, err) = lmstore(&["eval", "--data-dir", missing.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("Data directory not found"), "{err}");
}
