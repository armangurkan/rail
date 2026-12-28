use super::*;
use crate::ops::splits::SplitRulesResetRequest;
use crate::store::splits::hints::lane::{self, due_test};

pub(super) type Answer = (String, Option<f64>, Option<f64>, Option<f64>);

pub(super) const HOUR: i64 = 60 * 60;

/// This split of account 1 is in its test.
pub(super) fn start_test(conn: &Connection, split: SplitId) {
    conn.execute(
        "INSERT INTO split_hint_uses(account_id,split_id,question_hash,state,choices,decided_at)
         SELECT 1,id,question_hash,'testing',5,?2 FROM split_definitions WHERE id=?1",
        params![split.to_string(), NOW - 50],
    )
    .unwrap();
}

/// The person filed this conversation, and the test wants the answers of Jev for it.
pub(super) fn wait(conn: &Connection, id: i64, split: SplitId) {
    let input = present(conn, id).canonical.hash;
    let added = conn.execute(
        "INSERT INTO split_hint_tests(thread_id,split_id,account_id,input_hash,direction,choice)
         SELECT thread_id,split_id,account_id,?3,1,iif(decision='include',1,-1) FROM split_rules
         WHERE thread_id=?1 AND split_id=?2 AND decision IN ('include','exclude')",
        params![id, split.to_string(), input.as_str()],
    );
    assert_eq!(added.unwrap(), 1, "the person made no choice about {id}");
}

/// The sync takes this conversation out of the Inbox.
pub(super) fn archive(conn: &mut Connection, id: i64) {
    let mail = "SELECT id FROM messages WHERE thread_id=?1";
    let gone = format!("DELETE FROM message_folders WHERE message_id IN ({mail})");
    move_mail(conn, id, &gone);
}

fn back_to_inbox(conn: &mut Connection, id: i64) {
    let mail = "SELECT id,1 FROM messages WHERE thread_id=?1";
    let back = format!("INSERT INTO message_folders(message_id,folder_id) {mail}");
    move_mail(conn, id, &back);
}

/// The sync looks at each conversation again whose folders changed.
fn move_mail(conn: &mut Connection, id: i64, change: &str) {
    write(conn, |tx| {
        assert_ne!(tx.execute(change, [id])?, 0);
        mark_dirty(tx, &[id], DirtyReason::Eligibility)
    });
}

/// A test of the first split runs. These filed conversations are not in the Inbox any more.
pub(super) fn running_test(ids: &[i64]) -> (Connection, SplitSnapshot, SplitId) {
    let (mut conn, mut snapshot) = fixture();
    let split = snapshot.definitions[0].id;
    snapshot.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
    snapshot.revision = ConfigRevision::from_bytes(b"config2");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    allow(&conn, 1);
    start_test(&conn, split);
    for id in ids {
        mail(&mut conn, 1, *id, NEWS);
        file(&mut conn, &snapshot, *id, split, true);
        archive(&mut conn, *id);
        wait(&conn, *id, split);
    }
    (conn, snapshot, split)
}

/// The person filed this conversation into one more split before it left the Inbox, and that
/// split tests its hint with it too.
pub(super) fn also_filed(conn: &mut Connection, snapshot: &SplitSnapshot, id: i64, split: SplitId) {
    back_to_inbox(conn, id);
    file(conn, snapshot, id, split, true);
    archive(conn, id);
    start_test(conn, split);
    wait(conn, id, split);
}

pub(super) fn due(conn: &Connection, now: i64) -> Option<i64> {
    due_test(conn, &[1, 2], now)
        .unwrap()
        .map(|thread| thread.thread_id)
}

pub(super) fn claim_test(conn: &mut Connection, id: i64, now: i64) -> Option<ClaimedEvaluation> {
    let input = present(conn, id);
    write(conn, |tx| lane::claim(tx, &input.thread, Some(&input), now))
}

pub(super) fn send(conn: &mut Connection, claimed: &ClaimedEvaluation, now: i64) {
    reserved(write(conn, |tx| {
        reserve_request(tx, &claimed.lease, DAY, now)
    }));
}

/// Jev answers the plain question, the soft hint and the firm hint of each split.
pub(super) fn three_answers(
    claimed: &ClaimedEvaluation,
    plain: f64,
    soft: Option<f64>,
    firm: Option<f64>,
) -> ValidatedBatch {
    let splits = claimed.lease.question_hashes.keys();
    let hinted: BTreeMap<_, _> = [(HintForm::Soft, soft), (HintForm::Firm, firm)]
        .into_iter()
        .filter_map(|(form, answer)| Some((form, answer?)))
        .collect();
    ValidatedBatch {
        model: MODEL.to_owned(),
        mail_evidence: None,
        answers: splits.clone().map(|id| (*id, plain)).collect(),
        hinted: splits.map(|id| (*id, hinted.clone())).collect(),
        usage: None,
    }
}

