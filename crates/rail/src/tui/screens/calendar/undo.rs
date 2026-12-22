//! `z` over the calendar: the newest action by when it was sent, of every kind (an answer, a
//! deletion, an event save, a note save), goes back while its grace lasts. A calendar write
//! goes with `calendar.undo`, and an answer gets mail's words; a note save goes as
//! `note_undo` says. A late reply from an older action never takes the newer one's place.
//! While the newest action still out is an answer, `z` waits for its reply; a newer deletion
//! or note save still out makes it take back the record it holds instead. A `z` that waits goes
//! on waiting when pressed again, unless a newer action left a record since. A deletion queued
//! while a later one is out leaves no record, its own or an older one. When a later action
//! changes what `z` takes back, the notice that offered `z` goes. Mail keeps its own record, so
//! each screen's `z` takes back its own.

use std::time::Instant;

use rail_core::ops::{CalendarUndoResponse, OpError, RowToken, UNDO_DOUBT, UNDO_GRACE};

use super::CalendarScreen;
use super::answer::Answers;
use super::note_undo::NoteRecord;
use crate::tui::app::Effect;
use crate::tui::keys::Action;
use crate::tui::screens::mail::UNDO_TICKS;
use crate::tui::screens::mail::status::error_line;

/// What `z` says with nothing to take back.
const NOTHING_TO_UNDO: &str = "Nothing to undo.";
/// What `z` says from when it takes a write back, or waits to, until the daemon answers.
const UNDOING: &str = "undoing…";

/// What `z` takes back: the newest calendar write, or the newest note save. A newer one of
/// either kind takes its place.
pub(super) enum UndoRecord {
    Write(LastWrite),
    Note(NoteRecord),
}

impl UndoRecord {
    /// When its grace of wall time ends, and the tick its undo notice runs out at.
    fn limits(&self) -> (Instant, usize) {
        match self {
            Self::Write(last) => (last.deadline, last.until),
            Self::Note(note) => (note.deadline, note.until),
        }
    }
}

impl Answers {
    /// The next action's place in send order.
    pub(super) fn stamp(&mut self) -> u64 {
        self.stamps += 1;
        self.stamps
    }

    /// `record`, from the action at `stamp`, becomes what `z` takes back when that action is
    /// newer than every record installed or spent before; whether it did.
    pub(super) fn install(&mut self, stamp: u64, record: UndoRecord) -> bool {
        if stamp <= self.installed {
            return false;
        }
        self.installed = stamp;
        self.last = Some(record);
        true
    }

    /// The action at `stamp` spends the record when it is newer than it.
    pub(super) fn spend(&mut self, stamp: u64) {
        if stamp > self.installed {
            self.installed = stamp;
            self.last = None;
        }
    }

    /// `last`, from the deletion at `stamp`, becomes what `z` takes back as `install` says;
    /// whether it did. With a later deletion still out it only spends an older record: no
    /// notice names it then, and a `z` is meant for the later one.
    pub(super) fn install_deletion(&mut self, stamp: u64, last: LastWrite) -> bool {
        if self.deleting.last().is_some_and(|&later| later > stamp) {
            self.spend(stamp);
            return false;
        }
        self.install(stamp, UndoRecord::Write(last))
    }

    /// A calendar write `z` can take back, from the action that is the newest now: an event
    /// save, whose review box holds every key until its answer comes, so nothing newer was sent
    /// meanwhile.
    pub(super) fn set_write(&mut self, last: LastWrite) {
        let stamp = self.stamp();
        self.install(stamp, UndoRecord::Write(last));
    }

    /// A note save `z` can take back, the newest action now: while a note save is out, every key
    /// that could send another action waits (`holds_for_save`).
    pub(super) fn set_note(&mut self, note: NoteRecord) {
        let stamp = self.stamp();
        self.install(stamp, UndoRecord::Note(note));
    }

    /// The calendar write `z` would take back; none when the record is a note save's.
    pub(super) fn write_record(&self) -> Option<&LastWrite> {
        match self.last.as_ref()? {
            UndoRecord::Write(last) => Some(last),
            UndoRecord::Note(_) => None,
        }
    }
}

/// The newest queued answer, while `z` can take it back.
pub(super) struct LastWrite {
    /// The rows the daemon queued, each with the token it was queued under.
    pub(super) rows: Vec<RowToken>,
    /// When `UNDO_GRACE` of wall time has passed: ticks stop while the terminal is suspended,
    /// so `until` alone could offer `z` after the answer was sent.
    deadline: Instant,
    /// The tick the undo notice runs out at.
    until: usize,
}

impl LastWrite {
    /// An answer queued as `row`, with `occurrence` too when a series answer also changed the
    /// occurrence shown, at `tick`.
    pub(super) fn new(row: RowToken, occurrence: Option<RowToken>, tick: usize) -> Self {
        Self {
            rows: std::iter::once(row).chain(occurrence).collect(),
            deadline: Instant::now() + UNDO_GRACE,
            until: tick + UNDO_TICKS,
        }
    }
}

