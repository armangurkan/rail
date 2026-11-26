//! Parent correlation over actual StoreReader jobs. Rules replies are held/injected here;
//! real daemon mutations and public terminal actions are covered by the E01 journey.

use rail_core::splits::{
    ConfigRevision, RulesRevision, SplitDefinition, SplitViewRevision, ThreadRef,
};
use rail_core::store::Store;

use super::*;
use crate::tui::screens::mail::selection::Picked;
use crate::tui::test_util::inbox_threads;

#[path = "split_bulk_teach_parent_tests.rs"]
mod bulk_teach;

fn listing() -> SplitListResponse {
    SplitListResponse {
        revision: ConfigRevision::from_bytes(b"capture-parent"),
        view_revision: SplitViewRevision(0),
        rules_revision: RulesRevision(0),
        feature_state: SplitFeatureState::Ready,
        definitions: [1, 2]
            .map(|n| SplitDefinition {
                id: format!("00000000-0000-4000-8000-{n:012}").parse().unwrap(),
                name: format!("Split {n}"),
                question: "Needs attention".into(),
                filter: String::new(),
                enabled: true,
                hide_empty: false,
                remove_from_unsorted: true,
                lower: 0.3,
                upper: 0.7,
            })
            .to_vec(),
        counts: SplitCounts {
            unsorted: Some(2),
            splits: Default::default(),
        },
        service_status: SplitServiceStatus {
            pause_reason: None,
            model: "jev-1.14.0".into(),
            pending_count: 0,
            error_count: 0,
            requests_started_today: 0,
            daily_request_limit: 2,
            next_retry_at: None,
            budget_reset_at: 1_800_000_000,
        },
    }
}

fn rules() -> SplitReply {
    let snapshot = listing();
    SplitReply::Rules(SplitRulesListResponse {
        revision: snapshot.revision,
        view_revision: snapshot.view_revision,
        rules_revision: snapshot.rules_revision,
        routing_sender: None,
        applicable_rules: vec![],
        question_versions: Default::default(),
        resolutions: Default::default(),
    })
}

fn selected_rules(thread: &ThreadRef) -> SplitReply {
    use rail_core::splits::{ResolutionKind, ResolutionSource, SplitResolution};
    let SplitReply::Rules(mut rules) = rules() else {
        unreachable!()
    };
    for split in listing().definitions {
        rules.resolutions.insert(
            split.id,
            SplitResolution {
                kind: ResolutionKind::Pending,
                source: ResolutionSource::None,
                probability: None,
                removal_safe: false,
            },
        );
    }
    crate::tui::screens::mail::splits::test_teach_reply(thread.clone(), rules)
}

struct CaptureFixture {
    _dir: tempfile::TempDir,
    store: Store,
    screen: MailScreen,
    targets: Vec<ThreadRef>,
}

impl CaptureFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::all_in(dir.path());
        let envelopes: Vec<_> = inbox_threads("w", 2)
            .into_iter()
            .map(|envelope| (0, envelope))
            .collect();
        let store = seed_store(
            &paths,
            &[("work", "w@example.com"), ("home", "h@example.com")],
            &envelopes,
        );
        store.conn().execute("INSERT INTO split_runtime(singleton,config_revision,dispatch_hash,enabled,ready,model,daily_request_limit) VALUES(1,?1,'synthetic',1,1,'jev-1.14.0',2)", [listing().revision.to_string()]).unwrap();
        store
            .conn()
            .execute_batch(
                "INSERT INTO split_accounts(account_id) VALUES(1);
            INSERT INTO split_thread_state(thread_id,incarnation) VALUES
            (1,'00000000-0000-4000-8000-000000000001'),
            (2,'00000000-0000-4000-8000-000000000002')
            ON CONFLICT(thread_id) DO UPDATE SET incarnation=excluded.incarnation;",
            )
            .unwrap();
        let targets = [1, 2]
            .map(|id| {
                rail_core::store::splits::thread_ref(store.conn(), id)
                    .unwrap()
                    .unwrap()
            })
            .to_vec();
        let connector = Connector::new(
            paths.clone(),
            Arc::new(|| {
                Err(OpError::internal(
                    "unit fixture never executes held Rules jobs",
                ))
            }),
        );
        let context = super::super::super::MailContext {
            link: DaemonLink::new(connector),
            ..mail_ctx(&paths, Arc::new(FakeDaemon::default()))
        };
        let mut screen = MailScreen::new(context, work_and_home());
        drop(screen.split_listed(listing()));
        let mut fixture = Self {
            _dir: dir,
            store,
            screen,
            targets,
        };
        fixture.select(0);
        fixture
    }

    fn select(&mut self, index: usize) {
        let reference = self.targets[index].clone();
        self.screen.actions.selection.clear();
        self.screen.actions.selection.add(&[(
            reference.thread_id,
            Picked {
                account_id: reference.account_id,
                starred: false,
                unread: true,
                split_ref: Some(reference),
            },
        )]);
    }

    async fn capture(&mut self, action: Action) -> Vec<TaskResult> {
        execute(self.screen.split_action(action).unwrap()).await
    }

    fn rules_seq(&self) -> u64 {
        self.screen
            .split
            .pending
            .iter()
            .find_map(|(seq, pending)| matches!(pending, Pending::Rules { .. }).then_some(*seq))
            .expect("held typed Rules request")
    }

    async fn awaiting_rules(&mut self) -> u64 {
        let reply = self.capture(Action::SplitMove).await;
        let jobs = deliver(&mut self.screen, reply);
        assert_eq!(jobs.len(), 1);
        drop(jobs);
        self.rules_seq()
    }
}

