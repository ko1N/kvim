//! The streamed run of one external command: its output arrives in parts.
//!
//! The reader holds one part and waits until the consumer asks for it. The
//! pipe then fills, and the full pipe stops the command. So the output needs no
//! byte bound: the consumer holds what it asked for (D-046). See
//! `docs/responsiveness.md` and `docs/large-files.md`.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::ChildStdout;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::process::{OutputCapture, PipeEnd, input_bytes, read_bounded, spawn, write_input};
use super::{
    OutputBound, OutputOverflow, OutputStream, ProcessOutput, ProcessPurpose, ProcessRequest,
    RequestHandle, Runtime, RuntimeError, RuntimeEvent, SaturatedResource, SubmitError, WorkKind,
    expired, publish, result_queue,
};

/// One part of the output of a streamed command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProcessPart {
    /// The next bytes of standard output, at most the part size of the
    /// request. A part can end inside a line.
    Output(Vec<u8>),
    /// The end of the command. Its standard output is empty, because each
    /// byte arrived in a part before.
    End(ProcessOutput),
}

/// The demand of the consumer of one streamed command.
///
/// The runtime publishes the first part without a request. Each later part
/// waits for [`PartDemand::ask_next`]. A call while an earlier call still waits
/// adds nothing. So the queue holds only the parts that the consumer asked for
/// and has not taken yet.
///
/// The consumer owns the stream through this value. Dropping it ends the
/// command, as a cancellation of the request does, so a closed list stops its
/// process.
#[derive(Debug)]
pub struct PartDemand {
    /// One permit for each part that the consumer asked for.
    credits: Arc<Semaphore>,
    /// Ends the command when the consumer drops its demand.
    _release: DropGuard,
}

impl PartDemand {
    /// Asks for the next part of the output.
    pub fn ask_next(&self) {
        if self.credits.available_permits() == 0 {
            self.credits.add_permits(1);
        }
    }
}

impl<T> Runtime<T>
where
    T: Send + 'static,
{
    /// Accepts one command whose standard output arrives in parts.
    ///
    /// Each part becomes one [`RuntimeEvent`] with the value of `map`. The last
    /// event holds [`ProcessPart::End`] or a failure, and it frees the process
    /// slot. A cancellation of the request stops the command at once, also while
    /// it waits for the consumer. The stream reads `part_bytes` bytes at most
    /// for each part, and the standard output bound of `process` counts all
    /// parts together. The request must be an answer, not a handover.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError::InvalidLimits`] for a part of zero bytes,
    /// [`SubmitError::ShuttingDown`] after shutdown started, or
    /// [`SubmitError::Saturated`] when the process service is full.
    ///
    /// # Examples
    ///
    /// ```
    /// use kvim_runtime::{
    ///     OutputBound, ProcessPart, ProcessRequest, PublicationGate, RequestSlot, Runtime,
    /// };
    ///
    /// # let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
    /// #     .worker_threads(1)
    /// #     .enable_all()
    /// #     .build()
    /// #     .unwrap();
    /// tokio_runtime.block_on(async {
    ///     let (runtime, mut events) = Runtime::new();
    ///     let gate = PublicationGate::default();
    ///     let request = gate.begin(RequestSlot::new(1), &runtime.cancellation_root());
    ///     // The consumer holds the parts that it asked for, so stdout has no bound.
    ///     let mut process =
    ///         ProcessRequest::new("sh", OutputBound::Unbounded, OutputBound::Bytes(4096));
    ///     process.args = vec!["-c".into(), "printf 'one\\ntwo\\n'".into()];
    ///     let part_bytes = 4;
    ///
    ///     let demand = runtime
    ///         .submit_streamed_process(request, process, part_bytes, |part| part)
    ///         .unwrap();
    ///     let mut text = Vec::new();
    ///     loop {
    ///         match events.recv().await.unwrap().result.unwrap() {
    ///             ProcessPart::Output(bytes) => text.extend(bytes),
    ///             ProcessPart::End(end) => {
    ///                 assert_eq!(end.status_code, Some(0));
    ///                 break;
    ///             }
    ///         }
    ///         // A list asks for the next part when the user scrolls to its end.
    ///         demand.ask_next();
    ///     }
    ///     assert_eq!(text, b"one\ntwo\n");
    ///     runtime.shutdown().await;
    /// });
    /// ```
    pub fn submit_streamed_process<F>(
        &self,
        request: RequestHandle,
        process: ProcessRequest,
        part_bytes: usize,
        map: F,
    ) -> Result<PartDemand, SubmitError>
    where
        F: FnMut(ProcessPart) -> T + Send + 'static,
    {
        debug_assert_eq!(
            process.purpose,
            ProcessPurpose::Answer,
            "a handover captures no output to stream"
        );
        if part_bytes == 0 {
            return Err(SubmitError::InvalidLimits);
        }
        self.ensure_running()?;
        let process_permit = self
            .process_permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| SubmitError::Saturated(SaturatedResource::Processes))?;
        // The first part needs no request, so a short output arrives at once.
        let credits = Arc::new(Semaphore::new(1));
        let released = CancellationToken::new();
        self.event_sender.accept();
        self.tasks.spawn(run_streamed_process(
            Stream {
                request,
                process,
                part_bytes,
                credits: Arc::clone(&credits),
                released: released.clone(),
            },
            map,
            process_permit,
            self.event_sender.clone(),
            self.shutdown.clone(),
        ));
        Ok(PartDemand {
            credits,
            _release: released.drop_guard(),
        })
    }
}

