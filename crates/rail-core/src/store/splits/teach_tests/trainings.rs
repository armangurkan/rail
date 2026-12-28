//! What Rail remembers about the last training of the local model of a split.

use std::time::Duration;

use super::*;
use crate::ops::daemon::SplitTrainingStatus;
use crate::ops::splits::SplitTrainingReport;
use crate::store::splits::hints::read::learning;

/// What the window names about the only split of this account.
fn told(db: &Connection, config: &SplitSnapshot, account: i64) -> Option<SplitTrainingReport> {
    let split = config.definitions[0].id.to_string();
    reward::last_training(db, account, &split).unwrap()
}

fn clock(db: &Connection) -> i64 {
    db.query_row("SELECT unixepoch()", [], |row| row.get(0))
        .unwrap()
}

/// The person rejected the suggestion for conversation 1, and Rail did not train yet.
fn rejected() -> (Connection, SplitSnapshot) {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    reject(&mut db, &config, 1);
    (db, config)
}

/// The person says that this conversation does not belong to the split. This is an answer too when
/// the model suggests nothing.
fn leave_out(db: &mut Connection, config: &SplitSnapshot, id: i64) {
    let request = SplitTeachFeedbackRequest {
        feedback: SplitTeachFeedback::CorrectExclude,
        ..offer(db, config, id)
    };
    let admission = prepare_feedback(db, &request).unwrap();
    write(db, |tx| rules::teach_feedback(tx, &request, &admission, 9));
}

#[test]
fn a_published_training_is_remembered_with_its_time() {
    let (mut db, config) = rejected();
    assert_eq!(told(&db, &config, 1), None);
    let before = clock(&db);
    train(&mut db);
    let report = told(&db, &config, 1).unwrap();
    assert!((before..=clock(&db)).contains(&report.finished_at));
    let expected = SplitTrainingStatus {
        backend: "cpu".into(),
        device_name: None,
        fallback_reason: None,
        signed_examples: 1,
    };
    assert_eq!(report.status, expected);
    assert_eq!(told(&db, &config, 2), None);
}

#[test]
fn a_training_is_remembered_with_its_device_its_reason_and_its_length() {
    let (mut db, config) = rejected();
    train(&mut db);
    let split = config.definitions[0].id.to_string();
    let status = SplitTrainingStatus {
        backend: "gpu".into(),
        device_name: Some("Test device".into()),
        fallback_reason: Some("a reason".into()),
        signed_examples: 34,
    };
    for (micros, milliseconds) in [(8_900, 8), (900, 0)] {
        let fit = (status.clone(), Duration::from_micros(micros));
        write(&mut db, |tx| {
            reward::record_training(tx, (1, &split), Some(&fit))
        });
        let report = told(&db, &config, 1).unwrap();
        assert_eq!(report.milliseconds, milliseconds);
        assert_eq!(report.status, status);
    }
}

/// The person changed the list of splits while Rail trained. Rail uses no new model before the new
/// list is ready, and then it trains again.
#[test]
fn a_training_that_is_not_published_leaves_the_older_report() {
    let (mut db, mut config) = rejected();
    train(&mut db);
    let old = "UPDATE split_trainings SET finished_at=5";
    assert_eq!(db.execute(old, []).unwrap(), 1);
    let older = told(&db, &config, 1);
    leave_out(&mut db, &config, 3);
    let late = reward::candidate(&db).unwrap().unwrap().train();
    config.definitions[0].name = "Another name".into();
    config.revision = ConfigRevision::from_bytes(b"another name");
    write(&mut db, |tx| begin_reconcile(tx, &config));
    assert!(!write(&mut db, |tx| reward::publish(tx, &late)));
    assert_eq!(told(&db, &config, 1), older);
    write(&mut db, |tx| reconcile(tx, &config));
    train(&mut db);
    let newer = told(&db, &config, 1).unwrap();
    assert_eq!(newer.status.signed_examples, 2);
    assert_ne!(newer.finished_at, 5);
}

/// The person takes back the only answer, so its model ends at once. The old report also stays away
/// when the next answer comes and Rail did not train with it yet.
#[test]
fn a_split_whose_last_example_is_gone_has_no_report() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    let read = teach_read(&db, &read_request(&db, &config, 1)).unwrap();
    let request = offer(&db, &config, 1);
    let base = choice(&read, request.split_id);
    let admission = prepare_feedback(&db, &request).unwrap();
    let saved = write(&mut db, |tx| {
        rules::teach_feedback(tx, &request, &admission, 20)
    });
    train(&mut db);
    assert!(told(&db, &config, 1).is_some());
    let undo = undo_choice(&base, &saved);
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 21));
    assert!(reward::candidate(&db).unwrap().is_none());
    assert_eq!(told(&db, &config, 1), None);
    reject(&mut db, &config, 1);
    assert_eq!(told(&db, &config, 1), None);
    train(&mut db);
    assert!(told(&db, &config, 1).is_some());
}

/// Rail cannot read the words of a stored example any more, so the new model is empty.
#[test]
fn a_model_without_a_training_has_no_report() {
    let (mut db, config) = rejected();
    train(&mut db);
    leave_out(&mut db, &config, 3);
    let damage = "UPDATE split_personal_examples SET features=X'FF'";
    assert_eq!(db.execute(damage, []).unwrap(), 2);
    train(&mut db);
    assert_eq!(told(&db, &config, 1), None);
}

/// The model of the first split of account 1 lost its last example.
#[test]
fn a_model_without_a_training_takes_no_other_report_away() {
    let (mut db, config) = voted_with_a_second_split();
    let [first, second] = [0, 1].map(|at| config.definitions[at].id.to_string());
    let status = SplitTrainingStatus {
        backend: "cpu".into(),
        device_name: None,
        fallback_reason: None,
        signed_examples: 34,
    };
    let fit = Some((status, Duration::from_millis(8)));
    for (at, fit) in [
        ((1, &*first), fit.as_ref()),
        ((1, &*second), fit.as_ref()),
        ((2, &*first), fit.as_ref()),
        ((1, &*first), None),
    ] {
        write(&mut db, |tx| reward::record_training(tx, at, fit));
    }
    let sql = "SELECT account_id,split_id FROM split_trainings ORDER BY account_id";
    let mut left = db.prepare(sql).unwrap();
    let left: Vec<(i64, String)> = left
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(left, [(1, second), (2, first)]);
}

#[test]
fn a_training_is_told_beside_its_split_and_account() {
    let (db, config) = voted_with_a_second_split();
    let report = told(&db, &config, 1);
    assert!(report.is_some());
    let accounts = learning(&db).unwrap().into_iter();
    let named: Vec<Vec<_>> = accounts
        .map(|account| account.splits.into_iter().map(|row| row.training).collect())
        .collect();
    assert_eq!(named, [vec![report, None], vec![None, None]]);
}

#[test]
fn a_store_without_the_table_trains_and_has_no_report() {
    let (mut db, config) = rejected();
    db.execute("DROP TABLE split_trainings", []).unwrap();
    train(&mut db);
    assert_eq!(told(&db, &config, 1), None);
}
