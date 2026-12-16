//! End-to-end tests that run the real `dimmscope` binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn dimmscope(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dimmscope"))
        .args(args)
        .output()
        .expect("failed to start dimmscope")
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn path_str(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn version_and_help() {
    let o = dimmscope(&["version"]);
    assert_eq!(code(&o), 0);
    assert!(stdout(&o).starts_with("dimmscope "));
    assert_eq!(code(&dimmscope(&["--help"])), 0);
    assert_eq!(code(&dimmscope(&["run", "--help"])), 0);
}

#[test]
fn info_and_patterns() {
    let o = dimmscope(&["info"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(stdout(&o).contains("CPU:"));
    let o = dimmscope(&["info", "--json"]);
    assert_eq!(code(&o), 0);
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert!(v["logical_cpus"].as_u64().unwrap() >= 1);
    let o = dimmscope(&["patterns"]);
    assert!(stdout(&o).contains("march-c-"));
    assert!(stdout(&o).contains("bit-rotation"));
}

#[test]
fn run_writes_every_report_format() {
    let dir = tempfile::tempdir().unwrap();
    for fmt in ["json", "html", "text"] {
        let out = dir.path().join(format!("report.{fmt}"));
        let o = dimmscope(&[
            "run",
            "--size",
            "2M",
            "--pattern",
            "march-c-,checkerboard",
            "--threads",
            "2",
            "--no-lock",
            "--report",
            fmt,
            "--output",
            path_str(&out),
            "--quiet",
        ]);
        assert_eq!(code(&o), 0, "{fmt}: {}", stderr(&o));
        let text = std::fs::read_to_string(&out).unwrap();
        match fmt {
            "json" => {
                let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(v["result"]["overall_passed"], true);
                assert_eq!(v["result"]["patterns_run"], 2);
                assert_eq!(v["result"]["memory_size_bytes"], 2 * 1024 * 1024);
                assert_eq!(v["settings"]["threads"], 2);
                assert_eq!(v["analysis"]["verdict"], "pass");
                assert_eq!(v["schema_version"], 2);
            }
            "html" => assert!(text.contains("<!DOCTYPE html>") && text.contains(">PASS<")),
            _ => assert!(text.contains("Result:       PASS")),
        }
    }
}

#[test]
fn report_to_stdout_keeps_progress_on_stderr() {
    let o = dimmscope(&["run", "--size", "1M", "--no-lock", "--report", "json"]);
    assert_eq!(code(&o), 0);
    let _: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("stdout is pure JSON");
    assert!(stderr(&o).contains("Diagnosis: PASS"));
}

#[test]
fn self_test_detects_injected_faults() {
    let o = dimmscope(&["self-test", "--size", "1M"]);
    assert_eq!(code(&o), 0, "{}{}", stdout(&o), stderr(&o));
    assert!(stdout(&o).contains("Self-test passed"));
    assert!(!stdout(&o).contains("FAIL"));
    let o = dimmscope(&["self-test", "--size", "1M", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert!(v["checks"].as_array().unwrap().len() >= 8);
}

#[test]
fn saved_reports_can_be_re_rendered() {
    let dir = tempfile::tempdir().unwrap();
    let json = dir.path().join("r.json");
    let o = dimmscope(&[
        "run",
        "--size",
        "1M",
        "--no-lock",
        "-q",
        "--report",
        "json",
        "-o",
        path_str(&json),
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let o = dimmscope(&["report", path_str(&json), "--format", "html"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(stdout(&o).contains(">PASS<"));
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, "{}").unwrap();
    assert_eq!(code(&dimmscope(&["report", path_str(&bad)])), 2);
}

#[test]
fn overclocking_patterns_and_options() {
    let o = dimmscope(&[
        "run",
        "--size",
        "4M",
        "-p",
        "moving-inversions,moving-inversions-random,modulo-20,solid-bits,row-stress,bit-fade",
        "--bit-fade-secs",
        "1",
        "--duration",
        "0m",
        "--no-lock",
        "--report",
        "json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(v["result"]["patterns_run"], 6);
    assert_eq!(v["settings"]["bit_fade_secs"], 1);
    assert_eq!(
        v["settings"]["pinned"],
        cfg!(any(windows, target_os = "linux"))
    );
    assert!(v["hardware_errors"]["source"].is_string());
    // Duration units are validated.
    assert_eq!(code(&dimmscope(&["run", "--duration", "5 parsecs"])), 2);
}

#[test]
fn config_file_with_overrides() {
    let quick = repo_root().join("configs/quick.toml");
    let o = dimmscope(&[
        "run",
        "--config",
        path_str(&quick),
        "--size",
        "1M",
        "--duration",
        "0",
        "--no-lock",
        "--report",
        "none",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    // quick.toml lists five patterns.
    assert!(stderr(&o).contains("[5/5]"), "{}", stderr(&o));
}

#[test]
fn passes_and_duration() {
    let o = dimmscope(&[
        "run",
        "--size",
        "256K",
        "-p",
        "random",
        "--passes",
        "3",
        "--no-lock",
        "--report",
        "none",
    ]);
    assert_eq!(code(&o), 0);
    assert!(stderr(&o).contains("Pass 3") && !stderr(&o).contains("Pass 4"));

    let start = std::time::Instant::now();
    let o = dimmscope(&[
        "run",
        "--size",
        "256K",
        "-p",
        "random",
        "--duration",
        "1s",
        "--no-lock",
        "--report",
        "none",
    ]);
    assert_eq!(code(&o), 0);
    assert!(start.elapsed().as_secs_f64() >= 1.0);
    assert!(stderr(&o).contains("Pass 2"));
}

#[test]
fn user_pattern_plugin() {
    let file = repo_root().join("configs/plugins/example-stripes.toml");
    let o = dimmscope(&["plugins", "check", path_str(&file)]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let o = dimmscope(&[
        "run",
        "--size",
        "1M",
        "-p",
        "march-c-",
        "--plugin",
        path_str(&file),
        "--no-lock",
        "--report",
        "none",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(stderr(&o).contains("stripes"));
}

#[test]
fn usage_and_config_errors_exit_2() {
    for args in [
        vec!["run", "--size", "1M", "-p", "bogus"],
        vec!["run", "--size", "lots"],
        vec!["run", "--size", "1M", "--report", "pdf"],
        vec!["run", "--size", "1M", "--passes", "0"],
        vec!["run", "--stop-on-error", "--continue-on-error"],
        vec!["run", "--adaptive", "-p", "march-c"],
        vec!["config", "gen", "--profile", "nope"],
        vec!["distributed", "-p", "bogus"],
        vec!["no-such-command"],
    ] {
        let o = dimmscope(&args);
        assert_eq!(code(&o), 2, "{args:?}: {}", stderr(&o));
    }
}

#[test]
fn missing_files_exit_3() {
    let o = dimmscope(&["run", "--config", "definitely-missing.toml"]);
    assert_eq!(code(&o), 3, "{}", stderr(&o));
    assert!(stderr(&o).contains("definitely-missing.toml"));
}

#[test]
fn config_gen_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    for profile in ["default", "quick", "karhu", "anta777-extreme"] {
        let out = dir.path().join(format!("{profile}.toml"));
        let o = dimmscope(&[
            "config",
            "gen",
            "--profile",
            profile,
            "--output",
            path_str(&out),
        ]);
        assert_eq!(code(&o), 0);
        let o = dimmscope(&["config", "validate", path_str(&out)]);
        assert_eq!(code(&o), 0, "{profile}: {}", stderr(&o));
    }
    let bad = dir.path().join("bad.toml");
    std::fs::write(&bad, "[patterns]\nnope = 1\n").unwrap();
    assert_eq!(code(&dimmscope(&["config", "validate", path_str(&bad)])), 2);
}

#[test]
fn adaptive_records_history() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sub").join("runs.db");
    for _ in 0..2 {
        let o = dimmscope(&[
            "run",
            "--size",
            "256K",
            "--adaptive",
            "--db-path",
            path_str(&db),
            "--no-lock",
            "--report",
            "none",
        ]);
        assert_eq!(code(&o), 0, "{}", stderr(&o));
        assert!(stderr(&o).contains("Adaptive: selected"));
    }
    assert!(db.exists());
}

#[test]
fn distributed_run() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("dist.json");
    let o = dimmscope(&[
        "distributed",
        "--workers",
        "3",
        "--size-per-worker",
        "512K",
        "-p",
        "march-c-,random",
        "--output",
        path_str(&out),
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(v["nodes_passed"], 3);
    assert_eq!(v["all_passed"], true);
}

#[test]
fn cloud_upload_validation() {
    let dir = tempfile::tempdir().unwrap();
    let not_report = dir.path().join("x.json");
    std::fs::write(&not_report, "{\"a\":1}").unwrap();
    let o = dimmscope(&[
        "cloud",
        "upload",
        path_str(&not_report),
        "--server",
        "https://example.invalid",
    ]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    let o = dimmscope(&[
        "cloud",
        "upload",
        path_str(&not_report),
        "--server",
        "http://example.com",
        "--api-key",
        "k",
    ]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    assert!(stderr(&o).contains("plain HTTP"));
}
