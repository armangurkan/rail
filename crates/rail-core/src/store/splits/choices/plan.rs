//! What the job does next with the choices of the person. It works on plain values, without a
//! store.
//!
//! A plain choice never changes a lesson that the person saved: only **Teach similar mail**, its
//! Forget, an answer to a suggestion and their Undo do.

use super::entries::Entry;
use crate::splits::RuleDecision;
use crate::splits::personalization::{self, Features, Question, QuestionProblem, set_aside};
use crate::store::splits::personal::FORGOTTEN;
use std::collections::{BTreeMap, BTreeSet};

/// The conversations that one page reads or changes.
const PAGE: usize = 16;
/// The lessons of one split and account, of one account, and of the profile. The explicit actions
/// keep the same limits (`personal::oldest_at_capacity`).
const PER_SPLIT: usize = personalization::MAX_EXAMPLES_PER_SCOPE;
const PER_ACCOUNT: usize = 512;
const IN_ALL: usize = 2_048;

/// The choice is an exception to what the person usually does with such mail.
pub(super) const SET_ASIDE: &str = "set_aside";
/// Why no lesson can come from the mail of a choice.
pub(super) const UNREADABLE: &str = "unreadable";
pub(super) const NO_TEXT: &str = "no_text";
pub(super) const TOO_LONG: &str = "too_long";
pub(super) const OWN_MESSAGE: &str = "own_message";
pub(super) const TOO_SHORT: &str = "too_short";
pub(super) const NUMBER: &str = "number";
const NO_LESSON: [&str; 6] = [
    UNREADABLE,
    NO_TEXT,
    TOO_LONG,
    OWN_MESSAGE,
    TOO_SHORT,
    NUMBER,
];

/// Each enabled question split: the hash of its question, and the question or why it cannot be
/// compared.
pub(super) type Questions = BTreeMap<String, (String, Result<Question, QuestionProblem>)>;
/// The address of each account.
pub(super) type Owners = BTreeMap<i64, String>;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// Read the mail of these entries first.
    Read(Vec<usize>),
    Change(Vec<Change>),
    Settled,
}

/// What happens to the derived lesson and to the note of one entry.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub entry: usize,
    pub remove: bool,
    pub put: bool,
    pub note: NoteChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoteChange {
    Keep,
    SetAside,
    Teach,
    Delete,
}

/// What the job knows about the mail of an entry, for the question of today.
enum Mail {
    /// The split is disabled, its question cannot be compared, or the choice may not teach.
    Apart,
    Forgotten,
    Unread,
    NoLesson {
        changed: bool,
    },
    Words(Features),
}

/// `entries` has the newest choice first.
pub(super) fn next(
    entries: &[Entry],
    splits: &Questions,
    owners: &Owners,
    teach_similar: bool,
) -> Step {
    let mail: Vec<_> = entries
        .iter()
        .map(|entry| mail(entry, splits, teach_similar))
        .collect();
    let inside = window(entries, &mail);
    let unread: Vec<_> = (0..entries.len())
        .filter(|&at| inside[at])
        .filter(|&at| matches!(mail[at], Mail::Unread | Mail::NoLesson { changed: true }))
        .take(PAGE)
        .collect();
    if !unread.is_empty() {
        return Step::Read(unread);
    }
    let aside = exceptions(entries, &mail, &inside, splits, owners);
    let mut changes: Vec<_> = (0..entries.len())
        .rev()
        .map(|at| {
            change(
                at,
                &entries[at],
                &mail[at],
                inside[at],
                aside[at],
                teach_similar,
            )
        })
        .filter(|change| change.remove || change.put || change.note != NoteChange::Keep)
        .collect();
    if changes.is_empty() {
        return Step::Settled;
    }
    // The sort is stable, so the oldest choice still comes first and its lesson is the oldest.
    changes.sort_by_key(|change| change.put);
    changes.truncate(PAGE);
    Step::Change(changes)
}

fn mail(entry: &Entry, splits: &Questions, teach_similar: bool) -> Mail {
    let Some((hash, Ok(_))) = splits.get(&entry.split) else {
        return Mail::Apart;
    };
    if !entry.is_saved_example() && (entry.choice.is_none() || !teach_similar) {
        return Mail::Apart;
    }
    if entry.is_forgotten() {
        return Mail::Forgotten;
    }
    let Some(note) = entry.current_note().filter(|note| note.question == *hash) else {
        return Mail::Unread;
    };
    match note.reason.as_deref() {
        None | Some(SET_ASIDE) => note
            .features
            .as_deref()
            .and_then(Features::decode)
            .map_or(Mail::Unread, Mail::Words),
        Some(word) if NO_LESSON.contains(&word) => Mail::NoLesson {
            changed: note.input != entry.dirty,
        },
        // A later version of Rail wrote this word.
        Some(_) => Mail::Unread,
    }
}

/// Which entries have a place. A saved example always has one. Then come the newest choices, and
/// only those that can teach take a place.
fn window(entries: &[Entry], mail: &[Mail]) -> Vec<bool> {
    let mut places = Places::default();
    for example in entries.iter().filter(|entry| entry.is_saved_example()) {
        places.take(example);
    }
    entries
        .iter()
        .zip(mail)
        .map(|(entry, mail)| match mail {
            Mail::Apart => false,
            _ if entry.is_saved_example() => true,
            Mail::Forgotten | Mail::NoLesson { .. } => places.is_free(entry),
            Mail::Unread | Mail::Words(_) => {
                let free = places.is_free(entry);
                if free {
                    places.take(entry);
                }
                free
            }
        })
        .collect()
}

#[derive(Default)]
struct Places<'a> {
    splits: BTreeMap<(&'a str, i64), usize>,
    accounts: BTreeMap<i64, usize>,
    all: usize,
}

