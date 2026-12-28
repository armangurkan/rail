use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rusqlite::StatementStatus;
use rusqlite::functions::FunctionFlags;

use super::*;
use crate::config::splits::UNLIMITED_DAILY_REQUESTS;
use crate::store::splits::hints::answers::{self, checks, unasked_check, unasked_checks};
use crate::store::splits::hints::read::seen;

/// A hint is in use in the first split, and two lessons file mail with these words into it.
fn lesson_and_hint(splits: usize) -> (Connection, SplitSnapshot, SplitId) {
    let (mut conn, mut snapshot) = fixture();
    snapshot.definitions.truncate(splits);
    snapshot.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
    snapshot.revision = ConfigRevision::from_bytes(b"config2");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    let split = snapshot.definitions[0].id;
    for id in [11, 12] {
        alert(&mut conn, id, NOW - 100);
        teach(&mut conn, &snapshot, id, split);
    }
    allow(&conn, 1);
    put_in_use(&conn, split, HintForm::Soft);
    (conn, snapshot, split)
}

fn alert(conn: &mut Connection, id: i64, at: i64) {
    alert_for(conn, 1, id, at);
}

fn alert_for(conn: &mut Connection, account: i64, id: i64, at: i64) {
    let subject = format!("Pager alert {id}");
    arrive(conn, account, id, NEWS, [&subject, ALERT], at);
}

#[test]
fn new_mail_that_a_lesson_filed_is_checked_once() {
    let (mut conn, snapshot, split) = lesson_and_hint(2);
    alert(&mut conn, 20, NOW);
    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(claimed.request.questions.len(), 2);
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Check);
    assert!(
        claimed
            .request
            .hinted
            .contains_key(&question_id(split, HintForm::Soft))
    );
    assert!(reply(&mut conn, &claimed, 0.8, Some(0.9)));
    let expected = ("check".to_owned(), Some(0.8), Some(0.9), false);
    assert_eq!(stored(&conn, 20, split), Some(expected));
    assert_eq!(decides(&conn, 20, split), Some(0.8), "the plain answer");
    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    look(&mut conn, 20);
    assert!(!waits(&conn, 20));
}

#[test]
fn mail_that_only_a_lesson_filed_goes_to_the_queue_for_its_check() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW);
    assert!(waits(&conn, 20));
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Check);
    assert!(reply(&mut conn, &claimed, 0.8, Some(0.9)));
    assert!(!waits(&conn, 20));
    assert!(ask(&mut conn, &snapshot, 20).is_none());
}

/// The queue searches for each conversation. A statement that SQLite prepares again at each use
/// costs far more than the search.
#[test]
fn the_search_for_checks_is_prepared_once() {
    let (mut conn, _, split) = lesson_and_hint(1);
    let mail = [20, 21, 22, 23];
    for id in mail {
        alert(&mut conn, id, NOW);
    }
    for id in mail {
        assert_eq!(checks(&conn, id).unwrap(), [split]);
        let thread = thread_ref(&conn, id).unwrap().unwrap();
        let check = answers::ask(&conn, &thread, split, false).unwrap();
        assert_eq!(check.unwrap().arm, HintArm::Check);
    }
    for search in [unasked_checks(), unasked_check()] {
        let search = conn.prepare_cached(&search).unwrap();
        assert!(search.get_status(StatementStatus::Run) >= 4);
        assert_eq!(search.get_status(StatementStatus::RePrepare), 0);
    }
}

/// A conversation can wait for a check in several splits. Rail reads it once for all of them, and
/// it does not search for each split again.
#[test]
fn a_conversation_is_read_once_for_all_of_its_checks() {
    let (mut conn, snapshot, _) = lesson_and_hint(2);
    let second = snapshot.definitions[1].id;
    for id in [11, 12] {
        teach(&mut conn, &snapshot, id, second);
    }
    put_in_use(&conn, second, HintForm::Soft);
    alert(&mut conn, 20, NOW);
    conn.flush_prepared_statement_cache();
    let reads = reads_of_an_account(&conn);

    assert_eq!(checks(&conn, 20).unwrap().len(), 2);

    assert_eq!(reads.load(Ordering::Relaxed), 1);
    let search_for_one = conn.prepare_cached(&unasked_check()).unwrap();
    assert_eq!(search_for_one.get_status(StatementStatus::Run), 0);
}

/// Counts how often a statement of this connection reads the address of an account. `checks` needs
/// it only to say which conversation it means.
fn reads_of_an_account(conn: &Connection) -> Arc<AtomicUsize> {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("is_counted", 0, flags, move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    })
    .unwrap();
    conn.execute_batch(
        "CREATE TEMP VIEW accounts AS SELECT * FROM main.accounts WHERE is_counted()",
    )
    .unwrap();
    reads
}

