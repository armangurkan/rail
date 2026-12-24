//! Rail renews a route preview that a newer view retired: from the tick, one at a time and at
//! most once per interval. An Enter pressed meanwhile is kept for the request and the number the
//! user saw, and is applied only when the renewed preview shows that same number.

use std::time::Duration;

use super::routing::{LastPreview, same_request};
use super::*;

/// While changes keep coming (a busy sync, index pages, classifier answers), Rail renews a
/// retired preview at most once in this time, so a stream of notices does not start a stream of
/// previews. After a quiet time the first renewal goes on the next tick.
pub(crate) const PREVIEW_RENEWAL_INTERVAL: Duration = Duration::from_secs(2);

/// The renewal interval in ticks of the TUI loop.
pub(crate) const PREVIEW_RENEWAL_TICKS: usize =
    (PREVIEW_RENEWAL_INTERVAL.as_millis() / crate::tui::run::TICK.as_millis()) as usize;

impl SplitUi {
    /// The tick's step: renew a retired preview, or send a kept Enter that a fence held back.
    /// The parent calls it only while no other request of this window is outstanding.
    pub fn renew_preview(&mut self, tick: usize) -> Option<SplitEffect> {
        if self.page != Page::Route || !self.can_send(false) {
            return None;
        }
        let route = self.route.as_ref()?;
        let request = route.request(&self.snapshot)?;
        if route.has_current_preview(&request, self.known_view_revision) {
            return self.send_wish();
        }
        let due = self
            .last_renewal
            .is_none_or(|last| tick.wrapping_sub(last) >= PREVIEW_RENEWAL_TICKS);
        if !route.renewal.wanted || !due {
            return None;
        }
        // A renewal is Rail's own read; the window keeps showing an error it already shows.
        let error = self.error;
        let effect = self.send(SplitCommand::Preview(request))?;
        self.error = error;
        self.last_renewal = Some(tick);
        Some(effect)
    }

    /// The remembered number, while Rail can renew it for a complete request.
    pub(super) fn route_updating(&self) -> Option<LastPreview> {
        let route = self.route.as_ref()?;
        let last = route.renewal.last?;
        (route.renewal.wanted && route.request(&self.snapshot).is_some()).then_some(last)
    }

    /// While the list is read or Rail's renewal runs, Enter on the main control is kept, and it
    /// stays kept until the renewed number arrives. While a Move or another write is saved,
    /// nothing is kept: its answer decides what comes next.
    pub(super) fn route_takes_wish(&self) -> bool {
        let renewing = match &self.pending {
            Some(work) => matches!(work.command, SplitCommand::Preview(_)),
            None => self.refresh != Refresh::Current || self.route_wish_waits(),
        };
        !self.closed && renewing && self.route_updating().is_some()
    }

    /// An Enter is kept, and the number it waits for has not arrived.
    fn route_wish_waits(&self) -> bool {
        let route = self.route.as_ref();
        self.route_needs_preview() && route.is_some_and(|route| route.renewal.wish.is_some())
    }

    /// A preview of a remembered number runs, so the window draws its main control as usable:
    /// the read must not make the window busy for the user.
    pub(super) fn renewal_runs(&self) -> bool {
        self.page == Page::Route && self.pending.is_some() && self.route_takes_wish()
    }

    /// Runs a key or a paste as if that read were not outstanding. The read comes back when the
    /// edit kept the number it renews; otherwise its answer is moot and is ignored.
    pub(super) fn beside_renewal(
        &mut self,
        edit: impl FnOnce(&mut Self) -> UiOutcome,
    ) -> UiOutcome {
        let running = self.pending.take();
        let outcome = edit(self);
        if self.pending.is_none() && self.page == Page::Route && self.route_updating().is_some() {
            self.pending = running;
        }
        outcome
    }

    /// The number that the window shows for this request: of a current preview, or of the last
    /// one while Rail renews it.
    fn number_shown(&self, request: &SplitRouteRequest) -> Option<u64> {
        let route = self.route.as_ref()?;
        match &route.preview {
            Some((_, preview)) => route
                .has_current_preview(request, self.known_view_revision)
                .then_some(preview.affected_conversations),
            None => route.renewal.last.map(|last| last.affected),
        }
    }

    /// Keeps Enter on the main control as a wish for this request and the number shown.
    pub(super) fn keep_route_wish(&mut self) -> bool {
        if !self.route_takes_wish() {
            return false;
        }
        let request = self
            .route
            .as_ref()
            .filter(|route| route.focus == RouteFocus::Submit)
            .and_then(|route| route.request(&self.snapshot));
        let Some(request) = request else {
            return false;
        };
        let (Some(seen), Some(route)) = (self.number_shown(&request), self.route.as_mut()) else {
            return false;
        };
        route.renewal.wish.get_or_insert((request, seen));
        true
    }

    /// A renewed preview arrived: apply a kept Enter only for the same request and number.
    pub(super) fn answer_wish(&mut self, wish: Option<(SplitRouteRequest, u64)>) -> UiOutcome {
        let Some((wished, seen)) = wish else {
            return UiOutcome::default();
        };
        let Some(route) = self.route.as_mut() else {
            return UiOutcome::default();
        };
        let confirmed = route.preview.as_ref().is_some_and(|(request, preview)| {
            same_request(&wished, request) && preview.affected_conversations == seen
        });
        if !confirmed {
            route.renewal.changed = true;
            return UiOutcome::default();
        }
        route.renewal.wish = Some((wished, seen));
        UiOutcome {
            effect: self.send_wish(),
            ..UiOutcome::default()
        }
    }

    /// Sends a kept Enter whose preview is current. A fence keeps it for the next tick.
    fn send_wish(&mut self) -> Option<SplitEffect> {
        let route = self.route.as_ref()?;
        let (wished, seen) = route.renewal.wish.as_ref()?;
        let (request, preview) = route.preview.as_ref()?;
        if !same_request(wished, request) || preview.affected_conversations != *seen {
            return None;
        }
        // The sent Move uses up the kept Enter.
        self.submit_route()
    }
}
