//! The sentence that the status line adds to a choice when Rail has learned from it.

use rail_core::ops::splits::{SplitLearnedNotice, SplitTeaching, SplitTeachingState as State};

use super::*;
use crate::tui::screens::mail::split_learned::sentence;
use crate::tui::screens::mail::status::NOTICE_TICKS;

const CLOSED: &str = "Split choices saved. Undo";

#[derive(Clone, Copy)]
enum Window {
    Open,
    Refreshing,
    Closed,
}

async fn moving(window: Window) -> (Fixture, u64) {
    let mut fixture = ready().await;
    let commit = confirm(&mut fixture.screen, window);
    (fixture, commit)
}

/// Confirm a move of one conversation in its window. The answer is on the way.
fn confirm(screen: &mut MailScreen, window: Window) -> u64 {
    let route = screen.split.manager.as_mut().unwrap().1.route_mut();
    assert!(route.unwrap().set_scope(SplitScope::Conversation));
    assert_eq!(screen.update(Msg::Key(key(KeyCode::Enter))).len(), 1);
    let commit = *screen.split.pending.keys().next_back().unwrap();
    match window {
        Window::Open => {}
        Window::Refreshing => assert_ne!(request(screen, false, false), commit),
        Window::Closed => {
            assert!(screen.update(Msg::Key(key(KeyCode::Esc))).is_empty());
            assert!(screen.split.manager.is_none());
        }
    }
    commit
}

/// The daemon has saved the move as rules revision 2.
fn save(screen: &mut MailScreen, commit: u64) -> String {
    save_as(screen, commit, 2)
}

fn save_as(screen: &mut MailScreen, commit: u64, revision: i64) -> String {
    answered(screen, commit, (SplitScope::Conversation, revision))
}

fn answered(screen: &mut MailScreen, commit: u64, (scope, revision): (SplitScope, i64)) -> String {
    let answer = SplitRouteResponse {
        view_revision: SplitViewRevision(screen.split.known_revision + 1),
        rules_revision: RulesRevision(revision),
        undo_token: UndoToken::new(),
        affected_conversations: 1,
        selected_outcomes: vec![outcome(scope)],
    };
    drop(reply(screen, commit, Ok(SplitReply::Route(answer))));
    screen.status.notice().expect("a saved choice").to_string()
}

async fn moved(window: Window) -> (Fixture, String) {
    let (mut fixture, commit) = moving(window).await;
    let said = save(&mut fixture.screen, commit);
    (fixture, said)
}

fn report(since: i64, through: i64, effect: Option<(State, u32)>) -> SplitLearnedNotice {
    SplitLearnedNotice {
        since: RulesRevision(since),
        through: RulesRevision(through),
        effect: effect.map(|(state, followers)| SplitTeaching { state, followers }),
        teaches_similar: true,
    }
}

const TWELVE: Option<(State, u32)> = Some((State::Teaches, 12));

/// What the status line says after `report`.
fn after(screen: &mut MailScreen, report: SplitLearnedNotice) -> Option<String> {
    let learned = MailEvent::Daemon(DaemonEvent::SplitLearned(report));
    drop(event(screen, learned));
    screen.status.notice().map(str::to_string)
}

fn pass(screen: &mut MailScreen, ticks: usize) {
    screen.tick += ticks;
    screen.status.tick(screen.tick);
}

#[tokio::test]
async fn the_count_joins_the_standing_notice() {
    for (window, first, then) in [
        (
            Window::Open,
            "Moved to Needs reply. Undo",
            "Moved to Needs reply. 12 similar conversations follow. Undo",
        ),
        (
            Window::Refreshing,
            "Split choices saved. Refreshing the current result.",
            "Split choices saved. 12 similar conversations follow. Undo",
        ),
        (
            Window::Closed,
            CLOSED,
            "Split choices saved. 12 similar conversations follow. Undo",
        ),
    ] {
        let (mut fixture, said) = moved(window).await;
        let screen = &mut fixture.screen;
        assert_eq!(said, first);
        assert_eq!(after(screen, report(1, 2, TWELVE)).as_deref(), Some(then));
        assert_eq!(screen.act(Action::GlobalUndo).len(), 1, "{then}");
        fixture.stop().await;
    }
}

#[tokio::test]
async fn a_report_before_the_answer_counts_too() {
    let (mut fixture, commit) = moving(Window::Closed).await;
    let screen = &mut fixture.screen;
    let before = screen.status.notice().map(str::to_string);
    let one = report(1, 2, Some((State::Teaches, 1)));
    assert_eq!(after(screen, one), before);
    // Rail has read new mail of an old choice. That says nothing about this one.
    assert_eq!(after(screen, report(2, 2, None)), before);
    assert_eq!(
        save(screen, commit),
        "Split choices saved. 1 similar conversation follows. Undo"
    );
    fixture.stop().await;
}