/// Rail asks this for each conversation that a lesson files. Without a hint in use for the present
/// question, the search alone gives the answer.
#[test]
fn without_a_hint_in_use_rail_only_searches() {
    for other in ["question_hash='earlier'", "state='taken_back'"] {
        let (mut conn, _, split) = lesson_and_hint(1);
        alert(&mut conn, 20, NOW);
        assert_eq!(checks(&conn, 20).unwrap(), [split]);
        let changed = conn.execute(&format!("UPDATE split_hint_uses SET {other}"), []);
        assert_eq!(changed.unwrap(), 1);
        conn.flush_prepared_statement_cache();
        let reads = reads_of_an_account(&conn);

        assert!(checks(&conn, 20).unwrap().is_empty(), "{other}");

        assert_eq!(reads.load(Ordering::Relaxed), 0, "{other}");
    }
}

/// Two lessons filed the mail into two splits. Each split has its own check.
#[test]
fn only_the_split_without_an_answer_is_checked_again() {
    let (mut conn, snapshot, first) = lesson_and_hint(2);
    let second = snapshot.definitions[1].id;
    for id in [11, 12] {
        teach(&mut conn, &snapshot, id, second);
    }
    put_in_use(&conn, second, HintForm::Soft);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    let mut both = [first, second];
    both.sort();
    assert!(claimed.lease.hints.keys().eq(&both));
    assert!(reply(&mut conn, &claimed, 0.8, Some(0.9)));
    conn.execute(
        "DELETE FROM split_hint_answers WHERE split_id=?1",
        [second.to_string()],
    )
    .unwrap();
    look(&mut conn, 20);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert!(claimed.lease.question_hashes.keys().eq([&second]));
}

#[test]
fn a_split_that_is_switched_off_is_not_checked() {
    let (mut conn, mut snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW);
    assert!(waits(&conn, 20));
    switch_off(&mut conn, &mut snapshot, split);
    look(&mut conn, 20);
    assert!(!waits(&conn, 20));
    assert!(hints::answers::checks(&conn, 20).unwrap().is_empty());
}

#[test]
fn each_split_is_checked_from_the_start_of_its_own_hint() {
    let (mut conn, mut snapshot, first) = lesson_and_hint(2);
    let second = snapshot.definitions[1].id;
    // Two splits with the same question also have the same definition.
    snapshot.definitions[1].question = snapshot.definitions[0].question.clone();
    snapshot.revision = ConfigRevision::from_bytes(b"one question");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    for id in [11, 12] {
        teach(&mut conn, &snapshot, id, second);
    }
    put_in_use(&conn, second, HintForm::Soft);
    conn.execute(
        "UPDATE split_hint_uses SET decided_at=?2 WHERE split_id=?1",
        params![second.to_string(), NOW + 1],
    )
    .unwrap();
    alert(&mut conn, 20, NOW);
    assert_eq!(source(&conn, 20, second), ResolutionSource::Personal);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert!(claimed.lease.question_hashes.keys().eq([&first]));
}

/// A split belongs to all accounts, but the hint of each account has its own test.
#[test]
fn each_account_is_checked_from_the_start_of_its_own_hint() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    for id in [31, 32] {
        alert_for(&mut conn, 2, id, NOW - 100);
        teach(&mut conn, &snapshot, id, split);
    }
    allow(&conn, 2);
    put_in_use_for(&conn, 2, split, HintForm::Soft);
    let start = "UPDATE split_hint_uses SET decided_at=?1 WHERE account_id=2";
    conn.execute(start, [NOW - 10]).unwrap();
    alert_for(&mut conn, 2, 40, NOW - 30);
    assert_eq!(source(&conn, 40, split), ResolutionSource::Personal);
    assert!(!waits(&conn, 40), "only the hint of account 1 is older");
    alert_for(&mut conn, 2, 41, NOW);
    assert!(waits(&conn, 41), "a newer mail is checked");
}