/// The request ends without an answer.
pub(super) fn no_answer(
    conn: &mut Connection,
    claimed: &ClaimedEvaluation,
    kind: FailureKind,
    now: i64,
) {
    let retry = kind.retryable().then_some(now + 10);
    assert!(write(conn, |tx| fail(tx, &claimed.lease, kind, retry, now)));
}

pub(super) fn answer(
    conn: &mut Connection,
    claimed: &ClaimedEvaluation,
    batch: &ValidatedBatch,
) -> bool {
    write(conn, |tx| complete(tx, &claimed.lease, batch, NOW))
}

pub(super) fn row(conn: &Connection, id: i64, split: SplitId) -> Answer {
    conn.query_row(
        "SELECT state,plain,soft,firm FROM split_hint_tests WHERE thread_id=?1 AND split_id=?2",
        params![id, split.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .unwrap()
}

/// The row of the queue: state, suspended, attempts.
pub(super) fn queued(conn: &Connection, id: i64) -> (String, bool, i64) {
    conn.query_row(
        "SELECT state,suspended,attempts FROM split_jobs WHERE thread_id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .unwrap()
}

#[test]
fn a_test_asks_mail_outside_the_inbox_and_stores_no_prediction() {
    let (mut conn, snapshot, split) = running_test(&[20]);
    let before = kinds(&conn, 20);
    assert_eq!(due(&conn, NOW), Some(20));
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    assert_eq!(claimed.lease.purpose, LeasePurpose::HintTest);
    assert!(claimed.lease.hints.is_empty());
    assert!(!claimed.request.collect_mail_evidence);
    let plain = evaluation(&snapshot, &present(&conn, 20));
    let question = &plain.questions[&split.question_id()];
    assert_eq!(
        claimed.request.questions,
        BTreeMap::from([(split.question_id(), question.clone())])
    );
    let forms = [HintForm::Soft, HintForm::Firm];
    assert_eq!(
        claimed.request.hinted,
        forms
            .map(|form| (question_id(split, form), with_habit(question, form, true)))
            .into()
    );
    send(&mut conn, &claimed, NOW);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &claimed, &batch));
    let expected = ("answered".to_owned(), Some(0.2), Some(0.7), Some(0.9));
    assert_eq!(row(&conn, 20, split), expected);
    assert_eq!(decides(&conn, 20, split), None);
    assert_eq!(stored(&conn, 20, split), None);
    assert_eq!(kinds(&conn, 20), before);
    assert_eq!(queued(&conn, 20), ("queued".to_owned(), true, 0));
    assert_eq!(due(&conn, NOW), None);
}

fn filed(conn: &Connection, id: i64) -> Result<RawConversation, SplitStoreError> {
    let thread = thread_ref(conn, id).unwrap().unwrap();
    raw_filed_conversation(conn, &thread)
}

#[test]
fn a_test_needs_the_consent_for_hints_and_a_running_test() {
    let (conn, ..) = running_test(&[20]);
    assert_eq!(filed(&conn, 20).unwrap().messages.len(), 1);
    assert_eq!(due_test(&conn, &[2], NOW).unwrap(), None);
    for change in [
        "DELETE FROM split_hint_accounts",
        "UPDATE split_hint_accounts SET enabled=0",
        "UPDATE split_hint_accounts SET consent_version=consent_version+1",
        "UPDATE split_hint_uses SET state='taken_back'",
        "UPDATE split_hint_tests SET state='failed'",
    ] {
        let (mut conn, ..) = running_test(&[20]);
        let claimed = claim_test(&mut conn, 20, NOW).unwrap();
        conn.execute(change, []).unwrap();
        let tx = conn.transaction().unwrap();
        assert_eq!(
            reserve_request(&tx, &claimed.lease, DAY, NOW).unwrap_err(),
            SplitStoreError::StaleLease,
            "{change}"
        );
        drop(tx);
        assert_eq!(due(&conn, NOW + 60), None, "{change}");
        assert!(claim_test(&mut conn, 20, NOW + 60).is_none(), "{change}");
        let refused = filed(&conn, 20).unwrap_err();
        assert_eq!(refused, SplitStoreError::NotReady, "{change}");
    }
}

/// Another conversation can take the number of one that is gone. Its text is not the one that the
/// person filed.
#[test]
fn the_text_of_a_later_conversation_with_this_number_is_not_read() {
    let (conn, ..) = running_test(&[20]);
    let mut gone = thread_ref(&conn, 20).unwrap().unwrap();
    assert!(raw_filed_conversation(&conn, &gone).is_ok());
    gone.incarnation = uuid::Uuid::new_v4();
    let refused = raw_filed_conversation(&conn, &gone).unwrap_err();
    assert_eq!(refused, SplitStoreError::Conflict);
}

/// The sync looked at the conversation again, and the worker prepares no mail outside the Inbox.
/// The test read the text itself.
#[test]
fn a_test_needs_no_mail_that_the_queue_prepared() {
    let (mut conn, _, split) = running_test(&[20]);
    touch(&mut conn, 20);
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &claimed, &batch));
    assert_eq!(row(&conn, 20, split).0, "answered");
}

