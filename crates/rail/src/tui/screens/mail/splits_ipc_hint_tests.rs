//! The approval for hints, from the keys of the Learning page to the store of a real daemon.

use std::path::PathBuf;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rail_core::daemon::Connector;
use rail_core::ops::OpError;
use tokio::sync::Notify;

use super::fixture::Fixture;
use super::*;
use crate::tui::data::splits_link::{SplitEffect, split_error_code};
use crate::tui::screens::mail::splits_tests::learning::{press, read_on, screen_of};
use crate::tui::test_util::logged;

const READER: &str = "reader@example.test";

/// What the choices teach in each account, as another window of Rail reads it.
async fn taught(fixture: &Fixture) -> Vec<SplitLearningAccount> {
    let read = SplitCommand::Learning(SplitLearningRequest {});
    let SplitReply::Learning(answer) = fixture.call(read).await else {
        panic!("what the choices teach")
    };
    answer.accounts
}

/// The accounts that allow hints.
async fn allowed(fixture: &Fixture) -> Vec<String> {
    let accounts = taught(fixture).await.into_iter();
    accounts
        .filter(|row| row.hints_allowed)
        .map(|row| row.account)
        .collect()
}

/// The Learning page with the rows of the daemon. The person walked past the rows of the other
/// account to the first row of the reader.
async fn page(fixture: &Fixture) -> SplitUi {
    let mut ui = fixture.ui().await;
    let read = ui.open_learning().effect.expect("the page reads its rows");
    fixture.finish(&mut ui, read).await;
    let accounts = taught(fixture).await;
    let above = accounts.iter().take_while(|row| row.account != READER);
    let steps = above.map(|row| row.splits.len()).sum();
    assert!(steps > 0, "another account stands above the reader");
    for _ in 0..steps {
        ui.key(key(KeyCode::Down));
    }
    ui
}

/// The person reads the text to its end and says yes for the selected account.
fn say_yes(ui: &mut SplitUi) -> SplitEffect {
    press(ui, 'h');
    read_on(ui);
    press(ui, 'y').effect.expect("the yes goes out")
}

fn say_stop(ui: &mut SplitUi) -> SplitEffect {
    press(ui, 'h');
    press(ui, 'y').effect.expect("the stop goes out")
}

/// Sends a change, reads the rows again as the page asks for it, and returns what the page said.
async fn change(fixture: &Fixture, ui: &mut SplitUi, change: SplitEffect) -> Option<String> {
    let outcome = fixture.finish(ui, change).await;
    let read = outcome.effect.expect("the rows are read again");
    fixture.finish(ui, read).await;
    outcome.notice.map(|notice| notice.text)
}

/// The record of a key press of the person, until the daemon takes it.
fn key_press(fixture: &Fixture) -> PathBuf {
    let folder = &fixture.paths.runtime_dir;
    folder.join("split-hint-confirmation.json")
}

