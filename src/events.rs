//! The caller owns signal handling and presentation. A missed event must never
//! abort a graded server request or interrupt a mirror update.
use anyhow::Result;
use serde_json::Value;
use std::fmt;
use tokio::sync::{mpsc, watch};

use crate::mirror::Report as MirrorReport;

#[derive(Debug)]
pub enum RunEvent {
    Submitted { run_id: String },
    RunProgress { run: Value },
    TraceStep(Value),
    StatusChanged { run_id: String, status: String },
    Stopping { run_id: String },
    MirrorProgress { phase: &'static str, bytes: u64 },
    MirrorDone(MirrorReport),
    MirrorFailed(String),
    Finished { run: Value, trace: Value },
    Warning(String),
}

#[derive(Debug)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("operation cancelled")
    }
}
impl std::error::Error for Cancelled {}

#[derive(Clone)]
pub struct RunContext {
    events: mpsc::UnboundedSender<RunEvent>,
    cancel: watch::Receiver<bool>,
}

impl RunContext {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<RunEvent>, watch::Sender<bool>) {
        let (events, rx) = mpsc::unbounded_channel();
        let (tx, cancel) = watch::channel(false);
        (Self { events, cancel }, rx, tx)
    }

    pub fn emit(&self, event: RunEvent) {
        let _ = self.events.send(event);
    }

    pub fn check(&self) -> Result<()> {
        if *self.cancel.borrow() {
            Err(Cancelled.into())
        } else {
            Ok(())
        }
    }

    async fn cancelled(&self) {
        let mut rx = self.cancel.clone();
        if rx.wait_for(|cancelled| *cancelled).await.is_err() {
            // A dropped UI isn't an explicit request to stop a remote run.
            std::future::pending::<()>().await;
        }
    }

    /// Race only work that can safely be dropped. Never abandon a submitted
    /// request before we have its ID, or a Git sync after files start changing.
    pub async fn cancellable<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(Cancelled.into()),
            result = work => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_works_before_and_during_a_wait() {
        let (ctx, _rx, cancel) = RunContext::channel();
        let pending = ctx.cancellable(std::future::pending::<Result<()>>());
        let (result, ()) = tokio::join!(pending, async {
            tokio::task::yield_now().await;
            cancel.send(true).unwrap();
        });
        assert!(result.unwrap_err().is::<Cancelled>());
        assert!(
            ctx.cancellable(async { Ok(()) })
                .await
                .unwrap_err()
                .is::<Cancelled>()
        );
    }

    #[tokio::test]
    async fn observer_disconnect_does_not_cancel_the_task() {
        let (ctx, rx, cancel) = RunContext::channel();
        drop((rx, cancel));
        ctx.emit(RunEvent::Warning("ignored".into()));
        assert_eq!(ctx.cancellable(async { Ok(7) }).await.unwrap(), 7);
    }
}
