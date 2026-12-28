//! What the Learning page says when one of its requests fails, for each way in which it can fail.

use super::*;

const YES_FAILED: &str = "Rail could not confirm your yes. The table shows if hints are on.";
const STOP_FAILED: &str = "Rail could not confirm the stop. The table shows if hints are still on.";
const TEST_FAILED: &str = "Rail could not plan a new test. x tries again.";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    /// The daemon answers with an error that has a code.
    Code,
    /// The daemon or the window gives an error without a code.
    NoCode,
    /// The connection ends before the answer.
    Lost,
}

const WAYS: [Way; 3] = [Way::Code, Way::NoCode, Way::Lost];

fn fail(ui: &mut SplitUi, effect: &SplitEffect, way: Way) -> UiOutcome {
    match way {
        Way::Code => ui.command_failed(
            effect.ticket,
            Some(SplitErrorCode::StorageFailed),
            "the store is busy",
        ),
        Way::NoCode => ui.command_failed(effect.ticket, None, "the task was interrupted"),
        Way::Lost => ui.connection_lost(),
    }
}

/// A failed write reads the rows again. After a lost connection the next list does that.
fn read_after(ui: &mut SplitUi, outcome: UiOutcome, way: Way) -> SplitEffect {
    assert!(!outcome.close && outcome.notice.is_none(), "{way:?}");
    let read = if way == Way::Lost {
        assert!(outcome.effect.is_none(), "nothing can go out now");
        assert!(outcome.refresh, "the window asks for a new list");
        ui.refresh(list(2));
        ui.renew_learning()
    } else {
        outcome.effect
    };
    assert!(is_read(read.as_ref()), "{way:?}");
    read.unwrap()
}

fn newer() -> SplitReply {
    let mut newer = two_accounts();
    newer.view_revision = SplitViewRevision(2);
    SplitReply::Learning(newer)
}

fn home_is_allowed() -> SplitReply {
    SplitReply::HintConsent(SplitHintConsentResponse {
        accounts: vec![WORK.into(), HOME.into()],
    })
}

#[test]
fn a_failed_read_keeps_the_rows_and_r_reads_again() {
    for way in WAYS {
        let mut ui = page(two_accounts());
        ui.refresh(list(2));
        let read = ui.renew_learning().expect("a newer list");
        assert!(!screen(&ui).contains(READ_FAILED), "{way:?}");
        assert!(!screen(&ui).contains("r Read again"), "{way:?}");
        assert!(sends_nothing(&press(&mut ui, 'r')), "{way:?}");

        let outcome = fail(&mut ui, &read, way);
        assert!(sends_nothing(&outcome), "{way:?}: Rail does not loop");
        let text = screen(&ui);
        assert!(text.contains(READ_FAILED), "{way:?}\n{text}");
        assert!(text.contains("Billing"), "{way:?}: the old rows\n{text}");
        assert!(text.contains("r Read again"), "{way:?}\n{text}");

        let again = press(&mut ui, 'r').effect;
        assert!(is_read(again.as_ref()), "{way:?}");
        assert!(
            !screen(&ui).contains("r Read again"),
            "{way:?}: it runs already"
        );
        assert!(sends_nothing(&press(&mut ui, 'r')), "{way:?}: one read");
        reply(&mut ui, &again.unwrap(), newer());
        let text = screen(&ui);
        assert!(!text.contains(READ_FAILED), "{way:?}\n{text}");
        assert!(!text.contains("r Read again"), "{way:?}\n{text}");
    }
}

#[test]
fn a_failed_first_read_is_not_a_page_that_loads_or_is_empty() {
    for way in WAYS {
        let mut ui = SplitUi::new(list(1), FieldKeys::Readline);
        let first = ui.open_learning().effect.unwrap();
        fail(&mut ui, &first, way);
        let text = screen(&ui);
        assert!(text.contains(READ_FAILED), "{way:?}\n{text}");
        assert!(!text.contains(LOADING), "{way:?}\n{text}");
        assert!(
            !text.contains("No account uses hosted sorting"),
            "{way:?}\n{text}"
        );
        assert!(is_read(press(&mut ui, 'r').effect.as_ref()), "{way:?}");
        assert!(screen(&ui).contains(LOADING), "{way:?}\n{}", screen(&ui));
    }
}

