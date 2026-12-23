//! The columns that hold JSON: a body's links and the Reply-To addresses.

use super::*;

#[test]
fn a_body_stores_its_links_as_json_and_none_as_null() {
    let mut store = store();
    store
        .apply(
            &upserts(vec![
                envelope("m1", "t1", DAY_MS),
                envelope("m2", "t1", DAY_MS),
            ]),
            NOW,
        )
        .unwrap();
    let with_links = Body {
        text: "see[1]".into(),
        links: vec!["https://a.example/\"q\"".into()],
        ..Body::default()
    };
    let without = Body {
        text: "plain".into(),
        ..Body::default()
    };
    store
        .apply(
            &Batch {
                bodies: vec![("m1".into(), with_links), ("m2".into(), without)],
                ..Batch::new(1)
            },
            NOW,
        )
        .unwrap();
    let links = |remote: &str| -> Option<String> {
        store
            .conn()
            .query_row(
                "SELECT links FROM messages WHERE remote_id = ?1",
                params![remote],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        links("m1").as_deref(),
        Some(r#"["https://a.example/\"q\""]"#)
    );
    assert_eq!(links("m2"), None);
}

#[test]
fn reply_to_is_stored_as_json_and_replaced_by_the_next_upsert() {
    let mut store = store();
    let reply_to = |address: &str| crate::provider::Mailbox {
        name: None,
        address: address.into(),
    };
    let first = Envelope {
        reply_to: vec![reply_to("list@example.com")],
        ..envelope("m1", "t1", DAY_MS)
    };
    store.apply(&upserts(vec![first]), NOW).unwrap();
    let stored = |store: &Store| -> String {
        store
            .conn()
            .query_row("SELECT reply_to_json FROM messages", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(
        stored(&store),
        r#"[{"name":null,"address":"list@example.com"}]"#
    );
    store
        .apply(&upserts(vec![envelope("m1", "t1", DAY_MS)]), NOW)
        .unwrap();
    assert_eq!(stored(&store), "[]", "no Reply-To any more");
}