fn type_move_query(screen: &mut MailScreen) {
    for letter in ":Move to split".chars() {
        assert!(
            screen
                .update(Msg::Key(key(KeyCode::Char(letter))))
                .is_empty()
        );
    }
}

fn assert_move_query(screen: &MailScreen, listed: bool) {
    use crate::tui::test_util::snapshot;
    use crate::tui::theme::Theme;

    for (width, height) in [(90, 24), (150, 40)] {
        let drawn = snapshot(width, height, |frame| screen.view(frame, &Theme::default()));
        assert!(drawn.contains(":Move to split"));
        assert_eq!(drawn.contains("Nothing matches."), !listed);
        assert_eq!(
            drawn.matches("Move to split").count(),
            1 + usize::from(listed),
            "{drawn}"
        );
    }
}

#[tokio::test]
async fn split_teach_starts_a_selected_read_before_global_publication() {
    let mut f = CaptureFixture::new();
    let mut indexing = listing();
    indexing.feature_state = SplitFeatureState::Paused;
    indexing.service_status.pause_reason = Some(SplitPauseReason::ReconcilePending);
    indexing.counts.unsorted = None;
    drop(f.screen.split_listed(indexing));

    assert_eq!(
        f.screen.act(Action::SplitExplain).len(),
        1,
        "Teach must read the captured conversation while global counts are pending"
    );
    assert_eq!(
        f.screen.split.opening_teach.as_ref().unwrap().thread,
        f.targets[0]
    );
    assert_eq!(
        f.screen.split.snapshot.as_ref().unwrap().counts.unsorted,
        None
    );
}

#[tokio::test]
async fn split_teach_opens_during_indexing_and_validates_the_original_conversation() {
    use crate::tui::{test_util::snapshot, theme::Theme};

    let mut f = CaptureFixture::new();
    let mut indexing = listing();
    indexing.feature_state = SplitFeatureState::Paused;
    indexing.service_status.pause_reason = Some(SplitPauseReason::ReconcilePending);
    drop(f.screen.split_listed(indexing));
    let original = f.targets[0].clone();
    drop(f.screen.act(Action::SplitExplain));
    for (w, h) in [(1, 3), (40, 12), (90, 24), (150, 40)] {
        let frame = snapshot(w, h, |frame| f.screen.view(frame, &Theme::default()));
        if w >= 40 {
            assert!(
                frame.contains("Teach me") && frame.contains("Indexing"),
                "{frame}"
            );
            assert!(
                frame.contains("Esc") && !frame.contains("i Include"),
                "{frame}"
            );
        }
    }
    for keycode in ['i', 'e', 'u', 'r'] {
        assert!(
            f.screen
                .update(Msg::Key(key(KeyCode::Char(keycode))))
                .is_empty()
        );
    }
    assert_eq!(
        f.screen.split.pending.len(),
        1,
        "only the selected read is pending"
    );
    f.select(1);
    let seq = f.rules_seq();
    drop(f.screen.split_answer(seq, Ok(selected_rules(&original))));
    assert_eq!(
        f.screen.split.manager.as_ref().unwrap().1.teach_thread(),
        Some(&original)
    );
}

#[tokio::test]
async fn split_teach_escape_retires_pending_reads_before_the_next_open() {
    let mut f = CaptureFixture::new();
    let old = f.capture(Action::SplitExplain).await;
    drop(f.screen.update(Msg::Key(key(KeyCode::Esc))));
    f.select(1);
    let new = f.capture(Action::SplitExplain).await;
    assert!(deliver(&mut f.screen, old).is_empty());
    assert_eq!(deliver(&mut f.screen, new).len(), 1);
    let held = f.rules_seq();
    drop(f.screen.update(Msg::Key(key(KeyCode::Esc))));
    f.select(0);
    let newest = f.capture(Action::SplitExplain).await;
    assert!(f.screen.split_answer(held, Ok(rules())).is_empty());
    assert!(f.screen.split.manager.is_none());
    assert_eq!(
        f.screen.split.opening_teach.as_ref().unwrap().thread,
        f.targets[0]
    );
    drop(deliver(&mut f.screen, newest));
    let seq = f.rules_seq();
    drop(
        f.screen
            .split_answer(seq, Ok(selected_rules(&f.targets[0]))),
    );
    assert_eq!(
        f.screen.split.manager.as_ref().unwrap().1.teach_thread(),
        Some(&f.targets[0])
    );
}

