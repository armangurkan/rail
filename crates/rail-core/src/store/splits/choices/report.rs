//! What the choices of the person do for similar mail.

use super::entries::{self, Entry};
use super::plan::{self, Mail, Owners, Questions};
use crate::ops::splits::{SplitTeaching, SplitTeachingState as State};
use crate::splits::personalization::{self, Features, Lesson, Question, QuestionProblem};
use crate::splits::{RuleDecision, RulesRevision, SplitId, ThreadRef};
use crate::store::splits::common::{runtime, snapshot_read};
use crate::store::splits::types::{SplitStoreError, StoreResult};
use crate::store::splits::{personal, view};
use rusqlite::types::FromSql;
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};

/// What each standing choice for this conversation does. A split that is off is left out.
pub(in crate::store::splits) fn teaching(
    conn: &Connection,
    thread: &ThreadRef,
) -> StoreResult<BTreeMap<SplitId, SplitTeaching>> {
    let choices = entries::chosen(conn, thread.thread_id)?;
    let effects = effects(conn, &choices)?;
    let lessons: Vec<_> = effects
        .iter()
        .flat_map(|(_, effect)| effect.lessons.iter().copied())
        .collect();
    let filed = view::filed_by(conn, &lessons)?;
    effects
        .into_iter()
        .map(|(choice, effect)| {
            let followers = filed.iter().filter(|(split, _)| *split == choice.split);
            let teaching = SplitTeaching {
                state: effect.state,
                followers: u32::try_from(followers.count()).unwrap_or(u32::MAX),
            };
            let split = choice.split.parse();
            Ok((split.map_err(|_| SplitStoreError::InvalidInput)?, teaching))
        })
        .collect()
}

/// What the choices about conversations with a revision in `(since, through]` do together.
/// `None` without such a choice. A choice after `through` is not learned yet, and the next report
/// speaks about it.
pub(crate) fn report(
    conn: &Connection,
    since: RulesRevision,
    through: RulesRevision,
    teach_similar: bool,
) -> StoreResult<Option<SplitTeaching>> {
    snapshot_read(conn, |conn| {
        let choices = entries::chosen_between(conn, since, through)?;
        together(conn, choices, teach_similar)
    })
}

/// A Move also says "out" for the split that it leaves. The person looks at the split that the
/// mail goes to, so a choice that says "out" counts only when none says "in".
fn together(
    conn: &Connection,
    mut choices: Vec<Entry>,
    teach_similar: bool,
) -> StoreResult<Option<SplitTeaching>> {
    let says_in = |choice: &Entry| choice.decision_of_choice() == Some(RuleDecision::Include);
    if choices.iter().any(says_in) {
        choices.retain(says_in);
    }
    let (mut states, mut lessons) = (Vec::new(), Vec::new());
    for (choice, effect) in effects(conn, &choices)? {
        let teaching = SplitTeaching {
            state: effect.state,
            followers: 0,
        };
        let saved_example = choice.is_saved_example();
        states.push(teaching.with_switch(teach_similar, saved_example).state);
        lessons.extend(effect.lessons);
    }
    let Some(state) = spoken(&states) else {
        return Ok(None);
    };
    let filed = match state {
        State::Teaches | State::Trains => view::filed_by(conn, &lessons)?,
        _ => Vec::new(),
    };
    let followers: BTreeSet<_> = filed.into_iter().map(|(_, thread)| thread).collect();
    Ok(Some(SplitTeaching {
        state,
        followers: u32::try_from(followers.len()).unwrap_or(u32::MAX),
    }))
}

/// The state that speaks for several choices, the newest one first. A report is complete when no
/// choice waits. The count of an older choice says nothing about a move into a filter split.
fn spoken(states: &[State]) -> Option<State> {
    let first = |wanted: &[State]| states.iter().find(|state| wanted.contains(state)).copied();
    let newest = states.first().copied();
    first(&[State::Pending])
        .or_else(|| newest.filter(|state| *state == State::Filter))
        .or_else(|| first(&[State::Teaches, State::Trains]))
        .or(newest)
}

struct Effect {
    state: State,
    /// The mail that these lessons file follows the choice. A lesson that says "out" is negative.
    lessons: Vec<i64>,
}

