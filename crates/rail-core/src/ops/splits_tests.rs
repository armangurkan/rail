use super::*;
use serde_json::{Value, json};

fn revision() -> Value {
    json!("a".repeat(64))
}

#[test]
fn split_schema_failures_keep_distinct_operation_details() {
    use crate::ops::{ErrorCode, OpError};
    use crate::store::{StoreError, splits::SplitStoreError};

    for (schema, storage, detail) in [
        (
            StoreError::SplitSchemaTooNew {
                found: 2,
                supported: 1,
            },
            SplitStoreError::SchemaTooNew,
            SplitErrorCode::SchemaTooNew,
        ),
        (
            StoreError::DamagedSplitSchema {
                reason: "missing schema marker",
            },
            SplitStoreError::DamagedSchema,
            SplitErrorCode::DamagedSchema,
        ),
        (
            StoreError::SplitSchemaInUse,
            SplitStoreError::SchemaInUse,
            SplitErrorCode::SchemaInUse,
        ),
    ] {
        for op in [OpError::from(schema), OpError::from(storage)] {
            assert_eq!(op.code, ErrorCode::Store);
            assert_eq!(json!(op.detail), json!({"untrusted": detail}));
        }
    }
}

fn thread() -> Value {
    json!({"account_id":1,"account_address":"reader@example.test","thread_id":2,"remote_thread_id":"remote-2","incarnation":"00000000-0000-4000-8000-000000000001"})
}

#[test]
fn split_question_versions_are_explicitly_negotiated() {
    let old = json!({"thread": thread()});
    let request: SplitRulesListRequest = serde_json::from_value(old.clone()).unwrap();
    assert!(!request.include_question_versions);
    assert_eq!(serde_json::to_value(request).unwrap(), old);
    let detailed = json!({"thread": thread(), "include_question_versions": true});
    let request: SplitRulesListRequest = serde_json::from_value(detailed.clone()).unwrap();
    assert!(request.include_question_versions);
    assert_eq!(serde_json::to_value(request).unwrap(), detailed);
}

fn definition() -> Value {
    json!({"id":"10000000-0000-4000-8000-000000000001","name":"Billing","question":"private-criterion-marker","filter":"from:private@example.test","enabled":true,"hide_empty":false,"remove_from_unsorted":true})
}

#[test]
fn split_put_wire_requires_explicit_create_and_config_cas() {
    let sample = json!({"create":true,"definition":definition(),"expected_revision":revision()});
    let request: SplitPutRequest = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(&request).unwrap(), sample);
    assert!(!format!("{request:?}").contains("private"));
    for field in ["create", "expected_revision"] {
        let mut invalid = sample.clone();
        invalid.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<SplitPutRequest>(invalid).is_err(),
            "missing {field}"
        );
    }
    let mut unknown = sample;
    unknown["upsert"] = json!(true);
    assert!(serde_json::from_value::<SplitPutRequest>(unknown).is_err());
}

#[test]
fn split_route_wire_keeps_rule_cas_independent_of_view_revision() {
    let sample = json!({"threads":[thread()],"source_split_id":null,"destination_split_id":"10000000-0000-4000-8000-000000000001","scope":"conversation","expected_rules_revision":9,"expected_revision":revision()});
    let request: SplitRouteRequest = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(&request).unwrap(), sample);
    let mut unknown = sample.clone();
    unknown["expected_view_revision"] = json!(999);
    assert!(serde_json::from_value::<SplitRouteRequest>(unknown).is_err());
    let mut missing = sample;
    missing
        .as_object_mut()
        .unwrap()
        .remove("expected_rules_revision");
    assert!(serde_json::from_value::<SplitRouteRequest>(missing).is_err());
}

#[test]
fn split_teach_wire_binds_one_decision_to_the_observed_rebuild() {
    let epoch = json!({"generation": 3, "rebuild_id": "c610c160-41eb-4b47-aa1a-0a75731638d4"});
    let sample = json!({
        "thread": thread(), "split_id": "10000000-0000-4000-8000-000000000001",
        "decision": "exclude", "expected_revision": revision(),
        "expected_rules_revision": 9, "expected_epoch": epoch,
    });
    let request: SplitTeachApplyRequest = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(request).unwrap(), sample);
    let mut broad = sample.clone();
    broad["scope"] = json!("sender");
    assert!(serde_json::from_value::<SplitTeachApplyRequest>(broad).is_err());
    for key in ["generation", "rebuild_id"] {
        let mut missing = sample.clone();
        missing["expected_epoch"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(serde_json::from_value::<SplitTeachApplyRequest>(missing).is_err());
    }
    let mut undo = sample;
    let fields = undo.as_object_mut().unwrap();
    fields.remove("decision");
    fields.insert(
        "undo_token".into(),
        json!("00000000-0000-4000-8000-000000000002"),
    );
    assert!(serde_json::from_value::<SplitTeachUndoRequest>(undo.clone()).is_ok());
    undo.as_object_mut().unwrap().remove("thread");
    assert!(serde_json::from_value::<SplitTeachUndoRequest>(undo).is_err());
}

