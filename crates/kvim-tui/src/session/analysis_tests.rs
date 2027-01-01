//! Tests for the analysis unit, built without a session.

use kvim_workspace::FileBuffer;

use super::*;
use crate::session::test_unit::sinks;

fn scratch() -> (Buffers, BufferId) {
    Buffers::new(FileBuffer::scratch())
}

#[test]
fn a_buffer_without_a_path_needs_no_analysis_job() {
    let (buffers, active) = scratch();
    let mut state = AnalysisState::new();
    let mut cx = AnalysisCx {
        buffers: &buffers,
        active,
        shown: Vec::new(),
        picker: None,
        now: Duration::ZERO,
        files: FileSettings::default(),
    };
    assert!(state.take_request(&mut cx).is_none());
    assert!(state.pending.is_none());
}

#[test]
fn abandoning_a_job_clears_the_pending_target() {
    let (buffers, active) = scratch();
    let mut state = AnalysisState::new();
    state.pending = Some(AnalysisTarget::Buffer {
        buffer: active,
        revision: buffers
            .get(active)
            .expect("the buffer is loaded")
            .text()
            .revision(),
    });
    state.abandon();
    assert!(state.pending.is_none());
}

#[test]
fn a_deadline_marks_the_revision_as_failed_so_no_job_repeats() {
    let (buffers, active) = scratch();
    let revision = buffers
        .get(active)
        .expect("the buffer is loaded")
        .text()
        .revision();
    let mut state = AnalysisState::new();
    state.pending = Some(AnalysisTarget::Buffer {
        buffer: active,
        revision,
    });
    let mut cx = AnalysisCx {
        buffers: &buffers,
        active,
        shown: Vec::new(),
        picker: None,
        now: Duration::ZERO,
        files: FileSettings::default(),
    };
    assert_eq!(state.fail(&mut cx), Redraw::Skipped, "nothing was painted");
    assert!(state.pending.is_none());
    assert_eq!(state.buffers[&active].failed, Some(revision));
    assert_eq!(state.fail(&mut cx), Redraw::Skipped, "no job is pending");
}

#[test]
fn a_cancelled_result_clears_the_slot_and_reaches_the_log() {
    let (buffers, active) = scratch();
    let revision = buffers
        .get(active)
        .expect("the buffer is loaded")
        .text()
        .revision();
    let mut state = AnalysisState::new();
    let mut out = sinks();
    let target = AnalysisTarget::Buffer {
        buffer: active,
        revision,
    };
    state.pending = Some(target.clone());
    let mut cx = AnalysisCx {
        buffers: &buffers,
        active,
        shown: Vec::new(),
        picker: None,
        now: Duration::ZERO,
        files: FileSettings::default(),
    };
    let result = AnalysisResult {
        target,
        outcome: Err(AnalysisError::Cancelled),
    };
    assert_eq!(
        state.apply_result(result, &mut cx, &mut out),
        Redraw::Skipped
    );
    assert!(state.pending.is_none());
    assert!(out.messages.log.snapshot().contains("was cancelled"));
}

#[test]
fn a_target_names_only_its_own_buffer() {
    let (_buffers, active) = scratch();
    let target = AnalysisTarget::Buffer {
        buffer: active,
        revision: BufferRevision::default(),
    };
    assert!(target.analyzes(active));
}
