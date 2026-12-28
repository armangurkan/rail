//! Draw the Learning page: a table with the splits of each account, the details of the selected
//! one, and the questions before hints go on or off.

use std::cell::Cell;

use rail_core::ops::splits::{
    HintLive, HintTest, SplitHintState, SplitLearningAccount, SplitLearningRow, SplitTrainingReport,
};
use rail_core::splits::{
    HINT_COUNTED, HINT_MIN_PAIRS, HINT_MORE_CHOICES, HINT_PLAIN_ONE_IN, HINT_TEST_CHOICES, HintForm,
};
use ratatui::style::{Modifier, Style};

use super::super::learning_page::{HintChange, Offer, Step, TableRow};
use super::teach::{draw_sections, section_heights};
use super::*;
use crate::cmd::daemon::{training_device, training_fallback};

// The sentences of this page name these numbers. A change of one of them needs new words here.
const _: () = assert!(
    HINT_MIN_PAIRS == 5
        && HINT_MORE_CHOICES == 10
        && HINT_TEST_CHOICES == 20
        && HINT_PLAIN_ONE_IN == 5
        && HINT_COUNTED == 1_000
);

/// The width from which the table shows the errors of the test.
const NUMBERS_FROM: usize = 62;
/// The width from which the table shows the number of choices.
const CHOICES_FROM: usize = 36;
// Each column is as wide as its heading or its longest word, so no value moves another column.
const CHOICES: usize = 7;
const STATE: usize = 11;
const WITH: usize = 10;
const WITHOUT: usize = 7;
/// The cells for the marker of the selected row.
const MARKER: usize = 2;
/// The details of a split stand below its name.
const INDENT: usize = 3;

struct Look<'a> {
    width: usize,
    theme: &'a Theme,
    icons: Icons,
    clock: &'a Clock,
}

const FEW: &str = "A test needs Jev's answers for at least 5 of your choices from senders with a \
                   clear habit. This split has fewer. Rail looks again after your next choice.";
const TAKEN_BACK: &str = "You corrected a larger part of the answers with the hint than of the \
                          plain ones. Rail asks your plain question. Press x for a new test.";
const MODEL_CHANGED: &str = "Another model of Jev answers now. Rail asks your plain question \
                             until the hint has passed a new test. The test starts at the latest \
                             a day after the last one, or press x.";

/// A text below the selected split.
struct Detail {
    text: String,
    /// The page promises a fact for each split. A low window drops the other texts first.
    is_fact: bool,
}

impl Detail {
    fn fact(text: String) -> Self {
        Self {
            text,
            is_fact: true,
        }
    }

    fn more(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_fact: false,
        }
    }
}

struct Parts {
    header: Vec<Row>,
    body: Vec<Row>,
    footer: Vec<Row>,
    /// The first line of the body on the screen.
    start: usize,
}

impl SplitUi {
    pub(super) fn draw_learning(
        &self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        icons: Icons,
        clock: &Clock,
    ) {
        let modal = TeachModal::new(area, self.learning.title());
        let look = Look {
            width: modal.width,
            theme,
            icons,
            clock,
        };
        let mut header = Vec::new();
        if modal.compact {
            plain(&mut header, modal.title, theme.accent);
        }
        let mut parts = self.parts(&look, modal.height, header);
        if parts.body.is_empty() {
            // The drawing keeps a line for the body: without one, the box would be too low.
            plain(&mut parts.body, "", theme.text);
        }
        let all = parts.header.iter().chain(&parts.body).chain(&parts.footer);
        // The whole text sizes the box, so it keeps its size while the text moves inside.
        let inner = modal.fit(frame, theme, all);
        parts.body.drain(..parts.start.min(parts.body.len()));
        draw_sections(frame, inner, parts.header, parts.body, parts.footer);
    }

    /// The table, or the question that stands in its place.
    fn parts(&self, look: &Look, height: u16, header: Vec<Row>) -> Parts {
        match &self.learning.step {
            Step::Table => self.table_parts(look, height, header),
            Step::Allow {
                account,
                line,
                read,
            } => {
                let body = consent_rows(account, look);
                // The keys after the end of the text can take more lines than those before it.
                // The text leaves room for both, so a yes never hides its last line.
                let keys = self.allow_keys(false, look).len();
                let keys = keys.max(self.allow_keys(true, look).len());
                let [_, room, _] = section_heights(height, header.len(), keys);
                let start = read_on(line, read, body.len(), room);
                Parts {
                    header,
                    body,
                    footer: self.allow_keys(read.get(), look),
                    start,
                }
            }
            Step::Stop { account } => Parts {
                header,
                body: stop_rows(account, look),
                footer: self.step_keys("y Stop hints", look),
                start: 0,
            },
        }
    }

