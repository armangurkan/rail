//! The answer box of mail's reader, in the real binary in a pseudo-terminal, open on Sam's
//! invitation while a sync replaces its message. The conversation keeps an older plain mail;
//! Sam's invitation is its newest message and has the highest number. Gmail's history then
//! removes Sam's message in one sync pass and adds Lee's invitation to the same conversation in
//! the next. Rail reaches its daemon through a relay that holds the daemon's notifications
//! meanwhile, so the reader reads the conversation again only once both passes are stored; a run
//! in which it still read between them is done again. The box closes and says that its
//! invitation left, the answer key then reaches no box, and nothing is queued for Lee's meeting.

use std::io::Write;
use std::process::ChildStdin;
use std::sync::{Arc, Mutex};

use rail_core::store::Store;
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::{
    UID, ZONE, calendar_ics, calendar_mail, invitation_message, serve_mail, tomorrow_at_ten,
};
use super::{LEE_UID, busy, sams_message_replaced_in, stored};
use crate::calendar_read::{calendar, google, mocked, synced};
use crate::daemon::relay::{Relay, run_daemon};
use crate::html_mail::{COLS, ROWS, open_in_reader_with, quit, row_of};
use crate::pty::{Running, screen, script_available, text, wait_until};
use crate::sync::{API, message, store_tokens};
use crate::{StopsDaemon, WORK_FILE_BACKEND, stdout_of, write_config};

/// The conversation's subject, and the meeting Sam invites to.
const SUBJECT: &str = "Budget sync";
/// The meeting of Lee's invitation, which arrives in place of Sam's.
const LEES: &str = "Board review";
/// What the reader puts after an invitation's answer once it knows the calendar is on.
const ANSWERABLE: &str = "(y answers)";
/// The notice with which the box closes when its invitation left and Lee's is there.
const LEFT: &str = "That invitation is no longer in this conversation.";
/// The notice with which the box closes when no invitation is left, as between the two passes.
const NO_INVITATION: &str = "This conversation has no invitation to answer.";
/// The box's row of answer keys.
const BOX_KEYS: &str = "a accept";
/// What the reader says to the answer key when no box is open and no message has an
/// attachment, and the hint of the list it shows when one has.
const NO_ATTACHMENTS: &str = "No attachments in this thread.";
const ATTACHMENTS_HINT: &str = "Esc closes";
/// How a frame ends while no text cursor shows: Rail hides the cursor once the frame is drawn.
const FRAME_END: &str = "\u{1b}[?25l";
/// How many times the flow runs before the test gives up on a machine too slow for it.
const RUNS: usize = 3;

/// What one run of the flow showed.
enum Run {
    /// The reader read the conversation between the two passes, so the run shows nothing; it
    /// is done again.
    TooSlow,
    /// The reader read the conversation only once both passes were stored.
    Done(Seen),
}

/// The first whole frame after the reader's next read of the conversation, what `rail calendar
/// queue` then printed, and how many answers Rail sent to its daemon.
struct Seen {
    after: Vec<String>,
    queued: String,
    sent: usize,
}

