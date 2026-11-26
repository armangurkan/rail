use rusqlite::{Connection, TransactionBehavior};

use super::StoreError;

const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("migrations/0001_init.sql")),
    (2, include_str!("migrations/0002_sync.sql")),
    (3, include_str!("migrations/0003_backfill_token.sql")),
    (4, include_str!("migrations/0004_view.sql")),
    (5, include_str!("migrations/0005_search_text.sql")),
    (6, include_str!("migrations/0006_actions.sql")),
    (7, include_str!("migrations/0007_compose.sql")),
    (8, include_str!("migrations/0008_draft_source.sql")),
    (9, include_str!("migrations/0009_action_folders.sql")),
    (10, include_str!("migrations/0010_snoozes.sql")),
    (11, include_str!("migrations/0011_content_id.sql")),
    (12, include_str!("migrations/0012_vouched_domains.sql")),
    (13, include_str!("migrations/0013_splits.sql")),
    (14, include_str!("migrations/0014_split_lifecycle.sql")),
    (
        15,
        include_str!("migrations/0015_split_body_completeness.sql"),
    ),
    (
        16,
        include_str!("migrations/0016_split_unlimited_budget.sql"),
    ),
    (
        17,
        include_str!("migrations/0017_split_provider_recovery.sql"),
    ),
    (
        18,
        include_str!("migrations/0018_split_personal_lessons.sql"),
    ),
    (19, include_str!("migrations/0019_split_mail_evidence.sql")),
    (20, include_str!("migrations/0020_split_reward_policy.sql")),
    (
        21,
        include_str!("migrations/0021_split_bulk_teach_undo.sql"),
    ),
];

pub const LATEST_VERSION: i64 = 21;

/// Apply every migration newer than the database's `user_version`, each in its own transaction.
pub fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    migrate_up_to(conn, LATEST_VERSION)
}

/// `migrate`, stopping after version `target`. Each migration and its `user_version` bump
/// commit together, so a reader sees one version or the next, never a half-applied one.
pub(crate) fn migrate_up_to(conn: &mut Connection, target: i64) -> Result<(), StoreError> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if current > LATEST_VERSION {
        return Err(StoreError::TooNew {
            found: current,
            supported: LATEST_VERSION,
        });
    }
    for (version, sql) in MIGRATIONS {
        if *version > target {
            break;
        }
        // Take the write lock before reading `user_version`, so a concurrent opener
        // waits here and then sees the version we committed instead of re-applying.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if current > LATEST_VERSION {
            return Err(StoreError::TooNew {
                found: current,
                supported: LATEST_VERSION,
            });
        }
        if *version <= current {
            continue;
        }
        tracing::info!(version, "applying store migration");
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(())
}
