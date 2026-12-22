//! The last look before a question goes to the hosted model: a preparation of mail that did not
//! change. The lessons answer the questions that are still open, and every other decision stays.

use super::super::personal::seed_model_prediction;
use super::*;
use crate::store::splits::personal_review::settle_jobs;

fn input_of_three(db: &Connection) -> PreparedInput {
    let thread = thread_ref(db, 3).unwrap().unwrap();
    crate::store::splits::personal::bounded_input(db, &thread)
        .unwrap()
        .unwrap()
}

/// Conversation 3 is prepared, and the vote of a trained model files it. Also returns its input.
fn voted_and_prepared() -> (Connection, SplitSnapshot, PreparedInput) {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    reject(&mut db, &config, 1);
    train(&mut db);
    let input = input_of_three(&db);
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    review(&mut db);
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
    assert_eq!(recorded_vote(&db), Some(1));
    (db, config, input)
}

/// Counts every row that this connection inserted, changed or deleted.
fn rows_written(db: &Connection) -> i64 {
    db.query_row("SELECT total_changes()", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_lesson_answers_a_question_whose_vote_lost_its_model() {
    let (mut db, config, input) = voted_and_prepared();
    let split = config.definitions[0].id;
    // The model learned from conversation 1 only, so it leaves with that example.
    let read = teach_read(&db, &read_request(&db, &config, 1)).unwrap();
    let forget = SplitTeachApplyRequest {
        forget_example: true,
        ..choice(&read, split)
    };
    write(&mut db, |tx| rules::teach_apply(tx, &forget, 9));
    write(&mut db, settle_jobs);
    assert_eq!(third(&db, &config), (ResolutionSource::None, true));
    assert_eq!(recorded_vote(&db), Some(1), "the old vote is still marked");
    teach_with_a_fifth(&mut db, &config, split);
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
}

#[test]
fn a_lesson_answers_the_open_question_beside_the_vote_of_another_split() {
    let (mut db, mut config, input) = voted_and_prepared();
    ask_a_second_question(&mut db, &mut config);
    let second = config.definitions[1].id;
    teach_with_a_fifth(&mut db, &config, second);
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    let resolved = view::resolve_thread(&db, 3, &[]).unwrap();
    assert_eq!(resolved[&second].source, ResolutionSource::Personal);
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
}

/// A stored answer of the hosted model holds whatever it says: yes, unsure or no.
#[test]
fn a_lesson_answers_the_open_question_beside_the_hosted_answer_of_another_split() {
    for hosted in [0.99, 0.5, 0.1] {
        let (mut db, mut config) = fixture();
        setup(&mut db, &mut config);
        let mut outages = definition();
        outages.name = "Outages".into();
        outages.question = "Active customer outages".into();
        config.definitions.push(outages);
        config.revision = ConfigRevision::from_bytes(b"two questions");
        write(&mut db, |tx| reconcile(tx, &config));
        let (first, second) = (config.definitions[0].id, config.definitions[1].id);
        let sources = |db: &Connection| {
            let resolved = view::resolve_thread(db, 3, &[]).unwrap();
            (resolved[&first].source, resolved[&second].source)
        };
        let input = input_of_three(&db);
        seed_model_prediction(&mut db, 3, first);
        let answer = "UPDATE split_predictions SET probability=?1 WHERE thread_id=3";
        assert_eq!(db.execute(answer, [hosted]).unwrap(), 1);
        write(&mut db, |tx| view::reproject(tx, &[3]));
        // Both splits have a lesson that fits conversation 3.
        teach_with_a_fifth(&mut db, &config, first);
        let read = teach_read(&db, &read_request(&db, &config, 5)).unwrap();
        let lesson = SplitTeachApplyRequest {
            learn_similar: true,
            ..choice(&read, second)
        };
        write(&mut db, |tx| rules::teach_apply(tx, &lesson, 9));
        let before = (ResolutionSource::Model, ResolutionSource::None);
        assert_eq!(sources(&db), before, "hosted: {hosted}");
        assert!(write(&mut db, |tx| prepare(tx, &input)));
        let after = (ResolutionSource::Model, ResolutionSource::Personal);
        assert_eq!(sources(&db), after, "hosted: {hosted}");
    }
}

#[test]
fn a_repeated_preparation_writes_nothing() {
    const NEWSLETTER: &str = "UPDATE messages SET subject='Community newsletter',body_text=
        'Read our latest articles and attend our webinar.' WHERE thread_id=3";
    const THANKS: &str = "UPDATE messages SET body_text='Thanks' WHERE thread_id=3";
    let filed = (ResolutionSource::Personal, false);
    let open = (ResolutionSource::None, true);
    for (case, mail, has_lesson, state) in [
        ("a lesson fits", "", true, filed),
        ("no lesson fits", NEWSLETTER, true, open),
        ("too little text to compare", THANKS, true, open),
        ("the account has no lesson", "", false, open),
    ] {
        let (mut db, mut config) = fixture();
        setup(&mut db, &mut config);
        db.execute_batch(mail).unwrap();
        if has_lesson {
            teach_with_a_fifth(&mut db, &config, config.definitions[0].id);
        }
        let input = input_of_three(&db);
        assert!(write(&mut db, |tx| prepare(tx, &input)));
        assert_eq!(third(&db, &config), state, "{case}");
        let written = rows_written(&db);
        assert!(write(&mut db, |tx| prepare(tx, &input)));
        assert_eq!(rows_written(&db), written, "{case}");
    }
}