impl<'a> Places<'a> {
    fn is_free(&self, entry: &'a Entry) -> bool {
        let taken = |count: Option<&usize>| count.copied().unwrap_or_default();
        taken(self.splits.get(&entry.scope())) < PER_SPLIT
            && taken(self.accounts.get(&entry.account)) < PER_ACCOUNT
            && self.all < IN_ALL
    }

    fn take(&mut self, entry: &'a Entry) {
        *self.splits.entry(entry.scope()).or_default() += 1;
        *self.accounts.entry(entry.account).or_default() += 1;
        self.all += 1;
    }
}

/// Which choices go against what the person usually does. The two choices of one move stand and
/// fall together, also when one of them contradicts a saved example.
fn exceptions(
    entries: &[Entry],
    mail: &[Mail],
    inside: &[bool],
    splits: &Questions,
    owners: &Owners,
) -> Vec<bool> {
    let mut scopes: BTreeMap<_, (Vec<_>, Vec<_>)> = BTreeMap::new();
    for (at, entry) in entries.iter().enumerate().filter(|&(at, _)| inside[at]) {
        if let (Mail::Words(features), Some(decision)) = (&mail[at], entry.decision()) {
            let (places, choices) = scopes.entry(entry.scope()).or_default();
            places.push(at);
            choices.push(personalization::Choice {
                decision,
                features: features.clone(),
                names: entry.note.as_ref().map_or(0, |note| note.names),
                explicit: entry.is_saved_example(),
            });
        }
    }
    let mut aside = vec![false; entries.len()];
    for ((split, account), (places, choices)) in scopes {
        if let Some((_, Ok(question))) = splits.get(split) {
            let owner = owners.get(&account).map_or("", String::as_str);
            for (at, against) in places.into_iter().zip(set_aside(&choices, question, owner)) {
                aside[at] = against;
            }
        }
    }
    let ended: BTreeSet<_> = entries
        .iter()
        .zip(&aside)
        .filter(|&(entry, &aside)| aside || entry.is_overruled())
        .filter_map(|(entry, _)| entry.action())
        .collect();
    entries
        .iter()
        .map(|entry| {
            !entry.is_saved_example()
                && entry.action().is_some_and(|action| ended.contains(&action))
        })
        .collect()
}

fn change(
    at: usize,
    entry: &Entry,
    mail: &Mail,
    inside: bool,
    aside: bool,
    teach_similar: bool,
) -> Change {
    let can_teach = inside && matches!(mail, Mail::Words(_));
    let teaches = can_teach && !aside && !entry.is_saved_example();
    let derived = entry.lesson.as_ref().filter(|lesson| lesson.derived);
    let remove = derived.is_some_and(|lesson| {
        !teaches || !lesson.as_noted || Some(lesson.decision) != entry.decision_of_choice()
    });
    Change {
        entry: at,
        remove,
        put: teaches && (remove || derived.is_none()),
        note: if can_teach {
            entry.note_for(aside)
        } else if entry.keeps_note(mail, inside, teach_similar) {
            NoteChange::Keep
        } else {
            NoteChange::Delete
        },
    }
}

impl Entry {
    fn scope(&self) -> (&str, i64) {
        (&self.split, self.account)
    }

    fn is_saved_example(&self) -> bool {
        self.lesson.as_ref().is_some_and(|lesson| !lesson.derived)
    }

    fn decision_of_choice(&self) -> Option<RuleDecision> {
        self.choice.as_ref().map(|choice| choice.decision)
    }

    /// The decision that teaches: the one of the saved example, or the one of the choice.
    fn decision(&self) -> Option<RuleDecision> {
        let saved = self.lesson.as_ref().filter(|lesson| !lesson.derived);
        saved
            .map(|lesson| lesson.decision)
            .or_else(|| self.decision_of_choice())
    }

    /// The person saved the opposite for this conversation and split.
    fn is_overruled(&self) -> bool {
        self.is_saved_example()
            && self
                .decision_of_choice()
                .is_some_and(|choice| self.decision() != Some(choice))
    }

    /// Both choices of one move have the same conversation and time.
    fn action(&self) -> Option<(i64, i64)> {
        self.choice.as_ref().map(|choice| (self.thread, choice.at))
    }

    /// A saved example keeps what its mail said, whatever the person chooses later for this one
    /// conversation. Each new choice reads the mail again.
    fn current_note(&self) -> Option<&super::entries::Note> {
        let revision = self.choice.as_ref().map_or(0, |choice| choice.revision);
        let stands = |revision_read| self.is_saved_example() || revision_read == revision;
        let note = self.note.as_ref()?;
        (note.own && stands(note.revision)).then_some(note)
    }

    fn is_forgotten(&self) -> bool {
        self.current_note()
            .is_some_and(|note| note.reason.as_deref() == Some(FORGOTTEN))
    }

    fn note_for(&self, aside: bool) -> NoteChange {
        let was_aside = self
            .note
            .as_ref()
            .is_some_and(|note| note.reason.as_deref() == Some(SET_ASIDE));
        match (was_aside, aside) {
            (false, true) => NoteChange::SetAside,
            (true, false) => NoteChange::Teach,
            _ => NoteChange::Keep,
        }
    }

    /// A note stays for a saved example, for a Forget mark, for a split that cannot be compared
    /// today, and inside the window.
    fn keeps_note(&self, mail: &Mail, inside: bool, teach_similar: bool) -> bool {
        self.note.is_none()
            || self.is_saved_example()
            || self.choice.is_some()
                && (self.is_forgotten() || teach_similar && (inside || matches!(mail, Mail::Apart)))
    }
}
