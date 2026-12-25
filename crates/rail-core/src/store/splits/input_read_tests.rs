use super::tests::add_message;
use super::*;
use crate::store::splits::{test_support::fixture, thread_ref};

/// The steps of SQLite's plan for `sql` that visit the messages table. The name is compared as a
/// word, because the step that walks the whole table ends with it: `SCAN messages`.
fn visits_to_messages(conn: &Connection, sql: &str) -> Vec<String> {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let steps: Vec<String> = statement
        .query_map(params![1, 1], |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    steps
        .into_iter()
        .filter(|step| step.split_whitespace().any(|word| word == "messages"))
        .collect()
}

/// A projection reads one conversation at a time, inside the writer's transaction. A step by
/// the account would walk all of its mail for each of them.
#[test]
fn a_conversation_is_read_through_its_own_messages_not_through_the_accounts() {
    let (conn, _) = fixture();
    for (read, sql) in [("anchor", anchor_sql()), ("snapshot", snapshot_sql())] {
        let visits = visits_to_messages(&conn, &sql);
        assert!(
            visits.iter().any(|step| step.contains("(thread_id=?)")),
            "{read}: {visits:#?}"
        );
        for step in &visits {
            assert!(
                step.contains("(thread_id=?)") || step.contains("(rowid=?)"),
                "{read}: {step}"
            );
        }
    }
}

/// The mail of a choice is read in the same way: with a time, but through its conversation.
#[test]
fn the_mail_of_a_choice_is_read_through_its_own_messages() {
    let (conn, _) = fixture();
    let visits = visits_to_messages(&conn, &snapshot_sql_at("?1"));
    let expected = |step: &String| step.contains("(thread_id=?)") || step.contains("(rowid=?)");
    assert!(
        visits.len() > 1 && visits.iter().all(expected),
        "{visits:#?}"
    );
}

/// The anchor is the first sender. Of two messages in the same second, the lower id is the first.
/// The provider's own milliseconds give the other order here, and it is the order of the index
/// `messages_by_thread_internal`.
#[test]
fn the_lower_id_gives_the_anchor_when_two_oldest_messages_have_the_same_second() {
    let (conn, _) = fixture();
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    for (id, internal, from) in [
        (301, 1_600_000_000_100, "second@elsewhere.test"),
        (300, 1_600_000_000_900, "first@elsewhere.test"),
    ] {
        add_message(&conn, id, 1_600_000_000, internal, from);
    }
    let anchor = find_anchor(&conn, &thread).unwrap().unwrap();
    assert_eq!(anchor.address, "first@elsewhere.test");
}

/// A draft was never sent, and a conversation belongs to one account: neither read takes such a
/// row, not even as the oldest message, whose sender would be the anchor.
#[test]
fn a_draft_and_a_row_of_another_account_are_not_read() {
    for change in ["is_draft=1", "account_id=2"] {
        let (conn, _) = fixture();
        let thread = thread_ref(&conn, 1).unwrap().unwrap();
        let anchor = || find_anchor(&conn, &thread).unwrap().unwrap().address;
        let is_read = || {
            let snapshot = raw_conversation(&conn, &thread).unwrap();
            snapshot.messages.iter().any(|read| read.local_id == 300)
        };
        add_message(
            &conn,
            300,
            1_600_000_000,
            1_600_000_000_000,
            "oldest@elsewhere.test",
        );
        assert_eq!(
            (anchor().as_str(), is_read()),
            ("oldest@elsewhere.test", true),
            "precondition: both reads take the message before {change}"
        );
        conn.execute(&format!("UPDATE messages SET {change} WHERE id=300"), [])
            .unwrap();
        assert_eq!(
            (anchor().as_str(), is_read()),
            ("sender@example.test", false),
            "{change}"
        );
    }
}