    fn table_parts(&self, look: &Look, height: u16, mut header: Vec<Row>) -> Parts {
        let rows = self.learning.rows();
        self.header_rows(&mut header, look, !rows.is_empty());
        let footer = self.table_keys(look, rows.len());
        let [_, room, _] = section_heights(height, header.len(), footer.len());
        let room = usize::from(room);
        let (body, focus) = if rows.is_empty() {
            (self.no_rows(look), 0..0)
        } else {
            self.body_rows(&rows, look, room)
        };
        Parts {
            // The selected row stays on the screen with its details: together they fit.
            start: focus.end.saturating_sub(room),
            header,
            body,
            footer,
        }
    }

    fn header_rows(&self, header: &mut Vec<Row>, look: &Look, has_rows: bool) {
        let mut failure = |text: &str| wrapped(header, text, look.width, look.theme.error);
        if let Some(unconfirmed) = &self.learning.unconfirmed {
            failure(match unconfirmed {
                HintChange::Allow { .. } => {
                    "Rail could not confirm your yes. The table shows if hints are on."
                }
                HintChange::Stop { .. } => {
                    "Rail could not confirm the stop. The table shows if hints are still on."
                }
                HintChange::NewTest { .. } => "Rail could not plan a new test. x tries again.",
            });
        }
        if self.learning.read_failed {
            failure("Rail could not read what your choices teach. r reads again.");
        }
        let waiting = &self.snapshot.waiting;
        if !waiting.first.is_empty() {
            let text = match waiting.total {
                1 => "1 conversation waits for your answer. Press t.".to_owned(),
                total => format!(
                    "{} conversations wait for your answer. Press t.",
                    text::thousands(total.into())
                ),
            };
            wrapped(header, &text, look.width, look.theme.accent);
        }
        if has_rows {
            let headings = ["SPLIT", "CHOICES", "HINT", "WRONG WITH", "WITHOUT"];
            let style = look.theme.muted.add_modifier(Modifier::BOLD);
            plain(
                header,
                &format!("{:MARKER$}{}", "", table_line(look.width, headings)),
                style,
            );
        }
    }

    fn no_rows(&self, look: &Look) -> Vec<Row> {
        let mut rows = Vec::new();
        let text = if self.learning.answer.is_some() {
            "No account uses hosted sorting. Open Jev setup settings."
        } else if self.pending.is_some() {
            "Loading what your choices teach..."
        } else {
            return rows;
        };
        wrapped(&mut rows, text, look.width, look.theme.text);
        rows
    }