/// A message comes while the test asks about the conversation. The answer is about an older text.
#[test]
fn a_test_takes_no_answer_about_an_older_text() {
    let (mut conn, _, split) = running_test(&[20]);
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    touch(&mut conn, 20);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(!answer(&mut conn, &claimed, &batch));
    assert_eq!(
        row(&conn, 20, split),
        ("waiting".to_owned(), None, None, None)
    );
}

#[test]
fn a_test_rests_while_rail_may_not_ask() {
    for change in [
        "UPDATE split_runtime SET enabled=0",
        "UPDATE split_runtime SET ready=0",
        "UPDATE split_runtime SET dispatch_pause='auth_failed'",
        "UPDATE split_accounts SET consent_version=consent_version+1",
        "UPDATE split_runtime SET daily_request_limit=1",
        "UPDATE split_runtime SET provider_retry_after=1700000060",
    ] {
        let (mut conn, _, split) = running_test(&[20]);
        let input = present(&conn, 20);
        assert_eq!(due(&conn, NOW), Some(20), "{change}");
        conn.execute(change, []).unwrap();
        assert_eq!(due(&conn, NOW), None, "{change}");
        let claimed = write(&mut conn, |tx| {
            lane::claim(tx, &input.thread, Some(&input), NOW)
        });
        assert!(claimed.is_none(), "{change}");
        assert_eq!(row(&conn, 20, split).0, "waiting", "{change}");
    }
}

#[test]
fn a_test_never_takes_a_conversation_of_the_queue() {
    let (mut conn, snapshot, split) = running_test(&[]);
    mail(&mut conn, 1, 20, NEWS);
    file(&mut conn, &snapshot, 20, split, true);
    wait(&conn, 20, split);
    // The second split still waits for Jev, so this conversation stands in the queue.
    assert_eq!(due(&conn, NOW), None);
    assert!(claim_test(&mut conn, 20, NOW).is_none());
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(claimed.lease.purpose, LeasePurpose::Mail);
    assert_eq!(due(&conn, NOW), None);
    assert!(reply(&mut conn, &claimed, 0.9, None));
    assert_eq!(due(&conn, NOW), Some(20));
}

#[test]
fn one_test_request_at_a_time() {
    let (mut conn, snapshot, split) = running_test(&[20, 21]);
    let first = claim_test(&mut conn, 20, NOW).unwrap();
    assert_eq!(due(&conn, NOW), None);
    assert!(claim_test(&mut conn, 21, NOW).is_none());
    // New mail finds the second place free.
    mail(&mut conn, 1, 30, NEWS);
    assert!(ask(&mut conn, &snapshot, 30).is_some());
    send(&mut conn, &first, NOW);
    let batch = three_answers(&first, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &first, &batch));
    assert_eq!(due(&conn, NOW), Some(21));
    // Two requests about new mail run, so there is no place for a test.
    mail(&mut conn, 1, 31, NEWS);
    assert!(ask(&mut conn, &snapshot, 31).is_some());
    assert!(claim_test(&mut conn, 21, NOW).is_none());
    assert_eq!(row(&conn, 21, split).0, "waiting");
}

