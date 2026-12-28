//! Jev says with a hint the opposite of the vote of a trained model.

use super::*;
use crate::config::splits::UNLIMITED_DAILY_REQUESTS;
use crate::ops::splits::SplitTeachFeedback::{Accept, Reject};
use crate::splits::ResolutionSource::{Model, Personal};
use crate::splits::{ClaimedEvaluation, HintArm, HintForm, MailEvidence};
use crate::store::splits::hints_tests as hints;

const OUTAGE: [&str; 2] = [
    "Database service outage",
    "Production checkout is unavailable. Customers cannot place orders. Page the engineer now.",
];

const INVOICE: [&str; 2] = [
    "Invoice for March",
    "The invoice for March is ready. Please pay it in time.",
];

/// The worker looks at each conversation again that waits for the trained model.
fn look_again(db: &mut Connection) {
    while let Some(point) = reward::pending_point(db).unwrap() {
        assert!(write(db, |tx| reward::apply_point(tx, &point)));
    }
}

/// The person answers the suggestion for this conversation, and the model trains with it.
fn answer(
    db: &mut Connection,
    config: &SplitSnapshot,
    id: i64,
    feedback: SplitTeachFeedback,
    now: i64,
) {
    let request = SplitTeachFeedbackRequest {
        feedback,
        ..offer(db, config, id)
    };
    let admission = prepare_feedback(db, &request).unwrap();
    write(db, |tx| {
        rules::teach_feedback(tx, &request, &admission, now)
    });
    train(db);
    review(db);
    look_again(db);
}

/// What decides about conversation 20, and the number of the model that voted.
fn state(db: &Connection, config: &SplitSnapshot) -> (ResolutionSource, Option<i64>) {
    let model = db
        .query_row(
            "SELECT reward_version FROM split_memberships WHERE thread_id=20",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let resolutions = view::resolve_thread(db, 20, &[]).unwrap();
    (resolutions[&config.definitions[0].id].source, model)
}

/// A trained model files conversation 20 into the split. The person kept the other mail of this
/// sender out, so Rail asks Jev with this hint.
fn asked() -> (Connection, SplitSnapshot, ClaimedEvaluation) {
    asked_against(Reject)
}

/// The person answered a suggestion in this way, and the model votes like that about conversation
/// 20. The other mail of its sender was filed against it.
fn asked_against(feedback: SplitTeachFeedback) -> (Connection, SplitSnapshot, ClaimedEvaluation) {
    let (mut db, mut config) = fixture();
    config.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
    setup(&mut db, &mut config);
    answer(&mut db, &config, 1, feedback, hints::NOW - 90);
    let split = config.definitions[0].id;
    for id in [13, 14] {
        hints::mail(&mut db, 1, id, hints::NEWS);
        hints::file(&mut db, &config, id, split, feedback == Accept);
    }
    approve(&mut db, &config);
    hints::arrive(&mut db, 1, 20, hints::NEWS, OUTAGE, hints::NOW);
    look_again(&mut db);
    assert_eq!(state(&db, &config), (Personal, Some(1)));
    let claimed = hints::ask(&mut db, &config, 20).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Check);
    (db, config, claimed)
}

/// Jev says that the mail does not belong there.
fn questioned(fact: Option<MailEvidence>) -> (Connection, SplitSnapshot) {
    let (mut db, config, claimed) = asked();
    assert!(hints::reply_with(&mut db, &claimed, 0.5, Some(0.05), fact));
    assert_eq!(hints::doubt(&db, 20), Some((1, true)));
    (db, config)
}

fn approve(db: &mut Connection, config: &SplitSnapshot) {
    hints::allow(db, 1);
    hints::put_in_use(db, config.definitions[0].id, HintForm::Soft);
}

fn withdraw(db: &mut Connection) {
    db.execute("DELETE FROM split_hint_accounts", []).unwrap();
    assert_eq!(hints::steps(db), 1);
    look_again(db);
}