#[tokio::test]
async fn a_report_from_before_the_choice_does_not_count() {
    let mut fixture = ready().await;
    let screen = &mut fixture.screen;
    // The numbers start again after "Delete saved split data", so a later choice can get 2.
    assert_eq!(after(screen, report(1, 2, TWELVE)), None);
    let commit = confirm(screen, Window::Closed);
    assert_eq!(save(screen, commit), CLOSED);
    fixture.stop().await;
}

#[tokio::test]
async fn a_report_of_another_choice_changes_nothing() {
    let (mut fixture, said) = moved(Window::Closed).await;
    let screen = &mut fixture.screen;
    for (since, through) in [(0, 1), (2, 3)] {
        let other = report(since, through, TWELVE);
        assert_eq!(after(screen, other).as_deref(), Some(said.as_str()));
    }
    let own = after(screen, report(1, 3, TWELVE)).unwrap();
    assert!(own.contains("12 similar conversations follow."), "{own}");
    pass(screen, 21);
    let again = after(screen, report(1, 3, TWELVE));
    assert_eq!(again, None, "one choice is reported once");
    fixture.stop().await;
}

#[tokio::test]
async fn a_late_answer_leaves_the_newer_choice_alone() {
    let (mut fixture, older) = moving(Window::Closed).await;
    let screen = &mut fixture.screen;
    open_move(screen);
    let newer = confirm(screen, Window::Closed);
    save_as(screen, newer, 3);
    save_as(screen, older, 2);
    assert_eq!(
        after(screen, report(1, 3, TWELVE)).as_deref(),
        Some("Split choices saved. 12 similar conversations follow. Undo")
    );
    fixture.stop().await;
}

#[tokio::test]
async fn another_notice_stays() {
    let (mut fixture, _) = moved(Window::Closed).await;
    let screen = &mut fixture.screen;
    screen.status.notify("Archived. Undo", screen.tick);
    let standing = after(screen, report(1, 2, TWELVE));
    assert_eq!(standing.as_deref(), Some("Archived. Undo"));
    fixture.stop().await;
}

#[tokio::test]
async fn a_late_report_shows_without_undo_when_undo_ended() {
    for (ticks, then) in [
        (
            21,
            "Split choices saved. 12 similar conversations follow. Undo",
        ),
        (
            2_400,
            "Split choices saved. 12 similar conversations follow.",
        ),
    ] {
        let (mut fixture, _) = moved(Window::Closed).await;
        let screen = &mut fixture.screen;
        pass(screen, ticks);
        assert_eq!(screen.status.notice(), None, "the first notice has ended");
        assert_eq!(after(screen, report(1, 2, TWELVE)).as_deref(), Some(then));
        fixture.stop().await;
    }
}

#[tokio::test]
async fn a_choice_speaks_before_the_end_of_the_switch() {
    for (state, first) in [
        (
            State::Teaches,
            "Split choices saved. 12 similar conversations follow. Undo",
        ),
        (State::Pending, CLOSED),
    ] {
        let (mut fixture, commit) = moving(Window::Closed).await;
        let screen = &mut fixture.screen;
        let off = SplitLearnedNotice {
            teaches_similar: false,
            ..report(1, 1, None)
        };
        let ended = after(screen, off);
        assert_eq!(
            ended.as_deref(),
            Some("Your choices teach no similar mail now.")
        );
        assert_eq!(save(screen, commit), CLOSED);
        let both = after(screen, report(1, 2, Some((state, 12))));
        assert_eq!(both.as_deref(), Some(first));
        for _ in 0..=NOTICE_TICKS {
            drop(screen.update(Msg::Tick));
        }
        let then = screen.status.notice();
        assert_eq!(then, Some("Your choices teach similar mail now."));
        fixture.stop().await;
    }
}

/// Confirm a move whose preview is there. The answer is on the way.
fn submit(screen: &mut MailScreen) -> u64 {
    focus_submit(screen);
    assert_eq!(screen.update(Msg::Key(key(KeyCode::Enter))).len(), 1);
    manager_seq(screen, true)
}

/// Such a rule teaches nothing, so the report is about a choice before it.
#[tokio::test]
async fn a_rule_for_a_sender_or_a_domain_takes_no_count() {
    for scope in [SplitScope::Sender, SplitScope::Domain] {
        for report_first in [false, true] {
            let mut fixture = mounted(scope).await;
            let screen = &mut fixture.screen;
            let read = start_preview(screen, false);
            drop(reply(screen, read, Ok(SplitReply::Preview(preview(scope)))));
            let commit = submit(screen);
            if report_first {
                after(screen, report(1, 2, TWELVE));
            }
            let said = answered(screen, commit, (scope, 2));
            assert_eq!(said, "Moved to Needs reply. Undo", "{scope:?}");
            let then = after(screen, report(1, 2, TWELVE));
            assert_eq!(then.as_deref(), Some(said.as_str()), "{scope:?}");
            fixture.stop().await;
        }
    }
}

