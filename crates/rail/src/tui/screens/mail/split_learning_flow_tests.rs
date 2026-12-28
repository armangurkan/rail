//! The Learning page on the mail screen: how it opens, when its rows are read again, and the way
//! from mail that waits for an answer to Teach me.

use rail_core::ops::splits::{
    HintSeen, HintTest, JevSays, SplitHintConsentResponse, SplitHintResetResponse, SplitHintState,
    SplitLearningAccount, SplitLearningResponse, SplitLearningRow, WaitingConversation,
    WaitingMail,
};
use rail_core::splits::{HintArm, HintForm, ResolutionKind, ResolutionSource};

use super::*;
use crate::tui::screens::mail::Focus;
use crate::tui::{test_util::snapshot, theme::Theme};

const ACCOUNT: &str = "w@example.com";
const LOADING: &str = "Loading what your choices teach...";
const UNREAD: &str = "Rail could not read what your choices teach. r reads again.";
const UNAVAILABLE: &str = "Split inboxes are currently unavailable.";

/// The list while these conversations wait for an answer about the second split.
fn waiting(f: &CaptureFixture, numbers: &[usize]) -> SplitListResponse {
    let first: Vec<_> = numbers
        .iter()
        .map(|number| WaitingConversation {
            thread: f.targets[*number].clone(),
            subject: format!("Waiting {number}"),
            split_id: listing().definitions[1].id,
        })
        .collect();
    let total = u32::try_from(first.len()).unwrap();
    SplitListResponse {
        waiting: WaitingMail { total, first },
        ..listing()
    }
}

/// The rows of the page at this view: one account, whose first split has these own choices.
fn rows(view: i64, choices: u32) -> SplitReply {
    SplitReply::Learning(SplitLearningResponse {
        view_revision: SplitViewRevision(view),
        teaches_similar: true,
        accounts: vec![SplitLearningAccount {
            account: ACCOUNT.into(),
            hints_allowed: false,
            splits: vec![SplitLearningRow {
                split_id: listing().definitions[0].id,
                choices,
                examples: 0,
                training: None,
                hint: SplitHintState::Off,
            }],
        }],
    })
}

fn drawn(f: &CaptureFixture) -> String {
    snapshot(150, 40, |frame| f.screen.view(frame, &Theme::default()))
}

fn press(f: &mut CaptureFixture, code: KeyCode) -> Vec<Effect> {
    f.screen.update(Msg::Key(key(code)))
}

/// The requests of the open window that wait for their answer.
fn requests(f: &CaptureFixture) -> Vec<u64> {
    let pending = f.screen.split.pending.iter();
    pending
        .filter(|(_, work)| matches!(work, Pending::Manage { .. }))
        .map(|(seq, _)| *seq)
        .collect()
}

fn reads_a_list(f: &CaptureFixture) -> bool {
    let mut pending = f.screen.split.pending.values();
    pending.any(|work| matches!(work, Pending::List { .. }))
}

fn answer(f: &mut CaptureFixture, reply: SplitReply) -> Vec<Effect> {
    let requests = requests(f);
    let [seq] = requests.as_slice() else {
        panic!("one request of the window must be on its way: {requests:?}")
    };
    f.screen.split_answer(*seq, Ok(reply))
}

fn listed(f: &mut CaptureFixture, list: SplitListResponse) -> Vec<Effect> {
    let seq = f.screen.split.latest_list;
    f.screen.split_answer(seq, Ok(SplitReply::List(list)))
}

fn start(f: &mut CaptureFixture) -> Vec<Effect> {
    let started = f.screen.split_action(Action::SplitLearning);
    started.expect("an action of the split inboxes")
}

/// Open the page over this list, which stays the newest one.
fn open(f: &mut CaptureFixture, list: &SplitListResponse) {
    drop(f.screen.split_listed(list.clone()));
    assert_eq!(start(f).len(), 2, "the rows of the page and a new list");
    drop(listed(f, list.clone()));
}