/// Waits for the record of a key press to come or to go, and leaves each request alone.
async fn until_key_press(fixture: &Fixture, exists: bool) {
    let look = async {
        while key_press(fixture).exists() != exists {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let wait = tokio::time::timeout(Duration::from_secs(10), look).await;
    wait.unwrap_or_else(|_| panic!("the record of a key press, wanted: {exists}"));
}

/// A folder stands in the place of the file that holds a confirmation.
fn block_confirmations(fixture: &Fixture) {
    std::fs::create_dir(key_press(fixture)).unwrap();
}

/// What `x` asks for in the first split.
async fn new_test(fixture: &Fixture) -> SplitEffect {
    let request = SplitHintResetRequest {
        account: READER.into(),
        split_id: fixture.list().await.definitions[0].id,
    };
    SplitEffect {
        ticket: 0,
        command: SplitCommand::HintReset(request),
    }
}

#[tokio::test]
async fn a_yes_on_the_page_allows_hints_for_its_account_until_a_stop() {
    let fixture = Fixture::new().await;
    let mut ui = page(&fixture).await;
    assert!(allowed(&fixture).await.is_empty());

    let yes = say_yes(&mut ui);
    assert_eq!(
        change(&fixture, &mut ui, yes).await.as_deref(),
        Some("Hints are on for reader@example.test. Rail tests them before use.")
    );
    assert_eq!(allowed(&fixture).await, [READER]);

    let stop = say_stop(&mut ui);
    assert_eq!(
        change(&fixture, &mut ui, stop).await.as_deref(),
        Some("Hints are off for reader@example.test.")
    );
    assert!(allowed(&fixture).await.is_empty());
}

#[tokio::test]
async fn a_yes_that_cannot_be_recorded_allows_nothing_and_is_told() {
    let fixture = Fixture::new().await;
    let mut ui = page(&fixture).await;
    block_confirmations(&fixture);

    let (ticket, answer) = say_yes(&mut ui).execute(fixture.connector()).await;
    let error = answer.expect_err("the yes was not recorded");
    assert_eq!(error.message, "could not record the confirmation for hints");
    let outcome = ui.command_failed(ticket, split_error_code(&error), &error.message);

    assert!(outcome.notice.is_none());
    let screen = screen_of(&ui, 90, 24, Icons::Ascii);
    assert!(
        screen.contains("Rail could not confirm your yes."),
        "{screen}"
    );
    assert!(allowed(&fixture).await.is_empty());
}

/// A new test sends mail to Jev again. So it takes the key press of the person with it.
#[tokio::test]
async fn a_new_test_takes_the_key_press_of_the_person_with_it() {
    let fixture = Fixture::new().await;
    let wish = new_test(&fixture).await;
    let (_, answer) = wish.clone().execute(fixture.connector()).await;
    let SplitReply::HintReset(answer) = answer.expect("the daemon found the key press") else {
        panic!("the answer to a new test")
    };
    assert!(!answer.reset, "this split has no result yet");
    assert!(!key_press(&fixture).exists(), "the daemon used it up");

    block_confirmations(&fixture);
    let (_, answer) = wish.execute(fixture.connector()).await;
    let error = answer.expect_err("the key press was not recorded");
    assert_eq!(error.message, "could not record the confirmation for hints");
}

/// The daemon is gone, so it took no key press. No later request may use one that failed.
#[tokio::test]
async fn a_request_that_did_not_arrive_leaves_no_key_press_behind() {
    let mut fixture = Fixture::new().await;
    let yes = say_yes(&mut page(&fixture).await);
    let wish = new_test(&fixture).await;
    fixture.stop().await;
    let nobody = Connector::new(
        fixture.paths.clone(),
        Arc::new(|| Err(OpError::internal("no daemon starts here"))),
    );
    for request in [yes, wish] {
        let (_, answer) = request.execute(&nobody).await;
        answer.expect_err("nobody listens");
        assert!(!key_press(&fixture).exists());
    }
}

/// Rail closes, so nobody waits for the answer: while the request is open, or already while Rail
/// writes the record.
#[tokio::test]
async fn a_request_that_is_cancelled_leaves_no_key_press_behind() {
    let mut fixture = Fixture::new().await;
    let yes = say_yes(&mut page(&fixture).await);
    let wish = new_test(&fixture).await;
    fixture.stop().await;
    let asked = Arc::new(Notify::new());
    let start = asked.clone();
    let silent = Connector::new(
        fixture.paths.clone(),
        Arc::new(move || {
            start.notify_one();
            Ok(())
        }),
    );
    for request in [yes, wish] {
        let mut open = Box::pin(request.clone().execute(&silent));
        tokio::select! {
            _ = &mut open => panic!("nobody answers"),
            () = asked.notified() => {}
        }
        assert!(key_press(&fixture).exists(), "the request took it along");
        drop(open);
        assert!(!key_press(&fixture).exists(), "nobody waits for the answer");

        let mut writing = Box::pin(request.execute(&silent));
        let first = std::future::poll_fn(|cx| Poll::Ready(writing.as_mut().poll(cx))).await;
        assert!(first.is_pending());
        until_key_press(&fixture, true).await;
        drop(writing);
        until_key_press(&fixture, false).await;
    }
}

/// The next request within two minutes could use a record that stays, so the log tells it.
#[test]
fn a_key_press_that_cannot_be_taken_back_is_in_the_log() {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().unwrap();
    let (error, log) = logged(|| {
        runtime.block_on(async {
            let mut fixture = Fixture::new().await;
            let yes = say_yes(&mut page(&fixture).await);
            fixture.stop().await;
            let record = key_press(&fixture);
            let folder_in_its_place = move || {
                std::fs::remove_file(&record).unwrap();
                std::fs::create_dir(&record).unwrap();
                Err(OpError::internal("no daemon starts here"))
            };
            let nobody = Connector::new(fixture.paths.clone(), Arc::new(folder_in_its_place));
            let (_, answer) = yes.execute(&nobody).await;
            answer.expect_err("nobody listens")
        })
    });

    assert_eq!(error.message, "no daemon starts here");
    let told = "the record of a key press stays until it expires";
    let line = log.lines().find(|line| line.contains(told)).expect(&log);
    assert!(line.contains("WARN") && !line.contains(READER), "{line}");
}

#[tokio::test]
async fn a_stop_needs_no_confirmation() {
    let fixture = Fixture::new().await;
    let mut ui = page(&fixture).await;
    let yes = say_yes(&mut ui);
    change(&fixture, &mut ui, yes).await;
    assert_eq!(allowed(&fixture).await, [READER]);
    block_confirmations(&fixture);

    let stop = say_stop(&mut ui);

    assert_eq!(
        change(&fixture, &mut ui, stop).await.as_deref(),
        Some("Hints are off for reader@example.test.")
    );
    assert!(allowed(&fixture).await.is_empty());
}
