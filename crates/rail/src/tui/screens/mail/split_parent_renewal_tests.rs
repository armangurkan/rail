//! A preview that a change of the mailbox retired is renewed from the tick, through the real
//! MailScreen: no key press, at most one preview at a time, an Enter kept as a wish.

use super::*;

/// The renewal interval of the design brief (2 s) in ticks of the TUI loop.
const INTERVAL_TICKS: usize =
    (std::time::Duration::from_secs(2).as_millis() / crate::tui::run::TICK.as_millis()) as usize;

fn ticks(screen: &mut MailScreen, count: usize) -> Vec<Effect> {
    (0..count).flat_map(|_| screen.update(Msg::Tick)).collect()
}

fn manager_requests(screen: &MailScreen) -> Vec<u64> {
    screen
        .split
        .pending
        .iter()
        .filter_map(|(seq, pending)| matches!(pending, Pending::Manage { .. }).then_some(*seq))
        .collect()
}

fn changed(screen: &mut MailScreen, view: i64) {
    let notice = SplitChangedNotice {
        view_revision: SplitViewRevision(view),
    };
    drop(screen.on_daemon(DaemonEvent::SplitChanged(notice)));
}

fn status(screen: &mut MailScreen, pending_count: u64) {
    let notice = SplitStatusNotice {
        state: SplitFeatureState::Ready,
        pending_count,
        error_count: 0,
        next_retry_at: None,
    };
    drop(screen.on_daemon(DaemonEvent::SplitStatus(notice)));
}

/// Answers the parent's split lists at `view` until the window has a current list.
fn fresh_list(screen: &mut MailScreen, view: i64) {
    for _ in 0..3 {
        drop(screen.refresh_split_snapshot());
        let seq = screen.split.latest_list;
        if !screen.split.pending.contains_key(&seq) {
            break;
        }
        let mut value = screen.split.snapshot.clone().unwrap();
        value.view_revision = SplitViewRevision(view);
        if let Some((_, pending, errors, retry)) = screen.split.last_status {
            value.service_status.pending_count = pending;
            value.service_status.error_count = errors;
            value.service_status.next_retry_at = retry;
        }
        drop(reply(screen, seq, Ok(SplitReply::List(value))));
    }
    assert!(screen.split.snapshot_current, "the fresh list is accepted");
    assert!(!list_pending(screen) && !screen.split.snapshot_due);
}

fn answer(scope: SplitScope, view: i64, affected: u64) -> SplitReply {
    let mut value = preview(scope);
    value.view_revision = SplitViewRevision(view);
    value.affected_conversations = affected;
    SplitReply::Preview(value)
}

async fn current(scope: SplitScope) -> Fixture {
    let mut fixture = mounted(scope).await;
    let seq = start_preview(&mut fixture.screen, false);
    drop(reply(
        &mut fixture.screen,
        seq,
        Ok(SplitReply::Preview(preview(scope))),
    ));
    assert_ready(&fixture.screen, scope);
    fixture
}

fn drawn_at(screen: &MailScreen, width: u16, height: u16) -> String {
    snapshot(width, height, |frame| screen.view(frame, &Theme::default()))
}

fn updating(affected: u64) -> String {
    format!("Preview: {affected} conversations affected. Updating...")
}

/// One tick after the fresh list starts exactly one Preview for the unchanged choice.
fn renewal_starts(screen: &mut MailScreen) -> u64 {
    let effects = ticks(screen, 1);
    assert_eq!(
        effects.len(),
        1,
        "the tick renews the preview without a key"
    );
    drop(effects);
    let seq = manager_seq(screen, false);
    let ui = &screen.split.manager.as_ref().unwrap().1;
    assert!(ui.is_busy(), "the renewal runs in the window");
    seq
}

