use super::*;
use crate::ops::splits::SplitTeachReadRequest;
use crate::splits::{PartialReason, input::canonical_input};
use crate::splits::{SplitId, SplitScope, SplitSnapshot};
use crate::store::mark_split_fixture_bodies;
use crate::store::splits::{test_support::fixture, thread_ref};

#[test]
fn unverified_body_stays_private_even_after_switching_mail_providers() {
    let (conn, _) = fixture();
    conn.execute("UPDATE accounts SET kind='gmail' WHERE id=1", [])
        .unwrap();
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let input = || canonical_input(&raw_conversation(&conn, &thread).unwrap()).unwrap();
    conn.execute(
        "UPDATE messages SET body_text='legacy attachment' WHERE id=1",
        [],
    )
    .unwrap();
    let legacy = input();
    assert!(legacy.state["messages"][0]["body_text"].is_null());
    assert_eq!(legacy.state["messages"][0]["snippet"], "snippet");
    assert!(!legacy.completeness.is_complete());
    conn.execute("UPDATE accounts SET kind='m365' WHERE id=1", [])
        .unwrap();
    assert!(input().state["messages"][0]["body_text"].is_null());

    conn.execute(
        "UPDATE messages SET body_text='verified inline text' WHERE id=1",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO split_verified_bodies(message_id) VALUES (1)",
        [],
    )
    .unwrap();
    assert_eq!(
        input().state["messages"][0]["body_text"],
        "verified inline text"
    );

    // An older Rail binary may write again after the verified fetch.
    conn.execute(
        "UPDATE messages SET body_text='another legacy attachment' WHERE id=1",
        [],
    )
    .unwrap();
    assert!(input().state["messages"][0]["body_text"].is_null());
}

#[test]
fn hosted_request_omits_cache_only_message_fields_and_attachments() {
    let (conn, snapshot) = fixture();
    let request = || {
        let thread = thread_ref(&conn, 1).unwrap().unwrap();
        let input = canonical_input(&raw_conversation(&conn, &thread).unwrap()).unwrap();
        let request =
            crate::splits::input::evaluation_request(&input, &snapshot.definitions).unwrap();
        serde_json::to_value(request).unwrap()
    };
    let original = request();
    assert_eq!(original["state"]["messages"][0]["body_text"], "body");
    conn.execute(
        "UPDATE threads SET remote_id='private-thread-id' WHERE id=1",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE messages SET bcc_json='[{\"address\":\"bcc@example.test\"}]',
         reply_to_json='[{\"address\":\"reply@example.test\"}]', body_html='<p data-secret=\"private\">body</p>',
         message_id='private-rfc-id', remote_id='private-provider-id', in_reply_to='private-parent',
         references_ids='private-reference', links='[\"https://private.example.test/\"]',
         vouched_domains='[\"private.example.test\"]' WHERE id=1",
        [],
    ).unwrap();
    conn.execute(
        "INSERT INTO attachments(message_id,remote_part_id,filename,local_path)
         VALUES (1,'private-part','private-file.txt','private-file-path')",
        [],
    )
    .unwrap();
    mark_split_fixture_bodies(&conn).unwrap();
    assert_eq!(request(), original);
    conn.execute("UPDATE messages SET body_text=NULL WHERE id=1", [])
        .unwrap();
    assert_eq!(
        request()["state"]["messages"][0]["body_text"],
        serde_json::Value::Null
    );
}