/// Google Calendar busy for both meetings, and Gmail holding the conversation `t-m1`: a plain
/// mail from a day ago in `m0`, then Sam's invitation to "Budget sync" tomorrow in `m1`, listed
/// in that order, so the store numbers Sam's invitation last.
async fn sams_conversation() -> MockServer {
    let server = google(Vec::new()).await;
    let mut plain = message("m0", SUBJECT, 1);
    plain["threadId"] = json!("t-m1");
    serve_mail(&server, "m0", plain).await;
    let ics = calendar_ics("REQUEST", UID, SUBJECT, tomorrow_at_ten());
    let mut invitation = calendar_mail("m1", "REQUEST", &ics);
    invitation["payload"]["headers"][0]["value"] = json!(format!("Invitation: {SUBJECT}"));
    serve_mail(&server, "m1", invitation).await;
    let both = json!({"messages": [
        {"id": "m0", "threadId": "t-m1"}, {"id": "m1", "threadId": "t-m1"},
    ]});
    Mock::given(method("GET"))
        .and(path(format!("{API}/messages")))
        .and(query_param("includeSpamTrash", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(both))
        .with_priority(1)
        .mount(&server)
        .await;
    busy(&server, UID).await;
    busy(&server, LEE_UID).await;
    server
}

/// How many messages the store holds, and how many of their bodies.
fn bodies_stored(dir: &tempfile::TempDir) -> Option<(i64, i64)> {
    let store = Store::open_reader(&dir.path().join("data").join("rail.db")).ok()?;
    let sql = "SELECT count(*), count(body_fetched_at) FROM messages";
    (store.conn())
        .query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
        .ok()
}

/// Where the last whole frame Rail drew ends in what the terminal showed.
fn frames_end(output: &Mutex<Vec<u8>>) -> usize {
    let shown = text(output);
    shown.rfind(FRAME_END).map_or(0, |at| at + FRAME_END.len())
}

/// The first whole frame after `*checked` (the end of a frame) whose rows make `wanted` hold;
/// `*checked` moves past every frame read. A frame half written is never read, and a later
/// frame cannot hide one.
fn next_frame(
    output: &Mutex<Vec<u8>>,
    checked: &mut usize,
    wanted: impl Fn(&[String]) -> bool,
) -> Option<Vec<String>> {
    let shown = text(output);
    while let Some(at) = shown[*checked..].find(FRAME_END) {
        *checked += at + FRAME_END.len();
        let rows = screen(&shown[..*checked], COLS, ROWS);
        if wanted(&rows) {
            return Some(rows);
        }
    }
    None
}

/// Waits for the first whole frame after `from` (the end of a frame) whose rows make `wanted`
/// hold; those rows.
fn first_frame(
    what: &str,
    output: &Mutex<Vec<u8>>,
    from: usize,
    wanted: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    let (mut checked, mut found) = (from, None);
    wait_until(what, output, || {
        found = next_frame(output, &mut checked, &wanted);
        found.is_some()
    });
    found.expect("the frame was found")
}

/// Types `bytes` on Rail's keyboard.
fn press(keys: &mut ChildStdin, bytes: &[u8]) {
    keys.write_all(bytes).unwrap();
    keys.flush().unwrap();
}

/// The daemon has synced the calendar and stored both messages with their bodies, so the
/// reader asks it for nothing; a relay that holds its notifications from now on.
fn ready(dir: &tempfile::TempDir, server: &MockServer) -> Relay {
    synced(dir, server);
    let sams = invitation_message(dir, "m1");
    let relay = Relay::start(dir, &[]);
    relay.wait_for("the bodies of both messages", || {
        bodies_stored(dir) == Some((2, 2))
    });
    assert!(
        stored(dir, "m0").is_some_and(|plain| plain < sams),
        "Sam's invitation is the conversation's newest message and has the highest number"
    );
    relay.hold_notifications();
    relay
}

/// Rail in a pseudo-terminal through `relay`, with the conversation open in the reader and
/// `y` pressed on it: the box answers Sam's invitation.
fn box_on_sams_invitation(
    dir: &tempfile::TempDir,
    server: &MockServer,
    relay: &Relay,
) -> (Running, ChildStdin, Arc<Mutex<Vec<u8>>>) {
    let (child, mut keys, output) = open_in_reader_with(dir, SUBJECT, |cmd| {
        mocked(cmd, server, ZONE).env("RAIL_RUNTIME_DIR", relay.dir());
    });
    first_frame(
        "the reader, knowing the calendar is on",
        &output,
        0,
        |rows| row_of(rows, ANSWERABLE).is_some(),
    );
    let from = frames_end(&output);
    press(&mut keys, b"y");
    first_frame("the answer box", &output, from, |rows| {
        row_of(rows, BOX_KEYS).is_some() && row_of(rows, "sam@example.com").is_some()
    });
    (child, keys, output)
}

/// One of the box's notices shows, or a box is open while Lee's meeting is on the screen.
fn read_again(rows: &[String]) -> bool {
    row_of(rows, LEFT).is_some()
        || row_of(rows, NO_INVITATION).is_some()
        || (row_of(rows, LEES).is_some() && row_of(rows, BOX_KEYS).is_some())
}

/// `a`, the key that accepts in the box; returns once Rail answered it: the daemon answered an
/// answer, or the reader said there is no attachment to list (or listed them).
fn press_a(relay: &Relay, keys: &mut ChildStdin, output: &Mutex<Vec<u8>>) {
    let mut checked = frames_end(output);
    press(keys, b"a");
    let reader_said = |rows: &[String]| {
        row_of(rows, NO_ATTACHMENTS).is_some() || row_of(rows, ATTACHMENTS_HINT).is_some()
    };
    wait_until("the answer key's outcome", output, || {
        relay.answers("calendar.respond") > 0
            || next_frame(output, &mut checked, reader_said).is_some()
    });
}

/// One run: the box opens on Sam's invitation, a sync replaces Sam's message with Lee's
/// invitation in the same conversation while the relay holds the daemon's notifications, and
/// once they go on, the reader reads the conversation again and `a` is pressed. The run is too
/// slow when the reader's first read after the box opened did not yet find Lee's invitation.
async fn one_run() -> Run {
    let dir = tempfile::tempdir().unwrap();
    let _stops = StopsDaemon(&dir);
    let server = sams_conversation().await;
    write_config(&dir, &format!("{WORK_FILE_BACKEND}calendar = true\n"));
    store_tokens(&dir);
    let _daemon = run_daemon(&dir, |cmd| mocked(cmd, &server, ZONE));
    let relay = ready(&dir, &server);
    let (child, mut keys, output) = box_on_sams_invitation(&dir, &server, &relay);
    let opened = frames_end(&output);
    sams_message_replaced_in(&dir, &server, "t-m1").await;
    relay.pass_notifications();
    let after = first_frame("the reader's next read", &output, opened, read_again);
    // Without Lee's meeting on the screen, the reader read the store before Lee's invitation
    // was in it, so the box closed for Sam's message alone.
    if row_of(&after, LEES).is_none() {
        return Run::TooSlow;
    }
    press_a(&relay, &mut keys, &output);
    let queued = stdout_of(&calendar(&dir, &server, &["queue"]));
    let sent = relay.requests("calendar.respond");
    quit(child, keys, &output);
    Run::Done(Seen {
        after,
        queued,
        sent,
    })
}

/// With the box open on Sam's invitation, a sync replaces Sam's message with Lee's invitation in
/// the same conversation. The reader's next read of it closes the box with the notice that the
/// invitation left, and the answer key `a` then reaches the reader, which has no attachment to
/// list. No answer is sent, and none waits in the queue for Lee's meeting.
#[tokio::test]
async fn a_sync_replacing_the_boxs_message_closes_it_and_queues_nothing() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let mut runs = 0;
    let seen = loop {
        runs += 1;
        match one_run().await {
            Run::Done(seen) => break seen,
            Run::TooSlow if runs < RUNS => eprintln!("run {runs}: the reader read early; again"),
            Run::TooSlow => panic!(
                "in each of {RUNS} runs the reader read the conversation between the two sync \
                 passes: this machine is too slow for the test"
            ),
        }
    };

    assert_eq!(
        seen.queued, "",
        "the box's answer was queued for the meeting of the message that took its place; the \
         screen after the sync: {:#?}",
        seen.after
    );
    assert_eq!(
        seen.sent, 0,
        "the answer key reached an answer box whose message the sync had replaced"
    );
    // A box that stays open takes `a` itself: then an answer was sent above, or `press_a` ended
    // the run. This sees one that is still drawn with the notice and closes before `a` arrives.
    assert!(
        row_of(&seen.after, LEFT).is_some() && row_of(&seen.after, BOX_KEYS).is_none(),
        "the notice that the invitation left does not show, or the box is still drawn with it: \
         {:#?}",
        seen.after
    );
}
