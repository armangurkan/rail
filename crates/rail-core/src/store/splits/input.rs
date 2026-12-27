use rusqlite::types::{Type, ValueRef};
use rusqlite::{Connection, params, params_from_iter};

use super::common::{check_thread, consented, snapshot_read, thread_ref};
use super::types::StoreResult;
use super::{SplitStoreError, hints, view};
use crate::provider::{Mailbox, gmail::TRUNCATED_MARKER};
use crate::splits::input::MAX_BODY_BYTES;
use crate::splits::{RawConversation, RawMessage, RoutingSender, ThreadRef, normalize_sender};

// Matches input::source_timestamp, including Euclidean division before the epoch.
const EFFECTIVE_TIMESTAMP: &str = "CASE
    WHEN date<>0 AND date BETWEEN -62135596800 AND 253402300799 THEN date
    WHEN (internal_date/1000-(internal_date%1000<0)) BETWEEN -62135596800 AND 253402300799
      THEN internal_date/1000-(internal_date%1000<0) END";

// `Store::newest_sender`'s rule for the account's own mail: a message in its Sent or Drafts,
// whatever its From (an alias reply). Reads the `messages` row of the enclosing statement.
// The snapshot and `find_anchor` both use it.
pub(super) const SENT_BY_ACCOUNT: &str = "EXISTS (SELECT 1 FROM message_folders mf
    JOIN folders f ON f.id=mf.folder_id
    WHERE mf.message_id=messages.id AND f.kind IN ('sent','drafts'))";

// One conversation's messages, found through the conversation. Without table statistics SQLite
// rates the account's index as highly as the conversation's, and it took that one: a walk over
// all mail of the account each time. The `+` keeps it off that index.
const IN_THREAD: &str = "thread_id=?1 AND +account_id=?2 AND is_draft=0";

/// The messages that the provider had received or Rail had stored at the time in this parameter;
/// NULL means all of them. A later message is no part of a choice: its sender would decide what
/// the choice teaches. The date in the header is the word of the sender, so it proves nothing.
pub(super) fn there_at(time: &str) -> String {
    format!("({time} IS NULL OR internal_date/1000<={time} OR synced_at<={time})")
}

/// A consistent, bounded classification read, independent of reader display truncation.
/// Internal dates remain milliseconds; provider dates are Unix seconds.
pub fn raw_conversation(conn: &Connection, thread: &ThreadRef) -> StoreResult<RawConversation> {
    snapshot_read(conn, |snapshot| raw_snapshot(snapshot, thread))
}

/// The text of a conversation that a running test wants to ask about. No other question to Jev
/// holds mail that is not in the Inbox.
pub(crate) fn raw_filed_conversation(
    conn: &Connection,
    thread: &ThreadRef,
) -> StoreResult<RawConversation> {
    snapshot_read(conn, |snapshot| {
        check_thread(snapshot, thread)?;
        if !hints::lane::is_waiting(snapshot, thread)? {
            return Err(SplitStoreError::NotReady);
        }
        checked_raw_snapshot(snapshot, thread)
    })
}

fn raw_snapshot(conn: &Connection, thread: &ThreadRef) -> StoreResult<RawConversation> {
    check_thread(conn, thread)?;
    if !view::eligible_thread(conn, thread.thread_id)? {
        return Err(SplitStoreError::NotReady);
    }
    checked_raw_snapshot(conn, thread)
}

/// The caller checked the thread incarnation and Inbox eligibility in this snapshot.
pub(super) fn checked_raw_snapshot(
    conn: &Connection,
    thread: &ThreadRef,
) -> StoreResult<RawConversation> {
    checked_raw_snapshot_at(conn, thread, None)
}

