//! What a person allows: hints from their choices in Jev's question, for one account.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::splits::{SplitId, ThreadRef};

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
