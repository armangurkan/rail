//! The lookup of a time zone by name, in zone files made here so that every system runs the same
//! test.

use std::fs;
use std::path::Path;

use jiff::Timestamp;
use jiff::tz::{TimeZone, TimeZoneDatabase};

use super::zones::zone_in;

/// A zone file (RFC 9636) for a place that is `hours` behind UTC all year.
fn zone_file(hours: i32) -> Vec<u8> {
    let designation = format!("-0{hours}\0");
    let mut block = b"TZif2".to_vec();
    block.extend([0; 15]);
    // No UTC and standard indicators, leap seconds or transitions: one type with its name.
    for count in [0, 0, 0, 0, 1, designation.len()] {
        block.extend(u32::try_from(count).unwrap().to_be_bytes());
    }
    block.extend((-hours * 3_600).to_be_bytes());
    block.extend([0, 0]);
    block.extend(designation.as_bytes());
    let mut file = block.clone();
    file.extend(block);
    file.extend(format!("\n<-0{hours}>{hours}\n").as_bytes());
    file
}

/// The zone files of a system that has only `zones`: each a name and its hours behind UTC.
fn system_with(dir: &Path, zones: &[(&str, i32)]) -> TimeZoneDatabase {
    for (name, hours) in zones {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, zone_file(*hours)).unwrap();
    }
    TimeZoneDatabase::from_dir(dir).unwrap()
}

/// How many hours behind UTC `zone` is.
fn behind(zone: Option<TimeZone>) -> Option<i32> {
    zone.map(|zone| -zone.to_offset(Timestamp::UNIX_EPOCH).seconds() / 3_600)
}

#[test]
fn an_old_name_the_system_leaves_out_finds_the_zone_it_became() {
    let dir = tempfile::tempdir().unwrap();
    let system = system_with(dir.path(), &[("America/Nuuk", 2)]);

    assert_eq!(behind(zone_in(&system, "America/Nuuk")), Some(2));
    assert_eq!(behind(zone_in(&system, "America/Godthab")), Some(2));
}

/// A change is queued under the name of the zone found, not under the one it was given.
#[test]
fn a_zone_found_by_an_old_name_has_its_current_name() {
    let dir = tempfile::tempdir().unwrap();
    let system = system_with(dir.path(), &[("America/Nuuk", 2)]);

    let zone = zone_in(&system, "America/Godthab");

    assert_eq!(
        zone.as_ref().and_then(TimeZone::iana_name),
        Some("America/Nuuk")
    );
}

#[test]
fn a_name_the_system_has_is_read_from_its_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let system = system_with(dir.path(), &[("America/Nuuk", 2), ("America/Godthab", 3)]);

    assert_eq!(behind(zone_in(&system, "America/Godthab")), Some(3));
}

#[test]
fn the_names_of_utc_need_no_zone_file() {
    let dir = tempfile::tempdir().unwrap();
    let system = system_with(dir.path(), &[("America/Nuuk", 2)]);

    for utc in ["UTC", "Etc/UTC", "Etc/Zulu", "GMT0"] {
        assert_eq!(behind(zone_in(&system, utc)), Some(0), "{utc:?}");
    }
}

#[test]
fn a_name_that_leads_to_no_zone_file_stays_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let system = system_with(dir.path(), &[("America/Nuuk", 2)]);

    // `Asia/Kolkata` is what `Asia/Calcutta` became, and this system has no file for it.
    for unknown in [
        "Asia/Calcutta",
        "Asia/Kolkata",
        "Mars/Olympus_Mons",
        "Pacific Standard Time",
        "",
    ] {
        assert_eq!(behind(zone_in(&system, unknown)), None, "{unknown:?}");
    }
}
