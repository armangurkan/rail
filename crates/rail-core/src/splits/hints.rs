//! The short hint in a question to Jev: how the person filed earlier mail of the same sender.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::model::redacted_debug;
use super::{Question, RuleDecision, SplitId};

// Rail works with the next five numbers, and its windows name them to the person.

/// The most conversations of one test. Jev gets each of them again.
pub const HINT_TEST_CHOICES: usize = 20;

/// With fewer answers to compare, one of them decides too much.
pub const HINT_MIN_PAIRS: u8 = 5;

/// The choices that a split needs for a new test after the plain question was as good.
pub const HINT_MORE_CHOICES: i64 = 10;

/// One conversation in five gets the plain question only, so that Rail can compare both parts.
/// After many answers Rail takes this share for granted. The answers that are in the store keep
/// the older share after a change here, so the comparison must then start again.
pub const HINT_PLAIN_ONE_IN: u32 = 5;

/// Up to this number Rail counts the answers of a hint. One look reads no more of them.
pub const HINT_COUNTED: i64 = 1_000;

/// Which words tell Jev about the habit. The number is stored: new words get a new number.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum HintForm {
    /// Jev weighs the habit together with the text.
    Soft,
    /// Jev follows the habit unless the text clearly speaks against it.
    Firm,
}

impl HintForm {
    pub const ALL: [Self; 2] = [Self::Soft, Self::Firm];

    pub(crate) const fn number(self) -> i64 {
        match self {
            Self::Soft => 1,
            Self::Firm => 2,
        }
    }

    pub(crate) fn from_number(number: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|form| form.number() == number)
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Firm => "firm",
        }
    }
}

/// Why a question with a hint is in the request, or why it is left out on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HintArm {
    /// The question is open, and the answer to the hint decides.
    Hint,
    /// The question is open, and Jev is asked without the hint, so that Rail can compare.
    Plain,
    /// A lesson filed the mail, and Jev only says what it thinks of that.
    Check,
}

/// What one leased question knows about its hint.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HintAsk {
    pub sender: String,
    /// What the person did with earlier mail of this sender.
    pub direction: RuleDecision,
    pub form: HintForm,
    pub arm: HintArm,
}

redacted_debug!(HintAsk);

/// The lane of a lease. A test asks again about mail that the person filed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeasePurpose {
    #[default]
    Mail,
    HintTest,
}

/// What Jev reads about the habit. The words hold no address, no number and nothing that a person
/// wrote.
#[must_use]
pub const fn habit(form: HintForm, included: bool) -> &'static str {
    match (form, included) {
        (HintForm::Soft, true) => {
            "Past choices of the user: conversations from the sender of the first received \
             message belong to this criterion. Weigh this together with the text of the messages."
        }
        (HintForm::Firm, true) => {
            "Past choices of the user: conversations from the sender of the first received \
             message belong to this criterion, also when their text does not say so. Answer yes \
             unless the text of this conversation clearly speaks against it."
        }
        (HintForm::Soft, false) => {
            "Past choices of the user: conversations from the sender of the first received \
             message do not belong to this criterion. Weigh this together with the text of the \
             messages."
        }
        (HintForm::Firm, false) => {
            "Past choices of the user: conversations from the sender of the first received \
             message do not belong to this criterion, also when their text seems to fit. Answer \
             no unless the text of this conversation clearly speaks for it."
        }
    }
}

/// The name of a question with a hint in a request and in its answer.
pub(crate) fn question_id(split: SplitId, form: HintForm) -> String {
    format!("{}_{}", split.question_id(), form.suffix())
}

/// The split and the form of such a name. Any other text gives `None`.
pub(crate) fn parse_question_id(id: &str) -> Option<(SplitId, HintForm)> {
    HintForm::ALL.into_iter().find_map(|form| {
        let split = id
            .strip_suffix(form.suffix())?
            .strip_suffix('_')?
            .strip_prefix("split_")?
            .parse()
            .ok()?;
        (question_id(split, form) == id).then_some((split, form))
    })
}

/// The same question with the sentence about the habit.
pub(crate) fn with_habit(question: &Question, form: HintForm, included: bool) -> Question {
    let mut hinted = question.clone();
    hinted.instructions.user_habit = Some(habit(form, included).to_owned());
    hinted
}

#[cfg(test)]
#[path = "hints_tests.rs"]
mod tests;
