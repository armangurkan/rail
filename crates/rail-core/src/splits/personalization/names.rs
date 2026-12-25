//! Names in a split question: addresses, domains, other dotted words, and numbers. The stored
//! form of a lesson drops all of them, so Rail looks for each name in the mail itself and keeps
//! the place that holds it beside the lesson.

use super::criterion::Subjects;
use crate::splits::CanonicalInput;
use crate::splits::normalize::normalize_domain;
use icu_properties::CodePointMapData;
use icu_properties::props::{GeneralCategory, GeneralCategoryGroup, Script};
use serde_json::Value;
use std::collections::VecDeque;

const MAX_QUESTION_BYTES: usize = 2000;
/// One signed 64-bit column of the store holds the places of all names.
const PLACE_BITS: usize = 3;
const MAX_NAMES: usize = 63 / PLACE_BITS;
/// The last place that `Name::place_in` looks at. The places before it are addresses.
const IN_TEXT: i64 = 5;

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

/// Raise it when a rule of this file gives a question other names or another order of them. The
/// places that an older rule found in a mail then do not count any more.
const RULES: u32 = 1;

/// The hash of a question together with the rules that find its names. It stands beside the places
/// that the store keeps for a mail.
#[must_use]
pub fn noted_hash(question_hash: &str) -> String {
    format!("{question_hash}:{RULES}")
}

