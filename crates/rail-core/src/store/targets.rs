//! What an action is sent for: the threads a row names that the store still holds, each with
//! the facts the scope rule reads of its stored messages (folder kind and id, flags, date). A
//! row's provider call sees those facts as they were before the row's own optimistic change,
//! which the store already shows.

use rusqlite::{Connection, OptionalExtension, params};

use super::accounts::folder_model_in;
use super::apply_local::Prior;
use super::outbox::OutboxRow;
use super::{Store, StoreError};
use crate::config::FolderModel;
use crate::provider::{FolderKind, TargetMessage, ThreadTarget};

/// One thread of a target listing: its local id, its target, and the local id of each of the
/// target's messages, in the same order.
pub(crate) struct StoredTarget {
    pub thread: i64,
    pub target: ThreadTarget,
    pub messages: Vec<i64>,
}

/// A message's folder is its lowest-numbered one (Gmail's first label; Graph has one).
pub(super) const TARGETS: &str = "SELECT t.id, t.remote_id, m.id, m.remote_id, f.kind, f.remote_id,
       m.is_read, m.is_starred, m.date
     FROM threads t
     LEFT JOIN messages m ON m.thread_id = t.id
     LEFT JOIN folders f ON f.id =
       (SELECT min(mf.folder_id) FROM message_folders mf WHERE mf.message_id = m.id)
     WHERE +t.account_id = ?1 AND t.id IN (SELECT value FROM json_each(?2))
     ORDER BY t.id, m.id";

/// `(thread, thread remote id, (message, facts))`; no message for a thread with none stored.
type Found = (i64, String, Option<(i64, TargetMessage)>);

fn found(r: &rusqlite::Row<'_>) -> rusqlite::Result<Found> {
    let message: Option<i64> = r.get(2)?;
    let facts = match message {
        Some(local) => {
            let kind: Option<String> = r.get(4)?;
            let read: bool = r.get(6)?;
            let facts = TargetMessage {
                id: r.get(3)?,
                folder: kind.as_deref().and_then(FolderKind::parse),
                folder_remote: r.get(5)?,
                unread: !read,
                starred: r.get(7)?,
                date: r.get(8)?,
            };
            Some((local, facts))
        }
        None => None,
    };
    Ok((r.get(0)?, r.get(1)?, facts))
}

/// The threads of `threads` the store holds for the account, in store order, each with its
/// stored messages in store order.
pub(crate) fn targets_in(
    conn: &Connection,
    account_id: i64,
    threads: &[i64],
) -> Result<Vec<StoredTarget>, StoreError> {
    let ids = serde_json::to_string(threads).unwrap_or_else(|_| "[]".into());
    let mut stmt = conn.prepare(TARGETS)?;
    let rows = stmt.query_map(params![account_id, ids], found)?;
    let mut targets: Vec<StoredTarget> = Vec::new();
    for row in rows {
        let (thread, remote, facts) = row?;
        if targets.last().is_none_or(|t| t.thread != thread) {
            targets.push(StoredTarget {
                thread,
                target: ThreadTarget::from(remote),
                messages: Vec::new(),
            });
        }
        if let (Some((local, facts)), Some(last)) = (facts, targets.last_mut()) {
            last.messages.push(local);
            last.target.messages.push(facts);
        }
    }
    Ok(targets)
}