/// The clock of a mail server can be ahead of the clock of this Mac. So a message that Jev read
/// with the earlier question can look newer than the hint for the new question.
#[test]
fn an_answer_to_the_earlier_question_is_no_check_for_the_new_one() {
    let (mut conn, mut snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW + 60);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert!(reply(&mut conn, &claimed, 0.8, Some(0.9)));
    assert!(!waits(&conn, 20), "Jev checked this text");

    snapshot.definitions[0].question = "Does this mail report a new problem?".to_owned();
    snapshot.revision = ConfigRevision::from_bytes(b"a new question");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    for id in [11, 12] {
        teach(&mut conn, &snapshot, id, split);
    }
    conn.execute("DELETE FROM split_hint_uses", []).unwrap();
    put_in_use(&conn, split, HintForm::Soft);
    look(&mut conn, 20);

    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    assert!(
        stored(&conn, 20, split).is_some(),
        "the earlier answer stays"
    );
    assert!(waits(&conn, 20), "Jev never saw the new question");
    assert_eq!(checks(&conn, 20).unwrap(), [split]);
}

#[test]
fn mail_from_before_the_hint_is_not_checked() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW - 60);
    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    assert!(!waits(&conn, 20));
    assert!(ask(&mut conn, &snapshot, 20).is_none());
    alert(&mut conn, 21, NOW);
    assert!(waits(&conn, 21), "a newer mail is checked");
}

#[test]
fn a_new_lesson_starts_no_check_of_older_mail() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    let notice = "The invoice of this month is ready. Pay the amount before the end of the week.";
    for (id, at) in [(20, NOW - 60), (21, NOW - 60)] {
        let subject = format!("Invoice {id}");
        arrive(&mut conn, 1, id, NEWS, [&subject, notice], at);
    }
    assert!(waits(&conn, 21));
    teach(&mut conn, &snapshot, 20, split);
    look(&mut conn, 21);
    assert_eq!(source(&conn, 21, split), ResolutionSource::Personal);
    assert!(!waits(&conn, 21));
    arrive(&mut conn, 1, 22, NEWS, ["Invoice 22", notice], NOW);
    assert_eq!(source(&conn, 22, split), ResolutionSource::Personal);
    assert!(waits(&conn, 22), "a newer mail is checked");
}

#[test]
fn mail_of_an_own_choice_or_a_rule_is_not_checked() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW);
    assert!(waits(&conn, 20), "a lesson filed it, so it is checked");
    file(&mut conn, &snapshot, 20, split, true);
    assert_eq!(source(&conn, 20, split), ResolutionSource::Conversation);
    assert!(!waits(&conn, 20));
    let mut rule = change(&conn, &snapshot, 20, split, true);
    rule.scope = SplitScope::Sender;
    write(&mut conn, |tx| route(tx, &rule, NOW));
    alert(&mut conn, 21, NOW);
    assert_eq!(source(&conn, 21, split), ResolutionSource::Sender);
    assert!(!waits(&conn, 21));
}

#[test]
fn half_of_the_daily_limit_stops_a_check_for_good() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    start_of_the_day(&conn, 4, 1);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert!(reply(&mut conn, &claimed, 0.8, Some(0.9)));

    alert(&mut conn, 21, NOW);
    assert!(ask(&mut conn, &snapshot, 21).is_none());
    let expected = ("check".to_owned(), None, None, false);
    assert_eq!(stored(&conn, 21, split), Some(expected));
    assert!(!waits(&conn, 21));
    conn.execute("DELETE FROM split_budget", []).unwrap();
    look(&mut conn, 21);
    assert!(!waits(&conn, 21));
}

/// Two of five requests are gone. A third one for a check would be more than half.
#[test]
fn a_check_never_uses_more_than_half_of_an_odd_limit() {
    for (started, is_asked) in [(1, true), (2, false)] {
        let (mut conn, snapshot, _) = lesson_and_hint(1);
        start_of_the_day(&conn, 5, started);
        alert(&mut conn, 20, NOW);
        assert_eq!(ask(&mut conn, &snapshot, 20).is_some(), is_asked);
    }
}

#[test]
fn an_open_question_is_asked_when_half_of_the_daily_limit_is_used() {
    let (mut conn, snapshot, split) = lesson_and_hint(2);
    start_of_the_day(&conn, 4, 2);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    let open = snapshot.definitions[1].id;
    assert_eq!(
        claimed.lease.question_hashes.keys().collect::<Vec<_>>(),
        [&open]
    );
    assert!(claimed.request.hinted.is_empty() && claimed.lease.hints.is_empty());
    let expected = ("check".to_owned(), None, None, false);
    assert_eq!(stored(&conn, 20, split), Some(expected));
}

