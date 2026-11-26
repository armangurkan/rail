use super::*;

#[test]
fn trainer_reports_work_only_for_nonempty_eligible_human_feedback() {
    let mut trainer = BanditTrainer::new();
    let (empty, report) = trainer.fit(&[]);
    assert_eq!(empty.update_count(), 0);
    assert_eq!(empty.encode(), BanditModel::default().encode());
    assert_eq!(report.backend, "cpu");
    assert_eq!(report.fallback_reason, Some("no_feedback"));
    assert!(report.device_name.is_none());
    let demonstration = feedback(
        features(8, SENDER, LESSON),
        RuleDecision::Include,
        HumanReward::Accept,
    );
    let (model, report) = trainer.fit(&[demonstration]);
    assert_eq!(model.update_count(), 0);
    assert_eq!(model.encode(), empty.encode());
    assert_eq!(report.fallback_reason, Some("no_feedback"));
}

#[test]
fn automatic_training_matches_every_cpu_counter_across_replays() {
    let real = feedback(
        observed(1, LESSON, MailEvidence::ActiveIncident),
        RuleDecision::Include,
        HumanReward::Accept,
    );
    let reverse = feedback(
        observed(2, DRILL, MailEvidence::Drill),
        RuleDecision::Include,
        HumanReward::Reverse,
    );
    let exclude = feedback(
        observed(3, OTHER_DRILL, MailEvidence::Drill),
        RuleDecision::Exclude,
        HumanReward::Accept,
    );
    let conflict = feedback(
        real.features.clone(),
        RuleDecision::Include,
        HumanReward::Reverse,
    );
    let excluded_reversal = feedback(
        real.features.clone(),
        RuleDecision::Exclude,
        HumanReward::Reverse,
    );
    let unknown = feedback(
        observed(
            4,
            (
                "Delivery arrival",
                "A box of ceramic bowls arrived at reception this morning.",
            ),
            MailEvidence::Unknown,
        ),
        RuleDecision::Include,
        HumanReward::Reverse,
    );
    let foreign = extract_with_evidence(
        &mail_for("other@example.test", 5, SENDER, LESSON.0, LESSON.1),
        MailEvidence::ActiveIncident,
    )
    .unwrap();
    let foreign = feedback(foreign, RuleDecision::Exclude, HumanReward::Accept);
    let legacy = feedback(
        features(9, SENDER, LESSON),
        RuleDecision::Include,
        HumanReward::Accept,
    );
    let mut trainer = BanditTrainer::new();
    let mixed = [
        legacy,
        real.clone(),
        reverse,
        exclude,
        conflict,
        excluded_reversal,
        unknown,
        foreign.clone(),
    ];
    let full: Vec<_> = mixed
        .iter()
        .cycle()
        .take(MAX_EXAMPLES_PER_SCOPE * 2)
        .cloned()
        .collect();
    let cap = vec![real.clone(); MAX_EXAMPLES_PER_SCOPE];
    for (events, accepted) in [
        (&full[..], MAX_EXAMPLES_PER_SCOPE),
        (&cap[..], MAX_EXAMPLES_PER_SCOPE),
        (&mixed[..], 6),
        (std::slice::from_ref(&foreign), 1),
        (std::slice::from_ref(&real), 1),
    ] {
        let (model, report) = trainer.fit(events);
        assert_eq!(model.encode(), trained(events).encode());
        assert_eq!(model.update_count(), accepted);
        if std::env::var_os("RAIL_TEST_REQUIRE_GPU").is_some() {
            assert!(
                matches!(report.backend, "metal" | "vulkan" | "dx12"),
                "{report:?}"
            );
            assert!(
                report
                    .device_name
                    .as_ref()
                    .is_some_and(|name| !name.is_empty())
            );
            assert_eq!(report.fallback_reason, None);
        }
        if std::env::var_os("RAIL_TEST_REQUIRE_NO_GPU").is_some() {
            assert_eq!(report.backend, "cpu", "{report:?}");
            assert_eq!(report.fallback_reason, Some("no_hardware"), "{report:?}");
            assert!(report.device_name.is_none());
        }
        eprintln!(
            "training backend={} device={:?} fallback={:?} supplied={} accepted={} model_bytes={}",
            report.backend,
            report.device_name,
            report.fallback_reason,
            events.len(),
            model.update_count(),
            model.encode().len()
        );
    }
}
