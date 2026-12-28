use super::*;
use crate::ops::splits::{
    SplitTeachAction, SplitTeachFeedback, SplitTeachFeedbackRequest, SplitTeachProposalSource,
};
use crate::store::splits::reward;

#[path = "doubted_vote.rs"]
mod doubted_vote;
#[path = "last_look.rs"]
mod last_look;
#[path = "trainings.rs"]
mod trainings;

pub(super) fn setup(db: &mut Connection, snapshot: &mut SplitSnapshot) {
    snapshot.definitions.truncate(1);
    snapshot.definitions[0].question = "Active operational incidents".into();
    snapshot.revision = ConfigRevision::from_bytes(b"reward fixture");
    seed(db, 1, 3);
    seed(db, 1, 4);
    db.execute("UPDATE messages SET subject='Database service outage',body_text=
        'Production checkout is unavailable. Customers cannot place orders. Page the engineer now.'",[]).unwrap();
    crate::store::mark_split_fixture_bodies(db).unwrap();
    write(db, |tx| reconcile(tx, snapshot));
    write(db, |tx| {
        mark_dirty(tx, &[1, 2, 3, 4], DirtyReason::Semantic)
    });
}

pub(super) fn offer(
    db: &Connection,
    snapshot: &SplitSnapshot,
    id: i64,
) -> SplitTeachFeedbackRequest {
    let read = teach_read(db, &read_request(db, snapshot, id)).unwrap();
    let split = snapshot.definitions[0].id;
    SplitTeachFeedbackRequest {
        thread: read.thread,
        split_id: split,
        proposal: read.proposals[&split].clone(),
        expected_epoch: read.epoch,
        expected_revision: read.rules.revision,
        expected_rules_revision: read.rules.rules_revision,
        feedback: SplitTeachFeedback::Reject,
    }
}

fn feedback_count(db: &Connection) -> i64 {
    db.query_row(
        "SELECT count(*) FROM split_personal_examples WHERE shown IS NOT NULL",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn same_dirty_preparation_replacement_invalidates_both_read_and_writer_proof() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    let req = offer(&db, &config, 1);
    let admission = prepare_feedback(&db, &req).unwrap();
    let dirty = runtime(&db).unwrap().rules_revision;
    db.execute(
        "UPDATE split_thread_state SET input_hash=?1 WHERE thread_id=1",
        [InputHash::from_bytes(b"changed-preparation").as_str()],
    )
    .unwrap();
    assert_eq!(runtime(&db).unwrap().rules_revision, dirty);
    assert!(matches!(
        prepare_feedback(&db, &req),
        Err(SplitStoreError::Conflict)
    ));
    let tx = db.transaction().unwrap();
    assert!(matches!(
        rules::teach_feedback(&tx, &req, &admission, 6),
        Err(SplitStoreError::Conflict)
    ));
    tx.commit().unwrap();
    assert_eq!(feedback_count(&db), 0);
}

#[test]
fn unsupported_feature_scope_abstains_and_another_account_can_publish() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    for id in [1, 2] {
        let request = offer(&db, &config, id);
        let admission = prepare_feedback(&db, &request).unwrap();
        write(&mut db, |tx| {
            rules::teach_feedback(tx, &request, &admission, 5)
        });
    }
    db.execute(
        "UPDATE split_personal_examples SET features=X'FF' WHERE account_id=1",
        [],
    )
    .unwrap();
    for _ in 0..2 {
        let trained = reward::candidate(&db).unwrap().unwrap().train();
        assert!(write(&mut db, |tx| reward::publish(tx, &trained)));
    }
    assert!(reward::candidate(&db).unwrap().is_none());
    let state = db
        .prepare(
            "SELECT weights IS NULL,active=wanted FROM split_reward_models ORDER BY account_id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(state, vec![(true, true), (false, true)]);
    assert_eq!(
        offer(&db, &config, 3).proposal.action,
        SplitTeachAction::Abstain
    );
}

#[test]
fn signed_only_ingress_queues_one_point_without_reading_the_canonical_mail_input() {
    use rusqlite::{functions::FunctionFlags, types::ValueRef};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    const PROBE: &[u8] = b"ingress-remote-id-probe";
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    let req = offer(&db, &config, 1);
    let admission = prepare_feedback(&db, &req).unwrap();
    write(&mut db, |tx| rules::teach_feedback(tx, &req, &admission, 9));
    seed(&db, 1, 5);
    db.execute(
        "UPDATE messages SET remote_id='ingress-remote-id-probe' WHERE id=5",
        [],
    )
    .unwrap();
    let accesses = Arc::new(AtomicUsize::new(0));
    let observed = accesses.clone();
    db.create_scalar_function(
        "octet_length",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        move |ctx| {
            let value = match ctx.get_raw(0) {
                ValueRef::Text(v) | ValueRef::Blob(v) => v,
                ValueRef::Null => return Ok(None),
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            if value == PROBE {
                observed.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Some(i64::try_from(value.len()).unwrap()))
        },
    )
    .unwrap();
    write(&mut db, |tx| mark_dirty(tx, &[5], DirtyReason::Semantic));
    assert_eq!(accesses.load(Ordering::Relaxed), 0);
    assert!(
        db.prepare("SELECT 1 FROM split_reward_recheck WHERE thread_id=5")
            .unwrap()
            .exists([])
            .unwrap()
    );
    let thread = thread_ref(&db, 5).unwrap().unwrap();
    super::super::personal::bounded_input(&db, &thread).unwrap();
    assert!(accesses.load(Ordering::Relaxed) > 0);
}

#[test]
fn point_queue_overflow_coalesces_the_follow_up_without_rewinding_an_active_scan() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    let req = offer(&db, &config, 1);
    let admission = prepare_feedback(&db, &req).unwrap();
    write(&mut db, |tx| rules::teach_feedback(tx, &req, &admission, 9));
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(100) UNION ALL SELECT i+1 FROM n WHERE i<359)
        INSERT INTO threads(id,account_id,remote_id) SELECT i,1,'overflow'||i FROM n;
        INSERT INTO split_thread_state(thread_id,incarnation)
          SELECT id,printf('00000000-0000-4000-8000-%012d',id) FROM threads WHERE id>=100;
        UPDATE split_personal_reviews SET cursor=97,pages=3 WHERE account_id=1;",
    )
    .unwrap();
    write(&mut db, |tx| {
        for id in 100..360 {
            reward::evidence_available(tx, &thread_ref(tx, id)?.unwrap())?;
        }
        Ok(())
    });
    let counters=db.query_row("SELECT cursor,pages,(SELECT count(*) FROM split_reward_recheck),
        (SELECT count(*) FROM split_reward_overflow) FROM split_personal_reviews WHERE account_id=1",
        [],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?))).unwrap();
    assert_eq!(counters, (97, 3, 256, 1));
}

