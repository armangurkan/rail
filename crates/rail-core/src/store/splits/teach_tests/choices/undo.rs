//! An Undo brings back the choices that stood before, each with its time and its place.

use super::job::similar_mail;
use super::later_mail::{BILLING, words};
use super::paths::answer_together;
use super::*;
use crate::ops::splits::SplitRouteRequest;

/// Each choice that stands, with the time at which the person made it.
fn standing(db: &Connection) -> Vec<(i64, String, i64)> {
    db.prepare(
        "SELECT thread_id,decision,updated_at FROM split_rules
            WHERE decision<>'cleared' ORDER BY thread_id,split_id",
    )
    .unwrap()
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// What a person can do with a conversation that has a choice, and then take back.
#[derive(Clone, Copy, Debug)]
enum Way {
    Answer,
    Move,
    Group,
    Reset,
    Example,
    Forget,
}

const WAYS: [Way; 6] = [
    Way::Answer,
    Way::Move,
    Way::Group,
    Way::Reset,
    Way::Example,
    Way::Forget,
];

/// Changes the choice about conversation 1 and takes the change back. `between` works with the
/// store before the Undo.
fn change_and_undo(
    way: Way,
    db: &mut Connection,
    config: &SplitSnapshot,
    between: impl FnOnce(&mut Connection),
) {
    let (now, later) = (NOW + 120, NOW + 124);
    let answer = match way {
        Way::Answer => save_at(db, config, 1, Exclude, false, false, now),
        Way::Example => save_at(db, config, 1, Include, true, false, now),
        Way::Forget => save_at(db, config, 1, Include, false, true, now),
        Way::Group => {
            let answer = answer_together(db, config, Exclude, now);
            between(db);
            restore_together_at(db, &answer, later);
            return;
        }
        Way::Move | Way::Reset => {
            let token = if let Way::Move = way {
                let change = request(db, config, &[1]);
                write(db, |tx| route(tx, &change, now)).undo_token
            } else {
                reset_at(db, config, (1, 0), now)
            };
            between(db);
            write(db, |tx| undo(tx, token, later));
            return;
        }
    };
    between(db);
    write(db, |tx| rules::teach_undo(tx, &answer, later));
}

/// The choice that stands again is the old one, so it is still about the old mail.
#[test]
fn an_undo_gives_a_choice_its_time_back() {
    for way in WAYS {
        let (mut db, config) = readable();
        choose(&mut db, &config, 1, Include);
        teach_choices(&mut db, &config);
        let before = (words(&db), standing(&db));
        reply(&mut db, 1, 100, "other@example.test", NOW + 80, BILLING);
        change_and_undo(way, &mut db, &config, |_| {});
        teach_choices(&mut db, &config);
        assert_eq!((words(&db), standing(&db)), before, "{way:?}");
    }
}

/// An older Rail stored no time with the choice that it replaced, and it knew no Forget for a
/// choice. A Forget changes no choice.
#[test]
fn an_undo_that_an_older_rail_stored_has_the_time_of_the_undo() {
    for way in WAYS {
        let (mut db, config) = readable();
        choose(&mut db, &config, 1, Include);
        change_and_undo(way, &mut db, &config, |db| {
            db.execute_batch(
                "UPDATE split_undo SET before_json=json_remove(before_json,
                    '$.before.previous_at','$[0].previous_at','$[1].previous_at',
                    '$.before.previous_forgotten','$[0].previous_forgotten',
                    '$[1].previous_forgotten');
                 UPDATE split_bulk_teach_undo
                    SET before_json=json_remove(before_json,'$.times','$.forgotten');",
            )
            .unwrap();
        });
        let at = if let Way::Forget = way { 20 } else { 124 };
        let undone = (1, "include".to_owned(), NOW + at);
        assert_eq!(standing(&db), [undone], "{way:?}");
    }
}

fn forget(db: &mut Connection, config: &SplitSnapshot, id: i64) {
    save(db, config, id, Include, false, true);
}