#[tokio::test]
async fn split_teach_configured_f4_opens_from_a_fresh_inbox_before_the_indexing_list_arrives() {
    use crate::tui::data::DaemonEvent;
    use crate::tui::keys::Keymap;
    use crate::tui::{test_util::snapshot, theme::Theme};
    use rail_core::store::view::PageAt;

    for cancel in [true, false] {
        let mut f = CaptureFixture::new();
        let text = "[keys]\nsplit_explain = 'f4'\n";
        let path = std::path::Path::new("/test/config.toml");
        let config = rail_core::config::parse(text, path).unwrap();
        f.screen.ctx.keymap =
            Arc::new(Keymap::from_config(&config.keys, config.general.keymap, text, path).unwrap());
        f.store
            .conn()
            .execute("UPDATE split_runtime SET ready=0", [])
            .unwrap();
        f.screen.actions.selection.clear();
        let read = f
            .screen
            .read_list(PageAt::First, crate::tui::screens::mail::Place::Top);
        drop(deliver(&mut f.screen, execute(vec![read]).await));
        let row = f.screen.list.selected().unwrap();
        let target = row
            .split_ref
            .clone()
            .expect("the refreshed Inbox retains the full conversation identity");
        let subject = row.subject.clone();
        assert_eq!(
            f.store
                .thread_detail(target.thread_id)
                .unwrap()
                .unwrap()
                .split_ref,
            Some(target.clone())
        );

        drop(
            f.screen
                .on_daemon(DaemonEvent::SplitStatus(SplitStatusNotice {
                    state: SplitFeatureState::Paused,
                    pending_count: 1,
                    error_count: 0,
                    next_retry_at: None,
                })),
        );
        assert!(!f.screen.split.definitions_current && !f.screen.split.snapshot_current);
        drop(f.screen.update(Msg::Key(key(KeyCode::F(4)))));
        let seq = f.screen.split.latest_list;
        let frame = snapshot(90, 24, |frame| f.screen.view(frame, &Theme::default()));
        assert!(
            frame.contains("Teach me") && frame.contains(&subject) && frame.contains("Esc"),
            "{frame}"
        );
        assert!(f.screen.split.capture.is_none());
        if cancel {
            drop(f.screen.update(Msg::Key(key(KeyCode::Esc))));
        }
        let mut indexing = listing();
        indexing.feature_state = SplitFeatureState::Paused;
        indexing.service_status.pause_reason = Some(SplitPauseReason::ReconcilePending);
        let reads = f.screen.split_answer(seq, Ok(SplitReply::List(indexing)));
        let other = f
            .targets
            .iter()
            .position(|thread| thread != &target)
            .unwrap();
        f.select(other);
        if cancel {
            assert!(reads.is_empty() && f.screen.split.manager.is_none());
        } else {
            assert_eq!(reads.len(), 1);
            let seq = f.rules_seq();
            drop(f.screen.split_answer(seq, Ok(selected_rules(&target))));
            assert_eq!(
                f.screen.split.manager.as_ref().unwrap().1.teach_thread(),
                Some(&target)
            );
            let frame = snapshot(90, 24, |frame| f.screen.view(frame, &Theme::default()));
            assert!(
                frame.contains("i Include") && frame.contains("counts are still indexing"),
                "{frame}"
            );
        }
    }
}

#[tokio::test]
async fn split_teach_cold_inbox_can_open_and_cancel_before_the_first_split_snapshot() {
    use crate::tui::{test_util::snapshot, theme::Theme};

    let mut f = CaptureFixture::new();
    f.screen.split = SplitState::default();
    let first_list = f.screen.read_split_snapshot();
    assert_eq!(first_list.len(), 1);
    let seq = f.screen.split.latest_list;
    drop(f.screen.act(Action::SplitExplain));
    let frame = snapshot(90, 24, |frame| f.screen.view(frame, &Theme::default()));
    assert!(
        frame.contains("Teach me") && frame.contains("Esc Close"),
        "{frame}"
    );
    assert!(
        f.screen
            .update(Msg::Key(key(KeyCode::Char('e'))))
            .is_empty()
    );
    drop(f.screen.update(Msg::Key(key(KeyCode::Esc))));
    drop(f.screen.split_answer(seq, Ok(SplitReply::List(listing()))));
    assert!(f.screen.split.capture.is_none() && f.screen.split.manager.is_none());
}