impl CalendarScreen {
    /// `z`: wait for the answer still out when that is what it takes back (`waits_for_answer`):
    /// the answer's reply does it once queued. Else take back the record now.
    pub(super) fn undo(&mut self) -> Vec<Effect> {
        if self.waits_for_answer() {
            self.answers.undo_wanted = true;
            self.status.notify(UNDOING, self.tick);
            return Vec::new();
        }
        self.take_back()
    }

    /// The newest queued answer back, all its rows in one request, or the newest note save,
    /// while its grace lasts. Either way the record is spent.
    pub(super) fn take_back(&mut self) -> Vec<Effect> {
        let Some(record) = self.answers.last.take() else {
            self.status.notify(NOTHING_TO_UNDO, self.tick);
            return Vec::new();
        };
        let (deadline, until) = record.limits();
        if Instant::now() >= deadline || self.tick >= until {
            self.status.notify("Too late to undo.", self.tick);
            return Vec::new();
        }
        self.status.notify(UNDOING, self.tick);
        match record {
            UndoRecord::Write(last) => vec![self.ctx.link.undo(last.rows)],
            UndoRecord::Note(note) => self.undo_note(note),
        }
    }

    /// Whether `z` waits for the answer still out: it is the newest action still out and newer
    /// than the record. A deletion of a stored event still out (`Answers::deleting`) is newer
    /// when sent after it; the removal of a new event leaves nothing for `z`, so it never is. A
    /// note save still out is always newer: no key sends an answer while it is out
    /// (`holds_for_save`). Once a `z` waits for the answer, the next one does too, whatever is
    /// out, unless a newer action left a record.
    pub(super) fn waits_for_answer(&self) -> bool {
        let Some(seq) = self.answers.waiting else {
            return false;
        };
        let newer_than_record = seq > self.answers.installed;
        if self.answers.undo_wanted {
            return newer_than_record || self.answers.last.is_none();
        }
        let deletion = self.answers.deleting.last();
        newer_than_record && !self.saving_note() && deletion.is_none_or(|&deletion| deletion < seq)
    }

    /// The rows of answer `seq`, which `z` waited for, taken back now that it is queued; a
    /// record older than it is spent with it.
    pub(super) fn undo_waited(&mut self, seq: u64, rows: Vec<RowToken>) -> Vec<Effect> {
        self.answers.spend(seq);
        self.status.notify(UNDOING, self.tick);
        vec![self.ctx.link.undo(rows)]
    }

    /// The notice for a queued change, `words`: with ` · z undoes` (the bound key) for
    /// `UNDO_TICKS` when its record is what `z` takes back, else the words alone.
    pub(super) fn queued_notice(&mut self, words: String, undoable: bool) {
        if !undoable {
            self.status.notify(words, self.tick);
            return;
        }
        let key = self.ctx.keymap.label(Action::GlobalUndo);
        self.show_undo_hint(format!("{words} · {key} undoes"));
    }

    /// `text`, a notice that offers `z` for the newest record, for `UNDO_TICKS`.
    pub(super) fn show_undo_hint(&mut self, text: String) {
        self.answers.undo_hint = Some((self.answers.installed, text.clone()));
        self.status.notify_for(text, self.tick, UNDO_TICKS);
    }

    /// After every message: the notice that offers `z` goes when a later action changed what `z`
    /// takes back, also one whose reply gives no notice. Any other notice stays.
    pub(super) fn retire_undo_hint(&mut self) {
        let offers = self.answers.last.is_some() && !self.waits_for_answer();
        let newest = self.answers.installed;
        let hint = &mut self.answers.undo_hint;
        let stale = hint.take_if(|(place, _)| !offers || *place != newest);
        if let Some((_, text)) = stale {
            self.status.dismiss(&text);
        }
    }

    /// `calendar.undo` answered: mail's words for what came back.
    pub(super) fn undone(&mut self, result: Result<CalendarUndoResponse, OpError>) {
        match result {
            Ok(answer) => {
                if !answer.in_doubt.is_empty() {
                    self.status
                        .error(UNDO_DOUBT.to_string(), self.ctx.clock.now(), self.tick);
                }
                let late = !answer.too_late.is_empty();
                let text = match (late, answer.undone.is_empty()) {
                    (true, false) => "undone in part: some were already sent",
                    (true, true) => "too late to undo",
                    (false, _) => "undone",
                };
                self.status.notify(text, self.tick);
            }
            Err(error) => {
                tracing::warn!(code = ?error.code, "a calendar undo request failed");
                let text = format!("Could not undo: {}", error_line(&error));
                self.status.error(text, self.ctx.clock.now(), self.tick);
            }
        }
    }
}

#[cfg(test)]
impl CalendarScreen {
    /// As if the terminal was suspended past the grace: the ticks did not move.
    pub(super) fn pass_undo_deadline(&mut self) {
        match self.answers.last.as_mut() {
            Some(UndoRecord::Write(last)) => last.deadline = Instant::now(),
            Some(UndoRecord::Note(note)) => note.deadline = Instant::now(),
            None => {}
        }
    }
}
