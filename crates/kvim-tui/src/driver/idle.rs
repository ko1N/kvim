//! The idle query of the editor driver.

use super::EditorDriver;

impl EditorDriver {
    /// Reports whether a dispatched request has not delivered its result yet.
    ///
    /// The answer is true while a request of the normal lane or the recovery
    /// lane runs, while a published result waits for [`EditorDriver::recv`],
    /// and while a queued request waits for a free worker. The answer is false
    /// when the host can stop waiting after its last [`EditorDriver::dispatch`].
    /// Language server answers and watcher bursts are events of their own and
    /// are not counted.
    #[must_use]
    pub fn has_outstanding_work(&self) -> bool {
        self.awaiting_worker
            || self.spawner.has_untaken_results()
            || self.recovery_spawner.has_untaken_results()
    }
}