#[tokio::test]
async fn split_teach_shows_the_selected_input_limit_and_sends_no_choice() {
    use crate::tui::{test_util::snapshot, theme::Theme};
    use rail_core::store::splits::SplitStoreError;
    for (error, cause) in [
        (SplitStoreError::InputLimited, "100 messages"),
        (
            SplitStoreError::RelatedInputLimited,
            "routing headers or folder",
        ),
        (SplitStoreError::CheckpointLimited, "configuration history"),
    ] {
        let mut f = CaptureFixture::new();
        let mut state = listing();
        state.feature_state = SplitFeatureState::Paused;
        state.service_status.pause_reason = Some(SplitPauseReason::ReconcilePending);
        drop(f.screen.split_listed(state));
        drop(f.screen.act(Action::SplitExplain));
        let seq = f.rules_seq();
        drop(f.screen.split_answer(seq, Err(error.into())));
        let frame = snapshot(90, 24, |frame| f.screen.view(frame, &Theme::default()));
        assert!(
            frame.contains(cause) && !frame.contains("i Include"),
            "{frame}"
        );
        for ch in ['i', 'e', 'u'] {
            assert!(f.screen.update(Msg::Key(key(KeyCode::Char(ch)))).is_empty());
        }
        assert!(f.screen.split.pending.is_empty());
    }
}

#[tokio::test]
async fn split_teach_missing_incarnation_requires_reselection_without_lookup() {
    let mut f = CaptureFixture::new();
    f.screen.actions.selection.clear();
    f.screen.actions.selection.add(&[(
        1,
        Picked {
            account_id: 1,
            starred: false,
            unread: true,
            split_ref: None,
        },
    )]);
    let before = f.screen.ctx.store.queries();
    assert!(f.screen.act(Action::SplitExplain).is_empty());
    assert_eq!(f.screen.ctx.store.queries(), before);
    assert!(
        f.screen
            .status
            .notice()
            .unwrap()
            .contains("no current split identity")
    );
    assert!(f.screen.split.capture.is_none() && f.screen.split.manager.is_none());
}

#[tokio::test]
async fn split_teach_pending_read_distinguishes_a_stale_publication_from_a_replaced_target() {
    use crate::tui::{test_util::snapshot, theme::Theme};

    let mut f = CaptureFixture::new();
    f.store
        .conn()
        .execute("UPDATE split_runtime SET ready=0", [])
        .unwrap();
    let answer = f.capture(Action::SplitExplain).await;
    assert_eq!(
        deliver(&mut f.screen, answer).len(),
        1,
        "a fresh list is requested"
    );
    let seq = f.screen.split.latest_list;
    assert!(
        f.screen
            .split_answer(seq, Ok(SplitReply::List(listing())))
            .is_empty(),
        "the same snapshot cannot loop"
    );
    let mut indexing = listing();
    indexing.feature_state = SplitFeatureState::Paused;
    indexing.service_status.pause_reason = Some(SplitPauseReason::ReconcilePending);
    drop(f.screen.split_listed(indexing));
    f.store.conn().execute_batch("UPDATE split_thread_state SET incarnation='00000000-0000-4000-8000-000000000003' WHERE thread_id=1").unwrap();
    let replacement = rail_core::store::splits::thread_ref(f.store.conn(), 1)
        .unwrap()
        .unwrap();
    assert_ne!(replacement, f.targets[0]);
    let seq = f.rules_seq();
    assert!(
        f.screen
            .split_answer(seq, Ok(selected_rules(&replacement)))
            .is_empty()
    );
    let frame = snapshot(90, 24, |frame| f.screen.view(frame, &Theme::default()));
    assert!(
        frame.contains("Could not load") && !frame.contains("i Include"),
        "{frame}"
    );
    assert!(
        f.screen
            .update(Msg::Key(key(KeyCode::Char('i'))))
            .is_empty()
    );
    assert!(f.screen.split.pending.is_empty());
}

#[tokio::test]
async fn split_teach_reconnect_discards_old_rules_and_rechecks_the_pinned_inbox_conversation() {
    let mut f = CaptureFixture::new();
    let local = f.capture(Action::SplitExplain).await;
    drop(deliver(&mut f.screen, local));
    let old_seq = f.rules_seq();
    f.screen.split_disconnected();
    assert!(f.screen.split_answer(old_seq, Ok(rules())).is_empty());
    f.select(1);
    drop(f.screen.split_reconnected());
    let attempts = f.screen.read_split_snapshot();
    assert_eq!(attempts.len(), 1);
    let seq = f.screen.split.latest_list;
    let fresh = f.screen.split_answer(seq, Ok(SplitReply::List(listing())));
    assert_eq!(deliver(&mut f.screen, execute(fresh).await).len(), 1);
    let current_seq = f.rules_seq();
    assert_ne!(old_seq, current_seq);
    drop(
        f.screen
            .split_answer(current_seq, Ok(selected_rules(&f.targets[0]))),
    );
    assert_eq!(
        f.screen.split.manager.as_ref().unwrap().1.teach_thread(),
        Some(&f.targets[0])
    );
}

