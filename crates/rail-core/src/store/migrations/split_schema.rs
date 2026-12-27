use rusqlite::{Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior};

use super::{LATEST_VERSION, StoreError};

const SCHEMA: &str = include_str!("splits/0001_initial.sql");
const TEACH_ME: &str = include_str!("splits/teach_me.sql");
const CHOICE_NOTES: &str = include_str!("splits/0002_choice_notes.sql");
const QUESTION_HINTS: &str = include_str!("splits/0003_question_hints.sql");
const ADOPT_FOUNDATION: &str = include_str!("splits/adopt_foundation.sql");
const FOUNDATION: &str = include_str!("split_schema_tests/fixtures/foundation_0001.sql");
const VERSION: i64 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::store) enum SplitLayout {
    Foundation,
    Product,
}

// A replacement cached by an older writer may have a different MIME source. `IF NOT EXISTS`
// lets the same statement put back a trigger that a rebuild of `messages` dropped.
pub(super) const INVALIDATE_BODY: &str = "
    CREATE TRIGGER IF NOT EXISTS split_invalidate_body
    BEFORE UPDATE OF body_text, body_html, body_fetched_at ON messages
    WHEN EXISTS (SELECT 1 FROM split_verified_bodies WHERE message_id=OLD.id)
    BEGIN
        DELETE FROM split_verified_bodies WHERE message_id=OLD.id;
    END;";

/// Whether product queries can use the installed schema. The storage-only
/// foundation stays dormant until the daemon explicitly activates this feature.
pub fn splits_installed(conn: &Connection) -> Result<bool, StoreError> {
    Ok(split_layout(conn)? == Some(SplitLayout::Product))
}

pub(in crate::store) fn split_layout(conn: &Connection) -> Result<Option<SplitLayout>, StoreError> {
    let kind: Option<String> = conn
        .prepare_cached(
            "SELECT type FROM main.sqlite_schema WHERE name='rail_split_schema' COLLATE NOCASE",
        )?
        .query_row([], |row| row.get(0))
        .optional()?;
    match kind.as_deref() {
        None => return Ok(None),
        Some("table") => {}
        Some(_) => {
            return Err(StoreError::DamagedSplitSchema {
                reason: "the version marker is not a table",
            });
        }
    }
    let (count, version): (i64, Option<i64>) = conn.query_row(
        "SELECT count(*), CASE WHEN typeof(min(version))='integer' THEN min(version) END
         FROM main.rail_split_schema",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    match (count, version) {
        (1, Some(VERSION)) => {
            let has_stamp = conn.prepare_cached(
                "SELECT 1 FROM pragma_table_info('rail_split_schema','main') WHERE name='product_layout'",
            )?.exists([])?;
            if !has_stamp {
                return Ok(Some(SplitLayout::Foundation));
            }
            if conn.prepare_cached(
                "SELECT 1 FROM main.rail_split_schema WHERE typeof(product_layout)='integer' AND product_layout=1",
            )?.exists([])? {
                Ok(Some(SplitLayout::Product))
            } else {
                Err(StoreError::DamagedSplitSchema { reason: "invalid product installation marker" })
            }
        }
        (1, Some(found)) if found > VERSION => Err(StoreError::SplitSchemaTooNew {
            found,
            supported: VERSION,
        }),
        (1, _) => Err(StoreError::DamagedSplitSchema {
            reason: "the split version is invalid",
        }),
        _ => Err(StoreError::DamagedSplitSchema {
            reason: "the version marker must contain exactly one row",
        }),
    }
}

fn check_mail_version(conn: &Connection) -> Result<(), StoreError> {
    let found: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if found > LATEST_VERSION {
        return Err(StoreError::TooNew {
            found,
            supported: LATEST_VERSION,
        });
    }
    if found < LATEST_VERSION {
        return Err(StoreError::NotSetUp {
            found,
            expected: LATEST_VERSION,
        });
    }
    Ok(())
}

