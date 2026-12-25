//! What the job does with each choice. Each list has the newest choice first.

use super::super::entries::{Choice, Entry, Lesson, Note};
use super::super::plan::{Change, NoteChange, Owners, Questions, Step, next};
use crate::splits::RuleDecision::{self, Exclude, Include};
use crate::splits::personalization::{Question, QuestionProblem, extract};
use crate::splits::{CanonicalInput, RawConversation, RawMessage, ThreadRef, canonical_input};
use std::sync::LazyLock;
use uuid::Uuid;

const OWNER: &str = "reader@example.test";
const KILN: &str = "kiln";
const GLAZE: &str = "glaze";
const HASH: &str = "hash-of-today";

/// A mail about a kiln.
static MAIL: LazyLock<CanonicalInput> = LazyLock::new(|| {
    let body = "The blue kiln reached cone six overnight. Collect bowls.";
    mail("Kiln report", body)
});

/// The words of that mail.
static WORDS: LazyLock<Vec<u8>> = LazyLock::new(|| extract(&MAIL).unwrap().encode());

fn mail(subject: &str, body: &str) -> CanonicalInput {
    let mail = canonical_input(&RawConversation {
        thread: ThreadRef {
            account_id: 1,
            account_address: OWNER.into(),
            thread_id: 1,
            remote_thread_id: "thread".into(),
            incarnation: Uuid::nil(),
        },
        dirty_revision: 1,
        owner: OWNER.into(),
        anchor: None,
        messages: vec![RawMessage {
            remote_id: "message".into(),
            local_id: 1,
            from_raw: "studio@b.example".into(),
            to_raw: OWNER.into(),
            cc_raw: String::new(),
            subject: subject.into(),
            date: Some(1_700_000_000),
            internal_date: 1_700_000_000_000,
            snippet: None,
            body_text: Some(body.into()),
            body_fetched: true,
            is_draft: false,
            sent_by_account: false,
        }],
    });
    mail.unwrap()
}

/// A choice about one conversation. The number is also its revision and its time.
fn chosen(thread: i64, split: &str, decision: RuleDecision) -> Entry {
    Entry {
        thread,
        account: 1,
        split: split.into(),
        dirty: 1,
        choice: Some(Choice {
            decision,
            revision: thread,
            at: thread,
        }),
        lesson: None,
        note: None,
    }
}

/// The job has read the mail.
fn read(mut entry: Entry) -> Entry {
    entry.note = Some(Note {
        own: true,
        revision: entry.choice.as_ref().map_or(0, |choice| choice.revision),
        input: entry.dirty,
        question: HASH.into(),
        reason: None,
        names: 0,
        features: Some(WORDS.clone()),
    });
    entry
}

fn reason(mut entry: Entry, word: &str) -> Entry {
    if entry.note.is_none() {
        entry = read(entry);
    }
    let note = entry.note.as_mut().unwrap();
    note.reason = Some(word.into());
    if word != "set_aside" {
        note.features = None;
    }
    entry
}

/// The job has read the mail and written a lesson.
fn taught(entry: Entry) -> Entry {
    let mut entry = read(entry);
    entry.lesson = Some(Lesson {
        decision: entry.choice.as_ref().unwrap().decision,
        derived: true,
        as_noted: true,
    });
    entry
}

/// The person saved this conversation as an example.
fn saved(mut entry: Entry, decision: RuleDecision) -> Entry {
    entry.lesson = Some(Lesson {
        decision,
        derived: false,
        as_noted: false,
    });
    entry
}

/// Undo, or a reset: the choice does not stand any more.
fn without_choice(mut entry: Entry) -> Entry {
    entry.choice = None;
    entry
}

fn questions(splits: &[&str]) -> Questions {
    let question = || Question::of("Kiln mail");
    splits
        .iter()
        .map(|split| ((*split).into(), (HASH.into(), question())))
        .collect()
}

fn owners() -> Owners {
    (1..=5).map(|account| (account, OWNER.into())).collect()
}

fn step(entries: &[Entry]) -> Step {
    next(entries, &questions(&[KILN, GLAZE]), &owners(), true)
}

fn with_switch_off(entries: &[Entry]) -> Step {
    next(entries, &questions(&[KILN, GLAZE]), &owners(), false)
}

const NOTHING: Change = Change {
    entry: 0,
    remove: false,
    put: false,
    note: NoteChange::Keep,
};

fn put(entry: usize) -> Change {
    Change {
        entry,
        put: true,
        ..NOTHING
    }
}

fn remove(entry: usize, note: NoteChange) -> Change {
    Change {
        entry,
        remove: true,
        note,
        ..NOTHING
    }
}

