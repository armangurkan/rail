//! Tells the open windows what happens in the split worker and in the store.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::broadcast::{Receiver, error::RecvError};
use tokio::task::JoinHandle;

use super::{Caller, SplitRuntime, lock};
use crate::ops::op;
use crate::ops::splits::SplitLearnedNotice;
use crate::splits::service::SplitService;
use crate::sync::writer::WriterHandle;

/// `None` when the worker has ended. After a gap the windows still get each later report.
async fn next_report(reports: &mut Receiver<SplitLearnedNotice>) -> Option<SplitLearnedNotice> {
    loop {
        match reports.recv().await {
            Ok(notice) => return Some(notice),
            Err(RecvError::Lagged(missed)) => {
                tracing::warn!(
                    missed,
                    "the windows did not get some reports about split choices"
                );
            }
            Err(RecvError::Closed) => return None,
        }
    }
}

impl SplitRuntime {
    /// Runs until the worker or the runtime ends.
    pub(super) fn observe(
        self: &Arc<Self>,
        writer: &WriterHandle,
        service: SplitService,
        db: PathBuf,
    ) -> JoinHandle<()> {
        let mut commits = writer.subscribe_changes();
        let mut status = service.subscribe_status();
        let mut training = service.subscribe_training();
        let mut learned = service.subscribe_learned();
        *lock(&self.training) = Some(training.clone());
        self.publish_training();
        let runtime = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    result = training.changed() => {
                        if result.is_err() { break; }
                        let Some(runtime) = runtime.upgrade() else { break };
                        runtime.publish_training();
                        continue;
                    }
                    notice = next_report(&mut learned) => {
                        let Some(notice) = notice else { break };
                        let Some(runtime) = runtime.upgrade() else { break };
                        runtime.publish_learned(&notice);
                        continue;
                    }
                    result = commits.changed() => {
                        if result.is_err() { break; }
                        service.notify();
                    }
                    result = status.changed() => if result.is_err() { break; },
                }
                let Some(runtime) = runtime.upgrade() else {
                    break;
                };
                runtime.publish(db.clone()).await;
            }
        })
    }

    /// A window that opens later reads the state of a choice itself, so it gets no old report.
    fn publish_learned(&self, notice: &SplitLearnedNotice) {
        let mut clients = lock(&self.subscribers);
        clients.retain(Caller::is_open);
        for client in clients.iter() {
            client.notify(op::names::SPLIT_LEARNED, notice);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::splits::RulesRevision;
    use tokio::sync::broadcast;

    /// The end of the observer would also end the status of the splits in each window.
    #[tokio::test]
    async fn the_observer_goes_on_after_a_gap() {
        let report = |number| SplitLearnedNotice {
            since: RulesRevision(number - 1),
            through: RulesRevision(number),
            effect: None,
            teaches_similar: true,
        };
        let (worker, mut reports) = broadcast::channel(2);
        for number in 1..=3 {
            worker.send(report(number)).unwrap();
        }
        assert_eq!(next_report(&mut reports).await, Some(report(2)));
        assert_eq!(next_report(&mut reports).await, Some(report(3)));
        drop(worker);
        assert_eq!(next_report(&mut reports).await, None);
    }
}
