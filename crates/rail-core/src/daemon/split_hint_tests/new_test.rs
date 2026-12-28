//! A new test sends conversations of the person to Jev again. So it needs the key press of the
//! person in the window, as a yes does, and it takes no hint away that helps.

use super::*;

fn no_new_test() -> (String, String) {
    let words = "start the new test in Rail first";
    ("setup_required".to_owned(), words.to_owned())
}

#[tokio::test]
async fn a_program_without_the_key_press_of_the_person_starts_no_new_test() {
    let s = Session::start_with_a_hint_that_does_not_help().await;
    let sent = s.hints().len();
    let split = s.jev.split;
    assert_eq!(
        refused(s.request_reset(ACCOUNT, split).await),
        no_new_test()
    );
    confirm_hint(&s.paths, OTHER, HintChoice::NewTest(split)).unwrap();
    assert_eq!(
        refused(s.request_reset(ACCOUNT, split).await),
        no_new_test()
    );
    assert_eq!(refused(s.request_reset(OTHER, split).await), no_new_test());
    assert_eq!(s.count(NOT_BETTER), 1, "the result stays");
    assert_eq!(s.hints().len(), sent, "and nothing goes to Jev");
    s.daemon.stop().await;
}

/// A yes for the account starts no new test, a new test is no yes, and each split has its own.
#[tokio::test]
async fn a_key_press_counts_only_for_its_own_choice() {
    let s = Session::start_with_a_hint_that_does_not_help().await;
    let split = s.jev.split;
    for other in [HintChoice::Allow, HintChoice::NewTest(SplitId::new())] {
        confirm_hint(&s.paths, ACCOUNT, other).unwrap();
        let reset = s.request_reset(ACCOUNT, split).await;
        assert_eq!(refused(reset), no_new_test(), "{other:?}");
    }
    assert_eq!(s.count(NOT_BETTER), 1, "the result stays");

    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    confirm_hint(&s.paths, ACCOUNT, HintChoice::NewTest(split)).unwrap();
    assert_eq!(refused(s.request(ACCOUNT, true).await), not_confirmed());
    assert_eq!(s.count(APPROVED), 0);
    s.daemon.stop().await;
}

/// The key press belongs to one new test. A second request has to ask the person again.
#[tokio::test]
async fn one_key_press_starts_one_new_test() {
    let s = Session::start_with_a_hint_that_does_not_help().await;
    assert!(s.reset(ACCOUNT, s.jev.split).await.unwrap());
    s.until(NOT_BETTER, 1).await;
    let again = s.request_reset(ACCOUNT, s.jev.split).await;
    assert_eq!(refused(again), no_new_test());
    s.daemon.stop().await;
}

/// The window showed an older result when the person pressed the key.
#[tokio::test]
async fn a_late_key_press_leaves_a_hint_in_use_alone() {
    let s = Session::start().await;
    s.file_all().await;
    s.agree(ACCOUNT).await.unwrap();
    s.until(TESTED, 1).await;
    assert!(!s.reset(ACCOUNT, s.jev.split).await.unwrap());
    assert_eq!(s.count(TESTED), 1);
    s.daemon.stop().await;
}
