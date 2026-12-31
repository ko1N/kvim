//! Tests for the streamed run of one command.

use std::num::NonZeroUsize;
use std::time::Duration;

use super::*;
use crate::{PublicationGate, RequestSlot, RuntimeLimits};

/// The bytes that the pipe of Linux and of macOS holds at most, times four.
const ABOVE_PIPE_BYTES: usize = 4 * 64 * 1024;

/// The part size of a test stream.
const PART_BYTES: NonZeroUsize = NonZeroUsize::new(16 * 1024).unwrap();

fn shell(script: &str) -> ProcessRequest {
    let mut process =
        ProcessRequest::new("sh", OutputBound::Unbounded, OutputBound::Bytes(4096));
    process.args = vec!["-c".into(), script.into()];
    process
}

fn runtime() -> (Runtime<ProcessPart>, crate::EventReceiver<ProcessPart>) {
    Runtime::with_limits(RuntimeLimits::new(1, 1).unwrap())
}

#[tokio::test]
async fn a_stream_delivers_every_byte_of_an_output_above_the_pipe() {
    let (runtime, mut events) = runtime();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    let script = format!("head -c {ABOVE_PIPE_BYTES} /dev/zero; printf noise >&2");
    let demand = runtime
        .submit_streamed_process(request, shell(&script), PART_BYTES, |part| part)
        .unwrap();

    let mut received = 0;
    let mut parts = 0;
    let end = loop {
        match events.recv().await.unwrap().result.unwrap() {
            ProcessPart::Output(bytes) => {
                assert!(bytes.len() <= PART_BYTES.get());
                received += bytes.len();
                parts += 1;
                demand.ask_next();
            }
            ProcessPart::End(end) => break end,
        }
    };

    assert_eq!(received, ABOVE_PIPE_BYTES, "nothing is dropped");
    assert!(parts >= ABOVE_PIPE_BYTES / PART_BYTES.get());
    assert_eq!(end.status_code, Some(0));
    assert_eq!(end.stderr, b"noise");
    assert!(end.stdout.is_empty());
    assert!(!end.truncated);
    assert!(!runtime.has_untaken_results());
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_stream_waits_for_its_consumer_and_a_cancellation_ends_it() {
    let (runtime, mut events) = runtime();
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();
    let request = gate.begin(RequestSlot::new(1), &root);
    let handle = request.clone();
    let _demand = runtime
        .submit_streamed_process(request, shell("yes"), PART_BYTES, |part| part)
        .unwrap();

    assert!(matches!(
        events.recv().await.unwrap().result,
        Ok(ProcessPart::Output(_))
    ));
    // Without a request the reader holds one part, and the full pipe stops
    // the command.
    let waited = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
    assert!(waited.is_err(), "no part arrives without a request");

    // A closed picker cancels its request, which ends the command.
    handle.cancel();
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::Cancelled)
    ));
    // The one process slot is free again.
    let next = gate.begin(RequestSlot::new(1), &root);
    let _next = runtime
        .submit_streamed_process(next, shell("true"), PART_BYTES, |part| part)
        .unwrap();
    assert!(matches!(
        events.recv().await.unwrap().result,
        Ok(ProcessPart::End(_))
    ));
    runtime.shutdown().await;
}

#[tokio::test]
async fn dropping_the_demand_ends_the_command() {
    let (runtime, mut events) = runtime();
    let gate = PublicationGate::default();
    let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    // The command writes nothing, so only the drop can end it.
    let demand = runtime
        .submit_streamed_process(request, shell("sleep 60"), PART_BYTES, |part| part)
        .unwrap();

    drop(demand);
    assert!(matches!(
        events.recv().await.unwrap().result,
        Err(RuntimeError::Cancelled)
    ));
    runtime.shutdown().await;
}

/// Takes every part of one stream and asks for each next one.
async fn collect(
    events: &mut crate::EventReceiver<ProcessPart>,
    demand: &PartDemand,
) -> (Vec<u8>, Result<ProcessOutput, RuntimeError>) {
    let mut text = Vec::new();
    loop {
        match events.recv().await.unwrap().result {
            Ok(ProcessPart::Output(bytes)) => {
                text.extend(bytes);
                demand.ask_next();
            }
            Ok(ProcessPart::End(end)) => return (text, Ok(end)),
            Err(error) => return (text, Err(error)),
        }
    }
}

#[tokio::test]
async fn a_stream_bound_keeps_its_prefix_or_fails() {
    let (runtime, mut events) = runtime();
    let gate = PublicationGate::default();
    let root = runtime.cancellation_root();

    let mut prefix = shell("yes abc");
    prefix.stdout_bound = OutputBound::Bytes(10);
    prefix.output_overflow = OutputOverflow::KeepPrefix;
    let request = gate.begin(RequestSlot::new(1), &root);
    let demand = runtime
        .submit_streamed_process(request, prefix, PART_BYTES, |part| part)
        .unwrap();
    let (text, end) = collect(&mut events, &demand).await;
    assert_eq!(text, b"abc\nabc\nab");
    assert!(end.unwrap().truncated);

    let mut whole = shell("yes abc");
    whole.stdout_bound = OutputBound::Bytes(10);
    let request = gate.begin(RequestSlot::new(1), &root);
    let demand = runtime
        .submit_streamed_process(request, whole, PART_BYTES, |part| part)
        .unwrap();
    let (_, end) = collect(&mut events, &demand).await;
    assert!(matches!(
        end,
        Err(RuntimeError::OutputLimit {
            stream: OutputStream::Stdout,
            limit: 10
        })
    ));
    runtime.shutdown().await;
}
