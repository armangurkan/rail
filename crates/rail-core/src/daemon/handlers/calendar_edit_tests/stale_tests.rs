//! A new event saved for a calendar that left the store while its editor was open: both editors
//! send `calendar.create` with the id they opened on. That id never names a calendar stored
//! later, of any account, so the save is refused as not found and nothing is queued.

use super::super::calendar_read_tests::{WORK, account};
use super::{CORP_ACCOUNT, create, create_request, edits, rows};
use crate::ops::ErrorCode;
use crate::provider::mock::calendar::own_calendar;

#[tokio::test]
async fn a_new_event_for_a_calendar_removed_since_is_refused_and_queues_nothing() {
    let (d, (stale, corp)) = edits(
        &[account("work", WORK, true), CORP_ACCOUNT.to_string()],
        |s| {
            let work = s.account("work");
            let stale = s.calendars(work, vec![own_calendar("primary")])[0];
            s.calendars(work, Vec::new());
            let corp = s.account("corp");
            s.calendars(corp, vec![own_calendar("primary")]);
            (stale, corp)
        },
    )
    .await;

    let answer = create(&d.client, &create_request(stale, "tok-stale")).await;

    assert_eq!(
        answer.err().map(|e| (e.code, e.message)),
        Some((ErrorCode::NotFound, format!("no calendar #{stale}")))
    );
    assert_eq!(rows(&d, corp), []);
}
