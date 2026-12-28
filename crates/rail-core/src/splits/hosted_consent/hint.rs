use std::io;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::{HINT_CONSENT_VERSION, claim, invalid, remove, write};
use crate::paths::Paths;
use crate::splits::{SplitId, normalize_sender};

const LIFETIME: Duration = Duration::from_secs(120);
const FILE: &str = "split-hint-confirmation.json";

/// What the key press of a person allows: exactly one change of one account.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HintChoice {
    /// Jev gets hints about mail of the account.
    Allow,
    /// Rail tests the hint of this split again.
    NewTest(SplitId),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    account: String,
    choice: HintChoice,
    /// The words that the person read.
    consent_version: u32,
    confirmed_at: SystemTime,
}

/// Record that the person using the TUI pressed the key for this choice.
///
/// # Errors
/// Returns an error for an invalid address, or if private storage is unavailable.
pub fn confirm_hint(paths: &Paths, account: &str, choice: HintChoice) -> io::Result<()> {
    let account = normalize_sender(account).map_err(|_| invalid())?.address;
    let selection = Selection {
        account,
        choice,
        consent_version: HINT_CONSENT_VERSION,
        confirmed_at: SystemTime::now(),
    };
    write(&paths.runtime_dir.join(FILE), &selection)
}

/// Take the confirmation back, because its request failed or ended early. The daemon may not have
/// seen it, and no later request may use the key press of the person.
///
/// # Errors
/// Returns an error if private storage is unavailable.
pub fn discard_hint(paths: &Paths) -> io::Result<()> {
    remove(&paths.runtime_dir.join(FILE))
}

/// Whether the person made exactly this choice for exactly this account a moment ago, with the
/// words of today. Each call uses the confirmation up.
pub(crate) fn take_hint(paths: &Paths, account: &str, choice: HintChoice) -> io::Result<bool> {
    let selection: Option<Selection> = claim(paths, &paths.runtime_dir.join(FILE))?;
    Ok(selection.is_some_and(|selected| {
        selected.account == account
            && selected.choice == choice
            && selected.consent_version == HINT_CONSENT_VERSION
            && selected
                .confirmed_at
                .elapsed()
                .is_ok_and(|age| age <= LIFETIME)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: &str = "work@example.test";
    const HOME: &str = "home@example.test";

    fn folder() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::all_in(dir.path());
        (dir, paths)
    }

    /// The request did not reach the daemon. Then no later request may use the key press.
    #[test]
    fn a_confirmation_that_was_discarded_allows_nothing() {
        let (_dir, paths) = folder();
        discard_hint(&paths).unwrap();
        confirm_hint(&paths, WORK, HintChoice::Allow).unwrap();
        discard_hint(&paths).unwrap();
        assert!(!take_hint(&paths, WORK, HintChoice::Allow).unwrap());
        assert_eq!(std::fs::read_dir(&paths.runtime_dir).unwrap().count(), 0);
        discard_hint(&paths).unwrap();
    }

    #[test]
    fn a_confirmation_is_for_one_account_and_one_use() {
        let (_dir, paths) = folder();
        assert!(!take_hint(&paths, WORK, HintChoice::Allow).unwrap());
        confirm_hint(&paths, WORK, HintChoice::Allow).unwrap();
        assert!(!take_hint(&paths, HOME, HintChoice::Allow).unwrap());
        let again = take_hint(&paths, WORK, HintChoice::Allow).unwrap();
        assert!(!again, "a request for another account uses it up");
        confirm_hint(&paths, "Work@Example.Test", HintChoice::Allow).unwrap();
        assert!(take_hint(&paths, WORK, HintChoice::Allow).unwrap());
        assert!(!take_hint(&paths, WORK, HintChoice::Allow).unwrap());
    }

    /// A new test of one split is no yes for the account, and no new test of another split.
    #[test]
    fn a_confirmation_is_for_exactly_one_choice() {
        let (_dir, paths) = folder();
        let [first, second] = [SplitId::new(), SplitId::new()].map(HintChoice::NewTest);
        for (pressed, asked) in [
            (HintChoice::Allow, first),
            (first, HintChoice::Allow),
            (first, second),
        ] {
            confirm_hint(&paths, WORK, pressed).unwrap();
            assert!(
                !take_hint(&paths, WORK, asked).unwrap(),
                "{pressed:?} is no {asked:?}"
            );
            let again = take_hint(&paths, WORK, pressed).unwrap();
            assert!(!again, "a request for another choice uses it up");
            confirm_hint(&paths, WORK, pressed).unwrap();
            assert!(take_hint(&paths, WORK, pressed).unwrap());
        }
    }

    #[test]
    fn a_confirmation_of_other_words_or_another_time_is_refused() {
        let (_dir, paths) = folder();
        let now = SystemTime::now();
        let old = now - LIFETIME - Duration::from_secs(1);
        for (consent_version, confirmed_at, expected) in [
            (HINT_CONSENT_VERSION, now, true),
            (HINT_CONSENT_VERSION - 1, now, false),
            (HINT_CONSENT_VERSION + 1, now, false),
            (HINT_CONSENT_VERSION, old, false),
            (HINT_CONSENT_VERSION, now + LIFETIME, false),
        ] {
            let selection = Selection {
                account: WORK.to_owned(),
                choice: HintChoice::Allow,
                consent_version,
                confirmed_at,
            };
            write(&paths.runtime_dir.join(FILE), &selection).unwrap();
            let taken = take_hint(&paths, WORK, HintChoice::Allow).unwrap();
            assert_eq!(taken, expected, "words {consent_version}, {confirmed_at:?}");
        }
    }

    #[test]
    fn a_confirmation_needs_an_account() {
        let (_dir, paths) = folder();
        for account in ["", " ", "work"] {
            confirm_hint(&paths, account, HintChoice::Allow).unwrap_err();
            assert!(!paths.runtime_dir.join(FILE).exists());
        }
    }
}
