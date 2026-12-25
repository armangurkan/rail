//! A choice that the person made Rail forget teaches nothing until the person chooses again.

use super::*;

fn forget(db: &mut Connection, config: &SplitSnapshot, id: i64) -> SplitTeachUndoRequest {
    save(db, config, id, Include, false, true)
}

#[test]
fn a_forgotten_choice_stays_forgotten() {
    let (dir, mut db, mut config) = persisted_fixture();
    contents(&db, 1, "Pager alert 0101", ALERT);
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    forget(&mut db, &config, 1);
    let forgotten = vec![(1, Some("forgotten".to_string()))];
    for change in ["none", "the question", "the mail", "a new start"] {
        match change {
            "the question" => {
                config.definitions[0].question = "Is this an operational incident?".into();
                config.revision = ConfigRevision::from_bytes(b"edited");
                write(&mut db, |tx| reconcile(tx, &config));
            }
            "the mail" => {
                contents(&db, 1, "Pager alert 0109", ALERT);
                write(&mut db, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
            }
            "a new start" => {
                drop(db);
                db = reopen_db(&dir);
            }
            _ => {}
        }
        teach_choices(&mut db, &config);
        assert_eq!(lessons(&db, &config), [], "{change}");
        assert_eq!(notes(&db), forgotten, "{change}");
    }
}

#[test]
fn undo_of_a_forget_brings_the_lesson_back() {
    for learn in [false, true] {
        let (mut db, config) = readable();
        save(&mut db, &config, 1, Include, learn, false);
        teach_choices(&mut db, &config);
        let before = lessons(&db, &config);
        assert_eq!(before, [(1, 0, 1, !learn)]);
        let forgotten = forget(&mut db, &config, 1);
        teach_choices(&mut db, &config);
        assert_eq!(lessons(&db, &config), []);
        undo_answer(&mut db, &forgotten);
        teach_choices(&mut db, &config);
        assert_eq!(lessons(&db, &config), before);
    }
}

#[test]
fn forget_works_before_the_lesson_exists() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    forget(&mut db, &config, 1);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), []);
}

#[test]
fn the_same_choice_again_ends_a_forget() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    forget(&mut db, &config, 1);
    teach_choices(&mut db, &config);
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
}
