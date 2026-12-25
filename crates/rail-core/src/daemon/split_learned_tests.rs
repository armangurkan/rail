//! Rail works on a choice in the background. Each open window hears what came of it.

use super::*;
use crate::daemon::wire::Notification;
use crate::ops::splits::SplitTeachingState::{self, Off, Pending, Teaches};
use crate::splits::RulesRevision;
use tokio::sync::broadcast::Receiver;

/// Rail learns in the background. Only a failing test waits this long.
const LEARNS: Duration = Duration::from_secs(30);

async fn next_report(notices: &mut Receiver<Notification>) -> SplitLearnedNotice {
    let report = async {
        loop {
            let notice = notices.recv().await.unwrap();
            if notice.method == op::names::SPLIT_LEARNED {
                return serde_json::from_value(notice.params).unwrap();
            }
        }
    };
    let report = tokio::time::timeout(LEARNS, report).await;
    report.expect("a report about what Rail learned")
}

/// The report about the action with this revision.
async fn report_of(
    notices: &mut Receiver<Notification>,
    action: RulesRevision,
) -> SplitLearnedNotice {
    loop {
        let report = next_report(notices).await;
        if report.since < action && action <= report.through {
            return report;
        }
    }
}

fn effect(state: SplitTeachingState, followers: u32) -> Option<SplitTeaching> {
    Some(SplitTeaching { state, followers })
}

impl Session {
    async fn route(&self, request: SplitRouteRequest) -> RulesRevision {
        let moved = answer::<op::SplitRoute>(&self.client, &request, "a move").await;
        moved.rules_revision
    }

    /// Both conversations are about the same outage. One of them moves.
    fn conversation_move(&self) -> SplitRouteRequest {
        SplitRouteRequest {
            scope: SplitScope::Conversation,
            ..self.sender_move()
        }
    }

    async fn watch(&self, window: &DaemonClient) {
        let request = SplitListRequest::default();
        answer::<op::SplitList>(window, &request, "a list").await;
    }

    async fn switch_off(&mut self) {
        self.edit_by_hand("[general]", "[general]\nteach_similar=false");
        self.listed = super::super::super::teach::published(&self.client).await;
    }

    /// What Teach me says about the choice for a conversation, and if new choices teach.
    async fn teaching(&self, name: &str) -> (Option<SplitTeaching>, bool) {
        let request = self.teach_request(name);
        let read = answer::<op::SplitTeachRead>(&self.client, &request, "Teach me").await;
        (
            read.teaching.get(&self.split).copied(),
            read.teaches_similar,
        )
    }
}

#[tokio::test]
async fn a_move_reports_to_each_window_how_many_follow() {
    let session = Session::start().await;
    session.watch(&session.other).await;
    let mut here = session.client.notifications();
    let mut there = session.other.notifications();
    let action = session.route(session.conversation_move()).await;
    let report = report_of(&mut here, action).await;
    assert_eq!(report.effect, effect(Teaches, 1));
    assert!(report.teaches_similar);
    assert_eq!(report_of(&mut there, action).await, report);
    session.daemon.stop().await;
}

#[tokio::test]
async fn the_answer_to_a_move_does_not_wait_for_learning() {
    let session = Session::start().await;
    let mut notices = session.client.notifications();
    let go_on = session.hold_the_worker().await;
    let action = session.route(session.conversation_move()).await;
    let (teaching, _) = session.teaching("arrival").await;
    assert_eq!(teaching, effect(Pending, 0));
    go_on.send(()).unwrap();
    let report = report_of(&mut notices, action).await;
    assert_eq!(report.effect, effect(Teaches, 1));
    assert_eq!(session.teaching("arrival").await, (report.effect, true));
    session.daemon.stop().await;
}

#[tokio::test]
async fn a_rule_for_a_sender_reports_no_effect() {
    let session = Session::start().await;
    let mut notices = session.client.notifications();
    let action = session.route(session.sender_move()).await;
    assert_eq!(report_of(&mut notices, action).await.effect, None);
    session.daemon.stop().await;
}

#[tokio::test]
async fn a_window_that_opens_later_gets_no_old_report() {
    let mut session = Session::start().await;
    let mut notices = session.client.notifications();
    let before = session.route(session.conversation_move()).await;
    report_of(&mut notices, before).await;
    session.other = session.daemon.connect().await;
    let mut later = session.other.notifications();
    session.watch(&session.other).await;
    session.listed = super::super::super::teach::published(&session.client).await;
    let action = session.route(session.sender_move()).await;
    let report = next_report(&mut later).await;
    assert!(report.since >= before, "{report:?}");
    assert!(report.since < action);
    session.daemon.stop().await;
}

#[tokio::test]
async fn teach_me_knows_the_switch() {
    let mut session = Session::start().await;
    assert_eq!(session.teaching("arrival").await, (None, true));
    session.switch_off().await;
    session.route(session.conversation_move()).await;
    assert_eq!(session.teaching("arrival").await, (effect(Off, 0), false));
    session.daemon.stop().await;
}

/// `t` saves an example. It teaches also when the choices do not.
#[tokio::test]
async fn a_saved_example_is_not_off_without_the_switch() {
    let mut session = Session::start().await;
    session.switch_off().await;
    let go_on = session.hold_the_worker().await;
    let save = SplitTeachApplyRequest {
        learn_similar: true,
        ..session.correction().await
    };
    answer::<op::SplitTeachApply>(&session.client, &save, "a saved example").await;
    assert_eq!(
        session.teaching("example").await,
        (effect(Pending, 0), false)
    );
    go_on.send(()).unwrap();
    session.daemon.stop().await;
}

#[tokio::test]
async fn the_switch_is_reported_when_its_work_is_done() {
    let mut session = Session::start().await;
    let mut notices = session.client.notifications();
    let action = session.route(session.conversation_move()).await;
    report_of(&mut notices, action).await;
    session.switch_off().await;
    let report = loop {
        let report = next_report(&mut notices).await;
        if !report.teaches_similar {
            break report;
        }
    };
    assert_eq!((report.since, report.effect), (action, None));
    let reader = Store::open_reader(&session.paths.db_file()).unwrap();
    let lessons = "SELECT count(*) FROM split_personal_examples";
    let lessons: i64 = reader
        .conn()
        .query_row(lessons, [], |row| row.get(0))
        .unwrap();
    assert_eq!(lessons, 0);
    session.daemon.stop().await;
}
