//! The work for hints: small steps that keep the answers with a hint in line with the choices, and
//! questions to Jev about mail that the person filed already.

use std::path::PathBuf;

use rusqlite::Connection;

use super::Actor;
use super::support::{obsolete, read, unexpected};
use crate::error::ErrorClass;
use crate::ops::OpError;
use crate::splits::{LeasePurpose, PreparedInput, SplitViewRevision, ThreadRef, canonical_input};
use crate::store::splits::{self as repository, DispatchStatus, SplitWrite, SplitWriteOutcome};

/// How many small steps one look does. New mail waits until they are done.
const HINT_STEPS: usize = 4;

/// How many conversations one look tries until it finds one that Rail can ask about.
const TEST_LOOKS: usize = 8;

/// What the looks for hints remember.
#[derive(Default)]
pub(super) struct HintLooks {
    /// The newest view that a look saw.
    seen: Option<SplitViewRevision>,
    /// The view in which a look found no step to do.
    settled: Option<SplitViewRevision>,
    /// The view in which something failed that does not pass by itself.
    failed: Option<SplitViewRevision>,
}

impl Actor {
    /// Do the next steps for hints, when something changed since the last look that found none.
    pub(super) async fn look_at_hints(&mut self, state: &DispatchStatus) {
        self.hints.seen = Some(state.runtime.view_revision);
        if [self.hints.settled, self.hints.failed].contains(&self.hints.seen) {
            return;
        }
        if let Err(error) = self.do_hint_steps().await {
            self.hints_failed(&error);
        }
    }

    /// A hint is optional, so mail is sorted also when the work for hints fails. The next look
    /// tries again. After a fault that does not pass by itself, it first waits for a change.
    pub(super) fn hints_failed(&mut self, error: &OpError) {
        tracing::warn!(class = ?error.class, code = ?error.code, "a step for hints failed");
        if error.class == ErrorClass::Permanent {
            self.hints.failed = self.hints.seen;
        }
    }

    async fn do_hint_steps(&mut self) -> Result<(), OpError> {
        for _ in 0..HINT_STEPS {
            let now = self.clock.now();
            let look = move |conn: &Connection| {
                // Each step makes a new view. A change after this line has a newer one than
                // `view`, so the next look sees it.
                let view = repository::runtime(conn)?.view_revision;
                Ok((view, repository::needs_step(conn, now)?))
            };
            let (view, needs_step) = read(self.db.clone(), look).await?;
            self.hints.seen = Some(view);
            if !needs_step {
                self.hints.settled = Some(view);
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
    pub(super) async fn start_hint_test(&mut self, accounts: &[i64], state: &DispatchStatus) {
        // The store knows an open request by the job of its conversation. New mail in this
        // conversation takes the job over, so the worker looks at its own requests too.
        let is_test = |purpose: &LeasePurpose| *purpose == LeasePurpose::HintTest;
        if self.active.values().any(is_test) || self.hints.failed == self.hints.seen {
            return;
        }
        if let Err(error) = self.ask_for_a_test(accounts, &state.utc_day).await {
            self.hints_failed(&error);
        }
    }

    async fn ask_for_a_test(&mut self, accounts: &[i64], utc_day: &str) -> Result<(), OpError> {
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
            let Some(thread) = next.filter(|thread| !self.active.contains_key(&thread.thread_id))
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
                    self.admit(*claim, utc_day).await?;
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
        Err(error) if error.class == ErrorClass::Permanent => {
            tracing::warn!(
                class = ?error.class,
                code = ?error.code,
                "a filed conversation cannot be read, so the test of a hint goes on without it"
            );
            return Ok(Filed::Unreadable);
        }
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
