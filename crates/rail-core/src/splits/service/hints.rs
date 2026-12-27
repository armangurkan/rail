//! The work for hints: small steps that keep the answers with a hint in line with the choices, and
//! questions to Jev about mail that the person filed already.

use std::path::PathBuf;

use rusqlite::Connection;

use super::Actor;
use super::support::{obsolete, read, unexpected};
use crate::error::ErrorClass;
use crate::ops::OpError;
use crate::splits::{PreparedInput, ThreadRef, canonical_input};
use crate::store::splits::{self as repository, DispatchStatus, SplitWrite, SplitWriteOutcome};

/// How many small steps one look does. New mail waits until they are done.
const HINT_STEPS: usize = 4;

/// How many conversations one look tries until it finds one that Rail can ask about.
const TEST_LOOKS: usize = 8;

impl Actor {
    /// Do the next steps for hints, when something changed since the last look that found none.
    pub(super) async fn look_at_hints(&mut self, state: &DispatchStatus) -> Result<(), OpError> {
        let revision = state.runtime.view_revision;
        if self.settled_hints == Some(revision) {
            return Ok(());
        }
        for _ in 0..HINT_STEPS {
            let now = self.clock.now();
            let look = move |conn: &Connection| repository::needs_step(conn, now);
            if !read(self.db.clone(), look).await? {
                // A change since `state` was read has a newer revision, so the next look sees it.
                self.settled_hints = Some(revision);
                return Ok(());
            }
            self.write(SplitWrite::HintStep).await?;
        }
        self.cycle_requested = true;
        Ok(())
    }

    /// Ask Jev about the next conversation of a running test. This happens only when no mail
    /// waits, and one request at a time runs for all tests, so tests never take all places from
    /// new mail.
    pub(super) async fn start_hint_test(
        &mut self,
        accounts: &[i64],
        state: &DispatchStatus,
    ) -> Result<(), OpError> {
        let mut last = None;
        for _ in 0..TEST_LOOKS {
            let (accounts, now) = (accounts.to_vec(), self.clock.now());
            let next = read(self.db.clone(), move |conn| {
                repository::due_test(conn, &accounts, now)
            })
            .await?;
            // The same conversation again: another writer was faster. The next look tries again.
            if last.is_some() && next.as_ref().map(|thread| thread.thread_id) == last {
                break;
            }
            // The rows of the last conversation ended, and more can wait than one look reads.
            self.cycle_requested |= last.is_some();
            let Some(thread) = next.filter(|thread| !self.active.contains(&thread.thread_id))
            else {
                break;
            };
            last = Some(thread.thread_id);
            let input = match filed_text(self.db.clone(), thread.clone()).await? {
                Filed::Text(input) => Some(input),
                Filed::Unreadable => None,
                Filed::Unwanted => continue,
            };
            match self
                .write(SplitWrite::ClaimHintTest { thread, input })
                .await
            {
                Ok(SplitWriteOutcome::Claimed(Some(claim))) => {
                    self.admit(*claim, &state.utc_day).await?;
                    break;
                }
                Ok(SplitWriteOutcome::Claimed(None)) => {}
                Err(error) if obsolete(&error) => {}
                Err(error) => return Err(error),
                Ok(_) => return Err(unexpected()),
            }
        }
        Ok(())
    }
}

/// The text of a conversation that a test wants to ask about.
enum Filed {
    Text(Box<PreparedInput>),
    /// Nobody can read it any more, so its rows end.
    Unreadable,
    /// The test does not want it any more, for example because the approval ended.
    Unwanted,
}

async fn filed_text(db: PathBuf, thread: ThreadRef) -> Result<Filed, OpError> {
    let raw = match read(db, move |conn| {
        repository::raw_filed_conversation(conn, &thread)
    })
    .await
    {
        Ok(raw) => raw,
        Err(error) if obsolete(&error) => return Ok(Filed::Unwanted),
        Err(error) if error.class == ErrorClass::Permanent => return Ok(Filed::Unreadable),
        Err(error) => return Err(error),
    };
    let Ok(canonical) = canonical_input(&raw) else {
        return Ok(Filed::Unreadable);
    };
    Ok(Filed::Text(Box::new(PreparedInput {
        thread: raw.thread,
        expected_dirty_revision: raw.dirty_revision,
        canonical,
        anchor: raw.anchor,
    })))
}
