//! Suspending the split actor before something changes what it may do.

use tokio::task::JoinHandle;

use super::{OpError, Running, SplitRuntime, SplitService};

/// The actor at the moment of its suspension, and the reconcile that it still finishes.
type Suspended = (SplitService, Option<JoinHandle<()>>);

/// End a superseded reconcile, so that it holds no lock any more.
async fn end(rebuild: Option<JoinHandle<()>>) {
    if let Some(task) = rebuild {
        task.abort();
        let _ = task.await;
    }
}

impl SplitRuntime {
    /// Close the gate to Jev for a write of settings: no request is open after this, and none
    /// starts before a reconcile of the new file. The write does not wait for the store, where
    /// a job of the actor can stand behind a long write. A job that comes later is checked
    /// against the consent and the configuration in the store.
    pub(crate) async fn withdraw(&self) {
        let _teaching = self.teaching.lock().await;
        if let (_, Some((service, rebuild))) = self.suspend(true).await {
            service.withdraw().await;
            end(rebuild).await;
        }
    }

    /// `withdraw`, and wait until the actor has no store job left.
    pub(crate) async fn close_gate(&self) -> Result<(), OpError> {
        self.fence(true).await.map(|_| ())
    }

    pub(in crate::daemon) async fn fence(&self, invalidate_snapshot: bool) -> Result<u64, OpError> {
        // Already admitted corrections finish before the actor suspends. Ordinary
        // keypresses, publication and scan pages never wait on this lock.
        let _teaching = self.teaching.lock().await;
        let (epoch, suspended) = self.suspend(invalidate_snapshot).await;
        if let Some((service, rebuild)) = suspended {
            let result = service.close_gate().await;
            end(rebuild).await;
            result?;
        }
        Ok(epoch)
    }

    /// Take the actor away, after the end of each request that it has open.
    pub(super) async fn take_actor(&self) -> Option<Running> {
        let mut running = self.running.lock().await;
        if let Some(active) = running.as_ref() {
            #[cfg(test)]
            self.before_requests_end.pass().await;
            active.service.withdraw().await;
        }
        running.take()
    }

    /// End each open request with a hint of this account, and wait until none is left. Without an
    /// actor no request is open: see `take_actor`.
    pub(in crate::daemon) async fn recall_hints(&self, account: i64) {
        let running = self.running.lock().await;
        let service = running.as_ref().map(|active| active.service.clone());
        drop(running);
        if let Some(service) = service {
            service.recall_hints(account).await;
        }
    }

    async fn suspend(&self, invalidate_snapshot: bool) -> (u64, Option<Suspended>) {
        let epoch = self.next_epoch();
        let suspended = self.running.lock().await.as_mut().map(|active| {
            if invalidate_snapshot {
                active.revision = None;
            }
            active.ready = false;
            (active.service.clone(), active.rebuild.take())
        });
        (epoch, suspended)
    }
}