#[test]
fn a_changed_mail_fails_and_is_not_sent() {
    let (mut conn, _, split) = running_test(&[20, 21, 22]);
    // The text is not the one that the test was planned with.
    conn.execute(
        "UPDATE split_hint_tests SET input_hash='older' WHERE thread_id=20",
        [],
    )
    .unwrap();
    assert!(claim_test(&mut conn, 20, NOW).is_none());
    assert_eq!(row(&conn, 20, split).0, "failed");
    // The conversation cannot be read any more.
    let thread = thread_ref(&conn, 21).unwrap().unwrap();
    assert!(write(&mut conn, |tx| lane::claim(tx, &thread, None, NOW)).is_none());
    assert_eq!(row(&conn, 21, split).0, "failed");
    // A message comes between the look at the text and the claim. The next look sees it.
    let input = present(&conn, 22);
    write(&mut conn, |tx| mark_dirty(tx, &[22], DirtyReason::Semantic));
    let claimed = write(&mut conn, |tx| {
        lane::claim(tx, &input.thread, Some(&input), NOW)
    });
    assert!(claimed.is_none());
    assert_eq!(row(&conn, 22, split).0, "waiting");
    // A message comes between the claim and the request.
    let claimed = claim_test(&mut conn, 22, NOW).unwrap();
    write(&mut conn, |tx| mark_dirty(tx, &[22], DirtyReason::Semantic));
    let tx = conn.transaction().unwrap();
    assert_eq!(
        reserve_request(&tx, &claimed.lease, DAY, NOW).unwrap_err(),
        SplitStoreError::StaleLease
    );
}

#[test]
fn a_test_waits_during_an_outage_and_a_rate_limit() {
    let (mut conn, ..) = running_test(&[20, 21]);
    conn.execute(
        "UPDATE split_runtime SET provider_retry_after=?1",
        [NOW + 60],
    )
    .unwrap();
    assert_eq!(due(&conn, NOW), None);
    assert_eq!(due(&conn, NOW + 60), Some(20));
    conn.execute("UPDATE split_runtime SET provider_retry_after=NULL", [])
        .unwrap();
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    let retry = Some(NOW + 2);
    assert!(write(&mut conn, |tx| {
        fail(tx, &claimed.lease, FailureKind::Transient, retry, NOW)
    }));
    assert_eq!(due(&conn, NOW + 1), None);
    // The outage is over. The conversation that failed rests, and the other one has its turn.
    assert_eq!(due(&conn, NOW + 2), Some(21));
}

/// New mail keeps the larger half of an odd limit.
#[test]
fn a_test_leaves_new_mail_at_least_half_of_the_daily_limit() {
    let (conn, ..) = running_test(&[20]);
    for (limit, for_tests) in [(1, 0), (2, 1), (3, 1), (4, 2), (5, 2)] {
        for started in 0..=limit {
            start_of_the_day(&conn, limit, started);
            let expected = (started < for_tests).then_some(20);
            assert_eq!(due(&conn, NOW), expected, "{started} of {limit}");
        }
    }
}

#[test]
fn a_test_uses_at_most_half_of_the_daily_limit() {
    let (mut conn, ..) = running_test(&[20, 21]);
    conn.execute("UPDATE split_runtime SET daily_request_limit=2", [])
        .unwrap();
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &claimed, &batch));
    assert_eq!(due(&conn, NOW), None);
    let tomorrow = NOW + 24 * 60 * 60;
    assert_eq!(due(&conn, tomorrow), Some(21));
}

/// The rows of a split that is off wait for the day when it is on again. The next split goes on.
#[test]
fn the_test_of_a_split_that_is_off_rests() {
    let (mut conn, snapshot, split) = running_test(&[20]);
    let other = snapshot.definitions[1].id;
    start_test(&conn, other);
    mail(&mut conn, 1, 21, NEWS);
    file(&mut conn, &snapshot, 21, other, true);
    archive(&mut conn, 21);
    wait(&conn, 21, other);
    assert_eq!(due(&conn, NOW), Some(20));
    let hash: String = conn
        .query_row(
            "SELECT question_hash FROM split_definitions WHERE id=?1",
            [split.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let change = "UPDATE split_definitions SET enabled=?2,question_hash=?3 WHERE id=?1";
    for (enabled, question) in [(0, hash.as_str()), (1, "another question")] {
        conn.execute(change, params![split.to_string(), enabled, question])
            .unwrap();
        assert_eq!(due(&conn, NOW), Some(21), "{question}");
        assert!(claim_test(&mut conn, 20, NOW).is_none(), "{question}");
        assert_eq!(row(&conn, 20, split).0, "waiting", "{question}");
    }
    conn.execute(change, params![split.to_string(), 1, hash])
        .unwrap();
    assert_eq!(due(&conn, NOW), Some(20));
}

#[test]
fn a_conversation_that_comes_back_to_the_inbox_is_asked_as_mail() {
    let (mut conn, snapshot, split) = running_test(&[20]);
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    back_to_inbox(&mut conn, 20);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &claimed, &batch));
    assert_eq!(row(&conn, 20, split).0, "answered");
    let mail = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(mail.lease.purpose, LeasePurpose::Mail);
    let open = snapshot.definitions[1].id.question_id();
    assert_eq!(mail.request.questions.keys().collect::<Vec<_>>(), [&open]);
}

