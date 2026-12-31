//! Job control: the stop and continue signals of the process.
//!
//! The editor holds raw mode, so the terminal sends `Ctrl-Z` as a key and not
//! as `SIGTSTP`. The event loop asks for the stop itself with
//! [`request_stop`]. That request and a `SIGTSTP` of another process arrive
//! through one [`JobControlSource`], so one path restores the terminal, stops
//! the process, and sets the terminal up again. See `docs/responsiveness.md`.

use std::future;
use std::io;

use tokio::sync::mpsc;

/// The number of job-control signals that one source holds.
///
/// The listener waits while the queue is full, so one slot is enough.
///
/// Anchor: not a limit. The sender waits, so one slot loses no signal (D-022).
const JOB_QUEUE_CAPACITY: usize = 1;

/// One job-control signal of the process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum JobSignal {
    /// The user or another process asked this process to stop (`SIGTSTP`).
    Stop,
    /// The process runs again after a stop (`SIGCONT`).
    Continue,
}

/// The source of the job-control signals of the process.
///
/// The source reads from a queue, so a test drives the stop path without a
/// real signal. [`JobControlSource::from_process`] supplies the process
/// signals.
///
/// ```
/// use kvim_terminal::{JobControlSource, JobSignal};
///
/// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
/// let (requests, mut jobs) = JobControlSource::channel();
/// requests
///     .send(JobSignal::Stop)
///     .await
///     .expect("the source holds its receiver");
///
/// assert_eq!(jobs.recv().await, JobSignal::Stop);
/// # });
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct JobControlSource {
    requests: mpsc::Receiver<JobSignal>,
}

impl JobControlSource {
    /// Listens for `SIGTSTP` and `SIGCONT` of this process.
    ///
    /// The registration replaces the default action of `SIGTSTP`, so the
    /// signal no longer stops the process by itself. The reader of the source
    /// restores the terminal and then calls [`stop_process`].
    ///
    /// The call spawns the listener task, so it must run inside a Tokio
    /// runtime context.
    ///
    /// ```no_run
    /// use kvim_terminal::JobControlSource;
    ///
    /// # async fn wait() {
    /// let mut jobs = JobControlSource::from_process();
    /// let signal = jobs.recv().await;
    /// # let _ = signal;
    /// # }
    /// ```
    #[must_use]
    pub fn from_process() -> Self {
        let (requests, source) = Self::channel();
        spawn_listener(requests);
        source
    }

    /// Creates a source that the caller drives, and the sender of its signals.
    #[must_use]
    pub fn channel() -> (mpsc::Sender<JobSignal>, Self) {
        let (sender, requests) = mpsc::channel(JOB_QUEUE_CAPACITY);
        (sender, Self { requests })
    }

    /// Waits for the next job-control signal.
    ///
    /// The future never completes after the listener ends, so the event loop
    /// waits for its other sources. The operation is cancel safe.
    pub async fn recv(&mut self) -> JobSignal {
        match self.requests.recv().await {
            Some(signal) => signal,
            None => future::pending().await,
        }
    }
}

/// Reports whether a stop of this process can end.
///
/// A stopped process runs again only when another process continues it. A
/// process that leads its session has no shell above it in that session: a
/// terminal emulator or a multiplexer started it directly. Its process group
/// is orphaned, and POSIX discards the default stop of `SIGTSTP` for such a
/// group. kvim keeps running there, because nothing could continue it.
///
/// ```
/// let _ = kvim_terminal::stop_can_end();
/// ```
#[must_use]
pub fn stop_can_end() -> bool {
    platform::stop_can_end()
}

/// Sends `SIGTSTP` to the process group of this process.
///
/// This is what the terminal does for `Ctrl-Z` outside raw mode, and what
/// Neovim does for the key. Each other member of the group, for example a
/// `git commit` that waits for the editor, takes its own action. This process
/// reads the signal through its [`JobControlSource`].
///
/// ```no_run
/// kvim_terminal::request_stop()?;
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// Returns the failure of the system call.
pub fn request_stop() -> io::Result<()> {
    platform::request_stop()
}

/// Stops this process until another process continues it.
///
/// The call returns after `SIGCONT`. The caller restores the terminal before
/// the call and sets it up again after it, see
/// [`TerminalSession::stop_with`](crate::TerminalSession::stop_with).
///
/// ```no_run
/// kvim_terminal::stop_process()?;
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// Returns the failure of the system call.
pub fn stop_process() -> io::Result<()> {
    platform::stop_process()
}

#[cfg(unix)]
mod platform {
    use std::io;

    use rustix::process::{self, Signal};
    use tokio::signal::unix::{SignalKind, signal};
    use tokio::sync::mpsc;

    use super::JobSignal;

    pub(super) fn stop_can_end() -> bool {
        process::getsid(None).is_ok_and(|session| session != process::getpid())
    }

    pub(super) fn request_stop() -> io::Result<()> {
        Ok(process::kill_current_process_group(Signal::TSTP)?)
    }

    pub(super) fn stop_process() -> io::Result<()> {
        // `SIGTSTP` has a handler in this process, so only `SIGSTOP` stops it.
        Ok(process::kill_process(process::getpid(), Signal::STOP)?)
    }

    /// Reports each job-control signal of the process to `requests`.
    ///
    /// A registration that fails leaves the default action of both signals in
    /// place, which is the behavior of an editor without this source.
    pub(super) fn spawn_listener(requests: mpsc::Sender<JobSignal>) {
        tokio::spawn(async move {
            let (Ok(mut stop), Ok(mut resume)) = (
                signal(SignalKind::from_raw(Signal::TSTP.as_raw())),
                signal(SignalKind::from_raw(Signal::CONT.as_raw())),
            ) else {
                return;
            };
            loop {
                let received = tokio::select! {
                    _ = stop.recv() => JobSignal::Stop,
                    _ = resume.recv() => JobSignal::Continue,
                };
                if requests.send(received).await.is_err() {
                    return;
                }
            }
        });
    }
}

/// Only Unix defines job control, and macOS and Linux are the platforms that
/// kvim supports.
#[cfg(not(unix))]
mod platform {
    use std::io;

    use tokio::sync::mpsc;

    use super::JobSignal;

    pub(super) fn stop_can_end() -> bool {
        false
    }

    pub(super) fn request_stop() -> io::Result<()> {
        Ok(())
    }

    pub(super) fn stop_process() -> io::Result<()> {
        Ok(())
    }

    pub(super) fn spawn_listener(_requests: mpsc::Sender<JobSignal>) {}
}

use platform::spawn_listener;

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;

    use super::*;

    #[tokio::test]
    async fn a_source_without_a_listener_never_reports_a_signal() {
        let (requests, mut jobs) = JobControlSource::channel();
        drop(requests);

        assert!(
            jobs.recv().now_or_never().is_none(),
            "a ready arm without a signal would spin the event loop"
        );
    }
}
