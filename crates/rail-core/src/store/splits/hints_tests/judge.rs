use super::*;

/// One conversation of the test: whether the person put it into the split, then the answer of Jev
/// without a hint, with the soft one and with the firm one.
type Tested = (bool, [f64; 3]);

const IN: f64 = 0.9;
const OUT: f64 = 0.1;

/// Every row of a test has its answers, or failed. Then Rail decides about the hint.
fn judged(rows: &[Tested], failed: i64) -> (String, Option<i64>, [i64; 4]) {
    let (mut conn, mut snapshot) = fixture();
    let split = snapshot.definitions[0].id;
    keep_only(&mut conn, &mut snapshot, split);
    allow(&conn, 1);
    lane::start_test(&conn, split);
    conn.execute("UPDATE split_hint_uses SET model=?1", [MODEL])
        .unwrap();
    let answered = rows.iter().map(|(included, all)| (*included, Some(*all)));
    let failures = (0..failed).map(|_| (true, None));
    for (id, (included, answers)) in (20..).zip(answered.chain(failures)) {
        mail(&mut conn, 1, id, NEWS);
        file(&mut conn, &snapshot, id, split, included);
        lane::wait(&conn, id, split);
        let state = if answers.is_some() {
            "answered"
        } else {
            "failed"
        };
        let [plain, soft, firm] = answers.map_or([None; 3], |all| all.map(Some));
        conn.execute(
            "UPDATE split_hint_tests SET choice=?2,state=?3,plain=?4,soft=?5,firm=?6,tries=1
             WHERE thread_id=?1",
            params![id, if included { 1 } else { -1 }, state, plain, soft, firm],
        )
        .unwrap();
    }
    assert_eq!(steps(&mut conn), 1);
    let left: i64 = conn
        .query_row("SELECT count(*) FROM split_hint_tests", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(left, 0, "the rows of a finished test go");
    let [model, decided, tested]: [bool; 3] = [
        "model='jev-1.14.0'",
        "decided_at=1700000000",
        "tested_at IS 1700000000",
    ]
    .map(|same| format!("SELECT {same} FROM split_hint_uses"))
    .map(|sql| conn.query_row(&sql, [], |row| row.get(0)).unwrap());
    assert!(
        model && decided && tested,
        "the model of the test, and the time of the result and of the test"
    );
    let (state, form, choices, numbers) = known(&conn, split).unwrap();
    assert_eq!(choices, i64::try_from(rows.len()).unwrap() + failed);
    (state, form, numbers)
}

#[test]
fn fewer_errors_put_the_hint_into_use() {
    let rows = [
        (true, [OUT, IN, IN]),
        (true, [OUT, IN, IN]),
        (true, [IN, IN, IN]),
        (false, [OUT, IN, IN]),
        (false, [OUT, OUT, OUT]),
    ];
    // Without a hint 2 of 5 are wrong, with each form 1. A tie of the forms takes the soft one.
    let expected = ("in_use".to_owned(), Some(1), [5, 2, 1, 1]);
    assert_eq!(judged(&rows, 0), expected);
}

#[test]
fn the_form_with_fewer_errors_comes_into_use() {
    let firm = [(true, [OUT, OUT, IN]); 5];
    let expected = ("in_use".to_owned(), Some(2), [5, 5, 5, 0]);
    assert_eq!(judged(&firm, 0), expected);
    let soft = [(true, [OUT, IN, OUT]); 5];
    let expected = ("in_use".to_owned(), Some(1), [5, 5, 0, 5]);
    assert_eq!(judged(&soft, 0), expected);
}

#[test]
fn the_same_number_of_errors_keeps_the_plain_question() {
    let rows = [
        (true, [OUT, IN, OUT]),
        (false, [OUT, IN, IN]),
        (true, [IN, IN, IN]),
        (true, [IN, IN, IN]),
        (true, [IN, IN, IN]),
    ];
    let expected = ("not_better".to_owned(), None, [5, 1, 1, 2]);
    assert_eq!(judged(&rows, 0), expected);
}

/// Rail leaves mail with an unsure answer in the Inbox. The limits are those of every answer.
#[test]
fn an_unsure_answer_counts_as_not_in_the_split() {
    let rows = [
        (true, [0.7, 0.71, IN]),
        (true, [0.5, IN, IN]),
        (true, [0.31, IN, IN]),
        (false, [0.7, 0.7, IN]),
        (false, [0.5, 0.5, IN]),
    ];
    let expected = ("in_use".to_owned(), Some(1), [5, 3, 0, 2]);
    assert_eq!(judged(&rows, 0), expected);
}

#[test]
fn failed_rows_do_not_count_and_four_pairs_are_too_few() {
    let rows = [(true, [OUT, IN, IN]); 5];
    let expected = ("in_use".to_owned(), Some(1), [5, 5, 0, 0]);
    assert_eq!(judged(&rows, 3), expected);
    let expected = ("few".to_owned(), None, [4, 4, 0, 0]);
    assert_eq!(judged(&rows[..4], 3), expected);
}

/// The answers of a test that still waits for one of them say nothing yet.
#[test]
fn a_test_with_a_waiting_row_is_not_judged() {
    let (mut conn, mut snapshot, split) = lane::running_test(&[20, 21, 22, 23, 24]);
    keep_only(&mut conn, &mut snapshot, split);
    let answered = "UPDATE split_hint_tests SET state='answered',plain=0.1,soft=0.9,firm=0.9";
    conn.execute(&format!("{answered} WHERE thread_id<24"), [])
        .unwrap();
    conn.execute("UPDATE split_hint_uses SET model=?1", [MODEL])
        .unwrap();
    assert_eq!(steps(&mut conn), 0);
    assert_eq!(known(&conn, split).unwrap().0, "testing");
    conn.execute(answered, []).unwrap();
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split).unwrap().0, "in_use");
}
