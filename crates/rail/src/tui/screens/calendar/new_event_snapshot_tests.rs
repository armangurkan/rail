//! A new event's boxes over the month grid at both sizes: the review of a saved file, its first
//! error alone, the question `Esc` asks before discarding, the review of one saved in another
//! zone, and the calendar picker.

use crossterm::event::KeyCode;
use rail_core::daemon::MAX_FRAME_BYTES;
use rail_core::ops::CalendarChangeResponse;

use super::edit_tests::{editor_edits, to_room_5};
use super::fixtures::{WIDE, calendar};
use super::new_event_tests::{Flow, flow, work};
use super::reopen_tests::{new_change, new_event_chosen};
use crate::tui::screen::Screen;
use crate::tui::test_util::snapshot;
use crate::tui::theme::Theme;

/// A new event with every header given: a place, two guests, a meeting, a repeat and a
/// description.
const EXAMPLE: &str = "Title: Budget sync\nStart: 2025-10-08 08:30\nEnd: 2025-10-08 09:00\n\
    Where: Room 4\nGuests: sam@example.com, Dana Reyes <dana@example.com>\nOptional:\n\
    Meeting: meet\nRepeat: weekly until 2025-12-31\n\nAgenda to follow.\n";
/// A file whose third line is a header the file does not have.
const ZONE_ON_LINE_3: &str = "Title: Budget sync\nStart: 2025-10-08 08:30\nZone: UTC\n\
    End: 2025-10-08 09:00\n\nAgenda to follow.\n";
const SIZES: [(u16, u16); 2] = [(90, 24), (150, 40)];

/// `n` on work's calendar, which makes meetings, the editor saving `text`; then `keys`.
async fn reviewed(text: &str, keys: &[KeyCode]) -> Flow {
    let mut flow = flow(vec![work(Some(true))]).await;
    flow.editor_writes(text, 0);
    flow.press(KeyCode::Char('n')).await;
    for &code in keys {
        flow.press(code).await;
    }
    flow
}

fn drawn(flow: &Flow, width: u16, height: u16) -> String {
    snapshot(width, height, |frame| {
        flow.screen.view(frame, &Theme::default());
    })
}

#[tokio::test]
async fn new_event_box_snapshots() {
    for (width, height) in SIZES {
        let shots = [
            ("event_review_new", reviewed(EXAMPLE, &[]).await),
            ("event_review_error", reviewed(ZONE_ON_LINE_3, &[]).await),
            (
                "event_review_discard",
                reviewed(EXAMPLE, &[KeyCode::Esc]).await,
            ),
        ];
        for (name, flow) in shots {
            let shown = drawn(&flow, width, height);
            insta::assert_snapshot!(format!("{name}_{width}x{height}"), shown);
        }
        let mut two = flow(vec![work(None), calendar(2, "home", None, WIDE)]).await;
        two.press(KeyCode::Char('n')).await;
        let shown = drawn(&two, width, height);
        insta::assert_snapshot!(format!("calendar_pick_{width}x{height}"), shown);
    }
}

/// A file longer than a request can carry: the `New event` box shows only why, in two rows,
/// and offers `e` and `Esc`.
#[tokio::test]
async fn new_event_box_too_long_snapshots() {
    for (width, height) in SIZES {
        let text = format!("{EXAMPLE}{}", " ".repeat(MAX_FRAME_BYTES));
        let flow = reviewed(&text, &[]).await;
        let shown = drawn(&flow, width, height);
        insta::assert_snapshot!(format!("event_review_too_long_{width}x{height}"), shown);
    }
}

/// A repeating new event saved in another zone, opened again: under the rows, whose times are
/// that zone's, the box names it, before the guests.
#[tokio::test]
async fn new_event_box_from_another_zone_snapshots() {
    for (width, height) in SIZES {
        let mut flow = new_event_chosen().await;
        flow.fake.change_answer(Ok(CalendarChangeResponse {
            text: Some(EXAMPLE.replace("Meeting: meet\n", "")),
            zone: Some("America/Los_Angeles".into()),
            ..new_change()
        }));
        editor_edits(&flow, to_room_5);
        flow.press(KeyCode::Char('e')).await;
        let shown = drawn(&flow, width, height);
        insta::assert_snapshot!(format!("event_review_other_zone_{width}x{height}"), shown);
    }
}
