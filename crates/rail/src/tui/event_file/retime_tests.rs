//! A new event's file queued in another zone, opened again in the file's zone: its Start and
//! End written at the same instants, and every other line, continuations and the description
//! included, left as written.

use super::FileMode;
use super::changes::retimed;
use super::tests::ctx;

const NEW_YORK: &str = "America/New_York";
/// Lunch at noon in New York, as it was queued.
const QUEUED: &str = "Title: Lunch\nStart: 2030-01-07 12:00\nEnd: 2030-01-07 12:30\nWhere: Cafe\n\n\
    Bring the numbers.\n";
/// The same lunch in Los Angeles, the zone of `ctx`.
const MOVED: &str = "Title: Lunch\nStart: 2030-01-07 09:00\nEnd: 2030-01-07 09:30\nWhere: Cafe\n\n\
    Bring the numbers.\n";

/// `text`, queued in New York, opened in `ctx`'s zone.
fn opened(text: &str) -> String {
    retimed(text, NEW_YORK, &ctx(FileMode::Create))
}

#[test]
fn a_file_read_in_new_york_is_written_again_at_the_same_instants_in_los_angeles() {
    assert_eq!(opened(QUEUED), MOVED);
}

#[test]
fn a_start_moved_across_midnight_takes_the_day_before() {
    let queued = "Title: Early\nStart: 2030-01-07 01:00\nEnd: 2030-01-07 02:00\n";

    let moved = "Title: Early\nStart: 2030-01-06 22:00\nEnd: 2030-01-06 23:00\n";
    assert_eq!(opened(queued), moved);
}

#[test]
fn whole_days_the_same_zone_and_unreadable_times_come_back_as_they_are() {
    let days = "Title: Off\nStart: 2030-01-07\nEnd: 2030-01-07\n";
    assert_eq!(opened(days), days);
    let same = retimed(QUEUED, "America/Los_Angeles", &ctx(FileMode::Create));
    assert_eq!(same, QUEUED);
    let unreadable = "Title: Lunch\nStart: soon\nEnd: later\n";
    assert_eq!(opened(unreadable), unreadable);
}

#[test]
fn a_moved_header_drops_its_continuation_lines_and_the_description_is_left_alone() {
    let queued = "Title: Lunch\nstart:\n  2030-01-07 12:00\nEnd: 2030-01-07 12:30\n\n\
        Start: in the description\n";

    let moved = "Title: Lunch\nStart: 2030-01-07 09:00\nEnd: 2030-01-07 09:30\n\n\
        Start: in the description\n";
    assert_eq!(opened(queued), moved);
}

#[test]
fn a_title_continuation_that_starts_with_start_is_kept_and_not_moved() {
    let queued = "Title: Lunch\n  Start: in the title\nStart: 2030-01-07 12:00\n\
        End: 2030-01-07 12:30\n";

    let moved = "Title: Lunch\n  Start: in the title\nStart: 2030-01-07 09:00\n\
        End: 2030-01-07 09:30\n";
    assert_eq!(opened(queued), moved);
}

#[test]
fn crlf_line_ends_come_back_plain() {
    let queued = QUEUED.replace('\n', "\r\n");

    assert_eq!(opened(&queued), MOVED);
}
