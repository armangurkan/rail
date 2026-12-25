//! `:teach-similar`: a choice also files similar mail, or it stands for its conversation alone.

use rail_core::ops::splits::SplitLearnedNotice;
use rail_core::splits::RulesRevision;

use super::*;
use crate::tui::modals::Target;

const STOP: &str = "Stop filing similar mail after my choices";
const FILE: &str = "File similar mail after my choices";
const TEACHES: &str = "Your choices teach similar mail now.";
const TEACHES_NOT: &str = "Your choices teach no similar mail now.";

/// `:teach-similar` typed in the palette and run with Enter.
async fn flip(f: &mut Fixture) {
    press(f, KeyCode::Char(':')).await;
    for c in "teach-similar".chars() {
        press(f, KeyCode::Char(c)).await;
    }
    press(f, KeyCode::Enter).await;
    assert!(f.screen.modal.is_none());
}

fn config_text(f: &Fixture) -> String {
    std::fs::read_to_string(f.paths.config_file()).unwrap()
}

fn row(f: &Fixture) -> String {
    let entries = f.screen.palette_entries();
    let row = entries
        .into_iter()
        .find(|entry| entry.target == Target::TeachSimilar);
    row.expect("the palette has the switch").text
}

/// The notice after the daemon has reported that its work with this value is done.
fn reported(f: &mut Fixture, teaches_similar: bool) -> Option<String> {
    let report = SplitLearnedNotice {
        since: RulesRevision(1),
        through: RulesRevision(1),
        effect: None,
        teaches_similar,
    };
    let learned = MailEvent::Daemon(DaemonEvent::SplitLearned(report));
    drop(f.screen.update(Msg::Task(TaskResult::Mail(learned))));
    f.screen.status.notice().map(Into::into)
}

#[tokio::test]
async fn the_switch_saves_and_says_so() {
    let mut f = fixture(3).await;
    std::fs::create_dir_all(f.paths.config_file().parent().unwrap()).unwrap();
    std::fs::write(f.paths.config_file(), "[general]\neditor = \"vi\" # mine\n").unwrap();

    flip(&mut f).await;

    assert_eq!(f.screen.status.notice(), Some("teach similar: off"));
    let text = config_text(&f);
    assert!(text.contains("editor = \"vi\" # mine"), "{text}");
    let config = rail_core::config::parse(&text, &f.paths.config_file()).unwrap();
    assert!(!config.general.teach_similar, "{text}");

    flip(&mut f).await;

    assert_eq!(f.screen.status.notice(), Some("teach similar: on"));
    let text = config_text(&f);
    assert!(!text.contains("teach_similar"), "on is the default: {text}");
    assert!(text.contains("editor = \"vi\" # mine"), "{text}");
}

#[tokio::test]
async fn a_failed_save_names_the_setting_and_changes_nothing() {
    let mut f = fixture(3).await;
    crate::tui::test_util::block_config(&f.paths);

    flip(&mut f).await;

    let notice = f.screen.status.notice().unwrap_or_default();
    assert!(
        notice.starts_with("Could not save the teach-similar setting: "),
        "{notice}"
    );
    assert_eq!(f.screen.error_count(), 1);
    assert_eq!(row(&f), STOP, "the daemon still reads the old value");
}

#[tokio::test]
async fn the_row_says_what_it_will_do_next() {
    let mut f = fixture(3).await;
    assert_eq!(row(&f), STOP);
    flip(&mut f).await;
    assert_eq!(row(&f), FILE);
    flip(&mut f).await;
    assert_eq!(row(&f), STOP);
}

#[tokio::test]
async fn the_switch_ends_with_a_sentence() {
    let mut f = fixture(3).await;
    for (value, saved, done, next) in [
        (false, "teach similar: off", TEACHES_NOT, FILE),
        (true, "teach similar: on", TEACHES, STOP),
    ] {
        flip(&mut f).await;
        let old = reported(&mut f, !value);
        assert_eq!(old.as_deref(), Some(saved), "a report from before");
        assert_eq!(row(&f), next, "the file has the new value");
        assert_eq!(reported(&mut f, value).as_deref(), Some(done));
        expire_notice(&mut f).await;
        assert_eq!(reported(&mut f, value), None, "it ends once");
    }
}

#[tokio::test]
async fn a_report_before_the_answer_of_the_save_ends_the_switch_too() {
    let mut f = fixture(3).await;
    drop(f.screen.run_palette(Target::TeachSimilar));
    assert_eq!(reported(&mut f, false).as_deref(), Some(TEACHES_NOT));
    let saved = MailEvent::TeachSimilarSaved {
        on: false,
        result: Ok(()),
    };
    drop(f.screen.update(Msg::Task(TaskResult::Mail(saved))));
    assert_eq!(f.screen.status.notice(), Some(TEACHES_NOT));
    assert_eq!(row(&f), FILE);
}

#[tokio::test]
async fn the_end_of_the_switch_waits_until_the_status_line_is_free() {
    const LOST: &str = "The draft was not saved.";
    let mut f = fixture(3).await;
    flip(&mut f).await;
    f.screen.status.error(LOST.into(), 0, f.screen.tick);
    assert_eq!(reported(&mut f, false).as_deref(), Some(LOST));
    expire_notice(&mut f).await;
    assert_eq!(f.screen.status.notice(), Some(TEACHES_NOT));
    expire_notice(&mut f).await;
    assert_eq!(f.screen.status.notice(), None, "it is said once");
}

#[tokio::test]
async fn a_newer_value_drops_the_waiting_end_of_the_older_one() {
    let mut f = fixture(3).await;
    flip(&mut f).await;
    f.screen.status.notify("Archived", f.screen.tick);
    assert_eq!(reported(&mut f, false).as_deref(), Some("Archived"));
    flip(&mut f).await;
    drop(f.screen.update(Msg::Tick));
    assert_eq!(f.screen.status.notice(), Some("teach similar: on"));
    expire_notice(&mut f).await;
    assert_eq!(
        f.screen.status.notice(),
        None,
        "the daemon has not answered"
    );
    assert_eq!(reported(&mut f, true).as_deref(), Some(TEACHES));
}

#[tokio::test]
async fn a_window_starts_with_the_value_of_the_file() {
    let mut f = fixture(3).await;
    for (line, next) in [("teach_similar = false\n", FILE), ("", STOP)] {
        let context = crate::cmd::mail::tests::built(&f.paths, &format!("[general]\n{line}"));
        f.screen = MailScreen::new(context, work_and_home());
        assert_eq!(row(&f), next, "{line}");
    }
}

#[tokio::test]
async fn a_switch_of_another_window_shows_here_too() {
    let mut f = fixture(3).await;
    assert_eq!(reported(&mut f, false).as_deref(), Some(TEACHES_NOT));
    assert_eq!(row(&f), FILE);
}
