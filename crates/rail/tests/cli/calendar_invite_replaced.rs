//! `rsvp m<id>` with a note, whose message a sync replaces while the command waits: the command
//! reads Sam's invitation through a relay that holds the daemon's reply, Gmail's history then
//! removes Sam's message in one sync pass and adds Lee's invitation in the next, and only then
//! does the reply reach the command. The daemon refuses the number, nothing is queued for Lee,
//! and Lee's invitation has a number of its own.

use std::process::Stdio;
use std::time::Instant;

use rail_core::store::Store;
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    LIMIT, UID, ZONE, calendar_ics, calendar_mail, invitation_message, listed_until, serve_mail,
    stderr_of, tomorrow_at_ten,
};
use crate::calendar_read::{calendar, google, mocked, synced};
use crate::daemon::relay::{Relay, run_daemon};
use crate::sync::{API, store_tokens};
use crate::{
    StopsDaemon, WORK_FILE_BACKEND, bounded, finish_within, rail_cmd, stdout_of, write_config,
};

/// The UID of Lee's meeting, the invitation that arrives in place of Sam's.
const LEE_UID: &str = "board-review-91c4@example.com";
/// The note the answer carries.
const NOTE: &str = "Running ten minutes late.";

/// Google Calendar busy for every lookup of the meeting `uid`, so an answer to it stays queued.
async fn busy(server: &MockServer, uid: &str) {
    let busy = json!({"error": {
        "code": 503, "message": "busy",
        "errors": [{"domain": "global", "reason": "backendError", "message": "busy"}],
    }});
    Mock::given(method("GET"))
        .and(path("/calendar/v3/calendars/team/events"))
        .and(query_param("iCalUID", uid))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(busy)
                .insert_header("Retry-After", "0"),
        )
        .with_priority(1)
        .mount(server)
        .await;
}

/// Lee's invitation to "Board review" tomorrow, as Gmail serves it in `m2`.
fn lees_mail() -> Value {
    let ics = calendar_ics("REQUEST", LEE_UID, "Board review", tomorrow_at_ten()).replace(
        "CN=Sam:mailto:sam@example.com",
        "CN=Lee:mailto:lee@example.com",
    );
    let mut mail = calendar_mail("m2", "REQUEST", &ics);
    mail["payload"]["headers"][0]["value"] = json!("Invitation from Lee (m2)");
    mail["payload"]["headers"][1]["value"] = json!("Lee <lee@example.com>");
    mail
}

/// Gmail's history from `start`: `records`, the mailbox then at `next`.
async fn history(server: &MockServer, start: &str, records: Value, next: &str) {
    let body = json!({"history": records, "historyId": next});
    Mock::given(method("GET"))
        .and(path(format!("{API}/history")))
        .and(query_param("startHistoryId", start))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .with_priority(1)
        .mount(server)
        .await;
}

/// The store id of the message Gmail calls `remote`, while the store holds it.
fn stored(dir: &tempfile::TempDir, remote: &str) -> Option<i64> {
    let store = Store::open_reader(&dir.path().join("data").join("rail.db")).ok()?;
    let sql = "SELECT id FROM messages WHERE remote_id = ?1";
    (store.conn())
        .query_row(sql, [remote], |row| row.get(0))
        .ok()
}

/// Gmail's history removes Sam's `m1` in one sync pass and adds Lee's `m2` in the next, as two
/// records a pass apart; `rail sync` runs until the store holds Lee's invitation and not Sam's
/// message.
async fn sams_message_replaced_by_lees(dir: &tempfile::TempDir, server: &MockServer) {
    sams_message_replaced_in(dir, server, "t-m2").await;
}