#[test]
fn split_list_omitted_accounts_differ_from_an_empty_view() {
    let all: SplitListRequest = serde_json::from_value(json!({})).unwrap();
    let empty: SplitListRequest = serde_json::from_value(json!({"accounts":[]})).unwrap();
    assert_eq!(all.accounts, None);
    assert_eq!(empty.accounts, Some(vec![]));
}

/// An older Rail does not name this mail, and an older window refuses a field that it does not
/// know.
#[test]
fn split_list_names_waiting_mail_only_when_there_is_some() {
    let without = json!({
        "revision": revision(), "view_revision": 1, "rules_revision": 1, "feature_state": "ready",
        "definitions": [], "counts": {"unsorted": 0, "splits": {}},
        "service_status": {"pause_reason": null, "pending_count": 0, "error_count": 0,
            "requests_started_today": 0, "daily_request_limit": 0, "next_retry_at": null,
            "budget_reset_at": 0}
    });
    let mut list: SplitListResponse = serde_json::from_value(without.clone()).unwrap();
    assert_eq!(list.waiting, WaitingMail::default());
    assert_eq!(serde_json::to_value(&list).unwrap(), without);

    let waiting = json!({"total": 3, "first": [{"thread": thread(), "subject": "Invoice",
        "split_id": "00000000-0000-4000-8000-000000000001"}]});
    list.waiting = serde_json::from_value(waiting.clone()).unwrap();
    let mut with = without;
    with["waiting"] = waiting;
    assert_eq!(serde_json::to_value(&list).unwrap(), with);
}

/// The window of an older Rail can still be open. It refuses a field that it does not know.
#[test]
fn split_teach_names_hints_only_when_there_are_some() {
    let epoch = json!({"generation": 3, "rebuild_id": "c610c160-41eb-4b47-aa1a-0a75731638d4"});
    let rules = json!({"revision": revision(), "view_revision": 1, "rules_revision": 1,
        "routing_sender": null, "applicable_rules": [], "resolutions": {}});
    let without = json!({"thread": thread(), "epoch": epoch, "rules": rules});
    let mut answer: SplitTeachReadResponse = serde_json::from_value(without.clone()).unwrap();
    assert!(answer.hints.is_empty());
    assert_eq!(serde_json::to_value(&answer).unwrap(), without);

    let hints = json!({"10000000-0000-4000-8000-000000000001": {"included": true, "form": "firm",
        "arm": "hint", "with": "in", "without": "out", "in_use": true, "doubts_lesson": null}});
    answer.hints = serde_json::from_value(hints.clone()).unwrap();
    let mut with = without;
    with["hints"] = hints;
    assert_eq!(serde_json::to_value(&answer).unwrap(), with);
}

/// A request or an answer can stand in the log.
#[test]
fn split_list_debug_hides_the_subject_of_waiting_mail() {
    let waiting = json!({"total": 1, "first": [{"thread": thread(), "subject": "private-subject",
        "split_id": "00000000-0000-4000-8000-000000000001"}]});
    let waiting: WaitingMail = serde_json::from_value(waiting).unwrap();
    let shown = format!("{waiting:?}");
    assert!(!shown.contains("private-subject"), "{shown}");
    for kept in ["total: 1", "00000000-0000-4000-8000-000000000001"] {
        assert!(shown.contains(kept), "{shown}");
    }
}

#[test]
fn split_setup_secret_debug_and_mutation_unknown_fields_are_safe() {
    let sample = json!({"session_id":"00000000-0000-4000-8000-000000000001","backend":"file","api_key":"secret-test-marker"});
    let request: SplitSetupVerifyRequest = serde_json::from_value(sample.clone()).unwrap();
    assert!(!format!("{request:?}").contains("secret-test-marker"));
    assert!(
        !format!("{:?}", request.api_key).contains("secret-test-marker"),
        "the field itself must redact the credential"
    );
    assert_eq!(serde_json::to_value(request).unwrap(), sample);
    let mut unknown = sample;
    unknown["endpoint"] = json!("https://untrusted.invalid");
    assert!(serde_json::from_value::<SplitSetupVerifyRequest>(unknown).is_err());
    let repair: SplitSetupVerifyRequest = serde_json::from_value(
        json!({"session_id":"00000000-0000-4000-8000-000000000001","backend":"file"}),
    )
    .unwrap();
    assert_eq!(repair.api_key, None);
}

