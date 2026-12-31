//! The one owner of the private executor of a worktree value.
//!
//! [`Hosted`] holds a value together with the executor that runs its work. No
//! other type of this crate holds an executor. The rules of this owner are:
//!
//! - A drop never waits for a thread of the executor, so a host can drop the
//!   value inside its own asynchronous context.
//! - A synchronous call enters the executor for its own length only.
//! - A wait enters the executor inside each poll and leaves it before the poll
//!   returns. The executor of the host is therefore the current one between
//!   two polls, two waits of two values can share one `select!`, and the wait
//!   is `Send` when its value is.

use std::future;
use std::future::Future;
use std::io;
use std::ops::{Deref, DerefMut};
use std::pin::pin;
use tokio::runtime;

use tokio::runtime::{EnterGuard, Runtime};

/// The executor, which ends without a wait when it is dropped.
struct PrivateExecutor {
    /// `Some` until the drop, which must consume the runtime to end it.
    runtime: Option<Runtime>,
}

impl PrivateExecutor {
    fn start(blocking_threads: usize) -> io::Result<Self> {
        let runtime = runtime::Builder::new_multi_thread()
            .enable_all()
            .max_blocking_threads(blocking_threads)
            .build()?;
        Ok(Self {
            runtime: Some(runtime),
        })
    }

    fn enter(&self) -> EnterGuard<'_> {
        self.runtime
            .as_ref()
            .expect("only the drop takes the runtime")
            .enter()
    }
}

impl Drop for PrivateExecutor {
    /// Ends the executor and waits for none of its threads.
    ///
    /// The plain drop of a runtime waits for its threads, and Tokio refuses
    /// that wait with a panic inside an asynchronous context.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// A started executor that holds no value yet.
pub(crate) struct Executor(PrivateExecutor);

impl Executor {
    /// Starts the threads of one private executor that runs at most
    /// `blocking_threads` blocking jobs at the same time.
    pub(crate) fn start(blocking_threads: usize) -> io::Result<Self> {
        PrivateExecutor::start(blocking_threads).map(Self)
    }

    /// Runs `build` inside the executor and keeps its value there.
    ///
    /// A refused build ends the executor without a wait.
    pub(crate) fn host<T, E>(self, build: impl FnOnce() -> Result<T, E>) -> Result<Hosted<T>, E> {
        let built = {
            let _entered = self.0.enter();
            build()
        };
        built.map(|value| Hosted {
            value,
            executor: self.0,
        })
    }
}

/// One value and the private executor that runs its work.
///
/// The fields drop in their order: first the value, which stops its tasks, and
/// then the executor.
pub(crate) struct Hosted<T> {
    value: T,
    executor: PrivateExecutor,
}

impl<T> Hosted<T> {
    /// Reads the value. A read starts no work, so it enters nothing.
    pub(crate) fn get(&self) -> &T {
        &self.value
    }

    /// Enters the executor for one synchronous call on the value.
    pub(crate) fn enter(&mut self) -> Entered<'_, T> {
        Entered {
            _entered: self.executor.enter(),
            value: &mut self.value,
        }
    }

    /// Waits for one future of the value, and enters the executor in each poll.
    pub(crate) async fn wait<'a, F>(&'a mut self, start: impl FnOnce(&'a mut T) -> F) -> F::Output
    where
        F: Future,
    {
        within(&self.executor, start(&mut self.value)).await
    }

    /// Consumes the value in one future, and returns the output with the
    /// executor that still runs its tasks.
    pub(crate) async fn consume<F, U>(self, start: impl FnOnce(T) -> F) -> Hosted<U>
    where
        F: Future<Output = U>,
    {
        let Self { value, executor } = self;
        // A host can drop this future during the wait. The future of the value
        // then drops first and the executor after it, both without a wait.
        let value = within(&executor, start(value)).await;
        Hosted { value, executor }
    }

    /// Keeps the executor for the `Ok` value. An `Err` value needs no
    /// executor, so the executor ends without a wait.
    pub(crate) fn split<U, V>(self, split: impl FnOnce(T) -> Result<U, V>) -> Result<Hosted<U>, V> {
        let Self { value, executor } = self;
        split(value).map(|value| Hosted { value, executor })
    }

    /// Ends the executor without a wait and returns the value.
    pub(crate) fn finish(self) -> T {
        self.value
    }
}

/// Polls `future` inside `executor`, and holds no guard between two polls.
async fn within<F: Future>(executor: &PrivateExecutor, future: F) -> F::Output {
    let mut future = pin!(future);
    future::poll_fn(|context| {
        let _entered = executor.enter();
        future.as_mut().poll(context)
    })
    .await
}

/// Access to a hosted value for one synchronous call inside its executor.
pub(crate) struct Entered<'a, T> {
    // The guard restores the executor of the caller when the call ends.
    _entered: EnterGuard<'a>,
    value: &'a mut T,
}

impl<T> Deref for Entered<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value
    }
}

impl<T> DerefMut for Entered<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value
    }
}

#[cfg(test)]
#[path = "executor_tests.rs"]
mod tests;