/// The same with a time: the conversation as it was then.
pub(super) fn checked_raw_snapshot_at(
    conn: &Connection,
    thread: &ThreadRef,
    at: Option<i64>,
) -> StoreResult<RawConversation> {
    if !consented(conn, thread.account_id)? {
        return Err(SplitStoreError::NotReady);
    }
    let (dirty,anchor_sender,anchor_domain):(i64,Option<String>,Option<String>)=conn.query_row(
        "SELECT dirty_revision,anchor_sender,anchor_domain FROM split_thread_state WHERE thread_id=?1",
        [thread.thread_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let anchor = match (anchor_sender, anchor_domain) {
        (Some(address), Some(domain)) => Some(RoutingSender { address, domain }),
        (None, None) => find_anchor(conn, thread)?,
        _ => return Err(SplitStoreError::InvalidInput),
    };
    let sql = at.map_or_else(snapshot_sql, |_| snapshot_sql_at("?3"));
    let keys = [Some(thread.thread_id), Some(thread.account_id), at];
    let messages = conn
        .prepare(&sql)?
        .query_map(params_from_iter(keys.into_iter().flatten()), raw_message)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RawConversation {
        thread: thread.clone(),
        dirty_revision: dirty,
        owner: thread.account_address.clone(),
        anchor,
        messages,
    })
}

fn snapshot_sql() -> String {
    snapshot_of(IN_THREAD)
}

fn snapshot_sql_at(time: &str) -> String {
    snapshot_of(&format!("{IN_THREAD} AND {}", there_at(time)))
}

// Read one extra valid row to witness older-message omission, plus an invalid-time row
// to preserve the compiler's headers_truncated reason. Neither enters its state.
// The compiler inspects a bounded window at each end. Cut BLOBs to preserve NULs
// and leave room for a split UTF-8 character and an upstream truncation marker.
fn snapshot_of(mail: &str) -> String {
    let head_bytes = MAX_BODY_BYTES + 4;
    let tail_bytes = head_bytes + TRUNCATED_MARKER.len();
    format!("WITH timed AS (SELECT id,{EFFECTIVE_TIMESTAMP} AS stamp FROM messages
        WHERE {mail}),
        newest AS (SELECT id FROM timed WHERE stamp IS NOT NULL ORDER BY stamp DESC,id DESC LIMIT 25),
        invalid AS (SELECT id FROM timed WHERE stamp IS NULL ORDER BY id LIMIT 1)
        SELECT id,remote_id,from_json,to_json,cc_json,coalesce(substr(CAST(subject AS BLOB),1,516),X''),
        date,internal_date,coalesce(substr(CAST(snippet AS BLOB),1,516),X''),
        CASE WHEN octet_length(body_text) > {head_bytes}+{tail_bytes}
             THEN substr(CAST(body_text AS BLOB),1,{head_bytes}) ELSE CAST(body_text AS TEXT) END,
        body_fetched_at IS NOT NULL AND
          EXISTS (SELECT 1 FROM split_verified_bodies WHERE message_id=messages.id),
        CASE WHEN octet_length(body_text) > {head_bytes}+{tail_bytes}
             THEN substr(CAST(body_text AS BLOB),-{tail_bytes}) END,{SENT_BY_ACCOUNT}
        FROM messages WHERE id IN (SELECT id FROM newest UNION ALL SELECT id FROM invalid)
        ORDER BY {EFFECTIVE_TIMESTAMP},id")
}

fn raw_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawMessage> {
    let fetched: bool = row.get(10)?;
    // Older Gmail caches can contain an unnamed attachment, even for an
    // account whose provider has since changed. Only a verified fetch is safe.
    let body = if fetched { cached_body(row)? } else { None };
    let usable = body.is_some() && body.as_deref() != Some(crate::sync::UNREADABLE_BODY);
    let date: i64 = row.get(6)?;
    Ok(RawMessage {
        local_id: row.get(0)?,
        remote_id: row.get(1)?,
        from_raw: address_list(&row.get::<_, String>(2)?),
        to_raw: address_list(&row.get::<_, String>(3)?),
        cc_raw: address_list(&row.get::<_, String>(4)?),
        subject: text_prefix(row, 5)?
            .ok_or_else(|| rusqlite::Error::InvalidColumnType(5, "subject".into(), Type::Null))?,
        date: (date != 0).then_some(date),
        internal_date: row.get(7)?,
        snippet: text_prefix(row, 8)?,
        body_text: if usable { body } else { None },
        body_fetched: usable,
        is_draft: false,
        sent_by_account: row.get(12)?,
    })
}

fn cached_body(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<String>> {
    let Some(tail) = row.get_ref(11)?.as_blob_or_null()? else {
        return row.get(9);
    };
    let mut body = text_prefix(row, 9)?
        .ok_or_else(|| rusqlite::Error::InvalidColumnType(9, "body_text".into(), Type::Null))?;
    // A suffix slice may begin inside a single UTF-8 scalar (at most three continuation
    // bytes). Its real end must decode in full, including a provider truncation marker.
    let skipped = tail
        .iter()
        .take(3)
        .take_while(|byte| **byte & 0xc0 == 0x80)
        .count();
    body.push_str(
        std::str::from_utf8(&tail[skipped..]).map_err(|e| rusqlite::Error::Utf8Error(11, e))?,
    );
    Ok(Some(body))
}

fn text_prefix(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<String>> {
    let value = row.get_ref(column)?;
    let bytes = match value {
        ValueRef::Null => return Ok(None),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes,
        _ => {
            return Err(rusqlite::Error::InvalidColumnType(
                column,
                "evidence".into(),
                value.data_type(),
            ));
        }
    };
    let invalid = |error| {
        rusqlite::Error::FromSqlConversionFailure(column, value.data_type(), Box::new(error))
    };
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).map_err(invalid)?
        }
        Err(error) => return Err(invalid(error)),
    };
    Ok(Some(text.to_owned()))
}

