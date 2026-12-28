use super::*;

/// A hint in use, and new mail that Jev answered with it and without it.
pub(super) struct Compared {
    pub(super) conn: Connection,
    snapshot: SplitSnapshot,
    pub(super) split: SplitId,
    pub(super) hinted: Vec<i64>,
    pub(super) plain: Vec<i64>,
}

/// The answers with the hint say "in this split", the plain ones say "not in this split".
pub(super) fn compared(hinted: usize, plain: usize) -> Compared {
    compared_with(hinted, plain, 0.9)
}

fn compared_with(hinted: usize, plain: usize, answer: f64) -> Compared {
    let (mut conn, mut snapshot, split) = hint_in_use();
    keep_only(&mut conn, &mut snapshot, split);
    let hinted: Vec<i64> = conversations(split, false).take(hinted).collect();
    let plain: Vec<i64> = conversations(split, true).take(plain).collect();
    for id in hinted.iter().chain(&plain) {
        asked_and_answered(&mut conn, &snapshot, (1, *id, NEWS), [0.1, answer]);
    }
    Compared {
        conn,
        snapshot,
        split,
        hinted,
        plain,
    }
}

impl Compared {
    /// The person files each of these mails. Rail looks at the hint after each choice, so the
    /// first look can already end the habit. Returns the state of the hint after all of them.
    pub(super) fn choose(&mut self, ids: Vec<i64>, included: bool) -> String {
        for id in ids {
            file(&mut self.conn, &self.snapshot, id, self.split, included);
            steps(&mut self.conn);
        }
        self.state()
    }

    pub(super) fn state(&mut self) -> String {
        steps(&mut self.conn);
        known(&self.conn, self.split).unwrap().0
    }

    pub(super) fn change(&self, id: i64, change: &str) {
        let sql = format!("UPDATE split_hint_answers SET {change} WHERE thread_id=?1");
        assert_eq!(self.conn.execute(&sql, [id]).unwrap(), 1);
    }
}

/// The first correction ends the habit, so Rail uses the plain answers again. The errors of the
/// hint still count: they are what this comparison is for.
#[test]
fn a_hint_with_more_corrections_is_taken_back() {
    let mut all = compared(6, 5);
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "taken_back");
    for id in &all.hinted[3..] {
        assert_eq!(decides(&all.conn, *id, all.split), Some(0.1));
        assert!(!stored(&all.conn, *id, all.split).unwrap().3);
    }
    // The form and the numbers of the test stay, for the window.
    let (_, form, choices, _) = known(&all.conn, all.split).unwrap();
    assert_eq!((form, choices), (Some(1), 5));
    let since: i64 = all
        .conn
        .query_row("SELECT decided_at FROM split_hint_uses", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(since, NOW, "the window says since when");
}

/// Rail asks a question with the hint four times as often as the plain question. So chance often
/// corrects three answers with the hint before the first plain one.
#[test]
fn the_hint_must_also_be_worse_with_one_more_corrected_plain_answer() {
    let mut all = compared(20, 5);
    // Four of twenty are as many of each hundred as one of five.
    assert_eq!(all.choose(all.hinted[..4].to_vec(), false), "in_use");
    assert_eq!(all.choose(all.hinted[4..5].to_vec(), false), "taken_back");
}

#[test]
fn two_corrections_are_not_enough() {
    let mut all = compared(6, 5);
    assert_eq!(all.choose(all.hinted[..2].to_vec(), false), "in_use");
    assert_eq!(all.choose(all.hinted[2..3].to_vec(), false), "taken_back");
}

#[test]
fn four_plain_answers_are_not_enough() {
    const SHOP: &str = "shop@example.test";
    let mut all = compared(6, 4);
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "in_use");
    // The habit for this sender ended, so the fifth plain answer is about mail of another one.
    for id in [21, 22] {
        mail(&mut all.conn, 1, id, SHOP);
    }
    assert_eq!(all.choose(vec![21, 22], true), "in_use");
    let fifth = conversations(all.split, true).nth(4).unwrap();
    let mail = (1, fifth, SHOP);
    asked_and_answered(&mut all.conn, &all.snapshot, mail, [0.1, 0.9]);
    assert_eq!(all.state(), "taken_back");
}

#[test]
fn a_plain_question_with_as_many_errors_keeps_the_hint() {
    let mut all = compared(6, 6);
    // Three of six plain answers left out mail that belongs into the split.
    assert_eq!(all.choose(all.plain[..3].to_vec(), true), "in_use");
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "in_use");
    // One more error of the hint than of the plain question can be chance. Two more are enough.
    assert_eq!(all.choose(all.hinted[3..4].to_vec(), false), "in_use");
    assert_eq!(all.choose(all.hinted[4..5].to_vec(), false), "taken_back");
}