impl Question {
    /// `TooLong` for a question with more bytes, names or subject words than Rail compares,
    /// `Amount` for one with a sign of money or of a comparison.
    pub fn of(question: &str) -> Result<Self, QuestionProblem> {
        if question.len() > MAX_QUESTION_BYTES {
            return Err(QuestionProblem::TooLong);
        }
        let question = plain(question);
        let mut names = Vec::new();
        let mut words = Vec::new();
        let between_dots = question.split("..").flat_map(str::split_whitespace);
        for run in between_dots.flat_map(runs) {
            let mut parts = VecDeque::from(parts(run)?);
            while let Some(part) = parts.pop_front() {
                let part = bare(part);
                if abbreviation(part) {
                    continue;
                }
                let Some(kind) = Kind::of(part) else {
                    words.extend(part.split(|c: char| !c.is_alphanumeric()));
                    continue;
                };
                let (name, tied) = Name::of(part, kind);
                parts.push_back(tied);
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

    /// Whether the question holds an address, a domain or a number. Two mails that such a
    /// question compares must agree in them.
    #[must_use]
    pub fn has_names(&self) -> bool {
        !self.names.is_empty()
    }

    /// The place of each name in the mail, three bits for each name in the order of the question.
    /// A person whom a mail quotes, mentions or copies did not send it.
    #[must_use]
    pub fn seen_in(&self, input: &CanonicalInput) -> i64 {
        if self.names.is_empty() {
            return 0;
        }
        let mail = Mail::of(input);
        (0..).zip(&self.names).fold(0, |seen, (index, name)| {
            seen | (name.place_in(&mail) << (index * PLACE_BITS))
        })
    }

    /// Each name stands in the same place of both mails or in neither. A number must stand in
    /// both, because two mails without it say nothing about each other's number.
    #[must_use]
    pub fn agree(&self, left: i64, right: i64) -> bool {
        left == right && self.has_every_number(left)
    }

    /// Whether this question can compare a mail with one whose names somebody noted. `None`:
    /// nobody has read them, so only a question without names can.
    pub(super) fn compares(&self, seen: i64, noted: Option<i64>) -> bool {
        noted.map_or(!self.has_names(), |noted| self.agree(seen, noted))
    }

    /// False when the mail lacks a number of the question: such a mail can never teach.
    #[must_use]
    pub fn has_every_number(&self, seen: i64) -> bool {
        self.each(seen, |kind, place| kind != Kind::Number || place != 0)
    }

    pub(super) fn has_every_name(&self, seen: i64) -> bool {
        self.each(seen, |_, place| place != 0)
    }

    /// Whether an address of a sender or a recipient holds each name. The place of a number does
    /// not say where it stood.
    pub(super) fn has_every_name_in_an_address(&self, seen: i64) -> bool {
        self.each(seen, |kind, place| {
            kind != Kind::Number && (1..IN_TEXT).contains(&place)
        })
    }

    fn each(&self, seen: i64, holds: impl Fn(Kind, i64) -> bool) -> bool {
        let place = |index: usize| (seen >> (index * PLACE_BITS)) & ((1 << PLACE_BITS) - 1);
        let mut names = (0..).zip(&self.names);
        names.all(|(index, name)| holds(name.kind, place(index)))
    }
}

/// The form that the names of a question and the texts of a mail are compared in. Word
/// processors and web pages have a hyphen, an apostrophe and a row of dots of their own. The
/// small form of the Turkish `İ` is an `i` with a sign.
fn plain(text: &str) -> String {
    let text = text.to_lowercase().replace("i\u{307}", "i");
    let text = text.replace(['‘', '’', 'ʼ'], "'").replace('…', "...");
    text.replace(['\u{2010}', '\u{2011}'], "-")
}

/// Divide a word where the script changes: Chinese, Japanese or Korean text can stand beside a
/// name without a space.
fn runs(word: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let (mut start, mut last) = (0, None);
    for (at, c) in word.char_indices().filter(|(_, c)| !sign(*c)) {
        if last.is_some_and(|last| parted(last, c)) {
            found.push(&word[start..at]);
            start = at;
        }
        last = Some(c);
    }
    found.push(&word[start..]);
    found
}

/// Divide a word of the question at each mark that a name cannot hold: a list, a header or a
/// sentence puts names beside other text without a space. Each piece of a name stands in every
/// mail that holds the whole name. A row of dots has ended the word before.
fn parts(word: &str) -> Result<Vec<&str>, QuestionProblem> {
    if word.contains('@') {
        return Ok(addresses(word));
    }
    if word.contains("://") {
        return Ok(sites(word).collect());
    }
    if word.contains(sign_of_an_amount) {
        return Err(QuestionProblem::Amount);
    }
    if dotted(word) {
        let names = word.split(mark_except("._-/")).flat_map(links);
        return Ok(names.flat_map(label_apart).collect());
    }
    Ok(word.split(['/', ';']).flat_map(label_apart).collect())
}

/// The links of a word, each without its scheme, and the words that stand directly before one:
/// `orders:https://b.example`.
fn sites(word: &str) -> impl Iterator<Item = &str> {
    let links = word.split(mark_except("._-/~:?#&=%+!$*"));
    links.flat_map(|link| {
        let (before, site) = link.split_once("://").unwrap_or(("", link));
        let words = before.rsplit_once(mark_except("._-+"));
        let words = words.map_or("", |(words, _scheme)| words);
        words.split(mark_except("._-+")).chain([site])
    })
}

fn mark_except(part_of_a_name: &'static str) -> impl Fn(char) -> bool {
    move |c| !letter(c) && !part_of_a_name.contains(c)
}

fn sign_of_an_amount(c: char) -> bool {
    let kind = CodePointMapData::<GeneralCategory>::new().get(c);
    kind == GeneralCategory::CurrencySymbol || "<>=≤≥≠".contains(c)
}

/// `no.4412` and `order#4412` are a word and a number. `covid-19`, `kiln.3d.example` and
/// `b.example/no.4412` are one name each.
fn label_apart(part: &str) -> Vec<&str> {
    let (label, number) = part.split_at(part.find(char::is_numeric).unwrap_or(0));
    if label.ends_with(mark_except("-_")) && !label.contains('/') && !dotted(number) {
        return vec![label, number];
    }
    vec![part]
}

/// `&` and `'` can belong to the person of an address, but not to its host.
fn addresses(mut word: &str) -> Vec<&str> {
    let mut found = Vec::new();
    while let Some(at) = word.find('@') {
        let person = word[..at].rsplit(mark_except("._-+&'")).next();
        let host = word[at + 1..].split(mark_except("._-")).next();
        let start = at - person.map_or(0, str::len);
        let end = at + 1 + host.map_or(0, str::len);
        found.extend(beside(word[..start].trim_end_matches("mailto:")));
        found.push(&word[start..end]);
        word = &word[end..];
    }
    found.extend(beside(word));
    found
}

/// The parts of a text that stands beside an address.
fn beside(text: &str) -> impl Iterator<Item = &str> {
    let parts = sites(text).flat_map(|site| site.split(mark_except("._-+")));
    parts.flat_map(label_apart)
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
    let after = part.trim_start_matches(|c: char| !c.is_alphanumeric());
    let word = after.trim_end_matches(|c| !letter(c));
    if !word.contains('@') || after[word.len()..].contains('_') {
        let site = word.strip_prefix("www.").filter(|site| dotted(site));
        return site.unwrap_or(word);
    }
    let start = part.len() - after.len();
    let before = part[..start].trim_end_matches('_');
    &part[before.len()..start + word.len()]
}

/// A dot with a letter behind it and a letter or a digit before it. `no.4412` has none.
fn dotted(part: &str) -> bool {
    part.match_indices('.').any(|(dot, _)| {
        let before = part[..dot].chars().next_back();
        let sides = before.zip(part[dot + 1..].chars().next());
        sides.is_some_and(|(left, right)| letter(left) && letter(right) && !right.is_numeric())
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

/// A letter, a digit, or a sign on the letter before it.
fn letter(c: char) -> bool {
    c.is_alphanumeric() || sign(c)
}

/// An accent, a vowel or a tone that stands behind its letter as a character of its own.
fn sign(c: char) -> bool {
    GeneralCategoryGroup::Mark.contains(CodePointMapData::<GeneralCategory>::new().get(c))
}

/// Whether the script changes between two letters. The digits that all scripts share count as
/// Latin, also the small ones of `m²` and the wide ones of Chinese text.
fn parted(left: char, right: char) -> bool {
    let latin = |c: char| match CodePointMapData::<Script>::new().get(c) {
        Script::Latin => true,
        Script::Common => c.is_numeric(),
        _ => false,
    };
    left.is_alphanumeric() && right.is_alphanumeric() && latin(left) != latin(right)
}

/// The texts of a mail that can hold a name.
struct Mail {
    senders: Vec<String>,
    recipients: Vec<String>,
    text: Vec<String>,
}

impl Mail {
    /// The people of the received messages, and the text of the newest message. The header fields
    /// hold plain addresses, so a display name cannot stand for one.
    fn of(input: &CanonicalInput) -> Self {
        let messages = || input.state["messages"].as_array().into_iter().flatten();
        let received = || messages().filter(|message| message["direction"] == "received");
        let lists = received().flat_map(|message| [&message["to"], &message["cc"]]);
        let newest = messages().next_back().into_iter();
        Self {
            senders: texts(received().map(|message| &message["from"])),
            recipients: texts(lists.filter_map(Value::as_array).flatten()),
            text: texts(newest.flat_map(|message| [&message["subject"], &message["body_text"]])),
        }
    }
}

fn texts<'a>(values: impl Iterator<Item = &'a Value>) -> Vec<String> {
    values.filter_map(Value::as_str).map(plain).collect()
}

/// Where the host of an address or a domain begins.
fn host(name: &str) -> usize {
    name.rfind('@').map_or(0, |at| at + 1)
}

/// The end of the article in `d'anna@b.example`. The `o'` of `o'brien@b.example` is none, and
/// `sean.d'anna@b.example` begins with a name.
fn article(name: &str) -> usize {
    match name.split_once('\'') {
        Some((word, _)) if word != "o" && word.chars().all(letter) => word.len() + 1,
        _ => 0,
    }
}

/// The end of `b.example` in `b.example-related`. The last label of a domain holds no hyphen,
/// except in the ASCII form of other letters: `xn--p1ai`.
fn without_tied_word(name: &str) -> usize {
    let Some(dot) = name[host(name)..].rfind('.') else {
        return name.len();
    };
    let start = host(name) + dot + 1;
    let label = &name[start..];
    match label.find(|c| !letter(c)) {
        Some(end) if label[end..].starts_with(['-', '_']) && !label.starts_with("xn--") => {
            start + end
        }
        _ => name.len(),
    }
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
    /// The name, and the word of the question that is tied to it. An address can begin with `d'`
    /// and a name can end with `-smith`, so the whole text stays a form.
    fn of(text: &str, kind: Kind) -> (Self, &str) {
        if kind == Kind::Number {
            let forms = vec![text.to_owned()];
            return (Self { forms, kind }, "");
        }
        let (start, end) = (article(text), without_tied_word(text));
        let written = [text, &text[..end], &text[start..end]];
        let mut forms: Vec<_> = written.map(str::to_owned).into();
        forms.extend(written.into_iter().filter_map(in_header));
        forms.sort_unstable();
        forms.dedup();
        (Self { forms, kind }, &text[end..])
    }

    /// The first place that holds the name, or 0: the site or the whole address of a sender, then
    /// of a recipient, the person of a sender, of a recipient, and the text of the mail. A number
    /// counts wherever it stands.
    fn place_in(&self, mail: &Mail) -> i64 {
        let person = |address: &String| self.stands_in(&address[..host(address)]);
        let site = |address: &String| match self.kind {
            Kind::Dotted => self.stands_in(&address[host(address)..]),
            Kind::Address | Kind::Number => self.stands_in(address),
        };
        let held = [
            mail.senders.iter().any(site),
            mail.recipients.iter().any(site),
            mail.senders.iter().any(person),
            mail.recipients.iter().any(person),
            mail.text.iter().any(|text| self.stands_in(text)),
        ];
        let first = (1..)
            .zip(held)
            .find_map(|(place, held)| held.then_some(place));
        match self.kind {
            Kind::Number => first.map_or(0, |_| 1),
            Kind::Address | Kind::Dotted => first.unwrap_or(0),
        }
    }

    /// A part of a longer address, domain or number is another name.
    fn stands_in(&self, text: &str) -> bool {
        self.forms.iter().any(|form| {
            text.match_indices(form).any(|(start, found)| {
                self.kind.begins(&text[..start], found)
                    && self.kind.ends(found, &text[start + found.len()..])
            })
        })
    }
}

impl Kind {
    /// The last label of a domain begins with a letter. A digit there or in the path of a link
    /// belongs to a number.
    fn of(part: &str) -> Option<Self> {
        if part.contains('@') {
            return Some(Self::Address);
        }
        let site = part.split(mark_except("._-")).next().unwrap_or_default();
        let last = site.rfind('.').map_or(0, |dot| dot + 1);
        let counts = site[last..].starts_with(char::is_numeric)
            || part[site.len()..].contains(char::is_numeric);
        if dotted(part) && !counts {
            Some(Self::Dotted)
        } else if part.contains(char::is_numeric) {
            Some(Self::Number)
        } else {
            None
        }
    }

    /// A mark before the name hides it only when more of a longer name stands before the mark.
    fn begins(self, before: &str, name: &str) -> bool {
        let before = match self {
            Self::Address => before.trim_end_matches(['.', '_', '-', '+', '&', '\'']),
            Self::Dotted => before.trim_end_matches(['_', '-']),
            Self::Number => {
                let number = before.strip_suffix(['.', ',']);
                if number.is_some_and(|number| number.ends_with(digit)) {
                    return false;
                }
                before
            }
        };
        let edges = last_letter(before).zip(name.chars().next());
        !edges.is_some_and(|(beside, edge)| continues(beside, edge))
    }

    fn ends(self, name: &str, after: &str) -> bool {
        let mut after = after.chars();
        let Some((edge, beside)) = last_letter(name).zip(after.next()) else {
            return true;
        };
        let next = after.next();
        let longer = match self {
            Self::Address | Self::Dotted => {
                matches!(beside, '.' | '-') && next.is_some_and(|next| continues(next, edge))
            }
            Self::Number => matches!(beside, '.' | ',') && next.is_some_and(digit),
        };
        !longer && !continues(beside, edge)
    }
}

/// The last character of a text without the signs on it.
fn last_letter(text: &str) -> Option<char> {
    text.chars().rev().find(|c| !sign(*c))
}

/// Whether a character beside the edge of a name belongs to the same word.
fn continues(beside: char, edge: char) -> bool {
    letter(beside) && !footnote(beside) && !parted(beside, edge)
}

/// Whether a character goes on with a number after a full stop or a comma: `4412.50`.
fn digit(c: char) -> bool {
    c.is_numeric() && !footnote(c)
}

/// The sign of a footnote ends the word before it.
fn footnote(c: char) -> bool {
    matches!(c, '¹' | '²' | '³' | '⁰' | '⁴'..='⁹')
}
