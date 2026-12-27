//! What a person allows: hints from their choices in Jev's question, for one account.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::splits::SplitId;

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