#[test]
fn same_hash_preparation_keeps_a_fresh_point_after_an_older_reader_finishes() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    let req = offer(&db, &config, 1);
    let admission = prepare_feedback(&db, &req).unwrap();
    write(&mut db, |tx| rules::teach_feedback(tx, &req, &admission, 9));
    let trained = reward::candidate(&db).unwrap().unwrap().train();
    assert!(write(&mut db, |tx| reward::publish(tx, &trained)));
    let thread = thread_ref(&db, 3).unwrap().unwrap();
    let input = super::super::personal::bounded_input(&db, &thread)
        .unwrap()
        .unwrap();
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    write(&mut db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    let stale = reward::pending_point(&db).unwrap().unwrap();
    let refreshed = super::super::personal::bounded_input(&db, &thread)
        .unwrap()
        .unwrap();
    assert_eq!(refreshed.canonical.hash, input.canonical.hash);
    assert!(write(&mut db, |tx| prepare(tx, &refreshed)));
    assert!(!write(&mut db, |tx| reward::apply_point(tx, &stale)));
    let fresh = reward::pending_point(&db).unwrap().unwrap();
    assert!(write(&mut db, |tx| reward::apply_point(tx, &fresh)));
    let current = teach_read(&db, &read_request(&db, &config, 3)).unwrap();
    assert_eq!(
        current.rules.resolutions[&req.split_id].source,
        ResolutionSource::Personal
    );
}