#[tokio::test]
async fn split_teach_does_not_retarget_a_retired_source_while_opening() {
    use crate::tui::{test_util::snapshot, theme::Theme};

    let mut f = CaptureFixture::new();
    let mut indexing = listing();
    let id = indexing.definitions[0].id;
    f.screen.scope = ScopeChoice::Split {
        id,
        name: "Original split".into(),
    };
    indexing.feature_state = SplitFeatureState::Paused;
    indexing.service_status.pause_reason = Some(SplitPauseReason::ReconcilePending);
    drop(f.screen.split_listed(indexing));
    drop(f.screen.act(Action::SplitExplain));
    let mut ready = listing();
    ready.definitions.retain(|definition| definition.id != id);
    drop(f.screen.split_listed(ready));
    let frame = snapshot(90, 24, |frame| f.screen.view(frame, &Theme::default()));
    assert!(
        frame.contains("no longer available") && !frame.contains("i Include"),
        "{frame}"
    );
    assert!(
        f.screen
            .update(Msg::Key(key(KeyCode::Char('i'))))
            .is_empty()
    );
    assert!(f.screen.split.capture.is_none() && f.screen.split.pending.is_empty());
}

#[tokio::test]
async fn split_palette_current_reply_restores_the_typed_move_in_place() {
    use crate::tui::data::DaemonEvent;

    let mut f = CaptureFixture::new();
    let source = listing().definitions[0].id;
    f.screen.scope = ScopeChoice::Split {
        id: source,
        name: "Billing".into(),
    };
    assert_eq!(f.screen.read_split_snapshot().len(), 1);
    let held_seq = f.screen.split.latest_list;
    type_move_query(&mut f.screen);
    assert_move_query(&f.screen, false);
    let view_revision = SplitViewRevision(
        f.store
            .conn()
            .query_row(
                "UPDATE split_runtime SET view_revision=view_revision+1 WHERE singleton=1 RETURNING view_revision",
                [],
                |row| row.get(0),
            )
            .unwrap(),
    );
    let timer = f
        .screen
        .on_daemon(DaemonEvent::SplitChanged(SplitChangedNotice {
            view_revision,
        }));
    assert_eq!(timer.len(), 1);
    assert!(
        f.screen
            .split_answer(held_seq, Ok(SplitReply::List(listing())))
            .is_empty()
    );
    assert!(!f.screen.split.pending.contains_key(&held_seq));
    assert_move_query(&f.screen, false);
    let followup = deliver(&mut f.screen, execute(timer).await);
    assert!(!followup.is_empty());
    let current_seq = f.screen.split.latest_list;
    assert_ne!(current_seq, held_seq);
    assert!(f.screen.split.pending.contains_key(&current_seq));
    let current = SplitListResponse {
        view_revision,
        ..listing()
    };
    drop(
        f.screen
            .split_answer(current_seq, Ok(SplitReply::List(current))),
    );
    assert_move_query(&f.screen, true);

    let capture = f.screen.update(Msg::Key(key(KeyCode::Enter)));
    assert_eq!(capture.len(), 1, "one Enter captures the selection");
    assert!(f.screen.modal.is_none());
    let replies = execute(capture).await;
    assert_eq!(deliver(&mut f.screen, replies).len(), 1, "one rules read");
    let seq = f.rules_seq();
    let SplitReply::Rules(mut current_rules) = rules() else {
        unreachable!()
    };
    current_rules.view_revision = view_revision;
    drop(
        f.screen
            .split_answer(seq, Ok(SplitReply::Rules(current_rules))),
    );
    let route = f.screen.split.manager.as_ref().unwrap().1.route().unwrap();
    assert_eq!(
        route.threads.as_slice(),
        std::slice::from_ref(&f.targets[0])
    );
    assert_eq!(route.source, Some(source));
    assert!(!route.remove_only);
}

#[test]
fn split_palette_activation_rechecks_a_snapshot_invalidated_after_typing() {
    let mut f = CaptureFixture::new();
    type_move_query(&mut f.screen);
    assert_move_query(&f.screen, true);
    assert_eq!(f.screen.read_split_snapshot().len(), 1);
    assert!(f.screen.update(Msg::Key(key(KeyCode::Enter))).is_empty());
    assert!(f.screen.split.capture.is_none() && f.screen.split.manager.is_none());
    assert_move_query(&f.screen, false);
    let seq = f.screen.split.latest_list;
    drop(f.screen.split_answer(seq, Ok(SplitReply::List(listing()))));
    assert_move_query(&f.screen, true);
    assert_eq!(f.screen.update(Msg::Key(key(KeyCode::Enter))).len(), 1);
    assert!(f.screen.modal.is_none() && f.screen.split.capture.is_some());
}

#[test]
fn split_capture_public_entries_obey_focus_and_paused_action_policy() {
    let mut f = CaptureFixture::new();
    for label in [
        "Move to split",
        "Teach me",
        "Reset conversation split choices",
        "Retry split evaluation",
    ] {
        assert!(
            f.screen
                .palette_entries()
                .iter()
                .any(|entry| entry.text == label)
        );
    }
    assert!(!f.screen.split_action_available(Action::SplitRemove));
    f.screen.scope = ScopeChoice::Split {
        id: listing().definitions[0].id,
        name: "captured".into(),
    };
    assert!(f.screen.split_action_available(Action::SplitRemove));
    let mut paused = listing();
    paused.feature_state = SplitFeatureState::Paused;
    drop(f.screen.split_listed(paused));
    for action in [Action::SplitMove, Action::SplitRemove, Action::SplitReset] {
        assert!(!f.screen.split_action_available(action));
    }
    for action in [Action::SplitExplain, Action::SplitRetry] {
        assert!(f.screen.split_action_available(action));
    }
    f.screen.focus = super::super::super::Focus::Compose;
    assert!(!f.screen.split_action_available(Action::SplitExplain));
}

