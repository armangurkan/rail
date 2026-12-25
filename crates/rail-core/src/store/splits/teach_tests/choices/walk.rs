//! Random actions in a random order. The job must always come to an end, and then the lessons
//! must match the choices.

use super::paths::answer_together;
use super::*;
use crate::ops::splits::SplitTeachBulkUndoRequest;
use crate::store::splits::types::{SplitStoreError, StoreResult};
use rusqlite::Transaction;

const CONVERSATIONS: u64 = 8;
const NEWS: &str = "Read our latest articles and attend our webinar about the new season.";

/// Gives the same numbers in each run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        const FACTOR: u64 = 6_364_136_223_846_793_005;
        const STEP: u64 = 1_442_695_040_888_963_407;
        self.0 = self.0.wrapping_mul(FACTOR).wrapping_add(STEP);
        (self.0 >> 33) % sides
    }

    fn conversation(&mut self) -> i64 {
        i64::try_from(self.roll(CONVERSATIONS)).unwrap() + 1
    }

    fn decision(&mut self) -> RuleDecision {
        [Include, Exclude][usize::from(self.roll(3) == 0)]
    }
}

/// What an Undo needs to take the last action back.
enum Last {
    Answer(SplitTeachUndoRequest),
    Rules(UndoToken),
    Group(SplitTeachBulkUndoRequest),
}

struct Walk {
    db: Connection,
    config: SplitSnapshot,
    dice: Dice,
    last: Option<Last>,
    now: i64,
    /// The number of requests that changed something, and of those that Rail refused.
    done: (usize, usize),
}

impl Walk {
    fn new(seed: u64) -> Self {
        let (mut db, config) = fixture();
        for id in 3..=8 {
            arrive(&mut db, (id - 1) % 2 + 1, id, "Pager alert", ALERT);
        }
        let mut walk = Self {
            db,
            config,
            dice: Dice(seed),
            last: None,
            now: NOW,
            done: (0, 0),
        };
        for id in 1..=8 {
            walk.receive(id);
        }
        walk
    }

    /// Another text for a conversation, or a mail without a text.
    fn receive(&mut self, id: i64) {
        let text = ["Pager alert", "Community newsletter", "Photo"];
        let choice = usize::try_from(self.dice.roll(3)).unwrap();
        contents(&self.db, id, text[choice], [ALERT, NEWS, ""][choice]);
        write(&mut self.db, |tx| {
            mark_dirty(tx, &[id], DirtyReason::Semantic)
        });
    }