/// Put back the body trigger after a mail migration: rebuilding `messages` drops every
/// trigger on the old table. A store without split storage gets none. A damaged or newer
/// split schema is left as it is; activation and removal report it.
pub(super) fn restore_body_trigger(tx: &Transaction<'_>) -> Result<(), StoreError> {
    match split_layout(tx) {
        Ok(Some(_)) => Ok(tx.execute_batch(INVALIDATE_BODY)?),
        Ok(None) => Ok(()),
        Err(
            error @ (StoreError::DamagedSplitSchema { .. } | StoreError::SplitSchemaTooNew { .. }),
        ) => {
            tracing::warn!(%error, "left the split schema as it is after a mail migration");
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Split storage of an earlier Rail has no notes about a choice, no index for what a lesson filed
/// and no tables for the hint in a question to Jev. The daemon adds them before it reads split
/// state. `IF NOT EXISTS` in the scripts makes a second writer harmless. This step never keeps
/// mail closed because of a damaged split schema: such a schema stays as it is.
pub(in crate::store) fn ensure_split_tables(conn: &mut Connection) -> Result<(), StoreError> {
    // With everything there, an open of the store must not wait for another writer.
    let complete: bool = conn.query_row(
        "SELECT count(*)=15 FROM main.sqlite_schema WHERE name IN
         ('split_choice_notes','split_choice_notes_by_split','split_memberships_by_lesson',
          'split_hint_accounts','split_hint_uses','split_hint_tests','split_hint_tests_by_use',
          'split_hint_answers','split_hint_answers_by_sender','split_hint_answers_by_time',
          'split_hint_answers_by_split','split_hint_answers_doubted',
          'split_hint_answers_doubted_by_time','split_hint_answers_waiting','split_trainings')",
        [],
        |row| row.get(0),
    )?;
    if complete {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Another process can have removed split storage since the check of the open.
    if splits_installed(&tx)? && !add_missing(&tx)? {
        return Ok(());
    }
    Ok(tx.commit()?)
}

/// Add what later scripts brought. `false`: SQLite refuses a script, because an object that it
/// needs is missing or has another shape. The next approval of split sorting names this damage. In
/// this case the caller must not commit: a part of the scripts can have run.
fn add_missing(tx: &Transaction<'_>) -> Result<bool, StoreError> {
    let added = tx
        .execute_batch(CHOICE_NOTES)
        .and_then(|()| tx.execute_batch(QUESTION_HINTS));
    let Err(error) = added else {
        return Ok(true);
    };
    // A statement does not fit the schema. SQLite can name the place in the text, or not.
    let refused = matches!(error, rusqlite::Error::SqlInputError { .. })
        || error.sqlite_error_code() == Some(ErrorCode::Unknown);
    if !refused {
        return Err(error.into());
    }
    tracing::warn!(%error, "left the damaged split schema as it is");
    Ok(false)
}

/// Whether every object of the installed split schema is there, and the tables and indexes have
/// their shape. Only then can Rail build something over it that mail does not need, such as the
/// cache of the counts.
pub(in crate::store) fn split_schema_is_sound(conn: &Connection) -> Result<bool, StoreError> {
    match super::foundation::validate_product(conn) {
        Ok(()) => Ok(true),
        Err(StoreError::DamagedSplitSchema { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Install split storage in the caller's activation transaction. Roll back the
/// transaction on error. The mail schema version is independent of this layout.
pub fn install_split_schema(tx: &Transaction<'_>) -> Result<(), StoreError> {
    check_mail_version(tx)?;
    match split_layout(tx)? {
        Some(SplitLayout::Product) => {
            // An older build's mail migration may have dropped the trigger; the layout
            // check expects it.
            tx.execute_batch(INVALIDATE_BODY)?;
            // A damage that stops the script also fails the layout check, which names it.
            add_missing(tx)?;
            super::foundation::validate_product(tx)
        }
        Some(SplitLayout::Foundation) => {
            tx.execute_batch(INVALIDATE_BODY)?;
            super::foundation::validate(tx)?;
            tx.execute_batch(ADOPT_FOUNDATION)?;
            tx.execute_batch(TEACH_ME)?;
            tx.execute_batch(CHOICE_NOTES)?;
            tx.execute_batch(QUESTION_HINTS)?;
            tx.execute_batch(
                "ALTER TABLE main.rail_split_schema ADD COLUMN product_layout
                INTEGER NOT NULL DEFAULT 1 CHECK (product_layout = 1)",
            )?;
            Ok(())
        }
        None => {
            super::remove_splits::check_absent(tx)?;
            install_objects(tx, SplitLayout::Product)
        }
    }
}

/// Remove split storage and its trigger on ordinary messages in the caller's
/// cleanup transaction. Roll back the transaction on error.
pub fn uninstall_split_schema(tx: &Transaction<'_>) -> Result<(), StoreError> {
    check_mail_version(tx)?;
    match split_layout(tx)? {
        Some(layout) => {
            if layout == SplitLayout::Foundation {
                // The foundation check expects the trigger; removal then drops it again.
                tx.execute_batch(INVALIDATE_BODY)?;
                super::foundation::validate_foundation_cleanup(tx)?;
            }
            super::remove_splits::uninstall_split_schema(tx, layout)
        }
        None => super::remove_splits::check_absent(tx),
    }
}

/// Create the canonical objects for a fresh database or a metadata comparison.
/// The product installation stamp becomes visible only with the completed layout.
pub(super) fn install_objects(tx: &Transaction<'_>, layout: SplitLayout) -> Result<(), StoreError> {
    match layout {
        SplitLayout::Foundation => tx.execute_batch(FOUNDATION)?,
        SplitLayout::Product => {
            tx.execute_batch(SCHEMA)?;
            tx.execute_batch(TEACH_ME)?;
            tx.execute_batch(CHOICE_NOTES)?;
            tx.execute_batch(QUESTION_HINTS)?;
        }
    }
    tx.execute_batch(INVALIDATE_BODY)?;
    if layout == SplitLayout::Product {
        tx.execute(
            "INSERT INTO main.rail_split_schema(version,product_layout) VALUES(1,1)",
            [],
        )?;
    }
    Ok(())
}
