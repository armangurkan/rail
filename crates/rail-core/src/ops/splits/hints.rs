//! Hints from the choices of a person in Jev's question: what the person allows for one account,
//! and what the choices taught.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ops::daemon::SplitTrainingStatus;
use crate::splits::{HintArm, HintForm, SplitId, SplitViewRevision, ThreadRef};

/// Allow hints for one account, or stop them. A yes counts only after the person agreed in the
/// window of Rail. A stop needs nothing.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitHintConsentRequest {
    /// The address of the account.
    pub account: String,
    /// True allows hints, and false stops them.
    pub allow: bool,
}

/// The accounts whose approval holds after the request.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitHintConsentResponse {
    /// The addresses of these accounts.
    pub accounts: Vec<String>,
}

/// Forget what Rail found out about the hint of one split, so that a new test begins. A test that
/// runs goes on.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitHintResetRequest {
    /// The address of the account that the split belongs to.
    pub account: String,
    /// The split whose result Rail forgets.
    pub split_id: SplitId,
}

/// What became of the result.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitHintResetResponse {
    /// Whether Rail forgot a result. False means that there was none, or that a test runs.
    pub reset: bool,
}

/// Read what the choices of a person taught, in each account with hosted sorting. Choices in the
/// other accounts teach nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitLearningRequest {}

/// What the choices taught.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitLearningResponse {
    /// The state of the splits that this answer speaks about.
    pub view_revision: SplitViewRevision,
    /// Whether choices teach now.
    pub teaches_similar: bool,
    /// The accounts in the order of their addresses.
    pub accounts: Vec<SplitLearningAccount>,
}

/// What the choices taught in one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitLearningAccount {
    /// The address of the account.
    pub account: String,
    /// Whether the person allows hints in this account.
    pub hints_allowed: bool,
    /// The enabled splits with a question, in their order.
    pub splits: Vec<SplitLearningRow>,
}

/// What the choices taught about one split.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitLearningRow {
    pub split_id: SplitId,
    /// The choices of the person about one conversation.
    pub choices: u32,
    /// Those of them that new mail is compared with.
    pub examples: u32,
    pub training: Option<SplitTrainingReport>,
    pub hint: SplitHintState,
}

/// The last training of the local model of a split.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitTrainingReport {
    /// Unix seconds.
    pub finished_at: i64,
    pub milliseconds: u64,
    pub status: SplitTrainingStatus,
}

/// Where the hint of a split stands. Times are unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SplitHintState {
    /// The person did not allow hints in this account.
    Off,
    /// The person allowed hints, but choices teach nothing now.
    Paused,
    /// Rail did not look at the choices yet.
    Planned,
    /// The choices are too few for a test.
    Few,
    /// Jev answers earlier mail again. `of` leaves out the mail that Jev could not answer.
    Testing { answered: u32, of: u32 },
    /// The hint passed its test, and new questions carry it.
    InUse {
        form: HintForm,
        since: i64,
        test: HintTest,
        live: HintLive,
    },
    /// The hint made as many errors as the plain question, or more.
    NotBetter { test: HintTest },
    /// The person corrected more answers with the hint than without it.
    TakenBack { since: i64, test: HintTest },
    /// Another model of Jev answers now, and the hint has not passed a test with it.
    ModelChanged { test: HintTest },
}

/// The result of the test before the use of a hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HintTest {
    /// The conversations that Jev answered with the hint and without it.
    pub pairs: u32,
    /// The wrong answers with the hint: in its form in use, else in the better one.
    pub wrong_with: u32,
    pub wrong_without: u32,
}

/// What became of new mail since the hint came into use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HintLive {
    /// The answers with the hint that the person corrected.
    pub with_corrected: u32,
    /// The answers without the hint that the person corrected.
    pub without_corrected: u32,
    /// The number of the answers. Nothing stands here from one thousand answers on, because Rail
    /// does not count further.
    pub answers: Option<HintAnswers>,
}

/// How many questions had the hint, and how many had none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HintAnswers {
    pub with: u32,
    pub without: u32,
}

/// An answer of Jev in words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JevSays {
    In,
    Out,
    Unsure,
}

/// What a hint did for a conversation in one split. A question that got no answer is not told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HintSeen {
    /// What the hint says about the sender: their mail belongs into this split, or not. A lesson
    /// from similar mail can say the opposite.
    pub included: bool,
    pub form: HintForm,
    pub arm: HintArm,
    /// The answer with the hint. Nothing stands here when Jev gave none.
    pub with: Option<JevSays>,
    /// The answer to the plain question.
    pub without: JevSays,
    /// Whether the answer with the hint has an effect now.
    pub in_use: bool,
    /// Jev is certain against a lesson of the person, or against the local model, and the person
    /// has not answered yet. The value is what the lesson or the model says.
    pub doubts_lesson: Option<bool>,
}

/// Mail about which Jev and the choices of the person disagree. It stays in the Inbox and waits
/// for a word of the person.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitingMail {
    /// The number of these conversations in the Inbox. Rail counts among the newest two hundred
    /// disagreements of each account.
    pub total: u32,
    /// The ones with the newest mail. A window that shows one of them can name another one.
    pub first: Vec<WaitingConversation>,
}

impl WaitingMail {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }
}

/// One conversation that waits for a word of the person.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitingConversation {
    pub thread: ThreadRef,
    pub subject: String,
    /// The split about which the two disagree. With more than one, it is any of them.
    pub split_id: SplitId,
}

impl fmt::Debug for WaitingConversation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitingConversation")
            .field("thread", &self.thread)
            .field("split_id", &self.split_id)
            .finish_non_exhaustive()
    }
}
