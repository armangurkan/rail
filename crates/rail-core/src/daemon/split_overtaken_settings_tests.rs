//! Rail applies one version of the settings at a time, and a newer version overtakes an older one.
//! A window that asks in that moment gets the newest settings, not an error.

use super::*;

/// A second read of the key would start in this time. The test passes without it, so a slow
/// computer can only hide a fault here, not report a false one.
const SECOND_READ: Duration = Duration::from_millis(300);

async fn in_time<T>(work: impl Future<Output = T>, what: &str) -> T {
    match tokio::time::timeout(LIMIT, work).await {
        Ok(done) => done,
        Err(_) => panic!("not in time: {what}"),
    }
}

impl Session {
    /// Change the name of the split in the file, as an editor does. The daemon does not know it.
    fn rename_by_hand(&self) -> ConfigRevision {
        let file = self.paths.config_file();
        let text = std::fs::read_to_string(&file).unwrap();
        let text = text.replace("name='Incidents'", "name='Outages'");
        std::fs::write(&file, &text).unwrap();
        ConfigRevision::from_bytes(text.as_bytes())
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

#[tokio::test]
async fn a_preview_is_read_again_when_a_save_overtakes_its_index() {
    let s = Session::start().await;
    let mut preview = s.sender_move();
    let settings = s.rename_by_hand();
    preview.expected_revision = settings.clone();

    let preview = s
        .overtaken::<op::SplitRoutePreview>(&settings, preview)
        .await;

    assert_eq!(preview.unwrap().affected_conversations, 2);
    s.daemon.stop().await;
}
