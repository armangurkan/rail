//! A yes to hints, a stop or a new test can end after its window closed. Then no page tells the
//! end, so the status line does.

use rail_core::ops::OpError;

use super::MailScreen;
use crate::tui::data::splits_link::SplitReply;

impl MailScreen {
    /// An open window tells the end of its change itself.
    pub(super) fn tell_hint_change(
        &mut self,
        seq: u64,
        instance: u64,
        result: &Result<SplitReply, OpError>,
    ) {
        let Some(change) = self.split.hint_changes.remove(&seq) else {
            return;
        };
        let manager = self.split.manager.as_ref();
        if manager.is_some_and(|(id, _)| *id == instance) {
            return;
        }
        match change.told(result.as_ref().ok()) {
            Ok(Some(text)) => self.status.notify(text, self.tick),
            Ok(None) => {}
            Err(text) => self.status.error(text, self.ctx.clock.now(), self.tick),
        }
    }
}
