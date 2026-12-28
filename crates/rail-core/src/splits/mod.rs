//! Pure split-inbox domain contracts and routing policy.

mod hints;
pub mod hosted_consent;
pub mod input;
pub mod jev;
mod mail_evidence;
mod model;
mod normalize;
pub mod personalization;
mod resolve;
pub mod service;
pub mod setup;

pub use hints::{
    HINT_COUNTED, HINT_MIN_PAIRS, HINT_MORE_CHOICES, HINT_PLAIN_ONE_IN, HINT_TEST_CHOICES, HintArm,
    HintAsk, HintForm, LeasePurpose, habit,
};
pub(crate) use hints::{question_id, with_habit};
pub use input::{canonical_input, definition_hash, question_hash};
pub use mail_evidence::MailEvidence;
pub use model::*;
pub(crate) use normalize::normalize_mailbox;
pub use normalize::{AddressError, normalize_sender};
pub(crate) use resolve::{INCLUDED_ABOVE, kind_of_answer};
pub use resolve::{remains_unsorted, resolve_split, resolve_with_filter_mode};

#[cfg(test)]
mod input_tests;
#[cfg(test)]
mod jev_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod normalize_tests;
#[cfg(test)]
mod resolve_tests;
#[cfg(test)]
mod service_test_support;
#[cfg(test)]
mod service_tests;
#[cfg(test)]
mod setup_tests;
