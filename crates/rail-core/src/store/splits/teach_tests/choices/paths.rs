//! Each way to make a choice, and each way to take it back.

use super::*;
use crate::ops::splits::{
    SplitRouteRequest, SplitRouteResponse, SplitTeachAction, SplitTeachBulkUndoRequest,
};
use crate::store::splits::teach_tests::reward_learning;

fn file(db: &mut Connection, change: &SplitRouteRequest) -> SplitRouteResponse {
    write(db, |tx| route(tx, change, NOW + 1))
}

#[test]
fn a_move_teaches_the_source_and_the_destination() {
    let (mut db, config) = readable();
    let change = request(&db, &config, &[1, 3]);
    file(&mut db, &change);
    teach_choices(&mut db, &config);
    let taught = [
        (1, 0, -1, true),
        (1, 1, 1, true),
        (3, 0, -1, true),
        (3, 1, 1, true),
    ];
    assert_eq!(lessons(&db, &config), taught);
}

/// Each split has its own note about the mail: for its saved example, or for its choice.
#[test]
fn a_conversation_teaches_one_split_beside_its_saved_example_for_another() {
    let (mut db, config) = readable();
    save(&mut db, &config, 1, Include, true, false);
    teach_choices(&mut db, &config);
    let change = SplitRouteRequest {
        source_split_id: None,
        ..request(&db, &config, &[1])
    };
    file(&mut db, &change);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, false), (1, 1, 1, true)]);
}

#[test]
fn adding_and_removing_teach() {
    for (source, destination, taught) in [
        (None, Some(1), (1, 1, 1, true)),
        (Some(0), None, (1, 0, -1, true)),
    ] {
        let (mut db, config) = readable();
        let split = |at: usize| config.definitions[at].id;
        let change = SplitRouteRequest {
            source_split_id: source.map(split),
            destination_split_id: destination.map(split),
            ..request(&db, &config, &[1])
        };
        file(&mut db, &change);
        teach_choices(&mut db, &config);
        assert_eq!(lessons(&db, &config), [taught]);
    }
}

#[test]
fn the_answer_for_one_conversation_teaches() {
    for (answer, decision) in [(Include, 1), (Exclude, -1)] {
        let (mut db, config) = readable();
        choose(&mut db, &config, 1, answer);
        teach_choices(&mut db, &config);
        assert_eq!(lessons(&db, &config), [(1, 0, decision, true)]);
        assert_eq!(notes(&db), [(1, None)]);
    }
}

/// The group answer itself teaches from each mail that has a text. The job adds the rest later.
#[test]
fn a_group_answer_teaches_each_conversation() {
    let (mut db, config) = readable();
    db.execute("UPDATE messages SET body_text='' WHERE thread_id=3", [])
        .unwrap();
    teach_together(&mut db, &config, &[1, 3]);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, false)]);
    contents(&db, 3, "Pager alert 0103", ALERT);
    write(&mut db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    teach_choices(&mut db, &config);
    let taught = [(1, 0, 1, false), (3, 0, 1, true)];
    assert_eq!(lessons(&db, &config), taught);
}

#[test]
fn an_undo_takes_the_lesson_back() {
    let (mut db, config) = readable();
    let change = request(&db, &config, &[1]);
    let moved = file(&mut db, &change);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config).len(), 2);
    write(&mut db, |tx| undo(tx, moved.undo_token, NOW + 2));
    teach_choices(&mut db, &config);
    assert_eq!((lessons(&db, &config), notes(&db)), (vec![], vec![]));

    let answer = choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config).len(), 1);
    undo_answer(&mut db, &answer);
    teach_choices(&mut db, &config);
    assert_eq!((lessons(&db, &config), notes(&db)), (vec![], vec![]));
}

#[test]
fn a_reset_takes_the_lesson_back_and_keeps_a_saved_example() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    save(&mut db, &config, 3, Include, true, false);
    teach_choices(&mut db, &config);
    let both = [(1, 0, 1, true), (3, 0, 1, false)];
    assert_eq!(lessons(&db, &config), both);
    for id in [1, 3] {
        reset(&mut db, &config, id);
    }
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(3, 0, 1, false)]);
}

/// The person pressed `t` and took the choice back.
#[test]
fn a_saved_example_without_a_choice_does_not_file_its_own_conversation() {
    let (mut db, config) = readable();
    save(&mut db, &config, 1, Include, true, false);
    reset(&mut db, &config, 1);
    teach_choices(&mut db, &config);
    write(&mut db, |tx| mark_dirty(tx, &[1, 3], DirtyReason::Semantic));
    review(&mut db);
    assert_eq!(inside(&db, &config, &[1, 3]), [3]);
}

/// The person pressed `t` and took the choice back before the job looked at it.
#[test]
fn a_saved_example_without_a_choice_gets_its_note() {
    let (mut db, config) = readable();
    save(&mut db, &config, 1, Include, true, false);
    reset(&mut db, &config, 1);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, false)]);
    assert_eq!(notes(&db), [(1, None)]);
}