fn address_list(encoded: &str) -> String {
    match serde_json::from_str::<Vec<Mailbox>>(encoded) {
        Ok(addresses) => addresses
            .into_iter()
            .map(|m| m.address)
            .collect::<Vec<_>>()
            .join(", "),
        Err(_) => "<invalid>".to_owned(),
    }
}

/// Projection pins a routing anchor when something resolves locally by sender or domain:
/// a filter-only split, or a sender or domain rule. New mail then meets those rules before
/// any hosted request prepares it.
pub(super) fn needs_local_anchor(conn: &Connection) -> StoreResult<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM split_definitions WHERE enabled=1 AND question_hash=''
             UNION ALL SELECT 1 FROM split_rules WHERE scope<>'conversation' AND decision<>'cleared'
             LIMIT 1",
        )?
        .exists([])?)
}

/// Pin the same first sender that preparation would, so sender and domain overrides take
/// precedence in this projection transaction.
pub(super) fn capture_local_anchor(
    conn: &Connection,
    thread_id: i64,
    sender: &mut Option<String>,
    domain: &mut Option<String>,
) -> StoreResult<()> {
    match (sender.is_some(), domain.is_some()) {
        (true, true) => return Ok(()),
        (false, false) => {}
        _ => return Err(SplitStoreError::InvalidInput),
    }
    let thread = thread_ref(conn, thread_id)?.ok_or(SplitStoreError::NotFound)?;
    if let Some(anchor) = find_anchor(conn, &thread)? {
        conn.prepare_cached(
            "UPDATE split_thread_state SET anchor_sender=?2,anchor_domain=?3 WHERE thread_id=?1",
        )?
        .execute(params![thread_id, anchor.address, anchor.domain])?;
        *sender = Some(anchor.address);
        *domain = Some(anchor.domain);
    }
    Ok(())
}

pub(super) fn find_anchor(
    conn: &Connection,
    thread: &ThreadRef,
) -> StoreResult<Option<RoutingSender>> {
    let owner = normalize_sender(&thread.account_address)
        .map_err(|_| SplitStoreError::InvalidInput)?
        .address;
    let mut statement = conn.prepare_cached(&anchor_sql())?;
    let mut rows = statement.query(params![thread.thread_id, thread.account_id])?;
    while let Some(row) = rows.next()? {
        let raw = address_list(&row.get::<_, String>(0)?);
        if let Ok(sender) = normalize_sender(&raw)
            && sender.address != owner
        {
            return Ok(Some(sender));
        }
    }
    Ok(None)
}

// The other party: never the account's own mail, by its Sent or Drafts folder (an alias
// reply) or by its From (which `find_anchor` checks).
fn anchor_sql() -> String {
    format!(
        "SELECT from_json FROM messages WHERE {IN_THREAD} AND NOT {SENT_BY_ACCOUNT}
        AND ({EFFECTIVE_TIMESTAMP}) IS NOT NULL ORDER BY {EFFECTIVE_TIMESTAMP},id"
    )
}

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "input_read_tests.rs"]
mod read_tests;
