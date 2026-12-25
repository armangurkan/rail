//! Choices that teach nothing: the split is off or has a filter, or the consent is an old one.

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

fn change(db: &mut Connection, config: &mut SplitSnapshot, edit: impl Fn(&mut SplitDefinition)) {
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