#[tokio::test]
async fn split_capture_late_local_answer_cannot_replace_newer_same_version_invocation() {
    let mut f = CaptureFixture::new();
    let first = f.capture(Action::SplitMove).await;
    f.select(1);
    let source = listing().definitions[0].id;
    f.screen.scope = ScopeChoice::Split {
        id: source,
        name: "captured".into(),
    };
    let second = f.capture(Action::SplitMove).await;
    f.screen.scope = ScopeChoice::Unified;
    f.select(0); // Selection and scope movement cannot retarget the captured invocation.
    drop(deliver(&mut f.screen, second));
    let seq = f.rules_seq();
    assert!(deliver(&mut f.screen, first).is_empty());
    drop(f.screen.split_answer(seq, Ok(rules())));
    let route = f.screen.split.manager.as_ref().unwrap().1.route().unwrap();
    assert_eq!(route.threads, vec![f.targets[1].clone()]);
    assert_eq!(route.source, Some(source));
}

#[tokio::test]
async fn split_capture_late_rules_cannot_mount_over_newer_same_version_invocation() {
    let mut f = CaptureFixture::new();
    let first = f.awaiting_rules().await;
    f.select(1);
    let second = f.awaiting_rules().await;
    assert!(f.screen.split_answer(first, Ok(rules())).is_empty());
    assert!(f.screen.split.manager.is_none());
    drop(f.screen.split_answer(second, Ok(rules())));
    assert_eq!(
        f.screen
            .split
            .manager
            .as_ref()
            .unwrap()
            .1
            .route()
            .unwrap()
            .threads,
        vec![f.targets[1].clone()]
    );
}

#[tokio::test]
async fn split_capture_rules_require_exact_config_rules_and_view_revisions() {
    for component in ["config", "rules", "older-view", "newer-view"] {
        let mut f = CaptureFixture::new();
        let seq = f.awaiting_rules().await;
        let SplitReply::Rules(mut answer) = rules() else {
            unreachable!()
        };
        match component {
            "config" => answer.revision = ConfigRevision::from_bytes(b"newer"),
            "rules" => answer.rules_revision.0 += 1,
            "older-view" => answer.view_revision.0 -= 1,
            _ => answer.view_revision.0 += 1,
        }
        assert!(
            f.screen
                .split_answer(seq, Ok(SplitReply::Rules(answer)))
                .is_empty()
        );
        assert!(f.screen.split.manager.is_none(), "{component}");
    }
}

#[tokio::test]
async fn split_capture_counter_updates_coalesce_while_move_checks_the_original_selection() {
    let mut f = CaptureFixture::new();
    type_move_query(&mut f.screen);
    let held = execute(f.screen.update(Msg::Key(key(KeyCode::Enter)))).await;
    let status = |pending_count| SplitStatusNotice {
        state: SplitFeatureState::Ready,
        pending_count,
        error_count: 0,
        next_retry_at: None,
    };
    assert!(f.screen.split_status_changed(status(2)).is_empty());
    f.select(1);
    assert_eq!(deliver(&mut f.screen, held).len(), 1);
    let seq = f.rules_seq();
    assert!(f.screen.split_status_changed(status(1)).is_empty());
    let reply = SplitEvent::Command {
        seq,
        result: Ok(rules()),
    };
    let effects = deliver(
        &mut f.screen,
        vec![TaskResult::Mail(MailEvent::Split(Box::new(reply)))],
    );
    let route = f.screen.split.manager.as_ref().unwrap().1.route().unwrap();
    assert_eq!(
        route.threads.as_slice(),
        std::slice::from_ref(&f.targets[0])
    );
    assert!(f.screen.split.capture.is_none());
    assert!(f.screen.split.snapshot_due && f.screen.requery_pending);
    assert_eq!(effects.len(), 1, "one debounced refresh after opening Move");
    assert_eq!(f.screen.split.last_status.unwrap().1, 1);
    assert!(f.screen.split.pending.is_empty(), "no mutation or replay");
}

#[tokio::test]
async fn split_capture_view_change_explains_cancellation_before_either_read_can_open_move() {
    for at_rules in [false, true] {
        let mut f = CaptureFixture::new();
        let local = f.capture(Action::SplitMove).await;
        let (local, rules_seq) = if at_rules {
            drop(deliver(&mut f.screen, local));
            (Vec::new(), Some(f.rules_seq()))
        } else {
            (local, None)
        };
        drop(f.screen.split_changed(SplitChangedNotice {
            view_revision: SplitViewRevision(1),
        }));
        assert!(deliver(&mut f.screen, local).is_empty());
        if let Some(seq) = rules_seq {
            assert!(f.screen.split_answer(seq, Ok(rules())).is_empty());
        }
        assert!(f.screen.split.capture.is_none() && f.screen.split.manager.is_none());
        assert!(f.screen.split.pending.is_empty());
        assert_eq!(
            f.screen.status.notice(),
            Some("The selected conversations or split choices changed. Refresh and try again.")
        );
    }
}

