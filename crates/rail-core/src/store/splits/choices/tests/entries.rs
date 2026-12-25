//! How the job finds its rows in a large store.

use crate::store::splits::test_support::fixture;
use crate::store::splits::{choices::entries, personal, personal_review};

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

/// A store holds a few hundred choices, but some hundred thousand conversations.
#[test]
fn the_list_goes_from_each_choice_to_its_conversation() {
    let steps = steps(&entries::list());
    for table in ["t", "s"] {
        let by_number = format!("SEARCH {table} USING INTEGER PRIMARY KEY (rowid=?)");
        assert!(steps.contains(&by_number), "{steps:#?}");
    }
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