fn note(entry: usize, note: NoteChange) -> Change {
    Change {
        entry,
        note,
        ..NOTHING
    }
}

#[test]
fn a_new_choice_is_read_and_then_taught() {
    let new = || chosen(1, KILN, Include);
    assert_eq!(step(&[new()]), Step::Read(vec![0]));
    assert_eq!(step(&[read(new())]), Step::Change(vec![put(0)]));
    assert_eq!(step(&[taught(new())]), Step::Settled);
}

#[test]
fn the_oldest_choice_gets_the_first_lesson() {
    let entries: Vec<_> = (1..=20)
        .rev()
        .map(|thread| read(chosen(thread, KILN, Include)))
        .collect();
    let oldest = (4..20).rev().map(put).collect();
    assert_eq!(step(&entries), Step::Change(oldest), "one page");
}

#[test]
fn a_page_reads_the_newest_choices_first() {
    let entries: Vec<_> = (1..=20)
        .rev()
        .map(|thread| chosen(thread, KILN, Include))
        .collect();
    assert_eq!(step(&entries), Step::Read((0..16).collect()));
}

#[test]
fn lessons_leave_before_new_ones_come() {
    let entries = [
        without_choice(taught(chosen(3, KILN, Include))),
        read(chosen(2, KILN, Include)),
        without_choice(taught(chosen(1, KILN, Include))),
    ];
    let wanted = vec![
        remove(2, NoteChange::Delete),
        remove(0, NoteChange::Delete),
        put(1),
    ];
    assert_eq!(step(&entries), Step::Change(wanted));
}

#[test]
fn a_lesson_follows_the_decision_and_the_words_of_its_choice() {
    let replaced = Change {
        remove: true,
        ..put(0)
    };
    let mut other_decision = taught(chosen(1, KILN, Include));
    other_decision.lesson.as_mut().unwrap().decision = Exclude;
    let mut other_words = taught(chosen(1, KILN, Include));
    other_words.lesson.as_mut().unwrap().as_noted = false;
    for entry in [other_decision, other_words] {
        assert_eq!(step(&[entry]), Step::Change(vec![Change { ..replaced }]));
    }
}

#[test]
fn mail_is_read_again_when_the_choice_or_the_question_changes() {
    let mut newer_choice = taught(chosen(1, KILN, Include));
    newer_choice.choice.as_mut().unwrap().revision = 7;
    let mut other_question = taught(chosen(1, KILN, Include));
    other_question.note.as_mut().unwrap().question = "hash-of-yesterday".into();
    let mut no_words = read(chosen(1, KILN, Include));
    no_words.note.as_mut().unwrap().features = Some(vec![1]);
    for entry in [newer_choice, other_question, no_words] {
        assert_eq!(step(&[entry]), Step::Read(vec![0]));
    }
    let mut new_mail = taught(chosen(1, KILN, Include));
    new_mail.dirty = 2;
    assert_eq!(step(&[new_mail]), Step::Settled, "a lesson keeps its words");
}

#[test]
fn mail_that_cannot_teach_is_read_again_when_it_changes() {
    for word in [
        "unreadable",
        "no_text",
        "too_long",
        "own_message",
        "too_short",
        "number",
    ] {
        let mut entry = reason(chosen(1, KILN, Include), word);
        assert_eq!(step(&[entry]), Step::Settled, "{word}");
        entry = reason(taught(chosen(1, KILN, Include)), word);
        let wanted = vec![remove(0, NoteChange::Keep)];
        assert_eq!(step(&[entry]), Step::Change(wanted), "{word}");
        entry = reason(chosen(1, KILN, Include), word);
        entry.dirty = 2;
        assert_eq!(step(&[entry]), Step::Read(vec![0]), "{word}");
    }
}

#[test]
fn a_note_of_another_version_is_read_again() {
    let entry = reason(chosen(1, KILN, Include), "a word of tomorrow");
    assert_eq!(step(&[entry]), Step::Read(vec![0]));
}

#[test]
fn a_choice_without_text_takes_no_place() {
    let mut entries: Vec<_> = (200..205)
        .map(|thread| reason(chosen(thread, KILN, Include), "no_text"))
        .collect();
    entries.extend((1..=128).rev().map(|t| taught(chosen(t, KILN, Include))));
    assert_eq!(step(&entries), Step::Settled);
}

#[test]
fn a_busy_split_takes_no_places_of_another_split() {
    let busy = (1_000..1_600).map(|t| {
        let entry = chosen(t, KILN, Include);
        if t < 1_128 { taught(entry) } else { entry }
    });
    let mut entries: Vec<_> = busy.collect();
    entries.extend((1..=50).rev().map(|t| taught(chosen(t, GLAZE, Include))));
    assert_eq!(step(&entries), Step::Settled);
}

