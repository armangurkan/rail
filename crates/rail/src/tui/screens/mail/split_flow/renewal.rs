//! The tick renews a retired route preview, so the user does not have to ask again after each
//! change of a busy mailbox.

use super::{MailScreen, Pending, UiOutcome};
use crate::tui::app::Effect;

impl MailScreen {
    /// Runs from the tick only: the handlers of a notice and of a list answer keep sending what
    /// they send. A retired preview's answer can still be due; until it comes, this window starts
    /// no other preview, so at most one runs at a time.
    pub(in crate::tui::screens::mail) fn renew_split_preview(&mut self) -> Vec<Effect> {
        let Some((instance, _)) = &self.split.manager else {
            return Vec::new();
        };
        let instance = *instance;
        let outstanding = self.split.pending.values().any(|pending| {
            matches!(pending, Pending::Manage { instance: owner, .. } if *owner == instance)
        });
        if outstanding {
            return Vec::new();
        }
        let Some(effect) = self
            .split
            .manager
            .as_mut()
            .and_then(|(_, manager)| manager.renew_preview(self.tick))
        else {
            return Vec::new();
        };
        self.split_manager_outcome(
            instance,
            UiOutcome {
                effect: Some(effect),
                ..UiOutcome::default()
            },
        )
    }
}