/// A Forget belongs to the choice, so it comes back with the choice.
#[test]
fn an_undo_brings_a_forget_back() {
    for way in WAYS {
        for job_runs in [false, true] {
            let (mut db, config) = readable();
            choose(&mut db, &config, 1, Include);
            forget(&mut db, &config, 1);
            teach_choices(&mut db, &config);
            change_and_undo(way, &mut db, &config, |db| {
                if job_runs {
                    teach_choices(db, &config);
                }
            });
            teach_choices(&mut db, &config);
            assert_eq!(lessons(&db, &config), [], "{way:?}, job {job_runs}");
            let forgotten = [(1, Some("forgotten".to_owned()))];
            assert_eq!(notes(&db), forgotten, "{way:?}, job {job_runs}");
        }
    }
}

/// The person chose again after the Forget, so the choice that comes back teaches.
#[test]
fn an_undo_brings_no_ended_forget_back() {
    for way in WAYS {
        let (mut db, config) = readable();
        choose(&mut db, &config, 1, Include);
        forget(&mut db, &config, 1);
        choose(&mut db, &config, 1, Include);
        change_and_undo(way, &mut db, &config, |_| {});
        teach_choices(&mut db, &config);
        assert_eq!(lessons(&db, &config), [(1, 0, 1, true)], "{way:?}");
    }
}

/// A Move changes two choices of one conversation, and a group the choices of several. The Forget
/// of one says nothing about the others.
#[test]
fn an_undo_brings_only_the_forgotten_choice_back_as_forgotten() {
    for way in [Way::Move, Way::Group] {
        let (mut db, config) = readable();
        choose(&mut db, &config, 1, Include);
        choose(&mut db, &config, 3, Include);
        forget(&mut db, &config, 1);
        let add = SplitRouteRequest {
            source_split_id: None,
            ..request(&db, &config, &[1])
        };
        write(&mut db, |tx| route(tx, &add, NOW + 60));
        teach_choices(&mut db, &config);
        let before = lessons(&db, &config);
        assert_eq!(before, [(1, 1, 1, true), (3, 0, 1, true)]);
        change_and_undo(way, &mut db, &config, |_| {});
        teach_choices(&mut db, &config);
        assert_eq!(lessons(&db, &config), before, "{way:?}");
    }
}

/// Both choices of a Move have one time, and they stand and fall together. The two answers that
/// it replaced do not.
#[test]
fn the_undo_of_a_move_gives_each_choice_its_own_time() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    let add = SplitRouteRequest {
        source_split_id: None,
        ..request(&db, &config, &[1])
    };
    write(&mut db, |tx| route(tx, &add, NOW + 60));
    let before = standing(&db);
    assert_eq!(before.iter().map(|rule| rule.2).max(), Some(NOW + 60));
    assert_eq!(before.iter().map(|rule| rule.2).min(), Some(NOW + 20));
    change_and_undo(Way::Move, &mut db, &config, |_| {});
    assert_eq!(standing(&db), before);
}

/// The newest choices show what the person usually does. An Undo makes no choice newer.
#[test]
fn an_undo_does_not_make_old_choices_the_newest() {
    let (mut db, mut config) = readable();
    ask_for_incidents(&mut db, &mut config);
    similar_mail(&mut db, 30);
    for id in [1, 3, 30] {
        choose(&mut db, &config, id, Exclude);
    }
    for id in 10..14 {
        similar_mail(&mut db, id);
        save_at(&mut db, &config, id, Include, false, false, NOW + 60);
    }
    teach_choices(&mut db, &config);
    for id in [20, 21] {
        similar_mail(&mut db, id);
    }
    assert_eq!(inside(&db, &config, &[20, 21]), [20, 21]);
    let answer = answer_together(&mut db, &config, Include, NOW + 120);
    restore_together_at(&mut db, &answer, NOW + 124);
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(inside(&db, &config, &[20, 21]), [20, 21]);
}