#[test]
fn the_next_list_reads_again_after_a_failed_read() {
    for way in WAYS {
        let mut ui = SplitUi::new(list(1), FieldKeys::Readline);
        let first = ui.open_learning().effect.unwrap();
        fail(&mut ui, &first, way);
        ui.refresh(list(1));
        assert!(is_read(ui.renew_learning().as_ref()), "{way:?}: no rows");

        let mut ui = page(two_accounts());
        ui.refresh(list(2));
        let read = ui.renew_learning().unwrap();
        fail(&mut ui, &read, way);
        ui.refresh(list(2));
        assert!(is_read(ui.renew_learning().as_ref()), "{way:?}: old rows");
    }
}

/// The daemon has the approval, and the window shows rows from before it.
#[test]
fn a_list_of_the_same_view_reads_again_when_the_read_after_a_change_failed() {
    for way in WAYS {
        let mut ui = page(two_accounts());
        let yes = allow_home(&mut ui);
        let read = reply(&mut ui, &yes, home_is_allowed()).effect;
        fail(&mut ui, &read.expect("the rows are read again"), way);
        ui.refresh(list(1));
        assert!(is_read(ui.renew_learning().as_ref()), "{way:?}");
    }
}

#[test]
fn a_late_failure_of_a_read_does_not_end_the_change_after_it() {
    for way in [Way::Code, Way::NoCode] {
        let mut ui = page(two_accounts());
        ui.refresh(list(2));
        let read = ui.renew_learning().expect("a newer list");
        let yes = allow_home(&mut ui);
        assert!(sends_nothing(&fail(&mut ui, &read, way)), "{way:?}");
        let text = screen(&ui);
        assert!(text.contains("Saving..."), "{way:?}\n{text}");

        let outcome = reply(&mut ui, &yes, home_is_allowed());
        assert!(
            is_read(outcome.effect.as_ref()),
            "{way:?}: the answer counts"
        );
        let text = screen(&ui);
        assert!(!text.contains(YES_FAILED), "{way:?}\n{text}");
    }
}

#[test]
fn a_failed_yes_goes_back_to_the_table_and_reads_again() {
    for way in WAYS {
        let mut ui = page(two_accounts());
        let yes = allow_home(&mut ui);
        let outcome = fail(&mut ui, &yes, way);
        let text = screen(&ui);
        assert!(text.contains("CHOICES"), "{way:?}: the table\n{text}");
        assert!(text.contains(YES_FAILED), "{way:?}\n{text}");
        assert!(!text.contains(READ_FAILED), "{way:?}\n{text}");
        read_after(&mut ui, outcome, way);
    }
}

#[test]
fn a_failed_stop_says_that_hints_can_still_be_on() {
    for way in WAYS {
        let mut ui = page(two_accounts());
        let stop = stop_work(&mut ui);
        let outcome = fail(&mut ui, &stop, way);
        let text = screen(&ui);
        assert!(text.contains("CHOICES"), "{way:?}: the table\n{text}");
        assert!(text.contains(STOP_FAILED), "{way:?}\n{text}");
        read_after(&mut ui, outcome, way);
    }
}

#[test]
fn a_failed_new_test_says_so() {
    for way in WAYS {
        let mut ui = page(two_accounts());
        let wish = new_test(&mut ui);
        let outcome = fail(&mut ui, &wish, way);
        let text = screen(&ui);
        assert!(text.contains(TEST_FAILED), "{way:?}\n{text}");
        assert!(selected(&ui).starts_with("Needs reply"), "{way:?}\n{text}");
        read_after(&mut ui, outcome, way);
    }
}

#[test]
fn a_good_read_keeps_the_line_about_the_stop() {
    for way in WAYS {
        let mut ui = page(two_accounts());
        let stop = stop_work(&mut ui);
        let outcome = fail(&mut ui, &stop, way);
        let read = read_after(&mut ui, outcome, way);
        reply(&mut ui, &read, newer());
        let text = screen(&ui);
        assert!(text.contains(STOP_FAILED), "{way:?}\n{text}");
        assert!(!text.contains(READ_FAILED), "{way:?}\n{text}");

        new_test(&mut ui);
        let text = screen(&ui);
        assert!(
            !text.contains(STOP_FAILED),
            "{way:?}: the next change starts\n{text}"
        );
    }
}