/// With a new kind of the mail, Rail ends every trained vote for it in the same moment. The doubt
/// is about the vote that filed the mail before.
#[test]
fn jev_against_a_trained_vote_keeps_the_mail_in_the_inbox() {
    for fact in [None, Some(MailEvidence::ActiveIncident)] {
        let (mut db, config) = questioned(fact);
        assert_eq!(state(&db, &config), (Model, None), "{fact:?}");
        look_again(&mut db);
        assert_eq!(state(&db, &config), (Model, None), "{fact:?}");
    }
}

/// The mail is in the Inbox anyway, so the end of this doubt does not touch the vote.
#[test]
fn a_vote_that_keeps_the_mail_out_stays_when_the_doubt_ends() {
    let (mut db, config, claimed) = asked_against(Accept);
    assert!(hints::reply_with(&mut db, &claimed, 0.5, Some(0.95), None));
    assert_eq!(hints::doubt(&db, 20), Some((-1, true)));
    assert_eq!(state(&db, &config), (Personal, Some(1)));
    db.execute("DELETE FROM split_hint_accounts", []).unwrap();
    assert_eq!(hints::steps(&mut db), 1);
    assert_eq!(hints::doubt(&db, 20), Some((-1, false)));
    assert_eq!(state(&db, &config), (Personal, Some(1)));
}

/// The worker of the trained model takes the mail in its order, and one that it cannot read would
/// stop it.
#[test]
fn the_trained_model_does_not_get_a_mail_that_nobody_can_read() {
    let (mut db, _) = questioned(None);
    let damage = "UPDATE messages SET subject=CAST(x'ff' AS TEXT) WHERE thread_id=20";
    assert_eq!(db.execute(damage, []).unwrap(), 1);
    db.execute("DELETE FROM split_hint_accounts", []).unwrap();
    assert_eq!(hints::steps(&mut db), 1);
    assert_eq!(hints::doubt(&db, 20), Some((1, false)));
    assert!(reward::pending_point(&db).unwrap().is_none());
}

/// A lesson filed this mail against a trained model. Jev says the same as the model. So the next
/// look at the Inbox stores the older vote, and then nobody has to answer.
#[test]
fn an_older_vote_that_agrees_with_jev_decides_about_the_mail() {
    let (mut db, mut config) = fixture();
    config.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
    setup(&mut db, &mut config);
    let split = config.definitions[0].id;
    answer(&mut db, &config, 1, Accept, hints::NOW - 90);
    hints::teach_at(
        &mut db,
        &config,
        (3, split),
        RuleDecision::Include,
        hints::NOW - 90,
    );
    for id in [13, 14] {
        hints::mail(&mut db, 1, id, hints::NEWS);
        hints::file(&mut db, &config, id, split, false);
    }
    approve(&mut db, &config);
    hints::arrive(&mut db, 1, 20, hints::NEWS, OUTAGE, hints::NOW);
    look_again(&mut db);
    assert_eq!(state(&db, &config), (Personal, None), "the lesson");
    let claimed = hints::ask(&mut db, &config, 20).unwrap();
    assert!(hints::reply_with(&mut db, &claimed, 0.5, Some(0.05), None));
    assert_eq!(hints::doubt(&db, 20), Some((1, true)));
    assert_eq!(waiting_mail(&db, &[1]).unwrap().total, 1);
    personal_review::request(&db, 1).unwrap();
    review(&mut db);
    assert_eq!(state(&db, &config), (Personal, Some(1)), "the vote");
    assert_eq!(waiting_mail(&db, &[1]).unwrap().total, 0);
}

