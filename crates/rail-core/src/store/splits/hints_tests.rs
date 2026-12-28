use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};

use super::hints::answers::plain_part;
use super::hints::evidence::{tallies, tally};
use super::hints::settle::{needs_step, step};
use super::test_support::*;
use super::*;
use crate::config::splits::UNLIMITED_DAILY_REQUESTS;
use crate::ops::splits::{
    SplitRouteRequest, SplitRouteResponse, SplitTeachApplyRequest, SplitTeachReadRequest,
};
use crate::splits::hosted_consent::HINT_CONSENT_VERSION;
use crate::splits::*;

#[path = "hints_tests/answered_doubts.rs"]
mod answered_doubts;
#[path = "hints_tests/apart.rs"]
mod apart;
#[path = "hints_tests/bounds.rs"]
mod bounds;
#[path = "hints_tests/checks.rs"]
mod checks;
#[path = "hints_tests/consent.rs"]
mod consent;
#[path = "hints_tests/doubts.rs"]
mod doubts;
#[path = "hints_tests/evidence.rs"]
mod evidence;
#[path = "hints_tests/judge.rs"]
mod judge;
#[path = "hints_tests/lane.rs"]
mod lane;
#[path = "hints_tests/lane_ends.rs"]
mod lane_ends;
#[path = "hints_tests/lane_turns.rs"]
mod lane_turns;
#[path = "hints_tests/live.rs"]
mod live;
#[path = "hints_tests/plan.rs"]
mod plan;
#[path = "hints_tests/queue.rs"]
mod queue;
#[path = "hints_tests/read.rs"]
mod read;
#[path = "hints_tests/settle.rs"]
mod settle;
#[path = "hints_tests/settled_doubts.rs"]
mod settled_doubts;
#[path = "hints_tests/waiting.rs"]
mod waiting;
#[path = "hints_tests/withdrawn.rs"]
mod withdrawn;

pub(super) const NOW: i64 = 1_700_000_000;

const DAY: &str = "2023-11-14";

/// The model that answered in the test of each hint.
const MODEL: &str = "jev-1.14.0";

pub(super) const NEWS: &str = "news@example.test";

const ALERT: &str =
    "Production checkout is failing. Requests are timing out. Page the on-call engineer.";

/// The mail as the worker reads it now. It does not have to be in the Inbox.
fn present(conn: &Connection, id: i64) -> PreparedInput {
    let thread = thread_ref(conn, id).unwrap().unwrap();
    let raw = super::input::checked_raw_snapshot(conn, &thread).unwrap();
    PreparedInput {
        thread,
        expected_dirty_revision: raw.dirty_revision,
        canonical: canonical_input(&raw).unwrap(),
        anchor: raw.anchor,
    }
}

