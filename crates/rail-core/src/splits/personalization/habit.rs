//! An exception to a habit, and a change of habit. One choice against what the person usually
//! does with similar mail moves only its own conversation.

use super::{Features, criterion::Scope, names::Question, strongly_matches};
use crate::splits::RuleDecision;

/// Only the newest votes count, so a change of habit needs no more choices than a new habit.
const COUNTED_VOTES: usize = 5;
const VOTES_AGAINST: usize = 4;
const EXPLICIT_VOTES: usize = 4;

/// A choice that can teach, as its note holds it. `explicit` is true for a saved lesson.
pub struct Choice {
    pub decision: RuleDecision,
    pub features: Features,
    pub names: i64,
    pub explicit: bool,
}

/// Which choices go against what the person usually does with similar mail. Newest first.
#[must_use]
pub fn set_aside(choices: &[Choice], question: &Question, account_address: &str) -> Vec<bool> {
    choices
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            let query = (&choice.features, choice.names);
            !choice.explicit
                && Scope::of(query, question, account_address).is_some_and(|scope| {
                    let (newer, rest) = choices.split_at(index);
                    let similar = newer.iter().chain(&rest[1..]).filter(|other| {
                        question.agree(choice.names, other.names)
                            && strongly_matches(&choice.features, &other.features, Some(&scope))
                    });
                    votes_against(choice.decision, similar) >= VOTES_AGAINST
                })
        })
        .collect()
}

fn votes_against<'a>(decision: RuleDecision, similar: impl Iterator<Item = &'a Choice>) -> usize {
    let (mut left, mut against) = (COUNTED_VOTES, 0);
    for other in similar {
        let votes = left.min(if other.explicit { EXPLICIT_VOTES } else { 1 });
        if other.decision != decision {
            against += votes;
        }
        left -= votes;
        if left == 0 {
            break;
        }
    }
    against
}