#[test]
fn split_setup_settings_exposes_selection_and_reuse_without_credentials() {
    let sample = json!({
        "enabled":false,
        "accounts":["reader@example.test"],
        "available_accounts":[{"account_id":1,"address":"reader@example.test"},{"account_id":2,"address":"other@example.test"}],
        "default_backend":"keyring",
        "credential_state":"ready",
        "daily_request_limit":100,
        "setup":{"setup_version":1,"credential_backend":"file","credential_ref":"00000000-0000-4000-8000-000000000001"}
    });
    let settings: SplitSetupSettings = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(&settings).unwrap(), sample);
    assert!(!format!("{settings:?}").contains("example.test"));
    let mut with_secret = sample;
    with_secret["api_key"] = json!("must-not-be-returned");
    assert!(serde_json::from_value::<SplitSetupSettings>(with_secret).is_err());
}

#[test]
fn split_setup_future_version_survives_structural_parsing() {
    let sample = json!({"setup_version":2,"credential_backend":"file","credential_ref":"00000000-0000-4000-8000-000000000001"});
    let setup: SplitSetupRecord = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(setup).unwrap(), sample);
}

#[test]
fn split_setup_commit_rejects_a_client_supplied_consent_version() {
    let mut sample = json!({
        "session_id":"00000000-0000-4000-8000-000000000001",
        "accounts":["reader@example.test"],
        "daily_request_limit":100,
        "enable":true,
        "expected_revision":revision(),
    });
    let request: SplitSetupCommitRequest = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(request).unwrap(), sample);
    sample["consent_version"] = json!(1);
    assert!(serde_json::from_value::<SplitSetupCommitRequest>(sample).is_err());
}

#[test]
fn split_put_requires_every_definition_field_while_toml_defaults_remain() {
    for field in [
        "name",
        "question",
        "filter",
        "enabled",
        "hide_empty",
        "remove_from_unsorted",
    ] {
        let mut short = definition();
        short.as_object_mut().unwrap().remove(field);
        let request = json!({"create":false,"definition":short,"expected_revision":revision()});
        assert!(
            serde_json::from_value::<SplitPutRequest>(request).is_err(),
            "RPC must require {field}"
        );
    }
    let minimal =
        json!({"id":"10000000-0000-4000-8000-000000000001","name":"Billing","question":"Billing?"});
    let configured: SplitDefinition = serde_json::from_value(minimal).unwrap();
    assert!(configured.enabled);
    assert!(!configured.remove_from_unsorted);
    for field in ["lower", "upper"] {
        let mut with_threshold = serde_json::to_value(&configured).unwrap();
        with_threshold[field] = json!(0.5);
        assert!(serde_json::from_value::<SplitDefinition>(with_threshold).is_err());
    }
}

#[test]
fn split_put_schema_requires_the_same_full_definition_as_deserialization() {
    let schema = serde_json::to_value(schemars::schema_for!(SplitPutRequest)).unwrap();
    let reference = schema["properties"]["definition"]["$ref"].as_str().unwrap();
    let target = schema
        .pointer(reference.strip_prefix('#').unwrap())
        .unwrap();
    let required = target["required"].as_array().unwrap();
    for field in [
        "id",
        "name",
        "question",
        "filter",
        "enabled",
        "hide_empty",
        "remove_from_unsorted",
    ] {
        assert!(
            required.contains(&json!(field)),
            "schema must require {field}"
        );
    }
    for key in ["lower", "upper"] {
        assert!(target["properties"].get(key).is_none());
        let mut explicit = definition();
        explicit[key] = json!(0.5);
        let request = json!({"create":true,"definition":explicit,"expected_revision":revision()});
        assert!(serde_json::from_value::<SplitPutRequest>(request).is_err());
    }
}

#[test]
fn split_preview_reuses_route_request_but_never_returns_undo() {
    let sample = json!({"threads":[thread()],"source_split_id":null,"destination_split_id":"10000000-0000-4000-8000-000000000001","scope":"sender","expected_rules_revision":9,"expected_revision":revision()});
    let request: SplitRoutePreviewRequest = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(request).unwrap(), sample);
    let response = json!({"revision":revision(),"view_revision":5,"rules_revision":9,"affected_conversations":2,"selected_outcomes":[]});
    let preview: SplitRoutePreviewResponse = serde_json::from_value(response.clone()).unwrap();
    assert_eq!(serde_json::to_value(preview).unwrap(), response);
    let mut invalid = response;
    invalid["undo_token"] = json!("00000000-0000-4000-8000-000000000001");
    assert!(serde_json::from_value::<SplitRoutePreviewResponse>(invalid).is_err());
}

#[test]
fn split_cleanup_warning_identifies_only_the_temporary_reference() {
    let sample = json!({"cancelled":true,"cleanup_warning":{"code":"credential_cleanup_failed","credential_ref":"00000000-0000-4000-8000-000000000001"}});
    let response: SplitSetupCancelResponse = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(response).unwrap(), sample);
}