/// A mail of `sender` with this text comes at this time, and the worker reads it.
pub(super) fn arrive(
    conn: &mut Connection,
    account: i64,
    id: i64,
    sender: &str,
    text: [&str; 2],
    at: i64,
) {
    seed(conn, account, id);
    let from = format!(r#"[{{"address":"{sender}","name":"News"}}]"#);
    conn.execute(
        "UPDATE messages SET from_json=?2,subject=?3,body_text=?4,date=?5,internal_date=?5*1000
         WHERE thread_id=?1",
        params![id, from, text[0], text[1], at],
    )
    .unwrap();
    conn.execute(
        "UPDATE threads SET last_date=?2,subject=?3 WHERE id=?1",
        params![id, at, text[0]],
    )
    .unwrap();
    look(conn, id);
}

/// The sync changed this conversation, and the worker reads it again.
fn look(conn: &mut Connection, id: i64) {
    touch(conn, id);
    read_mail(conn, id);
}

/// The sync changed this conversation, and the lessons looked at it at once. The worker did not
/// read it yet. A change of a body ends its verification, and the sync that brings a new body
/// verifies it.
fn touch(conn: &mut Connection, id: i64) {
    mark_fetched_thread_bodies(conn, id);
    write(conn, |tx| mark_dirty(tx, &[id], DirtyReason::Semantic));
}

/// The sync takes this mail out of the Inbox. Returns the folder where it was.
pub(super) fn leave_the_inbox(conn: &mut Connection, id: i64) -> i64 {
    let gone = "DELETE FROM message_folders WHERE message_id=?1 RETURNING folder_id";
    let folder = conn.query_row(gone, [id], |row| row.get(0)).unwrap();
    write(conn, |tx| mark_dirty(tx, &[id], DirtyReason::Eligibility));
    folder
}

/// The sync finds this mail in the Inbox again.
pub(super) fn come_back(conn: &mut Connection, id: i64, folder: i64) {
    let back = "INSERT INTO message_folders(message_id,folder_id) VALUES(?1,?2)";
    conn.execute(back, [id, folder]).unwrap();
    write(conn, |tx| mark_dirty(tx, &[id], DirtyReason::Eligibility));
}

/// The worker reads this conversation for the queue.
fn read_mail(conn: &mut Connection, id: i64) {
    let input = present(conn, id);
    write(conn, |tx| prepare(tx, &input));
}

/// A conversation of this account whose first received message came from `sender`.
pub(super) fn mail(conn: &mut Connection, account: i64, id: i64, sender: &str) {
    let subject = format!("Letter {id}");
    arrive(
        conn,
        account,
        id,
        sender,
        [&subject, "The news of this week."],
        NOW,
    );
}

/// The person puts this conversation into the split, or takes it out.
pub(super) fn file(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    id: i64,
    split: SplitId,
    included: bool,
) -> SplitRouteResponse {
    let change = change(conn, snapshot, id, split, included);
    write(conn, |tx| route(tx, &change, NOW))
}

fn change(
    conn: &Connection,
    snapshot: &SplitSnapshot,
    id: i64,
    split: SplitId,
    included: bool,
) -> SplitRouteRequest {
    SplitRouteRequest {
        threads: vec![thread_ref(conn, id).unwrap().unwrap()],
        source_split_id: (!included).then_some(split),
        destination_split_id: included.then_some(split),
        scope: SplitScope::Conversation,
        expected_revision: snapshot.revision.clone(),
        expected_rules_revision: runtime(conn).unwrap().rules_revision,
    }
}

/// Write the note that the job of the choices keeps for a standing choice.
fn note(conn: &Connection, id: i64, split: SplitId, reason: Option<&str>) {
    let changed = conn
        .execute(
            "INSERT OR REPLACE INTO split_choice_notes
                (thread_id,split_id,rule_revision,input_revision,question_hash,reason)
             SELECT r.thread_id,r.split_id,r.revision,1,'question',?3 FROM split_rules r
             WHERE r.thread_id=?1 AND r.split_id=?2 AND r.scope='conversation'",
            params![id, split.to_string(), reason],
        )
        .unwrap();
    assert_eq!(changed, 1, "no standing choice for {id}");
}

/// The person of this account agreed to hints.
pub(super) fn allow(conn: &Connection, account: i64) {
    conn.execute(
        "INSERT INTO split_hint_accounts(account_id,consent_version,approved_at) VALUES(?1,?2,?3)",
        params![account, HINT_CONSENT_VERSION, NOW - 100],
    )
    .unwrap();
}

/// The hint passed its test for this split of account 1, shortly before the newest mail.
pub(super) fn put_in_use(conn: &Connection, split: SplitId, form: HintForm) {
    put_in_use_for(conn, 1, split, form);
}

fn put_in_use_for(conn: &Connection, account: i64, split: SplitId, form: HintForm) {
    conn.execute(
        "INSERT INTO split_hint_uses
            (account_id,split_id,question_hash,state,form,choices,decided_at,tested_at,model)
         SELECT ?1,id,question_hash,'in_use',?3,5,?4,?4,?5 FROM split_definitions WHERE id=?2",
        params![account, split.to_string(), form.number(), NOW - 50, MODEL],
    )
    .unwrap();
}

/// The conversations that are, or are not, in the part that gets the plain question only.
fn conversations(split: SplitId, plain: bool) -> impl Iterator<Item = i64> {
    (100..).filter(move |id| plain_part(*id, &split.to_string()) == plain)
}

fn conversation(split: SplitId, plain: bool) -> i64 {
    conversations(split, plain).next().unwrap()
}

/// The first split of account 1 with a hint in use: two earlier mails of the sender stand in it.
fn hint_in_use() -> (Connection, SplitSnapshot, SplitId) {
    let (mut conn, snapshot) = fixture();
    let split = snapshot.definitions[0].id;
    for id in [11, 12] {
        mail(&mut conn, 1, id, NEWS);
        file(&mut conn, &snapshot, id, split, true);
    }
    allow(&conn, 1);
    put_in_use(&conn, split, HintForm::Soft);
    (conn, snapshot, split)
}

/// The question that the worker would send for this conversation now.
pub(super) fn ask(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    id: i64,
) -> Option<ClaimedEvaluation> {
    let input = present(conn, id);
    let request = evaluation(snapshot, &input);
    write(conn, |tx| claim(tx, &input, &request, NOW))
}

/// The person switches this split off in the configuration.
fn switch_off(conn: &mut Connection, snapshot: &mut SplitSnapshot, split: SplitId) {
    for definition in &mut snapshot.definitions {
        definition.enabled &= definition.id != split;
    }
    snapshot.revision = ConfigRevision::from_bytes(b"one split is off");
    write(conn, |tx| reconcile(tx, snapshot));
}

/// This split is the only one with a question, and the day has no limit. So each step of the hints
/// is about this split.
fn keep_only(conn: &mut Connection, snapshot: &mut SplitSnapshot, split: SplitId) {
    snapshot.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
    let mut others = snapshot.definitions.iter().map(|definition| definition.id);
    let other = others.find(|id| *id != split).unwrap();
    switch_off(conn, snapshot, other);
}

/// Each split keeps its question, and the day has no limit.
fn without_a_limit(conn: &mut Connection, snapshot: &mut SplitSnapshot) {
    snapshot.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
    snapshot.revision = ConfigRevision::from_bytes(b"no limit for a day");
    write(conn, |tx| reconcile(tx, snapshot));
}

/// A new mail of this sender comes, and Jev answers. Whether the question had a hint follows from
/// the number of the conversation (`conversations`).
fn asked_and_answered(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    (account, id, sender): (i64, i64, &str),
    [plain, hinted]: [f64; 2],
) {
    mail(conn, account, id, sender);
    let claimed = ask(conn, snapshot, id).unwrap();
    assert!(reply(conn, &claimed, plain, Some(hinted)));
}

/// The worker does the small steps of the hints until none is left. Returns their number.
pub(super) fn steps(conn: &mut Connection) -> usize {
    steps_at(conn, NOW)
}

fn steps_at(conn: &mut Connection, now: i64) -> usize {
    let mut count = 0;
    while needs_step(conn, now).unwrap() {
        assert!(write(conn, |tx| step(tx, now)), "a step without an effect");
        count += 1;
        assert!(count < 50, "the steps do not end");
    }
    assert!(!write(conn, |tx| step(tx, now)));
    count
}

/// What Rail knows about the hint of a split of account 1: state, form, number of own choices, and
/// the numbers of its test (pairs, then the errors without a hint, with the soft one, with the firm
/// one).
fn known(conn: &Connection, split: SplitId) -> Option<(String, Option<i64>, i64, [i64; 4])> {
    conn.query_row(
        "SELECT state,form,choices,pairs,wrong_plain,wrong_soft,wrong_firm FROM split_hint_uses
         WHERE account_id=1 AND split_id=?1",
        [split.to_string()],
        |row| {
            let numbers = [row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?];
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, numbers))
        },
    )
    .optional()
    .unwrap()
}