fn reject_practice_proposal(db: &mut Connection, snapshot: &SplitSnapshot) {
    let request = offer(db, snapshot, 1);
    assert_eq!(request.proposal.action, SplitTeachAction::Exclude);
    assert_eq!(request.proposal.source, SplitTeachProposalSource::Practice);
    let mut spoof = request.clone();
    spoof.proposal.action = SplitTeachAction::Include;
    assert!(matches!(
        prepare_feedback(db, &spoof),
        Err(SplitStoreError::Conflict)
    ));
    let admission = prepare_feedback(db, &request).unwrap();
    assert_eq!(feedback_count(db), 0);
    write(db, |tx| rules::teach_feedback(tx, &request, &admission, 20));
    assert_eq!(
        db.query_row(
            "SELECT shown,decision FROM split_personal_examples",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        )
        .unwrap(),
        (-1, 1)
    );
    assert!(matches!(
        prepare_feedback(db, &request),
        Err(SplitStoreError::Conflict)
    ));
}

#[test]
fn changed_payload_consent_blocks_training_and_an_in_flight_publication() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    reject_practice_proposal(&mut db, &config);
    let trained = reward::candidate(&db).unwrap().unwrap().train();
    db.execute(
        "UPDATE split_accounts SET payload_version=payload_version+1 WHERE account_id=1",
        [],
    )
    .unwrap();
    assert!(reward::candidate(&db).unwrap().is_none());
    assert!(!write(&mut db, |tx| reward::publish(tx, &trained)));
}

#[test]
fn cold_feedback_binds_shown_action_and_snapshot_then_restarts_and_hot_loads() {
    let (dir, mut db, mut snapshot) = persisted_fixture();
    setup(&mut db, &mut snapshot);
    let split = snapshot.definitions[0].id;
    reject_practice_proposal(&mut db, &snapshot);
    assert_eq!(
        offer(&db, &snapshot, 3).proposal.action,
        SplitTeachAction::Abstain
    );
    assert_eq!(
        offer(&db, &snapshot, 2).proposal.source,
        SplitTeachProposalSource::Practice
    );
    drop(db);
    let mut db = reopen_db(&dir);
    let model = reward::candidate(&db).unwrap().unwrap().train();
    assert!(write(&mut db, |tx| reward::publish(tx, &model)));
    assert!(!write(&mut db, |tx| reward::publish(tx, &model)));
    let next = offer(&db, &snapshot, 3);
    assert_eq!(next.proposal.action, SplitTeachAction::Include);
    assert_eq!(next.proposal.source, SplitTeachProposalSource::Learned);
    assert!(next.proposal.model_version > 0);
    let generation = runtime(&db).unwrap().generation;
    while let Some(page) = personal_review::next_page(&db, generation).unwrap() {
        write(&mut db, |tx| personal_review::apply_page(tx, &page));
    }
    let selected = teach_read(&db, &read_request(&db, &snapshot, 3)).unwrap();
    assert_eq!(
        selected.rules.resolutions[&split].source,
        ResolutionSource::Personal
    );
    assert_eq!(feedback_count(&db), 1);
    assert_eq!(dispatch_status(&db, 30).unwrap().requests_started, 0);
}