#[test]
fn split_hint_wire_has_no_field_for_the_confirmation_of_the_person() {
    let yes = json!({"account": "owner@example.test", "allow": true});
    let request: SplitHintConsentRequest = serde_json::from_value(yes.clone()).unwrap();
    assert!(request.allow);
    for (field, value) in [("confirmed", json!(true)), ("consent_version", json!(1))] {
        let mut more = yes.clone();
        more[field] = value;
        let refused = serde_json::from_value::<SplitHintConsentRequest>(more);
        assert!(refused.is_err(), "{field}");
    }
    for field in ["account", "allow"] {
        let mut less = yes.clone();
        less.as_object_mut().unwrap().remove(field);
        let refused = serde_json::from_value::<SplitHintConsentRequest>(less);
        assert!(refused.is_err(), "without {field}");
    }
    let mut reset = json!({"account": "owner@example.test", "split_id": SplitId::new()});
    assert!(serde_json::from_value::<SplitHintResetRequest>(reset.clone()).is_ok());
    reset["force"] = json!(true);
    assert!(serde_json::from_value::<SplitHintResetRequest>(reset).is_err());
}

#[test]
fn split_learning_wire_tells_the_state_of_a_hint_by_its_name() {
    let test = json!({"pairs": 20, "wrong_with": 1, "wrong_without": 18});
    let answers = json!({"with": 14, "without": 5});
    let live = json!({"with_corrected": 1, "without_corrected": 2, "answers": answers});
    let status = json!({"backend": "cpu", "device_name": null, "fallback_reason": null,
        "signed_examples": 34});
    let training = json!({"finished_at": 5, "milliseconds": 8, "status": status});
    let states = [
        json!({"state": "off"}),
        json!({"state": "paused"}),
        json!({"state": "planned"}),
        json!({"state": "few"}),
        json!({"state": "testing", "answered": 3, "of": 20}),
        json!({"state": "in_use", "form": "firm", "since": 5, "test": test, "live": live}),
        json!({"state": "not_better", "test": test}),
        json!({"state": "taken_back", "since": 5, "test": test}),
        json!({"state": "model_changed", "test": test}),
    ];
    let rows: Vec<Value> = states
        .into_iter()
        .map(|hint| {
            json!({"split_id": SplitId::new(), "choices": 323, "examples": 104,
                "training": training, "hint": hint})
        })
        .collect();
    let sample = json!({"view_revision": 7, "teaches_similar": true, "accounts": [
        {"account": "owner@example.test", "hints_allowed": true, "splits": rows}]});
    let told: SplitLearningResponse = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(told).unwrap(), sample);
    assert!(serde_json::from_value::<SplitLearningRequest>(json!({})).is_ok());
    let with_an_account = json!({"account": "owner@example.test"});
    assert!(serde_json::from_value::<SplitLearningRequest>(with_an_account).is_err());
}

#[test]
fn split_choice_waits_for_nothing_while_the_switch_is_off() {
    use SplitTeachingState::{
        Amount, Disagrees, Filter, Forgotten, LongQuestion, NoText, Number, Off, Older, OwnMessage,
        Pending, SavedExample, SetAside, Teaches, TooLong, TooShort, Trains,
    };
    let with = |state, teach_similar, saved_example| {
        let teaching = SplitTeaching {
            state,
            followers: 3,
        };
        let shown = teaching.with_switch(teach_similar, saved_example);
        assert_eq!(shown.followers, 3);
        shown.state
    };
    for waits in [Pending, Older] {
        assert_eq!(with(waits, false, false), Off);
        assert_eq!(with(waits, false, true), waits, "a saved example");
        assert_eq!(with(waits, true, false), waits);
    }
    // The person can press the key again, but the choice then teaches nothing.
    assert_eq!(with(Forgotten, false, false), Off);
    assert_eq!(with(Forgotten, true, false), Forgotten);
    for known in [
        Teaches,
        Trains,
        Disagrees,
        SetAside,
        SavedExample,
        Off,
        Filter,
        NoText,
        TooLong,
        OwnMessage,
        TooShort,
        Number,
        Amount,
        LongQuestion,
    ] {
        assert_eq!(with(known, false, false), known);
    }
}

#[test]
fn split_learned_notice_names_the_range_and_the_effect() {
    let done = json!({"since":4,"through":9,"effect":{"state":"teaches","followers":12},"teaches_similar":true});
    let without = json!({"since":9,"through":9,"effect":null,"teaches_similar":false});
    for sample in [done, without] {
        let notice: SplitLearnedNotice = serde_json::from_value(sample.clone()).unwrap();
        assert_eq!(serde_json::to_value(notice).unwrap(), sample);
        let mut unknown = sample;
        unknown["subject"] = json!("a subject");
        assert!(serde_json::from_value::<SplitLearnedNotice>(unknown).is_err());
    }
}
