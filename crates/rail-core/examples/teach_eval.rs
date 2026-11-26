//! Offline study adapter. Each input line is one independent teaching episode.
//! The shipped daemon and this evaluator use the same feature extractor and decision.

use std::io::{self, BufRead, Write};

use rail_core::splits::input::canonical_json;
use rail_core::splits::personalization::{MAX_EXAMPLES_PER_SCOPE, decide_for_criterion, extract};
use rail_core::splits::{CanonicalInput, InputHash, RuleDecision};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lesson {
    state: Value,
    decision: RuleDecision,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Episode {
    state: Value,
    criterion: String,
    lessons: Vec<Lesson>,
}

fn canonical(state: Value) -> Result<CanonicalInput, Box<dyn std::error::Error>> {
    let completeness = serde_json::from_value(state["completeness"].clone())?;
    let hash = InputHash::from_bytes(&canonical_json(&state)?);
    Ok(CanonicalInput {
        hash,
        state,
        completeness,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut output = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let episode: Episode = serde_json::from_str(&line?)?;
        if episode.lessons.len() > MAX_EXAMPLES_PER_SCOPE {
            return Err("too many lessons in one study episode".into());
        }
        let mut examples = Vec::new();
        for lesson in episode.lessons {
            if let Some(features) = extract(&canonical(lesson.state)?) {
                examples.push((lesson.decision, features));
            }
        }
        let input = canonical(episode.state)?;
        let owner = input.state["account_owner"]
            .as_str()
            .ok_or("missing account owner")?;
        let local = extract(&input)
            .and_then(|query| decide_for_criterion(&query, &examples, &episode.criterion, owner));
        serde_json::to_writer(&mut output, &local)?;
        writeln!(&mut output)?;
    }
    output.flush()?;
    Ok(())
}
