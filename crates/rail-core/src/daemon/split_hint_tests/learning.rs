//! What the daemon tells the windows about hints: what the choices taught, and what Jev said about
//! the mail that a person opens in Teach me.

use super::super::teach::published;
use super::*;
use crate::daemon::wire::Notification;
use crate::ops::splits::SplitChangedNotice;
use crate::provider::Body;
use crate::splits::{HintArm, SplitViewRevision};
use tokio::sync::broadcast::{Receiver, error::RecvError};

const INCIDENT: &str =
    "Production checkout is failing. Requests are timing out. Page the on-call engineer.";
const LESSONS: &str = "SELECT count(*) FROM split_personal_examples";

impl Session {
    /// The person filed incidents of one sender, so lessons file the next ones too. The hint of
    /// their split is in use.
    pub(super) async fn start_with_lessons_and_a_hint() -> Self {
        let session = Self::start_about(SplitId::new(), INCIDENT).await;
        session.file_all().await;
        session.until(LESSONS, i64::try_from(MAILS).unwrap()).await;
        session.agree(ACCOUNT).await.unwrap();
        session.until(TESTED, 1).await;
        session
    }

    /// One more incident of this sender arrives, and Jev answers the question about it.
    pub(super) async fn receive_incident(&self, number: usize) {
        let text = INCIDENT.to_owned();
        let body = Body {
            text,
            ..Body::default()
        };
        self.mailbox.with(|mailbox| {
            mailbox.bodies.insert(format!("mail-{number}"), body);
        });
        assert_eq!(self.receive(number..number + 1).await, [1]);
    }

    async fn learning(&self) -> SplitLearningResponse {
        let request = SplitLearningRequest {};
        let answer = self.client.call::<op::SplitLearningRead>(&request).await;
        answer.unwrap()
    }

    /// Wait until the window behind these notices heard of what the page shows now. The window must
    /// listen since before the last change: nothing repeats an older notice. A slow window can miss
    /// some older ones, but never the last one.
    async fn until_told(&self, notices: &mut Receiver<Notification>) {
        let now = self.learning().await.view_revision.0;
        let told = async {
            loop {
                let notice = match notices.recv().await {
                    Ok(notice) => notice,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => panic!("the daemon ended the connection"),
                };
                if notice.method == op::names::SPLIT_CHANGED {
                    let changed: SplitChangedNotice =
                        serde_json::from_value(notice.params).unwrap();
                    if changed.view_revision.0 >= now {
                        break;
                    }
                }
            }
        };
        let told = tokio::time::timeout(Duration::from_secs(10), told).await;
        assert!(told.is_ok(), "no notice names the view {now}");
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

/// The file with the settings changed, and a save keeps the worker from following it. The read
/// waits for the worker, so it never tells what an earlier file says.
#[tokio::test]
async fn the_learning_read_waits_until_the_worker_follows_a_changed_file() {
    let s = Session::start().await;
    let save = s.daemon.runtime.editing.lock().await;
    s.write("[general]", "[general]\nteach_similar=false");
    let mut read = Box::pin(s.learning());
    let early = tokio::time::timeout(Duration::from_millis(200), &mut read).await;
    assert!(early.is_err(), "the read did not wait: {early:?}");
    drop(save);
    let told = tokio::time::timeout(Duration::from_secs(10), read).await;
    assert!(!told.unwrap().teaches_similar);
    s.daemon.stop().await;
}

/// A window can open while a change of another one is on its way, and the answer can get lost. Its
/// rows are old then, so it must hear of the change from the daemon.
#[tokio::test]
async fn each_change_of_hints_is_told_to_every_window() {
    let s = Session::start_with_a_hint_that_does_not_help().await;
    let other = s.daemon.connect().await;
    let request = SplitListRequest::default();
    other.call::<op::SplitList>(&request).await.unwrap();
    let mut notices = other.notifications();

    assert!(s.reset(ACCOUNT, s.jev.split).await.unwrap());
    s.until_told(&mut notices).await;
    s.until(NOT_BETTER, 1).await;
    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    s.until_told(&mut notices).await;
    assert_eq!(s.agree(ACCOUNT).await.unwrap(), [ACCOUNT]);
    s.until_told(&mut notices).await;
    s.daemon.stop().await;
}

/// Jev says no to the plain question and yes with the hint.
#[tokio::test]
async fn teach_me_tells_what_jev_said_with_the_hint() {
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
    assert_eq!(seen.without, JevSays::Out);
    assert_eq!((seen.in_use, seen.doubts_lesson), (true, None));
    s.daemon.stop().await;
}

/// A lesson files the new mail. Jev says that it does not belong there, also with the hint.
#[tokio::test]
async fn teach_me_names_a_doubt_of_jev_about_a_lesson() {
    let s = Session::start_with_lessons_and_a_hint().await;
    s.jev.is_deaf.store(true, Ordering::SeqCst);
    s.receive_incident(5).await;
    let seen = s.seen("subject mail-5").await[&s.jev.split];
    assert_eq!((seen.arm, seen.with), (HintArm::Check, Some(JevSays::Out)));
    assert_eq!(seen.doubts_lesson, Some(true));
    s.daemon.stop().await;
}
