//! The Learning page: what the choices of the person taught in each account with hosted sorting,
//! and whether Jev may get hints from them.

use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::*;
use crate::tui::text;

#[derive(Default)]
pub(super) struct Learning {
    pub(super) answer: Option<SplitLearningResponse>,
    /// The account and the split of the selected row. The first answer selects its first row;
    /// after that only a move changes the selection.
    at: Option<Place>,
    pub(super) step: Step,
    pub(super) read_failed: bool,
    /// The connection ended during a change: the next list reads the rows again.
    read_due: bool,
    /// A change without an answer. The line about it ends when the rows show the change.
    pub(super) unconfirmed: Option<HintChange>,
}

/// The address of an account, and one of its splits.
type Place = (String, Option<SplitId>);

/// What the page shows: its table, or the question before a change for one account.
#[derive(Default)]
pub(super) enum Step {
    #[default]
    Table,
    Allow {
        account: String,
        /// The first line of the text on the screen. The drawing holds it inside the text.
        line: Cell<usize>,
        /// Whether the end of the text was on the screen. Before that, a yes is not possible.
        read: Cell<bool>,
    },
    Stop {
        account: String,
    },
}

/// A change of the hints that the daemon was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::tui::screens::mail) enum HintChange {
    Allow { account: String },
    Stop { account: String },
    NewTest { account: String, split: SplitId },
}

impl HintChange {
    pub fn of(command: &SplitCommand) -> Option<Self> {
        match command {
            SplitCommand::HintConsent(request) => {
                let account = request.account.clone();
                Some(if request.allow {
                    Self::Allow { account }
                } else {
                    Self::Stop { account }
                })
            }
            SplitCommand::HintReset(request) => Some(Self::NewTest {
                account: request.account.clone(),
                split: request.split_id,
            }),
            _ => None,
        }
    }

    /// What the person reads about the end of this change: nothing when there was no result to
    /// forget, and an error when the daemon did not confirm the change.
    pub fn told(&self, reply: Option<&SplitReply>) -> Result<Option<String>, String> {
        let allows = |account: &String| match reply {
            Some(SplitReply::HintConsent(answer)) => Some(answer.accounts.contains(account)),
            _ => None,
        };
        match self {
            Self::Allow { account } if allows(account) == Some(true) => Ok(Some(format!(
                "Hints are on for {}. Rail tests them before use.",
                text::escape(account)
            ))),
            Self::Allow { account } => Err(format!(
                "Rail could not confirm your yes to hints for {}. Open Learning to check it.",
                text::escape(account)
            )),
            Self::Stop { account } if allows(account) == Some(false) => Ok(Some(format!(
                "Hints are off for {}.",
                text::escape(account)
            ))),
            Self::Stop { account } => Err(format!(
                "Rail could not confirm the stop of hints for {}. Open Learning to check it.",
                text::escape(account)
            )),
            Self::NewTest { .. } => match reply {
                Some(SplitReply::HintReset(answer)) => Ok(answer
                    .reset
                    .then(|| "Rail plans a new test of the hint.".to_owned())),
                _ => Err(
                    "Rail could not plan a new test of the hint. Open Learning to try again."
                        .to_owned(),
                ),
            },
        }
    }

    /// Whether the rows still show the state before the change.
    fn is_open(&self, answer: &SplitLearningResponse) -> bool {
        let (Self::Allow { account } | Self::Stop { account } | Self::NewTest { account, .. }) =
            self;
        let mut accounts = answer.accounts.iter();
        let Some(row) = accounts.find(|row| row.account == *account) else {
            return false;
        };
        match self {
            Self::Allow { .. } => !row.hints_allowed,
            Self::Stop { .. } => row.hints_allowed,
            Self::NewTest { split, .. } => row
                .splits
                .iter()
                .any(|row| row.split_id == *split && ends_with_a_result(&row.hint)),
        }
    }
}

/// What the key `h` offers for an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Offer {
    Allow,
    Stop,
}

/// Whether a person can ask for a new test: the last one ended, and its hint is not in use.
fn ends_with_a_result(hint: &SplitHintState) -> bool {
    matches!(
        hint,
        SplitHintState::NotBetter { .. }
            | SplitHintState::TakenBack { .. }
            | SplitHintState::ModelChanged { .. }
    )
}

/// One row of the table. An account without a split that has a question has one row too.
#[derive(Clone, Copy)]
pub(super) struct TableRow<'a> {
    pub(super) account: &'a SplitLearningAccount,
    pub(super) split: Option<&'a SplitLearningRow>,
}

impl TableRow<'_> {
    fn place(&self) -> Place {
        (
            self.account.account.clone(),
            self.split.map(|split| split.split_id),
        )
    }
}

/// What the keys of the table can do for the selected row.
pub(super) struct Offers {
    pub(super) hints: Option<Offer>,
    pub(super) new_test: bool,
    pub(super) teach: bool,
    pub(super) read: bool,
}

