//! The background job of the choices, in the order of one cycle.

use super::{Actor, PendingWork, Reported, SplitWrite, read, repository};
use crate::ops::OpError;
use crate::ops::splits::SplitLearnedNotice;
use crate::splits::RuntimeGeneration;
use crate::store::splits::{RuntimeState, SplitStoreError};
use repository::choices::{ChoicePage, Stamp};
use repository::personal_review::{self, PersonalReviewPage};
use rusqlite::Connection;

/// Pages of choices in one cycle. More than these must not hold up the answers of Jev.
const PAGES: usize = 4;

/// Pages of the Inbox in one cycle. Each cycle counts the whole queue of Jev, and that takes longer
/// in a larger Inbox. More pages than these must not hold up a change of the settings.
const INBOX_PAGES: usize = 8;

#[cfg(test)]
mod tests;

/// What a look at the choices found.
pub(super) enum Choices {
    /// Rail has no settings yet, or splits are off.
    Unknown,
    /// These lessons must change.
    Wait(Box<ChoicePage>),
    /// This cycle writes no more pages. The next one looks again.
    Later,
    /// Each choice has its lesson, as long as the store stays in this state.
    Settled(Stamp),
}

/// What the actor knows about the choices before it looks.
#[derive(Clone, Copy)]
pub(super) struct Known {
    pub teach_similar: bool,
    pub settled: Option<Stamp>,
    pub reported: Reported,
    /// The last training failed for good, so no report waits for the next one.
    pub training_failed: bool,
    /// The pages that this cycle can still write.
    pub pages: usize,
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
        if self.pages == 0 {
            return Ok(Choices::Later);
        }
        let page = repository::choices::next_page(conn, stamp)?;
        Ok(page.map_or(Choices::Settled(stamp), |page| {
            Choices::Wait(Box::new(page))
        }))
    }

    pub(super) fn report(
        self,
        conn: &Connection,
        runtime: &RuntimeState,
        learning: bool,
    ) -> Result<Option<SplitLearnedNotice>, SplitStoreError> {
        let learning = learning && !self.training_failed;
        self.reported
            .next(conn, runtime, self.teach_similar, learning)
    }
}

impl Actor {
    /// `None` before the first settings: they say whether choices teach.
    pub(super) fn known_choices(&self, pages: usize) -> Option<Known> {
        let settings = self.snapshot.as_ref()?;
        Some(Known {
            teach_similar: settings.teach_similar,
            settled: self.settled_choices,
            reported: self.reported?,
            training_failed: self.training.borrow().failed,
            pages,
        })
    }

    /// Give the choices their lessons, then return the other work of this cycle. The lessons come
    /// first, so the same cycle can file similar mail. After `PAGES` pages the next cycle does it.
    pub(super) async fn teach_choices(&mut self, now: i64) -> Result<Option<PendingWork>, OpError> {
        let mut pages = PAGES;
        loop {
            let Some(work) = self.pending_work(now, pages).await? else {
                return Ok(None);
            };
            match work.choices {
                Choices::Wait(page) => {
                    self.write(SplitWrite::TeachChoices { page }).await?;
                    self.learned_something();
                    pages -= 1;
                    continue;
                }
                Choices::Settled(stamp) => self.settled_choices = Some(stamp),
                Choices::Later => self.cycle_requested = true,
                Choices::Unknown => {}
            }
            return Ok(Some(work));
        }
    }

    /// Compare undecided mail of the Inbox with the lessons. After `INBOX_PAGES` pages the next
    /// cycle goes on.
    pub(super) async fn look_at_the_inbox(
        &mut self,
        mut page: PersonalReviewPage,
        generation: RuntimeGeneration,
    ) -> Result<(), OpError> {
        for left in (0..INBOX_PAGES).rev() {
            self.write(SplitWrite::ApplyPersonalReview {
                page: Box::new(page),
            })
            .await?;
            if left == 0 {
                break;
            }
            let next = move |conn: &Connection| personal_review::next_page(conn, generation);
            let Some(more) = read(self.db.clone(), next).await? else {
                break;
            };
            page = more;
        }
        self.learned_something();
        self.cycle_requested = true;
        Ok(())
    }
}
