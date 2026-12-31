//! Tests of the private executor owner, in a host with one thread and in a
//! host with several threads (EMB-3, EMB-4).

use std::future::{Future, pending};
use std::pin::Pin;
use std::task::Poll;

use tokio::runtime::Handle;

use super::*;

/// Runs one test body in a host with one thread and in one with several.
macro_rules! in_both_hosts {
    ($one:ident, $several:ident, $body:ident) => {
        #[tokio::test]
        async fn $one() {
            $body().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $several() {
            $body().await;
        }
    };
}

/// Polls one future once, and returns its value when it is ready.
async fn poll_once<F: Future + Unpin>(mut future: F) -> Option<F::Output> {
    std::future::poll_fn(|context| {
        Poll::Ready(match Pin::new(&mut future).poll(context) {
            Poll::Ready(value) => Some(value),
            Poll::Pending => None,
        })
    })
    .await
}

fn hosted<T>(value: T) -> Hosted<T> {
    Executor::start(1)
        .unwrap()
        .host(|| Ok::<_, ()>(value))
        .unwrap()
}

async fn each_drop_inside_a_host_waits_for_no_thread() {
    // A refused build.
    assert!(
        Executor::start(1)
            .unwrap()
            .host(|| Err::<(), _>(7))
            .is_err()
    );
    // A value that no wait consumed.
    drop(hosted(1));
    // A wait that its host gives up, as `select!` and `timeout` do.
    let mut value = hosted(2);
    {
        let mut wait = Box::pin(value.wait(|_| pending::<()>()));
        assert!(poll_once(wait.as_mut()).await.is_none());
    }
    {
        let mut consumed = Box::pin(value.consume(|_| pending::<()>()));
        assert!(poll_once(consumed.as_mut()).await.is_none());
    }
    // The two ends of a consumed value.
    let kept = hosted(3).split(Ok::<_, ()>).unwrap();
    assert_eq!(kept.finish(), 3);
    assert_eq!(hosted(4).split(Err::<(), _>).err(), Some(4));
}

in_both_hosts!(
    each_drop_inside_a_host_with_one_thread_waits_for_no_thread,
    each_drop_inside_a_host_with_several_threads_waits_for_no_thread,
    each_drop_inside_a_host_waits_for_no_thread
);

async fn a_wait_leaves_the_host_executor_current_between_its_polls() {
    let host = Handle::current().id();
    let mut first = hosted(());
    let mut second = hosted(());
    let private = first.wait(|()| async { Handle::current().id() }).await;
    assert_ne!(
        private, host,
        "the future of the value runs inside its executor"
    );

    let mut first_wait = Box::pin(first.wait(|()| pending::<()>()));
    let mut second_wait = Box::pin(second.wait(|()| pending::<()>()));
    assert!(poll_once(first_wait.as_mut()).await.is_none());
    assert_eq!(Handle::current().id(), host);
    assert!(poll_once(second_wait.as_mut()).await.is_none());
    assert_eq!(Handle::current().id(), host);
    // The first wait ends before the second one. A guard that lived across
    // the wait would be dropped out of order here.
    drop(first_wait);
    drop(second_wait);
    assert_eq!(Handle::current().id(), host);
}

in_both_hosts!(
    a_wait_leaves_the_executor_of_a_host_with_one_thread_current,
    a_wait_leaves_the_executor_of_a_host_with_several_threads_current,
    a_wait_leaves_the_host_executor_current_between_its_polls
);

#[test]
fn a_synchronous_call_enters_the_executor_without_a_host_executor() {
    let mut value = hosted(0_u8);
    assert!(Handle::try_current().is_err());
    {
        let mut entered = value.enter();
        *entered += 1;
        assert!(Handle::try_current().is_ok());
    }
    assert!(Handle::try_current().is_err());
    assert_eq!(*value.get(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_can_spawn_each_wait() {
    let mut value = hosted(5);
    let read = tokio::spawn(async move {
        let read = value.wait(|value| async { *value }).await;
        (value, read)
    });
    let (value, read) = read.await.unwrap();
    assert_eq!(read, 5);
    let consumed = tokio::spawn(value.consume(|value| async move { value + 1 }));
    assert_eq!(consumed.await.unwrap().finish(), 6);
}