/// The plain question made two errors in five answers. Seven in twelve are fewer than three in
/// five.
#[test]
fn the_part_of_wrong_answers_counts_and_not_their_number() {
    let mut all = compared(12, 5);
    assert_eq!(all.choose(all.plain[..2].to_vec(), true), "in_use");
    assert_eq!(all.choose(all.hinted[..7].to_vec(), false), "in_use");
    // Eight in twelve are more.
    assert_eq!(all.choose(all.hinted[7..8].to_vec(), false), "taken_back");
}

#[test]
fn a_choice_that_agrees_with_the_hint_is_no_correction() {
    let mut all = compared(6, 5);
    assert_eq!(all.choose(all.hinted.clone(), true), "in_use");
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "taken_back");
}

/// Rail leaves mail with an unsure answer in the Inbox. The limit is that of every answer.
#[test]
fn an_unsure_answer_left_the_mail_out_of_the_split() {
    for (answer, state) in [(0.7, "taken_back"), (0.71, "in_use")] {
        let mut all = compared_with(6, 5, answer);
        assert_eq!(
            all.choose(all.hinted[..3].to_vec(), true),
            state,
            "{answer}"
        );
    }
}

#[test]
fn a_cleared_choice_is_no_correction() {
    let mut all = compared(6, 5);
    for id in &all.hinted[..3] {
        let choice = file(&mut all.conn, &all.snapshot, *id, all.split, false);
        write(&mut all.conn, |tx| undo(tx, choice.undo_token, NOW));
    }
    assert_eq!(all.state(), "in_use");
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "taken_back");
}

#[test]
fn answers_before_the_start_of_use_do_not_count() {
    let mut all = compared(6, 5);
    for id in &all.hinted[..3] {
        all.change(*id, "answered_at=1699999940");
    }
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "in_use");
    assert_eq!(all.choose(all.hinted[3..].to_vec(), false), "taken_back");
}

/// A check asks about mail that a lesson filed. It says nothing about open questions.
#[test]
fn checks_do_not_count() {
    let mut all = compared(6, 5);
    for id in &all.hinted[..3] {
        all.change(*id, "arm='check',in_use=0");
    }
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "in_use");
    assert_eq!(all.choose(all.hinted[3..].to_vec(), false), "taken_back");
}

/// The plain answer to a check left the mail out, and the person puts it in.
#[test]
fn a_corrected_check_is_no_error_of_the_hint() {
    let mut all = compared(6, 5);
    for id in &all.hinted[..3] {
        all.change(*id, "arm='check',in_use=0");
    }
    assert_eq!(all.choose(all.hinted[..3].to_vec(), true), "in_use");
}

/// Three of three questions with the hint had a wrong answer. Twelve checks do not make that three
/// of fifteen.
#[test]
fn checks_do_not_hide_the_errors_of_a_hint() {
    let mut all = compared(15, 5);
    for id in &all.hinted[3..] {
        all.change(*id, "arm='check',in_use=0");
    }
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "taken_back");
}

/// Four plain answers are too few, and the fifth came before the start of use.
#[test]
fn an_older_plain_answer_judges_no_hint() {
    let mut all = compared(6, 5);
    all.change(all.plain[0], "answered_at=1699999940");
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "in_use");
}

/// Two splits of the account have a hint in use. The person corrects the answers of one of them.
#[test]
fn only_the_hint_that_is_worse_is_taken_back() {
    for worse in [0, 1] {
        let (mut conn, mut snapshot, _) = hint_in_use();
        snapshot.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
        snapshot.revision = ConfigRevision::from_bytes(b"no limit for a day");
        write(&mut conn, |tx| reconcile(tx, &snapshot));
        put_in_use(&conn, snapshot.definitions[1].id, HintForm::Soft);
        let (split, good) = (
            snapshot.definitions[worse].id,
            snapshot.definitions[1 - worse].id,
        );
        for id in [13, 14] {
            mail(&mut conn, 1, id, NEWS);
            file(&mut conn, &snapshot, id, split, true);
        }
        let hinted: Vec<i64> = conversations(split, false).take(6).collect();
        let plain: Vec<i64> = conversations(split, true).take(5).collect();
        for id in hinted.iter().chain(&plain) {
            asked_and_answered(&mut conn, &snapshot, (1, *id, NEWS), [0.1, 0.9]);
        }
        for id in &hinted[..3] {
            assert_eq!(known(&conn, split).unwrap().0, "in_use", "{worse}: {id}");
            file(&mut conn, &snapshot, *id, split, false);
            steps(&mut conn);
        }
        assert_eq!(known(&conn, split).unwrap().0, "taken_back", "{worse}");
        assert_eq!(known(&conn, good).unwrap().0, "in_use", "{worse}");
    }
}
