//! A write of settings needs a closed gate: no request to Jev is open while it writes, whatever
//! another window does. Sorting goes on afterwards, also when the settings stayed the same.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use super::*;
use crate::splits::service::ServiceClock;

const LIMIT: Duration = Duration::from_secs(5);

/// A request that was withdrawn is asked again when its lease ends. This clock can jump there.
#[derive(Default)]
struct Jumping(AtomicI64);

impl Jumping {
    fn past_the_lease(&self) {
        self.0.fetch_add(60, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl ServiceClock for Jumping {
    fn now(&self) -> i64 {
        SystemClock.now() + self.0.load(Ordering::SeqCst)
    }

    fn jitter(&self, base: Duration) -> Duration {
        base
    }

    async fn sleep_until(&self, deadline: i64) {
        SystemClock
            .sleep_until(deadline - self.0.load(Ordering::SeqCst))
            .await;
    }
}

/// Leaves every request open and counts the open ones.
#[derive(Default)]
struct OpenRequests(AtomicUsize);

struct Open<'a>(&'a AtomicUsize);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl SplitEvaluator for OpenRequests {
    async fn evaluate(
        &self,
        _: &EvaluationRequest,
        _: &JevApiKey,
    ) -> Result<ValidatedBatch, JevError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let _open = Open(&self.0);
        std::future::pending().await
    }
}

impl OpenRequests {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    async fn until_one_opens(&self, when: &str) {
        tokio::time::timeout(LIMIT, async {
            while self.count() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("sorting asks Jev {when}"));
    }
}

#[tokio::test]
async fn no_request_is_open_while_settings_are_written_and_sorting_goes_on_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    let (_, provider) = fixture(&paths);
    let requests = Arc::new(OpenRequests::default());
    let clock = Arc::new(Jumping::default());
    let (ctx, _) = daemon_context(&paths);
    let verifier = ctx.split_verifier().unwrap();
    let ctx = Arc::new(
        ctx.with_provider_factory(mock_factory(&provider))
            .with_split_dependencies(requests.clone(), clock.clone(), verifier),
    );
    ctx.splits.reconcile(&ctx).await.unwrap();
    requests.until_one_opens("at the start").await;
    let gate = &ctx.splits.before_settings_lock;
    gate.armed.store(true, Ordering::SeqCst);
    let (saving, open) = (ctx.clone(), requests.clone());
    let save = tokio::spawn(async move { saving.write_locked(move |_| Ok(open.count())).await });
    tokio::time::timeout(LIMIT, gate.reached.notified())
        .await
        .expect("the save has closed the gate and does not have the settings yet");
    assert_eq!(requests.count(), 0);

    // The read of another window opens it again in that moment.
    clock.past_the_lease();
    ctx.splits.reconcile(&ctx).await.unwrap();
    requests.until_one_opens("again before the write").await;
    clock.past_the_lease();
    gate.armed.store(false, Ordering::SeqCst);
    gate.release.notify_one();

    let open = save.await.unwrap().unwrap();
    assert_eq!(open, 0, "no request is open while the settings are written");
    requests.until_one_opens("again after the write").await;
    ctx.splits.shutdown().await;
    ctx.sync.shutdown(Duration::from_secs(1)).await;
}
