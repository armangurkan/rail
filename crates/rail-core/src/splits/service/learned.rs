//! The report to the windows: what Rail learned, once the work is done.

use super::{Actor, repository};
use crate::ops::splits::{SplitLearnedNotice, SplitTeachingState};
use crate::splits::RulesRevision;
use crate::store::splits::{RuntimeState, SplitStoreError};
use rusqlite::Connection;

#[cfg(test)]
mod tests;

/// What the windows know. The next report begins there.
#[derive(Clone, Copy)]
pub(super) struct Reported {
    rules: RulesRevision,
    teaches_similar: bool,
    /// The worker has written a note, a lesson or a filing since.
    changed: bool,
}

impl Reported {
    pub(super) fn new(rules: RulesRevision, teaches_similar: bool) -> Self {
        Self {
            rules,
            teaches_similar,
            changed: false,
        }
    }

    /// The next report of a worker that has no page left to write. An answer to a suggestion acts
    /// after its training, so the report about it waits while Rail is `learning`. Nothing else
    /// holds a report up, and no training that failed: one choice without an end would silence
    /// each later one.
    pub(super) fn next(
        self,
        conn: &Connection,
        runtime: &RuntimeState,
        teaches_similar: bool,
        learning: bool,
    ) -> Result<Option<SplitLearnedNotice>, SplitStoreError> {
        let (since, through) = (self.rules, runtime.rules_revision);
        if since == through && self.teaches_similar == teaches_similar && !self.changed {
            return Ok(None);
        }
        let effect = repository::choices::report(conn, since, through, teaches_similar)?;
        let waits = effect.is_some_and(|effect| effect.state == SplitTeachingState::Pending);
        if waits && learning {
            return Ok(None);
        }
        Ok(Some(SplitLearnedNotice {
            since,
            through,
            effect,
            teaches_similar,
        }))
    }
}

impl Actor {
    /// What a new worker finds in the store is no news. `runtime` is the state of the commit that
    /// opened the splits, so each later choice is news.
    pub(super) fn begin_reports(&mut self, runtime: &RuntimeState) {
        let Some(settings) = &self.snapshot else {
            return;
        };
        let known = Reported::new(runtime.rules_revision, settings.teach_similar);
        self.reported.get_or_insert(known);
    }

    pub(super) fn learned_something(&mut self) {
        if let Some(reported) = &mut self.reported {
            reported.changed = true;
        }
    }

    pub(super) fn report(&mut self, notice: SplitLearnedNotice) {
        self.reported = Some(Reported::new(notice.through, notice.teaches_similar));
        // It fails only when nobody listens.
        let _ = self.learned.send(notice);
    }
}