fn effects<'a>(conn: &Connection, choices: &'a [Entry]) -> StoreResult<Vec<(&'a Entry, Effect)>> {
    let facts = Facts::read(conn, choices)?;
    let mut effects = Vec::new();
    // Only the list of all choices tells if the job will read a mail. It is read when needed.
    let mut places = None;
    for choice in choices {
        let (state, lessons) = match facts.says(choice) {
            Said::Nothing => continue,
            Said::State(state) => (state, Vec::new()),
            Said::Follow(state, lessons) => (state, lessons),
            Said::Unread => {
                let places = match &mut places {
                    Some(places) => places,
                    none => none.insert(places_of_all(conn, &facts.questions)?),
                };
                let read_soon = places.contains(&(choice.thread, choice.split.clone()));
                let state = if read_soon {
                    State::Pending
                } else {
                    State::Older
                };
                (state, Vec::new())
            }
        };
        effects.push((choice, Effect { state, lessons }));
    }
    Ok(effects)
}

/// The choices that the job reads or has read. Each other choice is too old.
fn places_of_all(conn: &Connection, questions: &Questions) -> StoreResult<BTreeSet<(i64, String)>> {
    let entries = entries::all(conn)?;
    let mail: Vec<_> = entries
        .iter()
        .map(|entry| plan::mail(entry, questions, true))
        .collect();
    let inside = plan::window(&entries, &mail);
    Ok(entries
        .into_iter()
        .zip(inside)
        .filter(|&(_, inside)| inside)
        .map(|(entry, _)| (entry.thread, entry.split))
        .collect())
}

/// What one choice does, as far as its own lessons and notes tell.
enum Said {
    /// The split is off.
    Nothing,
    State(State),
    /// The mail that these lessons file follows the choice.
    Follow(State, Vec<i64>),
    /// The job has not read the mail for this choice.
    Unread,
}

/// A lesson of one split and account.
struct Taught {
    thread: i64,
    /// Its number, negative when it says "out".
    signed: i64,
    /// An answer to a suggestion trains the model. Rail compares mail with each other lesson.
    answer: bool,
    lesson: Lesson,
}

struct Facts<'a> {
    questions: Questions,
    /// The enabled splits that have only a filter.
    filters: BTreeSet<String>,
    owners: Owners,
    /// Lessons file no mail before the index is ready.
    ready: bool,
    /// The accounts whose Inbox Rail must still look at.
    reviews: BTreeSet<i64>,
    /// The splits whose model has not learned from each answer yet, as `(split, account)`.
    training: BTreeSet<(String, i64)>,
    lessons: BTreeMap<(&'a str, i64), Vec<Taught>>,
}