/// The worker computes the votes for a page of the Inbox, and then it waits for the write lock.
/// The answer of Jev comes first.
#[test]
fn a_vote_from_before_the_answer_does_not_file_the_mail_again() {
    let (mut db, config, claimed) = asked();
    personal_review::request(&db, 1).unwrap();
    let this_mail = "UPDATE split_personal_reviews SET (folder,cursor)=(
        SELECT f.folder_id,f.rowid-1 FROM message_folders f
        JOIN messages m ON m.id=f.message_id WHERE m.thread_id=20)";
    assert_eq!(db.execute(this_mail, []).unwrap(), 1);
    let generation = runtime(&db).unwrap().generation;
    let page = personal_review::next_page(&db, generation)
        .unwrap()
        .unwrap();
    assert!(hints::reply_with(&mut db, &claimed, 0.5, Some(0.05), None));
    write(&mut db, |tx| personal_review::apply_page(tx, &page));
    assert_eq!(hints::doubt(&db, 20), Some((1, true)));
    assert_eq!(state(&db, &config), (Model, None));
}

#[test]
fn a_training_does_not_file_the_mail_again_and_a_later_answer_does() {
    let (mut db, config) = questioned(None);
    // The model trains with an answer about other mail. Its reason is still the older answer.
    let sender = "billing@example.test";
    hints::arrive(&mut db, 1, 21, sender, INVOICE, hints::NOW);
    look_again(&mut db);
    let claimed = hints::ask(&mut db, &config, 21).unwrap();
    assert!(hints::reply_with(&mut db, &claimed, 0.1, None, None));
    let suggestion = offer(&db, &config, 21).proposal.action;
    assert_eq!(suggestion, SplitTeachAction::Exclude);
    answer(&mut db, &config, 21, Accept, hints::NOW + 1);
    assert_eq!(state(&db, &config), (Model, None));
    // This answer is about mail like the doubted one.
    let suggestion = offer(&db, &config, 4).proposal.action;
    assert_eq!(suggestion, SplitTeachAction::Include);
    answer(&mut db, &config, 4, Accept, hints::NOW + 1);
    assert_eq!(state(&db, &config), (Personal, Some(3)));
}

#[test]
fn a_stop_of_the_hints_lets_a_trained_vote_file_the_mail() {
    let (mut db, config) = questioned(None);
    withdraw(&mut db);
    assert_eq!(state(&db, &config), (Personal, Some(1)));
    assert_eq!(hints::doubt(&db, 20), Some((1, false)));
}

/// The hints ended while this mail was outside the Inbox.
#[test]
fn a_trained_vote_files_a_mail_that_comes_back_after_the_end_of_its_doubt() {
    let (mut db, config) = questioned(None);
    let folder = hints::leave_the_inbox(&mut db, 20);
    withdraw(&mut db);
    assert_eq!(hints::doubt(&db, 20), Some((1, false)));
    hints::come_back(&mut db, 20, folder);
    look_again(&mut db);
    assert_eq!(state(&db, &config), (Personal, Some(1)));
}

/// The trained vote filed this mail before it left the Inbox, and then the doubt came back.
#[test]
fn no_trained_vote_files_a_mail_that_comes_back_after_the_return_of_its_doubt() {
    let (mut db, config) = questioned(None);
    withdraw(&mut db);
    assert_eq!(state(&db, &config), (Personal, Some(1)));
    let folder = hints::leave_the_inbox(&mut db, 20);
    approve(&mut db, &config);
    assert_eq!(hints::steps(&mut db), 1);
    assert_eq!(hints::doubt(&db, 20), Some((1, true)));
    hints::come_back(&mut db, 20, folder);
    look_again(&mut db);
    assert_eq!(state(&db, &config), (Model, None));
}

/// The model learned nothing in between, so its vote is older than the doubt.
#[test]
fn a_new_approval_takes_the_mail_back_from_a_trained_vote() {
    let (mut db, config) = questioned(None);
    withdraw(&mut db);
    assert_eq!(state(&db, &config), (Personal, Some(1)));
    approve(&mut db, &config);
    assert_eq!(hints::steps(&mut db), 1);
    look_again(&mut db);
    assert_eq!(hints::doubt(&db, 20), Some((1, true)));
    assert_eq!(state(&db, &config), (Model, None));
}
