//! The id of a message deleted since migration 18 is given to no other message:
//! `rail calendar rsvp m<id>` can be typed from an earlier listing, and a message stored since
//! must not answer to it.

use rusqlite::OptionalExtension;

use super::Store;
use super::migrations::LATEST_VERSION;
use crate::provider::mock::envelope;
use crate::sync::batch::{Batch, Origin, Prune, Sweep};

const DAY_MS: i64 = 86_400_000;
const NOW: i64 = 200 * 86_400;

/// Accounts 1 and 2, and one message of account 2, which stays.
fn store_with_mail() -> Store {
    let mut store = Store::open_in_memory().unwrap();
    store
        .conn()
        .execute_batch(
            "INSERT INTO accounts (name, kind, address) VALUES ('work', 'gmail', 'w@example.com');
             INSERT INTO accounts (name, kind, address) VALUES ('home', 'm365', 'h@example.com');",
        )
        .unwrap();
    deliver(&mut store, 2, Origin::Sync, &["stays"]);
    store
}

/// Store the messages `remotes` of `account`, in that order, as `origin` found them.
fn deliver(store: &mut Store, account: i64, origin: Origin, remotes: &[&str]) {
    let upserts = (remotes.iter())
        .map(|remote| envelope(remote, &format!("thread of {remote}"), DAY_MS))
        .collect();
    let batch = Batch {
        upserts,
        origin,
        ..Batch::new(account)
    };
    store.apply(&batch, NOW).unwrap();
}

/// The provider no longer has account 1's messages `remotes`.
fn delete(store: &mut Store, remotes: &[&str]) {
    let batch = Batch {
        deletes: remotes.iter().map(|remote| (*remote).into()).collect(),
        ..Batch::new(1)
    };
    store.apply(&batch, NOW).unwrap();
}

/// The id of message `remote`, or `None` when the store does not hold it.
fn id_of(store: &Store, remote: &str) -> Option<i64> {
    let query = "SELECT id FROM messages WHERE remote_id = ?1";
    let id = store.conn().query_row(query, [remote], |r| r.get(0));
    id.optional().unwrap()
}

/// Each way sync removes a message: deleted at the provider, not seen again by a full
/// backfill, and pruned as an old search hit.
#[test]
fn a_message_sync_removed_takes_its_id_with_it() {
    let sweep = Sweep {
        started_at: NOW + 1,
        window_start_ms: None,
    };
    let prune = Prune {
        window_start_ms: Some(100 * DAY_MS),
        search_before: NOW + 1,
    };
    let deleted = Batch {
        deletes: vec!["gone".into()],
        ..Batch::new(1)
    };
    let swept = Batch {
        sweep: Some(sweep),
        ..Batch::new(1)
    };
    let pruned = Batch {
        prune: Some(prune),
        ..Batch::new(1)
    };
    let ways = [
        ("deleted", Origin::Sync, deleted),
        ("swept", Origin::Sync, swept),
        ("pruned", Origin::Search, pruned),
    ];
    for (way, origin, removal) in ways {
        let mut store = store_with_mail();
        deliver(&mut store, 1, origin, &["gone"]);
        let gone = id_of(&store, "gone").unwrap();

        store.apply(&removal, NOW).unwrap();
        let left = id_of(&store, "gone");
        deliver(&mut store, 2, Origin::Sync, &["later"]);

        let later = id_of(&store, "later");
        assert_eq!((left, later), (None, Some(gone + 1)), "{way}");
    }
}

/// An account's messages leave with it, by the cascade of its row.
#[test]
fn a_message_that_went_with_its_account_takes_its_id_with_it() {
    let mut store = store_with_mail();
    deliver(&mut store, 1, Origin::Sync, &["gone"]);
    let gone = id_of(&store, "gone").unwrap();

    let account = "DELETE FROM accounts WHERE id = 1";
    store.conn().execute(account, []).unwrap();
    let left = id_of(&store, "gone");
    deliver(&mut store, 2, Origin::Sync, &["later"]);

    let later = id_of(&store, "later");
    assert_eq!((left, later), (None, Some(gone + 1)));
}

/// Of several messages that leave together the highest id counts, whichever goes first.
#[test]
fn the_highest_of_several_ids_that_left_counts() {
    for order in [["older", "newest"], ["newest", "older"]] {
        let mut store = store_with_mail();
        deliver(&mut store, 1, Origin::Sync, &["older", "newest"]);
        let newest = id_of(&store, "newest").unwrap();

        delete(&mut store, &order);
        deliver(&mut store, 1, Origin::Sync, &["later"]);

        assert_eq!(id_of(&store, "later"), Some(newest + 1), "{order:?}");
    }
}

/// A message read again is updated in place: it keeps its id and takes no new one.
#[test]
fn a_message_stored_again_keeps_its_id_and_takes_no_other() {
    let mut store = store_with_mail();
    deliver(&mut store, 1, Origin::Sync, &["first", "second"]);
    let [first, second] = ["first", "second"].map(|remote| id_of(&store, remote).unwrap());

    deliver(&mut store, 1, Origin::Sync, &["first", "third"]);

    let ids = ["first", "second", "third"].map(|remote| id_of(&store, remote));
    assert_eq!(ids, [Some(first), Some(second), Some(second + 1)]);
}

/// Migration 18 on a store that holds mail (split storage absent): every message keeps its
/// id, and the id of one that leaves afterwards is not given out again.
#[test]
fn migration_eighteen_keeps_every_messages_id_and_gives_none_out_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rail.db");
    let old = Store::open_at_version(&path, 17).unwrap();
    old.conn()
        .execute_batch(
            "INSERT INTO accounts (name, kind, address) VALUES ('work', 'gmail', 'w@example.com');
             INSERT INTO threads (account_id, remote_id) VALUES (1, 't');
             INSERT INTO messages (id, account_id, thread_id, remote_id)
               VALUES (3, 1, 1, 'kept'), (9, 1, 1, 'gone');",
        )
        .unwrap();
    drop(old);

    let mut store = Store::open(&path).unwrap();

    assert_eq!(store.schema_version().unwrap(), LATEST_VERSION);
    let ids = ["kept", "gone"].map(|remote| id_of(&store, remote));
    assert_eq!(ids, [Some(3), Some(9)]);
    delete(&mut store, &["gone"]);
    deliver(&mut store, 1, Origin::Sync, &["later"]);
    assert_eq!(id_of(&store, "later"), Some(10));
}
