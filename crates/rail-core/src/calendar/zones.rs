//! Time zones by name. Rail reads a zone from the system's zone files. Some systems leave out many
//! of the names that the tz database replaced: Ubuntu 24.04 and Debian 13 ship them in a package of
//! their own, `tzdata-legacy`. Other programs still give those names (Node 26 gives a user in India
//! `Asia/Calcutta`), so a name the system does not have is looked up under its current name.

use jiff::tz::{TimeZone, TimeZoneDatabase};

/// A small zone file (RFC 9636, version 1): UTC all the time. jiff gives the current name only of a
/// zone it has loaded, so this file stands in for the one the system leaves out.
const STAND_IN: &[u8] = b"TZif\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
    \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01\0\0\0\x04\
    \0\0\0\0\0\0UTC\0";

/// The zone called `name`, an old name included. The names of UTC and `Etc/Unknown` need no zone
/// file; any other name that leads to none gives `None`.
pub(crate) fn named_zone(name: &str) -> Option<TimeZone> {
    zone_in(jiff::tz::db(), name)
}

/// [`named_zone`] in the zone files of `db`. The system's own file for the name goes first.
pub(super) fn zone_in(db: &TimeZoneDatabase, name: &str) -> Option<TimeZone> {
    db.get(name).ok().or_else(|| {
        let left_out = TimeZone::tzif(name, STAND_IN).ok()?;
        db.get(left_out.primary_iana_name()?).ok()
    })
}