/// `count` taught choices, all newer than the choice 1, spread over splits of 128 choices each.
fn full(count: i64, account_of: fn(i64) -> i64) -> (Vec<Entry>, Vec<String>) {
    let mut entries: Vec<_> = (0..count)
        .map(|n| {
            let mut entry = taught(chosen(10_000 - n, &format!("split-{}", n / 128), Include));
            entry.account = account_of(n);
            entry
        })
        .collect();
    let last = format!("split-{}", (count - 1) / 128);
    entries.push(taught(chosen(1, &last, Include)));
    let splits = (0..=count / 128).map(|n| format!("split-{n}")).collect();
    (entries, splits)
}

#[test]
fn the_window_ends_at_128_for_a_split_512_for_an_account_and_2048_in_all() {
    let run = |entries: &[Entry], splits: &[String]| {
        let splits: Vec<_> = splits.iter().map(String::as_str).collect();
        next(entries, &questions(&splits), &owners(), true)
    };
    let leaves = |entry| Step::Change(vec![remove(entry, NoteChange::Delete)]);

    let (entries, splits) = full(127, |_| 1);
    assert_eq!(run(&entries, &splits), Step::Settled, "128 for a split");
    let (entries, splits) = full(128, |_| 1);
    assert_eq!(run(&entries, &splits), leaves(128), "129 for a split");

    let (mut entries, splits) = full(512, |_| 1);
    entries[512].split = "split-4".into();
    assert_eq!(run(&entries, &splits), leaves(512), "513 for an account");
    entries.remove(511);
    assert_eq!(run(&entries, &splits), Step::Settled, "512 for an account");

    let (mut entries, splits) = full(2_048, |n| 1 + n / 512);
    entries[2_048].split = "split-16".into();
    entries[2_048].account = 5;
    assert_eq!(run(&entries, &splits), leaves(2_048), "2049 in all");
    entries.remove(2_047);
    assert_eq!(run(&entries, &splits), Step::Settled, "2048 in all");
}

#[test]
fn saved_examples_keep_their_places_in_a_full_window() {
    let examples = |count: i64, split: &'static str| {
        (1..=count)
            .rev()
            .map(move |t| read(saved(chosen(t, split, Include), Include)))
    };
    let newer = |count: i64| (0..count).map(|n| taught(chosen(1_000 - n, KILN, Include)));
    let lessons_that_leave = |entries: &[Entry]| match step(entries) {
        Step::Change(changes) => changes.iter().map(|change| change.entry).collect(),
        Step::Settled => Vec::new(),
        Step::Read(_) => panic!("each mail was read"),
    };
    let entries: Vec<_> = newer(28).chain(examples(100, KILN)).collect();
    assert!(lessons_that_leave(&entries).is_empty(), "100 + 28");
    let entries: Vec<_> = newer(29).chain(examples(100, KILN)).collect();
    assert_eq!(lessons_that_leave(&entries), [28], "100 + 29");
    let entries: Vec<_> = newer(1).chain(examples(128, KILN)).collect();
    assert_eq!(lessons_that_leave(&entries), [0], "128 saved examples");
    let elsewhere = examples(512, "no question to compare");
    let entries: Vec<_> = newer(1).chain(elsewhere).collect();
    assert_eq!(lessons_that_leave(&entries), [0], "the account is full");
}

/// Another choice about this one conversation says nothing about similar mail.
#[test]
fn a_saved_example_is_not_read_again_for_another_choice() {
    let example = |decision| read(saved(chosen(1, KILN, decision), Include));
    for decision in [Include, Exclude] {
        let mut newer_choice = example(decision);
        newer_choice.choice.as_mut().unwrap().revision = 7;
        assert_eq!(step(&[newer_choice]), Step::Settled);
    }
    assert_eq!(step(&[without_choice(example(Include))]), Step::Settled);
}

#[test]
fn a_note_counts_only_for_what_it_was_read_for() {
    let older_example = read(saved(chosen(1, KILN, Include), Include));
    let example_that_left = read(chosen(1, KILN, Include));
    let forget_before_it = saved(reason(chosen(1, KILN, Include), "forgotten"), Include);
    for mut entry in [older_example, example_that_left, forget_before_it] {
        entry.note.as_mut().unwrap().own = false;
        assert_eq!(step(&[entry]), Step::Read(vec![0]));
    }
}

