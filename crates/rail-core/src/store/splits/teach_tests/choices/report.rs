//! What Rail tells the windows after an action: what the newest choices do together.

use super::job::ask;
use super::left_out::change;
use super::names::arrive_from;
use super::states::LIBRARY;
use super::votes::{EARLY, LATE, answer_in, settle, train_and_file};
use super::*;
use crate::ops::splits::SplitTeachingState::{self, *};
use crate::splits::RulesRevision;

fn revision(db: &Connection) -> RulesRevision {
    runtime(db).unwrap().rules_revision
}

fn report_of(
    db: &Connection,
    config: &SplitSnapshot,
    (since, through): (RulesRevision, RulesRevision),
) -> Option<(SplitTeachingState, u32)> {
    let report = choices::report(db, since, through, config.teach_similar).unwrap();
    report.map(|effect| (effect.state, effect.followers))
}

/// What the choices after `since` do.
fn report(
    db: &Connection,
    config: &SplitSnapshot,
    since: RulesRevision,
) -> Option<(SplitTeachingState, u32)> {
    report_of(db, config, (since, revision(db)))
}

#[test]
fn a_move_reports_its_destination() {
    let (mut db, config) = readable();
    arrive_from(&mut db, 4, "other@example.test");
    choose(&mut db, &config, 1, Include);
    settle(&mut db, &config);
    let mut rule = request(&db, &config, &[4]);
    rule.source_split_id = rule.destination_split_id.take();
    rule.scope = SplitScope::Sender;
    write(&mut db, |tx| route(tx, &rule, LATE));
    let since = revision(&db);
    let there = request(&db, &config, &[1]);
    write(&mut db, |tx| route(tx, &there, LATE));
    settle(&mut db, &config);
    // Conversations 3 and 4 leave the old split. A rule keeps conversation 4 out of the new one.
    assert_eq!(verdict(&db, &config, 4), Some(ResolutionKind::Excluded));
    assert_eq!(report(&db, &config, since), Some((Teaches, 1)));
}

#[test]
fn a_move_into_a_filter_split_says_so() {
    let (mut db, mut config) = readable();
    change(&mut db, &mut config, |split| {
        split.question = String::new();
        split.filter = "subject:pager".into();
    });
    let since = revision(&db);
    let mut there = request(&db, &config, &[1]);
    std::mem::swap(&mut there.source_split_id, &mut there.destination_split_id);
    write(&mut db, |tx| route(tx, &there, LATE));
    settle(&mut db, &config);
    assert_eq!(report(&db, &config, since), Some((Filter, 0)));
}

/// The report speaks about the new split. The old one learns from the same move.
#[test]
fn similar_mail_leaves_the_old_split_when_the_new_one_cannot_learn() {
    let names: Vec<_> = (0..22).map(|n| format!("a{n}@example.test")).collect();
    for (question, expected) in [
        ("Is this about order 4412?", Number),
        ("Is this a bill above $500?", Amount),
        (&names.join(" "), LongQuestion),
    ] {
        let (mut db, mut config) = readable();
        ask(&mut db, &mut config, question);
        let since = revision(&db);
        let mut there = request(&db, &config, &[1]);
        std::mem::swap(&mut there.source_split_id, &mut there.destination_split_id);
        write(&mut db, |tx| route(tx, &there, LATE));
        settle(&mut db, &config);
        assert_eq!(report(&db, &config, since), Some((expected, 0)));
        let similar = resolve_thread(&db, 3, &[]).unwrap();
        let old = &similar[&config.definitions[1].id];
        assert_eq!(
            (old.source, old.kind),
            (ResolutionSource::Personal, ResolutionKind::Excluded),
            "{question}"
        );
    }
}

/// The count of an older choice says nothing about the newest move.
#[test]
fn a_filter_split_speaks_before_an_older_choice_that_teaches() {
    let (mut db, mut config) = readable();
    arrive(&mut db, 1, 4, "Opening hours", LIBRARY);
    change(&mut db, &mut config, |split| {
        split.question = String::new();
        split.filter = "subject:pager".into();
    });
    let since = revision(&db);
    let mut taught = request(&db, &config, &[1]);
    taught.source_split_id = None;
    write(&mut db, |tx| route(tx, &taught, EARLY));
    settle(&mut db, &config);
    assert_eq!(report(&db, &config, since), Some((Teaches, 1)));
    choose(&mut db, &config, 4, Include);
    settle(&mut db, &config);
    assert_eq!(report(&db, &config, since), Some((Filter, 0)));
}