#[test]
fn a_new_message_replaces_the_row() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(reply(&mut conn, &claimed, 0.1, Some(0.9)));
    conn.execute(
        "UPDATE messages SET body_text='A correction.' WHERE thread_id=?1",
        [id],
    )
    .unwrap();
    look(&mut conn, id);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(reply(&mut conn, &claimed, 0.3, Some(0.6)));
    let expected = ("hint".to_owned(), Some(0.3), Some(0.6), true);
    assert_eq!(stored(&conn, id, split), Some(expected));
    let (rows, input): (i64, String) = conn
        .query_row(
            "SELECT count(*),max(input_hash) FROM split_hint_answers",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (rows, input.as_str()),
        (1, claimed.lease.input_hash.as_str())
    );
}

/// A lesson files the new message at once, before the worker reads it. The stored answer belongs
/// to the older text, so this mail goes to the queue once more.
#[test]
fn a_new_message_in_checked_mail_is_checked_again_and_the_same_text_is_not() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert!(reply(&mut conn, &claimed, 0.8, Some(0.9)));
    touch(&mut conn, 20);
    assert!(waits(&conn, 20), "the worker has to read what changed");
    read_mail(&mut conn, 20);
    assert!(!waits(&conn, 20));
    assert!(ask(&mut conn, &snapshot, 20).is_none());

    conn.execute(
        "UPDATE messages SET body_text=body_text||' Again.' WHERE thread_id=20",
        [],
    )
    .unwrap();
    touch(&mut conn, 20);
    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    assert!(waits(&conn, 20));
    read_mail(&mut conn, 20);
    let again = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(again.lease.hints[&split].arm, HintArm::Check);
}

/// Rail puts the time of the wake into `threads.last_date`, but the mail is an older one.
#[test]
fn a_conversation_that_wakes_from_snooze_is_not_checked() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW - 60);
    conn.execute(
        "INSERT INTO snoozes(account_id,thread_remote,until,woken_at,created_at)
         SELECT account_id,remote_id,?1,?1,?1-10 FROM threads WHERE id=20",
        [NOW],
    )
    .unwrap();
    write(&mut conn, |tx| {
        Ok(crate::store::rollup::refresh(tx, &[20].into())?)
    });
    let date: i64 = conn
        .query_row("SELECT last_date FROM threads WHERE id=20", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(date, NOW);
    look(&mut conn, 20);
    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    assert!(!waits(&conn, 20));
    assert!(ask(&mut conn, &snapshot, 20).is_none());
    alert(&mut conn, 21, NOW);
    assert!(waits(&conn, 21), "a newer mail is checked");
}

/// The person works on a draft or answers, and nobody sent anything new. The clock of the sender is
/// wrong, so the received message stays the newest one, and the lesson still files the mail.
#[test]
fn a_draft_or_an_own_reply_starts_no_check() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    let (inbox, sent) = (1, 30);
    conn.execute(
        "INSERT INTO folders(id,account_id,remote_id,name,kind) VALUES(?1,1,'SENT','Sent','sent')",
        [sent],
    )
    .unwrap();
    alert(&mut conn, 20, NOW - 60);
    conn.execute(
        "UPDATE messages SET date=?1 WHERE thread_id=20",
        [NOW + 3_600],
    )
    .unwrap();
    for (message, folder, is_draft) in [(201, inbox, true), (202, sent, false)] {
        add_message(&mut conn, 20, (message, folder, is_draft));
        let filed_by = source(&conn, 20, split);
        assert_eq!(filed_by, ResolutionSource::Personal, "{message}");
        assert!(!waits(&conn, 20), "{message}");
        assert!(ask(&mut conn, &snapshot, 20).is_none(), "{message}");
    }
    add_message(&mut conn, 20, (203, inbox, false));
    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    assert!(waits(&conn, 20), "a received message is checked");
}

/// This conversation gets one more message with the same words now.
fn add_message(conn: &mut Connection, id: i64, message: (i64, i64, bool)) {
    let (message, folder, is_draft) = message;
    conn.execute(
        "INSERT INTO messages(id,account_id,thread_id,remote_id,from_json,to_json,subject,date,
            internal_date,snippet,body_text,body_fetched_at,is_draft)
         SELECT ?2,account_id,thread_id,CAST(?2 AS TEXT),from_json,to_json,subject,?3,
            1000*?3,snippet,body_text,1,?4 FROM messages WHERE id=?1",
        params![id, message, NOW, is_draft],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message_folders(message_id,folder_id) VALUES(?1,?2)",
        [message, folder],
    )
    .unwrap();
    look(conn, id);
}

#[test]
fn a_check_that_fails_for_good_shows_no_error_and_is_not_asked_again() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    refuse(&mut conn, &claimed);
    let expected = ("check".to_owned(), None, None, false);
    assert_eq!(stored(&conn, 20, split), Some(expected));
    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    assert!(!shows_error(&conn, 20));
    look(&mut conn, 20);
    assert!(!waits(&conn, 20));
}

