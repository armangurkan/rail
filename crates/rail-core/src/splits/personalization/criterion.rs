use super::{Features, MAX_TERMS, names::Question, text};
use std::collections::{BTreeMap, BTreeSet};

/// What the words of a question restrict.
#[derive(Default)]
pub(super) struct Subjects {
    words: BTreeSet<String>,
    operational: bool,
    destination: bool,
}

impl Subjects {
    /// `None` for more than `MAX_TERMS` subject words. The words stand in lower case.
    pub(super) fn of<'a>(mut words: &'a [&'a str]) -> Option<Self> {
        let mut subjects = Self::default();
        while let Some((&word, rest)) = words.split_first() {
            words = rest;
            if let Some(after) = after_destination(word, rest) {
                subjects.destination = true;
                words = after;
                continue;
            }
            if operational_word(word) {
                subjects.operational = true;
            } else if !text::stop_word(word) && !general_word(word) {
                subjects.words.insert(word.to_owned());
                if subjects.words.len() > MAX_TERMS {
                    return None;
                }
            }
        }
        Some(subjects)
    }
}

/// Specific subjects in the criterion restrict which examples can transfer.
/// A first-person filing preference can take its subject from a taught example.
pub(super) struct Scope {
    anchors: BTreeMap<u64, bool>,
    pub(super) covers_incident: bool,
}

impl Scope {
    pub(super) fn new(query: &Features, criterion: &str, owner: &str) -> Option<Self> {
        if contains_unstored_value(criterion) {
            return None;
        }
        Self::of((query, 0), &Question::of_words(criterion)?, owner)
    }

    /// `None` for a blank question, or for an account address that is empty or too long.
    pub(super) fn of(
        (query, seen): (&Features, i64),
        question: &Question,
        owner: &str,
    ) -> Option<Self> {
        if question.blank || owner.is_empty() || owner.len() > 512 {
            return None;
        }
        let namespace = text::namespace(owner);
        let subjects = &question.subjects;
        let anchors: BTreeMap<_, _> = subjects
            .words
            .iter()
            .map(|word| {
                let term = text::term(&namespace, word);
                (term, query.words.binary_search(&term).is_ok())
            })
            .collect();
        let named = question.has_every_name(seen);
        let covers_incident = (subjects.operational && named && anchors.values().all(|p| *p))
            || (subjects.destination && anchors.is_empty() && !question.has_names());
        Some(Self {
            anchors,
            covers_incident,
        })
    }

    pub(super) fn agrees(&self, example: &Features) -> bool {
        self.anchors
            .iter()
            .all(|(term, in_query)| example.words.binary_search(term).is_ok() == *in_query)
    }

    pub(super) fn has_subjects(&self) -> bool {
        self.anchors.values().all(|present| *present)
    }
}

// Identifiers, quantities and addresses are intentionally absent from stored words.
// An almost identical template cannot establish a predicate about one of those values.
fn contains_unstored_value(criterion: &str) -> bool {
    criterion
        .split_whitespace()
        .any(|word| text::locator(word) || word.chars().any(char::is_numeric))
        || criterion.contains(['<', '>', '=', '$', '€', '£', '¥'])
}

// A placement phrase describes the user's destination. Elsewhere queue and watch are subjects.
fn after_destination<'a>(word: &str, rest: &'a [&'a str]) -> Option<&'a [&'a str]> {
    if !matches!(word, "in" | "into" | "for" | "to") {
        return None;
    }
    match rest {
        [
            "my" | "our",
            "folder" | "inbox" | "list" | "mailbox" | "queue",
            after @ ..,
        ]
        | ["my" | "our", "watch", "folder" | "list", after @ ..] => Some(after),
        _ => None,
    }
}

fn operational_word(word: &str) -> bool {
    matches!(
        word,
        "incident"
            | "incidents"
            | "operational"
            | "operations"
            | "ops"
            | "alert"
            | "alerts"
            | "outage"
            | "outages"
            | "disruption"
            | "disruptions"
            | "failure"
            | "failures"
            | "paging"
            | "oncall"
    )
}

fn general_word(word: &str) -> bool {
    matches!(
        word,
        "a" | "an"
            | "at"
            | "by"
            | "in"
            | "is"
            | "it"
            | "me"
            | "my"
            | "of"
            | "on"
            | "or"
            | "to"
            | "we"
            | "do"
            | "does"
            | "did"
            | "i"
            | "us"
            | "be"
            | "what"
            | "which"
            | "where"
            | "whether"
            | "only"
            | "want"
            | "wants"
    ) || filing_word(word)
        || general_incident_word(word)
}

fn filing_word(word: &str) -> bool {
    matches!(
        word,
        "belong"
            | "belongs"
            | "categorize"
            | "categorise"
            | "classify"
            | "message"
            | "messages"
            | "mail"
            | "email"
            | "emails"
            | "conversation"
            | "conversations"
            | "thread"
            | "threads"
            | "report"
            | "reports"
            | "reporting"
            | "indicate"
            | "indicating"
            | "describes"
            | "describe"
            | "need"
            | "needs"
            | "needing"
            | "requires"
            | "require"
            | "requiring"
            | "requirement"
    )
}

fn general_incident_word(word: &str) -> bool {
    matches!(
        word,
        "action"
            | "actionable"
            | "attention"
            | "respond"
            | "response"
            | "responder"
            | "intervention"
            | "investigation"
            | "live"
            | "current"
            | "active"
            | "ongoing"
            | "actual"
            | "real"
            | "system"
            | "systems"
            | "service"
            | "services"
            | "engineer"
            | "engineers"
            | "call"
            | "human"
            | "affect"
            | "affects"
            | "affecting"
            | "affected"
            | "regarding"
            | "related"
            | "remediation"
    )
}