#[test]
fn rows_that_show_the_change_end_the_line_about_it() {
    type Start = fn(&mut SplitUi) -> SplitEffect;
    let shows = |start: Start, line: &str, done: &dyn Fn(&mut SplitLearningResponse)| {
        for way in WAYS {
            let mut ui = page(two_accounts());
            let sent = start(&mut ui);
            let outcome = fail(&mut ui, &sent, way);
            assert!(screen(&ui).contains(line), "{way:?}\n{}", screen(&ui));
            let read = read_after(&mut ui, outcome, way);
            let mut newer = two_accounts();
            newer.view_revision = SplitViewRevision(2);
            done(&mut newer);
            reply(&mut ui, &read, SplitReply::Learning(newer));
            let text = screen(&ui);
            assert!(!text.contains("Rail could not"), "{way:?}\n{text}");
        }
    };
    shows(allow_home, YES_FAILED, &|answer| {
        answer.accounts[1].hints_allowed = true;
    });
    shows(stop_work, STOP_FAILED, &|answer| {
        answer.accounts[0].hints_allowed = false;
    });
    shows(new_test, TEST_FAILED, &|answer| {
        answer.accounts[0].splits[1].hint = SplitHintState::Planned;
    });
    // The result of another split says nothing about this one.
    shows(new_test, TEST_FAILED, &|answer| {
        let splits = &mut answer.accounts[0].splits;
        splits[0].hint = SplitHintState::NotBetter { test: tested() };
        splits[1].hint = SplitHintState::Planned;
    });
    shows(stop_work, STOP_FAILED, &|answer| {
        answer.accounts.remove(0);
    });
}

#[test]
fn after_a_lost_change_a_list_of_the_same_view_reads_again() {
    let mut ui = page(two_accounts());
    new_test(&mut ui);
    ui.connection_lost();
    ui.refresh(list(1));
    let read = ui.renew_learning();
    assert!(
        is_read(read.as_ref()),
        "nobody knows if the change is saved"
    );
    reply(
        &mut ui,
        &read.unwrap(),
        SplitReply::Learning(two_accounts()),
    );
    assert!(ui.renew_learning().is_none(), "the rows are current again");
}

#[test]
fn a_failed_read_after_a_failed_stop_shows_both_lines() {
    for way in WAYS {
        let mut ui = page(two_accounts());
        let stop = stop_work(&mut ui);
        let outcome = fail(&mut ui, &stop, way);
        let read = read_after(&mut ui, outcome, way);
        let outcome = fail(&mut ui, &read, way);
        assert!(sends_nothing(&outcome), "{way:?}: Rail does not loop");
        let text = screen(&ui);
        assert!(text.contains(STOP_FAILED), "{way:?}\n{text}");
        assert!(text.contains(READ_FAILED), "{way:?}\n{text}");
        assert!(text.contains("Billing"), "{way:?}: the old rows\n{text}");
    }
}

#[test]
fn an_answer_that_does_not_agree_is_a_failure() {
    let consent = |account: &str| {
        SplitReply::HintConsent(SplitHintConsentResponse {
            accounts: vec![account.into()],
        })
    };
    let shows = |ui: &mut SplitUi, sent: &SplitEffect, answer: SplitReply, line: &str| {
        let outcome = reply(ui, sent, answer);
        assert!(outcome.notice.is_none(), "{line}");
        assert!(is_read(outcome.effect.as_ref()), "{line}");
        assert!(screen(ui).contains(line), "{line}\n{}", screen(ui));
    };

    let mut ui = page(two_accounts());
    let yes = allow_home(&mut ui);
    shows(&mut ui, &yes, consent(WORK), YES_FAILED);
    let mut ui = page(two_accounts());
    let stop = stop_work(&mut ui);
    shows(&mut ui, &stop, consent(WORK), STOP_FAILED);
    let mut ui = page(two_accounts());
    let wish = new_test(&mut ui);
    shows(&mut ui, &wish, consent(WORK), TEST_FAILED);

    let mut ui = SplitUi::new(list(1), FieldKeys::Readline);
    let first = ui.open_learning().effect.unwrap();
    assert!(sends_nothing(&reply(&mut ui, &first, consent(WORK))));
    assert!(screen(&ui).contains(READ_FAILED), "{}", screen(&ui));
}

#[test]
fn a_lost_connection_keeps_an_open_question_and_its_answer_goes_out() {
    let mut ui = page(two_accounts());
    press(&mut ui, 'h');
    let question = screen(&ui);
    assert!(ui.connection_lost().refresh);
    assert_eq!(screen(&ui), question);
    let stop = press(&mut ui, 'y').effect;
    assert!(
        matches!(stop, Some(SplitEffect { command: SplitCommand::HintConsent(request), .. })
            if request.account == WORK && !request.allow),
        "a stop never waits for a new list"
    );
}
