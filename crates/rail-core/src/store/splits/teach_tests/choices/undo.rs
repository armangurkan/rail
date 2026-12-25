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

/// Changes the choice about conversation 1 and takes the change back: another answer, a Move and
/// a group answer. `between` sees the store before the Undo.
fn change_and_undo(
    way: usize,
    db: &mut Connection,
    config: &SplitSnapshot,
    between: fn(&Connection),
) {
    let (now, later) = (NOW + 120, NOW + 124);
    match way {
        0 => {
            let answer = save_at(db, config, 1, Exclude, false, false, now);
            between(db);
            write(db, |tx| rules::teach_undo(tx, &answer, later));
        }
        1 => {
            let change = request(db, config, &[1]);
            let moved = write(db, |tx| route(tx, &change, now));
            between(db);
            write(db, |tx| undo(tx, moved.undo_token, later));
        }
        _ => {
            let answer = answer_together(db, config, Exclude, now);
            between(db);
            restore_together_at(db, &answer, later);
        }
    }
}

/// The choice that stands again is the old one, so it is still about the old mail.
#[test]
fn an_undo_gives_a_choice_its_time_back() {
    for way in 0..3 {
        let (mut db, config) = readable();
        choose(&mut db, &config, 1, Include);
        teach_choices(&mut db, &config);
        let before = (words(&db), standing(&db));
        reply(&mut db, 1, 100, "other@example.test", NOW + 80, BILLING);
        change_and_undo(way, &mut db, &config, |_| {});
        teach_choices(&mut db, &config);
        assert_eq!((words(&db), standing(&db)), before, "way {way}");
    }
}

/// An older Rail stored no time with the choice that it replaced.
#[test]
fn an_undo_that_an_older_rail_stored_has_the_time_of_the_undo() {
    for way in 0..3 {
        let (mut db, config) = readable();
        choose(&mut db, &config, 1, Include);
        change_and_undo(way, &mut db, &config, |db| {
            db.execute_batch(
                "UPDATE split_undo SET before_json=json_remove(before_json,
                    '$.before.previous_at','$[0].previous_at','$[1].previous_at');
                 UPDATE split_bulk_teach_undo SET before_json=json_remove(before_json,'$.times');",
            )
            .unwrap();
        });
        let undone = (1, "include".to_owned(), NOW + 124);
        assert_eq!(standing(&db), [undone], "way {way}");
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
    change_and_undo(1, &mut db, &config, |_| {});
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
