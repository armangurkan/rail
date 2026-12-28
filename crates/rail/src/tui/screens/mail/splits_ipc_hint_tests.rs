//! The approval for hints, from the keys of the Learning page to the store of a real daemon.

use super::fixture::Fixture;
use super::*;
use crate::tui::data::splits_link::{SplitEffect, split_error_code};
use crate::tui::screens::mail::splits_tests::learning::{press, read_on, screen_of};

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

/// A folder stands in the place of the file that holds a confirmation.
fn block_confirmations(fixture: &Fixture) {
    let file = fixture
        .paths
        .runtime_dir
        .join("split-hint-confirmation.json");
    std::fs::create_dir(file).unwrap();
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
