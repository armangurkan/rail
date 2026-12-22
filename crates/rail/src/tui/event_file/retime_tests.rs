//! A new event's file queued in another zone, opened again in the file's zone: its Start and
//! End written at the same instants, and every other line, continuations and the description
//! included, left as written.

use rail_core::ops::EventTimes;

use super::FileMode;
use super::changes::{draft, retimed};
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

/// Only a timed file from another zone is written again: whole days, and a file already in the
/// zone, keep even their line ends.
#[test]
fn whole_days_and_a_file_already_in_the_zone_keep_their_line_ends() {
    let days = "Title: Off\r\nStart: 2030-01-07\r\nEnd: 2030-01-07\r\n";
    assert_eq!(opened(days), days);
    let same = QUEUED.replace('\n', "\r\n");
    let kept = retimed(&same, "America/Los_Angeles", &ctx(FileMode::Create));
    assert_eq!(kept, same);
}

#[test]
fn a_file_that_asks_for_a_meeting_is_moved_too() {
    let queued = "Title: Lunch\nStart: 2030-01-07 12:00\nEnd: 2030-01-07 12:30\nMeeting: meet\n";

    let moved = "Title: Lunch\nStart: 2030-01-07 09:00\nEnd: 2030-01-07 09:30\nMeeting: meet\n";
    assert_eq!(opened(queued), moved);
}

#[test]
fn a_tab_led_continuation_of_a_moved_header_is_dropped_too() {
    let queued = "Title: Lunch\nStart:\n\t2030-01-07 12:00\nEnd: 2030-01-07 12:30\n";

    let moved = "Title: Lunch\nStart: 2030-01-07 09:00\nEnd: 2030-01-07 09:30\n";
    assert_eq!(opened(queued), moved);
}

#[test]
fn an_indented_line_of_the_description_after_a_moved_end_is_kept() {
    let queued = "Title: Lunch\nStart: 2030-01-07 12:00\nEnd: 2030-01-07 12:30\n\nAgenda:\n\
        \x20 numbers first\n";

    let moved = "Title: Lunch\nStart: 2030-01-07 09:00\nEnd: 2030-01-07 09:30\n\nAgenda:\n\
        \x20 numbers first\n";
    assert_eq!(opened(queued), moved);
}

#[test]
fn a_header_written_with_a_space_before_its_colon_is_moved() {
    let queued = "Title: Lunch\nStart : 2030-01-07 12:00\nEnd : 2030-01-07 12:30\n";

    let moved = "Title: Lunch\nStart: 2030-01-07 09:00\nEnd: 2030-01-07 09:30\n";
    assert_eq!(opened(queued), moved);
}

/// A known limit: a time in the hour the clocks go back is written as its wall time, which a
/// save reads as the earlier of the two, as it reads any such time. 04:30 in New York is
/// 01:30 PST in Los Angeles, and saved it is 01:30 PDT, an hour earlier.
#[test]
fn a_time_in_the_hour_the_clocks_go_back_reads_back_an_hour_earlier() {
    let queued = "Title: Late\nStart: 2030-11-03 04:30\nEnd: 2030-11-03 05:00\n";

    let moved = opened(queued);

    let written = "Title: Late\nStart: 2030-11-03 01:30\nEnd: 2030-11-03 02:00\n";
    assert_eq!(moved, written);
    let saved = draft(&moved, &ctx(FileMode::Create)).map(|draft| draft.times);
    // 01:30 PDT, then 05:00 in New York (02:00 PST); 04:30 in New York is 1_919_928_600.
    let earlier = EventTimes::Timed {
        starts_at: 1_919_925_000,
        ends_at: 1_919_930_400,
    };
    assert_eq!(saved, Ok(earlier));
}