    /// The accounts with their splits, and the lines of the selected split with its details.
    /// These lines are at most `room`.
    fn body_rows(
        &self,
        rows: &[TableRow<'_>],
        look: &Look,
        room: usize,
    ) -> (Vec<Row>, std::ops::Range<usize>) {
        let selected = self.learning.selected(rows);
        let details = |row: &TableRow<'_>| self.detail_rows(row, look, room.saturating_sub(1));
        let longest = rows.iter().map(|row| details(row).len()).max().unwrap_or(0);
        let mut body = Vec::new();
        let mut focus = 0..0;
        let mut account = None;
        for (index, row) in rows.iter().enumerate() {
            if account != Some(&row.account.account) {
                account = Some(&row.account.account);
                self.account_rows(&mut body, row.account, look);
            }
            let start = body.len();
            let line = self.split_line(row, look.width);
            control(
                &mut body,
                &line,
                index == selected,
                true,
                look.theme,
                look.icons,
            );
            if index == selected {
                body.extend(details(row));
                focus = start..body.len();
            }
        }
        // Another selected row changes nothing about the height of the box.
        for _ in focus.len()..=longest {
            plain(&mut body, "", look.theme.text);
        }
        (body, focus)
    }

    fn account_rows(&self, body: &mut Vec<Row>, account: &SplitLearningAccount, look: &Look) {
        let answer = self.learning.answer.as_ref();
        let teaches = answer.is_some_and(|answer| answer.teaches_similar);
        let state = match (account.hints_allowed, teaches) {
            (true, true) => "Hints for Jev: on",
            (true, false) => "Hints for Jev: paused, :teach-similar is off",
            (false, _) => "Hints for Jev: off",
        };
        let address = text::escape(&account.account);
        let line = format!("{address}{:INDENT$}{state}", "");
        if text::width(&line) <= look.width {
            plain(body, &line, look.theme.text);
        } else {
            plain(body, &text::fit(&address, look.width), look.theme.text);
            indented(body, state, look, look.theme.text);
        }
    }

    fn split_line(&self, row: &TableRow<'_>, width: usize) -> String {
        let Some(split) = row.split else {
            return "No enabled split with a question.".to_owned();
        };
        let (state, test) = state_of(&split.hint);
        let share = |wrong: u32, pairs: u32| format!("{wrong}/{pairs}");
        let with = test.map(|test| share(test.wrong_with, test.pairs));
        let without = test.map(|test| share(test.wrong_without, test.pairs));
        table_line(
            width,
            [
                self.name(split.split_id),
                &text::thousands(split.choices.into()),
                state,
                with.as_deref().unwrap_or_default(),
                without.as_deref().unwrap_or_default(),
            ],
        )
    }

    /// The details of a split in at most `room` lines. A text without room for all its lines is
    /// not there, and the facts get their lines first.
    fn detail_rows(&self, row: &TableRow<'_>, look: &Look, room: usize) -> Vec<Row> {
        let (Some(split), Some(answer)) = (row.split, &self.learning.answer) else {
            return Vec::new();
        };
        let mut details = hint_details(&split.hint, answer.teaches_similar, look.clock);
        details.push(Detail::more(example_words(split, answer.teaches_similar)));
        details.extend(training_details(split.training.as_ref(), look.clock));
        let mut texts: Vec<_> = details
            .iter()
            .map(|detail| {
                let mut lines = Vec::new();
                indented(&mut lines, &detail.text, look, look.theme.muted);
                (detail.is_fact, lines)
            })
            .collect();
        let mut left = room;
        for facts in [true, false] {
            for (_, lines) in texts.iter_mut().filter(|(is_fact, _)| *is_fact == facts) {
                match left.checked_sub(lines.len()) {
                    Some(rest) => left = rest,
                    None => lines.clear(),
                }
            }
        }
        texts.into_iter().flat_map(|(_, lines)| lines).collect()
    }

    fn table_keys(&self, look: &Look, rows: usize) -> Vec<Row> {
        let mut keys = Vec::new();
        if self.changes_hints() {
            plain(&mut keys, "Saving...", look.theme.muted);
            plain(&mut keys, "Esc Close", look.theme.muted);
            return keys;
        }
        let offers = self.learning_offers();
        let hints = offers.hints.map(|offer| match offer {
            Offer::Allow => "h Hints for Jev",
            Offer::Stop => "h Stop hints",
        });
        let actions = [
            hints,
            offers.new_test.then_some("x New test"),
            offers.teach.then_some("t Teach me"),
            offers.read.then_some("r Read again"),
        ];
        key_rows(&mut keys, actions, look.width, look.theme.accent);
        if keys.is_empty() {
            // The next selected row can have a key: the box keeps its height.
            plain(&mut keys, "", look.theme.text);
        }
        let moves = [(rows > 1).then_some("Up/Down Select"), Some("Esc Close")];
        key_rows(&mut keys, moves, look.width, look.theme.muted);
        keys
    }

    fn allow_keys(&self, was_read: bool, look: &Look) -> Vec<Row> {
        if was_read {
            return self.step_keys("y Allow hints", look);
        }
        let mut keys = Vec::new();
        let names = [Some("Down Read on"), Some("Esc Back")];
        key_rows(&mut keys, names, look.width, look.theme.muted);
        keys
    }

    fn step_keys(&self, yes: &str, look: &Look) -> Vec<Row> {
        let (first, style) = if self.changes_hints() {
            ("Saving...", look.theme.muted)
        } else {
            (yes, look.theme.accent)
        };
        let mut keys = Vec::new();
        let names = [Some(first), Some("Esc Back")];
        key_rows(&mut keys, names, look.width, style);
        keys
    }
}

/// One line of the table without its marker. The name gets what the other columns leave.
fn table_line(width: usize, [name, choices, state, with, without]: [&str; 5]) -> String {
    let mut columns = String::new();
    if width >= CHOICES_FROM {
        columns = format!("  {}", text::pad_left(choices, CHOICES));
    }
    columns = format!("{columns}  {}", text::pad(state, STATE));
    if width >= NUMBERS_FROM {
        let (with, without) = (text::pad_left(with, WITH), text::pad_left(without, WITHOUT));
        columns = format!("{columns}  {with}  {without}");
    }
    let rest = width.saturating_sub(MARKER + text::width(&columns));
    format!("{}{columns}", text::pad(name, rest))
}

/// Put as many keys in a line as fit.
fn key_rows<const N: usize>(
    rows: &mut Vec<Row>,
    keys: [Option<&str>; N],
    width: usize,
    style: Style,
) {
    let mut line = String::new();
    for key in keys.into_iter().flatten() {
        let longer = format!("{line}   {key}");
        if line.is_empty() {
            line = key.to_owned();
        } else if text::width(&longer) <= width {
            line = longer;
        } else {
            plain(rows, &line, style);
            line = key.to_owned();
        }
    }
    if !line.is_empty() {
        plain(rows, &line, style);
    }
}

fn indented(rows: &mut Vec<Row>, value: &str, look: &Look, style: Style) {
    let width = look.width.saturating_sub(INDENT);
    for line in text::wrap(&text::escape(value), width) {
        plain(rows, &format!("{:INDENT$}{line}", ""), style);
    }
}

/// The word of a state in the table, and the test whose errors stand beside it.
fn state_of(hint: &SplitHintState) -> (&'static str, Option<&HintTest>) {
    match hint {
        SplitHintState::Off => ("off", None),
        SplitHintState::Paused => ("paused", None),
        SplitHintState::Planned => ("planned", None),
        SplitHintState::Few => ("too few", None),
        SplitHintState::Testing { .. } => ("testing", None),
        SplitHintState::InUse { test, .. } => ("in use", Some(test)),
        SplitHintState::NotBetter { test } => ("not better", Some(test)),
        SplitHintState::TakenBack { test, .. } => ("taken back", Some(test)),
        SplitHintState::ModelChanged { test } => ("new model", Some(test)),
    }
}

/// What the page says about the hint of a split. The errors of a test are a fact.
fn hint_details(hint: &SplitHintState, teaches_similar: bool, clock: &Clock) -> Vec<Detail> {
    let (test, says) = match hint {
        SplitHintState::Off if teaches_similar => (None, "Press h to read what hints do.".into()),
        SplitHintState::Off => (
            None,
            "Turn on :teach-similar first. Then you can allow hints here.".into(),
        ),
        SplitHintState::Paused => (
            None,
            "Paused while :teach-similar is off. Rail keeps the results of the tests.".into(),
        ),
        SplitHintState::Planned => (None, "Rail plans the test of the hint.".into()),
        SplitHintState::Few => (None, FEW.into()),
        SplitHintState::Testing { answered, of } => (
            None,
            format!(
                "Jev answers {of} of your own choices again, with the hint and without it. \
                 {answered} of {of} are ready."
            ),
        ),
        SplitHintState::InUse {
            form,
            since,
            test,
            live,
        } => return use_details(*form, *since, test, live, clock),
        SplitHintState::NotBetter { test } => (
            Some(test),
            "Rail asks your plain question and tests again after 10 more choices.".into(),
        ),
        SplitHintState::TakenBack { since, test } => (
            Some(test),
            format!("Taken back: {}. {TAKEN_BACK}", clock.short(*since)),
        ),
        SplitHintState::ModelChanged { test } => (Some(test), MODEL_CHANGED.into()),
    };
    let test = test.map(|test| Detail::fact(test_words(test)));
    test.into_iter().chain([Detail::more(says)]).collect()
}

/// The hint of a sender whose mail the person files is on the page word for word. The other
/// direction is named beside it.
fn use_details(
    form: HintForm,
    since: i64,
    test: &HintTest,
    live: &HintLive,
    clock: &Clock,
) -> Vec<Detail> {
    vec![
        Detail::fact(format!(
            "In use since: {}. {}",
            clock.short(since),
            test_words(test)
        )),
        Detail::more(live_words(live)),
        Detail::more(format!(
            "Hint: \"{}\" For senders whose mail you keep out of the split, the hint says \"do \
             not belong\".",
            rail_core::splits::habit(form, true)
        )),
    ]
}

fn test_words(test: &HintTest) -> String {
    format!(
        "Test: {} of {} answers wrong with the hint, {} of {} without it.",
        test.wrong_with, test.pairs, test.wrong_without, test.pairs
    )
}

/// The answers for new mail that the person corrected, with the hint and without it.
fn live_words(live: &HintLive) -> String {
    let number = |n: u32| text::thousands(n.into());
    let answers = |n: u32| counted(n.into(), "answer");
    let (with, without) = (live.with_corrected, live.without_corrected);
    match live.answers {
        Some(all) if all.with == 0 && all.without == 0 => "New mail: no answer yet.".to_owned(),
        Some(all) => format!(
            "New mail: you corrected {} of {} with the hint and {} of {} without it.",
            number(with),
            answers(all.with),
            number(without),
            number(all.without)
        ),
        None => format!(
            "New mail: you corrected {} with the hint and {} without it, of at least 1,000 \
             answers.",
            answers(with),
            number(without)
        ),
    }
}

/// `1 answer`, `1,204 answers`.
fn counted(n: u64, one: &str) -> String {
    let plural = if n == 1 { "" } else { "s" };
    format!("{} {one}{plural}", text::thousands(n))
}

fn example_words(split: &SplitLearningRow, teaches_similar: bool) -> String {
    let examples = text::thousands(split.examples.into());
    match (split.choices, split.examples, teaches_similar) {
        (0, ..) => "Examples: none yet.".to_owned(),
        (_, 0, _) => "Examples: none of these choices can compare mail yet.".to_owned(),
        (_, 1, true) => "Examples: 1 of these choices compares new mail.".to_owned(),
        (_, _, true) => format!("Examples: {examples} of these choices compare new mail."),
        (_, n, false) => format!(
            "Examples: {examples} of these choices. {} no mail while :teach-similar is off.",
            if n == 1 {
                "It compares"
            } else {
                "They compare"
            }
        ),
    }
}

/// The last training, and the reason why it used no GPU. A low window can drop the reason alone.
fn training_details(training: Option<&SplitTrainingReport>, clock: &Clock) -> Vec<Detail> {
    let Some(training) = training else {
        return vec![Detail::more(
            "Local model: no training yet. It learns from your answers to its suggestions.",
        )];
    };
    let mut details = vec![Detail::fact(format!(
        "Last training of the local model: {}, {}, {}, {} ms.",
        clock.short(training.finished_at),
        training_device(&training.status),
        counted(training.status.signed_examples as u64, "example"),
        text::thousands(training.milliseconds)
    ))];
    let reason = training_fallback(&training.status);
    if !reason.is_empty() {
        details.push(Detail::fact(reason.trim_start().to_owned()));
    }
    details
}

/// What the person agrees to. When the meaning of these words changes, the core's
/// `HINT_CONSENT_VERSION` rises too, and each account has to agree again.
fn consent_rows(account: &str, look: &Look) -> Vec<Row> {
    let account_line = format!("With hints on, Jev also gets this for the account {account}:");
    let mut rows = Vec::new();
    for text in [
        "Rail can add a short hint to your question, for example \"Past choices of the user: \
         conversations from the sender of the first received message belong to this criterion.\" \
         The hint comes from your own choices.",
        account_line.as_str(),
        "- how you filed earlier mail from the sender of the mail: in the split, or not in it. The \
         hint holds no address and no text of the earlier mail.",
        "- new mail that your lessons or the local model already filed. Without hints, Jev gets \
         this mail only when it must answer for another split, or when nothing on your computer \
         files it any more. Rail sends it to find lessons that are wrong.",
        "- for a test before use: for each split up to 20 conversations that you filed yourself \
         and that Jev received before. They can be outside your Inbox now. A new test sends them \
         again: after a change of your question, after more choices, after a change of Jev, when \
         you allow hints again, or when you press x. In one test a conversation goes to Jev up to \
         three times, when Jev gives no answer or changes its model.",
        "Rail uses a hint only where it made fewer errors than your plain question. One new \
         conversation in five still gets the plain question, so that Rail can compare.",
        "Your approval for hosted sorting still applies: the same service, the same key and the \
         same rules for the data.",
        "This holds for each split of this account, also for later ones. You can turn hints off \
         here at any time. Rail cannot call back what it already sent.",
    ] {
        match text.strip_prefix("- ") {
            Some(item) => item_rows(&mut rows, item, look),
            None => wrapped(&mut rows, text, look.width, look.theme.text),
        }
    }
    rows
}

fn item_rows(rows: &mut Vec<Row>, item: &str, look: &Look) {
    let mut lead = "- ";
    for line in text::wrap(item, look.width.saturating_sub(lead.len())) {
        plain(rows, &format!("{lead}{line}"), look.theme.text);
        lead = "  ";
    }
}

fn stop_rows(account: &str, look: &Look) -> Vec<Row> {
    let mut rows = Vec::new();
    let text = format!(
        "Stop hints for {account}? Rail asks your plain question again, and the test results of \
         this account go. Your choices still teach."
    );
    wrapped(&mut rows, &text, look.width, look.theme.text);
    rows
}

/// The first line of the text on the screen. The end of the text on the screen makes a yes
/// possible, also when a larger window shows it later.
fn read_on(line: &Cell<usize>, read: &Cell<bool>, lines: usize, room: u16) -> usize {
    let last = lines.saturating_sub(usize::from(room));
    line.set(line.get().min(last));
    read.set(read.get() || line.get() == last);
    line.get()
}