/// Whether the queue has this conversation now.
fn waits(conn: &Connection, id: i64) -> bool {
    let due = due_threads(conn, NOW, 100).unwrap();
    due.iter().any(|thread| thread.thread_id == id)
}

/// The person teaches Rail that mail like this conversation belongs into the split.
fn teach(conn: &mut Connection, snapshot: &SplitSnapshot, id: i64, split: SplitId) {
    teach_as(conn, snapshot, id, split, RuleDecision::Include);
}

fn teach_as(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    id: i64,
    split: SplitId,
    decision: RuleDecision,
) {
    teach_at(conn, snapshot, (id, split), decision, NOW - 90);
}

pub(super) fn teach_at(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    (id, split): (i64, SplitId),
    decision: RuleDecision,
    now: i64,
) {
    let read = SplitTeachReadRequest {
        thread: thread_ref(conn, id).unwrap().unwrap(),
        expected_revision: snapshot.revision.clone(),
    };
    let authority = teach_read(conn, &read).unwrap();
    let change = SplitTeachApplyRequest {
        thread: authority.thread.clone(),
        split_id: split,
        decision,
        learn_similar: true,
        forget_example: false,
        expected_revision: authority.rules.revision.clone(),
        expected_rules_revision: authority.rules.rules_revision,
        expected_epoch: authority.epoch,
    };
    write(conn, |tx| rules::teach_apply(tx, &change, now));
}

