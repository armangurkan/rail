//! Names in a split question: addresses, domains, other dotted words, and numbers. The stored
//! form of a lesson drops all of them, so Rail looks for each name in the mail itself and keeps
//! two bits for each name beside the lesson.

use super::criterion::Subjects;
use crate::splits::CanonicalInput;
use crate::splits::normalize::normalize_domain;
use serde_json::Value;

const MAX_QUESTION_BYTES: usize = 2000;
/// The store keeps the two bits of all names in one signed 64-bit column.
const MAX_NAMES: usize = 31;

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
    /// The name as the question writes it, and the other forms that a mail can hold.
    forms: Vec<String>,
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
                let part = bare(part);
                if abbreviation(part) {
                    continue;
                }
                let Some(kind) = Kind::of(part) else {
                    words.extend(part.split(|c: char| !c.is_alphanumeric()));
                    continue;
                };
                let name = Name::of(part, kind);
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
    /// subject or the body of the newest message. A second bit says that only this text holds the
    /// name, because a person whom a mail mentions or quotes did not send it.
    #[must_use]
    pub fn seen_in(&self, input: &CanonicalInput) -> i64 {
        if self.names.is_empty() {
            return 0;
        }
        let held =
            |texts: &[String]| self.bits(|name| texts.iter().any(|text| name.stands_in(text)));
        let (people, text) = (held(&people(input)), held(&newest_text(input)));
        let mentioned = text & !people & !self.numbers();
        people | text | mentioned << MAX_NAMES
    }

    /// Each name stands in the same place of both mails or in neither. A number must stand in
    /// both, because two mails without it say nothing about each other's number.
    #[must_use]
    pub fn agree(&self, left: i64, right: i64) -> bool {
        left == right && self.has_every_number(left)
    }

    /// False when the mail lacks a number of the question: such a mail can never teach.
    #[must_use]
    pub fn has_every_number(&self, seen: i64) -> bool {
        let numbers = self.numbers();
        seen & numbers == numbers
    }

    fn numbers(&self) -> i64 {
        self.bits(|name| name.kind == Kind::Number)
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

/// Divide a word of the question where a list, a header or an ending puts a name beside other
/// text without a space. Each piece of a name stands in every mail that holds the whole name.
fn parts(word: &str) -> Result<Vec<&str>, QuestionProblem> {
    let between = |c| ",;:|\\()[]{}\"'’‘“”„«»‹›&–—".contains(c);
    if word.contains('@') {
        let list = |c| between(c) || "/<>=".contains(c);
        return Ok(word.split(list).collect());
    }
    if word.contains("://") {
        let list = |c| (between(c) && !":&".contains(c)) || "<>".contains(c);
        let site = |link: &str| link.find("://").map_or(0, |at| at + 3);
        return Ok(word.split(list).map(|link| &link[site(link)..]).collect());
    }
    if word.contains(['<', '>', '=', '$', '€', '£', '¥']) {
        return Err(QuestionProblem::Amount);
    }
    if dotted(word) {
        let pieces = word.split(|c| between(c) || c == '+');
        return Ok(pieces.flat_map(links).collect());
    }
    Ok(vec![word])
}

/// `b.example/orders` is one link. `orders/b.example` and `b.example/c.example` are lists.
fn links(mut word: &str) -> Vec<&str> {
    let host = |text: &str| {
        let first = text.split('/').next().unwrap_or_default();
        dotted(first) && !abbreviation(bare(first))
    };
    let mut found = Vec::new();
    while let Some((at, _)) = word
        .match_indices('/')
        .find(|&(at, _)| !host(&word[..at]) || host(&word[at + 1..]))
    {
        found.push(&word[..at]);
        word = &word[at + 1..];
    }
    found.push(word);
    found
}

/// A part without the marks around it and without `www.`. An address can begin with an
/// underscore; underscores at both ends are emphasis.
fn bare(part: &str) -> &str {
    let mark = |c: char| !c.is_alphanumeric();
    let word = part.trim_matches(mark);
    let after = part.trim_start_matches(mark);
    if !word.contains('@') || after[word.len()..].contains('_') {
        let site = word.strip_prefix("www.").filter(|site| dotted(site));
        return site.unwrap_or(word);
    }
    let start = part.len() - after.len();
    let before = part[..start].trim_end_matches('_');
    &part[before.len()..start + word.len()]
}

/// A dot between two letters or digits, at least one of them a letter.
fn dotted(part: &str) -> bool {
    part.match_indices('.').any(|(dot, _)| {
        let before = part[..dot].chars().next_back();
        let sides = before.zip(part[dot + 1..].chars().next());
        sides.is_some_and(|(left, right)| {
            left.is_alphanumeric()
                && right.is_alphanumeric()
                && (left.is_alphabetic() || right.is_alphabetic())
        })
    })
}

/// `e.g`, `i.e` or `p.m`, after the last dot is gone.
fn abbreviation(part: &str) -> bool {
    let letter = |piece: &str| {
        let mut chars = piece.chars();
        chars.next().is_some_and(char::is_alphabetic) && chars.next().is_none()
    };
    part.contains('.') && part.split('.').all(letter)
}

/// The senders and recipients of the received messages. The header fields hold plain addresses,
/// so a display name cannot stand for one.
fn people(input: &CanonicalInput) -> Vec<String> {
    let received = messages(input).filter(|message| message["direction"] == "received");
    lower_case(received.flat_map(|message| {
        let lists = [&message["to"], &message["cc"]].into_iter();
        let listed = lists.filter_map(Value::as_array).flatten();
        listed.chain([&message["from"]])
    }))
}

fn newest_text(input: &CanonicalInput) -> Vec<String> {
    let newest = messages(input).last().into_iter();
    lower_case(newest.flat_map(|message| [&message["subject"], &message["body_text"]]))
}

fn messages(input: &CanonicalInput) -> impl DoubleEndedIterator<Item = &Value> {
    input.state["messages"].as_array().into_iter().flatten()
}

fn lower_case<'a>(texts: impl Iterator<Item = &'a Value>) -> Vec<String> {
    texts
        .filter_map(Value::as_str)
        .map(str::to_lowercase)
        .collect()
}