    /// Rail can refuse a request, for example a lesson about a mail without a text.
    fn request<T>(&mut self, action: impl Fn(&Transaction<'_>) -> StoreResult<T>) -> Option<T> {
        let tx = self.db.transaction().unwrap();
        match action(&tx) {
            Ok(answer) => {
                tx.commit().unwrap();
                self.done.0 += 1;
                Some(answer)
            }
            Err(
                SplitStoreError::Conflict
                | SplitStoreError::UndoConflict
                | SplitStoreError::InvalidInput,
            ) => {
                self.done.1 += 1;
                None
            }
            Err(error) => panic!("{error}"),
        }
    }

    fn answer(&mut self, learn_similar: bool, forget_example: bool) {
        let (id, decision, now) = (self.dice.conversation(), self.dice.decision(), self.now);
        let read = read_request(&self.db, &self.config, id);
        let authority = teach_read(&self.db, &read).unwrap();
        let answer = SplitTeachApplyRequest {
            decision,
            learn_similar,
            forget_example,
            ..choice(&authority, self.config.definitions[0].id)
        };
        let saved = self.request(|tx| rules::teach_apply(tx, &answer, now));
        if let Some(saved) = saved {
            self.last = Some(Last::Answer(undo_choice(&answer, &saved)));
        }
    }

    fn clear(&mut self) {
        let of = (
            self.dice.conversation(),
            usize::from(self.dice.roll(3) == 0),
        );
        let token = reset_at(&mut self.db, &self.config, of, self.now);
        self.last = Some(Last::Rules(token));
    }

    /// Moves a conversation from the first split to the second, or does one half of it.
    fn file(&mut self) {
        let (id, now) = (self.dice.conversation(), self.now);
        let mut change = request(&self.db, &self.config, &[id]);
        match self.dice.roll(3) {
            0 => change.source_split_id = None,
            1 => change.destination_split_id = None,
            _ => {}
        }
        if let Some(filed) = self.request(|tx| route(tx, &change, now)) {
            self.last = Some(Last::Rules(filed.undo_token));
        }
    }

    fn answer_group(&mut self) {
        let answer = self.dice.decision();
        let group = answer_together(&mut self.db, &self.config, answer, self.now);
        self.last = Some(Last::Group(group));
    }

    /// Takes the last action back. Rail refuses this when something else has changed since.
    fn take_back(&mut self) -> bool {
        let now = self.now;
        let undone = match self.last.take() {
            None => None,
            Some(Last::Answer(answer)) => self.request(|tx| rules::teach_undo(tx, &answer, now)),
            Some(Last::Rules(token)) => self.request(|tx| undo(tx, token, now)),
            Some(Last::Group(group)) => {
                prepare_bulk_undo(&self.db, &group).ok().and_then(|proof| {
                    self.request(|tx| rules::teach_bulk_undo(tx, &group, &proof, now))
                })
            }
        };
        undone.is_some()
    }

    /// Somebody answers in a conversation.
    fn reply(&mut self) {
        let (thread, message) = (self.dice.conversation(), 100 + self.now - NOW);
        let body = [ALERT, NEWS, "Ok"][usize::try_from(self.dice.roll(3)).unwrap()];
        reply(
            &mut self.db,
            thread,
            message,
            "other@example.test",
            self.now,
            body,
        );
    }

    fn act(&mut self) {
        self.now += 1;
        match self.dice.roll(15) {
            0..=9 => {
                self.choose();
            }
            10 | 11 => {
                self.take_back();
            }
            12 => {
                let id = self.dice.conversation();
                self.receive(id);
            }
            13 => self.reply(),
            _ => self.config.teach_similar = !self.config.teach_similar,
        }
    }

    /// One of the actions that an Undo can take back.
    fn choose(&mut self) -> &'static str {
        match self.dice.roll(10) {
            0..=3 => {
                self.answer(false, false);
                "an answer"
            }
            4 => {
                self.clear();
                "a reset"
            }
            5 => {
                self.answer(true, false);
                "a saved example"
            }
            6 => {
                self.answer(false, true);
                "a Forget"
            }
            7 | 8 => {
                self.file();
                "a Move"
            }
            _ => {
                self.answer_group();
                "a group"
            }
        }
    }