#[test]
fn a_choice_that_ends_takes_its_lesson_and_its_note_away() {
    let gone = Step::Change(vec![remove(0, NoteChange::Delete)]);
    assert_eq!(
        step(&[without_choice(taught(chosen(1, KILN, Include)))]),
        gone
    );
    let gone = Step::Change(vec![note(0, NoteChange::Delete)]);
    for word in ["no_text", "forgotten"] {
        let read_for_it = without_choice(reason(chosen(1, KILN, Include), word));
        let read_without_it = reason(without_choice(chosen(1, KILN, Include)), word);
        assert_eq!(step(&[read_for_it]), gone, "{word}");
        assert_eq!(step(&[read_without_it]), gone, "{word}");
    }
    let example = read(saved(without_choice(chosen(1, KILN, Include)), Include));
    assert_eq!(step(&[example]), Step::Settled, "a saved example stays");
}

#[test]
fn a_forgotten_choice_teaches_nothing() {
    let forgotten = || reason(chosen(1, KILN, Include), "forgotten");
    assert_eq!(step(&[forgotten()]), Step::Settled);
    let mut after_an_edit = forgotten();
    after_an_edit.note.as_mut().unwrap().question = "hash-of-yesterday".into();
    after_an_edit.dirty = 2;
    assert_eq!(step(&[after_an_edit]), Step::Settled, "and after an edit");
    let mut again = forgotten();
    again.choice.as_mut().unwrap().revision = 7;
    assert_eq!(
        step(&[again]),
        Step::Read(vec![0]),
        "the person chose again"
    );
    let ended = without_choice(forgotten());
    let gone = Step::Change(vec![note(0, NoteChange::Delete)]);
    assert_eq!(step(&[ended]), gone);
}

/// Four conversations of one kind stand in the split of the kiln.
fn habit() -> impl Iterator<Item = Entry> {
    (1..=4)
        .rev()
        .map(|thread| taught(chosen(thread, KILN, Include)))
}

/// Conversation 9 leaves the split of the kiln and enters the one of the glaze.
fn moved() -> [Entry; 2] {
    [Exclude, Include].map(|decision| {
        let split = if decision == Exclude { KILN } else { GLAZE };
        let mut entry = read(chosen(9, split, decision));
        entry.choice.as_mut().unwrap().at = 70;
        entry
    })
}

#[test]
fn both_choices_of_a_move_are_set_aside_together() {
    let [source, destination] = moved();
    let entries: Vec<_> = [source, destination].into_iter().chain(habit()).collect();
    let aside = |entry| note(entry, NoteChange::SetAside);
    assert_eq!(step(&entries), Step::Change(vec![aside(1), aside(0)]));

    let [source, destination] = moved();
    let destination = saved(destination, Include);
    let entries: Vec<_> = [source, destination].into_iter().chain(habit()).collect();
    assert_eq!(
        step(&entries),
        Step::Change(vec![aside(0)]),
        "a saved example"
    );

    let [source, mut destination] = moved();
    destination.choice.as_mut().unwrap().at = 71;
    let entries: Vec<_> = [source, destination].into_iter().chain(habit()).collect();
    let wanted = vec![aside(0), put(1)];
    assert_eq!(step(&entries), Step::Change(wanted), "two separate choices");

    let entries: Vec<_> = moved()
        .map(|entry| reason(entry, "set_aside"))
        .into_iter()
        .chain(habit())
        .collect();
    assert_eq!(step(&entries), Step::Settled);
}

#[test]
fn a_lesson_that_goes_against_a_newer_habit_leaves() {
    let old = taught(chosen(0, KILN, Exclude));
    let entries: Vec<_> = habit().chain([old]).collect();
    let wanted = vec![remove(4, NoteChange::SetAside)];
    assert_eq!(step(&entries), Step::Change(wanted));
}

/// One saved example has as many votes as four plain choices.
#[test]
fn a_saved_example_turns_a_habit_at_once() {
    let example = read(saved(chosen(9, KILN, Exclude), Exclude));
    let entries: Vec<_> = [example].into_iter().chain(habit()).collect();
    let wanted = [4, 3, 2, 1].map(|entry| remove(entry, NoteChange::SetAside));
    assert_eq!(step(&entries), Step::Change(wanted.into()));
}

/// The four choices are about mail of a studio that the question names.
#[test]
fn a_habit_about_a_name_says_nothing_about_other_senders() {
    let question = Question::of("Kiln mail from studio@b.example").unwrap();
    let seen = question.seen_in(&MAIL);
    let of_the_studio = |mut entry: Entry| {
        entry.note.as_mut().unwrap().names = seen;
        entry
    };
    let mut splits = questions(&[KILN]);
    splits.get_mut(KILN).unwrap().1 = Ok(question);
    let new = || read(chosen(9, KILN, Exclude));
    let exception = note(0, NoteChange::SetAside);
    for (new, wanted) in [(of_the_studio(new()), exception), (new(), put(0))] {
        let habit = habit().map(of_the_studio);
        let entries: Vec<_> = [new].into_iter().chain(habit).collect();
        let step = next(&entries, &splits, &owners(), true);
        assert_eq!(step, Step::Change(vec![wanted]));
    }
}