/// The question of a mail in the Inbox opens again while the request of the test runs. The test
/// gets its answer, and the mail does not wait for the end of a lease.
#[test]
fn a_question_that_opens_during_a_test_request_is_asked_next() {
    let (mut conn, snapshot, split) = running_test(&[]);
    let other = snapshot.definitions[1].id;
    mail(&mut conn, 1, 20, NEWS);
    for id in [split, other] {
        file(&mut conn, &snapshot, 20, id, true);
    }
    wait(&conn, 20, split);
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    let reset = SplitRulesResetRequest {
        thread: claimed.lease.thread.clone(),
        scope: SplitScope::Conversation,
        split_id: Some(other),
        expected_revision: snapshot.revision.clone(),
        expected_rules_revision: runtime(&conn).unwrap().rules_revision,
    };
    write(&mut conn, |tx| reset_rules(tx, &reset, NOW));
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &claimed, &batch));
    assert_eq!(row(&conn, 20, split).0, "answered");
    let mail = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(mail.lease.purpose, LeasePurpose::Mail);
}

/// Seven splits test their hints with conversation 20.
pub(super) fn seven_splits() -> (Connection, SplitSnapshot) {
    let (mut conn, mut snapshot, _) = running_test(&[20]);
    for number in 3..=7 {
        let mut split = definition();
        split.name = format!("Kind {number}");
        split.question = format!("Is this of kind {number}?");
        snapshot.definitions.push(split);
    }
    snapshot.revision = ConfigRevision::from_bytes(b"seven splits");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    for split in &snapshot.definitions[1..] {
        also_filed(&mut conn, &snapshot, 20, split.id);
    }
    (conn, snapshot)
}

#[test]
fn seven_splits_need_two_requests() {
    let (mut conn, _) = seven_splits();
    let first = claim_test(&mut conn, 20, NOW).unwrap();
    assert_eq!(
        (first.request.questions.len(), first.request.hinted.len()),
        (6, 12)
    );
    send(&mut conn, &first, NOW);
    let batch = three_answers(&first, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &first, &batch));
    assert_eq!(due(&conn, NOW), Some(20));
    let rest = claim_test(&mut conn, 20, NOW).unwrap();
    assert_eq!(
        (rest.request.questions.len(), rest.request.hinted.len()),
        (1, 2)
    );
}

/// Two splits test their hints with one conversation. Each letter of these questions takes six in
/// the request.
fn two_tests(letters: [usize; 2]) -> (Connection, [SplitId; 2]) {
    let (mut conn, snapshot, split) = running_test(&[20]);
    let splits = [split, snapshot.definitions[1].id];
    also_filed(&mut conn, &snapshot, 20, splits[1]);
    for (split, letters) in splits.iter().zip(letters) {
        let change = "UPDATE split_definitions SET question=?2 WHERE id=?1";
        let text = "\u{1}".repeat(letters);
        conn.execute(change, params![split.to_string(), text])
            .unwrap();
    }
    (conn, splits)
}

/// Send what waits now. Each request asks one split, without a hint and with both forms of it.
fn asked_one_by_one(conn: &mut Connection) -> Vec<SplitId> {
    let mut asked = Vec::new();
    for _ in 0..3 {
        let Some(claimed) = due(conn, NOW).and_then(|id| claim_test(conn, id, NOW)) else {
            continue;
        };
        let request = &claimed.request;
        assert_eq!((request.questions.len(), request.hinted.len()), (1, 2));
        asked.extend(claimed.lease.question_hashes.keys().copied());
        send(conn, &claimed, NOW);
        let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
        assert!(answer(conn, &claimed, &batch));
    }
    asked.sort_unstable();
    asked
}

#[test]
fn a_long_mail_leaves_a_split_for_the_next_request_and_no_hint() {
    let (mut conn, mut splits) = two_tests([2000, 2000]);
    splits.sort_unstable();
    assert_eq!(asked_one_by_one(&mut conn), splits);
    assert_eq!(due(&conn, NOW), None);
    for split in splits {
        assert_eq!(row(&conn, 20, split).0, "answered");
    }
}

#[test]
fn a_split_that_has_no_room_alone_gets_no_answer() {
    let (mut conn, [long, short]) = two_tests([4000, 10]);
    assert_eq!(asked_one_by_one(&mut conn), [short]);
    assert_eq!(due(&conn, NOW), None);
    assert_eq!(row(&conn, 20, long).0, "failed");
    assert_eq!(row(&conn, 20, short).0, "answered");
}