#[test]
fn profile_budget_covers_full_sized_features_and_one_published_model_per_example() {
    let (mut db, mut config) = fixture();
    while config.definitions.len() < 20 {
        let mut next = definition();
        next.name = format!("Budget scope {}", config.definitions.len());
        config.definitions.push(next);
    }
    config.revision = ConfigRevision::from_bytes(b"reward capacity");
    write(&mut db, |tx| reconcile(tx, &config));
    let keys = serde_json::to_string(&config.definitions.iter().map(|d| d.id).collect::<Vec<_>>())
        .unwrap();
    db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(100) UNION ALL SELECT i+1 FROM n WHERE i<202)
      INSERT INTO accounts(id,name,kind,address) SELECT i,'budget'||i,'gmail','scope'||i||'@example.test' FROM n;
      WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<2047)
      INSERT INTO threads(id,account_id,remote_id) SELECT 2000+i,100+i/20,'example'||i FROM n;
      INSERT INTO split_thread_state(thread_id,incarnation)
        SELECT id,printf('00000000-0000-4000-8000-%012d',id) FROM threads WHERE id>=2000;").unwrap();
    let allocated = |db: &Connection| {
        db.query_row(
            "SELECT page_count*page_size FROM pragma_page_count,pragma_page_size",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let before = allocated(&db);
    db.execute("INSERT INTO split_personal_examples(thread_id,account_id,split_id,decision,features,ordinal,shown,fact)
        SELECT id,account_id,json_extract(?1,'$['||((id-2000)%20)||']'),1,zeroblob(512),id,-1,'active_incident'
        FROM threads WHERE id>=2000 ORDER BY id",[keys]).unwrap();
    let size = crate::splits::personalization::BanditModel::default()
        .encode()
        .len();
    let count = db
        .execute(
            "UPDATE split_reward_models SET active=wanted,weights=zeroblob(?1)",
            [i64::try_from(size).unwrap()],
        )
        .unwrap();
    assert_eq!(count, 2048);
    let growth = allocated(&db) - before;
    eprintln!(
        "split_reward_profile_capacity scopes={count} features=512 model_bytes={size} sqlite_page_growth_bytes={growth}"
    );
    assert!(
        growth <= 4 * 1024 * 1024,
        "reward profile grew {growth} bytes"
    );
}

#[test]
fn selected_undo_and_forget_withdraw_trained_and_inflight_candidates() {
    let (mut db, mut snapshot) = fixture();
    setup(&mut db, &mut snapshot);
    let req = offer(&db, &snapshot, 1);
    let read = teach_read(&db, &read_request(&db, &snapshot, 1)).unwrap();
    let base = choice(&read, req.split_id);
    let admission = prepare_feedback(&db, &req).unwrap();
    let saved = write(&mut db, |tx| {
        rules::teach_feedback(tx, &req, &admission, 20)
    });
    let old = reward::candidate(&db).unwrap().unwrap().train();
    let undo = undo_choice(&base, &saved);
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 21));
    assert!(!write(&mut db, |tx| reward::publish(tx, &old)));
    assert_eq!(feedback_count(&db), 0);
    let req = offer(&db, &snapshot, 1);
    let admission = prepare_feedback(&db, &req).unwrap();
    write(&mut db, |tx| {
        rules::teach_feedback(tx, &req, &admission, 22)
    });
    let old = reward::candidate(&db).unwrap().unwrap().train();
    assert!(write(&mut db, |tx| reward::publish(tx, &old)));
    let before = teach_read(&db, &read_request(&db, &snapshot, 1)).unwrap();
    let forget = SplitTeachApplyRequest {
        forget_example: true,
        ..choice(&before, req.split_id)
    };
    let forgotten = write(&mut db, |tx| rules::teach_apply(tx, &forget, 23));
    assert_eq!(feedback_count(&db), 0);
    assert_eq!(
        offer(&db, &snapshot, 3).proposal.source,
        SplitTeachProposalSource::Practice
    );
    write(&mut db, |tx| {
        rules::teach_undo(tx, &undo_choice(&forget, &forgotten), 24)
    });
    assert_eq!(feedback_count(&db), 1);
    assert!(!write(&mut db, |tx| reward::publish(tx, &old)));
    let recovered = reward::candidate(&db).unwrap().unwrap().train();
    assert!(write(&mut db, |tx| reward::publish(tx, &recovered)));
    assert_eq!(
        offer(&db, &snapshot, 3).proposal.action,
        SplitTeachAction::Include
    );
}

