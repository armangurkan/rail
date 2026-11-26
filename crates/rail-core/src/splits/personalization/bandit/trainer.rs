//! Bounded local training on an available compute device or the CPU.

use std::time::{Duration, Instant};

use super::{
    BanditFeedback, BanditModel, DIMENSIONS, ENCODED_BYTES, HumanReward, MAGIC,
    MAX_EXAMPLES_PER_SCOPE, WORD_BUCKETS, arm_index,
};

mod gpu;

const WORD_MASKS: usize = WORD_BUCKETS / u32::BITS as usize;
const ROW_WORDS: usize = WORD_MASKS + 2;
const INPUT_BYTES: usize = (1 + MAX_EXAMPLES_PER_SCOPE * ROW_WORDS) * size_of::<u32>();
const COUNTERS: usize = 2 * DIMENSIONS * 2;
const OUTPUT_BYTES: usize = COUNTERS * size_of::<u32>();
const _: () = assert!(WORD_MASKS == 4 && WORD_BUCKETS == 128);
const DISCOVERY_COOLDOWN: Duration = Duration::from_secs(30);

/// Describes the execution used for this fit. A hardware report requires a
/// completed compute dispatch and successful readback of the optimizer state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrainingReport {
    pub backend: &'static str,
    pub device_name: Option<String>,
    pub fallback_reason: Option<&'static str>,
}

impl TrainingReport {
    fn cpu(reason: &'static str) -> Self {
        Self {
            backend: "cpu",
            device_name: None,
            fallback_reason: Some(reason),
        }
    }
}

/// Lazily select a local device and reuse the device, pipeline and bounded
/// buffers across fits. Own this in the blocking training worker.
#[derive(Default)]
pub struct BanditTrainer {
    candidates: Option<std::vec::IntoIter<wgpu::Adapter>>,
    active: Option<gpu::LocalGpu>,
    last_failure: Option<&'static str>,
    retry_after: Option<Instant>,
}

impl BanditTrainer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replay the same retained events as the CPU learner. GPU execution
    /// receives only numeric bucket masks and rewards. Mail, account identity
    /// and the choice of which observations are eligible stay on the host.
    #[must_use]
    pub fn fit(&mut self, events: &[BanditFeedback]) -> (BanditModel, TrainingReport) {
        let Some(batch) = PackedBatch::from_events(events) else {
            return (BanditModel::default(), TrainingReport::cpu("no_feedback"));
        };
        if self.retry_after.is_some_and(|time| Instant::now() >= time) {
            self.retry_after = None;
            self.candidates = None;
            self.last_failure = None;
        }
        // Native driver or backend failures must leave the original events
        // available for a complete CPU replay. Discard resources after unwinding.
        let hardware =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.fit_hardware(&batch)));
        let reason = match hardware {
            Ok(Ok(result)) => return result,
            Ok(Err(reason)) => reason,
            Err(_) => {
                self.active = None;
                self.candidates = Some(Vec::new().into_iter());
                self.last_failure = Some("device_error");
                "device_error"
            }
        };
        // Fallback jobs reuse the discovery result until this fixed deadline.
        // A later eligible job can recover after a driver reset or GPU hotplug.
        self.retry_after
            .get_or_insert_with(|| Instant::now() + DISCOVERY_COOLDOWN);
        let mut model = BanditModel::default();
        for event in events {
            model.update(event);
            if model.update_count() == MAX_EXAMPLES_PER_SCOPE {
                break;
            }
        }
        (model, TrainingReport::cpu(reason))
    }

    fn fit_hardware(
        &mut self,
        batch: &PackedBatch,
    ) -> Result<(BanditModel, TrainingReport), &'static str> {
        let candidates = self
            .candidates
            .get_or_insert_with(|| gpu::adapters().into_iter());
        loop {
            if self.active.is_none() {
                let adapter = candidates
                    .next()
                    .ok_or(self.last_failure.unwrap_or("no_hardware"))?;
                self.active = guarded(|| gpu::LocalGpu::open(adapter));
                if self.active.is_none() {
                    self.last_failure = Some("device_error");
                    continue;
                }
            }
            if let Some(device) = &self.active
                && let Some(model) = guarded(|| device.train(batch))
            {
                self.last_failure = None;
                return Ok((model, device.report()));
            }
            self.active = None;
            self.last_failure = Some("device_error");
        }
    }
}

// A failing native implementation can unwind while opening or using an
// adapter. Preserve other adapters from this discovery pass in that case.
fn guarded<T>(work: impl FnOnce() -> Option<T>) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .ok()
        .flatten()
}

struct PackedBatch {
    account: u64,
    count: u8,
    bytes: Vec<u8>,
}

impl PackedBatch {
    fn from_events(events: &[BanditFeedback]) -> Option<Self> {
        let account = events.iter().find_map(|event| event.features.account_tag)?;
        let mut bytes = Vec::with_capacity(INPUT_BYTES);
        bytes.extend_from_slice(&[0; 4]);
        let mut count = 0_u8;
        for event in events
            .iter()
            .filter(|event| event.features.account_tag == Some(account))
            .take(MAX_EXAMPLES_PER_SCOPE)
        {
            let mut masks = [0_u32; WORD_MASKS];
            for index in event.features.word_buckets() {
                masks[index / 32] |= 1 << (index % 32);
            }
            for mask in masks {
                bytes.extend_from_slice(&mask.to_le_bytes());
            }
            let category = event
                .features
                .category_bucket()
                .map_or(u32::MAX, |index| index as u32);
            let lane = (arm_index(event.shown) * 2
                + usize::from(event.reward == HumanReward::Reverse)) as u32;
            bytes.extend_from_slice(&category.to_le_bytes());
            bytes.extend_from_slice(&lane.to_le_bytes());
            count += 1;
        }
        bytes[..4].copy_from_slice(&u32::from(count).to_le_bytes());
        // A smaller replay overwrites the previous account's entire input.
        bytes.resize(INPUT_BYTES, 0);
        Some(Self {
            account,
            count,
            bytes,
        })
    }

    fn model_from_counters(&self, raw: &[u8]) -> Option<BanditModel> {
        if raw.len() != OUTPUT_BYTES {
            return None;
        }
        let mut bytes = Vec::with_capacity(ENCODED_BYTES);
        bytes.extend_from_slice(MAGIC);
        bytes.push(self.count);
        bytes.extend_from_slice(&self.account.to_be_bytes());
        let (words, _) = raw.as_chunks::<4>();
        for word in words {
            bytes.push(u8::try_from(u32::from_le_bytes(*word)).ok()?);
        }
        BanditModel::decode(&bytes)
    }
}
