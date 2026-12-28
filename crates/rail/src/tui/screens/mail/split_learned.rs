//! What the status line adds to a choice when Rail has learned from it.

use std::borrow::Cow;

use rail_core::ops::OpError;
use rail_core::ops::splits::{SplitLearnedNotice, SplitTeaching, SplitTeachingState};
use rail_core::splits::RulesRevision;

use super::MailScreen;
use super::splits::SplitUi;
use crate::tui::app::Effect;
use crate::tui::data::splits_link::SplitReply;

/// What the status line says about a choice whose window closed before the answer.
pub(super) const CHOICE_SAVED: &str = "Split choices saved. Undo";
const UNDO: &str = " Undo";
const REFRESHING: &str = " Refreshing the current result.";

/// The newest choice of this window, until Rail has reported what it teaches.
#[derive(Default)]
pub(super) struct Learned {
    choice: Option<Choice>,
    /// A report can come before the answer to its own choice.
    early: Option<SplitLearnedNotice>,
}

struct Choice {
    revision: RulesRevision,
    /// What the status line said about it.
    said: String,
}

impl Learned {
    /// The newest choice with what it does, once, when `report` is about it.
    fn take(&mut self, report: &SplitLearnedNotice) -> Option<(Choice, SplitTeaching)> {
        let effect = report.effect?;
        let choice = self.choice.take_if(|choice| {
            report.since < choice.revision && choice.revision <= report.through
        })?;
        Some((choice, effect))
    }
}

impl MailScreen {
    /// The newest split action of this window is saved. `revision` is `None` for one that is
    /// no choice, and `said` is what the status line says about it.
    pub(super) fn choice_saved(&mut self, revision: Option<RulesRevision>, said: Option<String>) {
        let revision = revision.filter(|_| !self.newest_split_action_is_a_rule());
        let learned = &mut self.split.learned;
        learned.choice = revision
            .zip(said.filter(|said| stem(said).is_some()))
            .map(|(revision, said)| Choice { revision, said });
        let early = learned.early.take();
        if let Some((choice, effect)) = early.and_then(|report| learned.take(&report)) {
            self.say_what_it_teaches(&choice, effect);
        }
    }

    /// The person takes the newest choice back, so its report has nothing to say any more.
    pub(super) fn choice_withdrawn(&mut self) {
        self.split.learned = Learned::default();
    }

    /// Rail has learned: the status line speaks about the newest choice of this window or
    /// about the switch, and an open Teach me page reads again.
    pub(super) fn split_learned(&mut self, report: SplitLearnedNotice) -> Vec<Effect> {
        if let Some((choice, effect)) = self.split.learned.take(&report) {
            self.say_what_it_teaches(&choice, effect);
        } else if report.effect.is_some() && self.split_choice_sent() {
            // Without a choice on its way an early report could only match a later one by
            // accident: the numbers start again after "Delete saved split data".
            self.split.learned.early = Some(report);
        }
        self.teach_similar_reported(report.teaches_similar);
        self.read_window_again(SplitUi::learned)
    }

    /// Add to the standing notice of `choice` what it does. Another notice stays as it is.
    fn say_what_it_teaches(&mut self, choice: &Choice, effect: SplitTeaching) {
        let standing = self.status.notice();
        if standing.is_some_and(|text| text != choice.said) {
            return;
        }
        let Some((stem, sentence)) = stem(&choice.said).zip(sentence(effect)) else {
            return;
        };
        let undo = if self.split_undo_available() {
            UNDO
        } else {
            ""
        };
        self.status
            .notify(format!("{stem} {sentence}{undo}"), self.tick);
    }
}

/// The number of the choice or the rule that an answer has saved.
pub(super) fn saved_choice(result: &Result<SplitReply, OpError>) -> Option<RulesRevision> {
    match result {
        Ok(SplitReply::Route(answer)) => Some(answer.rules_revision),
        _ => None,
    }
}

/// `said` without its ending. A text with another ending takes no sentence.
fn stem(said: &str) -> Option<&str> {
    said.strip_suffix(UNDO)
        .or_else(|| said.strip_suffix(REFRESHING))
}

/// What a choice does for similar mail, short enough for the status line. Teach me has more
/// room and says more (`teach::learning`). `None`: nothing new to say about a fresh choice.
///
/// After a move this is about the new split alone. What stops only this split has a sentence that
/// names it, because the old one can still learn, and similar mail leaves it then.
pub(super) fn sentence(effect: SplitTeaching) -> Option<Cow<'static, str>> {
    use SplitTeachingState::*;
    Some(Cow::Borrowed(match (effect.state, effect.followers) {
        (Teaches | Trains, 2..) => {
            return Some(Cow::Owned(format!(
                "{} similar conversations follow.",
                effect.followers
            )));
        }
        (Teaches | Trains, 1) => "1 similar conversation follows.",
        (Teaches, 0) => "New similar mail follows.",
        (Trains, 0) => "Your answer trains the local model.",
        (Disagrees, _) => "Similar choices disagree, so Jev decides.",
        (SetAside, _) => "Similar mail stays where it is.",
        (NoText, _) => "Only this conversation: its text is not loaded.",
        (TooLong, _) => "Only this conversation: it is too long.",
        (OwnMessage, _) => "Only this conversation: its last message is yours.",
        (TooShort, _) => "Only this conversation: it has too few words.",
        (Number, _) => "This split learns nothing: the mail lacks its number.",
        (Amount, _) => "This split learns nothing: it asks about an amount.",
        (LongQuestion, _) => "This split learns nothing: its question is too long.",
        (SavedExample, _) => "Your saved example still teaches the opposite.",
        (Older, _) => "Newer choices teach this split.",
        (Filter, _) => "This split files similar mail by its filter.",
        (Pending | Forgotten | Off, _) => return None,
    }))
}
