//! Rail applies one version of the settings at a time, and a newer version overtakes an older one.
//! A window that asks in that moment gets the newest settings, not an error.

use super::*;
use crate::ops::ErrorCode;

/// A second read of the key would start in this time. The test passes without it, so a slow
/// computer can only hide a fault here, not report a false one.
const SECOND_READ: Duration = Duration::from_millis(300);

/// Rail is not told of an edit by hand; it looks at the file every two seconds. Only a failing
/// test waits this long.
const BY_HAND: Duration = Duration::from_secs(30);

async fn in_time<T>(work: impl Future<Output = T>, what: &str) -> T {
    match tokio::time::timeout(LIMIT, work).await {
        Ok(done) => done,
        Err(_) => panic!("not in time: {what}"),
    }
}

impl Session {
    fn rename_by_hand(&self) -> ConfigRevision {
        self.edit_by_hand("name='Incidents'", "name='Outages'")
    }

    /// Send a request that needs a new index. A save of another window overtakes this index,
    /// and does not write its file before the request has its answer.
    async fn overtaken<O: Operation>(
        &self,
        settings: &ConfigRevision,
        request: O::Request,
    ) -> Result<O::Response, OpError> {
        let (index, go_on) = self.daemon.runtime.actor().await.pause_before_index();
        let client = self.other.clone();
        let asking = tokio::spawn(async move { client.call::<O>(&request).await });
        in_time(index, "the index for the request").await.unwrap();

        let gate = &self.daemon.runtime.before_settings_lock;
        gate.armed.store(true, Ordering::SeqCst);
        let (client, mut edit) = (self.client.clone(), self.new_split());
        edit.expected_revision = settings.clone();
        let saving = tokio::spawn(async move { client.call::<op::SplitPut>(&edit).await });
        in_time(gate.reached.notified(), "the save overtakes the index").await;
        drop(go_on);

        let answer = in_time(asking, "the answer").await.unwrap();
        gate.armed.store(false, Ordering::SeqCst);
        gate.release.notify_one();
        in_time(saving, "the save").await.unwrap().unwrap();
        answer
    }

    /// Send a request that needs the key for new settings. One save overtakes it two times:
    /// before the save waits for the lock of the edits, and when the save has this lock.
    async fn overtaken_twice<O: Operation>(
        &self,
        settings: &ConfigRevision,
        request: O::Request,
    ) -> (Result<O::Response, OpError>, ConfigRevision) {
        let key = &self.daemon.runtime.before_key_read;
        key.armed.store(true, Ordering::SeqCst);
        let client = self.other.clone();
        let asking = tokio::spawn(async move { client.call::<O>(&request).await });
        in_time(key.reached.notified(), "the request needs the key").await;

        let edits = &self.daemon.runtime.before_settings_lock;
        edits.armed.store(true, Ordering::SeqCst);
        let (client, mut edit) = (self.client.clone(), self.new_split());
        edit.expected_revision = settings.clone();
        let saving = tokio::spawn(async move { client.call::<op::SplitPut>(&edit).await });
        in_time(edits.reached.notified(), "the save overtakes the request").await;
        in_time(key.reached.notified(), "the request needs the key again").await;
        key.armed.store(false, Ordering::SeqCst);
        edits.armed.store(false, Ordering::SeqCst);
        edits.release.notify_one();

        let saved = in_time(saving, "the save").await.unwrap().unwrap();
        let answer = in_time(asking, "the answer").await.unwrap();
        (answer, saved.revision)
    }

    /// Ask for the list, and change the file as an editor does while the question for the key
    /// of its earlier settings stays open.
    async fn listed_after_an_edit_by_hand(
        &self,
        edit: impl Fn(&str) -> String,
    ) -> Result<SplitListResponse, OpError> {
        let key = &self.daemon.runtime.before_key_read;
        key.armed.store(true, Ordering::SeqCst);
        self.rename_by_hand();
        let client = self.other.clone();
        let asking =
            tokio::spawn(async move { client.call::<op::SplitList>(&Default::default()).await });
        in_time(key.reached.notified(), "the earlier settings need the key").await;

        let file = self.paths.config_file();
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, edit(&text)).unwrap();
        match tokio::time::timeout(BY_HAND, asking).await {
            Ok(listed) => listed.unwrap(),
            Err(_) => panic!("the list still waits for the key of the earlier settings"),
        }
    }
}

/// A keychain or 1Password can ask the user at each read of the key.
#[tokio::test]
async fn a_save_and_the_list_after_it_read_the_key_once() {
    let s = Session::start().await;
    let gate = &s.daemon.runtime.before_key_read;
    let earlier = gate.arrivals.load(Ordering::SeqCst);
    gate.armed.store(true, Ordering::SeqCst);
    let saved = answer::<op::SplitPut>(&s.client, &s.new_split(), "a split edit").await;
    in_time(gate.reached.notified(), "the new settings need the key").await;

    let client = s.other.clone();
    let listing =
        tokio::spawn(async move { client.call::<op::SplitList>(&Default::default()).await });
    let second = tokio::time::timeout(SECOND_READ, gate.reached.notified()).await;

    assert!(second.is_err(), "the list reads the key a second time");
    gate.armed.store(false, Ordering::SeqCst);
    gate.release.notify_one();
    let listed = in_time(listing, "the list").await.unwrap().unwrap();
    assert_eq!(listed.revision, saved.revision);
    assert_eq!(gate.arrivals.load(Ordering::SeqCst) - earlier, 1);
    s.daemon.stop().await;
}

