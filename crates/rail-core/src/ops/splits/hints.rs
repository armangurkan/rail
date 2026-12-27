//! What a person allows: hints from their choices in Jev's question, for one account.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::splits::SplitId;

/// Allow hints for one account, or stop them. A yes counts only after the person agreed in the
/// window of Rail. A stop needs nothing.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitHintConsentRequest {
    pub account: String,
    pub allow: bool,
}

/// The accounts whose approval holds after the request.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitHintConsentResponse {
    pub accounts: Vec<String>,
}

/// Forget what Rail found out about the hint of one split, so that a new test begins.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitHintResetRequest {
    pub account: String,
    pub split_id: SplitId,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitHintResetResponse {
    /// Whether there was a result to forget.
    pub reset: bool,
}