/// Undo takes the rule back now, so nothing speaks about the choice before it.
#[tokio::test]
async fn a_rule_after_a_choice_drops_the_count_of_the_choice() {
    let (mut fixture, _) = moved(Window::Closed).await;
    let screen = &mut fixture.screen;
    accept_list(screen, screen.split.latest_list);
    open_move(screen);
    accept_preview(screen);
    let rule = submit(screen);
    drop(answered(screen, rule, (SplitScope::Domain, 3)));
    pass(screen, NOTICE_TICKS + 1);
    assert_eq!(after(screen, report(1, 2, TWELVE)), None);
    fixture.stop().await;
}

#[tokio::test]
async fn an_undo_before_the_answer_keeps_its_own_notice() {
    let (mut fixture, commit) = moving(Window::Open).await;
    let screen = &mut fixture.screen;
    let waiting = screen.update(Msg::Key(key(KeyCode::Char('z'))));
    assert!(waiting.is_empty(), "the Undo waits for the answer");
    assert_eq!(save(screen, commit), "undoing…");
    let undoing = after(screen, report(1, 2, TWELVE));
    assert_eq!(undoing.as_deref(), Some("undoing…"));
    fixture.stop().await;
}

#[tokio::test]
async fn an_undo_drops_the_report() {
    let (mut fixture, _) = moved(Window::Closed).await;
    let screen = &mut fixture.screen;
    assert_eq!(screen.act(Action::GlobalUndo).len(), 1);
    pass(screen, 21);
    assert_eq!(after(screen, report(1, 2, TWELVE)), None);
    fixture.stop().await;
}

#[tokio::test]
async fn only_the_text_of_the_choice_itself_gets_the_sentence() {
    let mut fixture = ready().await;
    let screen = &mut fixture.screen;
    for (revision, said) in [
        (Some(RulesRevision(2)), None),
        (
            Some(RulesRevision(2)),
            Some("Choice saved. Checking current membership."),
        ),
        (None, Some(CLOSED)),
    ] {
        screen.choice_saved(Some(RulesRevision(2)), Some(CLOSED.into()));
        screen.status.notify("Archived. Undo", screen.tick);
        screen.choice_saved(revision, said.map(str::to_string));
        pass(screen, 21);
        assert_eq!(after(screen, report(1, 2, TWELVE)), None, "{said:?}");
    }
    fixture.stop().await;
}

/// After a move the old split can still learn, and similar mail leaves it.
fn nothing(reason: &str) -> String {
    format!("This split learns nothing: {reason}")
}

#[test]
fn each_state_has_its_sentence() {
    let only = |reason: &str| format!("Only this conversation: {reason}");
    for (state, followers, expected) in [
        (
            State::Teaches,
            12,
            "12 similar conversations follow.".into(),
        ),
        (State::Teaches, 1, "1 similar conversation follows.".into()),
        (State::Teaches, 0, "New similar mail follows.".into()),
        (State::Trains, 2, "2 similar conversations follow.".into()),
        (State::Trains, 1, "1 similar conversation follows.".into()),
        (
            State::Trains,
            0,
            "Your answer trains the local model.".into(),
        ),
        (
            State::Disagrees,
            0,
            "Similar choices disagree, so Jev decides.".into(),
        ),
        (State::SetAside, 0, "Similar mail stays where it is.".into()),
        (State::NoText, 0, only("its text is not loaded.")),
        (State::TooLong, 0, only("it is too long.")),
        (State::OwnMessage, 0, only("its last message is yours.")),
        (State::TooShort, 0, only("it has too few words.")),
        (State::Number, 0, nothing("the mail lacks its number.")),
        (State::Amount, 0, nothing("it asks about an amount.")),
        (State::LongQuestion, 0, nothing("its question is too long.")),
        (
            State::SavedExample,
            0,
            "Your saved example still teaches the opposite.".into(),
        ),
        (State::Older, 0, "Newer choices teach this split.".into()),
        (
            State::Filter,
            0,
            "This split files similar mail by its filter.".into(),
        ),
        (State::Pending, 0, String::new()),
        (State::Forgotten, 0, String::new()),
        (State::Off, 0, String::new()),
    ] {
        let said = sentence(SplitTeaching { state, followers }).unwrap_or_default();
        assert_eq!(said, expected, "{state:?} {followers}");
    }
}