#[test]
fn stale_reader_admission_is_refused_and_ordinary_corrections_are_unsigned() {
    let (mut db, mut snapshot) = fixture();
    setup(&mut db, &mut snapshot);
    let req = offer(&db, &snapshot, 1);
    let admitted = prepare_feedback(&db, &req).unwrap();
    write(&mut db, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    let tx = db.transaction().unwrap();
    assert!(matches!(
        rules::teach_feedback(&tx, &req, &admitted, 20),
        Err(SplitStoreError::Conflict)
    ));
    tx.commit().unwrap();
    assert_eq!(feedback_count(&db), 0);
    let before = teach_read(&db, &read_request(&db, &snapshot, 1)).unwrap();
    let direct = choice(&before, req.split_id);
    write(&mut db, |tx| rules::teach_apply(tx, &direct, 21));
    let manual = teach_read(&db, &read_request(&db, &snapshot, 1)).unwrap();
    assert!(!manual.proposals.contains_key(&req.split_id));
    assert_eq!(feedback_count(&db), 0);
    assert!(reward::candidate(&db).unwrap().is_none());
}

#[test]
fn reward_point_suspends_the_job_its_vote_resolves() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    let req = offer(&db, &config, 1);
    let admission = prepare_feedback(&db, &req).unwrap();
    write(&mut db, |tx| rules::teach_feedback(tx, &req, &admission, 9));
    let trained = reward::candidate(&db).unwrap().unwrap().train();
    assert!(write(&mut db, |tx| reward::publish(tx, &trained)));
    let thread = thread_ref(&db, 3).unwrap().unwrap();
    let input = super::super::personal::bounded_input(&db, &thread)
        .unwrap()
        .unwrap();
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    write(&mut db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    let refreshed = super::super::personal::bounded_input(&db, &thread)
        .unwrap()
        .unwrap();
    assert!(write(&mut db, |tx| prepare(tx, &refreshed)));
    let suspended = |db: &Connection| {
        db.query_row(
            "SELECT suspended FROM split_jobs WHERE thread_id=3",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    };
    assert!(!suspended(&db), "thread 3 waits for a hosted answer");
    let point = reward::pending_point(&db).unwrap().unwrap();
    assert!(write(&mut db, |tx| reward::apply_point(tx, &point)));
    assert_eq!(
        teach_read(&db, &read_request(&db, &config, 3))
            .unwrap()
            .rules
            .resolutions[&req.split_id]
            .source,
        ResolutionSource::Personal
    );
    assert!(suspended(&db), "the reward vote resolved thread 3 locally");
}

/// Rejects the proposal shown for one conversation: the opposite becomes a feedback lesson.
fn reject(db: &mut Connection, config: &SplitSnapshot, id: i64) {
    let request = offer(db, config, id);
    let admission = prepare_feedback(db, &request).unwrap();
    write(db, |tx| rules::teach_feedback(tx, &request, &admission, 9));
}

pub(super) fn train(db: &mut Connection) {
    let trained = reward::candidate(db).unwrap().unwrap().train();
    assert!(write(db, |tx| reward::publish(tx, &trained)));
}

fn review(db: &mut Connection) {
    use super::super::personal_review::{apply_page, next_page};
    let generation = runtime(db).unwrap().generation;
    while let Some(page) = next_page(db, generation).unwrap() {
        write(db, |tx| apply_page(tx, &page));
    }
}

/// The local source of conversation 3 and whether its job is in the queue.
fn third(db: &Connection, config: &SplitSnapshot) -> (ResolutionSource, bool) {
    let split = config.definitions[0].id;
    let source = view::resolve_thread(db, 3, &[]).unwrap()[&split].source;
    let queued = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM split_jobs WHERE thread_id=3 AND suspended=0)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    (source, queued)
}

/// Conversation 3 is filed by the vote of a trained model.
fn voted() -> (Connection, SplitSnapshot) {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    reject(&mut db, &config, 1);
    train(&mut db);
    review(&mut db);
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
    (db, config)
}

#[test]
fn a_new_model_without_a_vote_gives_the_conversation_back_to_the_hosted_model() {
    let (mut db, config) = voted();
    reject(&mut db, &config, 4);
    review(&mut db);
    assert_eq!(
        third(&db, &config),
        (ResolutionSource::None, false),
        "the conversation waits while the new model trains"
    );
    train(&mut db);
    review(&mut db);
    assert_eq!(third(&db, &config), (ResolutionSource::None, true));
}

#[test]
fn a_recheck_that_withdraws_a_vote_gives_the_conversation_back_to_the_hosted_model() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    reject(&mut db, &config, 1);
    train(&mut db);
    write(&mut db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    review(&mut db);
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
    // The recheck of conversation 3 still waits when the next model is ready.
    reject(&mut db, &config, 4);
    train(&mut db);
    let point = reward::pending_point(&db).unwrap().unwrap();
    assert!(write(&mut db, |tx| reward::apply_point(tx, &point)));
    assert_eq!(third(&db, &config), (ResolutionSource::None, true));
}

#[test]
fn a_withdrawn_lesson_does_not_wait_for_a_model_that_trains() {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    reject(&mut db, &config, 4);
    let read = teach_read(&db, &read_request(&db, &config, 1)).unwrap();
    let lesson = SplitTeachApplyRequest {
        learn_similar: true,
        ..choice(&read, config.definitions[0].id)
    };
    let saved = write(&mut db, |tx| rules::teach_apply(tx, &lesson, 9));
    review(&mut db);
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
    let undo = undo_choice(&lesson, &saved);
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 10));
    review(&mut db);
    assert!(reward::candidate(&db).unwrap().is_some(), "a model trains");
    assert_eq!(third(&db, &config), (ResolutionSource::None, true));
}

