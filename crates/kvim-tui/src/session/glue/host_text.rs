//! The `impl Session` part of the text state and the text reads of a host.

use kvim_language::{LargeTextCause, WholeTextService, whole_text_service};

use super::super::host_text::{
    HostLoad, HostServices, HostStorage, HostTextId, HostTextRange, HostTextRefusal,
    HostTextResult, HostTextState, read,
};
use super::super::large_file::{LargeJob, LoadState};
use super::super::{Redraw, RunState, Session};

impl Session {
    /// Returns the storage, the load state, and the size of the active buffer.
    #[doc(hidden)]
    #[must_use]
    pub fn host_text_state(&self) -> HostTextState {
        let buffer = self.active();
        let text = self.buffer();
        let threshold = self.env.settings.files.large_file_bytes;
        let storage = match self.large.load(buffer) {
            Some(load) if text.is_large() => HostStorage::Large {
                load: match load {
                    LoadState::Running { read, total } => HostLoad::Running { read, total },
                    LoadState::Stopped => HostLoad::Stopped,
                    LoadState::Complete => HostLoad::Complete,
                },
                read_only: self.large.is_read_only(buffer),
            },
            _ => HostStorage::Whole,
        };
        let services = match whole_text_service(WholeTextService::LanguageServer, text, threshold) {
            Ok(()) => HostServices::Available,
            Err(refusal) => match refusal.cause {
                LargeTextCause::Above { .. } => HostServices::Above { threshold },
                LargeTextCause::Loading => HostServices::Loading,
            },
        };
        HostTextState {
            storage,
            bytes: u64::try_from(text.logical_len_bytes()).unwrap_or(u64::MAX),
            lines: text.line_count(),
            services,
            save_percent: self.large.save_percent(buffer),
        }
    }

    /// Starts the read of one part of the active buffer.
    ///
    /// The text is the one of this call, so a later edit does not change the
    /// result. A newer request makes this one obsolete. A whole buffer answers
    /// at once, and a large buffer answers from a worker.
    #[doc(hidden)]
    pub fn request_host_text(
        &mut self,
        range: HostTextRange,
    ) -> Result<HostTextId, HostTextRefusal> {
        if self.run != RunState::Running {
            return Err(HostTextRefusal::NoEditor);
        }
        let buffer = self.active();
        let text = self.buffer();
        let threshold = self.env.settings.files.large_file_bytes;
        let loading = text.paged_text().is_some_and(|paged| paged.is_loading());
        match &range {
            HostTextRange::Whole => {
                let bytes = u64::try_from(text.logical_len_bytes()).unwrap_or(u64::MAX);
                if loading {
                    return Err(HostTextRefusal::Loading);
                }
                if bytes > threshold {
                    return Err(HostTextRefusal::Large { bytes, threshold });
                }
            }
            HostTextRange::Lines(lines) => {
                // The last line of a running load is not complete yet.
                let line_count = text.line_count() - usize::from(loading);
                if lines.is_empty() || lines.end > line_count {
                    return Err(HostTextRefusal::Lines { line_count });
                }
            }
        }
        let text = text.clone();
        let id = self.host_texts.begin();
        if text.is_large() {
            self.host_texts.wait(id, buffer, text, range);
        } else {
            let outcome = read(text, &range, threshold);
            let _kept = self.host_texts.finish(HostTextResult { id, outcome });
        }
        Ok(id)
    }

    /// Takes the result of the newest text read.
    #[doc(hidden)]
    pub fn take_host_text(&mut self) -> Option<HostTextResult> {
        self.host_texts.take_result()
    }

    /// Takes the job of the waiting text read, while no page read runs.
    pub(in crate::session) fn take_host_text_job(&mut self) -> Option<LargeJob> {
        let buffer = self.host_texts.waiting_buffer()?;
        let access = self.large.access(buffer);
        let threshold = self.env.settings.files.large_file_bytes;
        let job = self.host_texts.take_job(access, threshold)?;
        Some(LargeJob::HostText(Box::new(job)))
    }

    /// Keeps the result of one text read for the host.
    pub(in crate::session) fn apply_host_text(&mut self, result: HostTextResult) -> Redraw {
        let _kept = self.host_texts.finish(result);
        Redraw::Skipped
    }

    /// Ends the text read whose worker gave no result.
    pub(in crate::session) fn abandon_host_text(&mut self) {
        self.host_texts.abandon();
    }
}

#[cfg(test)]
use super::super::host_text::HostTextOutcome;

#[cfg(test)]
#[path = "host_text_tests.rs"]
mod tests;