#[test]
fn a_reset_takes_the_note_of_unusable_mail_away() {
    let (mut db, config) = readable();
    db.execute("UPDATE messages SET body_text='' WHERE thread_id=1", [])
        .unwrap();
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert_eq!(notes(&db), [(1, Some("no_text".into()))]);
    reset(&mut db, &config, 1);
    teach_choices(&mut db, &config);
    assert_eq!(notes(&db), []);
}

#[test]
fn the_opposite_choice_replaces_the_lesson() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    let opposite = choose(&mut db, &config, 1, Exclude);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, -1, true)]);
    undo_answer(&mut db, &opposite);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
}

#[test]
fn a_saved_example_wins_over_a_plain_choice() {
    let (mut db, config) = readable();
    save(&mut db, &config, 1, Include, true, false);
    teach_choices(&mut db, &config);
    choose(&mut db, &config, 1, Exclude);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, false)]);
}

/// Conversation 1 has an example of **Teach similar mail**, or of an answer to a suggestion.
fn with_an_example(of_a_suggestion: bool) -> (Connection, SplitSnapshot, RuleDecision) {
    let (mut db, mut config) = fixture();
    reward_learning::setup(&mut db, &mut config);
    if of_a_suggestion {
        let answer = reward_learning::offer(&db, &config, 1);
        let proof = prepare_feedback(&db, &answer).unwrap();
        write(&mut db, |tx| {
            rules::teach_feedback(tx, &answer, &proof, NOW + 7)
        });
    } else {
        save(&mut db, &config, 1, Include, true, false);
    }
    teach_choices(&mut db, &config);
    let opposite = if saved(&db)[0].2 == 1 {
        Exclude
    } else {
        Include
    };
    (db, config, opposite)
}

/// The same answer for conversations 1 and 3, whatever the window suggests.
pub(super) fn answer_together(
    db: &mut Connection,
    config: &SplitSnapshot,
    answer: RuleDecision,
    now: i64,
) -> SplitTeachBulkUndoRequest {
    let read = bulk::preview(db, config, &[1, 3]);
    let mut group = bulk::request(&read);
    group.decision = answer;
    for (item, row) in group.items.iter_mut().zip(&read.rows) {
        let proposal = row.proposal.clone();
        item.proposal = proposal.filter(|shown| shown.action != SplitTeachAction::Abstain);
    }
    let proof = prepare_bulk_feedback(db, &group).unwrap();
    let result = write(db, |tx| rules::teach_bulk_apply(tx, &group, &proof, now));
    bulk::reverse_request(&read, &result)
}

#[test]
fn undo_of_an_opposite_choice_keeps_the_saved_example() {
    for of_a_suggestion in [false, true] {
        let (mut db, config, opposite) = with_an_example(of_a_suggestion);
        let before = saved(&db);
        assert_eq!(before.len(), 1);
        let answer = choose(&mut db, &config, 1, opposite);
        teach_choices(&mut db, &config);
        assert_eq!(saved(&db), before);
        undo_answer(&mut db, &answer);
        teach_choices(&mut db, &config);
        assert_eq!(saved(&db), before);

        let split = config.definitions[0].id;
        let change = SplitRouteRequest {
            threads: vec![thread_ref(&db, 1).unwrap().unwrap()],
            source_split_id: (opposite == Exclude).then_some(split),
            destination_split_id: (opposite == Include).then_some(split),
            scope: SplitScope::Conversation,
            expected_revision: config.revision.clone(),
            expected_rules_revision: runtime(&db).unwrap().rules_revision,
        };
        let moved = file(&mut db, &change);
        teach_choices(&mut db, &config);
        assert_eq!(saved(&db), before);
        write(&mut db, |tx| undo(tx, moved.undo_token, NOW + 2));
        teach_choices(&mut db, &config);
        assert_eq!(saved(&db), before);

        let undo = answer_together(&mut db, &config, opposite, NOW + 20);
        teach_choices(&mut db, &config);
        assert_ne!(saved(&db), before);
        restore_together_at(&mut db, &undo, NOW + 21);
        teach_choices(&mut db, &config);
        assert_eq!(saved(&db), before);
    }
}

#[test]
fn a_repeated_choice_starts_no_review() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    review(&mut db);
    let before = saved(&db);
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert_eq!(saved(&db), before);
    assert_eq!(reviews(&db), 0);
}

#[test]
fn text_that_arrives_later_teaches() {
    let (mut db, config) = readable();
    db.execute("UPDATE messages SET body_text='' WHERE thread_id=1", [])
        .unwrap();
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), []);
    assert_eq!(notes(&db), [(1, Some("no_text".into()))]);
    contents(&db, 1, "Pager alert 0101", ALERT);
    write(&mut db, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
}

#[test]
fn a_choice_about_archived_mail_teaches() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    db.execute_batch(
        "INSERT INTO folders(id,account_id,remote_id,name,kind)
            VALUES(90,1,'archive','Archive','archive');
         UPDATE message_folders SET folder_id=90 WHERE message_id=1;",
    )
    .unwrap();
    assert_eq!(listed(&db, 1, None), [3]);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
}