/// Where the host of an address or a domain begins.
fn host(name: &str) -> usize {
    name.rfind('@').map_or(0, |at| at + 1)
}

/// `b.example` of `b.example-related`: the last label of a domain holds no hyphen.
fn without_tied_word(name: &str) -> Option<&str> {
    let label = host(name) + name[host(name)..].rfind('.')? + 1;
    let end = label + name[label..].find(|c: char| !c.is_alphanumeric())?;
    let tied = name[end..].starts_with(['-', '_']);
    tied.then(|| &name[..end])
}

/// Rail keeps the addresses of a mail with the ASCII form of a domain that has other letters.
fn in_header(name: &str) -> Option<String> {
    let (person, host) = name.split_at(host(name));
    if host.is_ascii() {
        return None;
    }
    Some(format!("{person}{}", normalize_domain(host).ok()?))
}

impl Name {
    fn of(text: &str, kind: Kind) -> Self {
        let mut forms = vec![text.to_owned()];
        if kind != Kind::Number {
            forms.extend(without_tied_word(text).map(str::to_owned));
            let in_headers: Vec<_> = forms.iter().filter_map(|form| in_header(form)).collect();
            forms.extend(in_headers);
        }
        Self { forms, kind }
    }

    /// A part of a longer address, domain or number is another name.
    fn stands_in(&self, text: &str) -> bool {
        self.forms.iter().any(|form| {
            text.match_indices(form).any(|(start, found)| {
                self.kind.begins(&text[..start]) && self.kind.ends(&text[start + found.len()..])
            })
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

    /// A mark before the name hides it only when more of a longer name stands before the mark.
    fn begins(self, before: &str) -> bool {
        let before = match self {
            Self::Address => before.trim_end_matches(['.', '_', '-', '+']),
            Self::Dotted => before.trim_end_matches(['_', '-']),
            Self::Number => {
                let number = before.strip_suffix(['.', ',']);
                if number.is_some_and(|number| number.ends_with(char::is_numeric)) {
                    return false;
                }
                before
            }
        };
        !before.ends_with(char::is_alphanumeric)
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