/// The question of the keychain can stay open for minutes.
#[tokio::test]
async fn newer_settings_do_not_wait_for_the_key_of_older_ones() {
    let s = Session::start().await;
    let gate = &s.daemon.runtime.before_key_read;
    gate.armed.store(true, Ordering::SeqCst);
    let older = answer::<op::SplitPut>(&s.client, &s.new_split(), "a split edit").await;
    in_time(gate.reached.notified(), "the older settings need the key").await;
    gate.armed.store(false, Ordering::SeqCst);
    let mut edit = s.new_split();
    edit.definition.name = "Receipts".into();
    edit.expected_revision = older.revision;

    let newer = answer::<op::SplitPut>(&s.client, &edit, "a newer split edit").await;
    let listed = answer::<op::SplitList>(&s.other, &Default::default(), "the list").await;

    assert_eq!(listed.revision, newer.revision);
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_list_is_read_again_when_a_save_overtakes_its_index() {
    let s = Session::start().await;
    let settings = s.rename_by_hand();

    let listed = s
        .overtaken::<op::SplitList>(&settings, Default::default())
        .await;

    assert_eq!(listed.unwrap().revision, settings);
    s.daemon.stop().await;
}

/// `:time` changes no split, so the index stays, and the preview does not wait for another one.
#[tokio::test]
async fn a_preview_is_read_again_when_a_save_overtakes_its_index() {
    let s = Session::start().await;
    let mut preview = s.sender_move();
    let settings = s.edit_by_hand("[general]\n", "[general]\ntime='12h'\n");
    preview.expected_revision = settings.clone();

    let preview = s
        .overtaken::<op::SplitRoutePreview>(&settings, preview)
        .await;

    assert_eq!(preview.unwrap().affected_conversations, 2);
    s.daemon.stop().await;
}

/// The setup is still there, so the answer must not send the user to it.
#[tokio::test]
async fn a_move_reviewed_before_a_change_hears_of_the_change_while_rail_indexes() {
    let s = Session::start().await;
    let reviewed = s.sender_move();
    let index = &s.daemon.runtime.before_rebuild_scan;
    index.armed.store(true, Ordering::SeqCst);
    s.rename_by_hand();

    let preview = s.client.call::<op::SplitRoutePreview>(&reviewed);
    let preview = in_time(preview, "the preview of the move").await;
    in_time(index.reached.notified(), "the index is held").await;
    let moved = s.client.call::<op::SplitRoute>(&reviewed);
    let moved = in_time(moved, "the move").await;

    for refused in [preview.map(drop), moved.map(drop)] {
        assert_eq!(refused.unwrap_err().detail.unwrap().get(), "conflict");
    }
    index.armed.store(false, Ordering::SeqCst);
    index.release.notify_one();
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_list_is_read_again_when_one_save_overtakes_it_twice() {
    let s = Session::start().await;
    let settings = s.rename_by_hand();

    let (listed, saved) = s
        .overtaken_twice::<op::SplitList>(&settings, Default::default())
        .await;

    assert_eq!(listed.unwrap().revision, saved);
    s.daemon.stop().await;
}

/// Rail refuses the edit of a window that shows older settings, so the file stays as it is. The list
/// of another window is still right then, and it does not wait for one more question for the key.
#[tokio::test]
async fn a_list_does_not_wait_for_the_key_after_an_edit_that_rail_refuses() {
    let s = Session::start().await;
    let key = &s.daemon.runtime.before_key_read;
    let edits = &s.daemon.runtime.before_settings_lock;
    key.armed.store(true, Ordering::SeqCst);
    edits.armed.store(true, Ordering::SeqCst);
    let (client, mut edit) = (s.client.clone(), s.new_split());
    edit.expected_revision = ConfigRevision::from_bytes(b"older settings");
    let saving = tokio::spawn(async move { client.call::<op::SplitPut>(&edit).await });
    in_time(edits.reached.notified(), "the edit begins").await;
    let client = s.other.clone();
    let asking =
        tokio::spawn(async move { client.call::<op::SplitList>(&Default::default()).await });
    in_time(key.reached.notified(), "the list needs the key").await;

    edits.armed.store(false, Ordering::SeqCst);
    edits.release.notify_one();
    let refused = in_time(saving, "the edit").await.unwrap();
    let listed = in_time(asking, "the list, while nobody gives the key").await;

    assert_eq!(refused.unwrap_err().detail.unwrap().get(), "conflict");
    assert_eq!(listed.unwrap().unwrap().revision, s.listed.revision);
    key.armed.store(false, Ordering::SeqCst);
    key.release.notify_one();
    s.daemon.stop().await;
}

/// "Why is this here?" reads through the same way as a preview, and names no settings itself.
#[tokio::test]
async fn the_rules_are_read_again_when_one_save_overtakes_them_twice() {
    let s = Session::start().await;
    let request = SplitRulesListRequest {
        thread: s.thread("arrival"),
        include_question_versions: false,
    };
    let settings = s.rename_by_hand();

    let (rules, saved) = s
        .overtaken_twice::<op::SplitRulesList>(&settings, request)
        .await;

    assert_eq!(rules.unwrap().revision, saved);
    s.daemon.stop().await;
}

#[tokio::test]
async fn split_inboxes_switched_off_by_hand_do_not_wait_for_the_key() {
    let s = Session::start().await;

    let listed = s
        .listed_after_an_edit_by_hand(|text| text.replace("enabled=true", "enabled=false"))
        .await;

    assert_eq!(listed.unwrap().feature_state, SplitFeatureState::Disabled);
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_file_that_is_no_longer_readable_does_not_wait_for_the_key() {
    let s = Session::start().await;

    let listed = s
        .listed_after_an_edit_by_hand(|text| format!("{text}\n["))
        .await;

    assert_eq!(listed.unwrap_err().code, ErrorCode::Config);
    s.daemon.stop().await;
}
