//! Turning the calendar on while the store's writer works on a long job, and while Rail stops:
//! the save waits for its turn, and does not fail with "database is locked".

use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::FutureExt;

use super::calendar_access_tests::{
    CODE, GOOGLE_LIST, WORK, browser, enable, google_calendars, granted_all, harness_with,
    mount_list, wait,
};
use crate::config::load;
use crate::ops::op::DaemonStop;
use crate::ops::{DaemonStopRequest, PendingState};
use crate::store::BUSY_TIMEOUT;

#[tokio::test]
async fn an_enable_waits_for_a_long_job_of_the_store() {
    let mut writer = None;
    let mut h = harness_with(WORK, granted_all(), |_, ctx| {
        // Nothing else uses the context yet, so this is ready at once.
        writer = ctx.sync.writer(&ctx).now_or_never();
        ctx
    })
    .await;
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    let begun = enable(&h.client, "work").await.unwrap();

    let job = writer.unwrap().unwrap().hold_the_store().await;
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let longer_than_a_connection_waits = BUSY_TIMEOUT.as_secs() + 1;
    let meanwhile = wait(&h.client, &begun.id, longer_than_a_connection_waits).await;
    assert_eq!(meanwhile.state, PendingState::Saving);
    drop(job);

    let finished = wait(&h.client, &begun.id, 10).await;
    assert!(
        matches!(finished.state, PendingState::Done { .. }),
        "{finished:?}"
    );
    assert!(load(&h.paths.config_file()).unwrap().accounts[0].calendar);
}

/// Rail stops while the save runs: the save can still use the writer, so the calendar is on.
#[tokio::test]
async fn stop_lets_a_running_enable_save() {
    let mut gate = None;
    let mut h = harness_with(WORK, granted_all(), |_, ctx| {
        gate = Some(ctx.save_gate.clone());
        ctx
    })
    .await;
    let gate = gate.unwrap();
    gate.armed.store(true, Ordering::SeqCst);
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let limit = Duration::from_secs(5);
    let reached = tokio::time::timeout(limit, gate.reached.notified()).await;
    reached.expect("the save started");

    let stop = DaemonStopRequest {};
    h.client.call::<DaemonStop>(&stop).await.unwrap();
    gate.release.notify_one();

    let is_on = || load(&h.paths.config_file()).unwrap().accounts[0].calendar;
    let saved = async {
        while !is_on() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let saved = tokio::time::timeout(limit, saved).await;
    saved.expect("the calendar is on after the stop");
}
