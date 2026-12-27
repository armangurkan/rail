//! The gate to Jev. A write of settings closes it and needs the proof that no request is open.
//! The actor gives that proof at once, also while a store job of its own waits.
//!
//! A stop of hints closes no gate. It calls back only the requests that hold a hint.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::{FutureExt, StreamExt};
use tokio::sync::watch;

#[cfg(test)]
use super::Command;
use super::{Actor, ClaimedEvaluation, OpError, SplitService, SplitWrite, SplitWriteOutcome};

/// Counts how often the gate has closed. No request of an older epoch starts, and the actor
/// hears each change wherever it waits.
pub(super) struct Epoch(watch::Sender<u64>);

impl Epoch {
    pub fn new() -> Self {
        Self(watch::Sender::new(0))
    }

    pub fn current(&self) -> u64 {
        *self.0.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.subscribe()
    }

    pub fn advance(&self) -> u64 {
        let mut next = 0;
        self.0.send_modify(|current| {
            *current += 1;
            next = *current;
        });
        next
    }

    /// Advance only while `epoch` is still the current one.
    pub fn retire(&self, epoch: u64) -> bool {
        self.0.send_if_modified(|current| {
            let own = *current == epoch;
            *current += u64::from(own);
            own
        })
    }
}

/// The requests with a hint that are open, for each account. A stop calls them back.
#[derive(Default)]
pub(super) struct Recall(Mutex<HashMap<i64, Arc<watch::Sender<()>>>>);

impl Recall {
    fn of(&self, account: i64) -> Arc<watch::Sender<()>> {
        let mut accounts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        accounts.entry(account).or_default().clone()
    }

    /// From now on this request hears a stop for its account. One without a hint hears none.
    pub fn listen(&self, claim: &ClaimedEvaluation) -> Option<watch::Receiver<()>> {
        let has_hint = !claim.request.hinted.is_empty();
        has_hint.then(|| self.of(claim.lease.thread.account_id).subscribe())
    }

    /// Call the open requests of this account back, and wait until none is left.
    async fn call(&self, account: i64) {
        let requests = self.of(account);
        requests.send_replace(());
        requests.closed().await;
    }
}

/// Wait for the answer of Jev, or for a stop. After a stop the request is dropped, and one that
/// has not begun does not begin.
pub(super) async fn answer_or_stop<T>(
    answer: impl Future<Output = T>,
    stop: Option<watch::Receiver<()>>,
) -> Option<T> {
    let Some(mut stop) = stop else {
        return Some(answer.await);
    };
    tokio::select! {
        biased;
        _ = stop.changed() => None,
        answer = answer => Some(answer),
    }
}

impl SplitService {
    /// Fence admission and wait until no request to Jev is open. A store job that the actor has
    /// queued goes on, and `close_gate` also waits for that.
    pub(crate) async fn withdraw(&self) {
        let epoch = self.epoch.advance();
        let mut withdrawn = self.withdrawn.clone();
        // An actor that has ended has dropped its requests, so its closed channel is a proof too.
        let _ = withdrawn.wait_for(|proven| *proven >= epoch).await;
    }

    /// End each open request with a hint of this account, and wait until none is left. The store
    /// must hold the stop before this: a request that is not open yet asks the store.
    pub(crate) async fn recall_hints(&self, account: i64) {
        self.recall.call(account).await;
    }
}

impl Actor {
    /// Queue one store job and wait for its result.
    pub(super) async fn write(
        &mut self,
        command: SplitWrite,
    ) -> Result<SplitWriteOutcome, OpError> {
        let writer = self.writer.clone();
        let mut job = std::pin::pin!(writer.split_at(command, self.clock.now()));
        loop {
            // The job is polled first and so takes its place in the queue. Whoever closes the
            // gate can then queue a withdrawal of the consent behind it, and never before it.
            tokio::select! {
                biased;
                result = &mut job => return result,
                _ = self.closing.changed() => self.withdraw(),
            }
        }
    }

    /// The test latches. The actor waits there as it waits for a store job.
    #[cfg(test)]
    pub(super) async fn hold_before(&mut self, command: &Command) {
        let latch = match command {
            Command::Wake(_) => self.pass.clone(),
            Command::Reconcile(_) => self.index.clone(),
            _ => return,
        };
        let mut held = std::pin::pin!(latch.wait());
        loop {
            tokio::select! {
                biased;
                () = &mut held => return,
                _ = self.closing.changed() => self.withdraw(),
            }
        }
    }

    /// Nobody closed the gate since the actor got its permission to ask Jev.
    pub(super) fn is_gate_open(&self) -> bool {
        self.permit_epoch == Some(self.epoch.current())
    }

    /// Drop every open request and say so. An answer that is ready stays for `drain_ready`: it
    /// can be a refused key, and the store refuses what no longer applies.
    pub(super) fn withdraw(&mut self) {
        let epoch = *self.closing.borrow_and_update();
        while let Some(Some(result)) = self.attempts.next().now_or_never() {
            self.ready.push(result);
        }
        self.attempts.clear();
        self.active.clear();
        self.withdrawn.send_replace(epoch);
    }
}
