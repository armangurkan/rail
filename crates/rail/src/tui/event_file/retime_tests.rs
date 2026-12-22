//! A new event's file queued in another zone, opened again in the file's zone: its Start and
//! End written at the same instants, and every other line, continuations and the description
//! included, left as written. Where the moved file would read as another event, it opens as it
//! was saved, in the zone it was saved in.

use rail_core::ops::EventTimes;

use super::changes::{draft, reopen_new, retimed};
use super::tests::{ZONE, ctx};
use super::{FileContext, FileMode};

const NEW_YORK: &str = "America/New_York";
const TOKYO: &str = "Asia/Tokyo";
/// A zone no system has.
const MARS: &str = "Mars/Olympus";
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

/// A time in the hour the clocks go back is written as its wall time, which a save reads as the
/// earlier of the two, as it reads any such time. 04:30 in New York is 01:30 PST in Los Angeles,
/// and saved it is 01:30 PDT, an hour earlier. So `reopen_new` leaves such a file as it is.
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

/// `text`, queued in `zone`, opened again where the system's zone is `ZONE`.
fn reopened(text: &str, zone: &str) -> (String, FileContext) {
    reopen_new(text, zone, ctx(FileMode::Create))
}

/// `text` with the context that reads it in `zone`, all else as `ctx` has it.
fn read_in(zone: &str, text: &str) -> (String, FileContext) {
    let context = FileContext {
        zone: zone.into(),
        ..ctx(FileMode::Create)
    };
    (text.to_string(), context)
}

#[test]
fn a_one_time_event_opens_in_the_system_zone() {
    assert_eq!(reopened(QUEUED, NEW_YORK), read_in(ZONE, MOVED));
}

/// Monday 1 July at 08:00 in Tokyo is Sunday 30 June in Los Angeles, where each of these repeats
/// would fall on other days.
#[test]
fn a_repeating_event_with_times_keeps_the_zone_it_was_saved_in() {
    for repeat in [
        "weekdays",
        "weekly",
        "monthly",
        "yearly",
        "daily until 2030-07-03",
    ] {
        let queued = format!(
            "Title: Standup\nStart: 2030-07-01 08:00\nEnd: 2030-07-01 08:30\nRepeat: {repeat}\n"
        );
        assert_eq!(
            reopened(&queued, TOKYO),
            read_in(TOKYO, &queued),
            "{repeat}"
        );
    }
}

/// A date is the same in every zone, and needs none that Rail knows.
#[test]
fn whole_days_open_in_the_system_zone_also_when_they_repeat() {
    for repeat in ["no", "weekdays"] {
        let days = format!("Title: Off\nStart: 2030-07-01\nEnd: 2030-07-01\nRepeat: {repeat}\n");
        for zone in [TOKYO, MARS] {
            assert_eq!(
                reopened(&days, zone),
                read_in(ZONE, &days),
                "{repeat}, {zone}"
            );
        }
    }
}

/// 04:30 in New York is the second 01:30 of that night in Los Angeles, and a save there would read
/// the first.
#[test]
fn a_time_in_the_hour_the_clocks_go_back_keeps_the_zone_it_was_saved_in() {
    let queued = "Title: Late\nStart: 2030-11-03 04:30\nEnd: 2030-11-03 05:00\n";
    assert_eq!(reopened(queued, NEW_YORK), read_in(NEW_YORK, queued));
}

/// Moved by its text alone, such a file could give other times, so the save says what is wrong.
#[test]
fn a_file_that_does_not_read_in_its_zone_keeps_it() {
    let unreadable = "Title: Lunch\nStart: soon\nEnd: later\n";
    assert_eq!(
        reopened(unreadable, NEW_YORK),
        read_in(NEW_YORK, unreadable)
    );
    assert_eq!(reopened(QUEUED, MARS), read_in(MARS, QUEUED));
}

#[test]
fn a_file_saved_in_the_system_zone_opens_as_it_is() {
    let standup = "Title: Standup\r\nStart: 2030-07-01 08:00\r\nEnd: 2030-07-01 08:30\r\n\
        Repeat: weekdays\r\n";
    for queued in [QUEUED, standup] {
        assert_eq!(reopened(queued, ZONE), read_in(ZONE, queued));
    }
}
