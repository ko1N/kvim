//! The result queue of one runtime, with the count of results that wait.
//!
//! The sending half lives in the runtime and its tasks. The receiving half is
//! the only owner that ends the count of an accepted request, so a host that
//! asks whether anything is left to wait for never sees a result that is
//! neither running nor waiting.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::mpsc;

use super::RuntimeEvent;

/// Creates the two halves of one result queue.
pub(crate) fn channel<T>() -> (ResultSender<T>, EventReceiver<T>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let settled = Arc::new(AtomicU64::new(0));
    (
        ResultSender {
            sender,
            accepted: Arc::new(AtomicU64::new(0)),
            settled: Arc::clone(&settled),
        },
        EventReceiver { receiver, settled },
    )
}

/// The sending end of the result queue, with the count of requests that it has
/// not settled yet.
///
/// A request settles when its receiver took the result, or when its caller
/// abandoned a committing request that publishes nothing. The count lets a
/// host learn that no accepted request is left to wait for.
pub(crate) struct ResultSender<T> {
    sender: mpsc::UnboundedSender<RuntimeEvent<T>>,
    accepted: Arc<AtomicU64>,
    settled: Arc<AtomicU64>,
}

impl<T> Clone for ResultSender<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            accepted: Arc::clone(&self.accepted),
            settled: Arc::clone(&self.settled),
        }
    }
}

impl<T> ResultSender<T> {
    /// Counts one accepted request.
    pub(crate) fn accept(&self) {
        self.accepted.fetch_add(1, Ordering::AcqRel);
    }

    /// Sends one result. The receiver settles the request when it takes it.
    pub(crate) fn send(&self, event: RuntimeEvent<T>) {
        // The send fails only after the receiver is gone. Nothing reads a
        // result then, so the result is dropped with the queue.
        let _closed = self.sender.send(event);
    }

    /// Settles one request that publishes nothing.
    pub(crate) fn forget(&self) {
        self.settled.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn unsettled(&self) -> bool {
        self.settled.load(Ordering::Acquire) < self.accepted.load(Ordering::Acquire)
    }
}

/// Receives accepted results on the terminal event loop.
///
/// The receiver stays open while the runtime lives. It returns `None` after the
/// runtime is dropped and every accepted result is delivered.
pub struct EventReceiver<T> {
    pub(crate) receiver: mpsc::UnboundedReceiver<RuntimeEvent<T>>,
    settled: Arc<AtomicU64>,
}

impl<T> EventReceiver<T> {
    /// Waits for the next result.
    pub async fn recv(&mut self) -> Option<RuntimeEvent<T>> {
        let event = self.receiver.recv().await;
        if event.is_some() {
            self.settled.fetch_add(1, Ordering::AcqRel);
        }
        event
    }

    /// Takes one ready result without waiting.
    ///
    /// # Errors
    ///
    /// Returns the queue state when no result is ready.
    pub fn try_recv(&mut self) -> Result<RuntimeEvent<T>, mpsc::error::TryRecvError> {
        let event = self.receiver.try_recv()?;
        self.settled.fetch_add(1, Ordering::AcqRel);
        Ok(event)
    }
}