#[tokio::test]
async fn split_renewal_tick_renews_a_preview_that_a_new_view_retired() {
    let mut fixture = current(SplitScope::Sender).await;
    let screen = &mut fixture.screen;
    changed(screen, 2);
    assert!(
        screen
            .split
            .manager
            .as_ref()
            .unwrap()
            .1
            .route()
            .unwrap()
            .preview
            .is_none(),
        "the newer view retires the preview"
    );
    for (width, height) in [(90, 24), (150, 40)] {
        let drawn = drawn_at(screen, width, height);
        assert!(drawn.contains(&updating(2)), "{drawn}");
    }
    assert!(
        ticks(screen, INTERVAL_TICKS * 2).is_empty(),
        "no Preview before the fresh list"
    );
    fresh_list(screen, 2);
    assert!(frame(screen).contains(&updating(2)), "{}", frame(screen));
    let seq = renewal_starts(screen);
    assert!(frame(screen).contains(&updating(2)), "{}", frame(screen));
    assert!(
        ticks(screen, INTERVAL_TICKS * 2).is_empty(),
        "one preview runs"
    );
    drop(reply(screen, seq, Ok(answer(SplitScope::Sender, 2, 3))));
    let drawn = frame(screen);
    assert!(
        drawn.contains("Preview: 3 conversations affected."),
        "{drawn}"
    );
    assert!(!drawn.contains("Updating..."), "{drawn}");
    focus_submit(screen);
    assert!(frame(screen).contains("> Move"));
    fixture.stop().await;
}

#[tokio::test]
async fn split_renewal_counter_notice_waits_for_the_retired_preview_answer() {
    let mut fixture = current(SplitScope::Domain).await;
    let screen = &mut fixture.screen;
    changed(screen, 2);
    fresh_list(screen, 2);
    let first = renewal_starts(screen);
    // A counter notice cancels the running renewal in the window; its answer is still due.
    status(screen, 7);
    fresh_list(screen, 2);
    assert!(
        ticks(screen, INTERVAL_TICKS * 3).is_empty(),
        "no second preview while the first one still runs"
    );
    assert_eq!(manager_requests(screen), vec![first]);
    drop(reply(screen, first, Ok(answer(SplitScope::Domain, 2, 4))));
    assert!(manager_requests(screen).is_empty());
    let effects = ticks(screen, INTERVAL_TICKS);
    assert_eq!(effects.len(), 1, "the renewal follows the late answer");
    drop(effects);
    let seq = manager_seq(screen, false);
    drop(reply(screen, seq, Ok(answer(SplitScope::Domain, 2, 5))));
    assert!(frame(screen).contains("Preview: 5 conversations affected."));
    fixture.stop().await;
}

#[tokio::test]
async fn split_renewal_many_changes_start_one_preview_per_interval() {
    let mut fixture = current(SplitScope::Sender).await;
    let screen = &mut fixture.screen;
    let mut started = 0;
    let cycles = 16;
    for cycle in 0..cycles {
        let view = cycle + 2;
        changed(screen, view);
        for seq in manager_requests(screen) {
            drop(reply(
                screen,
                seq,
                Ok(answer(SplitScope::Sender, view - 1, 2)),
            ));
        }
        fresh_list(screen, view);
        assert!(frame(screen).contains(&updating(2)), "{}", frame(screen));
        started += ticks(screen, 2).len();
        assert!(
            manager_requests(screen).len() <= 1,
            "at most one preview runs"
        );
    }
    let elapsed = usize::try_from(cycles).unwrap() * 2;
    assert!(
        started >= 2,
        "renewals continue during a busy sync: {started}"
    );
    assert!(
        started <= elapsed / INTERVAL_TICKS + 1,
        "{started} previews in {elapsed} ticks"
    );
    fixture.stop().await;
}