#[tokio::test]
async fn split_capture_same_revision_pause_retires_pending_rules() {
    let mut f = CaptureFixture::new();
    let seq = f.awaiting_rules().await;
    drop(f.screen.split_status_changed(SplitStatusNotice {
        state: SplitFeatureState::Paused,
        pending_count: 0,
        error_count: 0,
        next_retry_at: None,
    }));
    assert!(f.screen.split_answer(seq, Ok(rules())).is_empty());
    assert!(f.screen.split.manager.is_none());
    assert!(!f.screen.split_action_available(Action::SplitMove));
    assert!(
        f.screen
            .status
            .notice()
            .unwrap()
            .contains("Refresh and try again")
    );
}

#[tokio::test]
async fn split_capture_disconnect_retires_old_epoch_without_replay() {
    let mut f = CaptureFixture::new();
    let seq = f.awaiting_rules().await;
    f.screen.split_disconnected();
    drop(f.screen.split_reconnected());
    assert!(f.screen.split_answer(seq, Ok(rules())).is_empty());
    assert!(f.screen.split.manager.is_none());
    assert!(f.screen.split.capture.is_none());
    assert!(!f.screen.split_action_available(Action::SplitMove));
}

#[tokio::test]
async fn split_capture_new_modal_or_compose_owns_ui_over_delayed_replies() {
    use crate::tui::modals::Modal;
    for at_rules in [false, true] {
        for action in [
            Action::GlobalPalette,
            Action::GlobalHelp,
            Action::ListFilter,
            Action::ListCompose,
        ] {
            let mut f = CaptureFixture::new();
            let local = f.capture(Action::SplitMove).await;
            let (held_local, held_rules) = if at_rules {
                drop(deliver(&mut f.screen, local));
                (vec![], Some(f.rules_seq()))
            } else {
                (local, None)
            };
            if action == Action::ListCompose {
                f.screen.scope = ScopeChoice::Account(0);
            }
            drop(f.screen.act(action));
            if action != Action::GlobalHelp {
                for letter in "ownership".chars() {
                    drop(f.screen.update(Msg::Key(key(KeyCode::Char(letter)))));
                }
            }
            let was_filter = f.screen.filter_text.clone();
            let modal_kind = f.screen.modal.as_ref().map(std::mem::discriminant);
            let compose_cursor = f.screen.compose.as_ref().map(|composer| composer.cursor());
            let frames: Vec<_> = [(90, 24), (150, 40)]
                .map(|(width, height)| {
                    crate::tui::test_util::render_lines(width, height, |frame| {
                        f.screen.view(frame, &crate::tui::theme::Theme::default())
                    })
                })
                .into();
            let later = deliver(&mut f.screen, held_local);
            drop(later);
            if let Some(seq) = held_rules.or_else(|| {
                f.screen.split.pending.iter().find_map(|(seq, pending)| {
                    matches!(pending, Pending::Rules { .. }).then_some(*seq)
                })
            }) {
                drop(f.screen.split_answer(seq, Ok(rules())));
            }
            assert!(
                f.screen.split.manager.is_none(),
                "newer {action:?} owns the UI; at_rules={at_rules}"
            );
            assert_eq!(
                f.screen.modal.as_ref().map(std::mem::discriminant),
                modal_kind
            );
            assert_eq!(
                f.screen.compose.as_ref().map(|composer| composer.cursor()),
                compose_cursor
            );
            assert_eq!(f.screen.filter_text, was_filter);
            for ((width, height), before) in [(90, 24), (150, 40)].into_iter().zip(frames) {
                let after = crate::tui::test_util::render_lines(width, height, |frame| {
                    f.screen.view(frame, &crate::tui::theme::Theme::default())
                });
                assert_eq!(after, before, "newer UI text and status retain ownership");
            }
            if action == Action::ListFilter {
                assert!(matches!(f.screen.modal, Some(Modal::Filter(_))));
                assert_eq!(was_filter, "ownership");
            }
            if action == Action::ListCompose {
                assert!(compose_cursor.is_some());
            }
        }
    }
}

