//! The `impl Session` part of the present-size rule.

use kvim_core::TextBuffer;
use kvim_language::{DocumentText, LargeTextRefusal, WholeTextService, whole_text_service};
use kvim_workspace::BufferId;

use super::super::Session;
use super::super::messages::MessageLevel;
use super::super::whole_text::{BELOW_NOTE, Crossing, above_note, worker_text};
use crate::language::LanguageRequest;

impl Session {
    /// Applies the present-size rule of one service to one text.
    pub(in crate::session) fn whole_text_refusal(
        &self,
        text: &TextBuffer,
        service: WholeTextService,
    ) -> Option<LargeTextRefusal> {
        whole_text_service(service, text, self.env.settings.files.large_file_bytes).err()
    }

    /// Returns the text of one buffer that a worker builds, for a server open,
    /// a replacement, and a formatter run.
    pub(in crate::session) fn document_text(&self, buffer: BufferId) -> Option<DocumentText> {
        let text = self.buffers.get(buffer)?.text();
        Some(DocumentText::snapshot(worker_text(
            &self.large,
            buffer,
            text,
        )))
    }

    /// Records that a large file opened above the threshold.
    pub(in crate::session) fn record_large_open(&mut self, buffer: BufferId) {
        self.whole_text.record(buffer, true);
    }

    /// Follows the present size of one changed buffer.
    ///
    /// A buffer that grew above the threshold closes its server document and
    /// drops its findings. A buffer that shrank to it opens the document again.
    /// Each crossing shows one message. The commit marks follow at the next
    /// scan, and the formatter and the merge ask the rule at their start.
    pub(in crate::session) fn follow_whole_text(&mut self, buffer: BufferId) {
        let Some(file) = self.buffers.get(buffer) else {
            return;
        };
        let refusal = self.whole_text_refusal(file.text(), WholeTextService::LanguageServer);
        let bytes = file.text().logical_len_bytes();
        match self.whole_text.record(buffer, refusal.is_some()) {
            None => {}
            Some(Crossing::Above) => {
                if let Some(path) = self.served_path(buffer) {
                    self.language.forget_diagnostics(buffer);
                    self.queue_language(LanguageRequest::Close { path });
                }
                let threshold = self.env.settings.files.large_file_bytes;
                self.set_message(above_note(bytes, threshold), MessageLevel::Warning);
            }
            Some(Crossing::Below) => {
                if let Some(path) = self.document_path(buffer) {
                    self.language.start_servers(path);
                    self.language.mark_resync(buffer);
                }
                self.set_message(BELOW_NOTE, MessageLevel::Info);
            }
        }
    }
}

#[cfg(test)]
#[path = "whole_text_tests.rs"]
mod tests;