impl<'a> Facts<'a> {
    fn read(conn: &Connection, choices: &'a [Entry]) -> StoreResult<Self> {
        let questions = entries::questions(conn)?;
        let mut lessons = BTreeMap::new();
        for scope in choices.iter().map(Entry::scope).collect::<BTreeSet<_>>() {
            if let Some((hash, Ok(_))) = questions.get(scope.0) {
                lessons.insert(scope, taught(conn, scope, hash)?);
            }
        }
        Ok(Self {
            questions,
            filters: all(
                conn,
                "SELECT id FROM split_definitions WHERE enabled=1 AND question_hash=''",
            )?,
            owners: entries::owners(conn)?,
            ready: runtime(conn)?.ready,
            reviews: all(conn, "SELECT account_id FROM split_personal_reviews")?,
            training: conn
                .prepare_cached(
                    "SELECT split_id,account_id FROM split_reward_models WHERE wanted<>active",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?,
            lessons,
        })
    }

    fn says(&self, choice: &Entry) -> Said {
        let question = match self.questions.get(&choice.split) {
            Some((_, Ok(question))) => question,
            Some((_, Err(QuestionProblem::Amount))) => return Said::State(State::Amount),
            Some((_, Err(QuestionProblem::TooLong))) => return Said::State(State::LongQuestion),
            None if self.filters.contains(&choice.split) => return Said::State(State::Filter),
            None => return Said::Nothing,
        };
        let mail = plan::mail(choice, &self.questions, true);
        if matches!(mail, Mail::Forgotten) {
            return Said::State(State::Forgotten);
        }
        if !self.ready || self.reviews.contains(&choice.account) {
            return Said::State(State::Pending);
        }
        let owner = self.owners.get(&choice.account).map_or("", String::as_str);
        let lessons = self.lessons.get(&choice.scope());
        let lessons = lessons.map_or(&[][..], Vec::as_slice);
        lesson_of(choice, lessons, question).map_or_else(
            || reason(choice, &mail).map_or(Said::Unread, Said::State),
            |own| self.lesson_says(choice, own, lessons, (question, owner)),
        )
    }

    /// What the lesson of a choice does. `lessons` are all lessons of its split and account.
    fn lesson_says(
        &self,
        choice: &Entry,
        own: &Taught,
        lessons: &[Taught],
        question: (&Question, &str),
    ) -> Said {
        if choice.decision_of_choice() != Some(own.lesson.decision) {
            return Said::State(State::SavedExample);
        }
        if own.answer
            && self
                .training
                .contains(&(choice.split.clone(), choice.account))
        {
            return Said::State(State::Pending);
        }
        let (agreeing, opposite): (Vec<_>, Vec<_>) = lessons
            .iter()
            .partition(|other| other.lesson.decision == own.lesson.decision);
        // Only the model learns from an answer, and a lesson comes before its vote.
        let contradicts = |other: &&Taught| !other.answer && applies(other, own, question);
        if !own.answer && opposite.iter().any(contradicts) {
            return Said::State(State::Disagrees);
        }
        // Rail notes one lesson or answer for a mail that it files. All that are about similar
        // mail share it. Of two lessons Rail notes the newer one, so this lesson does not cover
        // the mail of an older one.
        let is_older =
            |other: &Taught| !own.answer && !other.answer && other.signed.abs() < own.signed.abs();
        let follow = agreeing
            .into_iter()
            .filter(|other| !is_older(other) && applies(own, other, question))
            .map(|other| other.signed)
            .collect();
        let state = if own.answer {
            State::Trains
        } else {
            State::Teaches
        };
        Said::Follow(state, follow)
    }
}

fn all<T: FromSql + Ord>(conn: &Connection, statement: &str) -> StoreResult<BTreeSet<T>> {
    Ok(conn
        .prepare_cached(statement)?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// At most 128 lessons (`personal::oldest_at_capacity`).
fn taught(
    conn: &Connection,
    (split, account): (&str, i64),
    hash: &str,
) -> StoreResult<Vec<Taught>> {
    let names = personal::noted_names("?3");
    let mut statement = conn.prepare_cached(&format!(
        "SELECT e.thread_id,e.decision*e.ordinal,e.shown IS NOT NULL,e.decision,e.features,{names}
         FROM split_personal_examples e
         LEFT JOIN split_choice_notes n ON n.thread_id=e.thread_id AND n.split_id=e.split_id
         WHERE e.account_id=?1 AND e.split_id=?2"
    ))?;
    let mut rows = statement.query(params![account, split, hash])?;
    let mut lessons = Vec::new();
    while let Some(row) = rows.next()? {
        let features: Vec<u8> = row.get(4)?;
        // A lesson that this version of Rail cannot read files no mail.
        if let Some(features) = Features::decode(&features) {
            lessons.push(Taught {
                thread: row.get(0)?,
                signed: row.get(1)?,
                answer: row.get(2)?,
                lesson: Lesson {
                    decision: personal::decision(row.get(3)?)?,
                    features,
                    names: row.get(5)?,
                },
            });
        }
    }
    Ok(lessons)
}

/// The lesson that acts for a choice, or that acts against it because the person saved it.
fn lesson_of<'a>(choice: &Entry, lessons: &'a [Taught], question: &Question) -> Option<&'a Taught> {
    let own = lessons
        .iter()
        .find(|taught| taught.thread == choice.thread)?;
    let agrees = choice.decision_of_choice() == Some(own.lesson.decision);
    let stands = choice.is_saved_example() || agrees;
    // Rail compares no mail with a lesson whose names it does not know.
    let compares = own.lesson.names.is_some() || !question.has_names();
    (stands && compares).then_some(own)
}

/// Why the job made no lesson from the mail of a choice.
fn reason(choice: &Entry, mail: &Mail) -> Option<State> {
    if !matches!(mail, Mail::Words(_) | Mail::NoLesson { changed: false }) {
        return None;
    }
    match choice.note.as_ref()?.reason.as_deref()? {
        plan::SET_ASIDE => Some(State::SetAside),
        plan::NO_TEXT | plan::UNREADABLE => Some(State::NoText),
        plan::TOO_LONG => Some(State::TooLong),
        plan::OWN_MESSAGE => Some(State::OwnMessage),
        plan::TOO_SHORT => Some(State::TooShort),
        plan::NUMBER => Some(State::Number),
        _ => None,
    }
}

/// `lesson` files mail like the mail of `other`.
fn applies(lesson: &Taught, other: &Taught, (question, owner): (&Question, &str)) -> bool {
    // A lesson with unknown names files no mail, so its number is in no filing.
    let names = other.lesson.names.unwrap_or_default();
    let mail = (&other.lesson.features, names);
    personalization::speaks_for(mail, &lesson.lesson, question, owner)
}