#[tokio::test]
async fn split_capture_rejects_deleted_and_recreated_numeric_id() {
    let mut f = CaptureFixture::new();
    f.store.conn().execute_batch("DELETE FROM threads WHERE id=1;
        INSERT INTO threads(id,account_id,remote_id) VALUES(1,1,'replacement');
        INSERT INTO split_thread_state(thread_id,incarnation) VALUES(1,'00000000-0000-4000-8000-000000000003');").unwrap();
    let answer = f.capture(Action::SplitMove).await;
    assert!(deliver(&mut f.screen, answer).is_empty());
    assert!(f.screen.split.manager.is_none());
    assert!(f.screen.split.capture.is_none());
    assert!(f.screen.status.notice().unwrap().contains("Refresh"));
}

#[tokio::test]
async fn split_capture_closing_the_newer_modal_does_not_revive_old_action() {
    for at_rules in [false, true] {
        let mut f = CaptureFixture::new();
        let local = f.capture(Action::SplitMove).await;
        let (local, rules_seq) = if at_rules {
            drop(deliver(&mut f.screen, local));
            (vec![], Some(f.rules_seq()))
        } else {
            (local, None)
        };
        drop(f.screen.update(Msg::Key(key(KeyCode::Char(':')))));
        assert!(f.screen.modal.is_some());
        drop(f.screen.update(Msg::Key(key(KeyCode::Esc))));
        assert!(f.screen.modal.is_none());
        assert!(deliver(&mut f.screen, local).is_empty());
        if let Some(seq) = rules_seq {
            assert!(f.screen.split_answer(seq, Ok(rules())).is_empty());
        }
        assert!(f.screen.split.manager.is_none());
    }
}

#[tokio::test]
async fn split_capture_pending_reply_read_already_owns_the_next_editor() {
    let mut f = CaptureFixture::new();
    let list = f.screen.read_list(
        rail_core::store::view::PageAt::First,
        crate::tui::screens::mail::Place::Top,
    );
    let replies = execute(vec![list]).await;
    drop(deliver(&mut f.screen, replies));
    let captured = f.capture(Action::SplitMove).await;
    let reply = f.screen.act(Action::ListReply);
    assert_eq!(reply.len(), 1, "actual source read is pending");
    assert!(f.screen.composing.pending.is_some());
    assert!(deliver(&mut f.screen, captured).is_empty());
    assert!(f.screen.split.manager.is_none());
    assert!(!f.screen.split_action_available(Action::SplitMove));
    drop(reply);
}

#[tokio::test]
async fn split_capture_missing_reference_never_looks_up_a_numeric_id() {
    let mut f = CaptureFixture::new();
    f.screen.actions.selection.clear();
    f.screen.actions.selection.add(&[(
        1,
        Picked {
            account_id: 1,
            starred: false,
            unread: true,
            split_ref: None,
        },
    )]);
    let before = f.screen.ctx.store.queries();
    assert!(f.capture(Action::SplitMove).await.is_empty());
    assert_eq!(f.screen.ctx.store.queries(), before);
    assert!(f.screen.split.capture.is_none());
}

#[tokio::test]
async fn split_capture_one_stale_target_rejects_the_whole_bulk_action() {
    let mut f = CaptureFixture::new();
    let second = f.targets[1].clone();
    f.screen.actions.selection.add(&[(
        2,
        Picked {
            account_id: 1,
            starred: false,
            unread: true,
            split_ref: Some(second),
        },
    )]);
    f.store.conn().execute_batch("UPDATE split_thread_state SET incarnation='00000000-0000-4000-8000-000000000003' WHERE thread_id=2").unwrap();
    let answer = f.capture(Action::SplitMove).await;
    assert!(deliver(&mut f.screen, answer).is_empty());
    assert!(f.screen.split.manager.is_none());
}

#[tokio::test]
async fn split_capture_retry_reports_authoritative_queue_and_pause_reply() {
    for (queued, paused, expected) in [
        (0, true, "paused; no retry"),
        (1, true, "queued; split evaluation is still paused"),
        (0, false, "No split evaluation retry"),
        (1, false, "retry queued"),
    ] {
        let mut f = CaptureFixture::new();
        let answer = f.capture(Action::SplitRetry).await;
        let effects = deliver(&mut f.screen, answer);
        assert_eq!(effects.len(), 1);
        drop(effects);
        assert!(f.screen.split.manager.is_none());
        let seq = *f.screen.split.pending.keys().next().unwrap();
        drop(f.screen.split_answer(
            seq,
            Ok(SplitReply::Retry(SplitRetryResponse {
                queued,
                paused_reason: paused.then_some(SplitPauseReason::BudgetPaused),
            })),
        ));
        assert!(f.screen.status.notice().unwrap().contains(expected));
        assert!(!f.screen.split_undo_available());
        assert!(
            f.screen
                .split
                .pending
                .values()
                .all(|pending| matches!(pending, Pending::List { .. }))
        );
    }
}

#[test]
fn split_capture_unavailable_split_repairs_only_the_matching_active_scope() {
    for active in [0, 1] {
        let mut f = CaptureFixture::new();
        f.screen.scope = ScopeChoice::Split {
            id: listing().definitions[active].id,
            name: "current".into(),
        };
        drop(f.screen.split_manager_outcome(
            1,
            UiOutcome {
                unavailable_split: Some(listing().definitions[0].id),
                ..UiOutcome::default()
            },
        ));
        assert_eq!(matches!(f.screen.scope, ScopeChoice::Unsorted), active == 0);
    }
}