/// The folders `message` is in now.
pub(crate) fn folders_of(conn: &Connection, message: i64) -> Result<Vec<i64>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT folder_id FROM message_folders WHERE message_id = ?1 ORDER BY folder_id",
    )?;
    let rows = stmt.query_map([message], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `kinds` as the JSON array of their store names, for `json_each`.
pub(crate) fn kinds_json(kinds: &[FolderKind]) -> String {
    let names: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
    serde_json::to_string(&names).unwrap_or_else(|_| "[]".into())
}

/// The provider id of one of the account's folders.
pub(crate) fn folder_remote_in(
    conn: &Connection,
    account_id: i64,
    folder_id: i64,
) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT remote_id FROM folders WHERE account_id = ?1 AND id = ?2",
            params![account_id, folder_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// A folder's kind and provider id; `None`s for a folder gone since.
fn folder_facts(
    conn: &Connection,
    account: i64,
    folder: i64,
) -> Result<(Option<FolderKind>, Option<String>), StoreError> {
    let found: Option<(String, String)> = conn
        .query_row(
            "SELECT kind, remote_id FROM folders WHERE account_id = ?1 AND id = ?2",
            params![account, folder],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match found {
        Some((kind, remote)) => (FolderKind::parse(&kind), Some(remote)),
        None => (None, None),
    })
}

/// `facts` as they were before `prior`'s change: the old flags, and the first folder of the
/// old set. On a one-folder mailbox that is the folder the change took the message out of,
/// when it took it out of one (a later row may have moved it since; `merge` keeps the oldest
/// first); otherwise the folders now, less those the change added, plus those it removed.
fn before(
    conn: &Connection,
    account: i64,
    single: bool,
    facts: &mut TargetMessage,
    prior: &Prior,
) -> Result<(), StoreError> {
    if let Some(read) = prior.read {
        facts.unread = !read;
    }
    if let Some(starred) = prior.starred {
        facts.starred = starred;
    }
    if prior.added.is_empty() && prior.removed.is_empty() {
        return Ok(());
    }
    let resolve = |f| super::apply_local::resolved(conn, account, prior, f);
    let added = prior
        .added
        .iter()
        .map(|&f| resolve(f))
        .collect::<Result<Vec<_>, _>>()?;
    let removed = prior
        .removed
        .iter()
        .map(|&f| resolve(f))
        .collect::<Result<Vec<_>, _>>()?;
    let first = if single && !prior.removed.is_empty() {
        removed.first().copied().flatten()
    } else {
        folders_of(conn, prior.message)?
            .into_iter()
            .filter(|f| !added.contains(&Some(*f)))
            .chain(removed.into_iter().flatten())
            .min()
    };
    (facts.folder, facts.folder_remote) = match first {
        Some(folder) => folder_facts(conn, account, folder)?,
        None => (None, None),
    };
    Ok(())
}

impl Store {
    /// True when `folder` is one of the account's folders of a kind `model` moves to.
    pub fn move_target(
        &self,
        account_id: i64,
        folder: i64,
        model: FolderModel,
    ) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM folders WHERE account_id = ?1 AND id = ?2
               AND kind IN (SELECT value FROM json_each(?3)))",
            params![account_id, folder, kinds_json(model.move_kinds())],
            |r| r.get(0),
        )?)
    }

    /// The account's folder of `kind`, if it has one.
    pub fn folder_of_kind(
        &self,
        account_id: i64,
        kind: FolderKind,
    ) -> Result<Option<i64>, StoreError> {
        super::apply_local::system_folder(&self.conn, account_id, kind.as_str())
    }

    /// The threads of `threads` the store still holds for the account, each with the facts of
    /// its stored messages as the store holds them now. Threads and messages come in store
    /// order.
    pub fn thread_targets(
        &self,
        account_id: i64,
        threads: &[i64],
    ) -> Result<Vec<ThreadTarget>, StoreError> {
        Ok(targets_in(&self.conn, account_id, threads)?
            .into_iter()
            .map(|s| s.target)
            .collect())
    }

    /// The threads of `row` as its provider call must see them: each message's facts as they
    /// were before the row's own optimistic change (its reversal undone), since the store
    /// already shows that change. Threads and messages come in store order.
    pub(crate) fn row_targets(&self, row: &OutboxRow) -> Result<Vec<ThreadTarget>, StoreError> {
        let mut stored = targets_in(&self.conn, row.account_id, &row.thread_ids)?;
        let single = folder_model_in(&self.conn, row.account_id)? == FolderModel::SingleFolder;
        for target in &mut stored {
            let thread = target.thread;
            for (facts, local) in target.target.messages.iter_mut().zip(&target.messages) {
                let prior = row
                    .reversal
                    .iter()
                    .find(|p| p.message == *local && p.thread == thread);
                if let Some(prior) = prior {
                    before(&self.conn, row.account_id, single, facts, prior)?;
                }
            }
        }
        Ok(stored.into_iter().map(|s| s.target).collect())
    }
}
