//! A sync pass's folder snapshot: which folders it changes, the threads that change reaches,
//! and the write of the snapshot itself.

use std::collections::{BTreeSet, HashSet};

use rusqlite::{Transaction, params};

use super::json;
use crate::provider::RemoteFolder;
use crate::store::StoreError;

/// The remote ids of the folders a snapshot changes, read before `store_folders` writes it:
/// each listed folder that Rail does not hold with the same name, kind and parent (a new one
/// too), and, for a full snapshot (`partial` false), each stored folder it leaves out, whose
/// links `store_folders` deletes. Empty when the snapshot is what Rail holds.
pub(super) fn changed_folders(
    tx: &Transaction,
    account: i64,
    folders: &[RemoteFolder],
    partial: bool,
) -> Result<Vec<String>, StoreError> {
    let mut same = tx.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM folders f
         WHERE f.account_id = ?1 AND f.remote_id = ?2 AND f.name = ?3 AND f.kind = ?4
         AND ((?5 IS NULL AND f.parent_id IS NULL) OR f.parent_id =
              (SELECT id FROM folders WHERE account_id = ?1 AND remote_id = ?5)))",
    )?;
    let mut changed = Vec::new();
    for folder in folders {
        let kept: bool = same.query_row(
            params![
                account,
                folder.remote_id,
                folder.name,
                folder.kind.as_str(),
                folder.parent
            ],
            |row| row.get(0),
        )?;
        if !kept {
            changed.push(folder.remote_id.clone());
        }
    }
    if !partial {
        let listed: HashSet<&str> = folders.iter().map(|f| f.remote_id.as_str()).collect();
        let mut stored =
            tx.prepare_cached("SELECT remote_id FROM folders WHERE account_id = ?1")?;
        for remote in stored.query_map([account], |row| row.get::<_, String>(0))? {
            let remote = remote?;
            if !listed.contains(remote.as_str()) {
                changed.push(remote);
            }
        }
    }
    Ok(changed)
}

/// The threads a change to the folders `changed` names reaches, read before `store_folders`
/// deletes a dropped folder's links: those with mail in one of them (their folder kind or
/// links change), and those of live queued actions that name one of them, so `reapply_live`
/// puts such an action back on its threads when its folder comes back.
pub(super) fn folder_threads(
    tx: &Transaction,
    account: i64,
    changed: &[String],
    ids: &mut BTreeSet<i64>,
) -> Result<(), StoreError> {
    let remotes = json(&changed);
    let mut linked = tx.prepare_cached(
        "SELECT DISTINCT m.thread_id FROM folders f
         JOIN message_folders mf ON mf.folder_id = f.id JOIN messages m ON m.id = mf.message_id
         WHERE f.account_id = ?1 AND f.remote_id IN (SELECT value FROM json_each(?2))",
    )?;
    for id in linked.query_map(params![account, remotes], |row| row.get::<_, i64>(0))? {
        ids.insert(id?);
    }
    let mut queued = tx.prepare_cached(QUEUED_IN_FOLDERS)?;
    for id in queued.query_map(params![account, remotes], |row| row.get::<_, i64>(0))? {
        ids.insert(id?);
    }
    Ok(())
}

/// The threads of the account's live queued actions that name one of the given folders.
/// The `+` keeps SQLite from walking every thread of the account for each action.
pub(in crate::store) const QUEUED_IN_FOLDERS: &str =
    "SELECT DISTINCT t.id FROM outbox o, json_each(o.thread_ids) named
     JOIN threads t ON t.id = named.value AND +t.account_id = o.account_id
     WHERE o.account_id = ?1 AND o.state IN ('pending', 'inflight')
       AND EXISTS (SELECT 1 FROM json_each(o.folder_remotes) f
                   WHERE f.value IN (SELECT value FROM json_each(?2)))";

/// The threads of the account's live queued actions that find a folder by its kind.
pub(in crate::store) const QUEUED_BY_KIND: &str =
    "SELECT DISTINCT t.id FROM outbox o, json_each(o.thread_ids) named
     JOIN threads t ON t.id = named.value AND +t.account_id = o.account_id
     WHERE o.account_id = ?1 AND o.state IN ('pending', 'inflight')
       AND json_extract(o.payload, '$.kind') IN ('archive', 'trash', 'move', 'unsnooze')";

/// The kinds of folder that queued actions find by kind, not by a stored id: Archive, Trash,
/// Move and Unsnooze take or put back the inbox, and Trash adds the trash
/// (`apply_local::change_for`).
const KIND_FOUND: [&str; 2] = ["inbox", "trash"];

/// The threads of every live queued Archive, Trash, Move or Unsnooze of the account, when a
/// folder `changed` names is stored or listed as the inbox or the trash. Read before
/// `store_folders`, so a dropped folder's stored kind still counts. Those actions keep no id
/// for these folders (`action_folders::capture`), so `folder_threads` cannot find them.
pub(super) fn kind_action_threads(
    tx: &Transaction,
    account: i64,
    folders: &[RemoteFolder],
    changed: &[String],
    ids: &mut BTreeSet<i64>,
) -> Result<(), StoreError> {
    let listed = folders
        .iter()
        .any(|f| KIND_FOUND.contains(&f.kind.as_str()) && changed.contains(&f.remote_id));
    let stored: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM folders WHERE account_id = ?1 AND kind IN ('inbox', 'trash')
         AND remote_id IN (SELECT value FROM json_each(?2)))",
        params![account, json(&changed)],
        |row| row.get(0),
    )?;
    if !listed && !stored {
        return Ok(());
    }
    let mut statement = tx.prepare_cached(QUEUED_BY_KIND)?;
    for id in statement.query_map([account], |row| row.get::<_, i64>(0))? {
        ids.insert(id?);
    }
    Ok(())
}

pub(super) fn store_folders(
    tx: &Transaction,
    account: i64,
    folders: &[RemoteFolder],
    partial: bool,
) -> Result<(), StoreError> {
    for folder in folders {
        tx.execute(
            "INSERT INTO folders (account_id, remote_id, name, kind) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account_id, remote_id) DO UPDATE SET name = excluded.name, kind = excluded.kind",
            params![account, folder.remote_id, folder.name, folder.kind.as_str()],
        )?;
    }
    // A second pass: a child may be listed before its parent.
    for folder in folders {
        tx.execute(
            "UPDATE folders SET parent_id = (SELECT p.id FROM folders p
                 WHERE p.account_id = ?1 AND p.remote_id = ?3)
             WHERE account_id = ?1 AND remote_id = ?2",
            params![account, folder.remote_id, folder.parent],
        )?;
    }
    if partial {
        return Ok(());
    }
    let keep: HashSet<&str> = folders.iter().map(|f| f.remote_id.as_str()).collect();
    let mut stmt = tx.prepare("SELECT id, remote_id FROM folders WHERE account_id = ?1")?;
    let rows: Vec<(i64, String)> = stmt
        .query_map(params![account], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let stale = rows
        .into_iter()
        .filter(|(_, remote)| !keep.contains(remote.as_str()));
    for (id, _) in stale {
        // `message_folders` rows cascade; the messages stay.
        tx.execute("DELETE FROM folders WHERE id = ?1", params![id])?;
    }
    Ok(())
}