/// The texts of the palette that name the page.
fn entries(f: &CaptureFixture) -> Vec<String> {
    let entries = f.screen.palette_entries();
    let texts = entries.iter().map(|entry| entry.text.to_string());
    texts.filter(|text| text.starts_with("Learning")).collect()
}

#[test]
fn the_palette_opens_learning_and_says_when_mail_waits() {
    let mut f = CaptureFixture::new();
    assert_eq!(entries(&f), ["Learning: what your choices teach"]);
    let list = waiting(&f, &[1]);
    drop(f.screen.split_listed(list.clone()));
    assert_eq!(entries(&f), ["Learning: mail waits for your answer"]);

    open(&mut f, &list);
    assert!(drawn(&f).contains(LOADING), "{}", drawn(&f));
    drop(answer(&mut f, rows(0, 1_323)));
    let page = drawn(&f);
    for part in [
        "1 conversation waits for your answer. Press t.",
        "w@example.com   Hints for Jev: off",
        "Split 1",
        "1,323",
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
}

#[test]
fn learning_is_not_offered_while_split_inboxes_are_off_or_a_message_is_written() {
    let mut f = CaptureFixture::new();
    for state in [SplitFeatureState::Ready, SplitFeatureState::Paused] {
        drop(f.screen.split_listed(SplitListResponse {
            feature_state: state,
            ..listing()
        }));
        assert_eq!(entries(&f).len(), 1, "{state:?}");
    }
    f.screen.focus = Focus::Compose;
    assert!(entries(&f).is_empty(), "a person writes a message");
    assert!(start(&mut f).is_empty());

    f.screen.focus = Focus::List;
    drop(f.screen.split_listed(SplitListResponse {
        feature_state: SplitFeatureState::Disabled,
        ..listing()
    }));
    assert!(entries(&f).is_empty(), "split inboxes are off");
    assert!(start(&mut f).is_empty());
    assert!(f.screen.split.manager.is_none());
}

/// After a new connection the next list decides whether the page can open.
#[test]
fn learning_waits_for_the_first_list_of_a_new_connection() {
    for (state, opens) in [
        (SplitFeatureState::Ready, true),
        (SplitFeatureState::Paused, true),
        (SplitFeatureState::Disabled, false),
    ] {
        let mut f = CaptureFixture::new();
        f.screen.split_disconnected();
        drop(f.screen.split_reconnected());
        assert_eq!(start(&mut f).len(), 1, "only the list");
        assert!(f.screen.split.manager.is_none());

        let sent = listed(
            &mut f,
            SplitListResponse {
                feature_state: state,
                ..listing()
            },
        );
        assert_eq!(!sent.is_empty(), opens, "{state:?}");
        assert_eq!(drawn(&f).contains(LOADING), opens, "{state:?}");
        assert_eq!(
            f.screen.status.notice() == Some(UNAVAILABLE),
            !opens,
            "{state:?}"
        );
    }
}

/// While Rail sorts, the store is ahead of each list that arrives.
#[test]
fn learning_opens_while_rail_sorts() {
    let mut f = CaptureFixture::new();
    f.screen.split_disconnected();
    drop(f.screen.split_reconnected());
    assert_eq!(start(&mut f).len(), 1, "only the list");
    drop(f.screen.split_changed(SplitChangedNotice {
        view_revision: SplitViewRevision(1),
    }));
    drop(f.screen.split_status_changed(SplitStatusNotice {
        state: SplitFeatureState::Ready,
        pending_count: 4,
        error_count: 0,
        next_retry_at: None,
    }));
    let sent = listed(&mut f, listing());
    assert_eq!(sent.len(), 1, "the rows of the page");
    assert!(drawn(&f).contains(LOADING), "{}", drawn(&f));
    drop(answer(&mut f, rows(1, 3)));
    assert!(drawn(&f).contains("Split 1"), "{}", drawn(&f));
}

#[test]
fn a_learning_read_loads_no_new_list() {
    let mut f = CaptureFixture::new();
    open(&mut f, &listing());
    let sent = answer(&mut f, rows(0, 3));
    assert!(sent.is_empty());
    assert!(!reads_a_list(&f));
}

#[test]
fn a_new_list_reads_older_rows_again() {
    let mut f = CaptureFixture::new();
    open(&mut f, &listing());
    drop(answer(&mut f, rows(0, 3)));

    // The same list again: the rows are as new as the list.
    drop(f.screen.read_split_snapshot());
    assert!(listed(&mut f, listing()).is_empty());
    assert!(requests(&f).is_empty());

    drop(f.screen.split_changed(SplitChangedNotice {
        view_revision: SplitViewRevision(1),
    }));
    drop(f.screen.read_split_snapshot());
    drop(listed(
        &mut f,
        SplitListResponse {
            view_revision: SplitViewRevision(1),
            ..listing()
        },
    ));
    drop(answer(&mut f, rows(1, 1_323)));
    assert!(drawn(&f).contains("1,323"), "{}", drawn(&f));
}

#[test]
fn a_lost_connection_is_named_and_the_next_list_reads_the_rows() {
    let mut f = CaptureFixture::new();
    open(&mut f, &listing());
    let lost = requests(&f)[0];
    f.screen.split_disconnected();
    assert!(drawn(&f).contains(UNREAD), "{}", drawn(&f));
    let error = OpError::internal("the connection closed");
    assert!(f.screen.split_answer(lost, Err(error)).is_empty());
    assert!(drawn(&f).contains(UNREAD), "{}", drawn(&f));

    drop(f.screen.split_reconnected());
    drop(f.screen.read_split_snapshot());
    drop(listed(&mut f, listing()));
    drop(answer(&mut f, rows(0, 1_323)));
    let page = drawn(&f);
    assert!(page.contains("1,323") && !page.contains(UNREAD), "{page}");
}

/// The answer to a yes says what happened, and the screen reads what the yes changed.
#[test]
fn a_yes_reads_the_rows_and_a_new_list() {
    let mut f = CaptureFixture::new();
    open(&mut f, &listing());
    drop(answer(&mut f, rows(0, 3)));
    assert!(press(&mut f, KeyCode::Char('h')).is_empty());
    assert!(drawn(&f).contains("y Allow hints"), "{}", drawn(&f));
    assert_eq!(press(&mut f, KeyCode::Char('y')).len(), 1);

    let agreed = SplitHintConsentResponse {
        accounts: vec![ACCOUNT.into()],
    };
    drop(answer(&mut f, SplitReply::HintConsent(agreed)));
    assert_eq!(
        f.screen.status.notice(),
        Some("Hints are on for w@example.com. Rail tests them before use.")
    );
    assert_eq!(requests(&f).len(), 1, "the rows");
    assert!(reads_a_list(&f));
}

/// The rows while hints are allowed and the hint of the first split failed its test.
fn tested_rows() -> SplitReply {
    let SplitReply::Learning(mut answer) = rows(0, 30) else {
        unreachable!()
    };
    let account = &mut answer.accounts[0];
    account.hints_allowed = true;
    account.splits[0].hint = SplitHintState::NotBetter {
        test: HintTest {
            pairs: 20,
            wrong_with: 3,
            wrong_without: 2,
        },
    };
    SplitReply::Learning(answer)
}

/// The accounts that allow hints after a yes or a stop.
fn allowed(accounts: &[&str]) -> SplitReply {
    SplitReply::HintConsent(SplitHintConsentResponse {
        accounts: accounts.iter().map(ToString::to_string).collect(),
    })
}

fn new_test(reset: bool) -> SplitReply {
    SplitReply::HintReset(SplitHintResetResponse { reset })
}

fn no_answer() -> OpError {
    OpError::internal("the connection closed")
}

/// Press these keys on the page with these rows. The change is on its way then: its request.
fn change(f: &mut CaptureFixture, shown: SplitReply, keys: &str) -> u64 {
    open(f, &listing());
    drop(answer(f, shown));
    for letter in keys.chars() {
        drop(press(f, KeyCode::Char(letter)));
        drop(drawn(f));
    }
    let requests = requests(f);
    let [seq] = requests.as_slice() else {
        panic!("one change must be on its way: {requests:?}")
    };
    *seq
}

/// The first Esc leaves the question about hints, if there is one. The next one closes the window.
fn close(f: &mut CaptureFixture) {
    for _ in 0..2 {
        if f.screen.split.manager.is_some() {
            drop(press(f, KeyCode::Esc));
        }
    }
    assert!(f.screen.split.manager.is_none(), "{}", drawn(f));
}

/// The texts that `:errors` keeps.
fn kept(f: &CaptureFixture) -> Vec<&str> {
    let errors = f.screen.status.errors();
    errors.map(|error| error.text.as_str()).collect()
}

/// A person who closed the window sees no rows. So the status line tells how the change ended.
#[test]
fn a_change_is_told_after_its_window_closed() {
    for (keys, shown, reply, told) in [
        (
            "hy",
            rows(0, 3),
            allowed(&[ACCOUNT]),
            "Hints are on for w@example.com. Rail tests them before use.",
        ),
        (
            "hy",
            tested_rows(),
            allowed(&[]),
            "Hints are off for w@example.com.",
        ),
        (
            "x",
            tested_rows(),
            new_test(true),
            "Rail plans a new test of the hint.",
        ),
    ] {
        let mut f = CaptureFixture::new();
        let seq = change(&mut f, shown, keys);
        close(&mut f);
        assert_eq!(f.screen.status.notice(), None, "{told}");
        drop(f.screen.split_answer(seq, Ok(reply)));
        assert_eq!(f.screen.status.notice(), Some(told));
        assert!(kept(&f).is_empty(), "{told}");
    }
}

/// The daemon had no result to forget: Rail plans a test already.
#[test]
fn a_new_test_that_changed_nothing_is_not_told() {
    let mut f = CaptureFixture::new();
    let seq = change(&mut f, tested_rows(), "x");
    close(&mut f);
    drop(f.screen.split_answer(seq, Ok(new_test(false))));
    assert_eq!(f.screen.status.notice(), None);
    assert!(kept(&f).is_empty());
}

/// A stop that did not arrive matters most: Jev still gets hints. `:errors` keeps the sentence.
#[test]
fn a_change_without_a_confirmation_is_told_after_its_window_closed() {
    for (keys, shown, disagrees, told) in [
        (
            "hy",
            rows(0, 3),
            allowed(&["other@example.com"]),
            "Rail could not confirm your yes to hints for w@example.com. \
             Open Learning to check it.",
        ),
        (
            "hy",
            tested_rows(),
            allowed(&[ACCOUNT]),
            "Rail could not confirm the stop of hints for w@example.com. \
             Open Learning to check it.",
        ),
        (
            "x",
            tested_rows(),
            allowed(&[ACCOUNT]),
            "Rail could not plan a new test of the hint. Open Learning to try again.",
        ),
    ] {
        for result in [Ok(disagrees), Err(no_answer())] {
            let mut f = CaptureFixture::new();
            let seq = change(&mut f, shown.clone(), keys);
            close(&mut f);
            drop(f.screen.split_answer(seq, result));
            assert_eq!(f.screen.status.notice(), Some(told));
            assert!(f.screen.status.notice_is_error());
            assert_eq!(kept(&f), [told]);
        }
    }
}

/// The page that opened later read its rows before the change ended. The list that Rail reads
/// after the change has a newer view, so the page reads its rows once more.
#[test]
fn a_change_is_told_while_another_window_is_open() {
    let mut f = CaptureFixture::new();
    let seq = change(&mut f, tested_rows(), "hy");
    close(&mut f);
    drop(start(&mut f));
    assert!(f.screen.split.manager.is_some());
    let old: Vec<_> = requests(&f)
        .into_iter()
        .filter(|read| *read != seq)
        .collect();
    let [read] = old.as_slice() else {
        panic!("the read of the new window: {old:?}")
    };
    drop(f.screen.split_answer(*read, Ok(tested_rows())));
    drop(listed(&mut f, listing()));
    assert!(!reads_a_list(&f));

    drop(f.screen.split_answer(seq, Ok(allowed(&[]))));
    assert_eq!(
        f.screen.status.notice(),
        Some("Hints are off for w@example.com.")
    );
    assert!(drawn(&f).contains("Hints for Jev: on"), "{}", drawn(&f));
    assert!(reads_a_list(&f), "the list after the change");
    let after = SplitListResponse {
        view_revision: SplitViewRevision(1),
        ..listing()
    };
    drop(listed(&mut f, after));
    drop(answer(&mut f, rows(1, 30)));
    assert!(drawn(&f).contains("Hints for Jev: off"), "{}", drawn(&f));
}

/// The page shows a failure beside its rows. The status line does not repeat it.
#[test]
fn an_open_page_tells_the_end_of_its_change_itself() {
    let mut f = CaptureFixture::new();
    let seq = change(&mut f, tested_rows(), "hy");
    drop(press(&mut f, KeyCode::Esc));
    drop(f.screen.split_answer(seq, Err(no_answer())));
    let page = drawn(&f);
    assert!(
        page.contains("Rail could not confirm the stop. The table shows if hints are still on."),
        "{page}"
    );
    assert_eq!(f.screen.status.notice(), None);
    assert!(kept(&f).is_empty());
}

/// An address comes from the settings. The status line draws none of its control characters.
#[test]
fn the_status_line_escapes_the_address_of_a_change() {
    const ADDRESS: &str = "w\u{1b}[31m@example.com";
    let on = "Hints are on for w\\u{1b}[31m@example.com. Rail tests them before use.";
    let failed = "Rail could not confirm your yes to hints for w\\u{1b}[31m@example.com. \
                  Open Learning to check it.";
    let off = "Hints are off for w\\u{1b}[31m@example.com.";
    let goes_on = "Rail could not confirm the stop of hints for w\\u{1b}[31m@example.com. \
                   Open Learning to check it.";
    for (closes, before, result, told) in [
        (false, rows(0, 3), Ok(allowed(&[ADDRESS])), on),
        (true, rows(0, 3), Ok(allowed(&[ADDRESS])), on),
        (true, rows(0, 3), Err(no_answer()), failed),
        (false, tested_rows(), Ok(allowed(&[])), off),
        (true, tested_rows(), Ok(allowed(&[])), off),
        (true, tested_rows(), Err(no_answer()), goes_on),
    ] {
        let mut f = CaptureFixture::new();
        let SplitReply::Learning(mut shown) = before else {
            unreachable!()
        };
        shown.accounts[0].account = ADDRESS.into();
        let seq = change(&mut f, SplitReply::Learning(shown), "hy");
        if closes {
            close(&mut f);
        }
        drop(f.screen.split_answer(seq, result));
        assert_eq!(f.screen.status.notice(), Some(told), "closes: {closes}");
    }
}

/// Answer what Teach me reads for this conversation, and return the window.
async fn taught(
    f: &mut CaptureFixture,
    sent: Vec<Effect>,
    number: usize,
    rules: SplitReply,
) -> String {
    drop(deliver(&mut f.screen, execute(sent).await));
    let seq = f.rules_seq();
    drop(f.screen.split_answer(seq, Ok(rules)));
    let page = drawn(f);
    let (_, window) = f.screen.split.manager.as_ref().expect("Teach me is open");
    assert_eq!(window.teach_thread(), Some(&f.targets[number]), "{page}");
    page
}

/// Jev is certain against a lesson that would file this mail.
fn doubt() -> HintSeen {
    HintSeen {
        included: true,
        form: HintForm::Soft,
        arm: HintArm::Check,
        with: Some(JevSays::Out),
        without: JevSays::Out,
        in_use: true,
        doubts_lesson: Some(true),
    }
}

/// Press `t` and answer what Teach me reads, with a doubt about these splits. The first
/// conversation is selected in the list.
async fn teach_the_waiting_mail(focus: Focus, doubts: &[usize]) -> (CaptureFixture, String) {
    let mut f = CaptureFixture::new();
    f.screen.focus = focus;
    let list = waiting(&f, &[1, 0]);
    open(&mut f, &list);
    drop(answer(&mut f, rows(0, 3)));

    let sent = press(&mut f, KeyCode::Char('t'));
    assert!(f.screen.split.manager.is_none(), "the page is closed");
    let opening = drawn(&f);
    assert!(
        opening.contains("Teach me") && opening.contains("Waiting 1"),
        "{opening}"
    );
    let SplitReply::TeachRead(mut read) = selected_rules(&f.targets[1]) else {
        unreachable!()
    };
    let doubts = doubts.iter().map(|split| listing().definitions[*split].id);
    read.hints = doubts.map(|split| (split, doubt())).collect();
    let page = taught(&mut f, sent, 1, SplitReply::TeachRead(read)).await;
    (f, page)
}

#[tokio::test]
async fn t_opens_teach_me_for_mail_that_is_not_selected() {
    // Another split can have a doubt too. The list names the split of the mail that waits.
    for doubts in [&[][..], &[0, 1]] {
        let (_, page) = teach_the_waiting_mail(Focus::List, doubts).await;
        assert!(page.contains("Waiting 1"), "{page}");
        assert!(
            page.contains("> Pending   Split 2"),
            "the split of the doubt\n{page}"
        );
    }
}

/// The palette opens the page from the sidebar too. Teach me needs the list.
#[tokio::test]
async fn t_from_the_sidebar_opens_teach_me_too() {
    let (f, page) = teach_the_waiting_mail(Focus::Sidebar, &[]).await;
    assert!(f.screen.focus == Focus::List);
    assert!(
        page.contains("Waiting 1") && page.contains("i Include once   e Exclude once"),
        "{page}"
    );
}

#[tokio::test]
async fn n_opens_the_next_waiting_conversation_and_then_none() {
    const NEXT: &str = "n Next: 1 more waits for your answer";
    let (mut f, page) = teach_the_waiting_mail(Focus::List, &[]).await;
    assert!(page.contains(NEXT), "{page}");

    let sent = press(&mut f, KeyCode::Char('n'));
    let opening = drawn(&f);
    assert!(
        opening.contains("Teach me") && opening.contains("Waiting 0"),
        "{opening}"
    );
    let rules = selected_rules(&f.targets[0]);
    let page = taught(&mut f, sent, 0, rules).await;
    assert!(
        page.contains(NEXT),
        "the first one is still without an answer\n{page}"
    );

    // The person answered the first one in another window.
    let left = waiting(&f, &[0]);
    drop(f.screen.read_split_snapshot());
    drop(listed(&mut f, left));
    assert!(!drawn(&f).contains("n Next"), "{}", drawn(&f));
    assert!(press(&mut f, KeyCode::Char('n')).is_empty());
    let (_, window) = f.screen.split.manager.as_ref().expect("the window stays");
    assert_eq!(window.teach_thread(), Some(&f.targets[0]));
}

/// The person opens Teach me for mail in the Inbox, and names no split.
#[tokio::test]
async fn teach_me_opens_at_the_split_with_a_doubt() {
    for (doubted, selected) in [
        (None, "> Pending   Split 1"),
        (Some(1), "> Excluded  Split 2"),
    ] {
        let mut f = CaptureFixture::new();
        let sent = f.screen.split_action(Action::SplitExplain).unwrap();
        let SplitReply::TeachRead(mut answer) = selected_rules(&f.targets[0]) else {
            unreachable!()
        };
        if let Some(split) = doubted.map(|split: usize| listing().definitions[split].id) {
            answer.hints.insert(split, doubt());
            let decided = answer.rules.resolutions.get_mut(&split).unwrap();
            decided.kind = ResolutionKind::Excluded;
            decided.source = ResolutionSource::Model;
        }
        let page = taught(&mut f, sent, 0, SplitReply::TeachRead(answer)).await;
        assert!(page.contains(selected), "{selected}\n{page}");
    }
}