#[test]
fn split_raw_empty_fetched_body_is_complete_but_missing_body_is_partial() {
    let (conn, _) = fixture();
    conn.execute(
        "UPDATE messages SET subject='',snippet='',body_text='',body_fetched_at=1 WHERE id=1",
        [],
    )
    .unwrap();
    mark_split_fixture_bodies(&conn).unwrap();
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let raw = raw_conversation(&conn, &thread).unwrap();
    assert_eq!(raw.messages[0].body_text.as_deref(), Some(""));
    assert!(raw.messages[0].body_fetched);
    assert!(canonical_input(&raw).unwrap().completeness.is_complete());
    conn.execute("UPDATE messages SET body_text=NULL WHERE id=1", [])
        .unwrap();
    let raw = raw_conversation(&conn, &thread).unwrap();
    assert!(raw.messages[0].body_text.is_none());
    assert!(!raw.messages[0].body_fetched);
    assert!(!canonical_input(&raw).unwrap().completeness.is_complete());
    conn.execute(
        "UPDATE messages SET body_text=?1 WHERE id=1",
        [crate::sync::UNREADABLE_BODY],
    )
    .unwrap();
    mark_split_fixture_bodies(&conn).unwrap();
    let raw = raw_conversation(&conn, &thread).unwrap();
    assert!(raw.messages[0].body_text.is_none());
    assert!(!raw.messages[0].body_fetched);
}

#[test]
fn split_raw_nul_and_multibyte_prefixes_match_full_canonical_evidence() {
    let (conn, _) = fixture();
    for text in [
        "before\0after".to_owned(),
        format!("\0{}", "x".repeat(3000)),
        format!("{}\0{}", "é".repeat(255), "🚋".repeat(700)),
    ] {
        conn.execute(
            "UPDATE messages SET subject=?1,snippet=?1,body_text=?1 WHERE id=1",
            [text],
        )
        .unwrap();
        mark_split_fixture_bodies(&conn).unwrap();
        let bounded = raw_conversation(&conn, &thread_ref(&conn, 1).unwrap().unwrap()).unwrap();
        let actual = canonical_input(&bounded).unwrap();
        let expected = canonical_input(&full_snapshot(&conn, &bounded)).unwrap();
        assert_eq!(actual.state, expected.state);
        assert_eq!(actual.hash, expected.hash);
        assert_eq!(actual.completeness, expected.completeness);
    }
}

#[test]
fn split_raw_bounded_body_keeps_opposite_endings_in_compiled_state() {
    let (conn, _) = fixture();
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let mut hashes = Vec::new();
    for decision in ["Approval required", "Already approved"] {
        let text = format!(
            "Request\0{}\n{decision}\n> Previous discussion.\n> Status pending.",
            "🚋".repeat(12_000)
        );
        conn.execute(
            "UPDATE messages SET body_text=?1,body_fetched_at=1 WHERE id=1",
            [&text],
        )
        .unwrap();
        mark_split_fixture_bodies(&conn).unwrap();
        let raw = raw_conversation(&conn, &thread).unwrap();
        let projected = raw.messages[0].body_text.as_deref().unwrap();
        assert!(projected.starts_with("Request\0"));
        assert!(projected.contains(decision));
        assert!(projected.len() < 5 * 1024);
        let compiled = canonical_input(&raw).unwrap();
        let expected = canonical_input(&full_snapshot(&conn, &raw)).unwrap();
        assert_eq!(compiled.state, expected.state);
        assert_eq!(compiled.hash, expected.hash);
        assert!(!compiled.completeness.is_complete());
        assert!(
            compiled.state["messages"][0]["body_text"]
                .as_str()
                .unwrap()
                .contains(decision)
        );
        hashes.push(compiled.hash);
    }
    assert_ne!(hashes[0], hashes[1]);
}

#[test]
fn split_raw_body_windows_preserve_contiguous_bytes_and_provider_marker() {
    let (conn, _) = fixture();
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let read_cap = 2 * (MAX_BODY_BYTES + 4) + TRUNCATED_MARKER.len();
    for length in [MAX_BODY_BYTES, read_cap, read_cap + 1, read_cap * 5] {
        let text = format!(
            "{}\0{TRUNCATED_MARKER}",
            "x".repeat(length - 1 - TRUNCATED_MARKER.len())
        );
        conn.execute(
            "UPDATE messages SET body_text=?1,body_fetched_at=1 WHERE id=1",
            [&text],
        )
        .unwrap();
        mark_split_fixture_bodies(&conn).unwrap();
        let raw = raw_conversation(&conn, &thread).unwrap();
        let projected = raw.messages[0].body_text.as_deref().unwrap();
        assert_eq!(projected.len(), length.min(read_cap));
        if length <= read_cap {
            assert_eq!(projected, text);
        }
        assert!(projected.ends_with(&format!("\0{TRUNCATED_MARKER}")));
        let compiled = canonical_input(&raw).unwrap();
        let expected = canonical_input(&full_snapshot(&conn, &raw)).unwrap();
        assert_eq!(compiled.state, expected.state);
        assert_eq!(compiled.hash, expected.hash);
        assert!(!compiled.completeness.is_complete());
    }
}