/// What decides about this conversation in this split.
fn source(conn: &Connection, id: i64, split: SplitId) -> ResolutionSource {
    view::resolve_thread(conn, id, &[]).unwrap()[&split].source
}

/// Jev answers each plain question with `plain`, and each question with a hint with `hinted`.
fn reply(
    conn: &mut Connection,
    claimed: &ClaimedEvaluation,
    plain: f64,
    hinted: Option<f64>,
) -> bool {
    reply_with(conn, claimed, plain, hinted, None)
}

/// The same, with what Jev says about the kind of the mail.
pub(super) fn reply_with(
    conn: &mut Connection,
    claimed: &ClaimedEvaluation,
    plain: f64,
    hinted: Option<f64>,
    mail_evidence: Option<MailEvidence>,
) -> bool {
    let answers = answers_of(claimed, plain, hinted);
    let batch = ValidatedBatch {
        mail_evidence,
        ..answers
    };
    finish(conn, claimed, &batch)
}

fn answers_of(claimed: &ClaimedEvaluation, plain: f64, hinted: Option<f64>) -> ValidatedBatch {
    ValidatedBatch {
        mail_evidence: None,
        model: MODEL.to_owned(),
        answers: claimed
            .lease
            .question_hashes
            .keys()
            .map(|id| (*id, plain))
            .collect(),
        hinted: claimed
            .lease
            .hints
            .iter()
            .filter(|(_, ask)| ask.arm != HintArm::Plain)
            .filter_map(|(id, ask)| Some((*id, [(ask.form, hinted?)].into())))
            .collect(),
        usage: None,
    }
}

/// The request leaves, and this answer comes.
fn finish(conn: &mut Connection, claimed: &ClaimedEvaluation, batch: &ValidatedBatch) -> bool {
    reserved(write(conn, |tx| {
        reserve_request(tx, &claimed.lease, DAY, NOW)
    }));
    write(conn, |tx| complete(tx, &claimed.lease, batch, NOW))
}

/// The stored answer of one conversation: arm, plain answer, answer with the hint, in use.
fn stored(
    conn: &Connection,
    id: i64,
    split: SplitId,
) -> Option<(String, Option<f64>, Option<f64>, bool)> {
    conn.query_row(
        "SELECT arm,plain,hinted,in_use FROM split_hint_answers WHERE thread_id=?1 AND split_id=?2",
        params![id, split.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .optional()
    .unwrap()
}

/// Whether Jev questions the lesson that files this mail (1) or keeps it out (-1), and whether this
/// answer is in use.
pub(super) fn doubt(conn: &Connection, id: i64) -> Option<(i64, bool)> {
    conn.query_row(
        "SELECT sign(doubted),in_use FROM split_hint_answers
         WHERE thread_id=?1 AND doubted IS NOT NULL",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .unwrap()
}

/// The answer that decides about this conversation.
fn decides(conn: &Connection, id: i64, split: SplitId) -> Option<f64> {
    conn.query_row(
        "SELECT probability FROM split_predictions WHERE thread_id=?1 AND split_id=?2",
        params![id, split.to_string()],
        |row| row.get(0),
    )
    .optional()
    .unwrap()
}

/// The person allows this number of requests on a day, and Rail sent some of them already.
fn start_of_the_day(conn: &Connection, limit: i64, started: i64) {
    conn.execute("UPDATE split_runtime SET daily_request_limit=?1", [limit])
        .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO split_budget(utc_day,requests_started) VALUES(?1,?2)",
        params![DAY, started],
    )
    .unwrap();
}
