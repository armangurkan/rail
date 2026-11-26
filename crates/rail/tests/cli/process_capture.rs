//! Bounded CLI child capture and cleanup, shared by normal and failure paths.

use std::process::Command;

/// Runs `rail daemon stop` for `dir` when dropped, so a test that starts a daemon ends it,
/// even when the test fails half way.
pub(super) struct StopsDaemon<'a>(pub(super) &'a tempfile::TempDir);

impl Drop for StopsDaemon<'_> {
    fn drop(&mut self) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rail"));
        super::isolated_env(&mut command, self.0);
        let Ok(child) = command
            .args(["daemon", "stop"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return;
        };
        let mut running = KillsChild(Some(child));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if running
                .0
                .as_mut()
                .unwrap()
                .try_wait()
                .ok()
                .flatten()
                .is_some()
            {
                running.0.take();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// Wait for `child` at most `limit`, failing (and killing it) if it is still running then.
pub(super) fn finish_within(
    child: std::process::Child,
    limit: std::time::Duration,
) -> std::process::Output {
    let mut running = KillsChild(Some(child));
    let child = running.0.as_mut().unwrap();
    drop(child.stdin.take());
    let mut stdout_pipe = nonblocking(child.stdout.take());
    let mut stderr_pipe = nonblocking(child.stderr.take());
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let deadline = std::time::Instant::now() + limit;
    loop {
        let captured = stdout.len() + stderr.len();
        drain_capture(&mut stdout_pipe, &mut stdout, deadline);
        drain_capture(&mut stderr_pipe, &mut stderr, deadline);
        if let Some(status) = running.0.as_mut().unwrap().try_wait().unwrap() {
            drain_capture(&mut stdout_pipe, &mut stdout, deadline);
            drain_capture(&mut stderr_pipe, &mut stderr, deadline);
            running.0.take();
            return std::process::Output {
                status,
                stdout,
                stderr,
            };
        }
        assert!(
            std::time::Instant::now() < deadline,
            "still running after {limit:?}"
        );
        if stdout.len() + stderr.len() == captured {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

fn nonblocking<P: std::os::fd::AsFd>(pipe: Option<P>) -> Option<P> {
    if let Some(pipe) = &pipe {
        rustix::io::ioctl_fionbio(pipe, true).expect("nonblocking child capture");
    }
    pipe
}

/// Drain only available bytes: a descendant holding an output fd cannot delay exit.
fn drain_capture(
    pipe: &mut Option<impl std::io::Read>,
    output: &mut Vec<u8>,
    deadline: std::time::Instant,
) {
    let Some(pipe) = pipe else { return };
    let mut buffer = [0; 8192];
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "child capture deadline"
        );
        match pipe.read(&mut buffer) {
            Ok(0) => return,
            Ok(count) => {
                assert!(
                    output.len() + count <= 8 * 1024 * 1024,
                    "child output limit"
                );
                output.extend_from_slice(&buffer[..count]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => panic!("child capture failed: {error}"),
        }
    }
}

/// Kills a spawned `rail` if the test fails before it is waited on.
pub(super) struct KillsChild(pub(super) Option<std::process::Child>);

impl Drop for KillsChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => return,
                    Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                }
            }
        }
    }
}