/// Conversation 3 keeps the vote of the first split and has the second question open.
fn voted_with_a_second_split() -> (Connection, SplitSnapshot) {
    let (mut db, mut config) = voted();
    ask_a_second_question(&mut db, &mut config);
    (db, config)
}

/// Adds a second split. The first one still has the vote for conversation 3.
fn ask_a_second_question(db: &mut Connection, config: &mut SplitSnapshot) {
    let mut second = definition();
    second.name = "Outages".into();
    second.question = "Active customer outages".into();
    config.definitions.push(second);
    config.revision = ConfigRevision::from_bytes(b"second question");
    write(db, |tx| reconcile(tx, config));
    assert_eq!(third(db, config), (ResolutionSource::Personal, true));
}

#[test]
fn a_recheck_without_a_recorded_vote_never_clears_a_suspension() {
    let (mut db, config) = voted_with_a_second_split();
    // Changed mail clears the vote and asks for a recheck.
    write(&mut db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    db.execute("UPDATE split_jobs SET suspended=1 WHERE thread_id=3", [])
        .unwrap();
    let point = reward::pending_point(&db).unwrap().unwrap();
    assert!(write(&mut db, |tx| reward::apply_point(tx, &point)));
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
}

#[test]
fn a_vote_waits_only_for_the_model_that_gave_it() {
    let (mut db, mut config) = voted_with_a_second_split();
    // The second split has no question left for conversation 3.
    let read = teach_read(&db, &read_request(&db, &config, 3)).unwrap();
    let by_hand = choice(&read, config.definitions[1].id);
    write(&mut db, |tx| rules::teach_apply(tx, &by_hand, 9));
    // The next model of the first split cannot read its lessons, so it never votes.
    reject(&mut db, &config, 4);
    db.execute("UPDATE split_personal_examples SET features=X'FF'", [])
        .unwrap();
    train(&mut db);
    // The models of the second split and of the other account train.
    reject(&mut db, &config, 2);
    config.definitions.reverse();
    reject(&mut db, &config, 1);
    config.definitions.reverse();
    review(&mut db);
    assert_eq!(third(&db, &config), (ResolutionSource::None, true));
}

/// The local source of conversation 2 of account 2 and whether its job is in the queue.
fn second_account(db: &Connection, config: &SplitSnapshot) -> (ResolutionSource, bool) {
    let split = config.definitions[0].id;
    let source = view::resolve_thread(db, 2, &[]).unwrap()[&split].source;
    let queued = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM split_jobs WHERE thread_id=2 AND suspended=0)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    (source, queued)
}

