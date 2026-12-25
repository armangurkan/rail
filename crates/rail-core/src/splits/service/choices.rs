//! The background job of the choices, in the order of one cycle.

use super::{Actor, PendingWork, SplitWrite, repository};
use crate::ops::OpError;
use crate::store::splits::{RuntimeState, SplitStoreError};
use repository::choices::{ChoicePage, Stamp};
use rusqlite::Connection;

/// Pages of choices in one cycle. More than these must not hold up the answers of Jev.
const PAGES: usize = 4;

/// What a look at the choices found.
pub(super) enum Choices {
    /// Rail has no settings yet, or splits are off.
    Unknown,
    /// These lessons must change.
    Wait(Box<ChoicePage>),
    /// Each choice has its lesson, as long as the store stays in this state.
    Settled(Stamp),
}

/// What the actor knows about the choices before it looks.
#[derive(Clone, Copy)]
pub(super) struct Known {
    teach_similar: bool,
    settled: Option<Stamp>,
}

impl Known {
    pub(super) fn look(
        self,
        conn: &Connection,
        runtime: &RuntimeState,
    ) -> Result<Choices, SplitStoreError> {
        let stamp = repository::choices::stamp(conn, runtime, self.teach_similar)?;
        if self.settled == Some(stamp) {
            return Ok(Choices::Settled(stamp));
        }
        let page = repository::choices::next_page(conn, stamp)?;
        Ok(page.map_or(Choices::Settled(stamp), |page| {
            Choices::Wait(Box::new(page))
        }))
    }
}

impl Actor {
    /// `None` before the first settings: they say whether choices teach.
    pub(super) fn known_choices(&self) -> Option<Known> {
        let settings = self.snapshot.as_ref()?;
        Some(Known {
            teach_similar: settings.teach_similar,
            settled: self.settled_choices,
        })
    }

    /// Give the choices their lessons, then return the other work of this cycle. The lessons come
    /// first, so the same cycle can file similar mail.
    pub(super) async fn teach_choices(&mut self, now: i64) -> Result<Option<PendingWork>, OpError> {
        let Some(mut work) = self.pending_work(now).await? else {
            return Ok(None);
        };
        for _ in 0..PAGES {
            let Choices::Wait(page) = work.choices else {
                break;
            };
            self.write(SplitWrite::TeachChoices { page }).await?;
            let Some(next) = self.pending_work(now).await? else {
                return Ok(None);
            };
            work = next;
        }
        match work.choices {
            Choices::Unknown => {}
            Choices::Settled(stamp) => self.settled_choices = Some(stamp),
            Choices::Wait(_) => {
                self.cycle_requested = true;
                (work.personal, work.moved) = (None, None);
            }
        }
        Ok(Some(work))
    }
}
