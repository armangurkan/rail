//! What the choices of the person do for similar mail.

use super::SplitTeachReadResponse;
use crate::splits::RulesRevision;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a standing choice for one conversation does for similar mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitTeaching {
    pub state: SplitTeachingState,
    /// The other conversations in the Inbox that this choice files, together with each choice
    /// about similar mail.
    pub followers: u32,
}

impl SplitTeaching {
    /// While `teach_similar` is off, a choice waits for nothing, and a forgotten one teaches
    /// nothing again. A saved example acts without it.
    #[must_use]
    pub fn with_switch(self, teach_similar: bool, saved_example: bool) -> Self {
        let needs_switch = matches!(
            self.state,
            SplitTeachingState::Pending | SplitTeachingState::Older | SplitTeachingState::Forgotten
        );
        if teach_similar || saved_example || !needs_switch {
            return self;
        }
        Self {
            state: SplitTeachingState::Off,
            ..self
        }
    }
}

impl SplitTeachReadResponse {
    /// The store knows what each choice does, but only the settings know if choices teach.
    #[must_use]
    pub fn with_switch(self, teach_similar: bool) -> Self {
        let lessons = self.lessons;
        let teaching = self.teaching.into_iter().map(|(split, effect)| {
            let saved_example = lessons.contains_key(&split);
            (split, effect.with_switch(teach_similar, saved_example))
        });
        Self {
            teaching: teaching.collect(),
            teaches_similar: teach_similar,
            lessons,
            ..self
        }
    }
}

/// Rail finished learning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitLearnedNotice {
    pub since: RulesRevision,
    pub through: RulesRevision,
    /// What the choices about conversations with a revision in `(since, through]` do.
    pub effect: Option<SplitTeaching>,
    /// The value of the switch for which the work is done.
    pub teaches_similar: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SplitTeachingState {
    /// Rail still reads the mail of the choice, or it still looks at the Inbox.
    Pending,
    /// Similar mail follows the choice.
    Teaches,
    /// The choice answered a suggestion. The local model learns from it.
    Trains,
    /// Another lesson says the opposite about similar mail.
    Disagrees,
    /// An exception to what the person usually does with similar mail.
    SetAside,
    /// The saved example of this conversation says the opposite of the choice.
    SavedExample,
    /// The newer choices of this split leave it no place.
    Older,
    /// The person took the lesson back with Forget.
    Forgotten,
    /// Choices teach nothing while `teach_similar` is off.
    Off,
    /// The split has a filter and no question.
    Filter,
    /// The mail has no text that Rail can use.
    NoText,
    /// The mail is too long to compare.
    TooLong,
    /// The newest message is from the person.
    OwnMessage,
    /// The mail has too few words to compare.
    TooShort,
    /// The mail lacks a number of the question.
    Number,
    /// The question compares values, and only Jev can do that.
    Amount,
    /// The question is too long to compare, or it names too much.
    LongQuestion,
}