#[test]
fn split_raw_body_windows_reject_invalid_utf8_in_retained_bytes() {
    let (conn, _) = fixture();
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    for length in [12, 10_000] {
        let mut bytes = vec![b'a'; length];
        bytes[length - 1] = 0xe2;
        conn.execute(
            "UPDATE messages SET body_text=CAST(?1 AS TEXT),body_fetched_at=1 WHERE id=1",
            [bytes],
        )
        .unwrap();
        mark_split_fixture_bodies(&conn).unwrap();
        assert!(raw_conversation(&conn, &thread).is_err());
    }
}

#[test]
fn split_raw_anchor_normalizes_unicode_owner_before_excluding_self() {
    let (conn, _) = fixture();
    conn.execute(
        "UPDATE accounts SET address='reader@bücher.test' WHERE id=1",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE messages SET from_json=?1 WHERE id=1",
        [r#"[{"address":"reader@xn--bcher-kva.test"}]"#],
    )
    .unwrap();
    add_message(&conn, 100, 1700000001, 1700000001000, "other@example.test");
    let raw = raw_conversation(&conn, &thread_ref(&conn, 1).unwrap().unwrap()).unwrap();
    assert_eq!(raw.anchor.as_ref().unwrap().address, "other@example.test");
    let canonical = canonical_input(&raw).unwrap();
    assert_eq!(canonical.state["messages"][0]["direction"], "sent");
}

#[test]
fn local_split_anchors_support_broad_overrides_before_semantic_preparation() {
    use crate::splits::{ConfigRevision, ResolutionSource, SplitScope};
    use crate::store::splits::{
        DirtyReason, mark_dirty, reconcile, route, rules_list,
        test_support::{request, seed, write},
    };

    let (mut conn, mut snapshot) = fixture();
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    assert!(rules_list(&conn, &thread).unwrap().routing_sender.is_none());
    snapshot.revision = ConfigRevision::from_bytes(b"local rules");
    for split in &mut snapshot.definitions {
        split.question.clear();
        split.filter = "subject:billing".into();
    }
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    let anchor = rules_list(&conn, &thread).unwrap().routing_sender.unwrap();
    assert_eq!(anchor.address, "sender@example.test");
    let destination = snapshot.definitions[1].id;
    for (scope, source) in [
        (SplitScope::Domain, ResolutionSource::Domain),
        (SplitScope::Sender, ResolutionSource::Sender),
    ] {
        let mut change = request(&conn, &snapshot, &[1]);
        change.scope = scope;
        write(&mut conn, |tx| route(tx, &change, 1));
        let rules = rules_list(&conn, &thread).unwrap();
        assert_eq!(rules.resolutions[&destination].source, source);
    }
    seed(&conn, 1, 3);
    write(&mut conn, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    let arrival = rules_list(&conn, &thread_ref(&conn, 3).unwrap().unwrap()).unwrap();
    assert_eq!(
        arrival.resolutions[&destination].source,
        ResolutionSource::Sender
    );
    add_message(&conn, 100, 1, 1000, "older@backfill.test");
    write(&mut conn, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    assert_eq!(
        rules_list(&conn, &thread).unwrap().routing_sender,
        Some(anchor)
    );
    assert_eq!(prepared_revision(&conn, 1), 0);
}

fn prepared_revision(conn: &Connection, thread_id: i64) -> i64 {
    conn.query_row(
        "SELECT prepared_revision FROM split_thread_state WHERE thread_id=?1",
        [thread_id],
        |r| r.get(0),
    )
    .unwrap()
}

pub(super) fn add_message(conn: &Connection, id: i64, date: i64, internal: i64, sender: &str) {
    let addresses = serde_json::to_string(&vec![serde_json::json!({"address":sender})]).unwrap();
    let recipients: Vec<_> = (0..24)
        .map(|n| serde_json::json!({"address":format!("person{n}@example.test")}))
        .collect();
    conn.execute(
        "INSERT INTO messages(id,account_id,thread_id,remote_id,from_json,to_json,cc_json,
        subject,date,internal_date,snippet,body_text,body_fetched_at)
        VALUES(?1,1,1,CAST(?1 AS TEXT),?2,?3,'[]',?4,?5,?6,?4,?7,1)",
        params![
            id,
            addresses,
            serde_json::to_string(&recipients).unwrap(),
            "é".repeat(600),
            date,
            internal,
            "🚋".repeat(1100)
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO split_verified_bodies(message_id) VALUES (?1)",
        [id],
    )
    .unwrap();
}

fn full_snapshot(conn: &Connection, bounded: &RawConversation) -> RawConversation {
    let mut full = bounded.clone();
    full.messages=conn.prepare(&format!("SELECT id,remote_id,from_json,to_json,cc_json,subject,date,internal_date,
        snippet,body_text,body_fetched_at IS NOT NULL,NULL,{SENT_BY_ACCOUNT} FROM messages WHERE thread_id=1 AND account_id=1 AND is_draft=0"))
        .unwrap().query_map([],raw_message).unwrap().collect::<Result<_,_>>().unwrap();
    full
}

#[test]
fn split_raw_bounded_selection_matches_full_canonical_snapshot() {
    let (conn, _) = fixture();
    for index in 0..36 {
        let date = if index % 3 == 0 { i64::MAX } else { 0 };
        let millis = if index % 11 == 0 {
            i64::MIN
        } else {
            (index - 50) * 1000 - 1
        };
        add_message(&conn, 100 + index, date, millis, "sender@example.test");
    }
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let bounded = raw_conversation(&conn, &thread).unwrap();
    assert!(bounded.messages.len() <= 26);
    let full = full_snapshot(&conn, &bounded);
    assert!(full.messages.len() > 26);
    let expected = canonical_input(&full).unwrap();
    let actual = canonical_input(&bounded).unwrap();
    assert_eq!(actual.hash, expected.hash);
    assert_eq!(actual.state, expected.state);
    assert_eq!(actual.completeness, expected.completeness);
    let reasons = actual.state["completeness"]["reasons"].as_array().unwrap();
    assert!(reasons.contains(&serde_json::to_value(PartialReason::HeadersTruncated).unwrap()));
    assert!(reasons.contains(&serde_json::to_value(PartialReason::OlderMessagesOmitted).unwrap()));
}

#[test]
fn split_raw_negative_milliseconds_and_invalid_dates_preserve_order_and_anchor() {
    let (conn, _) = fixture();
    add_message(&conn, 100, i64::MAX, -1, "earliest@example.test");
    add_message(&conn, 101, 0, 0, "later@example.test");
    add_message(&conn, 102, i64::MIN, i64::MIN, "invalid@example.test");
    let bounded = raw_conversation(&conn, &thread_ref(&conn, 1).unwrap().unwrap()).unwrap();
    assert_eq!(
        bounded.anchor.as_ref().unwrap().address,
        "earliest@example.test"
    );
    let actual = canonical_input(&bounded).unwrap();
    let expected = canonical_input(&full_snapshot(&conn, &bounded)).unwrap();
    assert_eq!(actual.hash, expected.hash);
    assert_eq!(actual.state, expected.state);
    assert_eq!(
        actual.state["messages"][0]["sent_at"],
        "1969-12-31T23:59:59Z"
    );
    assert_eq!(
        actual.state["messages"][1]["sent_at"],
        "1970-01-01T00:00:00Z"
    );
}

#[test]
fn a_message_in_sent_from_an_alias_is_built_as_the_accounts_own() {
    let (conn, _) = fixture();
    add_message(
        &conn,
        200,
        1_700_000_100,
        1_700_000_100_000,
        "alias@example.test",
    );
    conn.execute(
        "INSERT INTO folders(id,account_id,remote_id,name,kind) VALUES (10,1,'SENT','Sent','sent')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message_folders(message_id,folder_id) VALUES (200,10)",
        [],
    )
    .unwrap();
    let raw = raw_conversation(&conn, &thread_ref(&conn, 1).unwrap().unwrap()).unwrap();
    let own: Vec<_> = raw
        .messages
        .iter()
        .map(|message| (message.local_id, message.sent_by_account))
        .collect();
    assert_eq!(
        own,
        [(1, false), (200, true)],
        "the reply filed in Sent is the account's own even though its From is an alias"
    );
    let state = canonical_input(&raw).unwrap().state;
    assert_eq!(state["messages"][0]["direction"], "received");
    assert_eq!(state["messages"][1]["direction"], "sent");
    assert_eq!(state["messages"][1]["from"], "alias@example.test");
}

#[test]
fn an_alias_reply_in_sent_is_never_the_routing_anchor() {
    let (conn, _) = fixture();
    // The user opened the thread from an alias; message 1 from sender@example.test came after.
    add_message(
        &conn,
        300,
        1_600_000_000,
        1_600_000_000_000,
        "alias@reader-alias.test",
    );
    conn.execute(
        "INSERT INTO folders(id,account_id,remote_id,name,kind) VALUES (10,1,'SENT','Sent','sent')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message_folders(message_id,folder_id) VALUES (300,10)",
        [],
    )
    .unwrap();
    let stored: (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT anchor_sender,anchor_domain FROM split_thread_state WHERE thread_id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        stored,
        (None, None),
        "precondition: no anchor is stored yet"
    );
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let expected = Some(RoutingSender {
        address: "sender@example.test".into(),
        domain: "example.test".into(),
    });
    let found = find_anchor(&conn, &thread).unwrap();
    assert_eq!(
        found.as_ref().map(|a| (&a.address, &a.domain)),
        expected.as_ref().map(|a| (&a.address, &a.domain)),
        "the account's own alias reply in Sent is not the other party"
    );
    let snapshot = raw_conversation(&conn, &thread).unwrap().anchor;
    assert_eq!(
        snapshot.map(|a| (a.address, a.domain)),
        expected.map(|a| (a.address, a.domain))
    );
}

/// Files message `id` of account 1 in a folder of `kind`, creating that folder once.
fn file_in(conn: &Connection, id: i64, kind: &str) {
    conn.execute(
        "INSERT OR IGNORE INTO folders(account_id,remote_id,name,kind) VALUES (1,?1,?1,?1)",
        [kind],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message_folders(message_id,folder_id)
         SELECT ?1,id FROM folders WHERE account_id=1 AND remote_id=?2",
        params![id, kind],
    )
    .unwrap();
}

fn stored_anchor(conn: &Connection) -> (Option<String>, Option<String>) {
    conn.query_row(
        "SELECT anchor_sender,anchor_domain FROM split_thread_state WHERE thread_id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

#[test]
fn a_thread_with_only_the_accounts_own_mail_has_no_routing_anchor() {
    let (conn, _) = fixture();
    // Message 1 becomes the user's own note, still in the Inbox; the rest is an alias reply.
    conn.execute(
        r#"UPDATE messages SET from_json='[{"address":"owner1@example.test"}]' WHERE id=1"#,
        [],
    )
    .unwrap();
    add_message(
        &conn,
        300,
        1_600_000_000,
        1_600_000_000_000,
        "alias@reader-alias.test",
    );
    file_in(&conn, 300, "sent");
    assert_eq!(stored_anchor(&conn), (None, None), "precondition");
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let found = find_anchor(&conn, &thread).unwrap();
    assert_eq!(
        found.map(|a| (a.address, a.domain)),
        None,
        "with no other party the thread has no anchor, never the user's alias"
    );
    let snapshot = raw_conversation(&conn, &thread).unwrap().anchor;
    assert_eq!(snapshot.map(|a| (a.address, a.domain)), None);
}

#[test]
fn an_alias_message_in_drafts_is_never_the_routing_anchor() {
    let (conn, _) = fixture();
    // Filed in Drafts only (not Sent) and not flagged as a draft; message 1 comes after it.
    add_message(
        &conn,
        300,
        1_600_000_000,
        1_600_000_000_000,
        "alias@reader-alias.test",
    );
    file_in(&conn, 300, "drafts");
    assert_eq!(stored_anchor(&conn), (None, None), "precondition");
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let found = find_anchor(&conn, &thread).unwrap();
    assert_eq!(
        found.map(|a| (a.address, a.domain)),
        Some(("sender@example.test".into(), "example.test".into())),
        "a message in the account's Drafts is its own mail, as in Sent"
    );
}

/// Both definitions keep their questions and gain a subject filter, so no split resolves
/// locally by filter alone.
fn question_filter_fixture() -> (Connection, SplitSnapshot) {
    use crate::splits::ConfigRevision;
    use crate::store::splits::{reconcile, test_support::write};

    let (mut conn, mut snapshot) = fixture();
    snapshot.revision = ConfigRevision::from_bytes(b"question filters");
    for split in &mut snapshot.definitions {
        split.filter = "subject:billing".into();
    }
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    (conn, snapshot)
}

/// Thread 1 is prepared and routed into the second split by a `scope` Include rule. Thread 3
/// then arrives from the same sender about something else, and is projected but not prepared.
fn arrival_after_address_rule(scope: SplitScope) -> (SplitId, Connection, SplitSnapshot) {
    use crate::store::splits::{
        DirtyReason, mark_dirty, prepare, route,
        test_support::{prepared, request, seed, write},
    };

    let (mut conn, snapshot) = question_filter_fixture();
    let destination = snapshot.definitions[1].id;
    let input = prepared(&conn, 1);
    assert!(write(&mut conn, |tx| prepare(tx, &input)));
    let mut change = request(&conn, &snapshot, &[1]);
    change.scope = scope;
    write(&mut conn, |tx| route(tx, &change, 1));
    let ruled: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM split_rules
             WHERE split_id=?1 AND scope=?2 AND decision='include')",
            params![
                destination.to_string(),
                serde_json::to_value(scope).unwrap().as_str()
            ],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        ruled,
        "precondition: the route stored a {scope:?} Include rule"
    );
    seed(&conn, 1, 3);
    conn.execute(
        "UPDATE messages SET subject='Lunch plans' WHERE thread_id=3",
        [],
    )
    .unwrap();
    write(&mut conn, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    assert_eq!(prepared_revision(&conn, 3), 0, "precondition: not prepared");
    (destination, conn, snapshot)
}

fn membership(conn: &Connection, thread_id: i64, split: SplitId) -> (String, String) {
    conn.query_row(
        "SELECT kind,source FROM split_memberships WHERE thread_id=?1 AND split_id=?2",
        params![thread_id, split.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

#[test]
fn question_split_sender_override_files_new_mail_before_preparation() {
    let (destination, conn, snapshot) = arrival_after_address_rule(SplitScope::Sender);
    assert_eq!(
        membership(&conn, 3, destination),
        ("included".to_string(), "sender".to_string()),
        "the sender rule files new mail that the filter alone would exclude"
    );
    let taught = crate::store::splits::teach_read(
        &conn,
        &SplitTeachReadRequest {
            thread: thread_ref(&conn, 3).unwrap().unwrap(),
            expected_revision: snapshot.revision.clone(),
        },
    )
    .unwrap();
    assert_eq!(
        view::resolve_thread(&conn, 3, &[]).unwrap()[&destination].source,
        taught.rules.resolutions[&destination].source,
        "the sidebar and Teach me agree"
    );
}

#[test]
fn question_split_domain_override_files_new_mail_before_preparation() {
    let (destination, conn, snapshot) = arrival_after_address_rule(SplitScope::Domain);
    assert_eq!(
        membership(&conn, 3, destination),
        ("included".to_string(), "domain".to_string()),
        "the domain rule files new mail that the filter alone would exclude"
    );
    let taught = crate::store::splits::teach_read(
        &conn,
        &SplitTeachReadRequest {
            thread: thread_ref(&conn, 3).unwrap().unwrap(),
            expected_revision: snapshot.revision.clone(),
        },
    )
    .unwrap();
    assert_eq!(
        view::resolve_thread(&conn, 3, &[]).unwrap()[&destination].source,
        taught.rules.resolutions[&destination].source,
        "the sidebar and Teach me agree"
    );
}

#[test]
fn question_split_arrival_without_address_rules_stores_no_anchor() {
    use crate::store::splits::{
        DirtyReason, mark_dirty,
        test_support::{seed, write},
    };

    let (mut conn, _) = question_filter_fixture();
    seed(&conn, 1, 3);
    write(&mut conn, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    assert_eq!(
        anchor_of(&conn, 3),
        (None, None),
        "without a sender or domain rule, question splits pin no anchor at projection"
    );
}

#[test]
fn question_split_conversation_rule_pins_no_anchor_on_new_mail() {
    let (_, conn, _) = arrival_after_address_rule(SplitScope::Conversation);
    assert_eq!(
        anchor_of(&conn, 3),
        (None, None),
        "a conversation rule never resolves by sender, so it pins no anchor"
    );
}

#[test]
fn question_split_cleared_sender_rule_pins_no_anchor_on_new_mail() {
    use crate::store::splits::{
        DirtyReason, mark_dirty, prepare, route,
        test_support::{prepared, request, seed, write},
        undo,
    };

    let (mut conn, snapshot) = question_filter_fixture();
    let input = prepared(&conn, 1);
    assert!(write(&mut conn, |tx| prepare(tx, &input)));
    let mut change = request(&conn, &snapshot, &[1]);
    change.scope = SplitScope::Sender;
    let moved = write(&mut conn, |tx| route(tx, &change, 1));
    write(&mut conn, |tx| undo(tx, moved.undo_token, 2));
    let decisions: Vec<(String, String)> = conn
        .prepare("SELECT DISTINCT scope,decision FROM split_rules")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let cleared = vec![("sender".to_string(), "cleared".to_string())];
    assert_eq!(decisions, cleared, "precondition: undo cleared the rule");
    seed(&conn, 1, 3);
    write(&mut conn, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    assert_eq!(
        anchor_of(&conn, 3),
        (None, None),
        "a cleared sender rule no longer resolves anything, so it pins no anchor"
    );
}

#[test]
fn question_split_sender_rule_files_new_mail_during_a_rebuild() {
    use crate::splits::ConfigRevision;
    use crate::store::splits::{
        prepare, reconcile, route,
        test_support::{prepared, request, seed, write},
    };

    let (mut conn, mut snapshot) = question_filter_fixture();
    let destination = snapshot.definitions[1].id;
    let input = prepared(&conn, 1);
    assert!(write(&mut conn, |tx| prepare(tx, &input)));
    let mut change = request(&conn, &snapshot, &[1]);
    change.scope = SplitScope::Sender;
    write(&mut conn, |tx| route(tx, &change, 1));
    seed(&conn, 1, 3);
    conn.execute(
        "UPDATE messages SET subject='Lunch plans' WHERE thread_id=3",
        [],
    )
    .unwrap();
    let projected: i64 = conn
        .query_row(
            "SELECT count(*) FROM split_memberships WHERE thread_id=3",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        projected, 0,
        "precondition: only the rebuild projects thread 3"
    );
    // A new configuration revision starts a rebuild, which projects thread 3 through
    // `view::reproject_rebuilding`.
    snapshot.revision = ConfigRevision::from_bytes(b"question filters, rebuilt");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    assert_eq!(
        membership(&conn, 3, destination),
        ("included".to_string(), "sender".to_string()),
        "the rebuild files new mail by the sender rule, not by the filter alone"
    );
}

fn anchor_of(conn: &Connection, thread_id: i64) -> (Option<String>, Option<String>) {
    conn.query_row(
        "SELECT anchor_sender,anchor_domain FROM split_thread_state WHERE thread_id=?1",
        [thread_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}
