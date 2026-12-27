use super::*;
use crate::splits::hints::{HintForm, habit, question_id, with_habit};

fn first() -> SplitId {
    "10000000-0000-4000-8000-000000000001".parse().unwrap()
}

/// The two questions of the fixture. The first one is also asked with a hint in each form.
fn hinted_request() -> EvaluationRequest {
    let mut request = fixture_request();
    let plain = request.questions[&first().question_id()].clone();
    request.hinted = HintForm::ALL
        .into_iter()
        .map(|form| (question_id(first(), form), with_habit(&plain, form, true)))
        .collect();
    request
}

fn questions(bytes: &[u8]) -> Vec<String> {
    let body: Value = serde_json::from_slice(bytes).unwrap();
    body["questions"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

/// Make the plain question of the other split longer, so that `more` bytes are used.
fn fill(request: &mut EvaluationRequest, more: usize) {
    let other = request.questions.values_mut().next_back().unwrap();
    other.instructions.task.push_str(&"x".repeat(more));
}

fn length(request: &EvaluationRequest) -> usize {
    full_request(request).unwrap().0.len()
}

fn only(form: HintForm) -> EvaluationRequest {
    let mut request = hinted_request();
    request
        .hinted
        .retain(|id, _| *id == question_id(first(), form));
    request
}

/// The hints of the fixture next to this number of plain questions.
fn plain_questions(count: usize) -> EvaluationRequest {
    let mut request = hinted_request();
    let plain = request.questions[&first().question_id()].clone();
    while request.questions.len() < count {
        request
            .questions
            .insert(SplitId::new().question_id(), plain.clone());
    }
    request
}

fn body(answers: &[(String, f64)]) -> Vec<u8> {
    let answers: Map<String, Value> = answers
        .iter()
        .map(|(id, noul)| (id.clone(), json!({"type": "noul", "noul": noul})))
        .collect();
    serde_json::to_vec(&json!({"model": "jev-1.14.0", "answers": answers})).unwrap()
}

/// The answers to the two plain questions of the fixture.
fn plain_answers() -> Vec<(String, f64)> {
    hinted_request()
        .questions
        .keys()
        .map(|id| (id.clone(), 0.1))
        .collect()
}

#[test]
fn a_request_without_a_hint_keeps_its_bytes() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/request.json")).unwrap();
    let (bytes, extras) = full_request(&fixture_request()).unwrap();
    assert_eq!(bytes, canonical_json(&fixture).unwrap());
    assert!(!extras.evidence && extras.hinted.is_empty());
}

#[test]
fn a_hint_adds_one_field_to_a_second_question() {
    let mut expected: Value = serde_json::from_str(include_str!("fixtures/request.json")).unwrap();
    for form in HintForm::ALL {
        let mut question = expected["questions"][first().question_id()].clone();
        question["instructions"]["user_habit"] = habit(form, true).into();
        expected["questions"][question_id(first(), form)] = question;
    }
    let (bytes, extras) = full_request(&hinted_request()).unwrap();
    assert_eq!(bytes, canonical_json(&expected).unwrap());
    assert_eq!(
        extras.hinted.into_iter().collect::<Vec<_>>(),
        [
            question_id(first(), HintForm::Firm),
            question_id(first(), HintForm::Soft)
        ]
    );
}

#[test]
fn a_hint_that_is_one_question_too_many_is_left_out() {
    let (bytes, extras) = full_request(&plain_questions(MAX_QUESTIONS - 1)).unwrap();
    assert_eq!(questions(&bytes).len(), MAX_QUESTIONS);
    assert_eq!(extras.hinted.len(), 1);
    let (bytes, extras) = full_request(&plain_questions(MAX_QUESTIONS)).unwrap();
    assert_eq!(questions(&bytes).len(), MAX_QUESTIONS);
    assert!(extras.hinted.is_empty());
}

#[test]
fn a_hint_that_does_not_fit_is_left_out_and_the_plain_questions_stay() {
    let (both, firm, soft) = (
        length(&hinted_request()),
        length(&only(HintForm::Firm)),
        length(&only(HintForm::Soft)),
    );
    assert!(soft < firm && firm < both);
    for (used, expected) in [
        (both, vec![HintForm::Firm, HintForm::Soft]),
        (both - 1, vec![HintForm::Firm]),
        (firm, vec![HintForm::Firm]),
        (firm - 1, vec![HintForm::Soft]),
        (soft, vec![HintForm::Soft]),
        (soft - 1, vec![]),
    ] {
        let mut request = hinted_request();
        fill(&mut request, MAX_REQUEST_BYTES - used);
        let (bytes, extras) = full_request(&request).unwrap();
        assert!(bytes.len() <= MAX_REQUEST_BYTES);
        let expected: Vec<_> = expected
            .into_iter()
            .map(|form| question_id(first(), form))
            .collect();
        assert_eq!(extras.hinted.into_iter().collect::<Vec<_>>(), expected);
        let sent = questions(&bytes);
        assert!(request.questions.keys().all(|id| sent.contains(id)));
        assert_eq!(sent.len(), request.questions.len() + expected.len());
    }
}

/// A test compares three answers, so it asks about a split only when both hints have room.
#[test]
fn a_request_knows_whether_every_hint_fits() {
    let both = length(&hinted_request());
    for (used, expected) in [(both, true), (both - 1, false)] {
        let mut request = hinted_request();
        fill(&mut request, MAX_REQUEST_BYTES - used);
        assert_eq!(every_hint_fits(&request), expected, "{used}");
    }
    assert!(every_hint_fits(&plain_questions(MAX_QUESTIONS - 2)));
    assert!(!every_hint_fits(&plain_questions(MAX_QUESTIONS - 1)));
    // The plain questions alone are too long.
    let mut request = hinted_request();
    fill(&mut request, MAX_REQUEST_BYTES);
    assert!(!every_hint_fits(&request));
}

#[test]
fn the_question_about_the_facts_goes_before_a_hint() {
    let mut request = plain_questions(MAX_QUESTIONS);
    let last = request.questions.keys().next_back().unwrap().clone();
    request.questions.remove(&last);
    request.collect_mail_evidence = true;
    let (bytes, extras) = full_request(&request).unwrap();
    assert!(extras.evidence && extras.hinted.is_empty());
    assert!(questions(&bytes).contains(&mail_evidence::QUESTION_ID.to_owned()));
    request.collect_mail_evidence = false;
    let (bytes, extras) = full_request(&request).unwrap();
    assert!(!extras.evidence);
    assert_eq!(extras.hinted.len(), 1);
    assert_eq!(questions(&bytes).len(), MAX_QUESTIONS);
}

#[test]
fn a_hint_without_its_plain_question_is_refused() {
    let plain = fixture_request().questions[&first().question_id()].clone();
    let stranger = question_id(SplitId::new(), HintForm::Soft);
    for id in [
        stranger,
        first().question_id(),
        format!("{}_other", first().question_id()),
        mail_evidence::QUESTION_ID.to_owned(),
    ] {
        let mut request = fixture_request();
        request.hinted = BTreeMap::from([(id, with_habit(&plain, HintForm::Soft, true))]);
        assert_eq!(
            full_request(&request).unwrap_err().kind,
            JevErrorKind::InvalidRequest
        );
    }
}

#[test]
fn an_answer_with_a_hint_goes_into_its_own_map() {
    let mut answers = plain_answers();
    answers.push((question_id(first(), HintForm::Soft), 0.7));
    answers.push((question_id(first(), HintForm::Firm), 0.9));
    let batch = validate_response(&body(&answers), &hinted_request()).unwrap();
    assert_eq!(batch.answers.len(), 2);
    assert!(batch.answers.values().all(|plain| *plain == 0.1));
    assert_eq!(
        batch.hinted,
        BTreeMap::from([(
            first(),
            BTreeMap::from([(HintForm::Soft, 0.7), (HintForm::Firm, 0.9)])
        )])
    );
}

#[test]
fn the_answer_names_its_model() {
    let named = |name: Value| {
        let mut response: Value = serde_json::from_slice(&body(&plain_answers())).unwrap();
        response["model"] = name;
        validate_response(&serde_json::to_vec(&response).unwrap(), &fixture_request())
    };
    assert_eq!(named(json!("jev-1.14.0")).unwrap().model, "jev-1.14.0");
    assert_eq!(named(json!("ä".repeat(65))).unwrap().model, "ä".repeat(64));
    for nothing in [json!(""), json!("  "), Value::Null] {
        assert_eq!(
            named(nothing).unwrap_err().kind,
            JevErrorKind::InvalidResponse
        );
    }
}

#[test]
fn a_missing_answer_to_a_hint_is_no_error() {
    let (bytes, _) = full_request(&hinted_request()).unwrap();
    assert_eq!(questions(&bytes).len(), 4);
    let batch = validate_response(&body(&plain_answers()), &hinted_request()).unwrap();
    assert_eq!(batch.answers.len(), 2);
    assert!(batch.hinted.is_empty());
}

#[test]
fn an_answer_to_a_hint_that_was_not_asked_is_refused() {
    let stranger = question_id(SplitId::new(), HintForm::Soft);
    for (request, extra) in [
        (fixture_request(), question_id(first(), HintForm::Soft)),
        (only(HintForm::Firm), question_id(first(), HintForm::Soft)),
        (hinted_request(), stranger),
    ] {
        let mut answers = plain_answers();
        answers.push((extra, 0.7));
        assert_eq!(
            validate_response(&body(&answers), &request)
                .unwrap_err()
                .kind,
            JevErrorKind::InvalidResponse
        );
    }
    // The transport left the hint out, because the request already held 20 questions.
    let full = plain_questions(MAX_QUESTIONS);
    let mut answers: Vec<_> = full.questions.keys().map(|id| (id.clone(), 0.1)).collect();
    assert!(validate_response(&body(&answers), &full).is_ok());
    answers.push((question_id(first(), HintForm::Soft), 0.7));
    assert!(validate_response(&body(&answers), &full).is_err());
}

/// A hint only helps the plain question. So a broken answer to it takes no plain answer away.
#[test]
fn a_broken_answer_to_a_hint_counts_as_missing() {
    let answered = |noul: f64| {
        let mut answers = plain_answers();
        answers.push((question_id(first(), HintForm::Soft), noul));
        validate_response(&body(&answers), &hinted_request()).unwrap()
    };
    let whole = answered(0.9);
    assert_eq!(whole.hinted[&first()], [(HintForm::Soft, 0.9)].into());
    let broken = answered(1.5);
    assert!(broken.hinted.is_empty());
    assert_eq!(broken.answers, whole.answers);
}

#[test]
fn a_missing_plain_answer_stays_an_error_when_the_hint_was_answered() {
    let mut answers = plain_answers();
    answers.remove(0);
    answers.push((question_id(first(), HintForm::Soft), 0.7));
    assert_eq!(
        validate_response(&body(&answers), &hinted_request())
            .unwrap_err()
            .kind,
        JevErrorKind::InvalidResponse
    );
}
