use super::super::consent::account_id;
use super::super::hints::allowed;
use super::super::hints::consent as grants;
use super::super::lifecycle;
use super::*;

const FIRST: &str = "owner1@example.test";
const SECOND: &str = "owner2@example.test";

fn view_revision(conn: &Connection) -> SplitViewRevision {
    runtime(conn).unwrap().view_revision
}

/// The results that Rail knows: the account and the split of each.
fn uses(conn: &Connection) -> Vec<(i64, String)> {
    conn.prepare("SELECT account_id,split_id FROM split_hint_uses ORDER BY 1,2")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// Each hint in use made more errors than the plain question.
fn take_every_hint_back(conn: &Connection) {
    let sql = "UPDATE split_hint_uses SET state='taken_back' WHERE state='in_use'";
    assert!(conn.execute(sql, []).unwrap() > 0);
}

/// A hint in use, and a new mail that it filed: Jev says 0.1 without it and 0.9 with it.
fn filed_with_a_hint() -> (Connection, SplitSnapshot, SplitId, i64) {
    let (mut conn, mut snapshot, split) = hint_in_use();
    keep_only(&mut conn, &mut snapshot, split);
    let id = conversation(split, false);
    asked_and_answered(&mut conn, &snapshot, (1, id, NEWS), [0.1, 0.9]);
    assert_eq!(decides(&conn, id, split), Some(0.9));
    (conn, snapshot, split, id)
}

#[test]
fn hints_need_the_hosted_consent_of_the_account() {
    let (mut conn, _) = fixture();
    write(&mut conn, |tx| grants::allow(tx, 1, true, NOW));
    assert!(allowed(&conn, 1).unwrap());
    let other_words = "UPDATE split_accounts SET consent_version=consent_version+1";
    assert_eq!(conn.execute(other_words, []).unwrap(), 2);
    for step in ["the hosted consent has other words", "it is gone"] {
        assert!(!allowed(&conn, 1).unwrap(), "{step}");
        assert!(grants::accounts(&conn).unwrap().is_empty(), "{step}");
        let tx = conn.transaction().unwrap();
        let refused = grants::allow(&tx, 1, true, NOW).unwrap_err();
        assert_eq!(refused, SplitStoreError::NotReady, "{step}");
        drop(tx);
        grant(&conn, &[2]);
    }
}

#[test]
fn a_yes_for_one_account_says_nothing_about_another() {
    let (mut conn, _) = fixture();
    let before = view_revision(&conn);
    write(&mut conn, |tx| grants::allow(tx, 2, true, NOW));
    assert!(allowed(&conn, 2).unwrap());
    assert!(!allowed(&conn, 1).unwrap());
    assert_eq!(grants::accounts(&conn).unwrap(), [SECOND]);
    assert_ne!(view_revision(&conn), before, "the windows must hear it");
    write(&mut conn, |tx| grants::allow(tx, 1, true, NOW));
    assert_eq!(grants::accounts(&conn).unwrap(), [FIRST, SECOND]);
}

/// The person said yes while choices teach nothing: the approval holds, and no hint leaves.
#[test]
fn a_yes_while_choices_teach_nothing_waits_for_the_switch() {
    let (mut conn, _) = fixture();
    write(&mut conn, |tx| grants::allow(tx, 1, false, NOW));
    assert!(!allowed(&conn, 1).unwrap());
    assert_eq!(grants::accounts(&conn).unwrap(), [FIRST]);
    let before = view_revision(&conn);
    write(&mut conn, |tx| grants::follow_switch(tx, true));
    assert!(allowed(&conn, 1).unwrap());
    let after = view_revision(&conn);
    assert_ne!(after, before, "the worker must hear it");
    write(&mut conn, |tx| grants::follow_switch(tx, true));
    assert_eq!(view_revision(&conn), after);
}

/// An approval stays while choices teach nothing, but no mail gets a hint in that time.
#[test]
fn the_active_accounts_are_those_that_can_get_a_hint_now() {
    let (mut conn, _) = fixture();
    assert!(grants::active_accounts(&conn).unwrap().is_empty());
    write(&mut conn, |tx| grants::allow(tx, 2, true, NOW));
    write(&mut conn, |tx| grants::allow(tx, 1, true, NOW));
    assert_eq!(grants::active_accounts(&conn).unwrap(), [FIRST, SECOND]);
    write(&mut conn, |tx| grants::follow_switch(tx, false));
    assert!(grants::active_accounts(&conn).unwrap().is_empty());
    assert_eq!(grants::accounts(&conn).unwrap(), [FIRST, SECOND]);
    write(&mut conn, |tx| grants::follow_switch(tx, true));
    assert!(write(&mut conn, |tx| grants::stop(tx, 1)));
    assert_eq!(grants::active_accounts(&conn).unwrap(), [SECOND]);
    let other_words = "UPDATE split_hint_accounts SET consent_version=consent_version+1";
    assert_eq!(conn.execute(other_words, []).unwrap(), 1);
    assert!(grants::active_accounts(&conn).unwrap().is_empty());
}

#[test]
fn a_second_yes_keeps_the_results() {
    let (mut conn, _, split) = hint_in_use();
    write(&mut conn, |tx| grants::allow(tx, 1, true, NOW + 1));
    let approved = "SELECT approved_at FROM split_hint_accounts WHERE account_id=1";
    let approved: i64 = conn.query_row(approved, [], |row| row.get(0)).unwrap();
    assert_eq!(approved, NOW + 1);
    assert_eq!(known(&conn, split).unwrap().0, "in_use");
}

/// Each yes says again whether choices teach.
#[test]
fn a_later_yes_follows_the_switch_of_its_time() {
    let (mut conn, _) = fixture();
    for choices_teach in [false, true, false] {
        write(&mut conn, |tx| grants::allow(tx, 1, choices_teach, NOW));
        assert_eq!(allowed(&conn, 1).unwrap(), choices_teach);
        assert_eq!(grants::accounts(&conn).unwrap(), [FIRST]);
    }
}

#[test]
fn older_words_do_not_count() {
    let (mut conn, _, split) = hint_in_use();
    let other_words = "UPDATE split_hint_accounts SET consent_version=consent_version+1";
    assert_eq!(conn.execute(other_words, []).unwrap(), 1);
    assert!(!allowed(&conn, 1).unwrap());
    assert!(grants::accounts(&conn).unwrap().is_empty());
    // The person agrees to the words of today.
    write(&mut conn, |tx| grants::allow(tx, 1, true, NOW));
    assert!(allowed(&conn, 1).unwrap());
    assert_eq!(grants::accounts(&conn).unwrap(), [FIRST]);
    assert_eq!(known(&conn, split).unwrap().0, "in_use");
}

#[test]
fn a_stop_removes_uses_and_tests_and_the_plain_answers_come_back() {
    let (mut conn, _, split, id) = filed_with_a_hint();
    let waiting = "INSERT INTO split_hint_tests
        (thread_id,split_id,account_id,input_hash,direction,choice) VALUES(11,?1,1,'input',1,1)";
    let added = conn.execute(waiting, [split.to_string()]);
    assert_eq!(added.unwrap(), 1);
    assert!(write(&mut conn, |tx| grants::stop(tx, 1)));
    assert!(!allowed(&conn, 1).unwrap());
    assert!(grants::accounts(&conn).unwrap().is_empty());
    assert!(uses(&conn).is_empty());
    let count = "SELECT count(*) FROM split_hint_tests";
    let tests: i64 = conn.query_row(count, [], |row| row.get(0)).unwrap();
    assert_eq!(tests, 0);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(decides(&conn, id, split), Some(0.1));
    assert!(!stored(&conn, id, split).unwrap().3);
}

#[test]
fn a_stop_ends_one_approval_and_a_second_stop_changes_nothing() {
    let (mut conn, _) = fixture();
    write(&mut conn, |tx| grants::allow(tx, 1, true, NOW));
    write(&mut conn, |tx| grants::allow(tx, 2, true, NOW));
    let before = view_revision(&conn);
    assert!(write(&mut conn, |tx| grants::stop(tx, 1)));
    assert_eq!(grants::accounts(&conn).unwrap(), [SECOND]);
    let after = view_revision(&conn);
    assert_ne!(after, before, "the windows must hear it");
    assert!(!write(&mut conn, |tx| grants::stop(tx, 1)));
    assert_eq!(view_revision(&conn), after);
}

#[test]
fn the_hosted_consent_carries_the_consent_for_hints() {
    let (mut conn, snapshot) = fixture();
    let split = snapshot.definitions[0].id;
    write(&mut conn, |tx| grants::allow(tx, 1, true, NOW));
    assert!(allowed(&conn, 1).unwrap());
    put_in_use(&conn, split, HintForm::Soft);
    // The person approves hosted sorting again, for fewer and then for more accounts.
    grant(&conn, &[1]);
    grant(&conn, &[1, 2]);
    assert!(allowed(&conn, 1).unwrap());
    assert_eq!(known(&conn, split).unwrap().0, "in_use");
    grant(&conn, &[2]);
    assert!(!allowed(&conn, 1).unwrap());
    assert!(uses(&conn).is_empty());
    // A later approval of hosted sorting does not bring the hints back.
    grant(&conn, &[1, 2]);
    assert!(!allowed(&conn, 1).unwrap());
    assert!(grants::accounts(&conn).unwrap().is_empty());
}

/// `:teach-similar` off: past choices have no effect, so Jev does not hear of them either.
#[test]
fn teach_similar_off_stops_hints_and_on_brings_them_back() {
    let (mut conn, mut snapshot, split, id) = filed_with_a_hint();
    for (teach_similar, name, expected) in [(false, "off", 0.1), (true, "on", 0.9)] {
        snapshot.teach_similar = teach_similar;
        snapshot.revision = ConfigRevision::from_bytes(name.as_bytes());
        write(&mut conn, |tx| reconcile(tx, &snapshot));
        assert_eq!(allowed(&conn, 1).unwrap(), teach_similar);
        assert_eq!(steps(&mut conn), 1, "{name}");
        assert_eq!(decides(&conn, id, split), Some(expected), "{name}");
        // The approval and the result of the test stay.
        assert_eq!(grants::accounts(&conn).unwrap(), [FIRST]);
        assert_eq!(known(&conn, split).unwrap().0, "in_use");
    }
}

/// Such a change builds no index again. It counts all the same.
#[test]
fn a_change_of_the_switch_alone_counts() {
    let (mut conn, mut snapshot, _) = hint_in_use();
    snapshot.teach_similar = false;
    snapshot.revision = ConfigRevision::from_bytes(b"off");
    write(&mut conn, |tx| lifecycle::begin(tx, &snapshot, true));
    assert!(runtime(&conn).unwrap().ready, "Rail builds the index again");
    assert!(!allowed(&conn, 1).unwrap());
}

#[test]
fn a_reset_touches_one_split_of_one_account() {
    let (mut conn, snapshot, split) = hint_in_use();
    let other = snapshot.definitions[1].id;
    allow(&conn, 2);
    put_in_use(&conn, other, HintForm::Soft);
    put_in_use_for(&conn, 2, split, HintForm::Soft);
    take_every_hint_back(&conn);
    let before = view_revision(&conn);
    assert!(write(&mut conn, |tx| grants::reset(tx, 1, split)));
    let expected = [(1, other.to_string()), (2, split.to_string())];
    assert_eq!(uses(&conn), expected);
    let after = view_revision(&conn);
    assert_ne!(after, before, "the worker must hear it");
    assert!(!write(&mut conn, |tx| grants::reset(tx, 1, split)));
    assert_eq!(view_revision(&conn), after);
}

/// The window offers a new test only after a result without a hint in use. Its key press can come
/// late, when Rail has tested again and found a hint that helps. Rail also writes `few` in two
/// ways: with too few choices before a test, and with too few answers after one.
#[test]
fn a_reset_ends_only_a_result_without_a_hint_in_use() {
    let (mut conn, _, split) = hint_in_use();
    for (state, has_form, is_tested, ends) in [
        ("in_use", true, true, false),
        ("few", false, false, false),
        ("few", false, true, false),
        ("testing", false, false, false),
        ("not_better", false, true, true),
        ("taken_back", true, true, true),
        ("model_changed", true, true, true),
    ] {
        conn.execute("DELETE FROM split_hint_uses", []).unwrap();
        put_in_use(&conn, split, HintForm::Soft);
        let sql = "UPDATE split_hint_uses SET state=?1,form=iif(?2,form,NULL),
                       model=iif(?3,model,NULL),tested_at=iif(?3,tested_at,NULL)";
        let row = params![state, has_form, is_tested];
        assert_eq!(conn.execute(sql, row).unwrap(), 1);
        let before = view_revision(&conn);
        assert_eq!(
            write(&mut conn, |tx| grants::reset(tx, 1, split)),
            ends,
            "{state}, tested: {is_tested}"
        );
        assert_eq!(uses(&conn).is_empty(), ends, "{state}");
        assert_eq!(view_revision(&conn) != before, ends, "{state}");
    }
}

/// A second press of the key must not send the conversations of the test again.
#[test]
fn a_reset_during_a_test_changes_nothing() {
    let (mut conn, _, split) = lane::running_test(&[20, 21]);
    let before = view_revision(&conn);
    assert!(!write(&mut conn, |tx| grants::reset(tx, 1, split)));
    assert_eq!(view_revision(&conn), before);
    assert_eq!(lane::due(&conn, NOW), Some(20));
    let ended = "UPDATE split_hint_uses SET state='not_better',tested_at=?1";
    assert_eq!(conn.execute(ended, [NOW]).unwrap(), 1);
    assert!(write(&mut conn, |tx| grants::reset(tx, 1, split)));
    assert_eq!(known(&conn, split), None);
}

/// Another program can damage the store. Rail then works without hints.
#[test]
fn a_store_without_the_tables_answers_no() {
    let (mut conn, _, split) = hint_in_use();
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF; DROP TABLE split_hint_tests; DROP TABLE split_hint_answers;
         DROP TABLE split_hint_uses; DROP TABLE split_hint_accounts;",
    )
    .unwrap();
    assert!(!allowed(&conn, 1).unwrap());
    assert!(grants::accounts(&conn).unwrap().is_empty());
    assert!(grants::active_accounts(&conn).unwrap().is_empty());
    assert!(!needs_step(&conn, NOW).unwrap());
    write(&mut conn, |tx| grants::follow_switch(tx, false));
    assert!(!write(&mut conn, |tx| grants::stop(tx, 1)));
    assert!(!write(&mut conn, |tx| grants::reset(tx, 1, split)));
    let tx = conn.transaction().unwrap();
    let refused = grants::allow(&tx, 1, true, NOW).unwrap_err();
    assert_eq!(refused, SplitStoreError::NotReady);
}

#[test]
fn an_address_finds_its_account_in_each_way_to_write_it() {
    let (conn, _) = fixture();
    for address in [SECOND, "Owner2@Example.Test"] {
        assert_eq!(account_id(&conn, address).unwrap(), Some(2), "{address}");
    }
    assert_eq!(account_id(&conn, "owner3@example.test").unwrap(), None);
}
