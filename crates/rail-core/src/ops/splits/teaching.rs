//! What the choices of the person do for similar mail.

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
