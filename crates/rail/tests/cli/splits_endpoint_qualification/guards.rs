use std::time::Duration;

use rail_core::ops::{DaemonInfoRequest, op};
use rail_core::paths::Paths;
use wiremock::MockServer;

use super::{
    SECRET, URL_MARKER, assert_logs_clean, command, context, finish, override_expected, process,
    proxy_environment,
};

#[tokio::test]
async fn split_endpoint_binary_guard_executes_context_without_remote_requests() {
    #[cfg(all(debug_assertions, any(target_os = "linux", target_os = "macos")))]
    let release = super::super::splits::e03::ReleaseArtifact::select().await;
    #[cfg(all(debug_assertions, any(target_os = "linux", target_os = "macos")))]
    let retained = release.as_ref().map(|artifact| artifact.path());
    #[cfg(not(all(debug_assertions, any(target_os = "linux", target_os = "macos"))))]
    let retained = {
        assert!(
            std::env::var_os("RAIL_E03_RELEASE_BINARY").is_none()
                && std::env::var_os("RAIL_E03_RELEASE_SHA256").is_none(),
            "explicit E03 selection requires a debug macOS/Linux harness"
        );
        None::<&std::path::Path>
    };
    let enabled = override_expected();
    let target = MockServer::start().await;
    let proxy = MockServer::start().await;
    invalid_contexts(&target, &proxy, enabled, retained).await;
    #[cfg(all(debug_assertions, any(target_os = "linux", target_os = "macos")))]
    if let Some(release) = release {
        release.run(&target, &proxy).await;
    }
}

async fn invalid_contexts(
    target: &MockServer,
    proxy: &MockServer,
    enabled: bool,
    retained: Option<&std::path::Path>,
) {
    for base in invalid_bases(&target.uri()) {
        let dir = tempfile::tempdir().unwrap();
        super::super::write_config(&dir, "[general]\nsecrets='file'\n");
        let mut command = retained_command(&dir, retained);
        command
            .args(["daemon", "run"])
            .env("RAIL_TEST_JEV_URL", base);
        proxy_environment(&mut command, &proxy.uri());
        let child = process::Running::spawn(command);
        let output = context_outcome(child, enabled, &dir).await;
        output.assert_bounded();
        output.assert_redacted();
        assert_logs_clean(&dir);
        assert!(
            target.received_requests().await.unwrap().is_empty(),
            "invalid or absent override sends no target request"
        );
        assert!(
            proxy.received_requests().await.unwrap().is_empty(),
            "empty context sends no proxy request"
        );
    }
}

fn retained_command(
    dir: &tempfile::TempDir,
    retained: Option<&std::path::Path>,
) -> std::process::Command {
    let Some(binary) = retained else {
        return command(dir);
    };
    let mut command = std::process::Command::new(binary);
    super::super::rail_env(&mut command, dir);
    command.env("RUST_BACKTRACE", "0");
    command
}

async fn context_outcome(
    child: process::Running,
    enabled: bool,
    dir: &tempfile::TempDir,
) -> process::Output {
    if enabled {
        let output = finish(child, Duration::from_secs(5)).await;
        assert!(
            !output.status.success(),
            "eligible invalid override fails closed"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("split clients could not be initialized"),
            "context selector rejection is observable"
        );
        return output;
    }
    let client = context::connect(&Paths::all_in(dir.path())).await;
    let info = context::within(client.call::<op::DaemonInfoOp>(&DaemonInfoRequest {}))
        .await
        .unwrap();
    assert!(info.pid > 0, "ordinary context reached a serving daemon");
    context::stop(client).await;
    let output = finish(child, Duration::from_secs(10)).await;
    assert!(
        output.status.success(),
        "disabled override leaves ordinary daemon usable"
    );
    output
}

fn invalid_bases(base: &str) -> Vec<std::ffi::OsString> {
    let authority = base.strip_prefix("http://").expect("local fixture origin");
    let mut cases: Vec<std::ffi::OsString> = vec![
        "".into(),
        format!("{base}/{URL_MARKER}").into(),
        format!("{base}/?{URL_MARKER}").into(),
        format!("http://user:{SECRET}@{authority}/").into(),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        cases.push(std::ffi::OsString::from_vec(vec![0xff]));
    }
    cases
}