/// Jev refused one request. For the other mail Rail asked nothing, because half of the daily limit
/// was gone. So a hint did nothing for these two.
#[test]
fn a_check_without_an_answer_is_not_told() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    start_of_the_day(&conn, 4, 0);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert!(reply(&mut conn, &claimed, 0.8, Some(0.9)));
    alert(&mut conn, 21, NOW);
    let claimed = ask(&mut conn, &snapshot, 21).unwrap();
    refuse(&mut conn, &claimed);
    alert(&mut conn, 22, NOW);
    assert!(ask(&mut conn, &snapshot, 22).is_none());

    let told: Vec<_> = seen(&conn, 20).unwrap().into_keys().collect();
    assert_eq!(told, [split]);
    for id in [21, 22] {
        let ended = ("check".to_owned(), None, None, false);
        assert_eq!(stored(&conn, id, split), Some(ended));
        assert!(seen(&conn, id).unwrap().is_empty(), "{id}");
    }
}

#[test]
fn a_check_is_asked_again_after_a_failure_that_can_pass() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    reserved(write(&mut conn, |tx| {
        reserve_request(tx, &claimed.lease, DAY, NOW)
    }));
    assert!(write(&mut conn, |tx| {
        fail(tx, &claimed.lease, FailureKind::RateLimited, Some(NOW), NOW)
    }));
    assert_eq!(stored(&conn, 20, split), None);
    assert!(waits(&conn, 20));
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Check);
}

/// Rail was closed three times while a request was on its way, so no answer and no failure came.
#[test]
fn a_check_whose_requests_got_no_answer_ends_without_an_error() {
    let (mut conn, snapshot, split) = lesson_and_hint(1);
    alert(&mut conn, 20, NOW);
    for _ in 0..3 {
        let claimed = ask(&mut conn, &snapshot, 20).unwrap();
        reserved(write(&mut conn, |tx| {
            reserve_request(tx, &claimed.lease, DAY, NOW)
        }));
        conn.execute(
            "UPDATE split_jobs SET lease_until=?1 WHERE thread_id=20",
            [NOW],
        )
        .unwrap();
    }
    assert!(waits(&conn, 20));
    assert!(ask(&mut conn, &snapshot, 20).is_none());
    let expected = ("check".to_owned(), None, None, false);
    assert_eq!(stored(&conn, 20, split), Some(expected));
    assert_eq!(source(&conn, 20, split), ResolutionSource::Personal);
    assert_eq!(dispatch_status(&conn, NOW).unwrap().errors, 0);
    assert!(!waits(&conn, 20));
}

/// The check ends, and the open question keeps the error. After a restart the service looks at the
/// failed question again, and it does not send it again.
#[test]
fn a_failed_request_with_an_open_question_stays_an_error() {
    let (mut conn, snapshot, split) = lesson_and_hint(2);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Check);
    refuse(&mut conn, &claimed);
    assert!(shows_error(&conn, 20));
    let expected = ("check".to_owned(), None, None, false);
    assert_eq!(stored(&conn, 20, split), Some(expected));
    conn.execute("UPDATE split_runtime SET generation=generation+1", [])
        .unwrap();
    assert!(waits(&conn, 20));
    assert!(ask(&mut conn, &snapshot, 20).is_none());
    assert!(!waits(&conn, 20));
    assert!(shows_error(&conn, 20));
}

/// A check that stays in the failed request would keep the error for ever.
#[test]
fn the_error_of_a_request_ends_when_the_person_files_its_open_question() {
    let (mut conn, snapshot, split) = lesson_and_hint(2);
    alert(&mut conn, 20, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Check);
    refuse(&mut conn, &claimed);
    assert_eq!(dispatch_status(&conn, NOW).unwrap().errors, 1);
    file(&mut conn, &snapshot, 20, snapshot.definitions[1].id, true);
    assert_eq!(dispatch_status(&conn, NOW).unwrap().errors, 0);
    assert!(!waits(&conn, 20));
}

fn shows_error(conn: &Connection, id: i64) -> bool {
    kinds(conn, id).values().any(|kind| kind == "error")
}

/// Jev refuses this request for good.
fn refuse(conn: &mut Connection, claimed: &ClaimedEvaluation) {
    reserved(write(conn, |tx| {
        reserve_request(tx, &claimed.lease, DAY, NOW)
    }));
    assert!(write(conn, |tx| {
        fail(tx, &claimed.lease, FailureKind::Permanent, None, NOW)
    }));
}