/// Whether a request belongs to the Learning page.
pub(super) fn of_learning(command: &SplitCommand) -> bool {
    matches!(
        command,
        SplitCommand::Learning(_) | SplitCommand::HintConsent(_) | SplitCommand::HintReset(_)
    )
}

impl Learning {
    pub(super) fn rows(&self) -> Vec<TableRow<'_>> {
        let accounts = self.answer.iter().flat_map(|answer| &answer.accounts);
        accounts
            .flat_map(|account| {
                let without = account.splits.is_empty().then_some(None);
                let splits = account.splits.iter().map(Some).chain(without);
                splits.map(move |split| TableRow { account, split })
            })
            .collect()
    }

    /// The row with the selected split. Without it, the first row of its account.
    pub(super) fn selected(&self, rows: &[TableRow<'_>]) -> usize {
        let Some((account, split)) = &self.at else {
            return 0;
        };
        let position = |same_split: bool| {
            rows.iter().position(|row| {
                row.account.account == *account
                    && (!same_split || row.split.map(|row| row.split_id) == *split)
            })
        };
        position(true).or_else(|| position(false)).unwrap_or(0)
    }

    fn selected_row(&self) -> Option<TableRow<'_>> {
        let rows = self.rows();
        rows.get(self.selected(&rows)).copied()
    }

    fn move_by(&mut self, forward: bool) {
        match &self.step {
            Step::Table => {
                let rows = self.rows();
                let at = self.selected(&rows);
                let next = if forward {
                    at + 1
                } else {
                    at.saturating_sub(1)
                };
                let place = rows.get(next).map(TableRow::place);
                if place.is_some() {
                    self.at = place;
                }
            }
            Step::Allow { line, .. } if forward => line.set(line.get() + 1),
            Step::Allow { line, .. } => line.set(line.get().saturating_sub(1)),
            Step::Stop { .. } => {}
        }
    }

    /// What `h` offers for an account: a stop, or a yes while choices teach similar mail.
    fn offer_for(&self, account: &SplitLearningAccount) -> Option<Offer> {
        let teaches = self.answer.as_ref().is_some_and(|all| all.teaches_similar);
        if account.hints_allowed {
            Some(Offer::Stop)
        } else {
            teaches.then_some(Offer::Allow)
        }
    }

    /// Whether the rows still offer the change that the question on the screen is about.
    fn step_fits(&self) -> bool {
        let (address, offer) = match &self.step {
            Step::Table => return true,
            Step::Allow { account, .. } => (account, Offer::Allow),
            Step::Stop { account } => (account, Offer::Stop),
        };
        let mut accounts = self.answer.iter().flat_map(|answer| &answer.accounts);
        accounts.any(|row| row.account == *address && self.offer_for(row) == Some(offer))
    }

    fn take(&mut self, answer: SplitLearningResponse) {
        self.read_failed = false;
        self.unconfirmed.take_if(|change| !change.is_open(&answer));
        self.answer = Some(answer);
        if self.at.is_none() {
            self.at = self.rows().first().map(TableRow::place);
        }
        if !self.step_fits() {
            self.step = Step::Table;
        }
    }

    /// Close the question on the screen, and say whether there was one.
    pub(super) fn step_back(&mut self) -> bool {
        !matches!(std::mem::take(&mut self.step), Step::Table)
    }

    pub(super) fn title(&self) -> &'static str {
        match self.step {
            Step::Table => "Learning",
            Step::Allow { .. } => "Hints for Jev",
            Step::Stop { .. } => "Stop hints for Jev",
        }
    }
}

impl SplitUi {
    pub fn open_learning(&mut self) -> UiOutcome {
        self.page = Page::Learning;
        self.learning = Learning::default();
        UiOutcome {
            effect: self.read_learning(),
            ..UiOutcome::default()
        }
    }

    /// A new list came. Rows that are missing or show an older view are read again.
    pub fn renew_learning(&mut self) -> Option<SplitEffect> {
        let Learning {
            answer,
            read_failed,
            read_due,
            ..
        } = &self.learning;
        let is_old = answer
            .as_ref()
            .is_none_or(|answer| answer.view_revision.0 < self.known_view_revision.0);
        if self.page != Page::Learning || !(is_old || *read_failed || *read_due) {
            return None;
        }
        self.read_learning()
    }

    fn read_learning(&mut self) -> Option<SplitEffect> {
        let read = self.send(SplitCommand::Learning(SplitLearningRequest {}))?;
        self.learning.read_due = false;
        Some(read)
    }