/// Newer choices about other mail push the oldest of the four out of the 128 places.
#[test]
fn a_choice_outside_the_window_has_no_vote() {
    let parcel = mail(
        "Order shipped",
        "The parcel with your brushes left our store today.",
    );
    let words = extract(&parcel).unwrap().encode();
    let about_a_parcel = |thread| {
        let mut entry = taught(chosen(thread, KILN, Include));
        entry.note.as_mut().unwrap().features = Some(words.clone());
        entry
    };
    let change_of_the_newest = |parcels: i64| {
        let newest = read(chosen(900, KILN, Exclude));
        let parcels = (100..100 + parcels).rev().map(about_a_parcel);
        let entries: Vec<_> = [newest].into_iter().chain(parcels).chain(habit()).collect();
        let Step::Change(changes) = step(&entries) else {
            panic!("the newest choice is still to be taught")
        };
        changes.into_iter().find(|change| change.entry == 0)
    };
    assert_eq!(
        change_of_the_newest(123),
        Some(note(0, NoteChange::SetAside))
    );
    assert_eq!(change_of_the_newest(124), Some(put(0)));
}

#[test]
fn a_choice_teaches_again_when_the_habit_changes() {
    let entry = reason(chosen(9, KILN, Exclude), "set_aside");
    let wanted = Change {
        put: true,
        note: NoteChange::Teach,
        ..NOTHING
    };
    assert_eq!(step(&[entry]), Step::Change(vec![wanted]));
}

#[test]
fn a_saved_example_stays_whatever_a_plain_choice_says() {
    for decision in [Include, Exclude] {
        let example = || read(saved(chosen(1, KILN, decision), Include));
        assert_eq!(step(&[example()]), Step::Settled);
        assert_eq!(with_switch_off(&[example()]), Step::Settled);
        let mut splits = questions(&[KILN]);
        splits.get_mut(KILN).unwrap().1 = Err(QuestionProblem::Amount);
        let silent = next(&[example()], &splits, &owners(), true);
        assert_eq!(silent, Step::Settled);
        let disabled = next(&[example()], &questions(&[]), &owners(), true);
        assert_eq!(disabled, Step::Settled);
    }
    let set_aside_before = reason(saved(chosen(1, KILN, Include), Include), "set_aside");
    let wanted = vec![note(0, NoteChange::Teach)];
    assert_eq!(step(&[set_aside_before]), Step::Change(wanted));
}

#[test]
fn a_choice_against_a_saved_example_teaches_nothing() {
    let [source, destination] = moved();
    let entries = [saved(source, Include), destination];
    let wanted = vec![note(1, NoteChange::SetAside)];
    assert_eq!(
        step(&entries),
        Step::Change(wanted),
        "nor does its other half"
    );
}

#[test]
fn the_switch_leaves_only_saved_examples_and_forget_marks() {
    let entries = [
        taught(chosen(5, KILN, Include)),
        reason(chosen(4, KILN, Include), "forgotten"),
        read(saved(chosen(3, KILN, Include), Include)),
        saved(chosen(2, KILN, Include), Include),
        chosen(1, KILN, Include),
    ];
    assert_eq!(
        with_switch_off(&entries),
        Step::Read(vec![3]),
        "a saved example needs its note"
    );
    let wanted = vec![remove(0, NoteChange::Delete)];
    assert_eq!(with_switch_off(&entries[..3]), Step::Change(wanted));
}

/// It has no place in the window, so its notes would come on top of the limit.
#[test]
fn a_split_that_cannot_be_compared_keeps_only_its_forget_marks() {
    let mut splits = questions(&[KILN]);
    splits.get_mut(KILN).unwrap().1 = Err(QuestionProblem::Amount);
    for splits in [splits, questions(&[])] {
        let entries = [
            taught(chosen(4, KILN, Include)),
            read(chosen(3, KILN, Include)),
            reason(chosen(2, KILN, Include), "forgotten"),
            chosen(1, KILN, Include),
        ];
        let wanted = vec![note(1, NoteChange::Delete), remove(0, NoteChange::Delete)];
        let step = next(&entries, &splits, &owners(), true);
        assert_eq!(step, Step::Change(wanted));
    }
}
