//! What the daemon tells the windows about hints: what the choices taught, and what Jev said about
//! the mail that a person opens in Teach me.

use super::super::teach::published;
use super::*;
use crate::splits::{HintArm, SplitViewRevision};

impl Session {
    async fn learning(&self) -> SplitLearningResponse {
        let request = SplitLearningRequest {};
        let answer = self.client.call::<op::SplitLearningRead>(&request).await;
        answer.unwrap()
    }

    /// Whether the account that Jev sorts has hints, and what its only split learned.
    async fn taught(&self) -> (bool, SplitLearningRow) {
        let mut accounts = self.learning().await.accounts;
        assert_eq!(accounts.len(), 1, "{accounts:?}");
        let mut account = accounts.remove(0);
        assert_eq!(account.account, ACCOUNT);
        assert_eq!(account.splits.len(), 1, "{:?}", account.splits);
        (account.hints_allowed, account.splits.remove(0))
    }

    /// What Teach me tells about the hints for this mail.
    async fn seen(&self, subject: &str) -> BTreeMap<SplitId, HintSeen> {
        let thread = {
            let store = Store::open_reader(&self.paths.db_file()).unwrap();
            let sql = "SELECT id FROM threads WHERE subject=?1";
            let id = store.conn().query_row(sql, [subject], |row| row.get(0));
            splits::thread_ref(store.conn(), id.unwrap())
                .unwrap()
                .unwrap()
        };
        let request = SplitTeachReadRequest {
            thread,
            expected_revision: self.listed.revision.clone(),
        };
        let answer = self.client.call::<op::SplitTeachRead>(&request).await;
        answer.unwrap().hints
    }
}

#[tokio::test]
async fn the_learning_read_tells_the_choices_and_follows_the_hint() {
    let s = Session::start().await;
    s.file_all().await;
    let (allowed, row) = s.taught().await;
    assert!(!allowed);
    assert_eq!((row.split_id, row.choices), (s.jev.split, 5));
    assert_eq!(row.hint, SplitHintState::Off);

    s.agree(ACCOUNT).await.unwrap();
    s.until(TESTED, 1).await;
    let (allowed, row) = s.taught().await;
    assert!(allowed);
    let SplitHintState::InUse { test, live, .. } = row.hint else {
        panic!("{:?}", row.hint)
    };
    let result = HintTest {
        pairs: 5,
        wrong_with: 0,
        wrong_without: 5,
    };
    assert_eq!(test, result);
    let none = HintAnswers {
        with: 0,
        without: 0,
    };
    assert_eq!(live.answers, Some(none));

    s.request(ACCOUNT, false).await.unwrap();
    let (allowed, row) = s.taught().await;
    assert!(!allowed);
    assert_eq!(row.hint, SplitHintState::Off);
    s.daemon.stop().await;
}

/// The window compares this revision with the one of the list, so it knows when to read again.
#[tokio::test]
async fn the_learning_read_names_the_view_and_the_switch_of_its_answer() {
    let s = Session::start().await;
    let before = published(&s.client).await.view_revision;
    let told = s.learning().await;
    let after = published(&s.client).await.view_revision;
    assert!(before > SplitViewRevision::default());
    assert!((before..=after).contains(&told.view_revision), "{told:?}");
    assert!(told.teaches_similar);

    let (on, off) = ("[general]", "[general]\nteach_similar=false");
    s.edit(on, off, 0).await;
    assert!(!s.learning().await.teaches_similar);
    s.daemon.stop().await;
}

#[tokio::test]
async fn the_learning_read_answers_while_a_save_holds_the_edit_lock() {
    let s = Session::start().await;
    let save = s.daemon.runtime.editing.lock().await;
    let told = tokio::time::timeout(Duration::from_secs(10), s.learning()).await;
    assert!(told.is_ok(), "the read waited for the save");
    drop(save);
    s.daemon.stop().await;
}

/// Jev says no to the plain question and yes with the hint. In the store, the answer becomes a
/// doubt about a lesson that filed the mail.
#[tokio::test]
async fn teach_me_tells_what_jev_said_with_the_hint_and_names_a_doubt() {
    let s = Session::start_with(NINTH_IS_PLAIN.parse().unwrap()).await;
    s.file_all().await;
    s.agree(ACCOUNT).await.unwrap();
    s.until(TESTED, 1).await;
    let earlier = s.seen("subject mail-1").await;
    assert!(earlier.is_empty(), "no hint was in its question");

    assert_eq!(s.receive(5..7).await, [1, 1]);
    let seen = s.seen("subject mail-6").await[&s.jev.split];
    assert_eq!((seen.included, seen.arm), (true, HintArm::Hint));
    assert_eq!(seen.with, Some(JevSays::In));
    assert_eq!(seen.without, Some(JevSays::Out));
    assert_eq!((seen.in_use, seen.doubts_lesson), (true, None));

    let doubt = "UPDATE split_hint_answers SET arm='check',hinted=0.05,doubted=1
        WHERE thread_id=(SELECT id FROM threads WHERE subject='subject mail-6')";
    let store = Store::open(&s.paths.db_file()).unwrap();
    assert_eq!(store.conn().execute(doubt, []).unwrap(), 1);
    let seen = s.seen("subject mail-6").await[&s.jev.split];
    assert_eq!((seen.arm, seen.with), (HintArm::Check, Some(JevSays::Out)));
    assert_eq!(seen.doubts_lesson, Some(true));
    s.daemon.stop().await;
}