#[test]
fn a_removal_reports_the_split_it_left() {
    let (mut db, config) = readable();
    let since = revision(&db);
    let mut away = request(&db, &config, &[1]);
    away.destination_split_id = None;
    write(&mut db, |tx| route(tx, &away, LATE));
    settle(&mut db, &config);
    assert_eq!(verdict(&db, &config, 3), Some(ResolutionKind::Excluded));
    assert_eq!(report(&db, &config, since), Some((Teaches, 1)));
}

#[test]
fn a_report_counts_each_follower_once() {
    let (mut db, config) = readable();
    arrive_from(&mut db, 4, "other@example.test");
    let since = revision(&db);
    choose(&mut db, &config, 1, Include);
    choose(&mut db, &config, 3, Include);
    settle(&mut db, &config);
    assert_eq!(report(&db, &config, since), Some((Teaches, 1)));
    let mut second_split = request(&db, &config, &[1]);
    second_split.source_split_id = None;
    write(&mut db, |tx| route(tx, &second_split, LATE));
    arrive_from(&mut db, 5, "other@example.test");
    settle(&mut db, &config);
    // The first split has two followers. The second one has these and conversation 3.
    assert_eq!(report(&db, &config, since), Some((Teaches, 3)));
}

/// A choice can come while the worker reads for a report. It belongs to the next report.
#[test]
fn only_the_choices_of_an_action_are_reported() {
    let (mut db, config) = readable();
    arrive(&mut db, 1, 4, "Opening hours", LIBRARY);
    let before = revision(&db);
    choose(&mut db, &config, 1, Include);
    let between = revision(&db);
    settle(&mut db, &config);
    choose(&mut db, &config, 4, Include);
    let after = revision(&db);
    let (first, second) = ((before, between), (between, after));
    assert_eq!(report_of(&db, &config, second), Some((Pending, 0)));
    assert_eq!(report_of(&db, &config, first), Some((Teaches, 1)));
    settle(&mut db, &config);
    assert_eq!(report_of(&db, &config, second), Some((Teaches, 0)));
    assert_eq!(report_of(&db, &config, first), Some((Teaches, 1)));
    assert_eq!(report_of(&db, &config, (after, after)), None);
    let mut rule = request(&db, &config, &[4]);
    rule.scope = SplitScope::Sender;
    write(&mut db, |tx| route(tx, &rule, LATE));
    settle(&mut db, &config);
    assert_eq!(report(&db, &config, after), None, "a rule for a sender");
}

/// Two quick actions share one report.
#[test]
fn a_choice_that_teaches_speaks_before_a_newer_one_that_does_not() {
    let (mut db, config) = readable();
    arrive(&mut db, 1, 4, "ok", "ok");
    arrive(&mut db, 1, 5, "Opening hours", LIBRARY);
    let since = revision(&db);
    save_at(&mut db, &config, 5, Include, false, false, NOW);
    db.execute_batch("UPDATE messages SET body_text=NULL WHERE id=5")
        .unwrap();
    choose(&mut db, &config, 4, Include);
    settle(&mut db, &config);
    assert_eq!(
        report(&db, &config, since),
        Some((TooShort, 0)),
        "the newest"
    );
    save_at(&mut db, &config, 1, Include, false, false, NOW + 10);
    settle(&mut db, &config);
    assert_eq!(report(&db, &config, since), Some((Teaches, 1)));
}

#[test]
fn a_report_waits_until_the_model_has_learned() {
    let (mut db, config) = readable();
    for id in [4, 5] {
        arrive(&mut db, 1, id, "Opening hours", LIBRARY);
    }
    let since = revision(&db);
    answer_in(&mut db, &config, 1, EARLY);
    choose(&mut db, &config, 4, Include);
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(verdict(&db, &config, 5), Some(ResolutionKind::Included));
    let answered = report(&db, &config, since);
    assert_eq!(answered, Some((Pending, 0)), "the count is not complete");
    train_and_file(&mut db);
    let answered = report(&db, &config, since).unwrap();
    assert_eq!(answered.1, 2);
    assert_ne!(answered.0, Pending);
}

#[test]
fn a_saved_example_acts_without_the_switch() {
    let (mut db, mut config) = readable();
    config.teach_similar = false;
    arrive_from(&mut db, 4, "other@example.test");
    let since = revision(&db);
    choose(&mut db, &config, 1, Include);
    settle(&mut db, &config);
    assert_eq!(report(&db, &config, since), Some((Off, 0)));
    save(&mut db, &config, 3, Include, true, false);
    let saved = report(&db, &config, since);
    assert_eq!(
        saved,
        Some((Pending, 0)),
        "it waits for a look at the Inbox"
    );
    settle(&mut db, &config);
    assert_eq!(report(&db, &config, since), Some((Teaches, 1)));
}
