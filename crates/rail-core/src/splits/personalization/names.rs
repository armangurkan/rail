//! Names in a split question: addresses, domains, other dotted words, and numbers. The stored
//! form of a lesson drops all of them, so Rail looks for each name in the mail itself and keeps
//! one bit for each name beside the lesson.

use super::criterion::Subjects;
use crate::splits::CanonicalInput;
use serde_json::Value;

const MAX_QUESTION_BYTES: usize = 2000;
/// The store keeps the bits of all names in one signed 64-bit column.
const MAX_NAMES: usize = 63;

/// A question divided into the names that a lesson cannot store and its subject words.
pub struct Question {
    names: Vec<Name>,
    pub(super) subjects: Subjects,
    pub(super) blank: bool,
}

/// Why lessons cannot be compared for a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionProblem {
    /// The question compares values. That is Jev's work.
    Amount,
    TooLong,
}

#[derive(PartialEq, Eq)]
struct Name {
    text: String,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Address,
    /// A domain, a link, or another word with a dot inside.
    Dotted,
    Number,
}

impl Question {
    pub fn of(question: &str) -> Result<Self, QuestionProblem> {
        if question.len() > MAX_QUESTION_BYTES {
            return Err(QuestionProblem::TooLong);
        }
        let question = question.to_lowercase();
        let mut names = Vec::new();
        let mut words = Vec::new();
        for word in question.split_whitespace() {
            for part in parts(word)? {
                let part = part.trim_matches(|c: char| !c.is_alphanumeric());
                if abbreviation(part) {
                    continue;
                }
                let Some(kind) = Kind::of(part) else {
                    words.extend(part.split(|c: char| !c.is_alphanumeric()));
                    continue;
                };
                let text = part.to_owned();
                let name = Name { text, kind };
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        words.retain(|word| !word.is_empty());
        if names.len() > MAX_NAMES {
            return Err(QuestionProblem::TooLong);
        }
        Ok(Self {
            names,
            subjects: Subjects::of(&words).ok_or(QuestionProblem::TooLong)?,
            blank: question.trim().is_empty(),
        })
    }

    #[must_use]
    pub fn has_names(&self) -> bool {
        !self.names.is_empty()
    }

    /// One bit for each name that the mail holds: as an address of a received message, or in the
    /// subject or the body of the newest message.
    #[must_use]
    pub fn seen_in(&self, input: &CanonicalInput) -> i64 {
        if self.names.is_empty() {
            return 0;
        }
        let texts = texts(input);
        self.bits(|name| texts.iter().any(|text| name.stands_in(text)))
    }

    /// Each name stands in both mails or in neither. A number must stand in both, because two
    /// mails without it say nothing about each other's number.
    #[must_use]
    pub fn agree(&self, left: i64, right: i64) -> bool {
        left == right && self.has_every_number(left)
    }

    /// False when the mail lacks a number of the question: such a mail can never teach.
    #[must_use]
    pub fn has_every_number(&self, seen: i64) -> bool {
        let numbers = self.bits(|name| name.kind == Kind::Number);
        seen & numbers == numbers
    }

    pub(super) fn has_every_name(&self, seen: i64) -> bool {
        let every = self.bits(|_| true);
        seen & every == every
    }

    fn bits(&self, counts: impl Fn(&Name) -> bool) -> i64 {
        (0..)
            .zip(&self.names)
            .filter(|(_, name)| counts(name))
            .fold(0, |bits, (index, _)| bits | (1 << index))
    }
}

/// Divide a word of the question where a list or a header writes two values without a space.
fn parts(word: &str) -> Result<Vec<&str>, QuestionProblem> {
    if word.contains('@') {
        let between = |c| ",;:|/\\<>()[]{}\"=".contains(c);
        return Ok(word.split(between).collect());
    }
    if word.contains("://") {
        return Ok(vec![word]);
    }
    if word.contains(['<', '>', '=', '$', '€', '£', '¥']) {
        return Err(QuestionProblem::Amount);
    }
    if dotted(word) {
        return Ok(word.split([',', ';', '|']).collect());
    }
    Ok(vec![word])
}

/// A dot between two letters or digits, at least one of them a letter.
fn dotted(part: &str) -> bool {
    part.as_bytes().windows(3).any(|window| {
        window[1] == b'.'
            && window[0].is_ascii_alphanumeric()
            && window[2].is_ascii_alphanumeric()
            && (window[0].is_ascii_alphabetic() || window[2].is_ascii_alphabetic())
    })
}

/// `e.g`, `i.e` or `p.m`, after the last dot is gone.
fn abbreviation(part: &str) -> bool {
    part.contains('.')
        && part
            .split('.')
            .all(|piece| piece.len() == 1 && piece.as_bytes()[0].is_ascii_alphabetic())
}

/// The places of a mail that can hold a name, in lower case. The header fields hold plain
/// addresses, so a display name cannot stand for one.
fn texts(input: &CanonicalInput) -> Vec<String> {
    let Some(messages) = input.state["messages"].as_array() else {
        return Vec::new();
    };
    let people = messages
        .iter()
        .filter(|message| message["direction"] == "received")
        .flat_map(|message| {
            let lists = [&message["to"], &message["cc"]].into_iter();
            let listed = lists.filter_map(Value::as_array).flatten();
            listed.chain([&message["from"]])
        });
    let newest = messages.last().into_iter();
    let written = newest.flat_map(|message| [&message["subject"], &message["body_text"]]);
    people
        .chain(written)
        .filter_map(Value::as_str)
        .map(str::to_lowercase)
        .collect()
}

impl Name {
    /// A part of a longer address, domain or number is another name.
    fn stands_in(&self, text: &str) -> bool {
        text.match_indices(&self.text).any(|(start, found)| {
            self.kind.begins(&text[..start]) && self.kind.ends(&text[start + found.len()..])
        })
    }
}

impl Kind {
    fn of(part: &str) -> Option<Self> {
        if part.contains('@') {
            Some(Self::Address)
        } else if dotted(part) {
            Some(Self::Dotted)
        } else if part.contains(char::is_numeric) {
            Some(Self::Number)
        } else {
            None
        }
    }

    fn begins(self, before: &str) -> bool {
        let mut before = before.chars().rev();
        let Some(last) = before.next() else {
            return true;
        };
        !last.is_alphanumeric()
            && match self {
                Self::Address => !matches!(last, '.' | '_' | '-' | '+'),
                Self::Dotted => !matches!(last, '_' | '-'),
                Self::Number => {
                    !matches!(last, '.' | ',') || !before.next().is_some_and(char::is_numeric)
                }
            }
    }

    fn ends(self, after: &str) -> bool {
        let mut after = after.chars();
        let Some(first) = after.next() else {
            return true;
        };
        !first.is_alphanumeric()
            && match self {
                Self::Address | Self::Dotted => {
                    !matches!(first, '.' | '-') || !after.next().is_some_and(char::is_alphanumeric)
                }
                Self::Number => {
                    !matches!(first, '.' | ',') || !after.next().is_some_and(char::is_numeric)
                }
            }
    }
}
