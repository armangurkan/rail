//! What a standing choice does for similar mail: the sentence under the selected split, and the
//! keys that depend on it. The daemon finds the state; the window only says it.

use ratatui::style::Style;

use super::*;
use crate::tui::theme::Theme;

impl SplitUi {
    pub(in crate::tui::screens::mail) fn set_teaching(
        &mut self,
        teaching: BTreeMap<SplitId, SplitTeaching>,
        teaches_similar: bool,
    ) {
        if let Some(teach) = &mut self.teach {
            teach.teaching = teaching;
            teach.teaches_similar = teaches_similar;
        }
    }

    /// Rail has learned from a choice. The page keeps its keys while it reads again, because the
    /// choices that it shows are still the current ones.
    pub fn learned(&mut self) -> Option<SplitEffect> {
        if !self.may_read_teach() {
            return None;
        }
        // The answer of an earlier read can be older than the report.
        self.drop_waiting_read();
        self.read_teach()
    }

    /// The Teach page is open and can still ask the daemon.
    pub(super) fn may_read_teach(&self) -> bool {
        self.page == Page::Teach
            && self.teach_allowed()
            && self.teach.as_ref().is_some_and(|teach| !teach.retired)
    }

    pub(super) fn read_teach(&mut self) -> Option<SplitEffect> {
        let (thread, _) = self.rules.as_ref()?;
        self.send(SplitCommand::TeachRead(SplitTeachReadRequest {
            thread: thread.clone(),
            expected_revision: self.snapshot.revision.clone(),
        }))
    }

    /// Its ticket is gone, so a late answer changes nothing.
    pub(super) fn drop_waiting_read(&mut self) {
        self.pending
            .take_if(|work| matches!(work.command, SplitCommand::TeachRead(_)));
    }

    /// While the page shows the current choices, a read that waits is only about their effect.
    pub(super) fn may_open_rules(&self) -> bool {
        self.pending.as_ref().is_none_or(|work| {
            matches!(work.command, SplitCommand::TeachRead(_)) && self.teach_membership_current()
        })
    }

    /// With the switch on, a choice speaks for similar mail too.
    pub(in crate::tui::screens::mail::splits) fn teaches_similar(&self) -> bool {
        self.teach
            .as_ref()
            .is_some_and(|teach| teach.teaches_similar)
    }

    pub(in crate::tui::screens::mail::splits) fn teach_heading(
        &self,
        thread: &ThreadRef,
    ) -> String {
        let scope = if self.teaches_similar() {
            "Conversation"
        } else {
            "Only this conversation"
        };
        let subject = self.teach.as_ref().and_then(|teach| teach.subject.as_ref());
        subject.map_or_else(
            || format!("{scope}: #{}", thread.thread_id),
            |subject| format!("{scope}: {subject}"),
        )
    }

    /// What `f` can forget: a saved example, or a choice that Rail learned from by itself.
    pub(in crate::tui::screens::mail::splits) fn own_lesson(&self) -> Option<RuleDecision> {
        self.selected_lesson().or_else(|| {
            let split = self.teach.as_ref()?.selected?;
            let learned = matches!(
                self.teaching_state(split)?,
                SplitTeachingState::Teaches | SplitTeachingState::Disagrees
            );
            self.standing_choice(split).filter(|_| learned)
        })
    }

    pub(super) fn teaching_state(&self, split: SplitId) -> Option<SplitTeachingState> {
        let effect = self.teach.as_ref()?.teaching.get(&split)?;
        Some(effect.state)
    }

    fn standing_choice(&self, split: SplitId) -> Option<RuleDecision> {
        let (_, rules) = self.rules.as_ref()?;
        let result = rules.resolutions.get(&split)?;
        match (result.source, result.kind) {
            (ResolutionSource::Conversation, ResolutionKind::Included) => {
                Some(RuleDecision::Include)
            }
            (ResolutionSource::Conversation, ResolutionKind::Excluded) => {
                Some(RuleDecision::Exclude)
            }
            _ => None,
        }
    }

    /// What the choice for this split does for similar mail. A choice that acts stands out.
    pub(in crate::tui::screens::mail::splits) fn teaching_sentence(
        &self,
        split: SplitId,
        theme: &Theme,
    ) -> Option<(Cow<'static, str>, Style)> {
        let effect = self.teach.as_ref()?.teaching.get(&split)?;
        let style = match effect.state {
            SplitTeachingState::Teaches | SplitTeachingState::Trains => theme.text,
            _ => theme.muted,
        };
        let again = if self.standing_choice(split) == Some(RuleDecision::Exclude) {
            "You told Rail to forget this example. Press e to teach it again."
        } else {
            "You told Rail to forget this example. Press i to teach it again."
        };
        Some((sentence(*effect, again), style))
    }
}

fn sentence(effect: SplitTeaching, again: &'static str) -> Cow<'static, str> {
    use SplitTeachingState::*;
    Cow::Borrowed(match (effect.state, effect.followers) {
        (Teaches | Trains, 2..) => {
            return Cow::Owned(format!(
                "{} similar conversations in the Inbox follow this choice.",
                effect.followers
            ));
        }
        (Teaches | Trains, 1) => "1 similar conversation in the Inbox follows this choice.",
        (Teaches, 0) => {
            "No other conversation in the Inbox follows this choice yet. New similar mail does."
        }
        (Trains, 0) => {
            "No other conversation in the Inbox follows this choice yet. Your answer trains the small local model."
        }
        (Disagrees, _) => "Your choices for similar mail disagree, so Jev decides.",
        (SetAside, _) => {
            "Only this conversation: you usually file similar mail the other way. Press t to teach it."
        }
        (SavedExample, _) => {
            "Only this conversation: its saved example still teaches the opposite. Press t to turn it."
        }
        (Older, _) => {
            "Only this conversation: Rail learns from other choices of this split now. Press t to teach it."
        }
        (Filter, _) => "Only this conversation: this split files other mail by its filter.",
        (Forgotten, _) => again,
        (Off, _) => "Only this conversation: learning from choices is off (:teach-similar).",
        (NoText, _) => "Only this conversation: its text is not loaded yet.",
        (TooLong, _) => "Only this conversation: it is too long to compare.",
        (OwnMessage, _) => "Only this conversation: its last message is yours.",
        (TooShort, _) => "Only this conversation: it has too few words to compare.",
        (Number, _) => "Only this conversation: a number in the question is not in this mail.",
        (Amount, _) => {
            "Only this conversation: Rail cannot compare amounts, so Jev decides similar mail."
        }
        (LongQuestion, _) => {
            "Only this conversation: the question is too long to compare, so Jev decides similar mail."
        }
        (Pending, _) => "Rail is still learning from this choice.",
    })
}
