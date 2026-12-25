//! How the job finds its rows in a large store.

use crate::store::splits::test_support::fixture;
use crate::store::splits::{choices::entries, personal, personal_review, view};

/// The steps that SQLite takes for this statement.
fn steps(statement: &str) -> Vec<String> {
    let (db, _) = fixture();
    let mut plan = db
        .prepare(&format!("EXPLAIN QUERY PLAN {statement}"))
        .unwrap();
    plan.raw_query()
        .mapped(|row| row.get(3))
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// The tables that a statement reads from the first row to the last one. The list of numbers that
/// a statement gets is no table.
fn walks(steps: &[String]) -> Vec<&String> {
    let walks = steps.iter().filter(|step| step.starts_with("SCAN"));
    walks.filter(|step| !step.contains("json_each")).collect()
}

/// A store holds a few hundred choices, but some hundred thousand conversations.
#[test]
fn the_list_goes_from_each_choice_to_its_conversation() {
    let steps = steps(&entries::list());
    for table in ["t", "s"] {
        let by_number = format!("SEARCH {table} USING INTEGER PRIMARY KEY (rowid=?)");
        assert!(steps.contains(&by_number), "{steps:#?}");
    }
}

/// Teach me asks for one conversation each time that it opens.
#[test]
fn the_choices_for_one_conversation_are_found_by_its_number() {
    let steps = steps(&entries::list_for_one());
    let by_conversation = "SEARCH split_rules USING INDEX split_rules_by_thread (thread_id=?)";
    assert_eq!(steps[0], by_conversation, "{steps:#?}");
    assert!(walks(&steps).is_empty(), "{steps:#?}");
}

/// A report asks for the choices of one action. It reads the small table of choices once.
#[test]
fn the_choices_of_an_action_are_found_without_a_walk_through_the_mail() {
    let steps = steps(&entries::list_between());
    let through_conversations = "SCAN split_rules USING INDEX split_rules_by_thread";
    assert_eq!(walks(&steps), [through_conversations], "{steps:#?}");
    for table in ["t", "s"] {
        let by_number = format!("SEARCH {table} USING INTEGER PRIMARY KEY (rowid=?)");
        assert!(steps.contains(&by_number), "{steps:#?}");
    }
}

#[test]
fn the_followers_of_a_choice_are_found_by_the_number_of_its_lesson() {
    let steps = steps(&view::filed_by_sql());
    let by_lesson = "SEARCH m USING INDEX split_memberships_by_lesson (personal_revision=?)";
    assert_eq!(steps[0], by_lesson, "{steps:#?}");
    assert!(walks(&steps).is_empty(), "{steps:#?}");
}

/// A split has a row for each conversation that Rail ever sorted. A lesson files a few of them.
#[test]
fn a_lesson_that_leaves_finds_its_filings_by_its_number() {
    let by_lesson = "SEARCH split_memberships USING INDEX split_memberships_by_lesson \
                     (personal_revision=?)";
    assert_eq!(steps(personal::HAND_OVER), [by_lesson]);
}

/// The settle step runs after each look at the Inbox. It reads what lessons filed, not every row.
#[test]
fn the_settle_step_reads_only_what_lessons_filed() {
    let steps = steps(&personal_review::to_settle());
    let by_lesson = "SEARCH m USING INDEX split_memberships_by_lesson (personal_revision>?)";
    assert_eq!(steps[0], by_lesson, "{steps:#?}");
}
