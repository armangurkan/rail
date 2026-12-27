//! When the worker reports, and what it waits for.

use super::Reported;
use crate::error::ErrorClass::{Permanent, Transient};
use crate::ops::splits::SplitTeachingState::{self, NoText, Pending, Teaches, Trains};
use crate::ops::splits::{SplitLearnedNotice, SplitTeaching};
use crate::ops::{ErrorCode, OpError};
use crate::splits::RuleDecision::Include;
use crate::splits::service::choices::Known;
use crate::splits::service::reward_worker::{failed_for_good, record};
use crate::splits::service::{PendingWork, TrainingProgress, look_for_work, pending_work};
use crate::splits::service_test_support::{Fixture, NOW};
use crate::splits::service_tests::choices::{changed, choose, incidents, lessons, notes};
use crate::splits::{ConfigRevision, RulesRevision};
use crate::store::splits as repository;
use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::broadcast::Receiver;
use tokio::sync::{mpsc, watch};

/// The next report. Nobody wakes the worker for it.
async fn next(reports: &mut Receiver<SplitLearnedNotice>) -> SplitLearnedNotice {
    let report = tokio::time::timeout(Duration::from_secs(30), reports.recv());
    report.await.expect("a report").unwrap()
}

fn revision(fixture: &Fixture) -> RulesRevision {
    fixture.read(|conn| repository::runtime(conn).unwrap().rules_revision)
}

fn effect(state: SplitTeachingState, followers: u32) -> Option<SplitTeaching> {
    Some(SplitTeaching { state, followers })
}

/// A report without a new choice.
fn no_choice(fixture: &Fixture, teaches_similar: bool) -> SplitLearnedNotice {
    let rules = revision(fixture);
    SplitLearnedNotice {
        since: rules,
        through: rules,
        effect: None,
        teaches_similar,
    }
}

#[tokio::test]
async fn a_choice_is_reported_once_when_its_work_is_done() {
    let (fixture, split) = incidents(5).await;
    let mut reports = fixture.service.subscribe_learned();
    let since = revision(&fixture);
    choose(&fixture, split, 1, Include).await;
    fixture.service.wake().await.unwrap();
    let report = SplitLearnedNotice {
        since,
        through: revision(&fixture),
        effect: effect(Teaches, 2),
        teaches_similar: true,
    };
    assert_eq!(next(&mut reports).await, report);
    for _ in 0..3 {
        fixture.service.wake().await.unwrap();
    }
    assert!(reports.is_empty(), "nothing is new");
    fixture.shutdown().await;
}