#[test]
fn a_vote_that_waits_holds_only_its_own_conversation() {
    use super::super::personal_review::settle_jobs;
    let (mut db, config) = voted();
    reject(&mut db, &config, 4);
    review(&mut db);
    let waits: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM split_memberships m JOIN split_reward_models r
            ON r.account_id=1 AND r.split_id=m.split_id
            WHERE m.thread_id=3 AND m.reward_version IS NOT NULL AND r.wanted<>r.active)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(waits, "conversation 3 keeps the vote of a model that waits");
    // In account 2 a lesson of conversation 5 files conversation 2.
    seed(&db, 2, 5);
    db.execute(
        "UPDATE messages SET subject='Database service outage',body_text=
        'Production checkout is unavailable. Customers cannot place orders. Page the engineer now.'
        WHERE thread_id=5",
        [],
    )
    .unwrap();
    crate::store::mark_split_fixture_bodies(&db).unwrap();
    write(&mut db, |tx| mark_dirty(tx, &[5], DirtyReason::Semantic));
    let read = teach_read(&db, &read_request(&db, &config, 5)).unwrap();
    let lesson = SplitTeachApplyRequest {
        learn_similar: true,
        ..choice(&read, config.definitions[0].id)
    };
    let saved = write(&mut db, |tx| rules::teach_apply(tx, &lesson, 9));
    review(&mut db);
    assert_eq!(
        second_account(&db, &config),
        (ResolutionSource::Personal, false)
    );
    // Account 2 keeps no lesson, so no review comes and the check looks at conversation 2.
    let undo = undo_choice(&lesson, &saved);
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 10));
    write(&mut db, settle_jobs);
    assert_eq!(second_account(&db, &config), (ResolutionSource::None, true));
    assert_eq!(third(&db, &config), (ResolutionSource::None, false));
}

/// The model whose vote is recorded for conversation 3.
fn recorded_vote(db: &Connection) -> Option<i64> {
    db.query_row(
        "SELECT reward_version FROM split_memberships WHERE thread_id=3",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// Teaches one split with a fifth conversation that has the text of the other ones.
fn teach_with_a_fifth(db: &mut Connection, config: &SplitSnapshot, split: SplitId) {
    seed(db, 1, 5);
    db.execute(
        "UPDATE messages SET subject='Database service outage',body_text=
        'Production checkout is unavailable. Customers cannot place orders. Page the engineer now.'
        WHERE thread_id=5",
        [],
    )
    .unwrap();
    crate::store::mark_split_fixture_bodies(db).unwrap();
    write(db, |tx| mark_dirty(tx, &[5], DirtyReason::Semantic));
    let read = teach_read(db, &read_request(db, config, 5)).unwrap();
    let lesson = SplitTeachApplyRequest {
        learn_similar: true,
        ..choice(&read, split)
    };
    write(db, |tx| rules::teach_apply(tx, &lesson, 9));
}

/// Conversation 3 is filed by the vote of a trained model. A lesson of a fifth conversation with
/// the same text files it too. Also returns the prepared input of conversation 3.
pub(super) fn voted_with_a_lesson() -> (Connection, SplitSnapshot, PreparedInput) {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    reject(&mut db, &config, 1);
    train(&mut db);
    teach_with_a_fifth(&mut db, &config, config.definitions[0].id);
    let thread = thread_ref(&db, 3).unwrap().unwrap();
    let input = super::super::personal::bounded_input(&db, &thread)
        .unwrap()
        .unwrap();
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    review(&mut db);
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
    assert_eq!(
        recorded_vote(&db),
        Some(1),
        "a vote takes the record of a lesson that agrees"
    );
    (db, config, input)
}

#[test]
fn a_lesson_files_a_conversation_that_lost_its_vote_before_its_question_is_sent() {
    let (mut db, config, input) = voted_with_a_lesson();
    // The next model gives no vote. The review that would read conversation 3 again still waits.
    reject(&mut db, &config, 4);
    train(&mut db);
    let point = reward::pending_point(&db).unwrap().unwrap();
    assert!(write(&mut db, |tx| reward::apply_point(tx, &point)));
    assert_eq!(third(&db, &config), (ResolutionSource::None, true));
    let revision = runtime(&db).unwrap().view_revision.0;
    // Every request starts with a preparation, here of mail that did not change.
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
    assert_eq!(runtime(&db).unwrap().view_revision.0, revision + 1);
    // With the same lessons a further preparation changes nothing.
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
    assert_eq!(runtime(&db).unwrap().view_revision.0, revision + 1);
}

#[test]
fn a_preparation_of_unchanged_mail_keeps_a_vote_that_a_lesson_would_replace() {
    let (mut db, config, input) = voted_with_a_lesson();
    let revision = runtime(&db).unwrap().view_revision.0;
    assert!(write(&mut db, |tx| prepare(tx, &input)));
    assert_eq!(third(&db, &config), (ResolutionSource::Personal, false));
    assert_eq!(recorded_vote(&db), Some(1));
    assert_eq!(runtime(&db).unwrap().view_revision.0, revision);
}
