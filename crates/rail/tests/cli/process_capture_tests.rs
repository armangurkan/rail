//! The bounded capture of a child process, and the daemon stop that runs when a test ends.

use std::process::Command;

use super::process_capture::{StopsDaemon, finish_within};
use super::{bounded, rail_cmd, write_config};

#[test]
fn bounded_capture_drains_both_pipes_before_waiting_for_exit() {
    let child = Command::new("sh")
        .args([
            "-c",
            "i=0; while [ \"$i\" -lt 8192 ]; do printf '0123456789abcdef'; printf 'fedcba9876543210' >&2; i=$((i + 1)); done",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let output = finish_within(child, std::time::Duration::from_secs(5));
    assert!(output.status.success());
    assert_eq!(output.stdout, b"0123456789abcdef".repeat(8192));
    assert_eq!(output.stderr, b"fedcba9876543210".repeat(8192));
}

#[test]
fn bounded_capture_timeout_reaps_the_child() {
    let child = Command::new("sh")
        .args(["-c", "while :; do :; done"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = rustix::process::Pid::from_child(&child);
    let started = std::time::Instant::now();
    let result =
        std::panic::catch_unwind(|| finish_within(child, std::time::Duration::from_millis(50)));
    assert!(result.is_err(), "a hung child fails the bounded wait");
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(
        rustix::process::test_kill_process(pid),
        Err(rustix::io::Errno::SRCH)
    );
}

#[test]
fn bounded_daemon_stop_runs_during_test_unwinding() {
    let dir = tempfile::tempdir().unwrap();
    write_config(&dir, "[general]\nsecrets = 'file'\n");
    // Stops the daemon if a check fails before the guard under test exists; it drops after
    // the checks, and a stop with no daemon running exits 0.
    let _outer = StopsDaemon(&dir);
    // A long idle time, so that only the guard can stop this daemon before the checks below.
    let started = bounded(
        rail_cmd(&dir)
            .args(["account", "list"])
            .env("RAIL_TEST_IDLE_SECS", "600"),
    );
    assert!(started.status.success(), "{started:?}");
    let socket = dir.path().join("run").join("rail.sock");
    assert!(socket.exists());
    let began = std::time::Instant::now();
    let failed = std::panic::catch_unwind(|| {
        let _daemon = StopsDaemon(&dir);
        panic!("synthetic test failure after daemon startup");
    });
    assert!(failed.is_err(), "the original test failure is preserved");
    assert!(began.elapsed() < std::time::Duration::from_secs(13));
    assert!(!socket.exists(), "failure cleanup stopped the real daemon");
    let status = bounded(rail_cmd(&dir).args(["daemon", "status"]));
    assert_eq!(status.status.code(), Some(1));
}

#[test]
fn bounded_daemon_stop_does_not_create_an_opener() {
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir
        .path()
        .join(format!("opener.{:?}.tmp", std::thread::current().id()));
    std::fs::create_dir(&blocked).unwrap();
    let stopped = std::panic::catch_unwind(|| drop(StopsDaemon(&dir)));
    assert!(stopped.is_ok(), "cleanup command construction cannot panic");
    assert!(blocked.is_dir(), "cleanup leaves opener setup untouched");
    assert!(!dir.path().join("opener.sh").exists());
}
