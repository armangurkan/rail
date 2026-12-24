//! Saved settings take effect in the background, so that their save can answer.

use std::sync::Arc;

use super::{
    ConfigRevision, DaemonContext, OpError, Ordering, SplitRuntime, lock, read_config, superseded,
};
use crate::sync::CONFIG_CHECK;

impl SplitRuntime {
    /// Apply the configuration file, one version at a time. A caller that waited here finds the
    /// settings applied and reads no key: a keychain can ask the user at each read.
    pub(crate) async fn reconcile(self: &Arc<Self>, ctx: &DaemonContext) -> Result<(), OpError> {
        let _one_at_a_time = self.reconciling.lock().await;
        if let Some(prepared) = self.prepare(ctx).await? {
            let _edit = self.editing.lock().await;
            self.begin(ctx, prepared).await?;
        }
        self.forget_answers();
        Ok(())
    }

    /// Give up work for settings that newer ones have replaced. The newer ones wait for its
    /// end, and a question of the keychain can stay open for minutes.
    pub(super) async fn unless_superseded<T>(
        &self,
        ctx: &DaemonContext,
        (epoch, revision): (u64, &ConfigRevision),
        work: impl Future<Output = T>,
    ) -> Result<T, OpError> {
        tokio::select! {
            biased;
            () = self.epoch_changed(epoch) => Err(superseded()),
            () = edited(ctx, revision) => Err(superseded()),
            done = work => Ok(done),
        }
    }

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

/// Wait until the configuration file holds other settings than these. Nobody tells the daemon
/// of an edit by hand, so it looks.
async fn edited(ctx: &DaemonContext, revision: &ConfigRevision) {
    loop {
        tokio::time::sleep(CONFIG_CHECK).await;
        if !read_config(ctx)
            .await
            .is_ok_and(|(_, now)| now == *revision)
        {
            return;
        }
    }
}