    /// The choices with their times, what the job noted, and the lessons.
    fn picture(&self) -> Vec<String> {
        self.db
            .prepare(
                "SELECT json_array('choice',thread_id,split_id,decision,updated_at)
                    FROM split_rules WHERE decision<>'cleared'
                 UNION ALL SELECT json_array('note',thread_id,split_id,reason,names,hex(features),
                    example>0) FROM split_choice_notes
                 UNION ALL SELECT json_array('lesson',thread_id,split_id,decision,shown,fact,
                    hex(features)) FROM split_personal_examples ORDER BY 1",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The lessons that the person gave with **Teach similar mail**. The job must not touch them.
    fn given(&self) -> Vec<(i64, String, i64, i64, String)> {
        self.db
            .prepare(
                "SELECT thread_id,split_id,ordinal,decision,hex(features)
                 FROM split_personal_examples WHERE fact IS NOT 'choice' ORDER BY ordinal",
            )
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The worker comes: not yet, for one page, or for all of them.
    fn work(&mut self) {
        let given = self.given();
        match self.dice.roll(3) {
            0 => return,
            1 => {
                if let Some(page) = next_page(&self.db, &self.config) {
                    write(&mut self.db, |tx| choices::apply_page(tx, &page));
                }
            }
            _ => {
                teach_choices(&mut self.db, &self.config);
                self.check();
                review(&mut self.db);
            }
        }
        assert_eq!(self.given(), given);
    }

    /// What must be true when the job has nothing left to do.
    fn check(&self) {
        let faults = [
            (
                "a choice without a lesson and without a reason",
                "?1 AND r.decision IN('include','exclude') AND e.thread_id IS NULL
                    AND n.reason IS NULL",
            ),
            (
                "a lesson that is not for its choice",
                "e.fact='choice' AND r.decision IS NOT iif(e.decision=1,'include','exclude')",
            ),
            (
                "a lesson although its choice has a reason against it",
                "e.fact='choice' AND n.reason IS NOT NULL",
            ),
            (
                "a lesson with other words than its note",
                "e.fact='choice' AND n.features IS NOT e.features",
            ),
            ("a lesson with the switch off", "NOT ?1 AND e.fact='choice'"),
            (
                "a saved example without a note of its own",
                "e.ordinal>0 AND e.fact IS NOT 'choice' AND n.example IS NOT e.ordinal",
            ),
            (
                "a choice with the note of a saved example",
                "(e.ordinal IS NULL OR e.fact='choice') AND n.example>0",
            ),
        ];
        for (fault, condition) in faults {
            let sql = format!(
                "SELECT count(*) FROM split_definitions d CROSS JOIN threads t
                 LEFT JOIN split_rules r ON r.thread_id=t.id AND r.split_id=d.id
                    AND r.scope='conversation'
                 LEFT JOIN split_personal_examples e ON e.thread_id=t.id AND e.split_id=d.id
                 LEFT JOIN split_choice_notes n ON n.thread_id=t.id AND n.split_id=d.id
                 WHERE ?1 IS NOT NULL AND {condition}"
            );
            let on = self.config.teach_similar;
            let found: i64 = self.db.query_row(&sql, [on], |row| row.get(0)).unwrap();
            assert_eq!(found, 0, "{fault}");
        }
    }
}

/// An edit of the question or a newer Rail makes the job read all mail again, at any time later.
#[test]
fn a_second_reading_gives_the_same_lessons() {
    for seed in 0..6 {
        let mut walk = Walk::new(seed);
        for _ in 0..60 {
            walk.now += 1;
            match walk.dice.roll(4) {
                0 => walk.answer(false, false),
                1 => walk.reply(),
                2 => {
                    walk.take_back();
                }
                _ => {
                    teach_choices(&mut walk.db, &walk.config);
                }
            }
        }
        teach_choices(&mut walk.db, &walk.config);
        let before = (notes(&walk.db), saved(&walk.db));
        assert!(!before.1.is_empty());
        walk.db
            .execute("DELETE FROM split_choice_notes", [])
            .unwrap();
        teach_choices(&mut walk.db, &walk.config);
        assert_eq!((notes(&walk.db), saved(&walk.db)), before);
    }
}

/// An action and its Undo change nothing, whatever the person did before. Only the text of each
/// mail must stay the same.
#[test]
fn an_undo_leaves_no_trace() {
    for seed in 0..6 {
        let mut walk = Walk::new(seed);
        let mut undone = 0;
        for _ in 0..100 {
            walk.now += 1;
            match walk.dice.roll(8) {
                0 | 1 => walk.reply(),
                2 => walk.config.teach_similar = !walk.config.teach_similar,
                _ => {
                    walk.choose();
                }
            }
            teach_choices(&mut walk.db, &walk.config);
            let before = walk.picture();
            walk.now += 1;
            walk.last = None;
            let action = walk.choose();
            if walk.dice.roll(2) == 0 {
                teach_choices(&mut walk.db, &walk.config);
            }
            walk.now += 1;
            if walk.take_back() {
                undone += 1;
                teach_choices(&mut walk.db, &walk.config);
                let after = walk.picture();
                let gone: Vec<_> = before.iter().filter(|line| !after.contains(line)).collect();
                let new: Vec<_> = after.iter().filter(|line| !before.contains(line)).collect();
                assert!(
                    gone.is_empty() && new.is_empty(),
                    "{action}: {gone:#?} -> {new:#?}"
                );
            }
        }
        assert!(undone > 60, "{undone}");
    }
}

#[test]
fn the_job_always_ends_and_the_lessons_match_the_choices() {
    for seed in 0..6 {
        let mut walk = Walk::new(seed);
        for _ in 0..100 {
            walk.act();
            walk.work();
        }
        let (changed, refused) = walk.done;
        assert!(
            changed > 2 * refused,
            "{changed} changes, {refused} refused"
        );
        for id in 1..=8 {
            for place in 0..2 {
                reset_at(&mut walk.db, &walk.config, (id, place), walk.now);
            }
        }
        teach_choices(&mut walk.db, &walk.config);
        walk.check();
        let left = lessons(&walk.db, &walk.config);
        assert!(left.iter().all(|(.., from_choice)| !from_choice));
    }
}
