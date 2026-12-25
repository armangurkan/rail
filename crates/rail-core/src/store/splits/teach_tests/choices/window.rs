//! How many choices teach a split, and what the store keeps for the older ones.

use super::*;

/// The conversations that teach the first split.
fn teachers(db: &Connection, config: &SplitSnapshot) -> Vec<i64> {
    let taught = lessons(db, config).into_iter();
    taught.map(|(thread, ..)| thread).collect()
}

/// The person made one choice for each of these conversations, the last one at last.
pub(super) fn choose_each(db: &mut Connection, config: &SplitSnapshot, ids: std::ops::Range<i64>) {
    for id in ids {
        arrive(db, 1, id, &format!("Pager alert {id}"), ALERT);
        choose(db, config, id, Include);
    }
}

#[test]
fn the_128_newest_usable_choices_teach() {
    let (mut db, config) = readable();
    choose_each(&mut db, &config, 100..231);
    // The two newest choices are about mail without a text.
    db.execute("UPDATE messages SET body_text='' WHERE thread_id>228", [])
        .unwrap();
    teach_choices(&mut db, &config);
    assert_eq!(teachers(&db, &config), Vec::from_iter(101..229));
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    let taught: Vec<i64> = std::iter::once(1).chain(102..229).collect();
    assert_eq!(teachers(&db, &config), taught);
}

#[test]
fn notes_with_words_stay_bounded() {
    let (mut db, config) = readable();
    choose_each(&mut db, &config, 100..235);
    teach_choices(&mut db, &config);
    choose_each(&mut db, &config, 235..240);
    teach_choices(&mut db, &config);
    let noted: Vec<i64> = notes(&db).into_iter().map(|(thread, _)| thread).collect();
    assert_eq!(noted, Vec::from_iter(112..240));
}

/// For a moment an Undo can give a split one lesson more than its limit.
#[test]
fn an_undo_in_a_full_split_ends_at_the_limit() {
    let (mut db, config) = readable();
    choose_each(&mut db, &config, 100..229);
    teach_choices(&mut db, &config);
    let with = |saved: &[i64], choices: std::ops::Range<i64>| -> Vec<i64> {
        saved.iter().copied().chain(choices).collect()
    };
    assert_eq!(teachers(&db, &config), with(&[], 101..229));

    let example = save(&mut db, &config, 1, Include, true, false);
    teach_choices(&mut db, &config);
    assert_eq!(teachers(&db, &config), with(&[1], 102..229));
    undo_answer(&mut db, &example);
    teach_choices(&mut db, &config);
    assert_eq!(teachers(&db, &config), with(&[], 101..229));

    save(&mut db, &config, 1, Include, true, false);
    teach_choices(&mut db, &config);
    let forgotten = save(&mut db, &config, 1, Include, false, true);
    teach_choices(&mut db, &config);
    assert_eq!(teachers(&db, &config), with(&[], 101..229));
    undo_answer(&mut db, &forgotten);
    teach_choices(&mut db, &config);
    assert_eq!(teachers(&db, &config), with(&[1], 102..229));

    let group = teach_together(&mut db, &config, &[1, 3]);
    teach_choices(&mut db, &config);
    assert_eq!(teachers(&db, &config), with(&[1, 3], 103..229));
    restore_together(&mut db, &group);
    teach_choices(&mut db, &config);
    assert_eq!(teachers(&db, &config), with(&[1], 102..229));
}

/// The oldest choice holds the newest lesson when the text of its mail came last. This lesson
/// files the similar mail, and it is the first one that loses its place.
#[test]
fn a_full_window_moves_on_without_a_gap() {
    let (mut db, mut config) = readable();
    ask_for_incidents(&mut db, &mut config);
    choose_each(&mut db, &config, 100..228);
    contents(&db, 100, "Pager alert 100", "");
    teach_choices(&mut db, &config);
    contents(&db, 100, "Pager alert 100", ALERT);
    write(&mut db, |tx| mark_dirty(tx, &[100], DirtyReason::Semantic));
    teach_choices(&mut db, &config);
    let newest: i64 = db
        .query_row(
            "SELECT thread_id FROM split_personal_examples ORDER BY ordinal DESC",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!((newest, teachers(&db, &config).len()), (100, 128));
    for id in [4, 5] {
        arrive(&mut db, 1, id, &format!("Pager alert 010{id}"), ALERT);
    }
    let stay = |db: &Connection| assert_eq!(inside(db, &config, &[4, 5]), [4, 5]);
    stay(&db);
    choose(&mut db, &config, 1, Include);
    assert!(teach_choices_and(&mut db, &config, stay) > 1);
    assert!(!teachers(&db, &config).contains(&100));
    review(&mut db);
    stay(&db);
}
