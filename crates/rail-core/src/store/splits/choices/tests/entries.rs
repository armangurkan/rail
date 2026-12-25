//! How the job finds the choices in a large store.

use crate::store::splits::choices::entries;
use crate::store::splits::test_support::fixture;

/// A store holds a few hundred choices, but some hundred thousand conversations.
#[test]
fn the_list_goes_from_each_choice_to_its_conversation() {
    let (db, _) = fixture();
    let steps: Vec<String> = db
        .prepare(&format!("EXPLAIN QUERY PLAN {}", entries::list()))
        .unwrap()
        .query_map([], |row| row.get(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for table in ["t", "s"] {
        let by_number = format!("SEARCH {table} USING INTEGER PRIMARY KEY (rowid=?)");
        assert!(steps.contains(&by_number), "{steps:#?}");
    }
}
