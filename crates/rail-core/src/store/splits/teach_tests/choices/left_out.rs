//! Choices that teach nothing: the split is off or has a filter, or the consent is an old one.

use super::later_mail::{BILLING, words};
use super::*;

/// Conversation 1 stands in the first split. The job has not looked at it yet.
fn chosen() -> (Connection, SplitSnapshot) {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    (db, config)
}

fn teaches(db: &mut Connection, config: &SplitSnapshot) -> bool {
    teach_choices(db, config);
    let standing = "SELECT count(*) FROM split_rules WHERE decision='include'";
    let choices: i64 = db.query_row(standing, [], |row| row.get(0)).unwrap();
    assert_eq!(choices, 1, "the choice stands");
    let taught = lessons(db, config).len();
    assert_eq!(notes(db).len(), taught);
    taught == 1
}

pub(super) fn change(
    db: &mut Connection,
    config: &mut SplitSnapshot,
    edit: impl Fn(&mut SplitDefinition),
) {
    edit(&mut config.definitions[0]);
    let split = &config.definitions[0];
    let revision = format!("{} {} {}", split.enabled, split.question, split.filter);
    config.revision = ConfigRevision::from_bytes(revision.as_bytes());
    write(db, |tx| reconcile(tx, config));
}

#[test]
fn a_disabled_split_learns_nothing_until_it_is_enabled() {
    let (mut db, mut config) = chosen();
    for enabled in [false, true] {
        change(&mut db, &mut config, |split| split.enabled = enabled);
        assert_eq!(teaches(&mut db, &config), enabled);
    }
}

/// Rail does not store the words of mail for a split that is off.
#[test]
fn a_split_that_was_off_teaches_the_same_again() {
    let (mut db, mut config) = chosen();
    choose(&mut db, &config, 3, Include);
    teach_choices(&mut db, &config);
    save(&mut db, &config, 3, Include, false, true);
    teach_choices(&mut db, &config);
    let (before, mark) = (words(&db), (3, Some("forgotten".to_owned())));
    assert_eq!(before.len(), 1);
    change(&mut db, &mut config, |split| split.enabled = false);
    teach_choices(&mut db, &config);
    assert_eq!(notes(&db), std::slice::from_ref(&mark));
    reply(&mut db, 1, 100, "other@example.test", NOW + 80, BILLING);
    change(&mut db, &mut config, |split| split.enabled = true);
    teach_choices(&mut db, &config);
    assert_eq!(words(&db), before);
    assert_eq!(notes(&db), [(1, None), mark]);
}

#[test]
fn a_split_with_a_filter_learns_nothing() {
    let (mut db, mut config) = chosen();
    change(&mut db, &mut config, |split| {
        split.question.clear();
        split.filter = "from:<sender@example.test>".into();
    });
    assert!(!teaches(&mut db, &config));
}

/// Rail must ask again when the consent does not cover what it sends today.
#[test]
fn an_account_with_an_old_consent_teaches_nothing() {
    let (mut db, config) = chosen();
    let older = "UPDATE split_accounts SET payload_version=payload_version+1 WHERE account_id=1";
    assert_eq!(db.execute(older, []).unwrap(), 1);
    assert!(!teaches(&mut db, &config));
}
