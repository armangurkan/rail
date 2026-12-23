//! A setup save answers when its settings are in the file. The index is built after the answer.

use super::*;

/// The scan is held during the whole wait, so this limit only bounds a failing run.
const LIMIT: Duration = Duration::from_secs(5);

impl Fixture {
    /// Hold every index scan before its first page.
    fn hold_the_scan(&self) {
        let gate = &self.splits.before_rebuild_scan;
        gate.armed.store(true, Ordering::SeqCst);
    }

    async fn scan_is_held(&self) {
        let gate = &self.splits.before_rebuild_scan;
        tokio::time::timeout(LIMIT, gate.reached.notified())
            .await
            .expect("the index scan starts and is held before its first page");
    }

    fn release_the_scan(&self) {
        let gate = &self.splits.before_rebuild_scan;
        gate.armed.store(false, Ordering::SeqCst);
        gate.release.notify_one();
    }

    async fn list(&self) -> SplitListResponse {
        tokio::time::timeout(
            LIMIT,
            self.client()
                .call::<op::SplitList>(&SplitListRequest::default()),
        )
        .await
        .expect("the list answers at any time")
        .unwrap()
    }

    async fn save(&self, id: SetupSessionId) -> SplitSetupCommitResponse {
        tokio::time::timeout(
            LIMIT,
            self.client()
                .call::<op::SplitSetupCommit>(&self.commit_request(id)),
        )
        .await
        .expect("the save answers without the index")
        .unwrap()
    }

    async fn wait_for(&self, state: SplitFeatureState) -> SplitListResponse {
        tokio::time::timeout(LIMIT, async {
            loop {
                let list = self.list().await;
                if list.feature_state == state && list.service_status.pause_reason.is_none() {
                    return list;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the split inboxes reach the expected state")
    }
}

#[tokio::test]
async fn split_setup_save_answers_while_the_index_is_still_being_built() {
    let f = Fixture::new().await;
    let begun = f.begin_approved(SplitSetupMode::Initial).await;
    assert!(f.verify(begun.session_id, Some(KEY)).await.key_ready);
    f.hold_the_scan();

    let saved = f.save(begun.session_id).await;

    assert_eq!(saved.state, SplitApplyState::SavedPendingReconcile);
    assert_eq!(saved.revision, f.revision());
    assert!(f.config().split_inboxes.enabled);
    f.scan_is_held().await;
    assert_eq!(
        f.list().await.service_status.pause_reason,
        Some(SplitPauseReason::ReconcilePending)
    );
    f.release_the_scan();
    assert_eq!(
        f.wait_for(SplitFeatureState::Ready).await.revision,
        saved.revision
    );
}
