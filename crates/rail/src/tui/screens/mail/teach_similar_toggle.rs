//! `:teach-similar`: whether a split choice also files similar mail.

use super::MailScreen;
use super::themes::Saved;
use crate::tui::app::Effect;
use crate::tui::data::MailEvent;

/// How the notice begins that stands from the save until the daemon has done its part.
const SAVED: &str = "teach similar: ";

/// The switch `general.teach_similar`, as this window knows it.
pub(super) struct TeachSimilar {
    /// What `config.toml` says.
    saved: bool,
    /// What the daemon works with, as its last report said.
    in_use: bool,
    /// `in_use` is new, and the status line has not said so yet.
    unsaid: bool,
}

impl TeachSimilar {
    pub(super) fn new(on: bool) -> Self {
        Self {
            saved: on,
            in_use: on,
            unsaid: false,
        }
    }

    /// The palette row says what the switch does next.
    pub(super) fn row(&self) -> &'static str {
        if self.saved {
            "Stop filing similar mail after my choices"
        } else {
            "File similar mail after my choices"
        }
    }
}

impl MailScreen {
    /// Save the other value: `teach_similar = false` when off; on removes the key, since on is
    /// the default. The daemon reads only the file, so nothing changes here before the file
    /// has the value, and a failed save needs no way back.
    pub(super) fn toggle_teach_similar(&mut self) -> Vec<Effect> {
        const KEY: &str = "teach_similar";
        if self.teach_similar.saved {
            self.flip_and_save(None, KEY, Saved::Bool(Some(false)), |result| {
                MailEvent::TeachSimilarSaved { on: false, result }
            })
        } else {
            self.flip_and_save(None, KEY, Saved::Bool(None), |result| {
                MailEvent::TeachSimilarSaved { on: true, result }
            })
        }
    }

    /// The write answered. Its notice says that the daemon still has to do its part; a report
    /// that came first has said more already.
    pub(super) fn teach_similar_saved(
        &mut self,
        on: bool,
        result: Result<(), String>,
    ) -> Vec<Effect> {
        if result.is_ok() && self.teach_similar.saved != on {
            self.teach_similar.saved = on;
            self.teach_similar.unsaid = false;
            let word = if on { "on" } else { "off" };
            self.status.notify(format!("{SAVED}{word}"), self.tick);
        }
        self.setting_saved("teach-similar setting", result)
    }

    /// The daemon has done all work with the switch at `on`. A new value ends a change of the
    /// switch, in this window or in another one.
    pub(super) fn teach_similar_reported(&mut self, on: bool) {
        if self.teach_similar.in_use != on {
            self.teach_similar = TeachSimilar {
                unsaid: true,
                ..TeachSimilar::new(on)
            };
        }
        self.say_teach_similar();
    }

    /// Say once what the choices do now. An error or an undo hint keeps its time first.
    pub(super) fn say_teach_similar(&mut self) {
        let standing = self.status.notice();
        if !self.teach_similar.unsaid || standing.is_some_and(|text| !text.starts_with(SAVED)) {
            return;
        }
        self.teach_similar.unsaid = false;
        let mail = if self.teach_similar.in_use {
            "similar mail"
        } else {
            "no similar mail"
        };
        self.status
            .notify(format!("Your choices teach {mail} now."), self.tick);
    }
}
