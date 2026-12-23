//! Saved settings take effect in the background, so that their save can answer.

use std::sync::Arc;

use super::{ConfigRevision, DaemonContext, Ordering, SplitRuntime, lock};

impl SplitRuntime {
    /// Apply the configuration file in a task of its own. The store or the keychain can take
    /// long, and the settings are already in the file.
    pub(crate) fn apply_saved(ctx: &Arc<DaemonContext>) {
        let mut tasks = lock(&ctx.splits.applying);
        while let Some(ended) = tasks.try_join_next() {
            if let Err(error) = ended {
                tracing::warn!(%error, "applying saved settings stopped");
            }
        }
        // Checked under the lock that `shutdown` takes, so no task starts after it.
        if ctx.splits.stopping.load(Ordering::SeqCst) {
            return;
        }
        let ctx = ctx.clone();
        tasks.spawn(async move {
            // A committed file remains committed when applying it must be retried.
            if let Err(error) = ctx.splits.reconcile(&ctx).await {
                ctx.splits.report_reconcile_error(&error);
            }
        });
    }

    /// End the work of every answered save. The next start applies the file again.
    pub(super) async fn stop_applying(&self) {
        let mut tasks = std::mem::take(&mut *lock(&self.applying));
        tasks.shutdown().await;
    }

    /// True while the running actor serves exactly this configuration. A read needs no
    /// reconcile and no lock then: its store snapshot checks the revision again.
    pub(crate) async fn serves(&self, revision: &ConfigRevision) -> bool {
        !self.stopping.load(Ordering::SeqCst)
            && self.running.lock().await.as_ref().is_some_and(|active| {
                !active.writer.is_closed() && active.revision.as_ref() == Some(revision)
            })
    }
}