/// Two quick choices make two reports, and the daemon can be busy in the meantime.
#[tokio::test]
async fn a_busy_reader_gets_each_report() {
    let (fixture, split) = incidents(4).await;
    let mut busy = fixture.service.subscribe_learned();
    let mut quick = fixture.service.subscribe_learned();
    let mut sent = Vec::new();
    for id in [1, 2] {
        choose(&fixture, split, id, Include).await;
        fixture.service.wake().await.unwrap();
        sent.push(next(&mut quick).await);
    }
    for report in sent {
        assert_eq!(next(&mut busy).await, report);
    }
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_worker_that_starts_reports_nothing() {
    let (mut fixture, _) = taught().await;
    fixture.reopen_service().await;
    let reports = fixture.service.subscribe_learned();
    fixture.enable().await;
    for _ in 0..3 {
        fixture.service.wake().await.unwrap();
    }
    assert!(reports.is_empty(), "an old choice is no news");
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_choice_just_before_a_change_of_settings_is_reported() {
    let (mut fixture, split) = incidents(5).await;
    let mut reports = fixture.service.subscribe_learned();
    let since = revision(&fixture);
    choose(&fixture, split, 1, Include).await;
    fixture.snapshot.daily_request_limit += 1;
    fixture.enable().await;
    let report = next(&mut reports).await;
    assert_eq!((report.since, report.through), (since, revision(&fixture)));
    assert_eq!(report.effect, effect(Teaches, 2));
    fixture.shutdown().await;
}

/// A new worker writes the lessons of 80 old choices. That needs more than one pass.
#[tokio::test]
async fn a_choice_during_the_first_job_is_reported() {
    let (mut fixture, split) = incidents(83).await;
    for id in 1..=80 {
        choose(&fixture, split, id, Include).await;
    }
    fixture.reopen_service().await;
    let mut reports = fixture.service.subscribe_learned();
    let since = revision(&fixture);
    fixture.enable().await;
    assert!(lessons(&fixture).len() < 80);
    choose(&fixture, split, 81, Include).await;
    let report = next(&mut reports).await;
    assert_eq!((report.since, report.through), (since, revision(&fixture)));
    assert_eq!(report.effect, effect(Teaches, 1));
    fixture.shutdown().await;
}

#[tokio::test]
async fn the_switch_is_reported_when_its_work_is_done() {
    let (mut fixture, split) = incidents(81).await;
    for id in 1..=80 {
        choose(&fixture, split, id, Include).await;
    }
    let mut reports = fixture.service.subscribe_learned();
    fixture.service.wake().await.unwrap();
    assert_eq!(next(&mut reports).await.through, revision(&fixture));
    assert_eq!(lessons(&fixture).len(), 80);
    for (teaches, taught) in [(false, 0), (true, 80)] {
        fixture.snapshot.teach_similar = teaches;
        fixture.enable().await;
        assert_eq!(next(&mut reports).await, no_choice(&fixture, teaches));
        assert_eq!(lessons(&fixture).len(), taught);
    }
    fixture.shutdown().await;
}

/// Save the settings with split inboxes on or off.
async fn save(fixture: &mut Fixture, on: bool) {
    fixture.snapshot.enabled = on;
    fixture.snapshot.revision = ConfigRevision::from_bytes(&[on.into()]);
    fixture.enable().await;
    fixture.service.wake().await.unwrap();
}

/// The guide says so for the way back to an older Rail.
#[tokio::test]
async fn the_switch_deletes_only_while_split_inboxes_are_on() {
    let (mut fixture, split) = incidents(2).await;
    let kept = |fixture: &Fixture| (lessons(fixture).len(), notes(fixture));
    let mut reports = fixture.service.subscribe_learned();
    choose(&fixture, split, 1, Include).await;
    fixture.service.wake().await.unwrap();
    next(&mut reports).await;
    fixture.snapshot.teach_similar = false;
    save(&mut fixture, false).await;
    assert_eq!(kept(&fixture), (1, 1));
    assert!(reports.is_empty());
    save(&mut fixture, true).await;
    assert_eq!(next(&mut reports).await, no_choice(&fixture, false));
    assert_eq!(kept(&fixture), (0, 0));
    fixture.shutdown().await;
}

/// What a look at the work of a settled worker finds. The windows know nothing yet.
/// The clock of the lessons, and what the worker knows when it has read each choice.
fn all_read(fixture: &Fixture) -> (i64, Known) {
    let (lessons, stamp) = fixture.read(|conn| {
        let runtime = repository::runtime(conn).unwrap();
        (
            repository::personal_review::lesson_clock(conn).unwrap(),
            repository::choices::stamp(conn, &runtime, true).unwrap(),
        )
    });
    let known = Known {
        teach_similar: true,
        settled: Some(stamp),
        reported: Reported::new(RulesRevision(0), true),
        training_failed: false,
        pages: 1,
    };
    (lessons, known)
}

async fn look(fixture: &Fixture) -> PendingWork {
    let (lessons, known) = all_read(fixture);
    let work = pending_work(fixture.db.clone(), NOW, Some(lessons), Some(known)).await;
    work.unwrap().expect("the store has its first index")
}

/// Conversation 1 has a lesson, and conversation 3 follows it.
async fn taught() -> (Fixture, Connection) {
    let (fixture, split) = incidents(3).await;
    let mut reports = fixture.service.subscribe_learned();
    choose(&fixture, split, 1, Include).await;
    fixture.service.wake().await.unwrap();
    assert_eq!(next(&mut reports).await.effect, effect(Teaches, 1));
    let store = Connection::open(&fixture.db).unwrap();
    (fixture, store)
}

fn ask_for_a_look_at_the_inbox(store: &Connection) {
    let asked = "INSERT INTO split_personal_reviews(account_id,token,folder,cursor,until_row,pages)
        SELECT account_id,randomblob(16),0,0,9223372036854775807,0 FROM threads WHERE id=1";
    assert_eq!(store.execute(asked, []).unwrap(), 1);
}

#[tokio::test]
async fn a_report_waits_for_the_look_at_the_inbox() {
    let (fixture, store) = taught().await;
    assert_eq!(
        look(&fixture).await.learned.unwrap().effect,
        effect(Teaches, 1)
    );
    ask_for_a_look_at_the_inbox(&store);
    let work = look(&fixture).await;
    assert!(work.personal.is_some());
    assert_eq!(work.learned, None);
    fixture.shutdown().await;
}

/// The text can come after the choice. Teach me names another reason then.
#[tokio::test]
async fn a_choice_that_was_read_again_is_news() {
    let (fixture, split) = incidents(3).await;
    let mut reports = fixture.service.subscribe_learned();
    let store = Connection::open(&fixture.db).unwrap();
    let run = |statement| assert_eq!(store.execute(statement, []).unwrap(), 1);
    run("DELETE FROM split_verified_bodies WHERE message_id=1");
    choose(&fixture, split, 1, Include).await;
    fixture.service.wake().await.unwrap();
    assert_eq!(next(&mut reports).await.effect, effect(NoText, 0));
    run("UPDATE messages SET subject='Ok',body_text='Ok' WHERE id=1");
    crate::store::mark_split_fixture_bodies(&store).unwrap();
    changed(&fixture, vec![1]).await;
    fixture.service.wake().await.unwrap();
    assert_eq!(next(&mut reports).await, no_choice(&fixture, true));
    assert!(lessons(&fixture).is_empty());
    fixture.shutdown().await;
}

/// More or less mail can follow an older choice then.
#[tokio::test]
async fn a_look_at_the_inbox_is_news() {
    let (fixture, store) = taught().await;
    let mut reports = fixture.service.subscribe_learned();
    ask_for_a_look_at_the_inbox(&store);
    fixture.service.wake().await.unwrap();
    assert_eq!(next(&mut reports).await, no_choice(&fixture, true));
    fixture.shutdown().await;
}

/// The only lesson becomes an answer to a suggestion, and the model must learn from it.
fn answer(store: &Connection) {
    let answer = "UPDATE split_personal_examples SET fact=NULL,shown=1";
    assert_eq!(store.execute(answer, []).unwrap(), 1);
    let train = "INSERT INTO split_reward_models(account_id,split_id,wanted,active)
        SELECT account_id,split_id,2,1 FROM split_personal_examples";
    assert_eq!(store.execute(train, []).unwrap(), 1);
}

/// An answer to a suggestion acts after the model has learned from it.
#[tokio::test]
async fn an_answer_is_reported_after_its_training() {
    let (fixture, store) = taught().await;
    answer(&store);
    let work = look(&fixture).await;
    assert!(work.learning);
    assert_eq!(work.learned, None);
    store
        .execute("UPDATE split_reward_models SET active=2", [])
        .unwrap();
    let work = look(&fixture).await;
    assert!(!work.learning);
    assert_eq!(work.learned.unwrap().effect, effect(Trains, 1));
    fixture.shutdown().await;
}

/// A connection where the training ends when it first asks for a look at the Inbox.
fn reader_that_ends_the_training(fixture: &Fixture) -> Connection {
    let (db, ended) = (fixture.db.clone(), AtomicBool::new(false));
    let training_ends = move |_: &mut Context<'_>| {
        if !ended.swap(true, Ordering::Relaxed) {
            let end = "BEGIN IMMEDIATE;
                UPDATE split_reward_models SET active=wanted;
                INSERT INTO split_personal_reviews(account_id,token,until_row)
                    SELECT account_id,randomblob(16),0 FROM split_reward_models;
                COMMIT;";
            Connection::open(&db)?.execute_batch(end)?;
        }
        Ok(false)
    };
    let reader = Connection::open(&fixture.db).unwrap();
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    let made = reader.create_scalar_function("training_ends", 0, flags, training_ends);
    made.unwrap();
    let view = "CREATE TEMP VIEW split_personal_reviews AS
        SELECT * FROM main.split_personal_reviews
        UNION ALL SELECT * FROM main.split_personal_reviews WHERE training_ends()";
    reader.execute_batch(view).unwrap();
    reader
}

/// The end of a training is a new model and a wish for a look at the Inbox. One look of the
/// worker must not see only a part of that.
#[tokio::test]
async fn a_training_that_ends_during_a_look_brings_no_early_report() {
    let (fixture, store) = taught().await;
    answer(&store);
    let (lessons, known) = all_read(&fixture);
    let reader = reader_that_ends_the_training(&fixture);
    let work = look_for_work(&reader, NOW, Some(lessons), Some(known)).unwrap();
    let work = work.expect("the store has its first index");
    let trained = "SELECT COUNT(*) FROM split_reward_models WHERE wanted=active";
    assert_eq!(fixture.scalar(trained), 1, "the training has ended");
    assert_eq!(work.learned, None);
    assert!(work.learning);
    fixture.shutdown().await;
}

/// Wakes the worker until it reports.
async fn reported(
    fixture: &Fixture,
    reports: &mut Receiver<SplitLearnedNotice>,
) -> Option<SplitTeaching> {
    let woken = async {
        while reports.is_empty() {
            fixture.service.wake().await.unwrap();
        }
    };
    let limit = Duration::from_secs(30);
    let woken = tokio::time::timeout(limit, woken).await;
    woken.expect("a report");
    next(reports).await.effect
}

/// The answer about conversation 1 cannot train the model.
async fn refused_answer() -> (Fixture, Connection, Receiver<SplitLearnedNotice>) {
    let (fixture, store) = taught().await;
    let reports = fixture.service.subscribe_learned();
    let refuse = "CREATE TRIGGER refused BEFORE UPDATE ON split_reward_models
        BEGIN SELECT RAISE(ABORT,'refused'); END";
    store.execute_batch(refuse).unwrap();
    choose(&fixture, fixture.snapshot.definitions[0].id, 1, Include).await;
    answer(&store);
    (fixture, store, reports)
}

/// The windows know that the model did not learn from the answer.
async fn failed_training() -> (Fixture, Connection, Receiver<SplitLearnedNotice>) {
    let (fixture, store, mut reports) = refused_answer().await;
    assert_eq!(reported(&fixture, &mut reports).await, effect(Pending, 0));
    (fixture, store, reports)
}

/// The worker can read a new model before the training says that it worked.
async fn training_worked(fixture: &Fixture) {
    let training = fixture.service.subscribe_training();
    let said = async {
        while training.borrow().failed {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let said = tokio::time::timeout(Duration::from_secs(30), said).await;
    said.expect("a training that worked");
}

/// The worker answers a wake with the next try. A wake for each failure would never end.
#[test]
fn only_the_first_of_several_failures_wakes_the_worker() {
    let (training, _) = watch::channel(TrainingProgress::default());
    let (worker, commands) = mpsc::channel(8);
    let after = |failed| {
        record(&training, &worker, failed);
        assert_eq!(training.borrow().failed, failed);
        commands.len()
    };
    assert_eq!(
        [false, true, true, false, false, true].map(after),
        [0, 1, 1, 1, 1, 2]
    );
}

/// A failed training writes nothing, so no commit wakes the worker for the report that waits.
#[tokio::test]
async fn a_training_that_fails_wakes_the_worker() {
    let (fixture, _store, mut reports) = refused_answer().await;
    let (begins, begin) = fixture.service.pause_before_pass();
    fixture.service.notify();
    begins.await.unwrap();
    let (woken, go_on) = fixture.service.pause_before_pass();
    begin.send(()).unwrap();
    let woken = tokio::time::timeout(Duration::from_secs(30), woken).await;
    woken.expect("a second pass").unwrap();
    go_on.send(()).unwrap();
    assert_eq!(next(&mut reports).await.effect, effect(Pending, 0));
    fixture.shutdown().await;
}

#[test]
fn a_busy_store_is_no_failed_training() {
    let error = |class| Err(OpError::new(ErrorCode::Store, class, "no training"));
    assert!(!failed_for_good(&error(Transient)));
    assert!(failed_for_good(&error(Permanent)));
}

/// The daemon sends each notice of this channel to every window.
#[tokio::test]
async fn a_look_of_the_trained_model_sends_no_notice() {
    let (fixture, store) = taught().await;
    let training = fixture.service.subscribe_training();
    let waiting = || fixture.scalar("SELECT COUNT(*) FROM split_reward_recheck");
    // The second look begins after the first one has said how it ended.
    for _ in 0..2 {
        let look = "INSERT INTO split_reward_recheck(thread_id,nonce) VALUES(1,randomblob(16))";
        assert_eq!(store.execute(look, []).unwrap(), 1);
        let looked = async {
            while waiting() != 0 {
                fixture.service.wake().await.unwrap();
            }
        };
        let looked = tokio::time::timeout(Duration::from_secs(30), looked).await;
        looked.expect("a look of the trained model");
    }
    assert!(!training.has_changed().unwrap());
    fixture.shutdown().await;
}

/// Its answer never acts, and each report about a later choice would wait for that.
#[tokio::test]
async fn a_training_that_fails_holds_no_report_up() {
    let (fixture, _store, mut reports) = failed_training().await;
    choose(&fixture, fixture.snapshot.definitions[0].id, 2, Include).await;
    assert_eq!(reported(&fixture, &mut reports).await, effect(Teaches, 0));
    fixture.shutdown().await;
}

#[tokio::test]
async fn an_answer_waits_again_after_a_training_that_works() {
    let (fixture, store, mut reports) = failed_training().await;
    store.execute_batch("DROP TRIGGER refused").unwrap();
    // The look at the Inbox with the new model is news.
    assert_eq!(reported(&fixture, &mut reports).await, None);
    training_worked(&fixture).await;
    let again = "UPDATE split_reward_models SET wanted=wanted+1";
    assert_eq!(store.execute(again, []).unwrap(), 1);
    choose(&fixture, fixture.snapshot.definitions[0].id, 1, Include).await;
    let effect = reported(&fixture, &mut reports).await.unwrap();
    assert_eq!(effect.state, Trains);
    fixture.shutdown().await;
}

/// After "Delete saved split data" the store counts its choices from the start.
#[tokio::test]
async fn a_store_that_counts_from_the_start_is_reported() {
    let (fixture, _) = taught().await;
    let (old, now) = (RulesRevision(50), revision(&fixture));
    let report = fixture.read(|conn| {
        let runtime = repository::runtime(conn).unwrap();
        let next = Reported::new(old, true).next(conn, &runtime, true, false);
        next.unwrap().expect("a report")
    });
    assert_eq!((report.since, report.through), (old, now));
    assert_eq!(report.effect, None);
    fixture.shutdown().await;
}

/// One choice without an answer must not hold up the reports about the next ones.
#[tokio::test]
async fn a_report_waits_for_nothing_but_the_training() {
    let (fixture, store) = taught().await;
    for lost in [
        "DELETE FROM split_personal_examples",
        "DELETE FROM split_choice_notes",
        "DELETE FROM split_personal_reviews",
    ] {
        store.execute(lost, []).unwrap();
    }
    assert_eq!(
        look(&fixture).await.learned.unwrap().effect,
        effect(Pending, 0)
    );
    fixture.shutdown().await;
}