/// As `sams_message_replaced_by_lees`, with Lee's invitation in Gmail's conversation `thread`.
async fn sams_message_replaced_in(dir: &tempfile::TempDir, server: &MockServer, thread: &str) {
    let mut lees = lees_mail();
    lees["threadId"] = json!(thread);
    serve_mail(server, "m2", lees).await;
    let removed = json!([{"id": "11", "messagesDeleted": [{"message": {"id": "m1"}}]}]);
    let added = json!([{"id": "12", "messagesAdded": [
        {"message": {"id": "m2", "threadId": thread, "labelIds": ["INBOX"]}},
    ]}]);
    history(server, "10", removed, "11").await;
    history(server, "11", added, "12").await;
    history(server, "12", json!([]), "12").await;
    let deadline = Instant::now() + LIMIT;
    while stored(dir, "m1").is_some() || stored(dir, "m2").is_none() {
        let out = bounded(mocked(&mut rail_cmd(dir), server, ZONE).args(["sync", "work"]));
        assert!(out.status.success(), "{out:?}");
        assert!(
            Instant::now() < deadline,
            "the sync never replaced m1 with m2"
        );
    }
    invitation_message(dir, "m2");
}

/// Google Calendar, busy for both meetings, and Gmail holding only Sam's invitation to "Budget
/// sync" tomorrow, in `m1`.
async fn sams_invitation() -> MockServer {
    let server = google(Vec::new()).await;
    let sams = calendar_ics("REQUEST", UID, "Budget sync", tomorrow_at_ten());
    serve_mail(&server, "m1", calendar_mail("m1", "REQUEST", &sams)).await;
    busy(&server, UID).await;
    busy(&server, LEE_UID).await;
    server
}

/// `rail calendar rsvp <message> accept --note NOTE` through `relay`, left running.
fn rsvp_through(
    relay: &Relay,
    dir: &tempfile::TempDir,
    server: &MockServer,
    message: &str,
) -> std::process::Child {
    (mocked(&mut rail_cmd(dir), server, ZONE))
        .env("RAIL_RUNTIME_DIR", relay.dir())
        .args(["calendar", "rsvp", message, "accept", "--note", NOTE])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// `rail calendar rsvp m<id> accept --note` reads Sam's invitation; while the daemon's reply
/// waits in the relay, a sync takes Sam's message away and stores Lee's invitation. Once the
/// reply goes on, the daemon refuses the answer with the words for a number without an
/// invitation, the command prints nothing on standard output, and no answer or note is queued.
/// `rail calendar invitations` lists Lee's invitation under a number of its own.
#[tokio::test]
async fn rsvp_queues_nothing_when_a_sync_replaced_its_message_while_it_waited() {
    let dir = tempfile::tempdir().unwrap();
    let _stops = StopsDaemon(&dir);
    let server = sams_invitation().await;
    write_config(&dir, &format!("{WORK_FILE_BACKEND}calendar = true\n"));
    store_tokens(&dir);
    let _daemon = run_daemon(&dir, |cmd| mocked(cmd, &server, ZONE));
    synced(&dir, &server);
    let line = listed_until(&dir, &server, "  no answer in Rail  m");
    let (_, number) = line.rsplit_once("  m").unwrap();

    let relay = Relay::start(&dir, &["calendar.invitations"]);
    let rsvp = rsvp_through(&relay, &dir, &server, &format!("m{number}"));
    relay.wait_answered("calendar.invitations", 0);
    sams_message_replaced_by_lees(&dir, &server).await;
    relay.release("calendar.invitations", 0);
    relay.wait_for("the daemon's reply to the answer", || {
        relay.answers("calendar.respond") == 1
    });
    let out = finish_within(rsvp, LIMIT);

    let queue = calendar(&dir, &server, &["queue"]);
    assert!(queue.status.success(), "{queue:?}");
    assert_eq!(
        stdout_of(&queue),
        "",
        "the answer and its note were queued for another invitation; rsvp said {out:?}"
    );
    assert_eq!(relay.requests("calendar.respond"), 1, "{out:?}");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(stdout_of(&out), "");
    let refusal = format!("no invitation in message {number}");
    assert!(stderr_of(&out).contains(&refusal), "{out:?}");
    let lees = listed_until(&dir, &server, "Board review");
    let (_, lees_number) = lees.rsplit_once("  m").unwrap();
    assert_ne!(
        lees_number, number,
        "Lee's invitation took the number of Sam's message"
    );
}

/// The same replacement while the answer box of mail's reader is open, in a pseudo-terminal.
#[cfg(target_os = "linux")]
#[path = "calendar_invite_reader.rs"]
mod reader;