#[tokio::test]
async fn split_renewal_enter_while_updating_moves_once_the_same_number_returns() {
    let mut fixture = current(SplitScope::Sender).await;
    let screen = &mut fixture.screen;
    focus_submit(screen);
    changed(screen, 2);
    assert!(screen.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert!(
        screen.split.pending.is_empty(),
        "Enter sends nothing at once"
    );
    let drawn = frame(screen);
    assert!(drawn.contains(&updating(2)), "{drawn}");
    assert!(
        drawn.contains("Kept: Rail applies this when the update shows the same number."),
        "{drawn}"
    );
    fresh_list(screen, 2);
    let seq = renewal_starts(screen);
    let effects = reply(screen, seq, Ok(answer(SplitScope::Sender, 2, 2)));
    assert_eq!(
        effects.len(),
        1,
        "the kept Enter applies the confirmed preview"
    );
    drop(effects);
    let route = manager_seq(screen, true);
    let token = UndoToken::new();
    drop(reply(screen, route, Ok(committed(token))));
    assert!(screen.status.notice().unwrap().contains("Undo"));
    fixture.stop().await;
}

#[tokio::test]
async fn split_renewal_enter_while_updating_never_applies_another_number() {
    let mut fixture = current(SplitScope::Domain).await;
    let screen = &mut fixture.screen;
    focus_submit(screen);
    changed(screen, 2);
    fresh_list(screen, 2);
    let seq = renewal_starts(screen);
    assert!(screen.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert!(frame(screen).contains("Kept: Rail applies this"));
    let effects = reply(screen, seq, Ok(answer(SplitScope::Domain, 2, 9)));
    assert!(effects.is_empty(), "another number is never applied");
    assert!(manager_requests(screen).is_empty());
    let drawn = frame(screen);
    assert!(
        drawn.contains("Preview: 9 conversations affected."),
        "{drawn}"
    );
    assert!(
        drawn.contains("The number changed. Enter applies the new number."),
        "{drawn}"
    );
    let commit = screen.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(commit.len(), 1, "Enter applies the number now shown");
    drop(commit);
    manager_seq(screen, true);
    fixture.stop().await;
}

#[tokio::test]
async fn split_renewal_closing_the_window_ends_the_renewal() {
    let mut fixture = current(SplitScope::Sender).await;
    let screen = &mut fixture.screen;
    changed(screen, 2);
    fresh_list(screen, 2);
    let seq = renewal_starts(screen);
    assert!(screen.update(Msg::Key(key(KeyCode::Esc))).is_empty());
    let ui = &screen.split.manager.as_ref().expect("still open").1;
    assert_eq!(ui.page(), crate::tui::screens::mail::splits::Page::Manage);
    assert!(screen.update(Msg::Key(key(KeyCode::Esc))).is_empty());
    assert!(screen.split.manager.is_none(), "the next Esc closes it");
    assert!(ticks(screen, INTERVAL_TICKS * 2).is_empty());
    assert!(reply(screen, seq, Ok(answer(SplitScope::Sender, 2, 2))).is_empty());
    assert!(ticks(screen, INTERVAL_TICKS * 2).is_empty());
    fixture.stop().await;
}

#[tokio::test]
async fn split_renewal_definition_change_asks_for_a_new_preview_by_hand() {
    let mut fixture = current(SplitScope::Domain).await;
    let screen = &mut fixture.screen;
    focus_submit(screen);
    changed(screen, 2);
    let mut value = screen.split.snapshot.clone().unwrap();
    value.revision = ConfigRevision::from_bytes(b"peer edit");
    value.view_revision = SplitViewRevision(2);
    drop(screen.refresh_split_snapshot());
    let seq = screen.split.latest_list;
    drop(reply(screen, seq, Ok(SplitReply::List(value))));
    let drawn = frame(screen);
    assert!(
        drawn.contains("Preview required before applying this rule."),
        "{drawn}"
    );
    assert!(
        drawn.contains("> Preview") && !drawn.contains("(unavailable)"),
        "{drawn}"
    );
    assert!(!drawn.contains("Updating..."), "{drawn}");
    assert!(
        ticks(screen, INTERVAL_TICKS * 2).is_empty(),
        "a changed rule is reviewed by hand"
    );
    fixture.stop().await;
}

/// Through the real screen while Rail renews: Shift-Tab reaches Cancel, Enter there leaves the
/// route, and the renewed answer with the same number applies nothing.
#[tokio::test]
async fn split_renewal_cancel_through_the_screen_while_rail_renews() {
    let mut fixture = current(SplitScope::Sender).await;
    let screen = &mut fixture.screen;
    focus_submit(screen);
    changed(screen, 2);
    fresh_list(screen, 2);
    let seq = renewal_starts(screen);
    assert!(screen.update(Msg::Key(key(KeyCode::BackTab))).is_empty());
    let cancel = screen.update(Msg::Key(key(KeyCode::Enter)));
    assert!(cancel.is_empty(), "Cancel sends nothing");
    let ui = &screen.split.manager.as_ref().unwrap().1;
    assert_eq!(ui.page(), crate::tui::screens::mail::splits::Page::Manage);
    drop(reply(screen, seq, Ok(answer(SplitScope::Sender, 2, 2))));
    assert!(manager_requests(screen).is_empty(), "no Move is sent");
    assert!(ticks(screen, INTERVAL_TICKS * 2).is_empty());
    fixture.stop().await;
}
