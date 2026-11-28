use super::super::BanditTrainer;
use super::{required_limits, supports_training};
use crate::splits::personalization::{
    BanditFeedback, BanditModel, HumanReward, extract_with_evidence, tests::mail,
};
use crate::splits::{MailEvidence, RuleDecision};

fn events() -> [BanditFeedback; 2] {
    let input = mail(
        1,
        "incident@example.test",
        "Operational page",
        "The live database is unreachable. Customers cannot connect. Investigate immediately.",
    );
    let features = extract_with_evidence(&input, MailEvidence::ActiveIncident).unwrap();
    [
        BanditFeedback {
            features: features.clone(),
            shown: RuleDecision::Include,
            reward: HumanReward::Accept,
        },
        BanditFeedback {
            features,
            shown: RuleDecision::Include,
            reward: HumanReward::Reverse,
        },
    ]
}

fn adapter(kind: wgpu::DeviceType) -> wgpu::AdapterInfo {
    wgpu::AdapterInfo {
        name: "Unclassified adapter".into(),
        vendor: 0,
        device: 0,
        device_type: kind,
        device_pci_bus_id: String::new(),
        driver: String::new(),
        driver_info: String::new(),
        backend: wgpu::Backend::Vulkan,
        subgroup_min_size: 0,
        subgroup_max_size: 0,
        transient_saves_memory: None,
        limit_bucket: None,
    }
}

#[test]
fn native_compute_requires_capability_and_positive_hardware_identity() {
    use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
    let compute = wgpu::DownlevelFlags::COMPUTE_SHADERS;
    let limits = required_limits();
    for kind in [Cpu, Other, VirtualGpu] {
        assert!(!supports_training(&adapter(kind), compute, &limits));
    }
    for kind in [DiscreteGpu, IntegratedGpu] {
        let info = adapter(kind);
        assert!(supports_training(&info, compute, &limits));
        assert!(!supports_training(
            &info,
            wgpu::DownlevelFlags::empty(),
            &limits
        ));
        let mut insufficient = limits.clone();
        insufficient.max_storage_buffers_per_shader_stage = 1;
        assert!(!supports_training(&info, compute, &insufficient));
    }
    for kind in [Other, VirtualGpu] {
        let mut info = adapter(kind);
        info.vendor = 0x10de;
        info.device = 0x1eb8;
        assert!(supports_training(&info, compute, &limits));
        info.vendor = 0x1af4;
        info.name = "Virtio-GPU Venus (Intel Xeon CPU)".into();
        assert!(!supports_training(&info, compute, &limits));
        info.name = "Virtio-GPU Venus (AMD Radeon Graphics)".into();
        assert!(supports_training(&info, compute, &limits));
        info.backend = wgpu::Backend::Gl;
        assert!(!supports_training(&info, compute, &limits));
    }
}

#[test]
fn software_renderers_are_ineligible_even_with_gpu_identifiers() {
    use wgpu::DeviceType::{DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
    let compute = wgpu::DownlevelFlags::COMPUTE_SHADERS;
    let limits = required_limits();
    for kind in [Other, VirtualGpu, IntegratedGpu, DiscreteGpu] {
        let mut info = adapter(kind);
        info.vendor = 0x8086;
        info.device = 1;
        for renderer in [
            "llvmpipe (LLVM 20)",
            "SwiftShader Device (Subzero)",
            "Microsoft WARP",
            "Microsoft Basic Render Driver",
            "Mesa lavapipe",
        ] {
            info.driver_info = renderer.into();
            assert!(!supports_training(&info, compute, &limits), "{renderer}");
        }
        info.driver_info.clear();
        info.vendor = 0x1414;
        info.device = 0x008c;
        assert!(!supports_training(&info, compute, &limits));
    }
}

#[test]
fn no_adapter_uses_the_entire_cpu_reference_and_reports_the_reason() {
    let mut trainer = BanditTrainer {
        candidates: Some(Vec::new().into_iter()),
        ..Default::default()
    };
    let events = events();
    let mut cpu = BanditModel::default();
    for event in &events {
        cpu.update(event);
    }
    let (model, report) = trainer.fit(&events);
    assert_eq!(model.encode(), cpu.encode());
    assert_eq!(report.backend, "cpu");
    assert_eq!(report.fallback_reason, Some("no_hardware"));
    assert!(report.device_name.is_none());
    let deadline = trainer.retry_after.unwrap();
    assert_eq!(trainer.fit(&events).1, report);
    assert_eq!(trainer.retry_after, Some(deadline));
    // Advance the discovery deadline without a wall-clock delay.
    trainer.retry_after = Some(std::time::Instant::now());
    let (retried, next) = trainer.fit(&events);
    assert_eq!(retried.encode(), cpu.encode());
    if std::env::var_os("RAIL_TEST_REQUIRE_GPU").is_some() {
        assert_ne!(next.backend, "cpu", "{next:?}");
        assert!(trainer.retry_after.is_none());
    } else if next.backend == "cpu" {
        assert!(trainer.retry_after.is_some_and(|retry| retry > deadline));
    }
}

#[test]
fn loss_after_real_gpu_work_replays_the_current_batch_on_cpu() {
    let mut trainer = BanditTrainer::default();
    let events = events();
    let (_, first) = trainer.fit(&events[..1]);
    let Some(device) = &trainer.active else {
        assert!(
            std::env::var_os("RAIL_TEST_REQUIRE_GPU").is_none(),
            "{first:?}"
        );
        return;
    };
    assert_ne!(first.backend, "cpu");
    // Lose the actual opened device and leave no alternative physical adapters.
    device.device.destroy();
    trainer.candidates = Some(Vec::new().into_iter());
    let mut cpu = BanditModel::default();
    for event in &events {
        cpu.update(event);
    }
    for _ in 0..2 {
        let (model, report) = trainer.fit(&events);
        assert_eq!(model.encode(), cpu.encode());
        assert_eq!(report.backend, "cpu");
        assert_eq!(report.fallback_reason, Some("device_error"));
        assert!(report.device_name.is_none());
        eprintln!(
            "after real {} device loss: {:?}, {} CPU-equivalent state bytes",
            first.backend,
            report,
            model.encode().len()
        );
    }
    trainer.retry_after = Some(std::time::Instant::now());
    let (recovered, report) = trainer.fit(&events);
    assert_eq!(recovered.encode(), cpu.encode());
    if std::env::var_os("RAIL_TEST_REQUIRE_GPU").is_some() {
        assert_eq!(report.backend, first.backend, "{report:?}");
        assert!(trainer.retry_after.is_none());
    }
    eprintln!("device rediscovery after loss: {report:?}");
}
