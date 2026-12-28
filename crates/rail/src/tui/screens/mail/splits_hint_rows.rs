//! What Teach me tells about a hint to Jev, about a disagreement between Jev and a lesson from
//! similar mail, and about other mail that waits for an answer.

use std::borrow::Cow;

use rail_core::ops::splits::{HintSeen, JevSays};
use rail_core::splits::{HINT_PLAIN_ONE_IN, HintArm, ResolutionSource, habit};

use super::*;

// A sentence below names this number.
const _: () = assert!(HINT_PLAIN_ONE_IN == 5);

/// Only the person can decide now, so this stands in the place of the reason. The lesson comes from
/// similar mail. The hint below names choices for the same sender, which can say the opposite.
pub(super) fn doubt_sentence(lesson: bool) -> &'static str {
    if lesson {
        "Your choices for similar mail say: in this split. Jev says: not in this split. Your \
         answer decides."
    } else {
        "Your choices for similar mail say: not in this split. Jev says: in this split. Your \
         answer decides."
    }
}

pub(super) fn next_line(others: u32) -> String {
    match others {
        1 => "n Next: 1 more waits for your answer".to_owned(),
        _ => format!(
            "n Next: {} more wait for your answer",
            text::thousands(others.into())
        ),
    }
}

/// The words that Jev got, and its answers. `by` is what decided about the split.
pub(super) fn tell_hint(
    rows: &mut Vec<Row>,
    seen: HintSeen,
    by: Option<ResolutionSource>,
    width: usize,
    theme: &Theme,
) {
    let jev_decides = by == Some(ResolutionSource::Model) && seen.doubts_lesson.is_none();
    for sentence in sentences(seen, jev_decides) {
        wrapped(rows, &format!("  {sentence}"), width, theme.muted);
    }
}

fn sentences(seen: HintSeen, jev_decides: bool) -> Vec<Cow<'static, str>> {
    let mut told: Vec<Cow<'static, str>> = Vec::new();
    if jev_decides {
        told.push("Your choices for similar mail decide nothing here, so Jev does.".into());
    }
    match seen.arm {
        HintArm::Plain => {
            told.push(
                "Rail asked Jev without your hint, to compare. One new conversation in five is \
                 asked so."
                    .into(),
            );
            return told;
        }
        HintArm::Check => {
            told.push("Rail also asked Jev about this mail, to find a wrong lesson.".into());
        }
        HintArm::Hint => {}
    }
    told.push(format!("Hint to Jev: \"{}\"", habit(seen.form, seen.included)).into());
    let without = says(seen.without);
    let Some(with) = seen.with.map(says) else {
        told.push(format!("Without the hint Jev says: {without}.").into());
        return told;
    };
    told.push(format!("With the hint Jev says: {with}. Without it: {without}.").into());
    let hint_counts = seen.arm == HintArm::Hint && seen.in_use;
    if jev_decides && !hint_counts {
        told.push("Rail uses the answer without the hint now.".into());
    }
    told
}

fn says(answer: JevSays) -> &'static str {
    match answer {
        JevSays::In => "in this split",
        JevSays::Out => "not in this split",
        JevSays::Unsure => "unsure",
    }
}
