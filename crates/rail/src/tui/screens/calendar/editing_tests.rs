//! `read_back`'s refusals as `unread` gets them: the words the box shows after
//! `Could not read the event file back: `, and the kind the log line names.

use std::io;

use rail_core::daemon::MAX_FRAME_BYTES;

use super::read_back;

/// The words docs/calendar.md quotes for a file that is not a regular file.
const NOT_REGULAR_WORDS: &str = "the event file is not a regular file";
/// The command line's words for a file past the cap, which docs/calendar.md quotes too.
const TOO_LONG_WORDS: &str = "the event file is longer than 1024 KiB";

#[test]
fn a_directory_in_the_files_place_is_refused_in_full_words_as_invalid_input() {
    let tmp = tempfile::tempdir().unwrap();

    let refused = read_back(tmp.path()).unwrap_err();

    assert_eq!(refused.to_string(), NOT_REGULAR_WORDS);
    assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn a_file_one_byte_past_the_cap_is_refused_in_full_words_as_too_large() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("new-1-1.txt");
    std::fs::write(&path, " ".repeat(MAX_FRAME_BYTES + 1)).unwrap();

    let refused = read_back(&path).unwrap_err();

    assert_eq!(refused.to_string(), TOO_LONG_WORDS);
    assert_eq!(refused.kind(), io::ErrorKind::FileTooLarge);
}