    /// Whether a change waits for its answer. Until then the keys of the page do nothing.
    pub(super) fn changes_hints(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|work| HintChange::of(&work.command).is_some())
    }

    /// A change does not wait for a running read: the rows are read again after it.
    fn change_learning(&mut self, command: SplitCommand) -> Option<SplitEffect> {
        self.pending
            .take_if(|work| matches!(work.command, SplitCommand::Learning(_)));
        let change = self.send(command)?;
        self.learning.unconfirmed = None;
        Some(change)
    }

    pub(super) fn learning_offers(&self) -> Offers {
        let row = self.learning.selected_row();
        Offers {
            hints: row.and_then(|row| self.learning.offer_for(row.account)),
            new_test: row
                .and_then(|row| row.split)
                .is_some_and(|split| ends_with_a_result(&split.hint)),
            teach: !self.snapshot.waiting.first.is_empty(),
            read: self.learning.read_failed && self.pending.is_none(),
        }
    }

    pub(super) fn learning_key(&mut self, key: KeyEvent) -> UiOutcome {
        if self.changes_hints() {
            return UiOutcome::default();
        }
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.learning.move_by(false),
            KeyCode::Down | KeyCode::Tab => self.learning.move_by(true),
            // A held letter answers no question that its first press opened.
            KeyCode::Char(letter)
                if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE =>
            {
                return self.learning_letter(letter);
            }
            _ => {}
        }
        UiOutcome::default()
    }

    fn learning_letter(&mut self, letter: char) -> UiOutcome {
        let (account, allow) = match (&self.learning.step, letter) {
            (Step::Table, _) => return self.table_letter(letter),
            (Step::Allow { account, read, .. }, 'y') if read.get() => (account.clone(), true),
            (Step::Stop { account }, 'y') => (account.clone(), false),
            _ => return UiOutcome::default(),
        };
        let request = SplitHintConsentRequest { account, allow };
        UiOutcome {
            effect: self.change_learning(SplitCommand::HintConsent(request)),
            ..UiOutcome::default()
        }
    }

    fn table_letter(&mut self, letter: char) -> UiOutcome {
        let offers = self.learning_offers();
        let place = self.learning.selected_row().map(|row| row.place());
        let mut outcome = UiOutcome::default();
        match (letter, place) {
            ('h', Some((account, _))) => self.ask_before(offers.hints, account),
            ('x', Some((account, Some(split_id)))) if offers.new_test => {
                let request = SplitHintResetRequest { account, split_id };
                outcome.effect = self.change_learning(SplitCommand::HintReset(request));
            }
            ('t', _) => outcome.teach = self.snapshot.waiting.first.first().cloned(),
            ('r', _) if offers.read => outcome.effect = self.read_learning(),
            _ => {}
        }
        outcome
    }

    fn ask_before(&mut self, offer: Option<Offer>, account: String) {
        self.learning.step = match offer {
            Some(Offer::Allow) => Step::Allow {
                account,
                line: Cell::default(),
                read: Cell::default(),
            },
            Some(Offer::Stop) => Step::Stop { account },
            None => Step::Table,
        };
    }

    /// Rows of an older view than the newest list are read once more, as long as each answer is
    /// newer than the one before it.
    pub(super) fn learning_done(&mut self, answer: SplitLearningResponse) -> UiOutcome {
        let view = answer.view_revision.0;
        let is_newer = self
            .learning
            .answer
            .as_ref()
            .is_none_or(|before| before.view_revision.0 < view);
        self.learning.take(answer);
        let effect = if is_newer && view < self.known_view_revision.0 {
            self.read_learning()
        } else {
            None
        };
        UiOutcome {
            effect,
            ..UiOutcome::default()
        }
    }

    /// The rows are read again after each change. Without a result to forget they were old, and
    /// nothing is said.
    pub(super) fn hint_change_done(
        &mut self,
        command: &SplitCommand,
        reply: &SplitReply,
    ) -> UiOutcome {
        let told = HintChange::of(command).map(|change| change.told(Some(reply)));
        let Some(Ok(text)) = told else {
            return self.learning_failed(command);
        };
        self.learning.step = Step::Table;
        let done = text.map_or_else(UiOutcome::default, |text| committed(text, None));
        UiOutcome {
            effect: self.read_learning(),
            ..done
        }
    }

    /// A failed read keeps the older rows. After a change without an answer the rows are read
    /// again, because only they can say what Rail stored.
    pub(super) fn learning_failed(&mut self, command: &SplitCommand) -> UiOutcome {
        let Some(change) = HintChange::of(command) else {
            self.learning.read_failed = true;
            return UiOutcome::default();
        };
        self.learning.step = Step::Table;
        self.learning.unconfirmed = Some(change);
        UiOutcome {
            effect: self.read_learning(),
            ..UiOutcome::default()
        }
    }

    /// The same as after a failure, but the next read waits for the list of the new connection.
    pub(super) fn learning_connection_lost(&mut self) {
        let Some(work) = self.pending.take_if(|work| of_learning(&work.command)) else {
            return;
        };
        match HintChange::of(&work.command) {
            None => self.learning.read_failed = true,
            Some(change) => {
                self.learning.step = Step::Table;
                self.learning.unconfirmed = Some(change);
                self.learning.read_due = true;
            }
        }
    }
}
