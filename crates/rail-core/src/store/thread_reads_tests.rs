//! An action names its conversations by id. A search by the account would walk every
//! conversation of the mailbox at each archive, label or snooze.

use rusqlite::params_from_iter;

use super::sync_write::folder_snapshot;
use super::{Store, apply_local, outbox, snoozes, targets};

#[test]
fn an_action_finds_its_conversations_by_their_ids() {
    let store = Store::open_in_memory().unwrap();
    for (name, sql) in [
        ("held", outbox::HELD),
        ("thread remotes", outbox::THREAD_REMOTES),
        ("targets", targets::TARGETS),
        ("returned", apply_local::RETURNED),
        ("messages of", apply_local::MESSAGES_OF),
        ("returnable", snoozes::RETURNABLE),
        ("unsnoozable", snoozes::UNSNOOZABLE),
        ("queued in folders", folder_snapshot::QUEUED_IN_FOLDERS),
        ("queued by kind", folder_snapshot::QUEUED_BY_KIND),
    ] {
        let mut plan = store
            .conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let bound = vec!["[]"; plan.parameter_count()];
        let steps: Vec<String> = plan
            .query_map(params_from_iter(bound), |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let conversations: Vec<_> = steps
            .iter()
            .filter(|step| step.contains(" threads ") || step.contains(" t "))
            .collect();
        assert!(
            !conversations.is_empty()
                && conversations.iter().all(|step| step.contains("(rowid=?)")),
            "{name}: {steps:#?}"
        );
    }
}