/// The values of one accepted streamed command.
struct Stream {
    /// The identity and the cancellation owner of the command.
    request: RequestHandle,
    /// The command.
    process: ProcessRequest,
    /// The largest part, above zero.
    part_bytes: usize,
    /// The parts that the consumer asked for.
    credits: Arc<Semaphore>,
    /// Cancelled when the consumer dropped its demand.
    released: CancellationToken,
}

async fn run_streamed_process<T, F>(
    stream: Stream,
    mut map: F,
    process_permit: OwnedSemaphorePermit,
    results: result_queue::ResultSender<T>,
    shutdown: CancellationToken,
) where
    T: Send + 'static,
    F: FnMut(ProcessPart) -> T + Send + 'static,
{
    let request = stream.request.clone();
    let cancellation = request.cancellation();
    let deadline: Option<Duration> = stream.process.deadline;
    let released = stream.released.clone();
    let result = if cancellation.is_cancelled() || shutdown.is_cancelled() {
        Err(RuntimeError::Cancelled)
    } else {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                cancellation.cancel();
                Err(RuntimeError::Cancelled)
            },
            () = cancellation.cancelled() => Err(RuntimeError::Cancelled),
            () = released.cancelled() => Err(RuntimeError::Cancelled),
            result = execute_streamed(stream, &mut map, &results) => result,
            () = expired(deadline) => Err(RuntimeError::Timeout),
        }
    };
    // Dropping the run kills the child, because the command sets
    // `kill_on_drop`. The slot is free before the last event is sent.
    drop(process_permit);
    publish(
        &results,
        RuntimeEvent {
            request,
            kind: WorkKind::Process,
            result: result.map(|end| map(ProcessPart::End(end))),
        },
    );
}

async fn execute_streamed<T, F>(
    stream: Stream,
    map: &mut F,
    results: &result_queue::ResultSender<T>,
) -> Result<ProcessOutput, RuntimeError>
where
    F: FnMut(ProcessPart) -> T,
{
    let Stream {
        request,
        process,
        part_bytes,
        credits,
        released: _,
    } = stream;
    let input = input_bytes(&process).await?;
    let mut child = spawn(&process)?;
    let stdin = child
        .stdin
        .take()
        .expect("the command configures a piped standard input");
    let mut stdout = child
        .stdout
        .take()
        .expect("an answer pipes its standard output");
    let stderr = child
        .stderr
        .take()
        .expect("an answer pipes its standard error");
    let capture = OutputCapture {
        overflow: process.output_overflow,
        overflowed: CancellationToken::new(),
    };
    let exited = CancellationToken::new();
    let write = write_input(stdin, &input, &exited);
    let errors = read_bounded(
        stderr,
        (OutputStream::Stderr, process.stderr_bound),
        &capture,
        &exited,
    );
    let parts = async {
        let mut buffer = vec![0_u8; part_bytes];
        let mut total = 0_usize;
        loop {
            // The reader holds one part before it waits, so the end of a short
            // output arrives without a request.
            let count = fill_part(&mut stdout, &mut buffer, &exited).await?;
            if count == 0 {
                return Ok(());
            }
            let admitted = match process.stdout_bound {
                OutputBound::Bytes(limit) => count.min(limit - total),
                OutputBound::Unbounded => count,
            };
            total += admitted;
            if admitted > 0 {
                credits
                    .acquire()
                    .await
                    .expect("the stream never closes its credits")
                    .forget();
                // Each part is one more event of the accepted request.
                results.accept();
                publish(
                    results,
                    RuntimeEvent {
                        request: request.clone(),
                        kind: WorkKind::Process,
                        result: Ok(map(ProcessPart::Output(buffer[..admitted].to_vec()))),
                    },
                );
            }
            if let (OutputBound::Bytes(limit), true) = (process.stdout_bound, admitted < count) {
                return match capture.overflow {
                    OutputOverflow::Fail => Err(RuntimeError::OutputLimit {
                        stream: OutputStream::Stdout,
                        limit,
                    }),
                    OutputOverflow::KeepPrefix => {
                        capture.overflowed.cancel();
                        Ok(())
                    }
                };
            }
        }
    };
    let wait = async {
        let status = tokio::select! {
            biased;
            status = child.wait() => status,
            () = capture.overflowed.cancelled() => match child.start_kill() {
                Ok(()) => child.wait().await,
                Err(error) => Err(error),
            },
        };
        exited.cancel();
        status.map_err(RuntimeError::ProcessRead)
    };
    let (status, (), (), stderr) = tokio::try_join!(wait, write, parts, errors)?;
    Ok(ProcessOutput {
        status_code: status.code(),
        stdout: Vec::new(),
        stderr,
        truncated: capture.overflowed.is_cancelled(),
    })
}

/// Reads one part: one read that waits, then the bytes that the pipe holds.
///
/// It returns `Ok(0)` only at the end of the stream, or after the command
/// ended and the pipe holds nothing.
async fn fill_part(
    stdout: &mut ChildStdout,
    buffer: &mut [u8],
    exited: &CancellationToken,
) -> Result<usize, RuntimeError> {
    let first = tokio::select! {
        biased;
        read = stdout.read(buffer) => read,
        () = exited.cancelled() => stdout.read_present(buffer),
    }
    .map_err(RuntimeError::ProcessRead)?;
    let mut count = first;
    while count > 0 && count < buffer.len() {
        let more = stdout
            .read_present(&mut buffer[count..])
            .map_err(RuntimeError::ProcessRead)?;
        if more == 0 {
            break;
        }
        count += more;
    }
    Ok(count)
}

#[cfg(test)]
#[path = "process_stream_tests.rs"]
mod tests;
